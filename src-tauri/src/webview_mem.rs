//! WebView2 内存目标级别联动（「隐藏窗口降低内存占用」，内存优化 P0）。
//!
//! 原理：WebView2 的 `ICoreWebView2_19::SetMemoryUsageTargetLevel`（微软
//! MemoryUsageTargetLevel 规范）让 renderer 在 Low 档主动弃缓存、把可换页内存
//! 压出去——**脚本继续跑、事件照常收**（区别于 TrySuspend 冻结渲染进程），
//! 与约定 41「浮窗启动预创建 + 隐藏常驻」完全兼容：窗口生命周期一根手指不碰，
//! 只在窗口隐藏时把常驻 renderer 的内存吐出来一部分，显示前恢复 Normal。
//!
//! 双保险结构：
//! - 快路径：各显隐函数（tray / clipboard / chat / ball / notify / suda）在
//!   show/hide 调用点直接翻转级别，保证「显示前先 Normal」的首帧体验；
//! - 轮询纠偏：1s 兜底线程按窗口实际可见性收敛，覆盖漏接线的路径、任务栏
//!   还原最小化主窗等绕过 Rust 显隐函数的路径。状态表去重，级别没变不打 COM。
//!
//! 范围：主窗 / 对话 / 剪贴板 / 通知 / 悬浮球 / 提示词与待办浮窗 / 速达池窗口
//! （chrome+content 双 webview）/ 扩展独立窗（ext-*）。sticky-\*、countdown-\*
//! 属于低频瞬态窗（用完即毁），不参与。suda-panel 是主窗子 webview，与主窗
//! 共享 renderer 的可能性未证实，**故意不设**——若与主窗同 renderer，在主窗
//! 可见时把它设 Low 会拖累整个主窗。
//!
//! ⚠️ 本模块只做内存级别翻转，禁止出现任何 build/destroy（约定 41）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

#[cfg(target_os = "windows")]
use tauri::Manager;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Level {
    Normal,
    Low,
}

/// 已设置的级别（webview label → level）。快路径与轮询共用：级别没变就不重复
/// Set（SetMemoryUsageTargetLevel 是属性写入，也不该每跳都反复打）。
static LEVELS: Mutex<Option<HashMap<String, Level>>> = Mutex::new(None);

/// 旧 WebView2 Runtime 没有 ICoreWebView2_19 / COM 调用失败：只告警一次，
/// 别按轮询频率刷日志
static WARNED: AtomicBool = AtomicBool::new(false);

pub fn init(app: &tauri::AppHandle) {
    #[cfg(target_os = "windows")]
    {
        let handle = app.clone();
        let _ = std::thread::Builder::new()
            .name("webview-mem".into())
            .spawn(move || poll_loop(handle));
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = app;
    }
}

/// 兜底轮询间隔：纠偏不需要 300ms 那么勤（内存档位晚 1s 降，用户无感），
/// 降频减少对窗口/COM 的打扰。
#[cfg(target_os = "windows")]
const POLL_MS: u64 = 1000;

#[cfg(target_os = "windows")]
fn poll_loop(app: tauri::AppHandle) {
    // 开关缓存：每 10 跳（约 10s）重读一次配置，改设置后无需重启即生效（有迟滞）
    let mut enabled = true;
    let mut tick: u32 = 0;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(POLL_MS));
        tick = tick.wrapping_add(1);
        if tick % 10 == 1 {
            enabled = crate::config::load().webview_mem_low_on_hide;
            // 定期让 HWND 缓存失效重取：窗口重建（如扩展独立窗关掉再开）或系统复用句柄时，
            // 旧句柄可能指向别的窗口；10s 一次足够兜住，下一跳经主线程重新登记当前 HWND。
            hwnd_cache().lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        for (win_label, webviews) in managed_targets(&app) {
            // 最小化的主窗按「视觉不可见」处理（与悬浮球联动同口径）。
            //
            // ⚠️ 这里**不能**再调 Tauri 的 `is_visible()` / `is_minimized()`：它们走
            // `send_user_message` + recv，后台线程会阻塞等主线程答复（每个窗口每跳两次），
            // 主线程忙时整条轮询全堵住。改成缓存 HWND 后直接问 Win32（IsWindowVisible /
            // IsIconic，纯读窗口状态，不跨线程等消息）。
            //
            // ⚠️ 必须按窗口 label 取（不是 get_webview_window）：主窗自 suda-panel 起是
            // 多 webview 窗口，get_webview_window("main") 恒为 None（约定 66），用它会把
            // 可见中的主窗判成不可见 → 把快路径恢复的 Normal 打回 Low。
            let Some(hwnd) = window_hwnd(&app, &win_label) else {
                continue; // 首次见到：已投递主线程登记 HWND，下一跳再判
            };
            let Some(visible) = hwnd_visible(hwnd) else {
                // 窗口已销毁（label 可能被重建）：清缓存，下一跳重新登记
                forget_hwnd(&win_label);
                continue;
            };
            apply(&app, &webviews, enabled && !visible);
        }
    }
}

/// 窗口 label → 原生 HWND 缓存（只在 Windows 上使用）。
///
/// `Window::hwnd()` 同样是 Tauri getter（从后台线程调会阻塞等主线程），所以 HWND 只在
/// 主线程上取一次并缓存；之后后台轮询直接用缓存的句柄问 Win32。
#[cfg(target_os = "windows")]
fn hwnd_cache() -> &'static Mutex<HashMap<String, isize>> {
    static CACHE: std::sync::OnceLock<Mutex<HashMap<String, isize>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 取窗口 HWND：缓存命中直接返回；没命中就请主线程登记一次（`run_on_main_thread` 是
/// 非阻塞投递），本次返回 None，下一跳再读缓存。
#[cfg(target_os = "windows")]
fn window_hwnd(app: &tauri::AppHandle, label: &str) -> Option<isize> {
    // 窗口对象不存在（尚未创建或已销毁）→ 清掉缓存，别拿可能被系统复用的旧 HWND 判可见性。
    if app.get_window(label).is_none() {
        forget_hwnd(label);
        return None;
    }
    if let Some(hwnd) = hwnd_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(label)
        .copied()
    {
        return Some(hwnd);
    }
    // 只给「窗口确实存在但还没缓存」的 label 投递登记；常驻表里尚未创建的窗口直接跳过。
    let handle = app.clone();
    let label = label.to_string();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = handle.get_window(&label) {
            if let Ok(hwnd) = win.hwnd() {
                hwnd_cache()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(label, hwnd.0 as isize);
            }
        }
    });
    None
}

/// 窗口是否「视觉可见」（可见且未最小化）；`None` = 窗口已销毁。
/// 用 Win32 直读窗口状态：不跨线程、不等主线程。
#[cfg(target_os = "windows")]
fn hwnd_visible(hwnd: isize) -> Option<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow, IsWindowVisible};
    let h = hwnd as *mut core::ffi::c_void;
    unsafe {
        if IsWindow(h) == 0 {
            return None;
        }
        Some(IsWindowVisible(h) != 0 && IsIconic(h) == 0)
    }
}

#[cfg(target_os = "windows")]
fn forget_hwnd(label: &str) {
    hwnd_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(label);
}

/// 固定常驻窗清单（不含按需窗 ext-*，那批由调用方按前缀补）。
///
/// ⚠️ 遗漏即白烧内存（2026-10-31 实测）：录屏三窗 + 贴图池**启动即隐藏、可能整场
/// 会话都不显示**，全靠轮询纠偏才会落 Low——`on_hidden` 快路径永远不会为它们触发。
/// 此前它们不在表里，3 个加载完整 SPA 的贴图 renderer 常年停在 Normal 档。
///
/// 刻意排除的两类：
/// - `sticky-*` / `countdown-*`：低频瞬态窗，用完即毁，没有常驻代价；
/// - `export-render`：按需渲染表面，`render_pdf` 语义是「**隐藏但活跃**」（先 hide
///   再 on_shown 恢复 Normal 去跑打印管线）。可见性在这里不是忙碌信号，纳入本表
///   会被轮询每跳打回 Low，与它自己的 on_shown/on_hidden 语义打架。
#[cfg(target_os = "windows")]
fn resident_targets() -> Vec<(String, Vec<String>)> {
    let mut targets: Vec<(String, Vec<String>)> = vec![
        ("main".to_string(), vec!["main".to_string()]),
        (
            crate::chat_window::LABEL.to_string(),
            vec![crate::chat_window::LABEL.to_string()],
        ),
        (
            crate::clipboard::CLIPBOARD_WINDOW_LABEL.to_string(),
            vec![crate::clipboard::CLIPBOARD_WINDOW_LABEL.to_string()],
        ),
        // 搜索浮窗**刻意不在此表**（2026-12-05，方案 A）：它是唯一豁免降级的窗口
        // （见 low_eligible），永不设 Low，自然也不需要轮询纠偏。
        // 历史教训一并留档：曾把它放进来是因为「按需窗的 on_hidden 快路径只在收起时
        // 触发，长期隐藏要靠本表纠偏」——但正是那条纠偏路径把它的 renderer 按在 Low 档
        // 整场会话，导致隔久了再按热键要等内存页从磁盘读回（用户反馈的「搜索变慢」）。
        (
            crate::notify::NOTICE_LABEL.to_string(),
            vec![crate::notify::NOTICE_LABEL.to_string()],
        ),
        (
            crate::floating_ball::LABEL.to_string(),
            vec![crate::floating_ball::LABEL.to_string()],
        ),
        (
            crate::float_window::PROMPT_FLOAT_LABEL.to_string(),
            vec![crate::float_window::PROMPT_FLOAT_LABEL.to_string()],
        ),
        (
            crate::float_window::TODO_FLOAT_LABEL.to_string(),
            vec![crate::float_window::TODO_FLOAT_LABEL.to_string()],
        ),
        // 截图/录屏：选区层 + 控制条
        (
            crate::recorder::RECORDER_OVERLAY_LABEL.to_string(),
            vec![crate::recorder::RECORDER_OVERLAY_LABEL.to_string()],
        ),
        (
            crate::recorder::RECORDER_CONTROL_LABEL.to_string(),
            vec![crate::recorder::RECORDER_CONTROL_LABEL.to_string()],
        ),
    ];
    // 贴图窗口池（pin-shot-{0..N-1}）：启动预创建、隐藏常驻，可能整场会话都不显示
    for i in 0..crate::recorder::PIN_WINDOW_COUNT {
        let label = format!("{}{}", crate::recorder::PIN_LABEL_PREFIX, i);
        targets.push((label.clone(), vec![label]));
    }
    targets
}

/// 参与联动的窗口：可见性取自窗口本身（win），级别设到它的 webview 上
/// （单 webview 窗两者同 label；速达池窗口额外覆盖 chrome/content 两个子 webview，
/// 同窗口的 webview 大概率共享 renderer，翻转一次即覆盖）。
#[cfg(target_os = "windows")]
fn managed_targets(app: &tauri::AppHandle) -> Vec<(String, Vec<String>)> {
    let mut targets = resident_targets();
    for i in 0..crate::suda_browser::POOL_SIZE {
        targets.push((
            crate::suda_browser::win_label(i),
            vec![
                crate::suda_browser::chrome_label(i),
                crate::suda_browser::content_label(i),
            ],
        ));
    }
    // 扩展独立窗（ext-{id}，按需创建）：从全量 webview 表按前缀捞，新开的自动纳入
    for label in app.webview_windows().into_keys() {
        if label.starts_with("ext-") {
            targets.push((label.clone(), vec![label]));
        }
    }
    targets
}

/// 把一组 webview 的内存级别收敛到目标值（带去重；窗口不存在的 label 清出状态表）
#[cfg(target_os = "windows")]
fn apply(app: &tauri::AppHandle, labels: &[String], low: bool) {
    let want = if low { Level::Low } else { Level::Normal };
    let mut guard = match LEVELS.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let map = guard.get_or_insert_with(HashMap::new);
    for label in labels {
        // 豁免窗口永不降级：在唯一的收敛点上拦一次，快路径 / 轮询纠偏 / 速达槽位
        // 三条入口都自动生效，不会出现「某条路径漏判又把级别打回 Low」
        if low && !low_eligible(label) {
            continue;
        }
        if map.get(label) == Some(&want) {
            continue;
        }
        match app.get_webview(label) {
            Some(wv) => {
                set_level(&wv, low);
                log::info!("[webview-mem] {label} → {}", if low { "Low" } else { "Normal" });
                map.insert(label.clone(), want);
            }
            None => {
                // 窗口尚未创建（按需窗）或已销毁：清掉旧状态，出现后下次再设
                map.remove(label);
            }
        }
    }
}

/// 该 webview 是否允许降到 Low 档。
///
/// 搜索浮窗豁免（**唯一豁免项**，2026-12-05）：它是「长期隐藏 + 高频瞬态使用」的
/// 极端组合——收起后降到 Low 会把可换页内存标记为可换出，Windows 隔一段时间（内存
/// 压力下更快）真的把这些页换到磁盘；下次按热键要读回，表现为「隔久了再按搜索会卡
/// 一下」。而它本身是轻量壳（search.html 不加载全量 SPA，实测 renderer 常驻
/// 只占几十 MB），用这点常驻内存换「按了就出来」是划算的。
///
/// 其余窗口不豁免：主窗/对话/剪贴板等要么常态可见（几乎总在 Normal），要么是
/// 「打开→使用→关闭」的一次性交互，恢复延迟被使用节奏摊薄，不值得为它们长期占内存。
#[cfg(target_os = "windows")]
fn low_eligible(label: &str) -> bool {
    label != crate::search_window::LABEL
}

#[cfg(target_os = "windows")]
fn set_level(wv: &tauri::Webview, low: bool) {
    let _ = wv.with_webview(move |platform| {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
            ICoreWebView2_19,
        };
        use windows_core::Interface;

        let controller = platform.controller();
        let core = match unsafe { controller.CoreWebView2() } {
            Ok(c) => c,
            Err(e) => {
                warn_once(&format!("取 CoreWebView2 失败: {e}"));
                return;
            }
        };
        // 旧 WebView2 Runtime 无 ICoreWebView2_19：cast 失败 = 本机不支持，静默降级
        let core19 = match core.cast::<ICoreWebView2_19>() {
            Ok(c) => c,
            Err(_) => {
                warn_once("WebView2 Runtime 过旧（无 ICoreWebView2_19），内存级别联动不可用");
                return;
            }
        };
        let level = if low {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
        } else {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
        };
        if let Err(e) = unsafe { core19.SetMemoryUsageTargetLevel(level) } {
            warn_once(&format!("SetMemoryUsageTargetLevel 失败: {e}"));
        }
    });
}

fn warn_once(msg: &str) {
    if !WARNED.swap(true, Ordering::Relaxed) {
        log::warn!("[webview-mem] {msg}");
    }
}

// ---------- 快路径（各显隐函数调用；非 Windows 下为 no-op） ----------

/// 窗口即将显示：在 `win.show()` **之前**调用，先恢复 Normal 保证首帧不软
pub fn on_shown(app: &tauri::AppHandle, label: &str) {
    #[cfg(target_os = "windows")]
    apply(app, &[label.to_string()], false);
    #[cfg(not(target_os = "windows"))]
    let _ = (app, label);
}

/// 窗口已隐藏：在 `win.hide()` 之后调用
pub fn on_hidden(app: &tauri::AppHandle, label: &str) {
    #[cfg(target_os = "windows")]
    {
        if crate::config::load().webview_mem_low_on_hide {
            apply(app, &[label.to_string()], true);
        } else {
            apply(app, &[label.to_string()], false);
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (app, label);
}

/// 速达池槽位：chrome/content 双 webview 跟随窗口显隐一起翻转
pub fn on_slot(app: &tauri::AppHandle, i: usize, shown: bool) {
    #[cfg(target_os = "windows")]
    {
        let labels = vec![
            crate::suda_browser::chrome_label(i),
            crate::suda_browser::content_label(i),
        ];
        let low = !shown && crate::config::load().webview_mem_low_on_hide;
        apply(app, &labels, low);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (app, i, shown);
}

#[cfg(test)]
mod tests {
    /// 守卫：所有「启动即隐藏常驻、可能整场会话都不显示」的窗口都必须在常驻表里
    /// ——它们的 `on_hidden` 快路径永远不会触发，漏登记 = 完整 SPA 的 renderer 常年
    /// 停在 Normal 档白烧内存（2026-10-31 实测贴图池 + 录屏三窗全漏）。
    #[cfg(target_os = "windows")]
    #[test]
    fn resident_targets_cover_startup_hidden_windows() {
        use super::resident_targets;
        let labels: Vec<String> = resident_targets().into_iter().map(|(w, _)| w).collect();
        let mut expected = vec![
            crate::recorder::RECORDER_OVERLAY_LABEL.to_string(),
            crate::recorder::RECORDER_CONTROL_LABEL.to_string(),
            crate::export_render::WINDOW_LABEL.to_string(),
        ];
        for i in 0..crate::recorder::PIN_WINDOW_COUNT {
            expected.push(format!("{}{}", crate::recorder::PIN_LABEL_PREFIX, i));
        }
        for label in expected {
            // export-render 是刻意排除项（见 resident_targets 注释），只断言不存在
            if label == crate::export_render::WINDOW_LABEL {
                assert!(
                    !labels.contains(&label),
                    "{label} 是「隐藏但活跃」的渲染表面，不进常驻表"
                );
                continue;
            }
            assert!(labels.contains(&label), "{label} 必须进常驻表（启动即隐藏）");
        }
        // 每个窗口的 webview label 必须自带一份（apply 按 webview label 设级别）
        for (win, webviews) in resident_targets() {
            assert!(
                webviews.contains(&win),
                "{win} 的 webview 列表必须包含自身 label"
            );
        }
    }

    /// 守卫：搜索浮窗是唯一的降级豁免窗口（方案 A，2026-12-05）。
    /// 它「长期隐藏 + 高频瞬态使用」，降到 Low 会让内存页被换出、下次按热键要读回，
    /// 表现为「隔久了再按搜索会卡一下」。这条断言防止将来有人把它加回常驻表、
    /// 或误删 low_eligible 的豁免分支——两条路都会让慢的问题复发。
    #[cfg(target_os = "windows")]
    #[test]
    fn search_window_is_exempt_from_low_memory() {
        use super::{low_eligible, resident_targets};
        let label = crate::search_window::LABEL;
        assert!(!low_eligible(label), "搜索浮窗必须豁免 Low 档");
        // 其它窗口照常可降（抽查两个代表性窗口，防止豁免逻辑写反成「全放行」）
        assert!(low_eligible("main"), "主窗不该被豁免");
        assert!(low_eligible(crate::chat_window::LABEL), "对话窗不该被豁免");
        // 豁免窗口不进常驻表：它永不设 Low，轮询纠偏没有意义
        let labels: Vec<String> = resident_targets().into_iter().map(|(w, _)| w).collect();
        assert!(
            !labels.contains(&label.to_string()),
            "搜索浮窗不进常驻表（已豁免降级，无需纠偏）"
        );
    }

    /// P3 守卫：Rust 常量与 tauri.conf.json 主窗的 additionalBrowserArgs 必须逐字
    /// 一致——两处都是真相源，不一致时 WebView2 按参数差分裂 environment，
    /// 多出一整棵浏览器进程树（内存不降反暴增）。实测另一形态（2026-11-07）：
    /// 主窗先起浏览器进程后，参数不一致的后续环境创建**全部失败**
    /// （0x8007139F ERROR_INVALID_STATE），且 tauri-runtime-wry 吞掉错误、
    /// build() 照常返回 Ok——预创建日志全绿、窗口全是无 WebView2 的空壳。
    /// 当日事故：主窗单侧摘 --enable-low-end-device-mode 触发。
    /// macOS 主窗配置不包含该 WebView2 专属字段，守卫只在 Windows 生效。
    #[cfg(target_os = "windows")]
    #[test]
    fn additional_browser_args_match_tauri_conf() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let args = conf["app"]["windows"][0]["additionalBrowserArgs"]
            .as_str()
            .expect("tauri.conf.json 主窗必须声明 additionalBrowserArgs");
        assert_eq!(args, crate::ADDITIONAL_BROWSER_ARGS);
    }
}
