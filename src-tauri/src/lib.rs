mod account;
mod agent;
mod api_spec;
mod app_lock;
mod autostart;
mod browsers;
mod app_icon;
mod chat;
mod chat_window;
#[cfg(target_os = "windows")]
mod clipboard;
#[cfg(not(target_os = "windows"))]
#[path = "clipboard_mac.rs"]
mod clipboard;
// 缩略图平台无关（只认「快照文件 → PNG 小图」），两个平台的 clipboard 实现与命令层共用
mod clipboard_thumb;
mod commands;
mod config;
mod credentials;
mod countdown_ticker;
mod countdown_window;
mod db;
mod extension;
mod embedding;
mod ext_protocol;
mod kb;
mod rerank;
mod ext_shortcut;
mod export_render;
mod favicon;
mod feedback;
mod file_thumb;
mod floating_ball;
mod float_window;
pub mod macos;
pub mod market;
mod models;
mod net;
mod note_io;
mod notify;
mod online;
mod paths;
mod precheck;
mod process;
mod proxy;
mod publisher;
mod recorder;
mod repo;
mod runtime;
mod search_window;
mod secret;
mod service;
mod shortcut;
pub mod signing;
mod skills;
pub mod sync;
mod suda_browser;
mod sticky_window;
mod sysmon;
mod todo_reminder;
mod todo_recurrence;
mod todo_attachments;
mod tray;
pub mod updater;
mod webview_focus;
mod webview_mem;
mod win_taskbar;
mod xhub_api;

/// WebView2 附加浏览器参数（所有窗口必须完全一致——同一 user data folder 下
/// 不同参数的环境创建会失败；tauri.conf.json 主窗的 additionalBrowserArgs 与此
/// 逐字一致，webview_mem.rs 有守卫测试）。
/// 保留 wry 默认的 --disable-features 前缀；曾带 --disable-background-timer-throttling
/// （禁用后台定时器节流），已摘除：隐藏窗口里的 JS 定时器交还浏览器自动节流
/// （钳到 ≥1s、长期隐藏降到每分钟 1 次）兜底，重量级轮询由 useAdaptivePolling
/// 按可见性/聚焦自行门控。到点类「正事」（倒计时/待办提醒）在 Rust 原生线程，
/// 不受此参数影响。
/// 内存优化 P3 追加两项（微软 WebView2 资源优化指南推荐值）：
/// - --js-flags=--scavenger_max_new_space_capacity_mb=8：压 V8 新生代堆上限，
///   降低 JS 引擎常驻内存；若主窗/编辑器出现 GC 卡顿可放宽到 16–32
/// - --disk-cache-size=33554432：磁盘缓存上限 32MB
/// ⚠️ 勿再追加 --enable-low-end-device-mode（v0.9.9 曾加、2026-11-07 摘除）：
///   低端模式合成立即可见面板上出现网格状伪影；且该参数属环境级，两处参数
///   （本常量 ↔ tauri.conf.json 主窗）不一致会导致后续 webview 创建全部失败
///   （WebView2 0x8007139F），守卫测试 webview_mem::tests::
///   additional_browser_args_match_tauri_conf 锁两处逐字一致。
pub const ADDITIONAL_BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --js-flags=--scavenger_max_new_space_capacity_mb=8 --disk-cache-size=33554432";

use commands::DbState;
use rusqlite::Connection;
use tauri::{Listener, Manager};

/// 全局 AppHandle：setup 时登记，供拿不到 handle 的上下文广播事件用
/// （如 chat.rs 的平台 400 自愈路径触发 `chat-models-changed`）。
pub static APP_HANDLE: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();

/// 主窗与扩展独立窗（ext-*）的 WebView2 设置：
/// - 始终关闭默认右键菜单（整个 WebView 生效，包括其中的所有 iframe）。页面自己用
///   `@contextmenu` 做的自定义菜单不受影响。
/// - DevTools 按构建类型：debug / `tauri dev` 保留（不调用 `SetAreDevToolsEnabled`，
///   wry 在 debug 构建默认开启）；release 构建（`debug_assertions` 关闭）一并关掉。
///   wry 在非 debug 构建里本来就把 `devtools` 默认成 false，这里显式设置是兜底，
///   不依赖依赖项的默认值；与右键菜单设置共用同一次 `with_webview` 调用，无额外开销。
///
/// 主窗必须走这里：扩展 module/view 是跨源 iframe（`xhub-ext.localhost`），
/// 前端 main.ts 的 window `contextmenu` 拦截只作用于宿主文档，进不去 iframe，
/// 右键会漏出 WebView2 的浏览器默认菜单。该设置是 WebView 级的，主窗设一次即可
/// 覆盖其内所有扩展实例，不需要每个扩展自行处理。
#[cfg(target_os = "windows")]
pub fn lockdown_app_webview(webview: &tauri::Webview) {
    apply_webview_lockdown(webview, !cfg!(debug_assertions));
}

#[cfg(not(target_os = "windows"))]
pub fn lockdown_app_webview(_webview: &tauri::Webview) {}

/// 屏蔽 WebView2 的浏览器相关功能（右键默认菜单、DevTools），只保留应用自身的
/// 交互。这些属于 WebView2 Settings 层的能力，前端 JS 拦不到（事件不进页面）。
/// 接入的是截图/录屏的三个窗口（recorder.rs：选区层、录制控制条、贴图窗）与全局
/// 搜索窗（search_window.rs）：全屏透明选区层上右键菜单是纯干扰。
///
/// 主窗与扩展独立窗（ext-*）不接这里——它们用 `lockdown_app_webview`：始终关
/// 默认菜单，DevTools 在 debug 构建保留、release 构建关闭；浮窗（便签/倒计时/
/// 剪贴板等）保持原样。
///
/// 浏览器加速键（Ctrl+R / Ctrl+Shift+R / F5 / Ctrl+Shift+I / Ctrl+P 等）**不在这里关**：
/// 2026-12-18 随 tauri 2.13 改为建窗时的官方开关
/// `WebviewWindowBuilder::browser_accelerator_keys(false)`——wry 在 WebView2 初始化时
/// 调的是同一个 `SetAreBrowserAcceleratorKeysEnabled`，但比建窗后再 `with_webview`
/// 补一刀更早生效，也不必自己 cast `ICoreWebView2Settings3`（少一处与 webview2-com
/// 版本的耦合）。右键菜单与 DevTools 两项 tauri 没有对应开关，仍走 COM。
#[cfg(target_os = "windows")]
pub fn lockdown_webview(win: &tauri::WebviewWindow) {
    apply_webview_lockdown(win.as_ref(), true);
}

#[cfg(not(target_os = "windows"))]
pub fn lockdown_webview(_win: &tauri::WebviewWindow) {}

#[cfg(target_os = "windows")]
fn apply_webview_lockdown(webview: &tauri::Webview, disable_devtools: bool) {
    use tauri::webview::PlatformWebview;

    let _ = webview.with_webview(move |platform: PlatformWebview| {
        unsafe {
            let controller = platform.controller();
            if let Ok(core) = controller.CoreWebView2() {
                if let Ok(settings) = core.Settings() {
                    // 关闭默认右键菜单（页面自身的 @contextmenu 自定义菜单不受影响）
                    let _ = settings.SetAreDefaultContextMenusEnabled(false);
                    if disable_devtools {
                        // 关闭 F12 等 DevTools
                        let _ = settings.SetAreDevToolsEnabled(false);
                    }
                }
            }
        }
    });
}

/// 初始化数据库并返回连接
fn init_database() -> Result<Connection, Box<dyn std::error::Error>> {
    let app_data_dir = crate::paths::data_root().to_path_buf();
    std::fs::create_dir_all(&app_data_dir)?;

    // 启动时应用待恢复的数据（恢复命令只暂存，重启后替换）
    apply_pending_restore(&app_data_dir);

    let db_path = app_data_dir.join("app.db");
    let conn = db::init(&db_path)?;
    log::info!("数据库初始化完成: {}", db_path.display());
    // 默认工作区目录（ADR 0018）：建目录 + 空目录放 README；失败只记日志不阻塞启动
    //（目录被删后发消息会报错并给「重建目录」出口）
    if let Ok(ws) = crate::repo::workspace::get_default(&conn) {
        if let Err(e) = crate::commands::materialize_workspace_dir(std::path::Path::new(&ws.path)) {
            log::warn!("默认工作区目录创建失败（{}）：{}", ws.path, e);
        }
    }
    Ok(conn)
}

/// 应用待恢复的数据：将 restore.db / restore_icons 替换为正式数据
fn apply_pending_restore(app_data: &std::path::Path) {
    let flag = app_data.join(".restore_pending");
    if !flag.exists() {
        return;
    }
    let db = app_data.join("app.db");
    let restore = app_data.join("restore.db");
    if restore.exists() {
        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_file(app_data.join("app.db-wal"));
        let _ = std::fs::remove_file(app_data.join("app.db-shm"));
        let _ = std::fs::copy(&restore, &db);
        let _ = std::fs::remove_file(&restore);
    }
    let restore_icons = app_data.join("restore_icons");
    if restore_icons.exists() {
        let _ = std::fs::remove_dir_all(app_data.join("icons"));
        let _ = std::fs::rename(&restore_icons, app_data.join("icons"));
    }
    // 知识库原文件副本（kb/files/…；向量与片段在 app.db 已随库恢复）
    let restore_kb = app_data.join("restore_kb");
    if restore_kb.exists() {
        let _ = std::fs::remove_dir_all(app_data.join("kb"));
        let _ = std::fs::rename(&restore_kb, app_data.join("kb"));
    }
    let _ = std::fs::remove_file(&flag);
    log::info!("已应用待恢复的数据");
}

/// 一次性迁移旧目录（com.workbench.desktop）数据到新目录（x-hub）
fn migrate_legacy_data() {
    let new_dir = crate::paths::data_root().to_path_buf();
    if new_dir.exists() {
        return;
    }
    let Some(legacy_dir) = dirs::data_dir().map(|d| d.join("com.workbench.desktop")) else {
        return;
    };
    if !legacy_dir.exists() {
        return;
    }
    if std::fs::create_dir_all(&new_dir).is_err() {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(&legacy_dir) {
        for entry in entries.flatten() {
            let src = entry.path();
            let dst = new_dir.join(entry.file_name());
            if src.is_dir() {
                let _ = copy_dir(&src, &dst);
            } else {
                let _ = std::fs::copy(&src, &dst);
            }
        }
    }
    log::info!("已从旧目录迁移数据: {}", legacy_dir.display());
}

fn copy_dir(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let s = entry.path();
        let d = dst.join(entry.file_name());
        if s.is_dir() {
            copy_dir(&s, &d)?;
        } else {
            std::fs::copy(&s, &d)?;
        }
    }
    Ok(())
}

/// 修复数据库里的图标绝对路径（幂等，每次启动调用）：
/// 1. 旧版应用标识 `com.workbench.desktop` 的数据根 → 当前数据根（历史迁移）；
/// 2. 仍指向**其它**数据根（`change_data_dir` 迁移前遗留的旧路径）的图标：当前
///    `icons/` 有同名文件就直接改写，没有而旧文件还在就搬过来。asset 协议作用域
///    只放行当前数据根，旧路径的 `<img>` 一律 403，前端回退成名称首字母——用户
///    看到的就是「图标全没了」。两处都拿不到文件时保持原值（前端照常回退，不做
///    清零，避免误删用户手工指定的路径）。
fn fix_icon_paths(conn: &Connection) {
    let new_dir = crate::paths::data_root();
    if let Some(old_dir) = dirs::data_dir().map(|d| d.join("com.workbench.desktop")) {
        let old = old_dir.to_string_lossy().into_owned();
        let new = new_dir.to_string_lossy().into_owned();
        match conn.execute(
            "UPDATE resources SET icon = replace(icon, ?1, ?2) WHERE icon LIKE ?1 || '%'",
            rusqlite::params![old, new],
        ) {
            Ok(n) if n > 0 => log::info!("已修复 {} 条图标路径为 x-hub 目录", n),
            _ => {}
        }
    }
    heal_out_of_root_icon_paths(conn, new_dir);
}

/// 迁移后自愈（见 [`fix_icon_paths`] 第 2 条）：把指向数据根之外的图标文件搬回
/// 当前 `icons/` 并改写路径。当前根 `icons/` 已有同名文件时直接复用、**不要求
/// 旧路径文件仍在**——这条同时兜住「备份从另一台机器/另一路径恢复」：图标文件已由
/// `restore_icons` 落到 `icons/`，库里路径却还是备份机器的旧根（图标缓存按内容/
/// 目标哈希命名，同名即同一张图）。
fn heal_out_of_root_icon_paths(conn: &Connection, root: &std::path::Path) {
    let mut stmt = match conn.prepare("SELECT id, icon FROM resources WHERE icon IS NOT NULL") {
        Ok(s) => s,
        Err(e) => {
            log::warn!("读取资源图标路径失败（跳过自愈）: {e}");
            return;
        }
    };
    let rows: Vec<(i64, String)> = match stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .and_then(|it| it.collect::<Result<_, _>>())
    {
        Ok(v) => v,
        Err(e) => {
            log::warn!("读取资源图标路径失败（跳过自愈）: {e}");
            return;
        }
    };
    drop(stmt);
    let icons_dir = root.join("icons");
    let mut healed = 0;
    for (id, icon) in rows {
        // 只看绝对本地路径：当前根下、远程地址（http/https）都不归这里管
        let lower = icon.to_ascii_lowercase();
        if crate::paths::path_within_root(&icon, root)
            || lower.starts_with("http://")
            || lower.starts_with("https://")
        {
            continue;
        }
        let src = std::path::Path::new(&icon);
        let Some(name) = src.file_name() else {
            continue;
        };
        let dst = icons_dir.join(name);
        if !dst.is_file()
            && (!src.is_file()
                || std::fs::create_dir_all(&icons_dir).is_err()
                || std::fs::copy(src, &dst).is_err())
        {
            continue;
        }
        let target = dst.to_string_lossy().into_owned();
        if conn
            .execute(
                "UPDATE resources SET icon = ?1 WHERE id = ?2",
                rusqlite::params![target, id],
            )
            .is_ok()
        {
            healed += 1;
        }
    }
    if healed > 0 {
        log::info!("已自愈 {healed} 条指向旧数据目录的图标路径");
    }
}

/// 启动自愈：`wallpaper_path` 若仍指旧数据根（`change_data_dir` 迁移前遗留），
/// 把文件搬进当前根 `wallpapers/` 并改写配置。壁纸只由 `import_wallpaper` 生成，
/// 合法值必然位于数据根内，故「不在当前根下」即可判定为迁移残留。
fn repair_config_paths() {
    let root = crate::paths::data_root();
    let path = crate::config::config_file();
    let Ok(content) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(mut cfg) = serde_json::from_str::<crate::config::AppConfig>(&content) else {
        return;
    };
    if cfg.wallpaper_path.is_empty() || crate::paths::path_within_root(&cfg.wallpaper_path, root) {
        return;
    }
    let src = std::path::PathBuf::from(&cfg.wallpaper_path);
    let Some(name) = src.file_name() else {
        return;
    };
    let dir = root.join("wallpapers");
    let dst = dir.join(name);
    if !dst.is_file()
        && (!src.is_file()
            || std::fs::create_dir_all(&dir).is_err()
            || std::fs::copy(&src, &dst).is_err())
    {
        return;
    }
    cfg.wallpaper_path = dst.to_string_lossy().into_owned();
    match crate::config::save_to(&cfg, &path) {
        Ok(_) => log::info!("已将壁纸路径自愈到当前数据目录: {}", dst.display()),
        Err(e) => log::warn!("壁纸路径自愈落盘失败: {e}"),
    }
}

/// 验证窗口位置是否在任意可用的显示器内
pub(crate) fn is_position_on_screen(x: f64, y: f64) -> bool {
    // Tauri 2 没有直接枚举显示器的 API，使用一个合理的边界检查
    // 允许负坐标（多显示器配置），但限制在合理范围内
    x >= -10000.0 && x <= 10000.0 && y >= -10000.0 && y <= 10000.0
}

/// 移动/缩放防抖保存的代数计数：拖动窗口时 Moved/Resized 连发，每次 bump 代数 +
/// 起一个 800ms 延迟任务，只有代数仍最新的任务真正落盘（旧任务自行退出），
/// 避免拖一次写几十次配置文件
static GEOM_SAVE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 触发一次防抖保存（Moved/Resized 事件共用）
fn schedule_geometry_save(app_handle: &tauri::AppHandle) {
    let gen = GEOM_SAVE_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    let handle = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        if GEOM_SAVE_GEN.load(std::sync::atomic::Ordering::Acquire) != gen {
            return;
        }
        persist_window_state(&handle);
    });
}

/// 主窗句柄统一入口（ADR 0011 起必须走这里）：
/// 主窗自「速达应用内打开网页」起会内嵌子 webview（suda-panel，2026-12-18 起仅在面板
/// 打开期间存在），tauri 的 `get_webview_window` 内部校验 is_webview_window（窗口上所有
/// webview 的 label 必须都等于窗口 label），多 webview 窗口一律返回 None——按它找主窗会
/// 让托盘/快捷键/悬浮球/关闭拦截/几何保存/浮窗定位在面板打开期间全部静默失效（实测踩过）；
/// 面板按需创建后主窗在单 / 多 webview 之间来回切换，`get_webview_window("main")` 的结果
/// 时有时无，更不能依赖。`get_window` 按窗口注册表查 label，不受窗口上有几个 webview 影响。
pub fn main_window(app: &tauri::AppHandle) -> Option<tauri::Window<tauri::Wry>> {
    app.get_window("main")
}

/// 纯几何：两个物理像素矩形是否相交（窗口是否还落在某块屏幕上）。
/// 边缘恰好相切视为不相交。
fn physical_rects_intersect(
    ax: i32,
    ay: i32,
    aw: u32,
    ah: u32,
    bx: i32,
    by: i32,
    bw: u32,
    bh: u32,
) -> bool {
    ax < bx.saturating_add(bw as i32)
        && bx < ax.saturating_add(aw as i32)
        && ay < by.saturating_add(bh as i32)
        && by < ay.saturating_add(ah as i32)
}

/// 纯几何：把窗口常规尺寸夹进可用区（逻辑像素，预留 16px 边距、极小屏兜底），
/// 小屏启动「先夹后最大化」用——否则还原（restore down）拿回的还是超屏几何。
fn fit_window_size(w: f64, h: f64, avail_w: f64, avail_h: f64) -> (f64, f64) {
    let fit = |v: f64, avail: f64, min: f64| v.min((avail - 16.0).max(min)).max(min);
    (fit(w, avail_w, 320.0), fit(h, avail_h, 240.0))
}

/// 恢复位置完全脱离所有显示器（拔掉副屏残留坐标 / 位置漂移出屏）时，
/// 把窗口搬回主显示器工作区左上角。只救「完全不可见」：与任一屏幕仍有交集的
/// （含负坐标多显示器）一律不动。
fn rescue_offscreen_window(window: &tauri::Window<tauri::Wry>) {
    let Ok(pos) = window.outer_position() else { return };
    let Ok(size) = window.outer_size() else { return };
    let monitors = window.available_monitors().unwrap_or_default();
    let visible = monitors.iter().any(|m| {
        let wa = m.work_area();
        physical_rects_intersect(
            pos.x,
            pos.y,
            size.width,
            size.height,
            wa.position.x,
            wa.position.y,
            wa.size.width,
            wa.size.height,
        )
    });
    if visible {
        return;
    }
    let fallback = window
        .primary_monitor()
        .ok()
        .flatten()
        .or_else(|| monitors.into_iter().next());
    if let Some(m) = fallback {
        let wa = m.work_area();
        let x = wa.position.x.saturating_add(16);
        let y = wa.position.y.saturating_add(16);
        log::warn!(
            "窗口位置 ({},{}) 不在任何显示器上，移回 {} 工作区 ({},{})",
            pos.x,
            pos.y,
            m.name().map_or("主显示器", |n| n.as_str()),
            x,
            y
        );
        let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    }
}

/// 应用启动时恢复上次保存的窗口位置、尺寸与置顶状态
fn restore_window_state(app: &tauri::App) {
    let config = config::load();
    if let Some(window) = main_window(app.handle()) {
        let ws = &config.window;
        let _ = window.set_size(tauri::LogicalSize::new(ws.width, ws.height));
        if let (Some(x), Some(y)) = (ws.x, ws.y) {
            if is_position_on_screen(x, y) {
                // 物理坐标直接恢复（persist 已存物理值）：set_position(PhysicalPosition)
                // 与窗口当前所在屏的 DPI 无关。之前恢复走 LogicalPosition，启动时窗口
                // 还停在默认位置（主屏），按主屏 scale 反算物理坐标——双屏缩放比不同
                // 时坐标系统性偏移，多屏用户「重启后副屏窗口跑回主屏」的根因之一。
                // 旧版配置存的是逻辑值，混合缩放用户升级后首次恢复可能偏移一次，
                // 之后保存/恢复全走物理坐标，永远精确；完全出屏由 rescue 兜底拉回。
                let _ = window.set_position(tauri::PhysicalPosition::new(x as i32, y as i32));
            }
        }
        // 位置恢复后先救出屏：is_position_on_screen 的 ±10000 粗检挡不住拔掉
        // 副屏/漂移残留的坐标，而位置完全出屏时 current_monitor 为 None，
        // 连下面的小屏最大化兜底都会被跳过
        rescue_offscreen_window(&window);
        if ws.always_on_top {
            let _ = window.set_always_on_top(true);
        }
        // 小屏适配：屏幕（按窗口当前所在显示器，取不到回退主显示器）容不下
        // 默认 1400×900 时直接最大化启动——否则窗口下半部分掉到屏幕外，没有任何
        // 入口能把窗口拖回来。物理像素先按 DPI 缩放折算成逻辑像素再比较；
        // 比较基准取「默认尺寸与记忆尺寸的较大者」，记忆尺寸更小时也按默认判。
        // monitor 查找必须连 Ok(None)（窗口不在任何屏上）一起兜底回主显示器：
        // .or_else 只兜 Err 不兜 None，None 时整段静默跳过。
        let want_w = ws.width.max(1400.0);
        let want_h = ws.height.max(900.0);
        let monitor = window
            .current_monitor()
            .ok()
            .flatten()
            .or_else(|| window.primary_monitor().ok().flatten());
        if let Some(monitor) = monitor {
            let scale = monitor.scale_factor();
            let logical_w = monitor.size().width as f64 / scale;
            let logical_h = monitor.size().height as f64 / scale;
            if logical_w < want_w || logical_h < want_h {
                log::info!(
                    "屏幕逻辑分辨率 {:.0}x{:.0} 小于窗口 {:.0}x{:.0}，启动即最大化",
                    logical_w,
                    logical_h,
                    want_w,
                    want_h
                );
                // 先把常规几何夹进工作区再最大化：Windows 的还原态记住的是
                // maximize 前的尺寸，直接最大化会让「还原」回到超屏窗口
                let wa = monitor.work_area();
                let (fit_w, fit_h) = fit_window_size(
                    ws.width,
                    ws.height,
                    wa.size.width as f64 / scale,
                    wa.size.height as f64 / scale,
                );
                let _ = window.set_size(tauri::LogicalSize::new(fit_w, fit_h));
                let _ = window.maximize();
            }
        }
        log::info!(
            "恢复窗口状态: {}x{} @ ({:?},{:?}) 置顶={}",
            ws.width,
            ws.height,
            ws.x,
            ws.y,
            ws.always_on_top
        );
    }
}

/// 保存窗口位置与尺寸到配置（物理坐标落盘，语义见函数内注释）
pub(crate) fn persist_window_state(app: &tauri::AppHandle) {
    if let Some(window) = main_window(app) {
        if window.is_minimized().unwrap_or(false) {
            return;
        }
        // 窗口不可见时不覆盖已保存几何：relaunch_app（升级/立即重启）会在窗口
        // 尚未显示的启动早期调用本函数，若照常保存，默认居中坐标会把用户
        // 真实的副屏位置覆盖掉
        if !window.is_visible().unwrap_or(false) {
            return;
        }
        // 最大化态不覆盖记忆的常规几何：保存的是放大后的整屏尺寸，下次启动
        // 会以「非最大化 + 超大窗口」恢复，反而把窗口撑出屏幕
        if window.is_maximized().unwrap_or(false) {
            return;
        }
        if let Ok(pos) = window.outer_position() {
            if let Ok(size) = window.inner_size() {
                // 位置存**物理像素**、尺寸仍存逻辑像素：恢复侧 set_position 用
                // PhysicalPosition，与窗口所在屏的 DPI 无关。之前位置按保存时窗口
                // 所在屏的 scale 折算成逻辑值落盘，恢复时窗口还停在主屏、按主屏
                // scale 反算物理坐标——双屏缩放比不同则每次恢复都系统性偏移
                //（「升级重启后副屏窗口回到主屏」根因之二）。尺寸用 LogicalSize
                // 恢复，语义不受所在屏影响，保持逻辑值不变
                let scale = window.scale_factor().unwrap_or(1.0);
                let size = size.to_logical::<f64>(scale);
                let _guard = config::lock();
                let mut cfg = config::load();
                cfg.window.x = Some(pos.x as f64);
                cfg.window.y = Some(pos.y as f64);
                cfg.window.width = size.width;
                cfg.window.height = size.height;
                match config::save(&cfg) {
                    Ok(()) => log::debug!("窗口状态已保存: {}x{} @ ({},{})", size.width, size.height, pos.x, pos.y),
                    Err(e) => log::warn!("窗口状态保存失败: {}", e),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rects_intersect_covers_overlap_and_miss() {
        // 完全包含
        assert!(physical_rects_intersect(0, 0, 1400, 900, -100, -100, 3000, 2000));
        // 部分重叠
        assert!(physical_rects_intersect(1000, 500, 1400, 900, 1920, 0, 1920, 1080));
        // 负坐标副屏（主屏左侧）
        assert!(physical_rects_intersect(-500, 100, 1400, 900, -1920, 0, 1920, 1080));
        // 完全在屏幕右侧外
        assert!(!physical_rects_intersect(3000, 0, 1400, 900, 0, 0, 1920, 1080));
        // 完全在屏幕下方外
        assert!(!physical_rects_intersect(0, 2000, 1400, 900, 0, 0, 1920, 1080));
        // 边缘恰好相切不算相交
        assert!(!physical_rects_intersect(1920, 0, 1400, 900, 0, 0, 1920, 1080));
    }

    #[test]
    fn fit_size_clamps_only_what_overflows() {
        // 屏内尺寸原样保留
        assert_eq!(fit_window_size(1200.0, 700.0, 1536.0, 824.0), (1200.0, 700.0));
        // 超屏夹到 可用区−16（125% 脏配置 1750×1125 落在 1120×720 逻辑屏）
        assert_eq!(fit_window_size(1750.0, 1125.0, 1120.0, 720.0), (1104.0, 704.0));
        // 仅一个维度超
        assert_eq!(fit_window_size(1600.0, 650.0, 1536.0, 824.0), (1520.0, 650.0));
        // 极小屏不会夹出负/零尺寸
        let (w, h) = fit_window_size(1750.0, 1125.0, 300.0, 200.0);
        assert_eq!((w, h), (320.0, 240.0));
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // 单实例：重复双击 exe 时不另起新进程（避免再冷启动一个 WebView2、窗口出现在后台），
        // 而是直接把已运行实例的主窗口唤起并置前
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            crate::tray::show_window(app);
        }))
        .plugin(
            tauri_plugin_log::Builder::default()
                .level(log::LevelFilter::Info)
                // 默认 40KB + KeepOne（超限整文件清空）：排查 service 启动失败这类问题时，
                // 前一晚的日志正好被清掉（2026-12-31 实测）。改为 2MB 一档、保留最近 5 份归档
                //（x-hub.log → x-hub_<时间戳>.log），排查线索不再随轮转消失
                .max_file_size(2_000_000)
                .rotation_strategy(tauri_plugin_log::RotationStrategy::KeepSome(5))
                // 插件默认时间戳取 now_utc（比本地慢 8 小时，曾让人把上午的日志读成凌晨）；
                // 自带 timezone_strategy(UseLocal) 会把布局改成 [级别][target]，
                // 这里复刻默认布局 [日期][时间][target][级别]，只换成本地时间
                .format(|out, message, record| {
                    let now = chrono::Local::now();
                    out.finish(format_args!(
                        "[{}][{}][{}][{}] {}",
                        now.format("%Y-%m-%d"),
                        now.format("%H:%M:%S"),
                        record.target(),
                        record.level(),
                        message
                    ))
                })
                .targets([
                    tauri_plugin_log::Target::new(tauri_plugin_log::TargetKind::Stdout),
                    tauri_plugin_log::Target::new(tauri_plugin_log::TargetKind::Webview),
                    // 文件日志写到数据根目录（默认 app_log_dir 是 %LOCALAPPDATA%\logs，不符合统一目录约定）
                    tauri_plugin_log::Target::new(tauri_plugin_log::TargetKind::Folder {
                        path: crate::paths::data_root().join("logs"),
                        file_name: Some("x-hub".into()),
                    }),
                ])
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        // 笔记图片协议：笔记 Markdown 内嵌 http://xhub-note.localhost/<hash>.<ext>，
        // 按「数据根/notes/images/<文件名>」读取（URL 不含数据根绝对路径，迁数据目录后仍有效）；
        // 文件名严格校验为 16 位十六进制哈希 + 白名单扩展名，杜绝路径穿越
        .register_uri_scheme_protocol("xhub-note", |_ctx, request| {
            let name = request.uri().path().trim_start_matches('/');
            let valid = {
                let mut parts = name.split('.');
                match (parts.next(), parts.next(), parts.next()) {
                    (Some(hash), Some(ext), None) => {
                        hash.len() == 16
                            && hash.chars().all(|c| c.is_ascii_hexdigit())
                            && matches!(
                                ext.to_lowercase().as_str(),
                                "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif"
                            )
                    }
                    _ => false,
                }
            };
            if !valid {
                return tauri::http::Response::builder()
                    .status(400)
                    .body(Vec::new())
                    .unwrap();
            }
            let mime = match name.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
                "png" => "image/png",
                "jpg" | "jpeg" => "image/jpeg",
                "webp" => "image/webp",
                "bmp" => "image/bmp",
                "gif" => "image/gif",
                _ => "application/octet-stream",
            };
            match std::fs::read(crate::paths::data_root().join("notes").join("images").join(name))
            {
                Ok(bytes) => tauri::http::Response::builder()
                    .header("Content-Type", mime)
                    .header("Access-Control-Allow-Origin", "*")
                    // ⚠️ 不能写 immutable 长缓存：内容哈希命名确实保证「同名即同内容」，
                    // 但那是在**同一台机器内部**成立的。云同步会在运行期把缺失的图
                    // 从云端下载落盘（sync::assets::download_asset），而此前的 404
                    // 已被 WebView 缓存成「打不开」；immutable 会让那次失败缓存永不
                    // 过期，表现为「同步明明下载了，笔记里还是破图」。
                    // 短缓存：正常浏览走缓存，下载补齐后一分钟内自愈。
                    .header("Cache-Control", "public, max-age=60")
                    .body(bytes)
                    .unwrap(),
                Err(_) => tauri::http::Response::builder()
                    .status(404)
                    .body(Vec::new())
                    .unwrap(),
            }
        })
        // 笔记表格文档协议：速记内嵌 Excel 卡片引用 http://xhub-sheet.localhost/<hash>.<ext>，
        // 按「数据根/notes/files/<文件名>」读取（URL 不含数据根绝对路径，迁数据目录后仍有效）。
        // 文件名严格校验为 16 位十六进制哈希 + 白名单扩展（xlsx/csv），杜绝路径穿越；
        // 与图片不同这里**禁缓存**（no-store）：保存写回同名文件，内容会变，immutable 缓存会读到旧版本。
        .register_uri_scheme_protocol("xhub-sheet", |_ctx, request| {
            let name = request.uri().path().trim_start_matches('/');
            let valid = {
                let mut parts = name.split('.');
                match (parts.next(), parts.next(), parts.next()) {
                    (Some(hash), Some(ext), None) => {
                        hash.len() == 16
                            && hash.chars().all(|c| c.is_ascii_hexdigit())
                            && matches!(ext.to_lowercase().as_str(), "xlsx" | "csv")
                    }
                    _ => false,
                }
            };
            if !valid {
                return tauri::http::Response::builder()
                    .status(400)
                    .body(Vec::new())
                    .unwrap();
            }
            match std::fs::read(crate::paths::data_root().join("notes").join("files").join(name))
            {
                Ok(bytes) => tauri::http::Response::builder()
                    .header("Content-Type", "application/octet-stream")
                    .header("Access-Control-Allow-Origin", "*")
                    .header("Cache-Control", "no-store")
                    .body(bytes)
                    .unwrap(),
                Err(_) => tauri::http::Response::builder()
                    .status(404)
                    .body(Vec::new())
                    .unwrap(),
            }
        })
        // 扩展内容协议：扩展入口与其相对资源的唯一来源。
        // origin = `xhub-ext.localhost`，与承载用户数据的 `asset.localhost` 跨源，
        // 扩展因此无法直接读取数据根下的数据库 / 配置（见 docs/adr/0008）
        .register_uri_scheme_protocol("xhub-ext", |ctx, request| {
            crate::ext_protocol::handle(ctx.app_handle(), request)
        })
        .setup(|app| {
            log::info!("========== x-hub 启动 ==========");

            // 全局 handle 登记：无 handle 上下文（chat.rs 的 400 自愈等）广播事件用
            let _ = crate::APP_HANDLE.set(app.handle().clone());

            // 资产协议作用域：**只**放行必要的子目录（图标 / 壁纸 / 剪贴板图片 / 扩展），
            // 绝不放行整个数据根，也绝不写回 tauri.conf 的 `$APPDATA/**`。
            //
            // 理由（见 docs/adr/0008-extension-content-origin-isolation.md）：资产协议作用域
            // 是**全局单例**，而扩展 iframe 与资产资源同源 ⇒ 放行数据根等于任何扩展都能直接
            // fetch 到用户数据库（xhub.db）、app.json 与日志，从而绕开桥 API 的权限系统。
            // 数据目录可被改到 %APPDATA% 之外（自定义目录 / U 盘便携），故必须动态放行。
            const ASSET_SCOPE_SUBDIRS: [&str; 7] = [
                "icons",
                "wallpapers",
                "clipboard/images",
                "captures/pins",
                "todos/attachments",
                "chat-attachments",
                "thumbs",
            ];
            for rel in ASSET_SCOPE_SUBDIRS {
                let dir = crate::paths::data_root().join(rel);
                // 目录必须先存在：allow_directory 会额外注册 canonicalize 后的模式变体，
                // 目录不存在时拿不到该变体，请求侧 canonicalize 后就匹配不上（403）。
                if let Err(e) = std::fs::create_dir_all(&dir) {
                    log::warn!("资产作用域目录创建失败 {}: {e}", dir.display());
                }
                if let Err(e) = app.asset_protocol_scope().allow_directory(&dir, true) {
                    log::warn!("资产作用域放行失败 {}: {e}", dir.display());
                }
            }

            // 待办附件 .trash 清理（Q18 定案）：删除撤销窗口只活在本进程内，
            // 启动时 .trash 里的暂存目录已无撤销可能，直接回收
            let cleared = crate::todo_attachments::clear_trash();
            if cleared > 0 {
                log::info!("待办附件 .trash 清理 {} 项", cleared);
            }

            // 旧版本（com.workbench.desktop 标识）数据迁移到 x-hub 目录
            migrate_legacy_data();

            // 升级自替换非常早期执行：必须在数据库/其他句柄持有 exe 相关资源前，
            // 且仅在真正待应用时才做替换（幂等）。失败只记日志不阻断启动。
            updater::apply_pending_update(app.handle(), &app.package_info().version.to_string());

            let conn = init_database()?;
            fix_icon_paths(&conn);
            // 迁移后配置自愈（壁纸等绝对路径）：与图标自愈同批，须在首次读取配置前
            repair_config_paths();
            app.manage(DbState(std::sync::Mutex::new(conn)));
    // Agent 运行时状态（#t44）：审批挂起表 / 会话级授权 / 中断旗标
    app.manage(std::sync::Arc::new(agent::state::AgentState::new()));
            app.manage(clipboard::ClipboardState::default());
            // 截图 / GIF 录制会话状态：open_overlay/recorder_start 等命令经
            // app.state::<RecorderState>() 取用，漏 manage 会在按下快捷键时 panic 闪退
            app.manage(recorder::RecorderState::default());
            // 贴图（盯住）slot 状态：每张钉屏贴图占一个窗口 + 一个落盘路径
            app.manage(recorder::PinState::default());
            app.manage(service::ServiceState::default());
            // 开发扩展目录映射（「我的扩展」登记；扩展协议与扫描按它解析源码目录）
            app.manage(ext_protocol::DevExtensionDirs::default());
            // 本机源码目录重放：资产作用域放行不落盘，重启必须按配置重新放行
            extension::apply_dev_extensions(app.handle());

            crate::kb::jobs::start(app.handle().clone());

            // 速记改造启动维护（幂等、轻量）：按保留天数清回收站 + 存量笔记补建双链索引。
            // 延后 15s：避开启动期 DB 锁争抢（与图标清扫同节奏）。
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    let state = handle.state::<DbState>();
                    let lock = state.0.lock();
                    let Ok(conn) = lock else {
                        return;
                    };
                    let days = config::load().note_trash_retention_days;
                    match crate::repo::note::purge_expired(&conn, days) {
                        Ok(n) if n > 0 => log::info!("回收站启动清理: {n} 条（保留 {days} 天）"),
                        Ok(_) => {}
                        Err(e) => log::warn!("回收站启动清理失败: {e}"),
                    }
                    if let Err(e) = crate::repo::note_link::reindex_all(&conn) {
                        log::warn!("笔记双链索引重建失败: {e}");
                    }
                });
            }

            // 账号会话启动校验（异步，不阻塞窗口创建）：token 失效则静默清理
            let account_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                account::verify_session_on_startup(&account_handle).await;
            });

            // 云同步自动推送与定时对账（协议 §6.4 档 0）：
            // - 本地改动：outbox 触发器已经标脏，但没有任何东西会去推。这里每 10s 看一眼
            //   outbox（纯本地 SQLite count，不发网络），非空才触发一轮同步。
            //   这样命令、agent 工具、扩展桥、周期滚动等所有写路径都被覆盖，
            //   不必在每处埋调用点。
            // - 远端变更：每 5 分钟强制对一轮（手机上改的东西落到桌面）。
            // 都走 sync_auto（内部 20s 节流）；未开启同步时是空操作。
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                    let mut since_forced = std::time::Instant::now();
                    loop {
                        let has_pending = {
                            let state = handle.state::<DbState>();
                            let pending = match state.0.lock() {
                                Ok(conn) => crate::sync::repo::outbox_list(&conn, 1)
                                    .map(|v| !v.is_empty())
                                    .unwrap_or(false),
                                Err(_) => false,
                            };
                            pending
                        };
                        let force = since_forced.elapsed() >= std::time::Duration::from_secs(300);
                        if has_pending || force {
                            if force {
                                since_forced = std::time::Instant::now();
                            }
                            let state = handle.state::<DbState>();
                            if let Err(e) = crate::sync::commands::sync_auto(handle.clone(), state).await {
                                log::warn!("[云同步] 自动同步失败: {e}");
                            }
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                    }
                });
            }

            // 平台模型清单启动对账（约定 33 自愈）：客户端快照只在「打开平台额度开关」
            // 那一刻拉过一次，服务端后台加减模型后不会自己更新。延后 8s 静默对账一次
            // （避开启动期争抢），有变化由 sync_platform_models 落盘并广播
            // chat-models-changed；失败只落日志，下次发送撞 400 的自愈路径还会再试。
            {
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(8)).await;
                    match crate::commands::sync_platform_models().await {
                        Ok(Some(_)) => {}
                        Ok(None) => {}
                        Err(e) => log::warn!("启动平台模型对账失败: {e}"),
                    }
                });
            }

            // 启动扩展反向代理（/svc/<extId>/* → 127.0.0.1:<service 端口>，统一加 CORS 头）
            let proxy_port = tauri::async_runtime::block_on(proxy::start(app.handle().clone()))
                .unwrap_or_else(|e| {
                    log::warn!("扩展反向代理启动失败: {e}");
                    0
                });
            app.manage(proxy::ProxyState::new(proxy_port));
            // macOS：扩展内容经该本地 HTTP 服务器承载（/xext/ 路由），入口 URL 需要
            // 端口才能拼出 http://e-<hash>.localhost:<port>——见 ext_protocol::origin 注释
            ext_protocol::set_http_port(proxy_port);

            // ===== 扩展 iframe 加载诊断探针（排障用，XHUB_EXT_DIAG=<扩展 id> 时启用）=====
            // 背景：macOS 上扩展页白屏，但「裸 WKWebView + 真实服务器」整链验证全通，
            // 需要拿真实 app 内 webview 的行为证据。做法：启动 10 秒（等主窗 SPA 就绪）
            // 后向主窗 eval 注入探针脚本，动态创建 iframe 加载该扩展真实入口；全部事件
            // （onload / 桥消息 / 文档状态）经 Image() 回传到内容服务器——host/路径与扩展
            // 身份不符 → 403，由 proxy.rs 的 [扩展内容] 日志完整记录，无需 GUI 操作。
            // 仅调试构建编译该探针（发布二进制不含 eval 注入代码）
            #[cfg(debug_assertions)]
            if let Ok(diag_env) = std::env::var("XHUB_EXT_DIAG") {
                let diag_id = diag_env.trim().to_string();
                if !diag_id.is_empty() {
                    let app_handle = app.handle().clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_secs(10));
                        use tauri::Manager;
                        let origin = ext_protocol::origin(&diag_id);
                        let entry = format!("{}/{}/view/index.html", origin, diag_id);
                        // 拼进 eval 的变量做 JS 字符串转义（防引号/反斜杠破坏脚本）
                        let js_escape = |s: &str| s.replace('\\', "\\\\").replace('\'', "\\'");
                        let origin = js_escape(&origin);
                        let entry = js_escape(&entry);
                        // 双通道回传：事件既写 document.title（Rust 侧轮询读回，不依赖
                        // 网络层），也经 Image() 打内容服务器（host/路径不匹配扩展身份
                        // → 403 → [扩展内容] 日志）。两条通道互为备份。
                        // 导航模式与 useExtensionFrame.load() 修复后完全一致：
                        // src='about:blank'（销毁旧页）→ 30ms 后设真实入口（错开 WebKit
                        // 的同周期导航丢弃竞态，见该文件的修复注释）。
                        let script = format!(
                            r#"(function(){{var E=[];var O='{origin}';function rep(){{try{{document.title='XHUBDIAG:'+JSON.stringify(E).slice(0,900)}}catch(e){{}}}}function send(m){{E.push(String(m));rep();try{{var i=new Image();i.src=O+'/xdiag/'+encodeURIComponent(String(m));}}catch(e){{}}}}var f=document.createElement('iframe');f.id='xhub-diag-frame';f.style.cssText='position:fixed;top:10px;left:10px;width:420px;height:320px;z-index:2147483647;background:#fff';f.onload=function(){{send('iframe-onload')}};f.onerror=function(){{send('iframe-onerror')}};window.addEventListener('message',function(e){{if(e.source===f.contentWindow){{send('MSG origin='+e.origin+' data='+JSON.stringify(e.data).slice(0,200))}}}});send('probe-start parent-origin='+window.location.origin);document.body.appendChild(f);f.src='about:blank';send('blank-set');setTimeout(function(){{if(!f.isConnected){{return}}f.src='{entry}';send('url-set')}},30);setTimeout(function(){{send('t3s')}},3000);setTimeout(function(){{send('t8s-final')}},8000);}})();"#
                        );
                        let eval_ok = match app_handle.get_webview_window("main") {
                            Some(win) => {
                                let _ = win.eval(&script);
                                true
                            }
                            None => match app_handle.get_webview("main") {
                                // 主窗是「Window + 子 webview」多 webview 结构时，
                                // WebviewWindow 表查不到，走 webview 表（同 setup 里铺底色的写法）
                                Some(wv) => {
                                    let _ = wv.eval(&script);
                                    true
                                }
                                None => {
                                    log::warn!("[探针] 主窗 webview 不可用");
                                    false
                                }
                            },
                        };
                        if eval_ok {
                            log::info!("[探针] 已注入主窗，入口: {entry}");
                            // 轮询 title 回读事件（12 次 × 1.2s，覆盖探针全部事件）
                            let mut last = String::new();
                            for _ in 0..12 {
                                std::thread::sleep(std::time::Duration::from_millis(1200));
                                if let Some(win) = crate::main_window(&app_handle) {
                                    if let Ok(t) = win.title() {
                                        if t.starts_with("XHUBDIAG:") && t != last {
                                            last = t.clone();
                                            log::info!("[探针] 事件: {t}");
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
            }

            tray::setup(app)?;
            shortcut::setup(app)?;

            // macOS 原生应用菜单（编辑菜单是 WKWebView 里 ⌘C/⌘V 能用的前提）+
            // 自定义项事件分发。on_menu_event 是追加监听，与 tray.rs 的悬浮球
            // fb- 菜单监听共存；Windows/Linux 没有这套（窗口自带铬件即可）。
            #[cfg(target_os = "macos")]
            {
                macos::setup(app)?;
                let handle = app.handle().clone();
                app.on_menu_event(move |_app, event| {
                    let id = event.id().as_ref().to_string();
                    macos::handle_menu_event(&handle, &id);
                });
            }

            restore_window_state(app);

            // 自启动静默模式（--autostart-hidden）：主窗不显示、直接驻留托盘。
            // 必须经 tray::hide_window 更新自维护的显隐状态位，否则 MAIN_WINDOW_VISIBLE
            // 保持默认 true，全局快捷键 toggle_window 会误判「窗口可见」，只 set_focus
            // 隐藏窗口上无效调用，导致快捷键无法呼出主窗口。
            if crate::autostart::is_hidden_launch() {
                crate::tray::hide_window(app.handle());
            }

            // 桌面悬浮球（ADR 0004）：须在 autostart-hidden 的 hide_window 之后初始化，
            // 显隐联动（主窗隐藏 → 球显示）才能覆盖静默启动场景
            floating_ball::init(app.handle());

            // 主窗口启动时隐藏（tauri.conf.json visible:false），等前端内容可绘制后再 show，
            // 避免 WebView2 冷启动期间出现空白/白屏等待窗口；这里先铺上主题底色，
            // 若 show 早于首帧绘制，也只会闪主题色而非纯白
            // 主题三态：dark，或 system 且系统偏好深色 → 暗色底色；light / 系统浅色 → 亮色
            let config = config::load();
            // 登录自启动：用户开了自启动、但 LaunchAgent 因换目录/移动 .app/被清理工具
            // 删除而失效时，按当前安装路径重写。与 Windows 的 Run 键自愈对称，放在
            // 主窗显示前静默修复，不阻断启动。
            #[cfg(target_os = "macos")]
            {
                if config.run_at_startup {
                    match autostart::ensure_registered() {
                        Ok(true) => {}
                        Ok(false) => {}
                        Err(e) => log::warn!("登录自启动自愈失败: {e}"),
                    }
                }
            }
            // Windows：用户开了自启动、但 Run 键因换目录/被清理工具删除/路径变更而失效时，
            // 按当前 exe 重写。放在主窗显示前，静默修复，不阻断启动。
            #[cfg(target_os = "windows")]
            {
                if config.run_at_startup {
                    match autostart::ensure_registered() {
                        Ok(true) => {}
                        Ok(false) => {}
                        Err(e) => log::warn!("开机自启动自愈失败: {e}"),
                    }
                }
            }
            let mut dark = config.theme_mode == "dark";
            if config.theme_mode == "system" {
                dark = matches!(
                    main_window(app.handle()).and_then(|w| w.theme().ok()),
                    Some(tauri::Theme::Dark)
                );
            }
            // 工作台圆角开启时窗口侧绝不铺底色：tao 的 WM_ERASEBKGND 用 CreateSolidBrush(RGB)
            // 填充、丢弃 alpha，Color(0,0,0,0) 是「不透明黑」而非透明——填充像素会透过
            // webview 的透明区（#app 圆角外）显示为四角黑/白残块。None = 完全不填充，
            // DWM 表面保持零初始化的全透明（与各透明浮窗同口径），页面底色/壁纸由 #app 自己画；
            // 关闭圆角才用主题色兜启动空白（见 apply_workbench_background）
            let bg = if config.workbench_rounded {
                None
            } else if dark {
                Some(tauri::window::Color(18, 19, 27, 255)) // --bg-page 暗色 #12131b
            } else {
                Some(tauri::window::Color(236, 239, 246, 255)) // --bg-page 亮色 #eceff6
            };
            if let Some(window) = main_window(app.handle()) {
                let _ = window.set_background_color(bg);
                // WebviewWindow::set_background_color 原本同时铺窗口与 webview 两侧底色，
                // Window 版只铺窗口侧，这里补 webview 侧保持原行为（get_webview 按
                // label 查 webview 表，多 webview 窗口不受影响）。webview 侧 None 会被
                // runtime 折算成不透明白，圆角态必须显式传 alpha=0 真透明
                if let Some(webview) = app.get_webview("main") {
                    let _ = webview
                        .set_background_color(bg.or(Some(tauri::window::Color(0, 0, 0, 0))));
                }
                // 启动即前台：避免窗口偶尔出现在其他窗口后面；稍等再补一次焦点，
                // 绕开 Windows 前台锁定的瞬时限制
                let _ = window.set_focus();
                crate::webview_focus::focus_webview(app.handle(), "main");
                let handle = window.clone();
                let app_handle = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    let _ = handle.set_focus();
                    // 首帧渲染完 webview 子窗才稳定：这时再补一次键盘焦点（同上）
                    crate::webview_focus::focus_webview(&app_handle, "main");
                });
            }

            // 恢复上次已脱离的浮窗便签（位置/置顶/内容均持久化）
            {
                let state = app.state::<DbState>();
                let conn = state.0.lock().map_err(|e| e.to_string())?;
                let detached = crate::repo::detached_sticky::list(&conn).unwrap_or_default();
                drop(conn);
                sticky_window::restore_all(app.handle(), &detached);
            }

            // 恢复上次已浮起的倒计时浮窗（浮起状态 + 位置持久化）
            {
                let state = app.state::<DbState>();
                let conn = state.0.lock().map_err(|e| e.to_string())?;
                let floated = crate::repo::countdown::list_floated(&conn).unwrap_or_default();
                drop(conn);
                countdown_window::restore_all(app.handle(), &floated);
            }

            // 工作台倒计时卡片可见性门控：默认不可见，待前端按已提交布局上报后放开，
            // 避免启动早期（前端未就绪/卡片实际不在布局中）倒计时抢跑到点
            app.manage(countdown_ticker::CardVisible(
                std::sync::atomic::AtomicBool::new(false),
            ));

            // 启动倒计时后台驱动线程（每秒扫描到期项，托盘/隐藏时不受 WebView 节流影响）
            countdown_ticker::start(app.handle().clone());

            // 启动待办提醒后台线程（remind_at 到点发系统通知 + 前端 toast）
            todo_reminder::start(app.handle().clone());

            // 扩展 AI 工具聚合器（manifest.agent.tools）：注入宿主句柄，
            // extension_tool_list/call 经它扫描扩展与转发 service 后端
            agent::ext_tools::init(app.handle().clone());

            // 启动剪贴板监听线程（启动零加载历史，仅剪贴板变化时落库）
            clipboard::start_monitor(app.handle().clone());

            // 启动剪贴板延迟窗口操作 worker（粘贴/归还焦点统一串行执行，避免频繁 spawn 短命线程）
            clipboard::init_win_op_worker();

            // 预创建剪贴板浮层窗口（隐藏常驻）：运行时现场创建 WebView2 窗口曾与
            // 悬浮球操作交错导致整窗未响应（见 clipboard.rs::init_overlay_window 注释）
            clipboard::init_overlay_window(app.handle());

            // 预创建通知窗（隐藏常驻）：右下角自绘通知，跨 Win10/11 一致（详见 notify.rs）
            notify::init(app.handle());

            // 导出渲染窗只登记页面加载等待状态，**不预创建窗口**（2026-11 内存优化）：
            // 速记导出 PDF 的静默渲染表面挂轻量 export.html（不加载主 SPA），首次导出时
            // 按需建、建好后隐藏常驻复用，运行期只 navigate/COM（详见 export_render.rs）
            export_render::init(app.handle());

            // AI 对话独立窗口只同步模式位，**不预创建窗口**（2026-11 内存优化）：隐藏
            // renderer 实测 100MB+，首次唤起时后台线程现场建、建好后隐藏常驻复用
            // （详见 chat_window.rs）
            chat_window::init(app.handle());

            // 速达「应用内打开网页」：启动**零预创建**。主窗内嵌面板（suda-panel）首次打开时
            // 按需建、关闭即销毁；独立浏览器窗口池×1 首次「在独立窗口打开」时才建（建好后
            // 常驻复用，全部页面收进 tab）。见 suda_browser.rs
            suda_browser::init();

            // 截图 / GIF 录屏：选区覆盖层启动预创建隐藏常驻（快捷键触发必须即时弹出）；
            // 控制条首次开始录制时按需建窗（2026-12-27 内存优化，见 recorder.rs）
            recorder::init(app.handle());

            // WebView2 内存级别联动（P0，webview_mem.rs）：窗口隐藏时把常驻 renderer
            // 的内存目标级别设为 Low（弃缓存换页、脚本照常跑），显示前恢复 Normal。
            // 快路径接在各显隐函数里，这里起的是 300ms 轮询纠偏兜底线程
            webview_mem::init(app.handle());

            // 主窗关闭 WebView2 默认右键菜单（扩展 iframe 跨源，前端 window 的
            // contextmenu 拦截进不去）；DevTools 在 debug 构建保留、release 构建关闭。
            // 这是 WebView 级设置，对主窗内所有扩展 iframe 一次生效（见 lockdown_app_webview）。
            if let Some(webview) = app.get_webview("main") {
                crate::lockdown_app_webview(&webview);
            }

            // 关闭事件：拦截默认关闭，改为隐藏至托盘
            if let Some(window) = main_window(app.handle()) {
                let app_handle = app.handle().clone();
                let win_for_events = window.clone();
                // 上一跳主窗是否最小化：用来识别「最小化 → 还原」（点任务栏还原这类
                // 不经过 tray::show_window 的路径），还原时按启动密码设置请求上锁。
                let was_minimized = std::sync::atomic::AtomicBool::new(false);
                window.on_window_event(move |event| {
                    match event {
                        tauri::WindowEvent::CloseRequested { api, .. } => {
                            log::info!("收到关闭请求：保存状态并隐藏至托盘");
                            persist_window_state(&app_handle);
                            api.prevent_close();
                            crate::tray::hide_window(&app_handle);
                        }
                        // 移动/缩放都记下来：此前只在「点 × 隐藏到托盘」（CloseRequested）
                        // 时保存，长期驻留副屏、从不点 × 的用户一旦走升级重启
                        // （relaunch_app 硬退，同样不走 CloseRequested），config 里还是
                        // 很久以前的坐标，窗口就被恢复回老位置（主屏）。最小化/最大化
                        // /不可见的过滤在 persist_window_state 内部做，这里只管触发。
                        // 悬浮球联动沿用原 Resized 分支的最小化检测
                        tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_) => {
                            let minimized = win_for_events.is_minimized().unwrap_or(false);
                            let was = was_minimized.swap(minimized, std::sync::atomic::Ordering::SeqCst);
                            if !was && minimized {
                                // 最小化当下就按「恢复时需要密码」上锁（不等还原事件）：点任务栏
                                // /Win+Up 还原时锁屏层已经盖好，不会先露出未锁内容这一帧
                                crate::app_lock::request_lock_on_restore(&app_handle);
                            }
                            if was && !minimized {
                                // 最小化 → 还原（任务栏点击 / Win+Up 等）：开了「恢复时需要密码」就上锁（幂等兜底）
                                crate::app_lock::request_lock_on_restore(&app_handle);
                            }
                            crate::floating_ball::set_main_minimized(&app_handle, minimized);
                            schedule_geometry_save(&app_handle);
                        }
                        // 从别的应用切回主窗（点任务栏 / Alt+Tab / 点窗口任意处）：把键盘
                        // 焦点补进 webview。窗口被激活 ≠ 焦点进了页面，缺这一刀就是
                        // 「切回来按 ESC 没反应，得先点一下」（见 webview_focus.rs）
                        tauri::WindowEvent::Focused(true) => {
                            crate::webview_focus::focus_webview(&app_handle, "main");
                            // 切回窗口顺手对账一次（协议 §6.4 档 0）：节流在命令内部，
                            // 未开启云同步时是空操作
                            let h = app_handle.clone();
                            tauri::async_runtime::spawn(async move {
                                let state = h.state::<DbState>();
                                let _ = crate::sync::commands::sync_auto(h.clone(), state).await;
                            });
                        }
                        _ => {}
                    }
                });
            }

            // 全局快捷键事件：切换主窗口显示/隐藏
            let app_handle = app.handle().clone();
            app.listen("global-shortcut-toggle", move |_| {
                crate::tray::toggle_window(&app_handle);
            });

            // 剪贴板快捷键事件：唤起/收起剪贴板历史浮层
            let app_handle = app.handle().clone();
            app.listen("clipboard-toggle", move |_| {
                crate::clipboard::toggle_overlay(&app_handle);
            });

            // 截图快捷键事件：唤起选区层（shot 模式，框选松手直接出图）。
            // 主窗可能正隐藏着，必须在这里（Rust 侧）处理而非主窗前端。
            // open_overlay 内部说明：事件回调不在主线程，可安全操作窗口
            let app_handle = app.handle().clone();
            app.listen("shot-shortcut", move |_| {
                if let Err(e) = crate::recorder::open_overlay(&app_handle, crate::recorder::OverlayMode::Shot) {
                    log::warn!("[截图] 唤起选区层失败: {e}");
                    // macOS 上截图快捷键是唯一入口（标题栏按钮不渲染）：只写日志用户
                    // 什么也看不到。没授权就顺手把用户送到「屏幕录制」面板。
                    #[cfg(target_os = "macos")]
                    if !crate::macos::screen_capture_allowed() {
                        let _ = crate::macos::open_privacy_pane("Privacy_ScreenCapture");
                    }
                }
            });

            // 选区层 Esc 快捷取消（全局热键动态注册，recorder.rs::register_esc_hotkey）：
            // 不依赖键盘焦点——SetForegroundWindow 前台锁定下 webview 可能收不到按键
            let app_handle = app.handle().clone();
            app.listen("recorder-overlay-esc", move |_| {
                crate::recorder::hide_overlay(&app_handle);
            });

            // 搜索快捷键事件：唤起**搜索浮窗**（label `search`），不碰主窗——
            // 这是「按 Ctrl+K 只弹搜索框、不弹软件」的根本一刀。搜索 UI 原是主窗里
            // 的遮罩弹窗，结构上必须先亮主窗才显示得出来；迁进独立窗后主窗可以一直
            // 藏着。结果路由在 search_window.rs（程序/文件/独立窗网页照样不亮主窗）。
            let app_handle = app.handle().clone();
            app.listen("search-shortcut", move |_| {
                crate::search_window::toggle(&app_handle);
            });

            // 速记快捷键事件：唤起主窗（切速记视图 + 聚焦新建由主窗前端收到同名事件后做）
            let app_handle = app.handle().clone();
            app.listen("notes-shortcut", move |_| {
                crate::tray::show_window(&app_handle);
            });

            // AI 对话快捷键事件：抽屉形态先唤起主窗（面板在主窗里）；
            // 独立窗口形态不弹主窗，由主窗前端收到事件后直接唤起对话小窗
            let app_handle = app.handle().clone();
            app.listen("chat-shortcut", move |_| {
                if !crate::chat_window::mode_enabled() {
                    crate::tray::show_window(&app_handle);
                }
            });

            // 扩展快捷键命中（ext_shortcut.rs 分发，payload 见 FiredPayload）：window 形态唤起 /
            // 显示扩展独立窗、不亮主窗；其余形态先亮主窗——切视图 + 向 iframe 投递 shortcut
            // 事件由主窗前端监听同名事件后做（notes-shortcut 的分工模式）。独立窗内的投递
            // 由 ExtensionWindow.vue 自己监听（另一个 WebView 的 JS 上下文，主窗投递不到）
            let app_handle = app.handle().clone();
            app.listen(crate::ext_shortcut::EVT_FIRED, move |e| {
                let p: crate::ext_shortcut::FiredPayload =
                    match serde_json::from_str(e.payload()) {
                        Ok(p) => p,
                        Err(_) => return,
                    };
                if p.surface == "window" {
                    let existed = app_handle
                        .get_webview_window(&crate::extension::ext_window_label(&p.ext_id))
                        .is_some();
                    if !existed {
                        // 新窗还没加载完、前端监听未注册：先暂存，ExtensionWindow 挂载后取走补投
                        crate::ext_shortcut::stash_fired(p.clone());
                    }
                    let h = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(err) = crate::extension::open_extension_window(h, p.ext_id).await {
                            log::warn!("[快捷键] 打开扩展独立窗失败: {err}");
                        }
                    });
                } else if p.surface == "background" {
                    // 后台动作：不亮主窗、不开窗。投递 / 丢弃由前端按 payload.windowOpen 分工
                    //（独立窗在归独立窗，否则归主窗；主窗无活帧再发右下角通知）
                } else {
                    crate::tray::show_window(&app_handle);
                }
            });

            // 静默检查更新：启动 5s 后一次，此后按配置间隔（默认 4h）循环。
            // 受 auto_update_enabled 开关控制；检查失败静默（updater 内部记日志）。
            {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    loop {
                        {
                            let cfg = crate::config::load();
                            if cfg.auto_update_enabled {
                                let _ = updater::check_for_update(handle.clone(), None).await;
                            }
                        }
                        let hours = crate::config::load().update_interval_hours.max(1);
                        tokio::time::sleep(std::time::Duration::from_secs(hours * 3600)).await;
                    }
                });
            }

            // 低清图标缓存升级已改为手动触发（2026-10-11）：速达页右上角「修复图标」
            // 按钮调用 sweep_stale_icons 命令，按需清扫/重提不健康缓存——不再启动扫全量。

            log::info!("x-hub 启动完成");
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_initial_data,
            sync::commands::sync_status,
            sync::commands::sync_cloud_stats,
            sync::commands::sync_enable,
            sync::commands::sync_begin_pairing,
            sync::commands::sync_poll_pairing,
            sync::commands::sync_pairing_cancel,
            sync::commands::sync_now,
            sync::commands::sync_auto,
            commands::set_sync_auto_enabled,
            sync::commands::sync_device_list,
            sync::commands::sync_revoke_device,
            sync::commands::sync_disable,
            sync::commands::sync_change_passphrase,
            sync::commands::sync_rebuild_from_local,
            commands::list_resources,
            commands::create_resource,
            commands::update_resource,
            commands::get_resource_remark,
            commands::delete_resource,
            commands::reorder_resources,
            commands::launch_resource,
            commands::launch_resource_as_admin,
            commands::reveal_resource_in_explorer,
            commands::list_installed_browsers,
            commands::open_url_with_browser,
            commands::create_note,
            commands::create_note_in,
            commands::update_note,
            commands::delete_note,
            commands::list_notes,
            commands::get_note,
            // 速记改造：回收站 / 文件夹树 / 图片 GC / 双链（docs/speednote-plan.md）
            commands::trash_note,
            commands::restore_note,
            commands::purge_note,
            commands::purge_expired_notes,
            commands::list_trashed_notes,
            commands::list_note_folders,
            commands::create_note_folder,
            commands::rename_note_folder,
            commands::delete_note_folder,
            commands::reorder_note_folders,
            commands::set_note_folder,
            commands::reorder_note_orders,
            commands::set_note_icon,
            commands::purge_all_trashed_notes,
            commands::gc_orphan_note_images,
            commands::get_note_links,
            commands::rebuild_note_links,
            // 速记导出/导入（docs/speednote-plan.md §8，限定自有产物）
            note_io::export_notes,
            note_io::import_notes,
            note_io::import_notes_cancel,
            // 随手导出（单条/整夹 × Markdown/HTML/PDF，表格笔记单条另有 Excel，见 note_io.rs #t69）
            note_io::export_note_file,
            note_io::export_note_sheet,
            note_io::export_notes_of_folder,
            note_io::export_notes_cancel,
            commands::list_todos,
            commands::create_todo,
            commands::toggle_todo,
            commands::update_todo,
            commands::set_todo_quadrant,
            commands::delete_todo,
            commands::list_all_todo_attachments,
            commands::import_todo_image_file,
            commands::add_todo_image_data,
            commands::stage_todo_image,
            commands::attach_todo_file,
            commands::remove_todo_attachment,
            commands::open_todo_attachment,
            commands::reveal_todo_attachment,
            commands::restore_todo_attachments,
            commands::schedule_todo,
            commands::set_todo_notify_mode,
            commands::reorder_todo_orders,
            commands::move_todo_child,
            commands::detach_todo_child,
            commands::set_todo_description,
            commands::set_todo_pinned,
            commands::set_todo_repeat,
            commands::complete_todo_recurring,
            commands::undo_todo_recurring,
            commands::expand_todo_occurrences,
            commands::list_todo_tags,
            commands::create_todo_tag,
            commands::update_todo_tag,
            commands::delete_todo_tag,
            commands::set_todo_tags,
            commands::list_todo_tag_links,
            commands::list_stickies,
            commands::save_sticky,
            commands::get_detached_stickies,
            commands::detach_sticky,
            commands::focus_detached_sticky,
            commands::save_detached_sticky,
            commands::toggle_detached_sticky_pin,
            commands::restore_detached_sticky,
            commands::delete_detached_sticky,
            commands::list_countdowns,
            commands::create_countdown,
            commands::update_countdown,
            commands::delete_countdown,
            commands::pause_countdown,
            commands::resume_countdown,
            commands::float_countdown,
            commands::unfloat_countdown,
            commands::set_countdown_card_visible,
            commands::list_snippets,
            commands::list_snippet_tags,
            commands::create_snippet,
            commands::update_snippet,
            commands::delete_snippet,
            commands::toggle_snippet_pin,
            commands::record_snippet_copy,
            commands::toggle_prompt_float,
            commands::toggle_todo_float,
            commands::toggle_float_pin,
            commands::search_all,
            search_window::search_window_toggle,
            search_window::search_window_hide,
            search_window::search_window_is_visible,
            search_window::search_open_resource,
            search_window::search_open_note,
            search_window::search_open_todo,
            search_window::search_open_settings,
            search_window::search_open_extension,
            commands::save_config,
            commands::set_window_always_on_top,
            commands::set_always_on_top_config,
            commands::apply_workbench_background,
            commands::get_global_shortcut,
            commands::set_global_shortcut,
            commands::set_search_shortcut,
            commands::set_chat_shortcut,
            commands::set_notes_shortcut,
            commands::set_shot_shortcut,
            commands::set_shortcut_enabled,
            // 截图 / GIF 录屏（recorder.rs）：选区层 + 控制条 + 产物落盘
            recorder::recorder_open_overlay,
            recorder::recorder_close_overlay,
            recorder::recorder_start,
            recorder::recorder_control_ready,
            recorder::recorder_stop,
            recorder::recorder_cancel,
            recorder::recorder_capture_shot,
            recorder::recorder_reveal,
            // 贴图（盯住）：钉屏展示截图
            recorder::recorder_pin_shot,
            recorder::recorder_pin_take,
            recorder::recorder_pin_reveal,
            recorder::recorder_pin_close,
            // 窗口自动识别：用户首次交互后停跟随
            recorder::recorder_hover_lock,
            commands::get_run_at_startup,
            commands::set_run_at_startup,
            commands::get_startup_hidden,
            notify::notice_ready,
            notify::notice_layout,
            notify::notice_dismiss_window,
            commands::log_client_error,
            commands::minimize_window,
            commands::toggle_maximize,
            commands::hide_to_tray,
            commands::parse_dropped_path,
            commands::import_icon_file,
            commands::sweep_stale_icons,
            // 速达文件卡片缩略图（issue #63）：Shell 内容缩略图 + 磁盘缓存
            file_thumb::file_thumbnail,
            commands::import_wallpaper,
            commands::cleanup_wallpapers,
            commands::import_note_image,
            commands::copy_note_image,
            commands::import_note_sheet,
            commands::save_note_sheet,
            commands::create_sheet_note,
            commands::inspect_path,
            commands::scan_installed_apps,
            commands::scan_desktop,
            commands::delete_desktop_shortcuts,
            commands::scan_browser_bookmarks,
            commands::fetch_favicons,
            commands::get_running_processes,
            commands::list_tags,
            commands::create_tag,
            commands::rename_tag,
            commands::delete_tag,
            commands::get_note_tags,
            commands::set_note_tags,
            commands::list_note_tags,
            commands::backup_data,
            commands::pick_save_path,
            commands::export_todos,
            commands::export_todos_file,
            commands::restore_data,
            commands::get_data_path,
            commands::change_data_dir,
            commands::restart_app,
            commands::list_workspaces,
            commands::upload_chat_attachment,
            commands::upload_chat_attachment_bytes,
            commands::create_workspace,
            commands::rename_workspace,
            commands::delete_workspace,
            commands::relocate_workspace,
            commands::open_workspace_dir,
            commands::open_workspace_file,
            commands::reveal_workspace_file,
            commands::rebuild_default_workspace_dir,
            commands::list_chat_sessions,
            commands::create_chat_session,
            commands::delete_chat_session,
            commands::rename_chat_session,
            commands::set_chat_session_model,
            commands::set_chat_session_kb_scope,
            commands::set_chat_session_thinking_mode,
            commands::list_chat_messages,
            commands::send_chat_message,
    commands::send_agent_message,
    commands::respond_agent_approval,
    commands::list_agent_approvals,
    commands::cancel_agent_turn,
            commands::ai_transform_note,
            commands::get_chat_models,
            commands::save_chat_models,
            commands::fetch_chat_provider_models,
            commands::get_chat_api_key,
            commands::set_chat_panel,
            commands::get_chat_panel,
            commands::set_chat_panel_side,
            commands::set_chat_selected_model,
            commands::get_ui_config,
            chat_window::chat_window_get_state,
            chat_window::chat_window_toggle,
            chat_window::chat_window_close,
            chat_window::chat_window_set_pinned,
            chat_window::chat_window_save_mode,
            chat_window::chat_window_open_settings,
            suda_browser::suda_browser_open,
            suda_browser::suda_browser_open_url,
            suda_browser::suda_browser_open_tab,
            suda_browser::suda_browser_activate_tab,
            suda_browser::suda_browser_close_tab,
            suda_browser::suda_browser_close,
            suda_browser::suda_browser_navigate,
            suda_browser::suda_browser_back,
            suda_browser::suda_browser_forward,
            suda_browser::suda_browser_reload,
            suda_browser::suda_browser_open_system,
            suda_browser::suda_browser_chrome_height,
            suda_browser::suda_browser_state,
            suda_browser::suda_browser_slots,
            suda_browser::suda_panel_show,
            suda_browser::suda_panel_bounds,
            suda_browser::suda_panel_hide,
            suda_browser::suda_panel_navigate,
            suda_browser::suda_panel_back,
            suda_browser::suda_panel_forward,
            suda_browser::suda_panel_reload,
            commands::list_subcategories,
            commands::create_subcategory,
            commands::rename_subcategory,
            commands::delete_subcategory,
            commands::reorder_subcategories,
            commands::set_default_subcategory,
            commands::list_zones,
            commands::create_zone,
            commands::rename_zone,
            commands::delete_zone,
            commands::reorder_zones,
            commands::resize_zone,
            commands::resize_all_zones,
            commands::set_zone_scale,
            commands::set_resources_zone,
            commands::reorder_resources_zoned,
            commands::set_suda_web_open_mode,
            commands::get_app_info,
            commands::clipboard_list,
            commands::clipboard_get,
            commands::clipboard_thumb,
            commands::clipboard_copy,
            commands::clipboard_paste,
            commands::clipboard_toggle_pin,
            commands::clipboard_delete,
            commands::clipboard_clear,
            commands::clipboard_set_paused,
            commands::clipboard_activate,
            commands::clipboard_hide,
            commands::set_clipboard_paste_method,
            commands::set_clipboard_media_enabled,
            commands::clipboard_export_image,
            commands::clipboard_get_info,
            commands::set_clipboard_shortcut,
            commands::set_clipboard_retention,
            sysmon::get_system_info,
            extension::list_extensions,
            extension::restart_extension_service,
            extension::extensions_stamp,
            extension::read_extension_entry,
            extension::open_extension_window,
            extension::open_extension_dir,
            extension::uninstall_extension,
            extension::get_extension_permissions,
            extension::set_extension_permission,
            ext_shortcut::list_extension_shortcuts,
            ext_shortcut::set_extension_shortcut_key,
            ext_shortcut::set_extension_shortcut_enabled,
            ext_shortcut::sync_extension_shortcuts,
            ext_shortcut::extension_shortcut_not_running,
            ext_shortcut::take_pending_ext_shortcut,
            extension::get_dev_mode_status,
            extension::add_dev_extension,
            extension::remove_dev_extension,
            extension::dev_extensions_stamp,
            // 扩展开发技能包（Skills）：内置 x-hub-extension 一键装到本机 AI 助手的 skills 目录
            skills::get_skill_overview,
            skills::install_skill,
            skills::uninstall_skill,
            skills::remove_skill_root,
            // 平台账号（登录 / 额度 / 开发者申请）
            // 注意：服务端地址内置为常量（见 config::DEFAULT_SERVER_URL），无 account_set_server 命令
            account::account_status,
            account::account_login_github_start,
            account::account_login_github_poll,
            account::account_login_email_send,
            account::account_login_email_verify,
            account::account_logout,
            account::account_redeem,
            account::dev_apply,
            account::dev_apply_status,
            account::account_list_devices,
            account::account_revoke_device,
            // 扩展发布（打包上传 / 我的提交 / 撤回）
            publisher::dev_submit,
            // 发布弹窗的截图缩略图预览（读本地图为 data URL）
            publisher::read_image_data_url,
            // 发布弹窗「引用上一版截图」：下载市场清单里已上架版本的截图到临时文件
            publisher::fetch_remote_screenshots,
            publisher::dev_list_submissions,
            publisher::dev_get_submission,
            publisher::dev_withdraw_submission,
            // 发布前本地预检（作者侧 lint：只做已开源口径的检查，不作为放行依据）
            precheck::precheck_extension,
            // 平台 AI 额度（登录后可直接使用的模型列表）
            chat::platform_models,
            // 供应商预设（「添加供应商」快速填充；后台可配）
            chat::platform_provider_presets,
            market::get_market_registry,
            market::refresh_market_registry,
            market::install_from_market,
            market::report_market_install,
            market::install_local_archive,
            market::pack_extension_archive,
            market::update_extension,
            // 扩展反馈板（平台托管、公开可见）：提交 / 公开列表 / 开发者收件箱
            feedback::submit_extension_feedback,
            feedback::list_extension_feedback,
            feedback::feedback_inbox_unread,
            feedback::feedback_inbox_list,
            feedback::feedback_mark_read,
            feedback::feedback_reply,
            feedback::feedback_hide,
            updater::check_for_update,
            updater::download_update,
            updater::get_update_status,
            updater::skip_update_version,
            updater::snooze_update,
            process::open_external,
            xhub_api::xhub_call,
            commands::check_connectivity,
            commands::get_weather,
            commands::get_quote,
            commands::set_weather_city,
            commands::locate_weather_by_ip,
            floating_ball::floating_ball_get_state,
            floating_ball::floating_ball_save_settings,
            floating_ball::floating_ball_drag_begin,
            floating_ball::floating_ball_drag_cancel,
            floating_ball::floating_ball_expand,
            floating_ball::floating_ball_trigger,
            floating_ball::floating_ball_context_menu,
            floating_ball::floating_ball_reapply,
            commands::get_theme_config,
            // ---- 知识库（docs/knowledge-base-builtin-plan.md）----
            crate::kb::commands::kb_overview,
            crate::kb::commands::kb_collections_list,
            crate::kb::commands::kb_collection_create,
            crate::kb::commands::kb_collection_update,
            crate::kb::commands::kb_collection_delete,
            crate::kb::commands::kb_documents_list,
            crate::kb::commands::kb_document_detail,
            crate::kb::commands::kb_set_favorite,
            crate::kb::commands::kb_add_files,
            crate::kb::commands::kb_add_url,
            crate::kb::commands::kb_add_notes,
            crate::kb::commands::kb_importable_notes,
            crate::kb::commands::kb_retry_document,
            crate::kb::commands::kb_reindex_document,
            crate::kb::commands::kb_delete_document,
            crate::kb::commands::kb_delete_documents,
            crate::kb::commands::kb_move_documents,
            crate::kb::commands::kb_reveal_document,
            crate::kb::commands::kb_resolve_chunks,
            crate::kb::commands::embedding_settings_get,
            crate::kb::commands::embedding_test,
            crate::kb::commands::embedding_settings_save,
            crate::kb::commands::embedding_settings_clear,
            crate::kb::commands::kb_set_embedding_model,
            crate::kb::commands::kb_vector_status,
            crate::kb::commands::kb_revectorize_all,
            crate::kb::commands::rerank_settings_get,
            crate::kb::commands::rerank_test,
            crate::kb::commands::rerank_settings_save,
            crate::kb::commands::rerank_settings_clear,
            crate::kb::commands::kb_set_rerank_model,
            crate::kb::commands::kb_enhancement_status,
            crate::kb::commands::kb_enhancement_settings_save,
            crate::kb::commands::kb_context_generate_all,
            crate::kb::commands::kb_reindex_all,
            crate::kb::commands::kb_debug_search,
            // 启动密码 / 主窗锁屏
            app_lock::app_lock_status,
            app_lock::app_lock_set_password,
            app_lock::app_lock_change_password,
            app_lock::app_lock_verify,
            app_lock::app_lock_reset_with_recovery,
            app_lock::app_lock_new_recovery,
            app_lock::app_lock_copy_recovery,
            app_lock::app_lock_set_options,
            app_lock::app_lock_disable,
            // macOS 隐私权限（辅助功能 / 屏幕录制）：状态查询 + 跳系统设置面板
            commands::macos_permission_status,
            commands::macos_open_privacy_pane,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            // macOS：点 Dock 图标（应用已在运行但没有可见窗口）时把主窗唤回来。
            // 其它平台没有 Reopen 语义，这条分支不会命中。
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen {
                has_visible_windows,
                ..
            } = &event
            {
                macos::handle_reopen(app, *has_visible_windows);
            }
            // 宿主退出：保存窗口几何（托盘点「退出」路径，窗口隐藏时 persist 内部
            // 自行跳过）+ 停止所有 service 后端进程，避免 Node 子进程残留
            if let tauri::RunEvent::Exit = event {
                persist_window_state(app);
                service::stop_all(app);
                // 先显式移除托盘图标：set_visible/destroy 那类 API 会 run_on_main_thread 回投到
                // 事件循环（本回调正在主线程里跑，投回去没人处理，就是当年「退出流程被拖死」的
                // 真凶）；remove_tray_by_id 是同步移除 + 析构发 Shell_NotifyIcon(NIM_DELETE)，
                // 不依赖事件循环，既不解架也消掉 Explorer 里悬停才清的幽灵图标。
                app.remove_tray_by_id("main-tray");
                // Windows 上 WebView2 子窗口销毁偶发把退出流程拖死（托盘点「退出」
                // 后进程不消失），清理完成后直接结束进程，保证退出 100% 生效
                std::process::exit(0);
            }
        });
}
