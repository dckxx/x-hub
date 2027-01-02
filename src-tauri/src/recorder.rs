//! 截图 + GIF 区域录制：xcap 屏幕采集（Windows 走 WGC，GPU 加速）+ gif/color_quant 编码。
//!
//! 两个功能共用同一张全屏透明「选区层」（recorder-overlay）：拖拽框选，Esc 取消。
//! - 截图（shot）：框选松手直接采单帧存 PNG 到 数据根\captures\ 并复制剪贴板（不叠光标）；
//! - GIF 录制（record）：框选后设帧率/时长，逐帧采集写 PNG 临时文件，停止后两遍编码
//!   （NeuQuant 训练 256 色全局调色板 → 逐帧索引写出），光标经 Win32 GDI 逐帧叠加。
//!
//! 性能/内存要点（自 gif-recorder 分支移植时保留）：
//! - 录制帧写 PNG 临时文件（比裸 RGBA 省 90%+ 磁盘），内存只留帧路径表和有上限的调色板采样；
//! - 仅依赖 xcap/gif/color_quant 三个新增 crate，不捆绑 ffmpeg。
//!
//! 窗口约定（AGENTS.md 约定 41）：选区层启动期 init 预创建隐藏常驻（F1 要即时弹出）；
//! 控制条启动不预创建，首次开始录制时在后台线程（async 命令）按需建窗，建好后隐藏常驻复用
//! （2026-12-27 内存优化，隐藏 renderer 实测 ~11MB）。快捷键与命令都必须经 async 命令或
//! app.listen 回调进入（同步命令跑在主线程，现场建窗/操作窗口会互相阻塞死锁，与倒计时浮窗同一坑）。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};

/// 选区窗口 label（覆盖在目标显示器上，拖拽框选；截图与 GIF 录制共用）
pub const RECORDER_OVERLAY_LABEL: &str = "recorder-overlay";
/// 录制控制条窗口 label（录制中悬浮的计时 + 停止条）
pub const RECORDER_CONTROL_LABEL: &str = "recorder-control";
/// 收尾阶段事件：编码开始（控制条从「停止」切「编码中」，大文件编码耗时不至于看着像卡死）
const EV_ENCODING: &str = "recorder-encoding";
/// 编码进度（done/total 帧），控制条据此流动状态
const EV_ENCODING_PROGRESS: &str = "recorder-encoding-progress";
/// 收尾失败（控制条与主窗都要收到：前者收窗，后者 toast 报错）
const EV_ERROR: &str = "recorder-error";
/// 贴图窗口 label 前缀（pin-shot-0..PIN_WINDOW_COUNT-1，盯住功能）
pub const PIN_LABEL_PREFIX: &str = "pin-shot-";

/// 屏幕区域（物理像素、屏幕坐标）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// 选区模式：截图（框选松手直接出图）/ GIF 录制（框选后设参数再录）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayMode {
    Shot,
    Record,
}

impl OverlayMode {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "shot" => Ok(Self::Shot),
            "record" => Ok(Self::Record),
            _ => Err("未知的选区模式".into()),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Shot => "shot",
            Self::Record => "record",
        }
    }
}

/// 选区层唤起事件载荷：目标显示器物理原点/尺寸 + 本次模式 + 初始预选框。
/// 前端用它把 CSS 坐标换算成物理像素，按模式切换交互；hover 有值时选框直接
/// 预选为光标下的窗口（窗口自动识别，用户可调整/重选）。
#[derive(Debug, Clone, Serialize)]
struct OverlayShownPayload {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    mode: String,
    hover: Option<RecRegion>,
}

/// GIF 录制结果（返回给控制条窗口）
#[derive(Debug, Clone, Serialize)]
pub struct RecorderResult {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub frames: u64,
    pub duration_ms: u64,
    pub size_bytes: u64,
}

/// 截图结果（图已复制剪贴板，不落盘）
#[derive(Debug, Clone, Serialize)]
pub struct CaptureShotResult {
    pub width: u32,
    pub height: u32,
    pub size_bytes: u64,
}

/// 截图标注：一笔/一形 = 归一化坐标（相对选区左上角 0..1）。
/// - stroke：points 为轨迹点列（画笔）
/// - rect / ellipse：x/y/w/h 为包围盒（矩形 / 圆形标注）
/// 前端实时渲染预览，确认/钉住时交后端合成进成图。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureAnnotation {
    /// "stroke" | "rect" | "ellipse"
    pub kind: String,
    #[serde(default)]
    pub points: Vec<[f32; 2]>,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub w: f32,
    #[serde(default)]
    pub h: f32,
}

/// 贴图结果（图同时在剪贴板 + 钉屏展示）
#[derive(Debug, Clone, Serialize)]
pub struct PinShotResult {
    /// 贴图窗口序号（pin-shot-{slot}）
    pub slot: usize,
    /// 落盘路径（captures/pins，贴图窗口经 asset 协议渲染；关闭贴图时删除）
    pub path: String,
    pub width: u32,
    pub height: u32,
}

/// 贴图窗口池上限（slot 数）：贴图窗口**不预创建**（2026-11 内存优化，隐藏 renderer
/// 每个约 20–40MB），每个 slot 首次钉屏时按需建（ensure_pin_window）、建好后隐藏常驻
/// 复用，关闭贴图即释放 slot。全满时报错提示先关闭（不做自动回收最旧）。
pub const PIN_WINDOW_COUNT: usize = 3;

#[derive(Default)]
struct PinSlot {
    /// 本 slot 的贴图文件（None = 空闲）
    path: Option<String>,
    /// 已完成定位、允许前端「图片已解码」信号真正 show（防前端初次取图早于
    /// set_position/set_size 就把窗口显示在原位）。
    armed: bool,
}

#[derive(Default)]
pub struct PinState {
    /// 每个 slot 的贴图文件路径与显示就绪位（None = 空闲）
    slots: Mutex<Vec<PinSlot>>,
}

/// GIF 录制会话状态（全局托管）
#[derive(Default)]
pub struct RecorderState {
    pub inner: Mutex<Option<ActiveRecording>>,
    /// 窗口自动识别跟随锁：用户首次交互（拖框/调整/移动/标注）后置 true，
    /// hover 跟随线程看到即停（选框交还给用户手动控制）
    pub hover_locked: AtomicBool,
}

pub struct ActiveRecording {
    pub stop_flag: Arc<AtomicBool>,
    pub worker: Option<std::thread::JoinHandle<()>>,
    pub region: RecRegion,
    pub fps: u32,
    pub tmp_dir: PathBuf,
    pub frame_files: Arc<Mutex<Vec<PathBuf>>>,
    /// 每帧采集完成时刻（相对录制开始的 ms，与 frame_files 同序）：
    /// GIF delay 按相邻帧**实际间隔**写——WGC 采集耗时不可控，按理论帧率写 delay
    /// 会让播放速度被压缩几十倍（2026-10-30 实测 30s 录出 2s 的快放）
    pub frame_times: Arc<Mutex<Vec<u64>>>,
    pub samples: Arc<Mutex<Vec<u8>>>,
    pub started: Instant,
    pub frames: Arc<std::sync::atomic::AtomicU64>,
}

/// 截图 / 录屏产物目录：`recorder_save_dir`（设置 → 功能可改，空 = 默认 数据根\captures\）。
/// 自定义目录失效（被删/无权限）时回退默认，绝不因目录失效丢功能。
fn captures_dir() -> Result<PathBuf, String> {
    let configured = crate::config::load().recorder_save_dir;
    let dir = PathBuf::from(configured.trim());
    let dir = if configured.trim().is_empty() {
        crate::paths::data_root().join("captures")
    } else {
        match std::fs::create_dir_all(&dir) {
            Ok(()) => dir,
            Err(e) => {
                log::warn!("[GIF 录制] 自定义保存目录不可用（{e}），回退默认目录");
                let fallback = crate::paths::data_root().join("captures");
                std::fs::create_dir_all(&fallback).map_err(|e| format!("创建录制目录失败: {e}"))?;
                fallback
            }
        }
    };
    if dir == crate::paths::data_root().join("captures") {
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建录制目录失败: {e}"))?;
    }
    Ok(dir)
}

/// 调色板采样上限（像素数）。NeuQuant 在 samplefac=10 下足够；防止超长录制撑爆内存。
const SAMPLE_PIXEL_CAP: usize = 2_000_000;

// ---------------------------------------------------------------------------
// 窗口生命周期：选区层启动预创建；控制条首次录制时按需建（隐藏常驻复用）
// ---------------------------------------------------------------------------

/// 启动期只预创建选区层（lib.rs setup 调用，隐藏常驻；F1 必须即时弹出）。
/// 控制条不再预创建（2026-12-27 内存优化）：首次开始录制时由 `ensure_control_window`
/// 在后台线程按需建窗，建好后隐藏常驻复用。
pub fn init(app: &AppHandle) {
    if app.get_webview_window(RECORDER_OVERLAY_LABEL).is_none() {
        match tauri::WebviewWindowBuilder::new(
            app,
            RECORDER_OVERLAY_LABEL,
            // 轻量入口 recorder.html（P2 续，2026-10-31）：只挂 RecorderOverlay，
            // 不加载完整 SPA（内存优化，见 src/light/recorder.ts）
            tauri::WebviewUrl::App("recorder.html".into()),
        )
        .title("截图 / 录屏选区")
        .inner_size(800.0, 600.0) // 占位；每次唤起按目标显示器物理尺寸重设
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .visible(false)
        .shadow(false)
        .additional_browser_args(crate::ADDITIONAL_BROWSER_ARGS)
        // 关浏览器加速键（F5 / Ctrl+R / Ctrl+P…）：tauri 2.13 官方开关，建窗时生效；
        // 右键菜单 / DevTools 仍由 lockdown_webview 走 COM
        .browser_accelerator_keys(false)
        .build()
        {
            Ok(win) => {
                crate::lockdown_webview(&win);
                crate::win_taskbar::apply(&win);
            }
            Err(e) => log::warn!("[截图/录屏] 预创建选区层失败: {e}"),
        }
    }
    // 控制条与贴图窗口不预创建：控制条只在真正开始 GIF 录制时才需要（多数会话不录）；
    // 贴图窗口每次钉屏按需建（ensure_pin_window）。建好之后都隐藏常驻复用。
}

/// 按需创建 / 复用贴图窗口（pin-shot-{i}）。
/// 新建时等 pin.html 完成加载再返回——调用方紧接着 emit `pin-shot-shown`
/// 触发前端取图，页面监听还没注册就发会丢事件（表现为贴图空白）。
fn ensure_pin_window(app: &AppHandle, i: usize) -> Result<tauri::WebviewWindow, String> {
    let label = format!("{}{}", PIN_LABEL_PREFIX, i);
    if let Some(win) = app.get_webview_window(&label) {
        return Ok(win);
    }
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let tx = std::sync::Mutex::new(Some(tx));
    let win = tauri::WebviewWindowBuilder::new(
        app,
        &label,
        // 轻量入口 pin.html（P2 续，2026-10-31）：只挂 PinShotWindow，
        // 不加载完整 SPA（见 src/light/pin.ts）
        tauri::WebviewUrl::App("pin.html".into()),
    )
    .title("贴图")
    .inner_size(320.0, 240.0) // 占位；每次贴图按选区物理尺寸重设
    .decorations(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .resizable(false)
    .visible(false)
    .shadow(false)
    .additional_browser_args(crate::ADDITIONAL_BROWSER_ARGS)
    .browser_accelerator_keys(false) // 关 F5 / Ctrl+R 等浏览器加速键，见 lib.rs lockdown_webview 注释
    .on_page_load(move |_win, payload| {
        if payload.event() == tauri::webview::PageLoadEvent::Finished {
            if let Ok(mut guard) = tx.lock() {
                if let Some(tx) = guard.take() {
                    let _ = tx.send(());
                }
            }
        }
    })
    .build()
    .map_err(|e| format!("创建贴图窗口失败: {e}"))?;
    crate::lockdown_webview(&win);
    crate::win_taskbar::apply(&win);
    // 页面很轻（单图 + 关闭按钮），3s 兜底足够；超时也照常返回，最多丢一次事件
    let _ = rx.recv_timeout(std::time::Duration::from_secs(3));
    Ok(win)
}

/// 重挂 DWM「空 blur region」透明合成（2026-11-05 修「一按快捷键整屏都是黑的」）。
///
/// tao 只在**建窗时**给透明窗挂一次 `DwmEnableBlurBehindWindow`（空 region =
/// 整窗不做模糊、完全透明，桌面透出来）。而选区层每次唤起都要经历
/// 「解锁 resizable → 物理设位/设尺寸 → 锁回」+ ex-style 重建（win_taskbar::show），
/// 这些窗口操作会把 DWM 的透明状态冲掉：页面本身仍是透明的（遮罩/选框/提示条
/// 照常渲染），但窗口以**黑底**合成、桌面透不出来——表现为一按快捷键整屏漆黑，
/// 而截图产物正常（采帧前会先收窗再 BitBlt 真实屏幕）。show 与点击穿透切换
/// （写入/清除 WS_EX_LAYERED，同样动合成状态）之后各重挂一次即可自愈。
#[cfg(target_os = "windows")]
fn reapply_dwm_transparent(win: &tauri::WebviewWindow) {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmEnableBlurBehindWindow, DWM_BLURBEHIND, DWM_BB_BLURREGION, DWM_BB_ENABLE,
    };
    use windows_sys::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject};

    let Ok(h) = win.hwnd() else { return };
    unsafe {
        // 空 region（right < left）= 整窗透明，与 tao 建窗时的做法逐字一致
        let region = CreateRectRgn(0, 0, -1, -1);
        let bb = DWM_BLURBEHIND {
            dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
            fEnable: 1,
            hRgnBlur: region,
            fTransitionOnMaximized: 0,
        };
        let _ = DwmEnableBlurBehindWindow(h.0, &bb);
        DeleteObject(region);
    }
}

#[cfg(not(target_os = "windows"))]
fn reapply_dwm_transparent(_win: &tauri::WebviewWindow) {}

/// 收掉选区层：恢复点击（录制中曾开启穿透）+ 隐藏 + 反注册 Esc 热键 + 内存级别降档。
/// 同时 emit `recorder-overlay-hidden` 让前端立刻清掉选框/标注状态——窗口复用，
/// 若等下次 show 时的 shown 事件才清，旧状态会先渲染出来（闪一下上次的框）。
pub fn hide_overlay(app: &AppHandle) {
    unregister_esc_hotkey(app);
    if let Some(win) = app.get_webview_window(RECORDER_OVERLAY_LABEL) {
        let _ = win.set_ignore_cursor_events(false);
        let _ = win.hide();
    }
    let _ = app.emit_to(RECORDER_OVERLAY_LABEL, "recorder-overlay-hidden", ());
    crate::webview_mem::on_hidden(app, RECORDER_OVERLAY_LABEL);
}

// ---------------------------------------------------------------------------
// Esc 快捷取消（全局热键，动态注册）
// ---------------------------------------------------------------------------

/// 选区层显示期间全局注册 Esc：唤起选区层的 SetForegroundWindow 在前台锁定下
/// 可能没把键盘焦点真正落到 webview，前端 keydown 收不到 Esc（2026-10-31 实测）；
/// RegisterHotKey 不依赖焦点，且系统授予热键接收进程前台权，显示期间劫持 Esc
/// 正是截图流程的预期语义。收窗（hide_overlay）与开始录制（进入录制态，Esc 不再
/// 退出）时反注册，绝不常驻劫持。
///
/// ⚠️ 注册/反注册**必须脱离同步 emit 链**（spawn 到 async runtime）：global_shortcut
/// 的 register/unregister 要把请求发给插件的热键事件循环线程并等它完成，而
/// open_overlay/hide_overlay 常从 with_handler → emit → listen 的同步回调链进入——
/// 事件循环线程正阻塞在 handler 里等 emit 返回，再等它处理注册请求 = 互相等死
/// （2026-10-31 实测：按快捷键唤起选区层整应用卡死）。
const ESC_HOTKEY: &str = "Escape";

fn register_esc_hotkey(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // 已注册（重复唤起）幂等跳过；失败仅落日志（前端 keydown 仍是兜底）
        if crate::shortcut::is_shortcut_registered(&app, ESC_HOTKEY) {
            return;
        }
        if let Err(e) = crate::shortcut::register_toggle_shortcut(&app, ESC_HOTKEY) {
            log::warn!("[截图/录屏] 注册 Esc 快捷取消失败（前端按键兜底仍可用）: {e}");
        }
    });
}

fn unregister_esc_hotkey(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // 快速连按场景：hide 的反注册还在路上、选区层已被重新唤起——跳过，别把
        // 刚注册的 Esc 拆掉
        let visible = app
            .get_webview_window(RECORDER_OVERLAY_LABEL)
            .map(|w| w.is_visible().unwrap_or(false))
            .unwrap_or(false);
        if visible {
            return;
        }
        if crate::shortcut::is_shortcut_registered(&app, ESC_HOTKEY) {
            if let Err(e) = crate::shortcut::unregister_toggle_shortcut(&app, ESC_HOTKEY) {
                log::warn!("[截图/录屏] 反注册 Esc 失败: {e}");
            }
        }
    });
}

/// 广播录制收尾事件（控制条切状态，主窗出 toast；两窗都订阅，必须用全局 emit）。
/// 旧实现只 emit_to("main")，控制条永远收不到 done——到限自停时它只能靠自己的
/// stop() 失败返回，界面停在「停止」态直到编码结束才被强收。
fn emit_recorder(app: &AppHandle, event: &str, payload: impl Serialize + Clone) {
    let _ = app.emit(event, payload);
}

/// 收尾失败：**先广播错误再收控制条**。
///
/// 控制条收到 `recorder-error` 会切「保存失败」态并自己在 5s 后收窗；主窗同时弹 toast。
/// 6s 后这里再兜底收一次（控制条没监听/前端异常时的残留）。顺序不能反：旧实现先
/// hide_control 再 emit，控制条的失败态永远来不及显示，看起来就是「控制条闪一下没了」。
fn fail_with_toast(app: &AppHandle, msg: String) {
    emit_recorder(app, EV_ERROR, msg);
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(6));
        hide_control(&app);
    });
}

/// 收掉控制条（复用窗口，只 hide 不 destroy）
fn hide_control(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(RECORDER_CONTROL_LABEL) {
        let _ = win.hide();
    }
    crate::webview_mem::on_hidden(app, RECORDER_CONTROL_LABEL);
}

// ---------------------------------------------------------------------------
// 选区层唤起
// ---------------------------------------------------------------------------

/// 唤起选区覆盖层（覆盖光标所在显示器；截图与 GIF 录制共用，按 mode 切换前端交互）。
/// 必须 async 命令或 app.listen 回调进入：同步命令跑在主线程，窗口操作会互相阻塞死锁。
pub fn open_overlay(app: &AppHandle, mode: OverlayMode) -> Result<(), String> {
    {
        let state = app.state::<RecorderState>();
        let mut guard = state.inner.lock().map_err(|e| e.to_string())?;
        if guard.is_some() {
            // 死会话自愈：采集线程已退出（到限/panic/找不到显示器等）而 stop 没被调用的
            // 残留——worker 已 finished 就地清掉，别让「正在录制中」把快捷键永久堵死
            //（到限主收尾已移入采集线程，这里是 panic 等异常路径的兜底）
            let worker_done = guard
                .as_ref()
                .and_then(|rec| rec.worker.as_ref())
                .map(|w| w.is_finished())
                .unwrap_or(true);
            if worker_done {
                if let Some(rec) = guard.take() {
                    if let Some(w) = rec.worker {
                        let _ = w.join();
                    }
                    let _ = std::fs::remove_dir_all(&rec.tmp_dir);
                    log::warn!("[截图/录屏] 检测到未收尾的死录制会话，已自动清理");
                }
            } else {
                return Err("正在录制中，请先停止".to_string());
            }
        }
    }

    // macOS 上屏幕录制是 TCC 权限：没授权时采集必失败，提前给出可操作提示，
    // 而不是让用户框完选才看到「保存失败」（非 macOS 恒为 true）
    if !crate::macos::screen_capture_allowed() {
        log::warn!("[截图/录屏] 未授予「屏幕录制」权限，已中止");
        return Err(
            "需要在「系统设置 → 隐私与安全性 → 屏幕录制」中允许 x-hub，授权后重启应用"
                .to_string(),
        );
    }

    // 目标显示器：光标所在显示器；取不到光标则退回主显示器
    let mon = monitor_under_cursor()
        .or_else(primary_monitor)
        .ok_or("未找到可用显示器")?;
    // 原点/尺寸统一取**物理像素**：Windows 上 xcap 原样即物理；mac 上 xcap 的
    // x/y/width/height 是 CGDisplayBounds 的 CG 逻辑点，须 ×scale（mon_rect_physical）
    let (mx, my, mwi, mhi) = mon_rect_physical(&mon);
    let (mw, mh) = (mwi as u32, mhi as u32);

    let Some(win) = app.get_webview_window(RECORDER_OVERLAY_LABEL) else {
        return Err("选区窗口未就绪，请重启应用".to_string());
    };
    // 先按逻辑坐标创建（init），再改用物理坐标铺满目标显示器（上方已统一物理口径；
    // HiDPI 下 builder 的 inner_size/position 是逻辑值，直接传会错位）。
    // resizable(false) 会把 min/max 锁死、后续 set_size 被 WM_GETMINMAXINFO 静默钳制
    // （notify.rs::apply_size 同坑）：临时解锁 → 物理尺寸 → 锁回。
    let _ = win.set_resizable(true);
    let _ = win.set_position(tauri::Position::Physical(tauri::PhysicalPosition::new(mx, my)));
    let _ = win.set_size(tauri::Size::Physical(tauri::PhysicalSize::new(mw, mh)));
    let _ = win.set_resizable(false);
    // 通知选区窗口目标显示器原点/尺寸与本次模式（前端换算 CSS↔物理、切换交互）。
    // **先 emit 再 show**：组件收到即重置选框状态，窗口可见时渲染的就是干净状态
    //（show 在前的话，事件到达前的间隙会把上次会话的旧选框渲染出来——闪框）。
    // hover = 光标下窗口的初始预选框（窗口自动识别）
    let hover = window_rect_under_cursor(app);
    let _ = app.emit_to(
        RECORDER_OVERLAY_LABEL,
        "recorder-overlay-shown",
        OverlayShownPayload {
            x: mx,
            y: my,
            width: mw,
            height: mh,
            mode: mode.as_str().to_string(),
            hover,
        },
    );
    crate::webview_mem::on_shown(app, RECORDER_OVERLAY_LABEL);
    crate::win_taskbar::show(&win);
    let _ = win.set_focus();
    // 唤起链上的设尺寸/ex-style 重建会冲掉 tao 建窗时挂的 DWM 透明——show 之后重挂，
    // 否则窗口以黑底合成、桌面透不出来（整屏黑，见 reapply_dwm_transparent 注释）
    reapply_dwm_transparent(&win);
    // 全局注册 Esc 快捷取消（收窗/开录时反注册，见 register_esc_hotkey 注释）
    register_esc_hotkey(app);
    // 窗口自动识别跟随：用户首次交互前，光标切到别的窗口时选框自动跟随
    // （Windows 走 Win32 枚举，macOS 走 xcap::Window::all）
    {
        let state = app.state::<RecorderState>();
        state.hover_locked.store(false, Ordering::Relaxed);
    }
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    spawn_hover_follow(app.clone(), RecRegion { x: mx, y: my, width: mw, height: mh });
    log::info!(
        "[截图/录屏] 选区层已显示（{}）：{}x{} @ ({},{})",
        mode.as_str(),
        mw,
        mh,
        mx,
        my
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// 命令
// ---------------------------------------------------------------------------

/// 唤起选区层（快捷键事件与标题栏按钮共用；mode = "shot" | "record"）
#[tauri::command]
pub async fn recorder_open_overlay(app: AppHandle, mode: String) -> Result<(), String> {
    open_overlay(&app, OverlayMode::parse(&mode)?)
}

/// 收起选区层（Esc 取消；只是隐藏，窗口复用）
#[tauri::command]
pub async fn recorder_close_overlay(app: AppHandle) -> Result<(), String> {
    hide_overlay(&app);
    Ok(())
}

/// 选区裁剪到所在显示器边界（截图与录制共用）：xcap 采集参数不允许越界。
/// 入参/返回均为**全局物理像素**（RecRegion 语义）；显示器物理矩形由
/// mon_rect_physical 统一口径（Windows 原样，mac 逻辑点 ×scale）。
fn clamp_and_clip_region(region: RecRegion) -> Option<RecRegion> {
    let width = region.width.clamp(16, 7680);
    let height = region.height.clamp(16, 7680);
    let mon = find_monitor(region.x, region.y)?;
    let (mx, my, mw, mh) = mon_rect_physical(&mon);
    let rx = (region.x - mx).max(0);
    let ry = (region.y - my).max(0);
    let w = (width as i32).min(mw - rx).max(16) as u32;
    let h = (height as i32).min(mh - ry).max(16) as u32;
    Some(RecRegion { x: mx + rx, y: my + ry, width: w, height: h })
}

/// 采屏内核：收窗 → 等 DWM → 采单帧 → 合成标注 → PNG 字节。
/// 截图与贴图共用（两者都是「此刻的屏幕 + 标注」成图进剪贴板）。
fn capture_png_bytes(app: &AppHandle, region: RecRegion, annotations: &[CaptureAnnotation]) -> Result<(Vec<u8>, u32, u32), String> {
    let region = clamp_and_clip_region(region).ok_or("选区不在任何显示器内")?;

    hide_overlay(app);
    std::thread::sleep(Duration::from_millis(120));

    let mut rgba = gdi_capture_region(&region)?;
    draw_annotations(&mut rgba, region.width, region.height, annotations);

    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_raw(region.width, region.height, rgba)
        .ok_or("图像缓冲区尺寸不匹配")?
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|e| format!("编码 PNG 失败: {e}"))?;
    Ok((png.into_inner(), region.width, region.height))
}

/// 采屏后复制剪贴板的公共尾（截图/贴图共用；清自写指纹让它正常进剪贴板历史）
fn copy_png_to_clipboard(png_bytes: &[u8]) -> Result<(), String> {
    crate::clipboard::set_clipboard_image_bytes(png_bytes)?;
    crate::clipboard::clear_self_set_fingerprint();
    Ok(())
}

/// 截图：框选区域采单帧（不叠光标，画面干净），标注合成进成图，
/// 内存编码 PNG **直接复制剪贴板，不落盘**。
#[tauri::command]
pub async fn recorder_capture_shot(
    app: AppHandle,
    region: RecRegion,
    annotations: Vec<CaptureAnnotation>,
) -> Result<CaptureShotResult, String> {
    let (png_bytes, width, height) = capture_png_bytes(&app, region, &annotations)?;
    let size_bytes = png_bytes.len() as u64;

    // 复制剪贴板（不落盘——截图是一次性传递产物，钉住走 pins 另有其文件）
    let clip_err = match copy_png_to_clipboard(&png_bytes) {
        Ok(()) => None,
        Err(e) => {
            log::warn!("[截图] 复制剪贴板失败: {e}");
            Some(e)
        }
    };

    // 反馈走主窗轻 toast（不再右下角系统通知）；主窗隐藏时 toast 不可见，剪贴板已就位即可
    let message = match &clip_err {
        None => "截图已复制到剪贴板".to_string(),
        Some(e) => format!("截图复制失败：{e}"),
    };
    let _ = app.emit_to(
        "main",
        "shot-done",
        serde_json::json!({
            "message": message,
            "size_bytes": size_bytes,
            "width": width,
            "height": height,
        }),
    );
    log::info!(
        "[截图] {} {}x{} {:.1} KB（{} 个标注）",
        if clip_err.is_some() { "剪贴板失败" } else { "已复制" },
        width,
        height,
        size_bytes as f64 / 1024.0,
        annotations.len()
    );
    Ok(CaptureShotResult {
        width,
        height,
        size_bytes,
    })
}

/// 贴图（盯住）：截图同款采屏 + 复制剪贴板，图**落盘 captures/pins**（asset 协议渲染，
/// 关闭贴图时删除）并钉到选区原位置置顶显示，可拖动、随时参考。
#[tauri::command]
pub async fn recorder_pin_shot(
    app: AppHandle,
    region: RecRegion,
    annotations: Vec<CaptureAnnotation>,
) -> Result<PinShotResult, String> {
    let pinned = clamp_and_clip_region(region).ok_or("选区不在任何显示器内")?;
    let (png_bytes, width, height) = capture_png_bytes(&app, region, &annotations)?;

    // 找空闲 slot（全满报错，提示先关闭）
    let state = app.state::<PinState>();
    let mut slots = state.slots.lock().map_err(|e| e.to_string())?;
    if slots.len() < PIN_WINDOW_COUNT {
        slots.resize_with(PIN_WINDOW_COUNT, PinSlot::default);
    }
    let Some(slot) = slots.iter().position(|s| s.path.is_none()) else {
        return Err(format!("贴图已达 {PIN_WINDOW_COUNT} 张上限，先关闭一些再试"));
    };

    // 落盘 pins（asset 协议渲染源；关闭贴图时删除）。文件名带毫秒：同一秒内关闭后
    // 立刻重钉同一 slot 不能复用同一个路径——前端按路径判断「同一张图不重载」，
    // 复用路径会读到旧文件的缓存。另加尝试序号兜底同毫秒碰撞。
    let pins_dir = crate::paths::data_root().join("captures").join("pins");
    std::fs::create_dir_all(&pins_dir).map_err(|e| format!("创建贴图目录失败: {e}"))?;
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S_%3f").to_string();
    let mut path = pins_dir.join(format!("pin_{stamp}_{slot}.png"));
    let mut seq = 1u32;
    while path.exists() {
        path = pins_dir.join(format!("pin_{stamp}_{slot}_{seq}.png"));
        seq += 1;
    }
    std::fs::write(&path, &png_bytes).map_err(|e| format!("写入贴图文件失败: {e}"))?;

    // 定位窗口到选区原位置（物理像素；resizable(false) 的 set_size 钳制坑同选区层）
    let label = format!("{}{}", PIN_LABEL_PREFIX, slot);
    let path_str = path.to_string_lossy().into_owned();
    slots[slot] = PinSlot { path: Some(path_str.clone()), armed: false };
    // 建窗可能耗几百毫秒（页面加载还要等），先放锁，别把 PinState 锁在窗口创建期间
    drop(slots);
    let win = match ensure_pin_window(&app, slot) {
        Ok(w) => w,
        Err(e) => {
            // 回滚 slot 占用并删除落盘文件
            let st = app.state::<PinState>();
            if let Ok(mut slots) = st.slots.lock() {
                if let Some(s) = slots.get_mut(slot) {
                    if s.path.as_deref() == Some(path_str.as_str()) {
                        *s = PinSlot::default();
                    }
                }
            }
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
    };
    let _ = win.set_resizable(true);
    let _ = win.set_position(tauri::Position::Physical(tauri::PhysicalPosition::new(
        pinned.x,
        pinned.y,
    )));
    let _ = win.set_size(tauri::Size::Physical(tauri::PhysicalSize::new(width, height)));
    let _ = win.set_resizable(false);

    // 定位完成才 armed：新窗构建期间页面就可能执行 onMounted 取图，前端过早的
    // reveal 会等这里把所有几何设完，避免在原位以外的位置/旧尺寸闪一下。
    {
        let st = app.state::<PinState>();
        if let Ok(mut slots) = st.slots.lock() {
            if let Some(s) = slots.get_mut(slot) {
                if s.path.as_deref() == Some(path_str.as_str()) {
                    s.armed = true;
                }
            }
        };
    }
    crate::webview_mem::on_shown(&app, &label);
    // 关键顺序：先让隐藏的贴图窗口取图并在前端解码，完成后再调 recorder_pin_reveal
    // 真正 show 窗口。旧流程是 show 之后才 emit 事件，事件里还先清空 src 再设新图——
    // 窗口会先露出空帧/上一张旧图，过一两帧才换成新图，这就是「钉住时闪一下」。
    let _ = app.emit_to(&label, "pin-shot-shown", ());
    log::info!(
        "[贴图] 已准备 slot {slot}（待图片就绪后显示）: {}x{} @ ({},{}) {:.1} KB",
        width,
        height,
        pinned.x,
        pinned.y,
        png_bytes.len() as f64 / 1024.0
    );
    Ok(PinShotResult {
        slot,
        path: path.to_string_lossy().into_owned(),
        width,
        height,
    })
}

/// 贴图图片加载/解码完成（PinShotWindow 的 img @load 调）：此时才真正 show 窗口。
/// 若前端新窗的初次取图早于定位完成（armed=false），异步等待 recorder_pin_shot 的
/// 几何定位与 armed 标记，最多等 4s（与 ensure_pin_window 的 3s 兜底相邻）。
#[tauri::command]
pub async fn recorder_pin_reveal(window: tauri::WebviewWindow) -> Result<(), String> {
    let app = window.app_handle().clone();
    let slot = window
        .label()
        .strip_prefix(PIN_LABEL_PREFIX)
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or_else(|| format!("窗口 {} 不是贴图窗口", window.label()))?;
    if slot >= PIN_WINDOW_COUNT {
        return Err("贴图序号越界".into());
    }
    let mut ready = false;
    for _ in 0..400 {
        {
            let state = app.state::<PinState>();
            let slots = state.slots.lock().map_err(|e| e.to_string())?;
            match slots.get(slot) {
                // 已关闭/回滚：不要显示
                None | Some(PinSlot { path: None, .. }) => return Ok(()),
                Some(s) if s.armed => {
                    ready = true;
                }
                Some(_) => {}
            }
        }
        if ready {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    if !ready {
        return Ok(());
    }
    let label = window.label().to_string();
    // show 前后的窗口操作会冲掉 tao 建窗时的 DWM 透明，show 后再重挂一次；
    // show 前也先挂一次，尽量压掉首帧可能的黑底。
    reapply_dwm_transparent(&window);
    crate::webview_mem::on_shown(&app, &label);
    crate::win_taskbar::show(&window);
    reapply_dwm_transparent(&window);
    let _ = window.set_focus();
    crate::webview_focus::focus_webview(&app, &label);
    Ok(())
}

/// 贴图窗口取图：PinShotWindow 挂载后按自己的窗口拉取（拉取模式防 emit 早于监听）。
/// 返回**文件系统绝对路径**（前端 convertFileSrc 转换，勿在 Rust 侧拼 asset URL——
/// Windows 的 asset 协议是 http://asset.localhost/<encoded>，手写 asset:// 必坏）；
/// slot 引用保留到关闭贴图时统一删文件
#[tauri::command]
pub async fn recorder_pin_take(window: tauri::WebviewWindow) -> Result<String, String> {
    let app = window.app_handle().clone();
    let slot = window
        .label()
        .strip_prefix(PIN_LABEL_PREFIX)
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or_else(|| format!("窗口 {} 不是贴图窗口", window.label()))?;
    if slot >= PIN_WINDOW_COUNT {
        return Err("贴图序号越界".into());
    }
    let state = app.state::<PinState>();
    let slots = state.slots.lock().map_err(|e| e.to_string())?;
    let path = slots
        .get(slot)
        .and_then(|s| s.path.clone())
        .ok_or("该贴图窗口没有待显示的图")?;
    drop(slots);
    Ok(path)
}

/// 关闭贴图：清 slot + 删文件 + 收窗
#[tauri::command]
pub async fn recorder_pin_close(window: tauri::WebviewWindow) -> Result<(), String> {
    let app = window.app_handle().clone();
    let slot = match window
        .label()
        .strip_prefix(PIN_LABEL_PREFIX)
        .and_then(|s| s.parse::<usize>().ok())
    {
        Some(s) if s < PIN_WINDOW_COUNT => s,
        _ => return Ok(()),
    };
    let state = app.state::<PinState>();
    let mut slots = state.slots.lock().map_err(|e| e.to_string())?;
    if let Some(s) = slots.get_mut(slot) {
        s.armed = false;
        if let Some(path) = s.path.take() {
            let _ = std::fs::remove_file(&path);
        }
    }
    drop(slots);
    let _ = window.hide();
    crate::webview_mem::on_hidden(&app, window.label());
    log::info!("[贴图] 已关闭 slot {slot}");
    Ok(())
}

/// 标注合成：红色圆头笔画/形状画进 RGBA 帧。坐标是归一化（相对选区），按实际尺寸缩放；
/// 线宽随选区大小自适应（小区域不至于糊成一团，4K 全屏不至于细成发丝）。
/// kind：stroke = 画笔折线；rect = 矩形边框；ellipse = 圆形边框（参数方程步进）。
fn draw_annotations(rgba: &mut [u8], width: u32, height: u32, annotations: &[CaptureAnnotation]) {
    if annotations.is_empty() {
        return;
    }
    let (w, h) = (width as f32, height as f32);
    let lw = (w.min(h) / 220.0).round().clamp(2.0, 8.0) as i32; // 线宽（物理像素）
    let r = lw / 2;
    let (cr, cg, cb) = (0xF5u8, 0x45u8, 0x45u8); // 红

    let put_pixel = |rgba: &mut [u8], x: i32, y: i32| {
        if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
            return;
        }
        let fi = ((y as u32 * width + x as u32) * 4) as usize;
        // 不透明覆盖（屏幕内容本就 alpha=255）
        rgba[fi] = cr;
        rgba[fi + 1] = cg;
        rgba[fi + 2] = cb;
        rgba[fi + 3] = 255;
    };
    // 圆头端点/接点：以点为圆心填 r 半径实心圆
    let fill_dot = |rgba: &mut [u8], x: f32, y: f32| {
        let (cx, cy) = (x.round() as i32, y.round() as i32);
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy <= r * r {
                    put_pixel(rgba, cx + dx, cy + dy);
                }
            }
        }
    };
    // 两点间沿直线铺圆头点（stroke 线段 / 矩形边 / 椭圆弧共用）
    let line = |rgba: &mut [u8], x0: f32, y0: f32, x1: f32, y1: f32| {
        fill_dot(rgba, x1, y1);
        let steps = ((x1 - x0).abs().max((y1 - y0).abs()).ceil() as i32).max(1);
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            fill_dot(rgba, x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
        }
    };

    for a in annotations {
        match a.kind.as_str() {
            "stroke" => {
                let pts: Vec<(f32, f32)> = a
                    .points
                    .iter()
                    .map(|p| (p[0].clamp(0.0, 1.0) * w, p[1].clamp(0.0, 1.0) * h))
                    .collect();
                if pts.is_empty() {
                    continue;
                }
                // 单点 = 点一下，也画圆头
                fill_dot(rgba, pts[0].0, pts[0].1);
                for pair in pts.windows(2) {
                    let (x0, y0) = pair[0];
                    let (x1, y1) = pair[1];
                    line(rgba, x0, y0, x1, y1);
                }
            }
            "rect" | "ellipse" => {
                let x0 = a.x.clamp(0.0, 1.0) * w;
                let y0 = a.y.clamp(0.0, 1.0) * h;
                let x1 = (a.x + a.w).clamp(0.0, 1.0) * w;
                let y1 = (a.y + a.h).clamp(0.0, 1.0) * h;
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                if a.kind == "rect" {
                    // 四条边
                    line(rgba, x0, y0, x1, y0);
                    line(rgba, x1, y0, x1, y1);
                    line(rgba, x1, y1, x0, y1);
                    line(rgba, x0, y1, x0, y0);
                } else {
                    // 椭圆边框：参数方程步进，步数按周长取够密（相邻点距 ≤ r 保线条连续）
                    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
                    let (rx, ry) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
                    let steps = ((std::f32::consts::PI * (rx + ry)).ceil() as i32).clamp(64, 4096);
                    let mut prev = (cx + rx, cy);
                    for i in 1..=steps {
                        let t = i as f32 / steps as f32 * std::f32::consts::TAU;
                        let pt = (cx + rx * t.cos(), cy + ry * t.sin());
                        line(rgba, prev.0, prev.1, pt.0, pt.1);
                        prev = pt;
                    }
                }
            }
            _ => {}
        }
    }
}

/// 开始录制：选区层切录制态（红色边框 + 点击穿透）、后台采集线程、悬浮控制条。
/// fps 传 None 时读配置默认值（recorder_fps，设置 → 功能可改）——选区层不再逐次选择。
#[tauri::command]
pub async fn recorder_start(
    app: AppHandle,
    region: RecRegion,
    fps: Option<u32>,
    max_seconds: u32,
) -> Result<(), String> {
    // ---- 参数校验 ----
    let fps = fps
        .unwrap_or_else(|| crate::config::load().recorder_fps)
        .clamp(1, 60);
    let max_seconds = max_seconds.clamp(1, 300);
    let region = clamp_and_clip_region(region).ok_or("选区不在任何显示器内")?;

    let state = app.state::<RecorderState>();
    // ---- 第一段 lock：校验 + 建临时目录 + 组会话数据（不 spawn）----
    let (stop_flag, frame_files, frame_times, samples, sample_full, frames, tmp_dir) = {
        let guard = state.inner.lock().map_err(|e| e.to_string())?;
        if guard.is_some() {
            return Err("正在录制中，请先停止".to_string());
        }

        // ---- 临时文件 ----
        let rec_dir = captures_dir()?;
        let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
        let tmp_dir = rec_dir.join(format!(".tmp_{stamp}"));
        std::fs::create_dir_all(&tmp_dir).map_err(|e| format!("创建临时目录失败: {e}"))?;

        (
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(Vec::<PathBuf>::new())),
            Arc::new(Mutex::new(Vec::<u64>::new())),
            Arc::new(Mutex::new(Vec::<u8>::new())),
            Arc::new(AtomicBool::new(false)),
            Arc::new(std::sync::atomic::AtomicU64::new(0)),
            tmp_dir,
        )
    };

    // ---- 控制条按需建窗（2026-12-27 内存优化）----
    // 启动不再预创建控制条；首次录制开始时在 async 命令的后台线程建窗（约定 41①），
    // 建完等页面加载完成，后面紧接着 emit recorder-control-start 才不会丢事件。
    if let Err(e) = ensure_control_window(&app) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(e);
    }

    // ---- 通知前端切录制态（红框外置 4px 显示，屏幕可见、GIF 不入画）----
    // 选区层**保持显示**（用户要始终看得到录制范围）+ 点击穿透（不挡被录应用）；
    // 遮罩/把手/面板由前端 recording=true 隐藏。等 120ms 让红框外置渲染完成 +
    // DWM 合成，第一帧 BitBlt 才不会抓到跨界压在选区边缘上的旧框。
    let _ = app.emit_to(RECORDER_OVERLAY_LABEL, "recorder-started", region);
    if let Some(win) = app.get_webview_window(RECORDER_OVERLAY_LABEL) {
        let _ = win.set_ignore_cursor_events(true);
        // 点击穿透会写入 WS_EX_TRANSPARENT | WS_EX_LAYERED，同样会动 DWM 合成状态；
        // 录制态只剩红色边框、页面几乎全透明，不重挂的话 GIF 采到的就是黑底+红框
        reapply_dwm_transparent(&win);
    }
    std::thread::sleep(Duration::from_millis(120));
    // 录制态 Esc 不再退出选区层（停止走控制条）：反注册全局 Esc，还键于系统
    unregister_esc_hotkey(&app);
    // 录制态不再跟随窗口识别
    state.hover_locked.store(true, Ordering::Relaxed);

    // ---- 第二段 lock：spawn worker + 置会话（started 从此起算）----
    // 会话（rec）与采集线程必须持有**同一个 stop_flag Arc**（stop 命令置旗标、线程读它），
    // 其余帧表/临时目录同理共享；spawn 侧全部用 clone，原件进 rec。
    let started_at = Instant::now();
    let app_handle = app.clone();
    let th_region = region;
    let th_fps = fps;
    let th_max = max_seconds;
    let th_stop_flag = stop_flag.clone();
    let th_tmp_dir = tmp_dir.clone();
    let th_frame_files = frame_files.clone();
    let th_frame_times = frame_times.clone();
    let th_samples = samples.clone();
    let th_sample_full = sample_full.clone();
    let th_frames = frames.clone();
    let worker = std::thread::Builder::new()
        .name("gif-recorder".into())
        .spawn(move || {
            capture_loop(
                app_handle,
                th_region,
                th_fps,
                th_max,
                th_stop_flag,
                th_tmp_dir,
                th_frame_files,
                th_frame_times,
                th_samples,
                th_sample_full,
                th_frames,
                started_at,
            );
        })
        .map_err(|e| format!("启动采集线程失败: {e}"))?;
    {
        let mut guard = state.inner.lock().map_err(|e| e.to_string())?;
        // 防御性二次校验（两段锁之间有 120ms 窗口，前端 ▶ 双击可并发进两次 start）：
        // worker 已经 spawn 出去了——立即叫停并清理，别留一个跑到 max_seconds 的
        // 孤儿采集线程（白采几百 MB 临时帧）+ 泄漏临时目录
        if guard.is_some() {
            stop_flag.store(true, Ordering::SeqCst);
            let _ = worker.join();
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err("正在录制中，请先停止".to_string());
        }
        let rec = ActiveRecording {
            stop_flag,
            worker: Some(worker),
            region,
            fps,
            tmp_dir,
            frame_files,
            frame_times,
            samples,
            started: started_at,
            frames,
        };
        *guard = Some(rec);
    }

    // 控制条（按需建好后复用）：重定位到选区外侧后显示，并下发新会话重置事件
    // （含 max_seconds，控制条据此在到达时长上限时自动停止——旧实现只 break 不收尾，
    // 计时器继续走、状态停在录制中，用户还得手点一次停止）
    show_control_window(&app, &region);
    let _ = app.emit_to(
        RECORDER_CONTROL_LABEL,
        "recorder-control-start",
        serde_json::json!({ "max_seconds": max_seconds }),
    );

    log::info!(
        "GIF 录制开始: {}x{} @ ({},{}) fps={} max={}s",
        region.width,
        region.height,
        region.x,
        region.y,
        fps,
        max_seconds
    );
    Ok(())
}

/// 停止录制：停止采集线程，两遍编码 GIF，返回结果。
///
/// 收尾分两段：join 采集线程后**先广播 `recorder-encoding`**（控制条立刻从「停止」
/// 切到「编码中」并可显示进度），再把编码放进 blocking 线程池——大区域/长录制的
/// 编码可达几十秒，占着 async worker 会把控制条的 IPC 一起堵住，表现为「点完停止
/// 整个控制条定住、状态不流转」。任何失败路径都必须收控制条 + 广播错误，否则窗口
/// 会永远停在「停止」态（会话已 take，再点只会报「没有正在进行的录制」）。
#[tauri::command]
pub async fn recorder_stop(app: AppHandle) -> Result<RecorderResult, String> {
    // 会话 take 出来即释放状态锁（作用域块保证 Drop 发生在 await 之前）：
    // 到限自停的 finish_from_capture_thread 正在等这把锁，若持锁 join 会互相等死
    let rec = {
        let state = app.state::<RecorderState>();
        let mut guard = state.inner.lock().map_err(|e| e.to_string())?;
        let Some(rec) = guard.take() else {
            return Err("当前没有正在进行的录制".to_string());
        };
        rec
    };

    // 结束录制边框：恢复点击并隐藏选区窗口
    hide_overlay(&app);

    rec.stop_flag.store(true, Ordering::SeqCst);
    if let Some(worker) = rec.worker {
        let _ = worker.join();
    }

    let duration_ms = rec.started.elapsed().as_millis() as u64;
    let frames_count = rec.frames.load(Ordering::Relaxed);

    if frames_count == 0 {
        let _ = std::fs::remove_dir_all(&rec.tmp_dir);
        let msg = "未采集到任何帧，请重新录制".to_string();
        fail_with_toast(&app, msg.clone());
        return Err(msg);
    }

    // 收集数据（状态锁已在 join 前释放；编码耗时可观，不持任何锁）
    let samples = rec.samples.lock().map_err(|e| e.to_string())?.clone();
    let frame_files = rec.frame_files.lock().map_err(|e| e.to_string())?.clone();
    let frame_times = rec.frame_times.lock().map_err(|e| e.to_string())?.clone();
    let rec_dir = match captures_dir() {
        Ok(d) => d,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&rec.tmp_dir);
            fail_with_toast(&app, e.clone());
            return Err(e);
        }
    };
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
    let mut out_path = rec_dir.join(format!("gif_{stamp}.gif"));
    let mut n = 2;
    while out_path.exists() {
        out_path = rec_dir.join(format!("gif_{stamp}-{n}.gif"));
        n += 1;
    }

    // 控制条先切「编码中」，再开始耗时编码
    emit_recorder(
        &app,
        EV_ENCODING,
        serde_json::json!({ "frames": frames_count }),
    );

    // 两遍编码（PNG 逐帧解码，内存占用恒定）；delay 按每帧实际采集间隔写，速度忠实。
    // 放到 blocking 线程池，避免长时间占用 async worker（控制条/其他命令都被拖住）。
    let encode_region = rec.region;
    let encode_fps = rec.fps;
    let encode_out = out_path.clone();
    let encode_app = app.clone();
    let tmp_dir = rec.tmp_dir.clone();
    let encoded = tauri::async_runtime::spawn_blocking(move || {
        let progress = move |done: usize, total: usize| {
            let _ = encode_app.emit(
                EV_ENCODING_PROGRESS,
                serde_json::json!({ "done": done, "total": total }),
            );
        };
        let on_progress: &dyn Fn(usize, usize) = &progress;
        encode_gif(
            &frame_files,
            &frame_times,
            &encode_region,
            encode_fps,
            &samples,
            &encode_out,
            on_progress,
        )
    })
    .await;
    let encode_result = match encoded {
        Ok(r) => r,
        Err(e) => Err(format!("编码线程异常退出: {e}")),
    };

    if let Err(e) = encode_result {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        log::error!("[GIF 录制] 编码失败: {e}");
        fail_with_toast(&app, e.clone());
        return Err(e);
    }
    let size_bytes = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let result = RecorderResult {
        path: out_path.to_string_lossy().into_owned(),
        width: rec.region.width,
        height: rec.region.height,
        frames: frames_count,
        duration_ms,
        size_bytes,
    };

    // 主窗 toast（带「打开文件夹」）+ 控制条收窗；两边都靠事件同步状态
    emit_recorder(&app, "recorder-done", result.clone());
    hide_control(&app);
    log::info!(
        "GIF 录制完成: {} 帧, {:?}, {:.1} KB",
        frames_count,
        out_path,
        size_bytes as f64 / 1024.0
    );
    Ok(result)
}

/// 取消录制：丢弃数据，清理临时文件，收掉选区层与控制条
#[tauri::command]
pub async fn recorder_cancel(app: AppHandle) -> Result<(), String> {
    let state = app.state::<RecorderState>();
    let mut guard = state.inner.lock().map_err(|e| e.to_string())?;
    let Some(rec) = guard.take() else {
        return Ok(());
    };
    // 同 recorder_stop：join 前必须释放状态锁（防与到限自停收尾互等死锁）
    drop(guard);

    hide_overlay(&app);

    rec.stop_flag.store(true, Ordering::SeqCst);
    if let Some(worker) = rec.worker {
        let _ = worker.join();
    }
    let _ = std::fs::remove_dir_all(&rec.tmp_dir);
    hide_control(&app);
    log::info!("GIF 录制已取消，临时文件已清理");
    Ok(())
}

/// 在资源管理器中显示结果文件
#[tauri::command]
pub fn recorder_reveal(path: String) -> Result<(), String> {
    opener::reveal(&path).map_err(|e| format!("打开所在文件夹失败: {e}"))
}

// ---------------------------------------------------------------------------
// 采集循环
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn capture_loop(
    app: AppHandle,
    region: RecRegion,
    fps: u32,
    max_seconds: u32,
    stop_flag: Arc<AtomicBool>,
    tmp_dir: PathBuf,
    frame_files: Arc<Mutex<Vec<PathBuf>>>,
    frame_times: Arc<Mutex<Vec<u64>>>,
    samples: Arc<Mutex<Vec<u8>>>,
    sample_full: Arc<AtomicBool>,
    frames: Arc<std::sync::atomic::AtomicU64>,
    started: Instant,
) {
    // xcap Monitor 仅非 Windows 采集路径用（Windows 走 GDI BitBlt，见 gdi_capture_region）
    #[cfg(not(target_os = "windows"))]
    let mon = match find_monitor(region.x, region.y) {
        Some(m) => m,
        None => {
            log::error!("GIF 录制：找不到选区所在显示器，终止");
            return;
        }
    };
    let frame_interval = Duration::from_millis((1000 / fps.max(1)) as u64);
    let max_duration = Duration::from_secs(max_seconds as u64);
    let mut last_progress = Instant::now();

    // 写盘线程：PNG 压缩（哪怕 Fast）对 1080p 也要十几到几十 ms，放在采集线程里会直接
    // 顶掉 20fps 的 50ms 预算，而且耗时随画面复杂度波动 → 帧间隔忽长忽短，成品看着一卡一卡。
    // 采集只管抓屏（几 ms）并按节拍投递，写盘并行完成。
    //
    // 队列深度按**像素量**定而不是写死帧数：4K 区域单帧 RGBA 就 33MB，固定 3 帧的峰值
    // 内存能到 130MB，而 720p 单帧仅 3.7MB，固定 3 帧又太浅（容易反压采集线程）。
    // 预算 96MB，夹在 2..=6 帧之间：4K → 2 帧，1080p → 6 帧，720p → 6 帧。
    const WRITE_QUEUE_BUDGET: usize = 96 * 1024 * 1024;
    let frame_bytes = (region.width as usize)
        .saturating_mul(region.height as usize)
        .saturating_mul(4)
        .max(1);
    let write_queue = (WRITE_QUEUE_BUDGET / frame_bytes).clamp(2, 6);
    struct PendingFrame {
        rgba: Vec<u8>,
        /// 该帧采集完成的绝对时刻（相对录制开始 ms），编码时据此还原真实节奏
        ts_ms: u64,
    }
    let (frame_tx, frame_rx) = std::sync::mpsc::sync_channel::<PendingFrame>(write_queue);
    let writer_tmp = tmp_dir.clone();
    let writer_files = Arc::clone(&frame_files);
    let writer_times = Arc::clone(&frame_times);
    let writer_frames = Arc::clone(&frames);
    let (w, h) = (region.width, region.height);
    let writer = std::thread::spawn(move || {
        let mut n: u64 = 0;
        while let Ok(job) = frame_rx.recv() {
            n += 1;
            let path = writer_tmp.join(format!("{n:06}.png"));
            if save_frame_png(&path, &job.rgba, w, h) {
                if let Ok(mut ff) = writer_files.lock() {
                    ff.push(path);
                }
                if let Ok(mut ft) = writer_times.lock() {
                    ft.push(job.ts_ms);
                }
                writer_frames.fetch_add(1, Ordering::Relaxed);
            } else {
                log::warn!("GIF 录制：写帧 PNG 失败");
            }
        }
    });

    let mut timed_out = false;
    // 下一帧的绝对截止时刻：按累加而不是「本帧耗时后补 sleep」，避免每帧误差累积导致
    // 实际帧率漂到 17~18fps，也避免慢帧之后立刻补一帧造成节奏抖动。
    let mut next_at = Instant::now();
    while !stop_flag.load(Ordering::Relaxed) {
        if started.elapsed() >= max_duration {
            log::info!("GIF 录制达到最大时长，自动结束");
            timed_out = true;
            break;
        }

        // 采集：Windows 走 GDI BitBlt（几 ms/帧）；非 Windows 走 xcap。失败跳过本帧不中断
        let frame_rgba: Result<Vec<u8>, String> = {
            #[cfg(target_os = "windows")]
            { gdi_capture_region(&region) }
            #[cfg(not(target_os = "windows"))]
            {
                xcap_capture_physical(&mon, &region)
                    .map(|img| img.into_raw())
                    .map_err(|e| format!("屏幕采集失败: {e}"))
            }
        };
        match frame_rgba {
            // 光标叠加只在 Windows 上就地改缓冲区（macOS 上 mut 会 unused）
            #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
            Ok(mut rgba) => {
                // 叠加鼠标光标（Windows）
                #[cfg(target_os = "windows")]
                draw_cursor(&mut rgba, region.width, region.height, region.x, region.y);

                // 调色板采样：隔 8 个像素取 1 个，封顶后停止
                if !sample_full.load(Ordering::Relaxed) {
                    let mut s = samples.lock().unwrap_or_else(|e| e.into_inner());
                    for px in rgba.chunks_exact(4).step_by(8) {
                        if s.len() >= SAMPLE_PIXEL_CAP * 4 {
                            sample_full.store(true, Ordering::Relaxed);
                            break;
                        }
                        s.extend_from_slice(&px[..4]);
                    }
                }

                // 时间戳取「抓屏完成」而非「PNG 写完」：写盘耗时不进帧时间，
                // 否则压缩耗时的波动会被当成真实帧间隔写进 GIF delay。
                let ts_ms = started.elapsed().as_millis() as u64;
                if frame_tx.send(PendingFrame { rgba, ts_ms }).is_err() {
                    break; // 写盘线程异常退出，停止本轮采集
                }
            }
            Err(e) => log::warn!("GIF 录制：采集帧失败: {e}"),
        }

        // 进度事件（约每 500ms）。带 max_seconds：控制条到达上限时自动触发停止
        if last_progress.elapsed() >= Duration::from_millis(500) {
            last_progress = Instant::now();
            let _ = app.emit_to(
                RECORDER_CONTROL_LABEL,
                "recorder-progress",
                serde_json::json!({
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                    "frames": frames.load(Ordering::Relaxed),
                    "fps": fps,
                    "max_seconds": max_seconds,
                }),
            );
        }

        // 帧率节拍：睡到本帧截止时刻；已经落后超过一帧则重新对齐，不追帧补拍
        next_at += frame_interval;
        let now = Instant::now();
        if next_at > now {
            std::thread::sleep(next_at - now);
        } else if now.duration_since(next_at) > frame_interval {
            next_at = now;
        }
    }
    // 关队列并等写盘线程把剩余帧落盘，保证随后编码看到的帧表完整
    drop(frame_tx);
    let _ = writer.join();
    log::info!("GIF 录制采集线程结束：{} 帧", frames.load(Ordering::Relaxed));

    // 到限收尾**在本线程内直接完成**（take 会话 → 编码 → emit → 收窗），
    // 不等控制条调 stop——控制条窗口隐藏/失焦时定时器被节流，可能永远不调，
    // 会话状态 Some 残留，之后每次快捷键都被「正在录制中」拦死（实测踩过）。
    if timed_out {
        finish_from_capture_thread(
            &app,
            region,
            fps,
            started,
            &tmp_dir,
            &frame_files,
            &frame_times,
            &samples,
            &frames,
            &stop_flag,
        );
    }
}

/// 单帧写 PNG：Fast 压缩 + Sub 滤波。image 默认是最高压缩，1080p 单帧可达几十 ms，
/// 是录制掉帧的主因之一；Fast 体积约大 30~60%，但编码耗时降到几 ms 级。
fn save_frame_png(path: &std::path::Path, rgba: &[u8], w: u32, h: u32) -> bool {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::ImageEncoder;
    let Ok(file) = std::fs::File::create(path) else { return false };
    let enc = PngEncoder::new_with_quality(file, CompressionType::Fast, FilterType::Sub);
    enc.write_image(rgba, w, h, image::ExtendedColorType::Rgba8).is_ok()
}

/// 到限自停的线程内收尾：take 会话 → 两遍编码 → emit done → 收选区层与控制条。
/// **不能 join 自己**（会死锁）——worker handle 留在已 take 出的会话里随它去（线程即将 return）。
/// 若 take 落空（用户恰在此刻点了停止、stop 命令先拿走会话）：直接返回，由 stop 命令
/// 负责收尾（它 join 本线程——我们马上 return，无死锁）。
#[allow(clippy::too_many_arguments)]
fn finish_from_capture_thread(
    app: &AppHandle,
    region: RecRegion,
    fps: u32,
    started: Instant,
    tmp_dir: &std::path::Path,
    frame_files: &Arc<Mutex<Vec<PathBuf>>>,
    frame_times: &Arc<Mutex<Vec<u64>>>,
    samples: &Arc<Mutex<Vec<u8>>>,
    frames: &Arc<std::sync::atomic::AtomicU64>,
    stop_flag: &Arc<AtomicBool>,
) {
    // 抢会话：只清自己的（Arc 指针比对，防误伤并发中的新会话）
    {
        let state = app.state::<RecorderState>();
        let Ok(mut guard) = state.inner.lock() else { return };
        match guard.as_ref() {
            Some(rec) if Arc::ptr_eq(&rec.stop_flag, stop_flag) => {
                guard.take();
            }
            _ => return,
        }
    }

    let frames_count = frames.load(Ordering::Relaxed);
    let duration_ms = started.elapsed().as_millis() as u64;
    if frames_count == 0 {
        let _ = std::fs::remove_dir_all(tmp_dir);
        hide_overlay(app);
        hide_control(app);
        log::warn!("[GIF 录制] 到限自停但 0 帧，已清理");
        return;
    }
    let samples = samples.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let frame_files = frame_files.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let frame_times = frame_times.lock().unwrap_or_else(|e| e.into_inner()).clone();

    let Ok(rec_dir) = captures_dir() else {
        // 保存目录不可用（磁盘满/权限）：会话已 take，必须照常收尾——否则选区层
        // 停在点击穿透的录制态、Esc 已反注册，用户无从退出
        let _ = std::fs::remove_dir_all(tmp_dir);
        hide_overlay(app);
        fail_with_toast(app, "保存目录不可用，本次录制已丢弃".to_string());
        crate::notify::show_notice(app, "info", "GIF 录制失败", "保存目录不可用，本次录制已丢弃");
        return;
    };
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
    let mut out_path = rec_dir.join(format!("gif_{stamp}.gif"));
    let mut n = 2;
    while out_path.exists() {
        out_path = rec_dir.join(format!("gif_{stamp}-{n}.gif"));
        n += 1;
    }
    // 控制条切「编码中」（到限自停时用户可能已看到自己的 stop() 报错，靠这条事件纠回）
    emit_recorder(app, EV_ENCODING, serde_json::json!({ "frames": frames_count }));
    let progress = |done: usize, total: usize| {
        let _ = app.emit(
            EV_ENCODING_PROGRESS,
            serde_json::json!({ "done": done, "total": total }),
        );
    };
    let on_progress: &dyn Fn(usize, usize) = &progress;
    if let Err(e) = encode_gif(
        &frame_files,
        &frame_times,
        &region,
        fps,
        &samples,
        &out_path,
        on_progress,
    ) {
        log::error!("[GIF 录制] 到限自停编码失败: {e}");
        let _ = std::fs::remove_dir_all(tmp_dir);
        hide_overlay(app);
        fail_with_toast(app, e.clone());
        crate::notify::show_notice(app, "info", "GIF 录制失败", &e);
        return;
    }
    let size_bytes = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
    let _ = std::fs::remove_dir_all(tmp_dir);

    let result = RecorderResult {
        path: out_path.to_string_lossy().into_owned(),
        width: region.width,
        height: region.height,
        frames: frames_count,
        duration_ms,
        size_bytes,
    };
    // 主窗轻 toast（带「打开文件夹」）承担完成反馈；控制条也收 done 事件切已保存态再收起
    emit_recorder(app, "recorder-done", result.clone());
    hide_overlay(app);
    hide_control(app);
    log::info!(
        "[GIF 录制] 到限自停完成: {} 帧, {:?}, {:.1} KB",
        frames_count,
        out_path,
        size_bytes as f64 / 1024.0
    );
}

// ---------------------------------------------------------------------------
// GIF 两遍编码
// ---------------------------------------------------------------------------

/// 相邻帧间隔(ms) → GIF delay（单位 1/100 秒）。GIF delay 字段上限 255（2.55s），
/// 超长间隔（卡顿/截图间隙）由调用方拆成重复帧铺完——按 250 一片，保证总时长忠实。
fn delay_cs_for_interval(interval_ms: u64) -> u16 {
    ((interval_ms as f64 / 10.0).round() as u64).clamp(1, 250) as u16
}

/// 播放用 delay：抓屏抖动的 ±10% 归一到理论帧长，超出才按实际间隔写。
///
/// GIF delay 只有 10ms 粒度，20fps（理论 5cs）下抓屏时间在 45~55ms 之间抖动时，
/// 会写成 4cs/5cs/6cs 交替 —— 肉眼看就是一卡一卡。真正掉帧（间隔明显超过一帧）
/// 仍按实际值，保证总时长不被压缩成快放。
fn playback_delay_cs(interval_ms: u64, nominal_ms: u64) -> u16 {
    let nominal_ms = nominal_ms.max(1);
    if interval_ms.abs_diff(nominal_ms) * 10 <= nominal_ms {
        delay_cs_for_interval(nominal_ms)
    } else {
        delay_cs_for_interval(interval_ms)
    }
}

#[cfg(test)]
mod delay_tests {
    use super::{delay_cs_for_interval, playback_delay_cs};

    #[test]
    fn delay_matches_real_interval() {
        assert_eq!(delay_cs_for_interval(100), 10); // 10fps
        assert_eq!(delay_cs_for_interval(33), 3); // 30fps
        assert_eq!(delay_cs_for_interval(7), 1); // 下限 1
        assert_eq!(delay_cs_for_interval(0), 1);
    }

    #[test]
    fn jitter_within_ten_percent_of_frame_is_normalized() {
        // 20fps 名义 50ms：45~55ms 都写 5cs，避免 4/5/6cs 交替造成的视觉卡顿
        assert_eq!(playback_delay_cs(45, 50), 5);
        assert_eq!(playback_delay_cs(50, 50), 5);
        assert_eq!(playback_delay_cs(55, 50), 5);
        assert_eq!(playback_delay_cs(44, 50), 4);
        // 明显掉帧仍按真实间隔，防止快放
        assert_eq!(playback_delay_cs(90, 50), 9);
        assert_eq!(playback_delay_cs(20, 50), 2);
    }

    #[test]
    fn long_interval_capped_for_repeat_split() {
        // 2s → 200cs（>2.55s 的由调用方拆重复帧，这里只验 250 封顶）
        assert_eq!(delay_cs_for_interval(2_000), 200);
        assert_eq!(delay_cs_for_interval(9_999), 250);
    }
}

fn encode_gif(
    frame_files: &[PathBuf],
    frame_times: &[u64],
    region: &RecRegion,
    fps: u32,
    samples: &[u8],
    out_path: &std::path::Path,
    // 编码进度回调（已完成帧数、总帧数）：大文件编码耗时长，控制条据此显示进度
    on_progress: &dyn Fn(usize, usize),
) -> Result<(), String> {
    let w = region.width as u16;
    let h = region.height as u16;

    if frame_files.is_empty() {
        return Err("没有可编码的帧".to_string());
    }
    if samples.is_empty() {
        return Err("没有调色板采样数据".to_string());
    }

    // 第一遍：NeuQuant 训练全局 256 色板
    let nq = color_quant::NeuQuant::new(10, 256, samples);
    let palette = nq.color_map_rgb();

    let out_file = std::fs::File::create(out_path).map_err(|e| format!("创建 GIF 文件失败: {e}"))?;
    let mut enc = gif::Encoder::new(out_file, w, h, &palette).map_err(|e| format!("初始化 GIF 编码器失败: {e}"))?;
    enc.set_repeat(gif::Repeat::Infinite).map_err(|e| format!("设置循环失败: {e}"))?;

    // RGB -> 调色板索引缓存（屏幕内容颜色重复度高，命中率高）。
    // 上限防极端花屏/噪声画面把唯一色数撑到无界（每条 ~48B，百万色 ≈ 上百 MB）：
    // 超限整表清空重建，内存恒定；正常录屏唯一色数千~万级，远摸不到
    const INDEX_CACHE_CAP: usize = 262_144;
    let mut cache: std::collections::HashMap<u32, u8> = std::collections::HashMap::with_capacity(65536);

    // 每帧 delay = 与下一帧的**实际间隔**（时间戳缺项/错位时回退理论帧率，宁快不错乱）。
    // 间隔超 2.5s 拆重复帧铺完（GIF 单帧 delay 上限 2.55s），总时长与录制节奏一致
    let nominal_ms = (1000 / fps.max(1)) as u64;
    let fallback_cs = delay_cs_for_interval(nominal_ms);

    for (i, path) in frame_files.iter().enumerate() {
        let img = image::open(path)
            .map_err(|e| format!("读取帧图片失败 {}: {e}", path.display()))?
            .into_rgba8();
        let buf = img.as_raw();

        let mut indices = Vec::with_capacity(buf.len() / 4);
        for px in buf.chunks_exact(4) {
            // 忽略 alpha（屏幕内容不透明），按 RGB 缓存索引
            let key = ((px[0] as u32) << 16) | ((px[1] as u32) << 8) | px[2] as u32;
            let idx = match cache.get(&key) {
                Some(&v) => v,
                None => {
                    if cache.len() >= INDEX_CACHE_CAP {
                        cache.clear();
                    }
                    let v = nq.index_of(px) as u8;
                    cache.insert(key, v);
                    v
                }
            };
            indices.push(idx);
        }

        // 本帧与前帧的间隔(ms)；GIF 语义是「显示完本帧后停留 delay」——
        // 用「下一帧时刻 − 本帧时刻」，最后一帧用理论帧率收尾
        let this_ms = frame_times.get(i).copied();
        let next_ms = frame_times.get(i + 1).copied();
        let mut delay_cs = match (this_ms, next_ms) {
            (Some(a), Some(b)) if b > a => playback_delay_cs(b - a, nominal_ms),
            _ => fallback_cs,
        };

        let mut frame = gif::Frame::from_indexed_pixels(w, h, indices.clone(), None);
        frame.dispose = gif::DisposalMethod::Any;
        // 重复帧铺超长间隔：同一画面反复写，每片 ≤250cs
        loop {
            let slice = delay_cs.min(250);
            frame.delay = slice;
            enc.write_frame(&frame).map_err(|e| format!("写入帧失败: {e}"))?;
            delay_cs -= slice;
            if delay_cs == 0 {
                break;
            }
        }

        // 每 10 帧推进一次进度（总帧数可能上万，逐帧 emit 会淹掉 IPC）
        let done = i + 1;
        if done % 10 == 0 || done == frame_files.len() {
            on_progress(done, frame_files.len());
        }
    }

    enc.into_inner().map_err(|e| format!("结束 GIF 编码失败: {e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 显示器 / 光标
// ---------------------------------------------------------------------------

fn monitor_under_cursor() -> Option<xcap::Monitor> {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut pt = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut pt) } == 0 {
            return None;
        }
        xcap::Monitor::from_point(pt.x, pt.y).ok()
    }
    // HIGetMousePosition 给主屏左上原点、y 向下的 CG 全局**逻辑点**，与
    // CGDisplayBounds 同坐标系，可直接喂 CGGetDisplaysWithPoint（xcap from_point）
    #[cfg(target_os = "macos")]
    {
        let (px, py) = crate::floating_ball::mac_input::cursor_point()?;
        xcap::Monitor::from_point(px as i32, py as i32).ok()
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    None
}

fn primary_monitor() -> Option<xcap::Monitor> {
    xcap::Monitor::all()
        .ok()?
        .into_iter()
        .find(|m| m.is_primary().unwrap_or(false))
}

/// 显示器物理矩形 (x, y, w, h)：全局物理像素，与 RecRegion 同口径。
/// Windows：xcap 原样即物理像素；mac：xcap 的 x/y/width/height 是 CGDisplayBounds
/// 的 CG 逻辑点，须 ×scale（全屏统一 scale 布局下精确；混合 DPI 为已知限制，
/// 见 PORTING_MAC.md 截图/录屏节）。
fn mon_rect_physical(mon: &xcap::Monitor) -> (i32, i32, i32, i32) {
    let x = mon.x().unwrap_or(0);
    let y = mon.y().unwrap_or(0);
    let w = mon.width().unwrap_or(1920) as i32;
    let h = mon.height().unwrap_or(1080) as i32;
    #[cfg(target_os = "windows")]
    {
        (x, y, w, h)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let scale = mon.scale_factor().unwrap_or(1.0).max(0.5) as f64;
        (
            (x as f64 * scale).round() as i32,
            (y as f64 * scale).round() as i32,
            (w as f64 * scale).round() as i32,
            (h as f64 * scale).round() as i32,
        )
    }
}

/// 按全局**物理点**找所在显示器。Windows：from_point 即物理语义；
/// 非 Windows：xcap 的 from_point 只认逻辑点，遍历显示器物理矩形命中，
/// 找不到回退主显示器。
fn find_monitor(x: i32, y: i32) -> Option<xcap::Monitor> {
    #[cfg(target_os = "windows")]
    {
        xcap::Monitor::from_point(x, y).ok().or_else(primary_monitor)
    }
    #[cfg(not(target_os = "windows"))]
    {
        xcap::Monitor::all()
            .ok()?
            .into_iter()
            .find(|m| {
                let (mx, my, mw, mh) = mon_rect_physical(m);
                x >= mx && x < mx + mw && y >= my && y < my + mh
            })
            .or_else(primary_monitor)
    }
}

/// 物理 region → xcap `capture_region` 入参（非 Windows 换算）。
/// xcap 在 mac 上的坐标口径是**分裂**的：入参是屏内 CG 逻辑偏移 + 逻辑尺寸
/// （内部拼 CGRect 走 CGWindowListCreateImage），返回位图却是**物理分辨率**
/// （逻辑尺寸 ×scale）。偏移四舍五入、尺寸向上取整（位图 ⊇ 请求区域，由
/// xcap_capture_physical 裁回精确值），并收口到显示器逻辑边界内防越界报错。
#[cfg(not(target_os = "windows"))]
fn region_to_xcap(region: &RecRegion, mon: &xcap::Monitor) -> RecRegion {
    let (px, py, _, _) = mon_rect_physical(mon);
    let mon_lw = mon.width().unwrap_or(1920) as i32;
    let mon_lh = mon.height().unwrap_or(1080) as i32;
    let scale = mon.scale_factor().unwrap_or(1.0).max(0.5) as f64;
    let x = ((region.x - px) as f64 / scale).round().max(0.0);
    let y = ((region.y - py) as f64 / scale).round().max(0.0);
    let w = ((region.width as f64 / scale).ceil().max(1.0)).min((mon_lw as f64 - x).max(1.0));
    let h = ((region.height as f64 / scale).ceil().max(1.0)).min((mon_lh as f64 - y).max(1.0));
    RecRegion { x: x as i32, y: y as i32, width: w as u32, height: h as u32 }
}

/// 非 Windows 物理口径采集统一入口：物理 region → 逻辑入参 → capture_region
/// （返回物理位图，尺寸 = 逻辑 ×scale）→ 裁回精确 region.width×height。
/// 截图单帧与 GIF 逐帧共用，保证调用方拿到的缓冲尺寸恒等于请求物理尺寸。
#[cfg(not(target_os = "windows"))]
fn xcap_capture_physical(mon: &xcap::Monitor, region: &RecRegion) -> Result<image::RgbaImage, String> {
    let r = region_to_xcap(region, mon);
    let img = mon
        .capture_region(r.x as u32, r.y as u32, r.width, r.height)
        .map_err(|e| format!("屏幕采集失败: {e}"))?;
    let (iw, ih) = img.dimensions();
    if iw == region.width && ih == region.height {
        return Ok(img);
    }
    if iw >= region.width && ih >= region.height {
        // ceil 取整让位图比请求区域大出 ≤1px，从原点裁齐
        return Ok(image::imageops::crop_imm(&img, 0, 0, region.width, region.height).to_image());
    }
    Err(format!("屏幕采集分辨率异常：期望 {}x{}，实际 {}x{}", region.width, region.height, iw, ih))
}

// ---------------------------------------------------------------------------
// 窗口自动识别（框选预选 + hover 跟随）
// ---------------------------------------------------------------------------

/// 最小可识别窗口边（物理像素）：再小的悬浮条/气泡框选意义不大
const HOVER_MIN_SIZE: i32 = 40;

/// 光标下「可截取的顶层窗口」可见边界（物理像素，DWM 扩展框架 = 去窗口阴影的真实矩形）。
/// 枚举顶层窗口按 Z 序取第一个命中者；用枚举而非 WindowFromPoint——全屏透明选区层
/// 自己就是最顶层窗口，WindowFromPoint 恒命中它；枚举法把本应用工具窗直接排除。
#[cfg(target_os = "windows")]
fn window_rect_under_cursor(app: &AppHandle) -> Option<RecRegion> {
    use std::collections::HashSet;
    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
    use windows_sys::Win32::Graphics::Dwm::{
        DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
    };
    use windows_sys::Win32::Graphics::Gdi::PtInRect;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetAncestor, GetCursorPos, GetWindowRect, IsIconic, IsWindowVisible, GA_ROOT,
    };

    // 本应用工具窗不作为识别目标（选区层/控制条/贴图/通知/剪贴板浮层——半透明或全屏，
    // 框到它们没有意义）；主窗与便签等正常窗口保留（可以截自己）
    let mut skip: HashSet<isize> = HashSet::new();
    for (label, win) in app.webview_windows() {
        if label.starts_with("recorder-")
            || label.starts_with("pin-shot-")
            || label == "notice"
            || label == "clipboard"
        {
            if let Ok(h) = win.hwnd() {
                skip.insert(h.0 as isize);
            }
        }
    }

    struct Ctx {
        pt: POINT,
        skip: HashSet<isize>,
        hit: Option<RECT>,
    }
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam as *mut Ctx);
        if ctx.hit.is_some() {
            return 1;
        }
        if ctx.skip.contains(&(hwnd as isize)) {
            return 1;
        }
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return 1;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        if ctx.skip.contains(&(root as isize)) {
            return 1;
        }
        // UWP 挂起/虚拟桌面隐藏的窗口 cloaked，不可见但 IsWindowVisible 为真
        let mut cloaked: u32 = 0;
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return 1;
        }
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetWindowRect(hwnd, &mut r) == 0 {
            return 1;
        }
        if r.right - r.left < HOVER_MIN_SIZE || r.bottom - r.top < HOVER_MIN_SIZE {
            return 1;
        }
        if PtInRect(&r, ctx.pt) == 0 {
            return 1;
        }
        // DWM 扩展框架：去掉左右下阴影的真实可见边界
        let mut f = r;
        DwmGetWindowAttribute(
            root,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            &mut f as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        );
        if f.right - f.left < HOVER_MIN_SIZE || f.bottom - f.top < HOVER_MIN_SIZE {
            return 1;
        }
        if PtInRect(&f, ctx.pt) == 0 {
            return 1;
        }
        ctx.hit = Some(f);
        1
    }

    let mut pt = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut pt) } == 0 {
        return None;
    }
    let mut ctx = Ctx { pt, skip, hit: None };
    unsafe { EnumWindows(Some(enum_cb), &mut ctx as *mut Ctx as LPARAM) };
    ctx.hit.map(|f| RecRegion {
        x: f.left,
        y: f.top,
        width: (f.right - f.left).max(1) as u32,
        height: (f.bottom - f.top).max(1) as u32,
    })
}

/// macOS：光标下最上层窗口的**物理像素**矩形。
///
/// 与 Windows 版同一目标（Z 序取第一个命中光标的顶层窗口），但底座换成 xcap 的
/// `Window::all()`——它在 macOS 上就是 `CGWindowListCopyWindowInfo(OptionOnScreenOnly)`，
/// 返回顺序即前→后，且坐标与采集同一套来源，不必自己解析 CFArray。
///
/// 两处平台差异：
///   - **排除自身窗口**：拿不到其它窗口的句柄，只能按应用名排掉整个 x-hub（Windows 版
///     只排工具窗、允许截主窗）；macOS 上退回「不做窗口级预选」比框到半透明选区层好；
///   - **单位换算**：xcap 窗口边界是「点」，前端契约是物理像素，按光标所在屏的 scale 乘上去。
#[cfg(target_os = "macos")]
fn window_rect_under_cursor(_app: &AppHandle) -> Option<RecRegion> {
    // HIGetMousePosition：主屏左上原点、y 向下的 CG 全局逻辑点（与 xcap 窗口同坐标系）
    let (cx, cy) = crate::floating_ball::mac_input::cursor_point()?;
    let mon = monitor_under_cursor().or_else(primary_monitor)?;
    let scale = mon.scale_factor().unwrap_or(1.0) as f64;
    let min_side = HOVER_MIN_SIZE as f64 / scale;   // HOVER_MIN_SIZE 是物理像素，xcap 边界是点
    let self_pid = std::process::id();

    let windows = xcap::Window::all().ok()?;
    for win in windows {
        // 性能：xcap macOS 的每个 getter 都会重新 CGWindowListCopyWindowInfo 全量枚举。
        // 先按 pid 排掉本应用（选区层在最前）——比 app 名可靠，且对自家窗口省掉后面几次枚举。
        if win.pid().map(|p| p == self_pid).unwrap_or(false) {
            continue;
        }
        let app_name = win.app_name().unwrap_or_default();
        // 系统层（菜单栏/桌面背景/Dock）没有 app 名，不做预选
        if app_name.trim().is_empty() {
            continue;
        }
        let (Ok(wx), Ok(wy), Ok(ww), Ok(wh)) =
            (win.x(), win.y(), win.width(), win.height())
        else {
            continue;
        };
        if (ww as f64) < min_side || (wh as f64) < min_side {
            continue;
        }
        // 命中判定在「点」坐标系里做（光标也是点坐标）
        let inside = cx >= wx as f64
            && cx < wx as f64 + ww as f64
            && cy >= wy as f64
            && cy < wy as f64 + wh as f64;
        if !inside {
            continue;
        }
        return Some(RecRegion {
            x: (wx as f64 * scale).round() as i32,
            y: (wy as f64 * scale).round() as i32,
            width: (ww as f64 * scale).round().max(1.0) as u32,
            height: (wh as f64 * scale).round().max(1.0) as u32,
        });
    }
    None
}

#[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
fn window_rect_under_cursor(_app: &AppHandle) -> Option<RecRegion> {
    None
}

/// hover 跟随线程：选区层显示期间轮询光标下窗口，矩形变化即 emit 给选区层预选。
/// 用户首次交互（前端置 hover_locked）或选区层隐藏后线程退出。
/// Windows 与 macOS 均启用（依赖各自平台实现好的 window_rect_under_cursor）。
#[cfg(any(target_os = "windows", target_os = "macos"))]
fn spawn_hover_follow(app: AppHandle, mon: RecRegion) {
    tauri::async_runtime::spawn_blocking(move || {
        let mut last_rect: Option<RecRegion> = None;
        loop {
            std::thread::sleep(Duration::from_millis(120));
            let state = app.state::<RecorderState>();
            if state.hover_locked.load(Ordering::Relaxed) {
                return;
            }
            let visible = app
                .get_webview_window(RECORDER_OVERLAY_LABEL)
                .map(|w| w.is_visible().unwrap_or(false))
                .unwrap_or(false);
            if !visible {
                return;
            }
            // 只跟选区层所在显示器（选区层只铺这块屏；跨屏的窗口框画不到）
            let Some(rect) = window_rect_under_cursor(&app) else { continue };
            let mw = mon.width as i32;
            let mh = mon.height as i32;
            if rect.x + rect.width as i32 <= mon.x
                || rect.y + rect.height as i32 <= mon.y
                || rect.x >= mon.x + mw
                || rect.y >= mon.y + mh
            {
                continue;
            }
            // 矩形没变不重复 emit：前端不必每 120ms 重绘同一选框
            if last_rect == Some(rect) {
                continue;
            }
            last_rect = Some(rect);
            let _ = app.emit_to(RECORDER_OVERLAY_LABEL, "recorder-hover-window", rect);
        }
    });
}

/// 用户开始手动交互（拖框/调整/移动/标注）：停掉窗口自动识别跟随，选框交还用户
#[tauri::command]
pub async fn recorder_hover_lock(app: AppHandle) -> Result<(), String> {
    let state = app.state::<RecorderState>();
    state.hover_locked.store(true, Ordering::Relaxed);
    Ok(())
}

// ---------------------------------------------------------------------------
// 屏幕采集（GDI BitBlt）
// ---------------------------------------------------------------------------

/// GDI BitBlt 抓取屏幕指定区域（物理坐标）→ RGBA。
/// **为什么不用 xcap 的 capture_region 逐帧采**：xcap 每次调用都重建 WGC 会话
/// （实测几百 ms/帧），10fps 只能采到 2~3 帧——GIF 一卡一卡的根因。BitBlt 只做
/// 一次 DC 拷贝，选区级只要几 ms。BitBlt 不含鼠标光标，由 draw_cursor 照常叠加。
#[cfg(target_os = "windows")]
fn gdi_capture_region(region: &RecRegion) -> Result<Vec<u8>, String> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
        SelectObject, SRCCOPY, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS,
    };

    unsafe {
        let hdc_screen = GetDC(std::ptr::null_mut());
        if hdc_screen.is_null() {
            return Err("获取屏幕 DC 失败".into());
        }
        let hdc_mem = CreateCompatibleDC(hdc_screen);
        if hdc_mem.is_null() {
            ReleaseDC(std::ptr::null_mut(), hdc_screen);
            return Err("创建内存 DC 失败".into());
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: region.width as i32,
                biHeight: -(region.height as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0,
                ..std::mem::zeroed()
            },
            ..std::mem::zeroed()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(hdc_mem, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if hbmp.is_null() || bits.is_null() {
            DeleteDC(hdc_mem);
            ReleaseDC(std::ptr::null_mut(), hdc_screen);
            return Err("创建 DIB 失败".into());
        }
        let old = SelectObject(hdc_mem, hbmp);
        let ok = BitBlt(
            hdc_mem,
            0,
            0,
            region.width as i32,
            region.height as i32,
            hdc_screen,
            region.x,
            region.y,
            SRCCOPY,
        );
        SelectObject(hdc_mem, old);
        if ok == 0 {
            DeleteObject(hbmp);
            DeleteDC(hdc_mem);
            ReleaseDC(std::ptr::null_mut(), hdc_screen);
            return Err("BitBlt 屏幕拷贝失败".into());
        }

        // DIB 位是 BGRA（屏幕内容 alpha 无意义），逐像素换序成 RGBA、alpha 置 255
        let len = (region.width as usize) * (region.height as usize) * 4;
        let src = std::slice::from_raw_parts(bits as *const u8, len);
        let mut rgba = vec![0u8; len];
        for (d, s) in rgba.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = 255;
        }
        DeleteObject(hbmp);
        DeleteDC(hdc_mem);
        ReleaseDC(std::ptr::null_mut(), hdc_screen);
        Ok(rgba)
    }
}

#[cfg(not(target_os = "windows"))]
fn gdi_capture_region(region: &RecRegion) -> Result<Vec<u8>, String> {
    let mon = find_monitor(region.x, region.y).ok_or("未找到可用显示器")?;
    Ok(xcap_capture_physical(&mon, region)?.into_raw())
}

// ---------------------------------------------------------------------------
// 鼠标光标叠加（Win32 GDI）
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
fn draw_cursor(rgba: &mut [u8], width: u32, height: u32, origin_x: i32, origin_y: i32) {
    use std::ffi::c_void;
    use std::mem::size_of;
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject,
        BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DrawIconEx, GetCursorInfo, GetCursorPos, GetIconInfo, GetSystemMetrics, CURSORINFO, CURSOR_SHOWING,
        DI_NORMAL, ICONINFO, SM_CXCURSOR, SM_CYCURSOR,
    };

    unsafe {
        let mut ci: CURSORINFO = std::mem::zeroed();
        ci.cbSize = size_of::<CURSORINFO>() as u32;
        if GetCursorInfo(&mut ci) == 0 {
            return;
        }
        if ci.flags & CURSOR_SHOWING == 0 {
            return;
        }
        let mut pos: POINT = std::mem::zeroed();
        if GetCursorPos(&mut pos) == 0 {
            return;
        }
        let mut ii: ICONINFO = std::mem::zeroed();
        if GetIconInfo(ci.hCursor, &mut ii) == 0 {
            return;
        }

        // 光标尺寸：优先从位图取，回退系统光标尺寸
        let (mut cw, mut ch) = (GetSystemMetrics(SM_CXCURSOR) as i32, GetSystemMetrics(SM_CYCURSOR) as i32);
        let mut bm: windows_sys::Win32::Graphics::Gdi::BITMAP = std::mem::zeroed();
        if !ii.hbmColor.is_null()
            && windows_sys::Win32::Graphics::Gdi::GetObjectW(
                ii.hbmColor,
                size_of::<windows_sys::Win32::Graphics::Gdi::BITMAP>() as i32,
                &mut bm as *mut _ as *mut c_void,
            ) != 0
            && bm.bmWidth > 0
            && bm.bmHeight > 0
        {
            cw = bm.bmWidth;
            ch = bm.bmHeight;
        }
        if cw <= 0 || ch <= 0 || cw > 256 || ch > 256 {
            let _ = DeleteObject(ii.hbmColor);
            let _ = DeleteObject(ii.hbmMask);
            return;
        }

        // 目标位图（frame 中的区域）
        let left = pos.x - origin_x - ii.xHotspot as i32;
        let top = pos.y - origin_y - ii.yHotspot as i32;
        let (iwidth, iheight) = (width as i32, height as i32);
        if left + cw <= 0 || top + ch <= 0 || left >= iwidth || top >= iheight {
            let _ = DeleteObject(ii.hbmColor);
            let _ = DeleteObject(ii.hbmMask);
            return;
        }

        // DIB 段：DrawIconEx 后直接读位（top-down 32bpp）
        let hdc = CreateCompatibleDC(std::ptr::null_mut());
        if hdc.is_null() {
            let _ = DeleteObject(ii.hbmColor);
            let _ = DeleteObject(ii.hbmMask);
            return;
        }
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: cw,
            biHeight: -ch,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            ..std::mem::zeroed()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if hbmp.is_null() || bits.is_null() {
            let _ = DeleteDC(hdc);
            let _ = DeleteObject(ii.hbmColor);
            let _ = DeleteObject(ii.hbmMask);
            return;
        }
        // DIB 段内存未初始化：DrawIconEx 只写它实际着色的像素，掩码型光标的透明像素
        // 会留下内存垃圾（随机色 + 随机 alpha）混进 GIF 光标区域——应用图标链路踩过
        // 同款坑（约定 14「整图 alpha 全 0」）。先整体清零：未覆盖像素 alpha=0，
        // 下方混合循环 a==0 直接跳过
        std::ptr::write_bytes(bits as *mut u8, 0, (cw * ch * 4) as usize);
        let old = SelectObject(hdc, hbmp);
        DrawIconEx(hdc, 0, 0, ci.hCursor, cw, ch, 0, std::ptr::null_mut(), DI_NORMAL);
        SelectObject(hdc, old);

        // 读回并 alpha 混合
        let cursor = std::slice::from_raw_parts(bits as *const u8, (cw * ch * 4) as usize);
        let x0 = left.max(0);
        let y0 = top.max(0);
        let x1 = (left + cw).min(iwidth);
        let y1 = (top + ch).min(iheight);
        for fy in y0..y1 {
            for fx in x0..x1 {
                let sx = fx - left;
                let sy = fy - top;
                let ci = (sy * cw + sx) as usize;
                let a = cursor[ci * 4 + 3] as u32;
                if a == 0 {
                    continue;
                }
                // DrawIconEx 写入 32bpp DIB 的像素是预乘 alpha，直接做「源 + 目标×(1-α)」合成
                let r = cursor[ci * 4 + 2] as u32;
                let g = cursor[ci * 4 + 1] as u32;
                let b = cursor[ci * 4] as u32;
                let inv = 255u32.wrapping_sub(a);
                let fi = ((fy * iwidth + fx) * 4) as usize;
                rgba[fi] = (r + ((rgba[fi] as u32) * inv) / 255) as u8;
                rgba[fi + 1] = (g + ((rgba[fi + 1] as u32) * inv) / 255) as u8;
                rgba[fi + 2] = (b + ((rgba[fi + 2] as u32) * inv) / 255) as u8;
            }
        }

        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(hdc);
        let _ = DeleteObject(ii.hbmColor);
        let _ = DeleteObject(ii.hbmMask);
    }
}

#[cfg(not(target_os = "windows"))]
fn draw_cursor(_rgba: &mut [u8], _width: u32, _height: u32, _origin_x: i32, _origin_y: i32) {}

// ---------------------------------------------------------------------------
// 悬浮控制条窗口
// ---------------------------------------------------------------------------

/// 控制条按需建窗单飞锁：防并发 recorder_start 重复建同名窗口（后到者等锁后直接复用）。
static CONTROL_BUILD_LOCK: Mutex<()> = Mutex::new(());
/// 控制条前端监听就绪标志：RecorderControl onMounted 注册完全部 listen 后调
/// `recorder_control_ready` 置位。按需建窗后首次开录必须等它，否则 `recorder-control-start`
/// 会在监听注册前发出而丢失（窗口预创建时代监听早已就绪，不需要这个握手）。
static CONTROL_READY: AtomicBool = AtomicBool::new(false);

/// 控制条前端监听就绪（RecorderControl onMounted 末尾调用）。
#[tauri::command]
pub fn recorder_control_ready() {
    CONTROL_READY.store(true, Ordering::SeqCst);
}

/// 按需创建（或复用）录制控制条窗口。
/// 2026-12-27 内存优化：启动不再预创建；首次开始录制时由 async 命令线程（后台线程）调用，
/// 符合约定 41①。建完等页面加载 + 前端监听就绪（`CONTROL_READY`）再返回——调用方紧接着
/// emit `recorder-control-start`，监听没注册就发会丢事件（同 ensure_pin_window 口径）。
fn ensure_control_window(app: &AppHandle) -> Result<tauri::WebviewWindow, String> {
    let _guard = CONTROL_BUILD_LOCK.lock().map_err(|e| e.to_string())?;
    if let Some(win) = app.get_webview_window(RECORDER_CONTROL_LABEL) {
        return Ok(win);
    }
    CONTROL_READY.store(false, Ordering::SeqCst);
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let tx = Mutex::new(Some(tx));
    let win = tauri::WebviewWindowBuilder::new(
        app,
        RECORDER_CONTROL_LABEL,
        tauri::WebviewUrl::App("recorder.html".into()),
    )
    .title("GIF 录制")
    .inner_size(200.0, 64.0)
    .decorations(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .resizable(false)
    .visible(false)
    .shadow(false)
    .additional_browser_args(crate::ADDITIONAL_BROWSER_ARGS)
    // 关浏览器加速键（F5 / Ctrl+R / Ctrl+P…）：tauri 2.13 官方开关，建窗时生效；
    // 右键菜单 / DevTools 仍由 lockdown_webview 走 COM
    .browser_accelerator_keys(false)
    .on_page_load(move |_win, payload| {
        if payload.event() == tauri::webview::PageLoadEvent::Finished {
            if let Ok(mut guard) = tx.lock() {
                if let Some(tx) = guard.take() {
                    let _ = tx.send(());
                }
            }
        }
    })
    .build()
    .map_err(|e| format!("创建录制控制条窗口失败: {e}"))?;
    crate::lockdown_webview(&win);
    crate::win_taskbar::apply(&win);
    // 页面很轻，3s 兜底足够；超时也照常返回，最多丢一次控制条事件（与 ensure_pin_window 同款）
    let _ = rx.recv_timeout(Duration::from_secs(3));
    // 再等前端把 listen 注册完（RecorderControl onMounted 末尾调 recorder_control_ready）——
    // 页面加载完不等于 listen 的 IPC 往返已完成，不等就可能把 recorder-control-start 发丢。
    for _ in 0..100 {
        if CONTROL_READY.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if !CONTROL_READY.load(Ordering::SeqCst) {
        log::warn!("[截图/录屏] 控制条前端监听就绪超时，继续（可能丢一次开始事件）");
    }
    log::info!("[截图/录屏] 控制条窗口已按需创建（隐藏常驻）");
    Ok(win)
}

fn show_control_window(app: &AppHandle, region: &RecRegion) {
    // 放到选区外侧：优先右侧，其次下侧；放不下就放屏幕左上角
    let (mut cx, mut cy) = (region.x + region.width as i32 + 8, region.y);
    let cw = 200i32;
    let ch = 64i32;
    let mon = find_monitor(region.x, region.y);
    if let Some(m) = mon {
        // 物理口径（mac 上 xcap 是逻辑点，×scale 统一；region 本就是物理）
        let (mx, my, mw, mh) = mon_rect_physical(&m);
        if cx + cw > mx + mw {
            cx = region.x;
            cy = region.y + region.height as i32 + 8;
        }
        if cy + ch > my + mh {
            cx = mx;
            cy = my;
        }
    }

    let Some(win) = app.get_webview_window(RECORDER_CONTROL_LABEL) else {
        log::warn!("[截图/录屏] 控制条窗口未就绪");
        return;
    };
    // 物理坐标定位（HiDPI 安全）；尺寸在建窗时已固定，无需重设
    let _ = win.set_position(tauri::Position::Physical(tauri::PhysicalPosition::new(cx, cy)));
    // 不抢焦点：录制的是用户正在操作的应用，控制条点按无需焦点
    crate::webview_mem::on_shown(app, RECORDER_CONTROL_LABEL);
    crate::win_taskbar::show(&win);
    // 控制条也是透明浮窗，show 后重挂 DWM 透明防黑底（同选区层）
    reapply_dwm_transparent(&win);
}
