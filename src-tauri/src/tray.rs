use std::sync::atomic::{AtomicBool, Ordering};

use tauri::menu::{ContextMenu, Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
#[cfg(not(target_os = "macos"))]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
use tauri::{AppHandle, Manager};

/// 主窗口显隐的「自维护」状态位：Windows 上 WebView2 子窗口会让 `is_visible()`/`is_focused()`
/// 在部分环境（多屏/远程桌面/DPI 缩放/隐藏后）返回不准确的值，导致全局快捷键切换主窗口失效。
/// 这里以「我们自己的 show/hide 调用」为准，避免依赖系统接口。
static MAIN_WINDOW_VISIBLE: AtomicBool = AtomicBool::new(true);

/// 主窗当前显隐状态（floating_ball 等模块联动用）
pub fn is_main_window_visible() -> bool {
    MAIN_WINDOW_VISIBLE.load(Ordering::SeqCst)
}

/// 托盘 / 悬浮球右键菜单共用构造：文案改这里两处同步生效（ADR 0004「改一处两处生效」）。
/// prefix 用于区分事件来源：托盘 ""（show/hide/quit），悬浮球 "fb-"（fb-show/...），
/// 悬浮球菜单事件走 app.on_menu_event，与托盘菜单事件互不干扰。
fn build_menu(app: &AppHandle, prefix: &str) -> tauri::Result<Menu<tauri::Wry>> {
    let show_item = MenuItem::with_id(app, format!("{prefix}show"), "显示主窗口", true, None::<&str>)?;
    let hide_item = MenuItem::with_id(app, format!("{prefix}hide"), "隐藏主窗口", true, None::<&str>)?;
    let separator = tauri::menu::PredefinedMenuItem::separator(app)?;
    let restart_item = MenuItem::with_id(app, format!("{prefix}restart"), "重启", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, format!("{prefix}quit"), "退出", true, None::<&str>)?;
    Menu::with_items(app, &[&show_item, &hide_item, &separator, &restart_item, &quit_item])
}

/// macOS 菜单栏图标：从应用图标里抽出「白色 X 图形」的 alpha 通道做成**模板图标**。
///
/// 菜单栏图标必须是模板图（`icon_as_template`）：系统按明暗自动反色，深色菜单栏
/// 显示白、浅色显示黑。直接把彩色应用图标丢进菜单栏会是一块彩色方块——模板化会把
/// 整块圆角背景也变成实心色块，所以这里只保留「图形本体」：应用 logo 的白色 X 在
/// 深蓝底色上，取每像素最小通道做阈值即可把图形与底色分开（白色 min≈255，
/// 品牌蓝 min≈91，内圈浅蓝被部分保留，视觉上正好是那圈装饰环）。
#[cfg(target_os = "macos")]
fn template_tray_icon() -> Option<tauri::image::Image<'static>> {
    /// 菜单栏图标逻辑尺寸 22×22（与系统其它状态栏图形一致）
    const SIZE: u32 = 22;
    let bytes = include_bytes!("../icons/icon.png");
    let source = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = source.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let scaled = image::imageops::resize(
        &source,
        SIZE,
        SIZE,
        image::imageops::FilterType::Lanczos3,
    );
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for px in scaled.pixels() {
        // 模板图只看 alpha；RGB 置黑（系统会自行着色）
        let min_channel = px[0].min(px[1]).min(px[2]) as f32;
        let alpha = ((min_channel - 150.0) / 105.0).clamp(0.0, 1.0);
        rgba.extend_from_slice(&[0, 0, 0, (alpha * 255.0).round() as u8]);
    }
    Some(tauri::image::Image::new_owned(rgba, SIZE, SIZE))
}

pub fn setup(app: &tauri::App) -> tauri::Result<()> {
    let menu = build_menu(app.handle(), "")?;

    // macOS 用模板图（自适应明暗菜单栏）；其它平台仍用应用图标
    #[cfg(target_os = "macos")]
    let icon = template_tray_icon()
        .or_else(|| app.default_window_icon().cloned())
        .ok_or_else(|| {
            log::warn!("未找到托盘图标，使用默认图标");
            tauri::Error::AssetNotFound("default_window_icon".into())
        })?;
    #[cfg(not(target_os = "macos"))]
    let icon = app.default_window_icon().cloned().ok_or_else(|| {
        log::warn!("未找到托盘图标，使用默认图标");
        tauri::Error::AssetNotFound("default_window_icon".into())
    })?;

    // macOS 菜单栏图标标记为模板图（系统按明暗自动反色）；Tauri 2.13 起
    // `icon_as_template` 已 deprecated，改用 `icon_templated(icon)` 一步到位。
    // macOS 左键就弹菜单（系统惯例）；Windows 保持「左键切主窗、右键弹菜单」。
    #[cfg(target_os = "macos")]
    let builder = TrayIconBuilder::with_id("main-tray")
        .icon_templated(icon)
        .menu(&menu)
        .tooltip("x-hub")
        .show_menu_on_left_click(true);
    #[cfg(not(target_os = "macos"))]
    let builder = TrayIconBuilder::with_id("main-tray")
        .icon(icon)
        .menu(&menu)
        .tooltip("x-hub")
        .show_menu_on_left_click(false);

    builder
        .on_menu_event(|app, event| {
            log::info!("托盘菜单点击: {}", event.id.as_ref());
            match event.id.as_ref() {
                "show" => {
                    show_window(app);
                }
                "hide" => {
                    hide_window(app);
                }
                "restart" => {
                    log::info!("托盘重启，拉起新进程");
                    // 统一走 updater::relaunch_app（补存窗口几何/停 service/释放
                    // single-instance 互斥/清托盘图标防幽灵）；strip_hidden_arg=true
                    // 与 restart_app 命令同口径：用户主动点的重启，新进程直接弹主窗
                    crate::updater::relaunch_app(app, true);
                }
                "quit" => {
                    log::info!("托盘退出，应用结束");
                    app.exit(0);
                }
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| {
            // macOS 左键已改为弹菜单（menu_on_left_click）；tray-icon 的 mouseDown 弹菜单
            // 与 mouseUp 发 Click 事件不互斥，这里必须门控掉左键 toggle，否则会
            // 「弹菜单同时主窗跟着显隐」。
            #[cfg(not(target_os = "macos"))]
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_window(tray.app_handle());
            }
            #[cfg(target_os = "macos")]
            let _ = (tray, event);
        })
        .build(app)?;
    log::info!("系统托盘初始化完成");

    // 悬浮球右键菜单事件（fb- 前缀，见 build_menu / popup_context_menu）
    app.on_menu_event(|app, event| match event.id.as_ref() {
        "fb-show" => {
            show_window(app);
        }
        "fb-hide" => {
            hide_window(app);
        }
        "fb-restart" => {
            log::info!("悬浮球菜单重启，拉起新进程");
            crate::updater::relaunch_app(app, true);
        }
        "fb-quit" => {
            log::info!("悬浮球菜单退出，应用结束");
            app.exit(0);
        }
        _ => {}
    });
    Ok(())
}

/// 悬浮球右键菜单：弹出托盘同款菜单（floating_ball::floating_ball_context_menu 调用）
pub fn popup_context_menu(app: &AppHandle) -> tauri::Result<()> {
    let menu = build_menu(app, "fb-")?;
    if let Some(win) = app.get_webview_window(crate::floating_ball::LABEL) {
        // WebviewWindow 无公开 Window 访问器，经 AsRef<Webview>::window() 取底层窗口句柄
        menu.popup(win.as_ref().window().clone())?;
    }
    Ok(())
}

pub fn show_window(app: &AppHandle) -> bool {
    // macOS：先把应用本身拉到前台（NSApp unhide + Regular 激活策略），再显示窗口。
    // 只做 window.set_focus() 在「应用在后台」时不会把窗口带到别的应用之前。
    crate::macos::activate(app);
    match crate::main_window(app) {
        Some(window) => {
            // 启动密码：这次 show 是不是「从隐藏 / 最小化恢复」——是且开了恢复锁屏就通知前端上锁。
            // 必须在 show/unminimize 之前读状态（之后状态就变了）。
            let was_hidden = !MAIN_WINDOW_VISIBLE.load(Ordering::SeqCst);
            let was_minimized = window.is_minimized().unwrap_or(false);
            // 先恢复内存级别再显示（webview_mem：Low 态 renderer 缓存已吐，首帧前回 Normal）
            crate::webview_mem::on_shown(app, "main");
            let _ = window.show();
            let _ = window.unminimize();
            let _ = window.set_focus();
            // 窗口成为前台 ≠ 键盘焦点进了 webview：不补这一刀，用户得先点一下窗口
            // 页面才收得到 keydown（ESC 收托盘、Ctrl+K 之类全哑），见 webview_focus.rs
            crate::webview_focus::focus_webview(app, "main");
            MAIN_WINDOW_VISIBLE.store(true, Ordering::SeqCst);
            crate::floating_ball::sync_with_main(app);
            if was_hidden || was_minimized {
                crate::app_lock::request_lock_on_restore(app);
            }
            true
        }
        None => {
            log::warn!("[主窗] show_window: 未找到主窗口");
            false
        }
    }
}

pub fn hide_window(app: &AppHandle) -> bool {
    match crate::main_window(app) {
        Some(window) => {
            let _ = window.hide();
            MAIN_WINDOW_VISIBLE.store(false, Ordering::SeqCst);
            crate::webview_mem::on_hidden(app, "main");
            crate::floating_ball::sync_with_main(app);
            // 恢复锁屏：在真正看不见时就上锁（含最小化后点任务栏还原、autostart-hidden 等
            // 所有后续还原路径）——显示前就已是锁定态，不靠 show 之后的一次性事件冒闪/丢失风险。
            crate::app_lock::request_lock_on_restore(app);
            true
        }
        None => {
            log::warn!("[主窗] hide_window: 未找到主窗口");
            false
        }
    }
}

/// 悬浮球双击主窗开关：主窗「开着」（自维护可见且未最小化）→ 隐藏；否则显示并聚焦。
/// 与 toggle_window 的区别：被其他窗口盖住时也算「开着」，双击同样收起。
pub fn toggle_main_window(app: &AppHandle) {
    let minimized = crate::main_window(app)
        .and_then(|w| w.is_minimized().ok())
        .unwrap_or(false);
    if is_main_window_visible() && !minimized {
        log::info!("[悬浮球] 双击：主窗开着，隐藏");
        hide_window(app);
    } else {
        log::info!("[悬浮球] 双击：主窗未开，显示");
        show_window(app);
    }
}

/// 主窗此刻是否已在**前台**（可被快捷键收起）。
///
/// 不能用 `Window::is_focused()`：v0.9.8 起 show_window / toggle_window 会把键盘焦点
/// 用 `SetFocus` 送进 WebView2 宿主**子窗**（webview_focus.rs），Windows 随即给顶层窗
/// 发 WM_KILLFOCUS，tao 便把 `is_focused` 置为 false（window_state.rs::has_active_focus
/// = is_active && is_focused）。于是「快捷键再按一次收起」退化成「提升到前台」——
/// 表现就是用户说的『以前能收起，现在按了没反应』。
/// 判定改看 GetForegroundWindow：前台窗口永远是顶层窗，焦点在哪个子窗都不受影响。
#[cfg(target_os = "windows")]
fn is_main_window_foreground(window: &tauri::Window<tauri::Wry>) -> bool {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    match window.hwnd() {
        Ok(hwnd) => unsafe { GetForegroundWindow() == hwnd.0 as HWND },
        // 拿不到句柄时退回旧判定，至少不把「能收起」彻底堵死
        Err(_) => window.is_focused().unwrap_or(false),
    }
}

#[cfg(not(target_os = "windows"))]
fn is_main_window_foreground(window: &tauri::Window<tauri::Wry>) -> bool {
    window.is_focused().unwrap_or(false)
}

/// 切换主窗口显隐（全局快捷键 / 托盘左键共用）：
/// - 自维护状态为隐藏（已隐藏至托盘）→ 显示并聚焦
/// - 窗口最小化 → 取消最小化并聚焦
/// - 窗口可见且已在前台 → 隐藏（焦点在 webview 子窗里也算，见 is_main_window_foreground）
/// - 窗口可见但被其他窗口盖住（不在前台）→ 提升到前台，不隐藏
pub fn toggle_window(app: &AppHandle) {
    if let Some(window) = crate::main_window(app) {
        if !MAIN_WINDOW_VISIBLE.load(Ordering::SeqCst) {
            log::info!("[快捷键] toggle_window: 显示窗口");
            show_window(app);
        } else if window.is_minimized().unwrap_or(false) {
            log::info!("[快捷键] toggle_window: 取消最小化并聚焦");
            crate::webview_mem::on_shown(app, "main");
            let _ = window.unminimize();
            let _ = window.set_focus();
            // 与 show_window 同一条口径：焦点要落到 webview 里，键才进得来
            crate::webview_focus::focus_webview(app, "main");
            MAIN_WINDOW_VISIBLE.store(true, Ordering::SeqCst);
            // 从最小化恢复：开了「恢复时需要密码」就请求锁屏（窗口事件可能也发一次，幂等）
            crate::app_lock::request_lock_on_restore(app);
        } else if is_main_window_foreground(&window) {
            log::info!("[快捷键] toggle_window: 隐藏窗口");
            hide_window(app);
        } else {
            log::info!("[快捷键] toggle_window: 窗口被盖住，提升到前台");
            // macOS：应用在后台时单 set_focus 到不了前台，先做应用级激活
            crate::macos::activate(app);
            let _ = window.set_focus();
            crate::webview_focus::focus_webview(app, "main");
        }
    } else {
        log::warn!("[快捷键] toggle_window: 未找到主窗口");
    }
}
