//! macOS 平台专属装配：原生应用菜单、应用激活（Dock/⌘Tab/全局快捷键唤出）、
//! 系统隐私权限探测。
//!
//! 为什么必须有原生菜单：macOS 的快捷键分发是「菜单 key equivalent」优先的——
//! WKWebView 拿到 ⌘C/⌘V/⌘X/⌘A/⌘Z 之前，事件先由菜单系统匹配。应用没有 Edit 菜单，
//! 这些组合键在页面里就是死键（连输入框里都复制粘贴不了）。所以「自绘 UI」这件事
//! 不能延伸到菜单：macOS 必须有一份带标准预置项的原生菜单，哪怕界面上看不见它。
//!
//! 菜单项命名与 Windows 侧托盘菜单保持同一套中文口径（显示/隐藏/重启/退出）。

#[cfg(target_os = "macos")]
use tauri::menu::{
    MenuBuilder, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder,
};
use tauri::AppHandle;
#[cfg(target_os = "macos")]
use tauri::Emitter;

/// 自定义菜单项 id：主窗前端据此切设置页
pub const MENU_OPEN_SETTINGS: &str = "app-open-settings";
/// 自定义菜单项 id：隐藏主窗到菜单栏（不退出）
pub const MENU_HIDE_MAIN: &str = "app-hide-main";
/// 自定义菜单项 id：重启应用（走 updater::relaunch_app）
pub const MENU_RESTART: &str = "app-restart";

/// 应用显示名（macOS 菜单栏里显示的名字）
#[cfg(target_os = "macos")]
const APP_NAME: &str = "x-hub";

/// 装配 macOS 原生菜单。
///
/// 结构：**x-hub**（关于/设置/服务/隐藏/退出）· 编辑 · 显示 · 窗口。
/// 「退出」用预置项（走 NSApp terminate → 触发我们的 RunEvent::Exit 清理），
/// 「关闭窗口」预置项的语义与自绘窗口的关闭一致（隐藏到菜单栏，见 lib.rs 的
/// CloseRequested 拦截），所以这里可以放心用系统预置项。
#[cfg(target_os = "macos")]
pub fn setup(app: &tauri::App) -> tauri::Result<()> {
    let about = PredefinedMenuItem::about(app, Some(&format!("关于 {APP_NAME}")), None)?;
    let settings = MenuItemBuilder::with_id(MENU_OPEN_SETTINGS, "设置…")
        .accelerator("CmdOrCtrl+,")
        .build(app)?;
    let services = PredefinedMenuItem::services(app, None)?;
    let hide = PredefinedMenuItem::hide(app, None)?;
    let hide_others = PredefinedMenuItem::hide_others(app, None)?;
    let show_all = PredefinedMenuItem::show_all(app, None)?;
    let quit = PredefinedMenuItem::quit(app, None)?;

    let app_menu = SubmenuBuilder::new(app, APP_NAME)
        .item(&about)
        .item(&settings)
        .separator()
        .item(&services)
        .separator()
        .item(&hide)
        .item(&hide_others)
        .item(&show_all)
        .separator()
        .item(&quit)
        .build()?;

    // 编辑菜单：这一组是「WKWebView 里能复制粘贴」的前提（见文件头说明）
    let edit_menu = SubmenuBuilder::new(app, "编辑")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;

    // 显示菜单：隐藏到菜单栏（⌘W 的等价物）+ 重启
    let hide_main = MenuItemBuilder::with_id(MENU_HIDE_MAIN, "隐藏主窗口")
        .accelerator("CmdOrCtrl+W")
        .build(app)?;
    let restart = MenuItemBuilder::with_id(MENU_RESTART, "重启 x-hub")
        .accelerator("CmdOrCtrl+Shift+R")
        .build(app)?;
    let view_menu = SubmenuBuilder::new(app, "显示")
        .item(&hide_main)
        .item(&restart)
        .separator()
        .fullscreen()
        .build()?;

    // 不放系统预置的「关闭窗口」：它默认 ⌘W，与上面自定义的「隐藏主窗口 ⌘W」同键重复，
    // AppKit 匹配到哪个看注册顺序；关闭语义已由隐藏（CloseRequested 拦截）承担。
    let window_menu = SubmenuBuilder::new(app, "窗口")
        .minimize()
        .separator()
        .item(&PredefinedMenuItem::bring_all_to_front(app, None)?)
        .build()?;

    let menu = MenuBuilder::new(app)
        .item(&app_menu)
        .item(&edit_menu)
        .item(&view_menu)
        .item(&window_menu)
        .build()?;

    app.set_menu(menu)?;
    log::info!("macOS 原生应用菜单已装配");
    Ok(())
}

/// 处理自定义菜单项（由 lib.rs 的 on_menu_event 调用）。
#[cfg(target_os = "macos")]
pub fn handle_menu_event(app: &AppHandle, id: &str) {
    match id {
        MENU_OPEN_SETTINGS => {
            log::info!("[菜单] 打开设置");
            crate::tray::show_window(app);
            // 主窗前端常驻监听该事件切到设置页（index.vue 的 on('menu-open-settings')）
            let _ = app.emit("menu-open-settings", ());
        }
        MENU_HIDE_MAIN => {
            log::info!("[菜单] 隐藏主窗口");
            crate::tray::hide_window(app);
        }
        MENU_RESTART => {
            log::info!("[菜单] 重启应用");
            crate::updater::relaunch_app(app, true);
        }
        _ => {}
    }
}

/// 把应用从后台拉到前台。
///
/// macOS 的窗口 z 序是「应用级」的：只调 `window.set_focus()`，若应用本身在后台
/// （例如主窗被托盘隐藏后由全局快捷键唤出），窗口可能只是在自己应用内部「前置」，
/// 用户看到的仍是别的应用。故必须先 `show()`（NSApp unhide）+ 确保激活策略是
/// Regular（有 Dock 图标、可成为前台应用），再 focus 窗口。
#[cfg(target_os = "macos")]
pub fn activate(app: &AppHandle) {
    // 用户可能在系统设置里把应用设成了「辅助」类后台程序；唤出前统一拉回 Regular
    #[allow(deprecated)]
    {
        let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);
        let _ = app.show();
    }
}

/// 非 macOS：无动作（Windows/Linux 由各自窗口激活逻辑处理）
#[cfg(not(target_os = "macos"))]
pub fn activate(_app: &AppHandle) {}

/// 打开系统设置的某个隐私面板（TCC 授权引导）。
///
/// macOS 不允许应用自己授予「辅助功能 / 屏幕录制」权限，只能把用户送到对应面板；
/// 用户授权后部分权限需重启进程才生效，这里只负责跳转。
#[cfg(target_os = "macos")]
pub fn open_privacy_pane(pane: &str) -> Result<(), String> {
    // 合法值：Accessibility / ScreenCapture / Automation / InputMonitoring / FullDiskAccess
    let allowed = [
        "Privacy_Accessibility",
        "Privacy_ScreenCapture",
        "Privacy_Automation",
        "Privacy_ListenEvent",
        "Privacy_AllFiles",
    ];
    if !allowed.contains(&pane) {
        return Err(format!("未知的隐私面板: {pane}"));
    }
    let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
    crate::process::open_url(&url)
}

#[cfg(not(target_os = "macos"))]
pub fn open_privacy_pane(_pane: &str) -> Result<(), String> {
    Err("仅 macOS 支持".into())
}

/// 当前进程是否被授予「辅助功能」权限（剪贴板浮层的自动粘贴需要）。
///
/// macOS 的判定接口 `AXIsProcessTrustedWithOptions` 会顺带弹出系统授权引导，这里
/// 用 `AXIsProcessTrusted`（只查询、不弹窗）——授权引导交给系统的自然时机（首次
/// 真正尝试注入按键时），避免一启动就弹窗骚扰。
#[cfg(target_os = "macos")]
pub fn accessibility_trusted() -> bool {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        // macOS 的 Boolean 是 unsigned char（0/1），不是 C99 的 bool——按 u8 声明避免 FFI UB
        fn AXIsProcessTrusted() -> u8;
    }
    unsafe { AXIsProcessTrusted() != 0 }
}

#[cfg(not(target_os = "macos"))]
pub fn accessibility_trusted() -> bool {
    true
}

/// 当前进程是否已获得「屏幕录制」权限（截图 / GIF 录屏需要）。
///
/// 用 `CGPreflightScreenCaptureAccess`（10.15+）：只查询、不弹窗，返回值即当前状态。
/// 首次真正采集画面时系统会自动弹一次授权框。
#[cfg(target_os = "macos")]
pub fn screen_capture_allowed() -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
    }
    unsafe { CGPreflightScreenCaptureAccess() }
}

#[cfg(not(target_os = "macos"))]
pub fn screen_capture_allowed() -> bool {
    true
}

/// Dock 图标点击（Reopen）：把主窗唤回来。
///
/// 不能只看 AppKit 的 `has_visible_windows`——悬浮球是常驻可见窗，主窗隐藏时它仍在，
/// 那样回调永远「认为有窗口」而把主窗冷落。统一看主窗自己的可见性。
#[cfg(target_os = "macos")]
pub fn handle_reopen(app: &AppHandle, _has_visible_windows: bool) {
    let Some(window) = crate::main_window(app) else {
        return;
    };
    let main_visible = window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(false);
    if !main_visible {
        crate::tray::show_window(app);
    } else {
        // 主窗已在：macOS 惯例是把应用与此窗提升到前台
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        activate(app);
    }
}

/// 非 macOS：Dock Reopen 语义不存在，空实现供 lib.rs 跨平台调用
#[cfg(not(target_os = "macos"))]
pub fn handle_reopen(_app: &AppHandle, _has_visible_windows: bool) {}
