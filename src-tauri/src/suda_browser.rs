//! 速达「应用内打开网页」（ADR 0011）。
//!
//! 两个载体（双载体并行）：
//! - **主窗内嵌面板**：main 窗口的子 webview（label `suda-panel`），单实例、单页无 tab；
//!   工具栏（地址栏/前进后退/系统浏览器出口/关闭）是主窗 DOM，网页内容区是这层 webview，
//!   边界由前端按内容区矩形上报、运行期经 `set_bounds` 跟随。**低频瞬态**（2026-12-18）：
//!   不预创建——首次 `suda_panel_show` 时按需建；关闭（`suda_panel_hide`）即销毁、释放
//!   renderer，下次打开重新建（用完即毁的依据见下「面板销毁口径」）。
//! - **独立浏览器窗口池**：1 个窗口（`suda-web-0`，2026-09-25 内存优化 4→2→1，
//!   全部页面收进 tab；ADR 0011 修订节同口径），每窗两个子 webview——
//!   content（外站页面，`suda-web-{i}-content`，**先建、垫底**）+ chrome（SPA 顶栏，
//!   `suda-web-{i}-chrome`，**后建、盖在上层**）。tab 条、地址栏、系统浏览器出口都在 chrome 页里；
//!   content 先建 chrome 后建是刻意的：chrome 高度变化（tab 条出现/收起）到 content 边界
//!   跟随之间有短暂交叠，让顶栏盖住内容比内容盖住顶栏观感好。
//!
//! ⚠️ 铁律（AGENTS.md 约定 41）：本模块**启动期不预创建任何 webview**（2026-12-18 起面板
//! 也改为按需）；运行期建窗一律在后台线程（命令侧经 `spawn_blocking`，主线程上 build
//! 会卡死消息泵）。两类载体生命周期不同：
//! - 独立浏览器池窗口：首次使用时建，建好隐藏常驻复用，运行期只 show/hide/navigate/
//!   set_bounds/eval，不 destroy；
//! - 主窗内嵌面板：**用完即毁**（全工程唯一的例外）——面板低频，关闭后再无脚本要跑，
//!   常驻一个 renderer 纯属浪费。
//!
//! **面板销毁口径（依赖 wry ≥ 0.57.4，即 tauri 下限 2.13.1 的原因）**：wry 0.55 的子 webview
//! Drop 会无条件 `RemoveWindowSubclass` 父窗口的 `PARENT_SUBCLASS_ID` 槽位——而那个子类是
//! 主窗 main webview 挂的（子 webview 创建时并不 attach），销毁面板 = 主窗永久丢失
//! `WM_SETFOCUS` / `WM_MOVE` 的处理。wry 0.57.2（#1914）改为仅非子 webview 才 detach，
//! 0.57.4 又修了「每次关闭 WebView 泄漏 COM drop target」。**把 tauri 降回 2.11 之前必须
//! 先把面板改回 hide 常驻**，否则关闭一次面板就伤到主窗。
//!
//! 权限口径：`suda-panel` 与 `suda-web-*-content` **故意不进** capabilities——它们只加载
//! 外站页面，不给 IPC；chrome 页是本地 SPA（label 命中 capabilities 的 `suda-web-*` 通配）。
//!
//! tab 模型（ADR 0011 拍板）：同地址复用（完整 URL 精确匹配）、轻量 tab 条（≥2 个才出现，
//! 由 chrome 页自行渲染）、**不做同域合并**；池=1 时选路总能落到唯一窗口
//! （可见开新 tab / 隐藏即空闲），`POOL_FULL` 实际不可达，保留作池扩容后的兜底，
//! 不做 LRU 自动杀。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::json;
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, State, Url, Webview,
    WebviewBuilder, WebviewUrl,
};
use tauri::webview::NewWindowResponse;

use crate::commands::DbState;
use crate::models::ResourceKind;
use crate::repo::resource;

/// 主窗内嵌面板的 webview label（不进 capabilities：外站页面无 IPC）
pub const PANEL_LABEL: &str = "suda-panel";
/// 独立浏览器窗口池大小（ADR 0011：开满提示先关一个，不做 LRU 自动杀；
/// 2026-09-25 内存优化 4→2→1：轻量入口后每扇常驻仅 ~17-34MB，最终保留单窗、
/// 全部页面收进 tab——池选路对 1 扇窗天然成立（可见开新 tab / 隐藏即空闲））
pub const POOL_SIZE: usize = 1;
/// 窗口 label 前缀（chrome/content webview 共用此前缀，capabilities 用 `suda-web-*` 通配）
const WIN_PREFIX: &str = "suda-web";
/// chrome 顶栏默认高度（逻辑 px；chrome 页挂载后会实测上报）
const DEFAULT_CHROME_HEIGHT: f64 = 48.0;
const DEFAULT_WIN_W: f64 = 1024.0;
const DEFAULT_WIN_H: f64 = 720.0;
/// 面板预创建占位尺寸（逻辑 px）。隐藏态停泊在客户区外，尺寸本身无意义，仅留个非零形状
const PANEL_PLACEHOLDER_W: f64 = 200.0;
const PANEL_PLACEHOLDER_H: f64 = 120.0;
/// 面板隐藏态的界外停泊位（逻辑 px，负坐标 = 父窗客户区左上角之外）。
/// 子 webview 被父窗客户区裁剪：界外即不可见、也不参与命中测试。停泊是 hide() 的硬兜底——
/// 预创建后的 hide() 在部分 WebView2 运行时上会静默失效（2026-11 实测：面板以 (0,0) 200×120
/// 占位矩形悬在主窗左上角，透明 about:blank 不显形，但 HWND 树吞掉该区域全部鼠标事件，
/// 侧栏「工作台/待办」两个按钮恰好被整个盖住点不到）；而 tauri 的 WebviewBuilder 又没暴露
/// visible(false) 构造项，创建瞬间必是可见的。所以隐藏态一律停泊界外，可见性开关只作锦上添花；
/// 显示路径 set_bounds 先行（suda_panel_show / suda_panel_bounds），不受停泊影响
const PANEL_PARK_X: f64 = -1200.0;
const PANEL_PARK_Y: f64 = -800.0;

struct SlotState {
    tabs: Vec<String>,
    active: usize,
    chrome_height: f64,
    last_shown_ms: u64,
}

impl SlotState {
    fn new() -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
            chrome_height: DEFAULT_CHROME_HEIGHT,
            last_shown_ms: 0,
        }
    }
}

/// 窗口池状态。锁纪律：持锁期间只做纯内存读写，窗口操作（show/navigate/bounds）
/// 一律在锁外进行——窗口事件回调（CloseRequested 清 tab）也会拿这把锁。
static SLOTS: Mutex<Vec<SlotState>> = Mutex::new(Vec::new());

fn err_str(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn win_label(i: usize) -> String {
    format!("{WIN_PREFIX}-{i}")
}

pub(crate) fn chrome_label(i: usize) -> String {
    format!("{WIN_PREFIX}-{i}-chrome")
}

pub(crate) fn content_label(i: usize) -> String {
    format!("{WIN_PREFIX}-{i}-content")
}

fn ensure_slots() {
    let mut slots = SLOTS.lock().unwrap();
    while slots.len() < POOL_SIZE {
        slots.push(SlotState::new());
    }
}

/// 只放行 http/https（沿用资源打开链路的白名单口径，见 commands.rs::open_url_with_browser）
fn validate_web_url(raw: &str) -> Result<String, String> {
    let url = raw.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("只能打开 http/https 链接".to_string());
    }
    Ok(url.to_string())
}

fn about_blank() -> Url {
    Url::parse("about:blank").expect("about:blank 是合法 URL")
}

// ---------------------------------------------------------------------------
// 窗口创建（全工程唯一的 suda 浏览器 webview 创建点）：启动期零预创建，
// 面板与池窗口都在首次使用时按需建；面板用完即毁，池窗口常驻复用
// ---------------------------------------------------------------------------

/// lib.rs setup 调用：只登记池槽位，**不创建任何 webview**。
/// - 独立浏览器池窗口（2026-11 内存优化）：每个池窗口含 chrome+content 两个 renderer
///   （约 30–60MB），而默认「面板打开」模式根本用不到；首次点「在独立窗口打开」时才建
///   （open_in_pool 内 ensure_pool_windows），建好后常驻复用。
/// - 主窗内嵌面板（2026-12-18）：低频功能不预创建，首次 `suda_panel_show` 时才建
///   （见 ensure_panel），关闭即销毁。
pub fn init() {
    ensure_slots();
}

/// 确保 POOL_SIZE 个独立窗口都存在（首次打开独立窗口时调用；已存在则跳过）。
/// 建窗消息由主循环异步执行，这里在调用线程（async 命令线程 / 后台线程）短等，
/// 别把「消息刚投递、窗口还没建出来」误判为失败。
fn ensure_pool_windows(app: &AppHandle) -> Result<(), String> {
    for i in 0..POOL_SIZE {
        if app.get_window(&win_label(i)).is_some() {
            continue;
        }
        init_pool_window(app, i);
        let mut ready = false;
        for _ in 0..20 {
            if app.get_window(&win_label(i)).is_some() {
                ready = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if !ready {
            return Err(format!(
                "创建应用内浏览器窗口失败（slot {i}），请重试或改用系统浏览器打开"
            ));
        }
    }
    Ok(())
}

/// 面板生命周期状态：
/// - `PANEL_LOCK`：串行化 ensure_panel 的「查表 + 创建」，并发 show 只建一个（约定 41 ③ 防重入；
///   两个同 label 的 add_child 会让 tauri 的 webview 表后者覆盖前者，前者成为找不回的孤儿）。
/// - `PANEL_GEN` / `PANEL_LAST_SHOW`：意图代次。建窗在后台线程阻塞等主线程完成，这期间到达的
///   hide 查表为空只能 no-op——靠代次让建完的旧 show 自己收尾销毁（或交给更晚的 show）。
static PANEL_LOCK: Mutex<()> = Mutex::new(());
/// 面板意图代次：show/hide 一进命令函数就递增并取自己的代次。async show 的每一步
/// await 之后都核对「我还是最新代次」——被更晚的 hide 取代就销毁刚建的面板，
/// 被更晚的 show 取代就交给它（修「hide 之后旧 show 才跑完把面板重新显示出来」竞态）。
static PANEL_GEN: AtomicU64 = AtomicU64::new(0);
/// 最近一次 show 的代次：用来区分最新意图是 hide（代次不来自 show）还是更晚的 show
static PANEL_LAST_SHOW: AtomicU64 = AtomicU64::new(0);

/// 取面板 webview；不存在则创建后返回。
///
/// ⚠️ 必须在**后台线程**调用（命令侧经 `tauri::async_runtime::spawn_blocking`）：
/// `add_child` 走 `run_on_main_thread` + `rx.recv()` 阻塞等结果——非主线程调用会投递到
/// 主事件循环、等主线程空闲再建（约定 41 ①）；主线程（同步命令 / 窗口事件回调）上则
/// 直接在 IPC 回调栈里创建 WebView2 controller，与嵌套的消息泵卡死。
fn ensure_panel(app: &AppHandle) -> Result<Webview, String> {
    // 单飞：锁内只做查表 + 建窗，函数返回即释放
    let _guard = PANEL_LOCK.lock().map_err(err_str)?;
    if let Some(wv) = app.get_webview(PANEL_LABEL) {
        return Ok(wv);
    }
    let Some(main) = crate::main_window(app) else {
        return Err("主窗口不存在".to_string());
    };
    let nav_app = app.clone();
    let nw_app = app.clone();
    let builder = WebviewBuilder::new(PANEL_LABEL, WebviewUrl::External(about_blank()))
        .additional_browser_args(crate::ADDITIONAL_BROWSER_ARGS)
        .disable_drag_drop_handler()
        .on_navigation(move |url| {
            // 顶层导航（含重定向）同步给主窗，驱动面板地址栏
            let _ = nav_app.emit_to("main", "suda-panel-nav", url.as_str());
            true
        })
        .on_new_window(move |url, _features| {
            // wry 不注册 handler 时会对 NewWindowRequested 静默拒绝（extension.rs 踩过）；
            // 这里注册为宿主接管：面板单页无 tab，新窗口请求交主窗处理（默认原地导航）
            let _ = nw_app.emit_to("main", "suda-panel-newwindow", url.as_str());
            NewWindowResponse::Deny
        });
    // 落点直接给界外停泊位：WebviewBuilder 没暴露 visible(false)，创建瞬间必是可见的，
    // 停在客户区外才不会在主窗左上角闪出占位矩形（PANEL_PARK_* 注释有完整事故记录）
    let wv = main
        .add_child(
            builder,
            LogicalPosition::new(PANEL_PARK_X, PANEL_PARK_Y),
            LogicalSize::new(PANEL_PLACEHOLDER_W, PANEL_PLACEHOLDER_H),
        )
        .map_err(err_str)?;
    park_panel(&wv);
    if let Err(e) = wv.hide() {
        log::warn!("速达网页面板创建后 hide 失败（已由界外停泊兜底）: {e}");
    }
    log::info!("速达网页面板 webview 已按需创建");
    Ok(wv)
}

fn init_pool_window(app: &AppHandle, i: usize) {
    if app.get_window(&win_label(i)).is_some() {
        return;
    }
    // 独立浏览器窗保留系统边框：拖动/缩放/最小化/最大化交给 OS，
    // 应用内顶栏只负责 tab 条 + 地址栏 + 出口按钮
    let win = match tauri::WindowBuilder::new(app, win_label(i))
        .title("应用内浏览器")
        .inner_size(DEFAULT_WIN_W, DEFAULT_WIN_H)
        .min_inner_size(420.0, 300.0)
        .resizable(true)
        .visible(false)
        .build()
    {
        Ok(w) => w,
        Err(e) => {
            log::warn!("应用内浏览器窗口 {} 预创建失败: {e}", win_label(i));
            return;
        }
    };

    let nav_app = app.clone();
    let nw_app = app.clone();
    let title_app = app.clone();
    let content = win.add_child(
        WebviewBuilder::new(content_label(i), WebviewUrl::External(about_blank()))
            .additional_browser_args(crate::ADDITIONAL_BROWSER_ARGS)
            .disable_drag_drop_handler()
            .on_navigation(move |url| {
                if url.as_str() == "about:blank" {
                    return true;
                }
                // 页内跳转（用户点链接/重定向）也要回写 tabs[active]：tab 真源 = 当前页
                // URL，只靠命令路径更新的话「用系统浏览器打开」会导出进入时的旧地址
                if let Ok(mut slots) = SLOTS.lock() {
                    if let Some(s) = slots.get_mut(i) {
                        if !s.tabs.is_empty() {
                            s.tabs[s.active] = url.to_string();
                        }
                    }
                }
                emit_tabs(&nav_app, i);
                let _ = nav_app.emit_to(
                    chrome_label(i),
                    "suda-browser-nav",
                    json!({ "slot": i, "url": url.as_str() }),
                );
                true
            })
            .on_new_window(move |url, _features| {
                // 宿主接管进 tab 条（ADR 0011：新窗口请求不能指望页面自己弹窗）；
                // 不在回调里直接 navigate（重入风险），发给 chrome 页由它回 open_tab 命令
                let _ = nw_app.emit_to(
                    chrome_label(i),
                    "suda-browser-newwindow",
                    json!({ "slot": i, "url": url.as_str() }),
                );
                NewWindowResponse::Deny
            })
            .on_document_title_changed(move |_wv, title| {
                let _ = title_app.emit_to(
                    chrome_label(i),
                    "suda-browser-title",
                    json!({ "slot": i, "title": title }),
                );
            }),
        LogicalPosition::new(0.0, DEFAULT_CHROME_HEIGHT),
        LogicalSize::new(DEFAULT_WIN_W, DEFAULT_WIN_H - DEFAULT_CHROME_HEIGHT),
    );
    match &content {
        Ok(wv) => {
            let _ = wv.hide();
        }
        Err(e) => log::warn!("应用内浏览器 content webview 预创建失败: {e}"),
    }

    // chrome 创建即顶部条尺寸（不是全窗）：首次显示到 chrome 页上报高度之间，
    // 它若以全窗尺寸盖在 content 上方，不透明页面底色会白闪遮挡（实测踩过）；
    // 运行期边界统一由 apply_content_bounds 维护（chrome 页挂载后会上报真实高度修正）
    let chrome = win.add_child(
        // 轻量入口 chrome.html（P1）：只渲染顶栏，不加载完整 SPA（内存优化，见 src/light/chrome.ts）
        WebviewBuilder::new(chrome_label(i), WebviewUrl::App("chrome.html".into()))
            .additional_browser_args(crate::ADDITIONAL_BROWSER_ARGS),
        LogicalPosition::new(0.0, 0.0),
        LogicalSize::new(DEFAULT_WIN_W, DEFAULT_CHROME_HEIGHT),
    );
    if let Err(e) = chrome {
        log::warn!("应用内浏览器 chrome webview 预创建失败: {e}");
    }

    let ev_app = app.clone();
    win.on_window_event(move |event| match event {
        // 关闭 = 隐藏 + 清空 tab + 复位空白页（铁律：不销毁窗口，槽位随之空闲）。
        // 必须走 hide_slot 与 chrome 页关闭同一条清理路径：只清 tab 不导航回
        // about:blank 的话，最后访问页面的 DOM/JS 活堆会一直驻留 renderer
        tauri::WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            hide_slot(&ev_app, i);
        }
        tauri::WindowEvent::Resized(_) => {
            apply_content_bounds(&ev_app, i);
        }
        _ => {}
    });
}

// ---------------------------------------------------------------------------
// 窗口/内容操作辅助
// ---------------------------------------------------------------------------

fn slot_visible(app: &AppHandle, i: usize) -> bool {
    app.get_window(&win_label(i))
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
}

fn content_webview(app: &AppHandle, i: usize) -> Result<Webview, String> {
    app.get_webview(&content_label(i))
        .ok_or_else(|| "应用内浏览器未初始化".to_string())
}

fn navigate_content(app: &AppHandle, i: usize, url: &str) -> Result<(), String> {
    let wv = content_webview(app, i)?;
    let parsed = Url::parse(url).map_err(err_str)?;
    wv.navigate(parsed).map_err(err_str)
}

fn eval_content(app: &AppHandle, i: usize, js: &str) -> Result<(), String> {
    let wv = content_webview(app, i)?;
    wv.eval(js).map_err(err_str)
}

/// 池窗口内部布局：chrome webview = 顶部条（0,0 ~ 全宽×chrome 高度），
/// content webview = 顶部条以下其余区域（逻辑 px）。
/// ⚠️ 两个子 webview 都要维护：chrome 创建时给的是全窗尺寸，若不在此收缩，
/// 它不透明的页面底色会盖死下方真正加载网页的 content（实测踩过：独立窗口打开一片空白）。
fn apply_content_bounds(app: &AppHandle, i: usize) {
    let Some(win) = app.get_window(&win_label(i)) else {
        return;
    };
    let Ok(scale) = win.scale_factor() else {
        return;
    };
    let Ok(size) = win.inner_size() else {
        return;
    };
    let w = size.width as f64 / scale;
    let h = size.height as f64 / scale;
    let ch = SLOTS
        .lock()
        .ok()
        .and_then(|slots| slots.get(i).map(|s| s.chrome_height))
        .unwrap_or(DEFAULT_CHROME_HEIGHT);
    // chrome：顶部条（宽度必须随窗口实时取，否则窗口拉伸后顶栏不跟随）
    if let Some(chrome) = app.get_webview(&chrome_label(i)) {
        let _ = chrome.set_bounds(tauri::Rect {
            position: tauri::Position::Logical(LogicalPosition::new(0.0, 0.0)),
            size: tauri::Size::Logical(LogicalSize::new(w.max(1.0), ch)),
        });
    }
    // content：顶部条以下
    if let Ok(wv) = content_webview(app, i) {
        let rest = (h - ch).max(1.0);
        let _ = wv.set_bounds(tauri::Rect {
            position: tauri::Position::Logical(LogicalPosition::new(0.0, ch)),
            size: tauri::Size::Logical(LogicalSize::new(w.max(1.0), rest)),
        });
    }
}

fn emit_tabs(app: &AppHandle, i: usize) {
    let payload = {
        let Ok(slots) = SLOTS.lock() else {
            return;
        };
        let Some(s) = slots.get(i) else { return };
        json!({ "slot": i, "tabs": s.tabs, "active": s.active })
    };
    let _ = app.emit_to(chrome_label(i), "suda-browser-tabs", payload);
}

fn show_slot(app: &AppHandle, i: usize) {
    let Some(win) = app.get_window(&win_label(i)) else {
        return;
    };
    apply_content_bounds(app, i);
    // 先恢复内存级别再显示（webview_mem：chrome/content 双 webview 一起回 Normal）
    crate::webview_mem::on_slot(app, i, true);
    if let Ok(wv) = content_webview(app, i) {
        let _ = wv.show();
    }
    let _ = win.unminimize();
    let _ = win.show();
    let _ = win.set_focus();
    if let Ok(mut slots) = SLOTS.lock() {
        if let Some(s) = slots.get_mut(i) {
            s.last_shown_ms = now_ms();
        }
    }
}

fn hide_slot(app: &AppHandle, i: usize) {
    if let Some(win) = app.get_window(&win_label(i)) {
        let _ = win.hide();
    }
    if let Ok(wv) = content_webview(app, i) {
        let _ = wv.hide();
        // 复位到空白页：访问过的页面若留在 webview 里，其 DOM/JS 活堆会一直占着
        // renderer 内存（Low 只吐缓存吐不掉活堆）。tab 状态反正已清、下次打开必然
        // 重新 navigate，这里卸掉页面让 renderer 回到空白地板。navigate 属于
        // 约定 41 允许的运行期操作（show/hide/navigate/set_bounds/eval）
        let _ = wv.navigate(about_blank());
    }
    // 隐藏后把 chrome/content 双 webview 的内存目标级别降到 Low（webview_mem）
    crate::webview_mem::on_slot(app, i, false);
    if let Ok(mut slots) = SLOTS.lock() {
        if let Some(s) = slots.get_mut(i) {
            s.tabs.clear();
            s.active = 0;
        }
    }
    emit_tabs(app, i);
}

fn current_tab_url(i: usize) -> Option<String> {
    let slots = SLOTS.lock().ok()?;
    let s = slots.get(i)?;
    s.tabs.get(s.active).cloned()
}

// ---------------------------------------------------------------------------
// 独立窗口池命令
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct OpenResult {
    pub slot: usize,
    pub index: usize,
    pub reused: bool,
}

/// 打开速达网页资源到独立应用内浏览器（URL 取自数据库：仅 Web 类型 + http/https）。
/// 必须是 async 命令：首次打开时要在运行期建池窗口，若在主线程上同步 build
/// WebView2 会卡死消息泵；async 命令跑在异步运行时线程，建窗消息投递回主循环执行。
#[tauri::command]
pub async fn suda_browser_open(
    app: AppHandle,
    state: State<'_, DbState>,
    id: i64,
) -> Result<OpenResult, String> {
    let url = {
        let conn = state.0.lock().map_err(err_str)?;
        let res = resource::get(&conn, id).map_err(err_str)?;
        if !matches!(res.kind, ResourceKind::Web) {
            return Err("仅网页资源支持应用内打开".to_string());
        }
        let url = validate_web_url(&res.target)?;
        let _ = resource::touch(&conn, id);
        url
    };
    open_in_pool(&app, &url)
}

/// 按 URL 打开（面板「转独立窗口」、chrome 页新窗口接管等入口）。
/// async 理由同 suda_browser_open：首次可能要在运行期建池窗口。
#[tauri::command]
pub async fn suda_browser_open_url(app: AppHandle, url: String) -> Result<OpenResult, String> {
    let url = validate_web_url(&url)?;
    open_in_pool(&app, &url)
}

/// 同步上下文（扩展 API）用：后台线程打开，不阻塞调用线程
pub(crate) fn spawn_open_url(app: AppHandle, url: String) {
    std::thread::spawn(move || {
        if let Err(e) = validate_web_url(&url).and_then(|u| open_in_pool(&app, &u).map(|_| ())) {
            log::warn!("扩展链接在应用内浏览器打开失败（{url}）: {e}");
        }
    });
}

/// 按 URL 在独立应用内浏览器窗口打开（`suda_browser_open_url` 命令的内核）。
///
/// 供其它后端模块复用（搜索浮窗的资源路由要「不亮主窗地打开网页」）；URL 照旧
/// 经 `validate_web_url` 校验，与命令路径同一道闸。
pub(crate) fn open_in_pool_value(app: &AppHandle, url: &str) -> Result<OpenResult, String> {
    let url = validate_web_url(url)?;
    open_in_pool(app, &url)
}

/// 池选路：① 同地址复用 → ② 最近显示的可见窗口开新 tab → ③ 空闲窗口 → ④ POOL_FULL
fn open_in_pool(app: &AppHandle, url: &str) -> Result<OpenResult, String> {
    ensure_slots();
    // 池窗口按需创建（默认面板模式不会走到这里）；首次「在独立窗口打开」多一次建窗
    ensure_pool_windows(app)?;

    // ① 同地址复用（完整 URL 精确匹配起步，ADR 0011 可逆默认）
    let reuse = {
        let slots = SLOTS.lock().map_err(err_str)?;
        slots.iter().enumerate().find_map(|(i, s)| {
            s.tabs
                .iter()
                .position(|t| t == url)
                .map(|idx| (i, idx))
        })
    };
    if let Some((i, idx)) = reuse {
        if let Ok(mut slots) = SLOTS.lock() {
            if let Some(s) = slots.get_mut(i) {
                s.active = idx;
            }
        }
        show_slot(app, i);
        emit_tabs(app, i);
        return Ok(OpenResult {
            slot: i,
            index: idx,
            reused: true,
        });
    }

    // ② 已有可见窗口 → 作为新 tab 落进最近显示的那扇
    let mut candidates: Vec<(u64, usize)> = {
        let slots = SLOTS.lock().map_err(err_str)?;
        slots
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.tabs.is_empty())
            .map(|(i, s)| (s.last_shown_ms, i))
            .collect()
    };
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    let tab_target = candidates
        .into_iter()
        .map(|(_, i)| i)
        .find(|&i| slot_visible(app, i));
    if let Some(i) = tab_target {
        let index = {
            let mut slots = SLOTS.lock().map_err(err_str)?;
            let s = slots.get_mut(i).ok_or("无效的窗口槽位")?;
            s.tabs.push(url.to_string());
            s.active = s.tabs.len() - 1;
            s.active
        };
        show_slot(app, i);
        navigate_content(app, i, url)?;
        emit_tabs(app, i);
        return Ok(OpenResult {
            slot: i,
            index,
            reused: false,
        });
    }

    // ③ 空闲窗口（无 tab；兜底：隐藏但残留 tab 的陈旧槽位也回收复用）
    let (free, stale) = {
        let slots = SLOTS.lock().map_err(err_str)?;
        (
            slots.iter().position(|s| s.tabs.is_empty()),
            slots
                .iter()
                .enumerate()
                .find(|(i, s)| !s.tabs.is_empty() && !slot_visible(app, *i))
                .map(|(i, _)| i),
        )
    };
    let slot = match free.or(stale) {
        Some(i) => i,
        None => {
            return Err(
                format!("POOL_FULL:应用内浏览器窗口已开满（{POOL_SIZE} 个），请先关闭一个"),
            )
        }
    };
    {
        let mut slots = SLOTS.lock().map_err(err_str)?;
        let s = slots.get_mut(slot).ok_or("无效的窗口槽位")?;
        s.tabs = vec![url.to_string()];
        s.active = 0;
    }
    show_slot(app, slot);
    navigate_content(app, slot, url)?;
    emit_tabs(app, slot);
    Ok(OpenResult {
        slot,
        index: 0,
        reused: false,
    })
}

/// 新窗口请求接管：chrome 页把 target=_blank 的 URL 交回来，落成当前窗口的新 tab
#[tauri::command]
pub fn suda_browser_open_tab(app: AppHandle, slot: usize, url: String) -> Result<(), String> {
    let url = validate_web_url(&url)?;
    let index = {
        let mut slots = SLOTS.lock().map_err(err_str)?;
        let s = slots.get_mut(slot).ok_or("无效的窗口槽位")?;
        s.tabs.push(url.clone());
        s.active = s.tabs.len() - 1;
        s.active
    };
    show_slot(&app, slot);
    navigate_content(&app, slot, &url)?;
    emit_tabs(&app, slot);
    log::info!("应用内浏览器新 tab 接管：slot={slot} index={index} url={url}");
    Ok(())
}

#[tauri::command]
pub fn suda_browser_activate_tab(app: AppHandle, slot: usize, index: usize) -> Result<(), String> {
    let url = {
        let mut slots = SLOTS.lock().map_err(err_str)?;
        let s = slots.get_mut(slot).ok_or("无效的窗口槽位")?;
        if index >= s.tabs.len() {
            return Err("无效的 tab 序号".to_string());
        }
        s.active = index;
        s.tabs[index].clone()
    };
    show_slot(&app, slot);
    navigate_content(&app, slot, &url)?;
    emit_tabs(&app, slot);
    Ok(())
}

#[tauri::command]
pub fn suda_browser_close_tab(app: AppHandle, slot: usize, index: usize) -> Result<(), String> {
    let remaining = {
        let mut slots = SLOTS.lock().map_err(err_str)?;
        let s = slots.get_mut(slot).ok_or("无效的窗口槽位")?;
        if index >= s.tabs.len() {
            return Err("无效的 tab 序号".to_string());
        }
        s.tabs.remove(index);
        if s.active >= s.tabs.len() {
            s.active = s.tabs.len().saturating_sub(1);
        }
        s.tabs.len()
    };
    if remaining == 0 {
        hide_slot(&app, slot);
    } else {
        if let Some(url) = current_tab_url(slot) {
            navigate_content(&app, slot, &url)?;
        }
        emit_tabs(&app, slot);
    }
    Ok(())
}

/// 关闭整扇窗口（chrome 页 X / 主窗入口）：隐藏 + 清空 tab，窗口回池
#[tauri::command]
pub fn suda_browser_close(app: AppHandle, slot: usize) -> Result<(), String> {
    hide_slot(&app, slot);
    Ok(())
}

/// 地址栏导航（替换当前 tab 的 URL）
#[tauri::command]
pub fn suda_browser_navigate(app: AppHandle, slot: usize, url: String) -> Result<(), String> {
    let url = validate_web_url(&url)?;
    {
        let mut slots = SLOTS.lock().map_err(err_str)?;
        let s = slots.get_mut(slot).ok_or("无效的窗口槽位")?;
        if s.tabs.is_empty() {
            return Err("窗口没有打开的标签".to_string());
        }
        s.tabs[s.active] = url.clone();
    }
    navigate_content(&app, slot, &url)?;
    emit_tabs(&app, slot);
    Ok(())
}

#[tauri::command]
pub fn suda_browser_back(app: AppHandle, slot: usize) -> Result<(), String> {
    eval_content(&app, slot, "history.back()")
}

#[tauri::command]
pub fn suda_browser_forward(app: AppHandle, slot: usize) -> Result<(), String> {
    eval_content(&app, slot, "history.forward()")
}

#[tauri::command]
pub fn suda_browser_reload(app: AppHandle, slot: usize) -> Result<(), String> {
    eval_content(&app, slot, "location.reload()")
}

/// 顶栏「用系统浏览器打开」出口：当前 tab URL 交系统默认浏览器，窗口保持不动
#[tauri::command]
pub fn suda_browser_open_system(slot: usize) -> Result<(), String> {
    let url = current_tab_url(slot).ok_or("窗口没有打开的标签")?;
    crate::process::open_url(&url)
}

/// chrome 页挂载/重渲染后上报顶栏实测高度，content 边界随之收缩
#[tauri::command]
pub fn suda_browser_chrome_height(app: AppHandle, slot: usize, height: f64) -> Result<(), String> {
    {
        let mut slots = SLOTS.lock().map_err(err_str)?;
        let s = slots.get_mut(slot).ok_or("无效的窗口槽位")?;
        s.chrome_height = height.clamp(32.0, 160.0);
    }
    apply_content_bounds(&app, slot);
    Ok(())
}

#[derive(Serialize)]
pub struct SlotSnapshot {
    pub slot: usize,
    pub tabs: Vec<String>,
    pub active: usize,
}

/// chrome 页挂载时拉取初始状态（显示前的事件不补发，与 clipboard-shown 同款约定）
#[tauri::command]
pub fn suda_browser_state(slot: usize) -> Result<SlotSnapshot, String> {
    ensure_slots();
    let slots = SLOTS.lock().map_err(err_str)?;
    let s = slots.get(slot).ok_or("无效的窗口槽位")?;
    Ok(SlotSnapshot {
        slot,
        tabs: s.tabs.clone(),
        active: s.active,
    })
}

#[derive(Serialize)]
pub struct SlotSummary {
    pub slot: usize,
    pub tabs: Vec<String>,
    pub active: usize,
    pub visible: bool,
}

/// 窗口池概览（主窗侧展示「哪些窗口开着」；池满提示的后续管理用）
#[tauri::command]
pub fn suda_browser_slots(app: AppHandle) -> Result<Vec<SlotSummary>, String> {
    ensure_slots();
    let slots = SLOTS.lock().map_err(err_str)?;
    Ok(slots
        .iter()
        .enumerate()
        .map(|(i, s)| SlotSummary {
            slot: i,
            tabs: s.tabs.clone(),
            active: s.active,
            visible: slot_visible(&app, i),
        })
        .collect())
}

// ---------------------------------------------------------------------------
// 主窗内嵌面板命令
// ---------------------------------------------------------------------------

fn panel_webview(app: &AppHandle) -> Result<Webview, String> {
    // 面板按需创建、关闭即销毁：查表为空 = 当前没有打开的面板（show 完成前的 bounds 上报、
    // hide 之后迟到的命令都会走到这里，调用方一律 .catch 吞掉）
    app.get_webview(PANEL_LABEL)
        .ok_or_else(|| "速达网页面板未打开".to_string())
}

fn set_panel_bounds(wv: &Webview, x: f64, y: f64, w: f64, h: f64) -> Result<(), String> {
    wv.set_bounds(tauri::Rect {
        position: tauri::Position::Logical(LogicalPosition::new(x.max(0.0), y.max(0.0))),
        size: tauri::Size::Logical(LogicalSize::new(w.max(80.0), h.max(80.0))),
    })
    .map_err(err_str)
}

/// 面板隐藏态界外停泊：挪出父窗客户区（负坐标），即使 hide() 失效也吃不到鼠标输入
/// （PANEL_PARK_* 常量注释有完整事故记录）。失败只落日志：停泊是兜底，不该打断 hide 主流程
fn park_panel(wv: &Webview) {
    let rect = tauri::Rect {
        position: tauri::Position::Logical(LogicalPosition::new(PANEL_PARK_X, PANEL_PARK_Y)),
        size: tauri::Size::Logical(LogicalSize::new(PANEL_PLACEHOLDER_W, PANEL_PLACEHOLDER_H)),
    };
    if let Err(e) = wv.set_bounds(rect) {
        log::warn!("速达网页面板界外停泊失败: {e}");
    }
}

/// 销毁面板 webview（释放 renderer，下次打开重新建）。幂等：不存在即无事。
///
/// 先界外停泊再 close：close 触发的 wry drop 发生在主线程，停泊保证「关闭已发出、尚未
/// 生效」的一瞬也吃不到输入、不显形。`Webview::close` 内部会同步移除 tauri 的 webview 表项，
/// 此后 `get_webview` 为 None。依赖 wry ≥ 0.57.4 才不会误摘主窗的父窗口子类（见模块头）。
fn destroy_panel(app: &AppHandle) {
    let Some(wv) = app.get_webview(PANEL_LABEL) else {
        return;
    };
    park_panel(&wv);
    match wv.close() {
        Ok(()) => log::info!("速达网页面板 webview 已销毁"),
        Err(e) => log::warn!("速达网页面板销毁失败（已由界外停泊兜底不可见）: {e}"),
    }
}

/// 打开速达网页资源到内嵌面板（URL 取自数据库：仅 Web 类型 + http/https）。
/// 面板不存在则按需创建——首次打开多一次建窗 + 页面加载（100–300ms 量级），用户主动点击可接受。
///
/// 必须是 async 命令：建窗在主线程上会卡死消息泵（见 ensure_panel）；建窗本体经
/// `spawn_blocking` 丢到阻塞线程池，`rx.recv()` 的等待不占异步运行时的 worker（约定 41 ①）。
#[tauri::command]
pub async fn suda_panel_show(
    app: AppHandle,
    state: State<'_, DbState>,
    id: i64,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> Result<(), String> {
    // 代次在函数入口就取（尽早）：hide 之后才被调度到这里的旧 show 会立刻作废
    let my_gen = PANEL_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    PANEL_LAST_SHOW.store(my_gen, Ordering::SeqCst);
    let url = {
        let conn = state.0.lock().map_err(err_str)?;
        let res = resource::get(&conn, id).map_err(err_str)?;
        if !matches!(res.kind, ResourceKind::Web) {
            return Err("仅网页资源支持应用内打开".to_string());
        }
        let url = validate_web_url(&res.target)?;
        let _ = resource::touch(&conn, id);
        url
    };
    let build_app = app.clone();
    let wv = tauri::async_runtime::spawn_blocking(move || ensure_panel(&build_app))
        .await
        .map_err(|e| format!("面板创建任务异常: {e}"))??;
    // 只保留「当前最新意图」的 show 继续：被更晚的 show 取代 → 交给它；
    // 被 hide 取代 → 销毁刚建的面板（hide 当时查表为空只能 no-op），不留孤儿 renderer
    let cur = PANEL_GEN.load(Ordering::SeqCst);
    if cur != my_gen {
        if PANEL_LAST_SHOW.load(Ordering::SeqCst) != cur {
            destroy_panel(&app);
        }
        return Ok(());
    }
    wv.navigate(Url::parse(&url).map_err(err_str)?)
        .map_err(err_str)?;
    if PANEL_GEN.load(Ordering::SeqCst) != my_gen {
        return Ok(());
    }
    set_panel_bounds(&wv, x, y, w, h)?;
    if PANEL_GEN.load(Ordering::SeqCst) != my_gen {
        return Ok(());
    }
    wv.show().map_err(err_str)
}

/// 面板内容区边界跟随（主窗缩放/布局变化时由前端 ResizeObserver 上报，逻辑 px）
#[tauri::command]
pub fn suda_panel_bounds(app: AppHandle, x: f64, y: f64, w: f64, h: f64) -> Result<(), String> {
    let wv = panel_webview(&app)?;
    set_panel_bounds(&wv, x, y, w, h)
}

/// 关闭面板 = 销毁 webview（释放 renderer，下次打开重新建）。幂等：不存在即无事。
///
/// 保持**同步命令**是刻意的：同步命令在主线程按 IPC 消息顺序执行，与 async 的 show 组合出
/// 严格顺序——「hide → 立刻 show」时 hide 的 close 必先完成（webview 表已移除），show 查表
/// 为空才会新建；若 hide 也改 async，两条命令在各自的线程池线程上赛跑，hide 的 close 可能
/// 落在 show 复用之后，把刚打开的面板关掉。
#[tauri::command]
pub fn suda_panel_hide(app: AppHandle) -> Result<(), String> {
    PANEL_GEN.fetch_add(1, Ordering::SeqCst);
    destroy_panel(&app);
    Ok(())
}

/// 面板地址栏导航（无资源 id，不写最近使用）
#[tauri::command]
pub fn suda_panel_navigate(app: AppHandle, url: String) -> Result<(), String> {
    let url = validate_web_url(&url)?;
    let wv = panel_webview(&app)?;
    wv.navigate(Url::parse(&url).map_err(err_str)?)
        .map_err(err_str)
}

#[tauri::command]
pub fn suda_panel_back(app: AppHandle) -> Result<(), String> {
    let wv = panel_webview(&app)?;
    wv.eval("history.back()").map_err(err_str)
}

#[tauri::command]
pub fn suda_panel_forward(app: AppHandle) -> Result<(), String> {
    let wv = panel_webview(&app)?;
    wv.eval("history.forward()").map_err(err_str)
}

#[tauri::command]
pub fn suda_panel_reload(app: AppHandle) -> Result<(), String> {
    let wv = panel_webview(&app)?;
    wv.eval("location.reload()").map_err(err_str)
}

#[cfg(test)]
mod tests {
    use super::validate_web_url;

    #[test]
    fn web_url_whitelist() {
        assert!(validate_web_url("https://example.com").is_ok());
        assert!(validate_web_url(" http://example.com ").is_ok());
        assert!(validate_web_url("file:///C:/Windows").is_err());
        assert!(validate_web_url("javascript:alert(1)").is_err());
        assert!(validate_web_url("example.com").is_err());
    }
}
