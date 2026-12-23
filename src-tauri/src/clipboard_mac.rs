//! macOS 剪贴板历史（NSPasteboard 原生实现）。
//!
//! 与 Windows 版（`clipboard.rs`）同语义、不同底座：
//!   - Windows：`WM_CLIPBOARDUPDATE` 事件 + 低层鼠标钩子 + `SendInput` 按键注入；
//!   - macOS：`NSPasteboard.changeCount` 轮询（原生调用微秒级，600ms 一跳）+ 窗口失焦
//!     收起 + `CGEvent` 合成 ⌘V 注入（需「辅助功能」授权）。
//!
//! 共用口径（两平台必须一致，前端与数据库不区分平台）：
//!   - 类型优先级 文件 > 图片 > 文本（macOS 上 Finder 的「拷贝文件」会同时带
//!     `public.file-url` 与可能的预览图，用户意图明确是文件，故文件排最前；
//!     Windows 版顺序为 图片 > 文件 > 文本，因为 CF_HDROP 与位图常同时出现）；
//!   - 文本带 HTML 富文本片段一并入库；图片落盘 `数据根/clipboard/images/`，
//!     入库 kind=image 并按内容哈希去重；文件入 kind=file；
//!   - 自写回声抑制：写回剪贴板后 10s 内读到同内容不再入库（哈希指纹）；
//!   - 暂停记录 / 图片、文件开关走同一份 AppConfig。
//!
//! 不引入 AppleScript 桥：NSPasteboard 与 CGEvent 都走 objc2 直接调用，避免每次轮询
//! 拉起子进程（osascript 单次 ~40ms），也避免用户被迫接受「自动化」授权。

use crate::commands::DbState;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl};

/// 剪贴板浮窗窗口 label（App.vue 按此路由渲染 ClipboardOverlay）
pub const CLIPBOARD_WINDOW_LABEL: &str = "clipboard";
pub const CLIPBOARD_WIDTH: f64 = 520.0;
pub const CLIPBOARD_HEIGHT: f64 = 440.0;

/// changeCount 轮询间隔：原生调用开销可忽略，但采样太快只是空转
const POLL_INTERVAL_MS: u64 = 600;
/// 多格式写入的沉降时间：复制时应用往往分几步写（先 text 后 html、先 png 后 tiff），
/// 等一小段再读才能一次拿到完整内容
const SETTLE_MS: u64 = 120;
/// 自写回声抑制窗口（秒）
const ECHO_SUPPRESS_SECONDS: u64 = 10;

/// 唤起浮层前的前台应用（粘贴时先把它重新激活，再注入 ⌘V）
#[derive(Clone, Debug)]
pub struct PrevApp {
    pub pid: i32,
    pub name: String,
    /// 唤起浮层前聚焦的是否为本应用主窗口（只有主窗能 JS 直插；其它自有窗走 ⌘V）
    pub is_main_window: bool,
}

/// 跨命令共享的剪贴板浮层状态
pub struct ClipboardState {
    /// 唤起浮层前的前台应用；`is_main_window` 为真表示目标其实是本应用的主窗口
    pub prev_app: Mutex<Option<PrevApp>>,
    /// 浮层显隐代次：hide_overlay 的延迟归还焦点线程凭它确认这 60ms 内没有再唤起/收起
    pub focus_epoch: std::sync::atomic::AtomicU64,
}

impl Default for ClipboardState {
    fn default() -> Self {
        Self {
            prev_app: Mutex::new(None),
            focus_epoch: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

/// 自写回声指纹：`(哈希, 写入时刻)`。写回剪贴板后监听线程必定看到一个 changeCount
/// 跳变，靠这个指纹把「自己写进去的」认出来跳过。
static SELF_SET: Mutex<Option<(u64, Instant)>> = Mutex::new(None);

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn hash_text(text: &str, html: Option<&str>) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    html.hash(&mut h);
    h.finish()
}

fn hash_files(paths: &[String]) -> u64 {
    let mut h = DefaultHasher::new();
    for p in paths {
        p.hash(&mut h);
        // 路径 + 文件大小（同名不同内容也能区分）——与 master Windows 版同口径
        if let Ok(meta) = std::fs::metadata(p) {
            meta.len().hash(&mut h);
        }
    }
    h.finish()
}

fn record_self_set(hash: u64) {
    if let Ok(mut guard) = SELF_SET.lock() {
        *guard = Some((hash, Instant::now()));
    }
}

fn is_self_set(hash: u64) -> bool {
    let Ok(guard) = SELF_SET.lock() else {
        return false;
    };
    match *guard {
        Some((h, at)) if h == hash => at.elapsed() < Duration::from_secs(ECHO_SUPPRESS_SECONDS),
        _ => false,
    }
}

/// 供命令层在清空/切换后重置回声指纹（与 Windows 版同名同义）
pub fn clear_self_set_fingerprint() {
    if let Ok(mut guard) = SELF_SET.lock() {
        *guard = None;
    }
}

// ---------------------------------------------------------------------------
// NSPasteboard 读写（objc2 直连，无子进程）
// ---------------------------------------------------------------------------

mod pb {
    use objc2::runtime::ProtocolObject;
    use objc2::rc::Retained;
    use objc2_app_kit::{
        NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardTypeFileURL,
        NSPasteboardTypeHTML, NSPasteboardTypePNG, NSPasteboardTypeString, NSPasteboardTypeTIFF,
        NSPasteboardWriting, NSWorkspace,
    };
    use objc2_foundation::{NSArray, NSData, NSDictionary, NSString, NSURL};

    // NSPasteboard 的类型常量在 objc2 里是 `extern static`，访问本身是 unsafe；
    // 统一在这里收口成安全函数，调用点读起来与普通常量一致。
    fn ty_string() -> &'static objc2_app_kit::NSPasteboardType {
        unsafe { NSPasteboardTypeString }
    }
    fn ty_html() -> &'static objc2_app_kit::NSPasteboardType {
        unsafe { NSPasteboardTypeHTML }
    }
    fn ty_png() -> &'static objc2_app_kit::NSPasteboardType {
        unsafe { NSPasteboardTypePNG }
    }
    fn ty_tiff() -> &'static objc2_app_kit::NSPasteboardType {
        unsafe { NSPasteboardTypeTIFF }
    }
    fn ty_file_url() -> &'static objc2_app_kit::NSPasteboardType {
        unsafe { NSPasteboardTypeFileURL }
    }

    /// 当前 changeCount（变化即说明剪贴板被写过）
    pub fn change_count() -> isize {
        NSPasteboard::generalPasteboard().changeCount()
    }

    pub(super) fn pasteboard() -> Retained<NSPasteboard> {
        NSPasteboard::generalPasteboard()
    }

    fn has_type(pb: &NSPasteboard, wanted: &str) -> bool {
        let Some(types) = pb.types() else {
            return false;
        };
        // 不用 t.to_string()（每个类型都新分配一个 String）：直接 NSString 比较，wanted 只建一次
        let wanted = NSString::from_str(wanted);
        types.iter().any(|t| t.isEqualToString(&wanted))
    }

    /// 读文件列表：逐 pasteboard item 取 `public.file-url`
    pub fn read_files() -> Option<Vec<String>> {
        let pb = pasteboard();
        if !has_type(&pb, "public.file-url") {
            return None;
        }
        let items = pb.pasteboardItems()?;
        let mut paths = Vec::new();
        for item in items.iter() {
            if let Some(url) = item.stringForType(ty_file_url()) {
                if let Some(path) = file_url_to_path(&url.to_string()) {
                    paths.push(path);
                }
            }
        }
        paths.retain(|p| std::path::Path::new(p).exists());
        if paths.is_empty() {
            None
        } else {
            Some(paths)
        }
    }

    /// `file:///Users/x/a%20b.png` → `/Users/x/a b.png`
    pub(super) fn file_url_to_path(url: &str) -> Option<String> {
        let rest = url.strip_prefix("file://")?;
        // 去掉可能的主机段（`file://localhost/...`）
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        // 非 UTF-8 文件名（历史 legacy 编码）不要让整条文件列表整个丢掉：有损解码兜底
        let decoded = percent_encoding::percent_decode_str(rest)
            .decode_utf8_lossy()
            .into_owned();
        if decoded.is_empty() {
            None
        } else {
            Some(decoded)
        }
    }

    /// 读图片并统一成 PNG 字节（TIFF 由 AppKit 转码，不引新依赖）
    pub fn read_image_png() -> Option<Vec<u8>> {
        let pb = pasteboard();
        if let Some(data) = pb.dataForType(ty_png()) {
            let bytes = data.to_vec();
            if !bytes.is_empty() {
                return Some(bytes);
            }
        }
        if !has_type(&pb, "public.tiff") {
            return None;
        }
        let tiff = pb.dataForType(ty_tiff())?;
        let png = tiff_to_png(&tiff).filter(|b| !b.is_empty());
        if png.is_none() {
            log::warn!("[剪贴板] TIFF 转 PNG 失败，该图片未入库");
        }
        png
    }

    /// NSData(TIFF) → PNG 字节
    fn tiff_to_png(tiff: &NSData) -> Option<Vec<u8>> {
        let rep = NSBitmapImageRep::imageRepWithData(tiff)?;
        let props = NSDictionary::<objc2_app_kit::NSBitmapImageRepPropertyKey, objc2::runtime::AnyObject>::new();
        let png = unsafe {
            rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props)
        }?;
        Some(png.to_vec())
    }

    /// PNG 字节 → NSData(TIFF)，供「只认 TIFF 的应用」粘贴（如部分 Office/IM 输入框）
    fn png_to_tiff(png: &[u8]) -> Option<Retained<NSData>> {
        let data = NSData::with_bytes(png);
        let rep = NSBitmapImageRep::imageRepWithData(&data)?;
        let props = NSDictionary::<objc2_app_kit::NSBitmapImageRepPropertyKey, objc2::runtime::AnyObject>::new();
        unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::TIFF, &props) }
    }

    /// 读文本 + HTML 富文本片段
    pub fn read_text() -> Option<(String, Option<String>)> {
        let pb = pasteboard();
        let text = pb.stringForType(ty_string())?;
        let text = text.to_string();
        if text.is_empty() {
            return None;
        }
        // HTML 富文本：public.html 优先，Apple HTML pasteboard type 兜底（部分老式
        // Cocoa 应用只写后者）；超过 256K UTF-16 单元的片段直接丢弃——远超入库上限
        // MAX_HTML_LEN，防拖垮监听线程。与 master JXA 版 probe_html 同口径。
        let html = ["public.html", "Apple HTML pasteboard type"]
            .iter()
            .find_map(|t| {
                let ty = NSString::from_str(t);
                let b = pb.dataForType(&ty)?.to_vec();
                if b.is_empty() {
                    return None;
                }
                // 某个类型的字节不是 UTF-8 时继续试下一个类型（不要在这里丢 html）；
                // 老式 Cocoa 应用的 Apple HTML 可能是非 UTF-8，退回 NSString 自己的解码
                if let Ok(h) = String::from_utf8(b) {
                    return Some(h);
                }
                pb.stringForType(&ty).map(|s| s.to_string())
            })
            .filter(|h| h.encode_utf16().count() <= 262_144);
        Some((text, html))
    }

    /// 写纯文本（+ 可选 HTML 富文本）
    pub fn write_text(text: &str, html: Option<&str>) -> Result<(), String> {
        let pb = pasteboard();
        pb.clearContents();
        let ok = pb.setString_forType(&NSString::from_str(text), ty_string());
        if !ok {
            return Err("写入系统剪贴板失败".into());
        }
        if let Some(html) = html {
            if !html.is_empty() {
                let data = NSData::with_bytes(html.as_bytes());
                pb.setData_forType(Some(&data), ty_html());
            }
        }
        Ok(())
    }

    /// 写图片（PNG 字节 → 同时写 public.png 与 public.tiff 两种类型）
    pub fn write_image_png(png: &[u8]) -> Result<(), String> {
        let pb = pasteboard();
        pb.clearContents();
        let data = NSData::with_bytes(png);
        if !pb.setData_forType(Some(&data), ty_png()) {
            return Err("写入图片到系统剪贴板失败".into());
        }
        if let Some(tiff) = png_to_tiff(png) {
            pb.setData_forType(Some(&tiff), ty_tiff());
        }
        Ok(())
    }

    /// 写文件列表（Finder 可直接 ⌘V 粘贴到目录）
    pub fn write_files(paths: &[String]) -> Result<(), String> {
        if paths.is_empty() {
            return Err("没有可复制的文件".into());
        }
        let objects: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = paths
            .iter()
            .map(|p| {
                ProtocolObject::from_retained(NSURL::fileURLWithPath(&NSString::from_str(p)))
            })
            .collect();
        let array = NSArray::from_retained_slice(&objects);
        let pb = pasteboard();
        pb.clearContents();
        if !pb.writeObjects(&array) {
            return Err("写入文件到系统剪贴板失败".into());
        }
        Ok(())
    }

    /// 前台应用（写入历史的来源应用 / 粘贴前要重新激活的目标）
    pub fn frontmost_app() -> Option<super::PrevApp> {
        let ws = NSWorkspace::sharedWorkspace();
        let app = ws.frontmostApplication()?;
        Some(super::PrevApp {
            pid: app.processIdentifier(),
            name: app
                .localizedName()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "未知应用".to_string()),
            // 默认不是主窗：要判定得在唤起前由调用方（toggle_overlay）看 main 是否聚焦
            is_main_window: false,
        })
    }

    /// 指定进程是否已是前台应用（确认激活完成后再发 ⌘V，避免盲等后把按键打进错误窗口）
    pub fn is_frontmost(pid: i32) -> bool {
        use objc2_app_kit::NSWorkspace;
        NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map(|a| a.processIdentifier() == pid)
            .unwrap_or(false)
    }

    /// 重新激活指定进程对应的应用（把焦点还给「唤起浮层前」的应用）
    pub fn activate_app(pid: i32) {
        use objc2_app_kit::NSRunningApplication;
        if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
            // ActivateAllWindows：把该应用的所有窗口带到前面（含最小化的）
            let _ = app.activateWithOptions(
                objc2_app_kit::NSApplicationActivationOptions::ActivateAllWindows,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 载荷读取与入库
// ---------------------------------------------------------------------------

/// 一次剪贴板读取的结果
enum Payload {
    Text {
        content: String,
        html: Option<String>,
    },
    /// 统一成 PNG 字节（落盘快照与入库去重都用它）
    Image {
        png: Vec<u8>,
    },
    Files {
        paths: Vec<String>,
    },
}

/// 读取当前剪贴板并按优先级分派：文件 > 图片 > 文本
fn read_payload() -> Option<Payload> {
    if let Some(paths) = pb::read_files() {
        return Some(Payload::Files { paths });
    }
    if let Some(png) = pb::read_image_png() {
        return Some(Payload::Image { png });
    }
    let (content, html) = pb::read_text()?;
    Some(Payload::Text { content, html })
}

/// 供 agent 工具 / 命令层读取剪贴板文本（带两次重试，兜住复制方短暂占用的场景）
pub fn read_clipboard_with_retry() -> Option<(String, Option<String>)> {
    for delay in [0u64, 60, 160] {
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        if let Some((text, html)) = pb::read_text() {
            return Some((text, html));
        }
    }
    None
}

/// 供命令层读取剪贴板纯文本（与 Windows 版同名同义）
pub fn read_clipboard() -> Option<(String, Option<String>)> {
    pb::read_text()
}

fn clipboard_images_dir() -> Option<std::path::PathBuf> {
    let dir = crate::paths::data_root().join("clipboard").join("images");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// 图片快照落盘（内容哈希命名 + 时间戳后缀，同图不同次粘贴各留一份原图）
fn save_image_snapshot(png: &[u8], hash: u64) -> Option<String> {
    let dir = clipboard_images_dir()?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = dir.join(format!("{:016x}_{}.png", hash, nanos));
    std::fs::write(&path, png).ok()?;
    Some(path.to_string_lossy().into_owned())
}

fn insert_into_db<T>(
    app: &AppHandle,
    f: impl FnOnce(&rusqlite::Connection) -> Result<T, String>,
) -> Result<T, String> {
    let state = app.try_state::<DbState>().ok_or("剪贴板状态未就绪")?;
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    f(&conn)
}

/// 处理一次剪贴板变化：读取 → 回声抑制 → 入库（由监听线程调用）
fn handle_clipboard_update(app: &AppHandle) {
    let cfg = crate::config::load();
    if cfg.clipboard_paused {
        return;
    }

    // 复制方可能还在分步写多种类型（text/html/png/tiff）：一次读不到时等 120ms 再读一次
    let Some(payload) = read_payload().or_else(|| {
        std::thread::sleep(Duration::from_millis(120));
        read_payload()
    }) else {
        return;
    };
    let source = pb::frontmost_app().map(|a| a.name);

    let result: Result<(), String> = match payload {
        Payload::Text { content, html } => {
            if content.trim().is_empty() {
                return;
            }
            if is_self_set(hash_text(&content, html.as_deref())) {
                log::debug!("[剪贴板] 忽略自身文本写入回声");
                return;
            }
            insert_into_db(app, |conn| {
                crate::repo::clipboard::insert(conn, &content, html.as_deref(), source.as_deref())
                    .map_err(|e| e.to_string())
            })
        }
        Payload::Image { png } => {
            if !cfg.clipboard_image_enabled {
                return;
            }
            let hash = hash_bytes(&png);
            if is_self_set(hash) {
                log::debug!("[剪贴板] 忽略自身图片写入回声");
                return;
            }
            let Some(path) = save_image_snapshot(&png, hash) else {
                log::warn!("[剪贴板] 图片快照落盘失败，已跳过");
                return;
            };
            let dedup_key = format!("{:016x}", hash);
            match insert_into_db(app, |conn| {
                crate::repo::clipboard::insert_image(conn, &dedup_key, &path, source.as_deref())
                    .map_err(|e| e.to_string())
            }) {
                Ok(true) => {
                    // 入库后预生成缩略图：丢到阻塞线程池、不占监听线程（2026-12-17 master 修）——
                    // 同步生成期间去抖 worker「只留最新」会丢掉连续截图的中间帧。失败退回按需生成
                    // （clipboard_thumb 命令），不影响入库。与 Windows 实现同口径。
                    let thumb_path = path.clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        if let Err(e) = crate::clipboard_thumb::ensure_thumb(&thumb_path) {
                            log::debug!("剪贴板缩略图预生成失败（将按需重试）: {e}");
                        }
                    });
                    Ok(())
                }
                Ok(false) => {
                    // 同一张图已存在（去重挪到最前），删掉这次多余快照
                    let _ = std::fs::remove_file(&path);
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        Payload::Files { paths } => {
            if !cfg.clipboard_file_enabled {
                return;
            }
            if is_self_set(hash_files(&paths)) {
                log::debug!("[剪贴板] 忽略自身文件写入回声");
                return;
            }
            insert_into_db(app, |conn| {
                crate::repo::clipboard::insert_files(conn, &paths, source.as_deref())
                    .map_err(|e| e.to_string())
            })
        }
    };

    if let Err(e) = result {
        log::warn!("[剪贴板] 历史入库失败: {e}");
    }
}

/// 启动剪贴板监听线程（changeCount 轮询；启动零加载，只在内容变化时入库）
pub fn start_monitor(app: AppHandle) {
    std::thread::spawn(move || {
        log::info!(
            "macOS 剪贴板监听启动（NSPasteboard.changeCount 轮询 {POLL_INTERVAL_MS}ms）"
        );
        let mut last = pb::change_count();
        loop {
            // 轮询线程常驻：每轮包一个 autoreleasepool 排空 NSPasteboard/NSString 等
            // 临时对象（不排空会随续跑持续涨内存）。
            objc2::rc::autoreleasepool(|_| {
                std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
                let now = pb::change_count();
                if now == last {
                    return;
                }
                // 沉降后重读一次计数：分阶段写入期间计数会连跳，等它停下来再取内容
                std::thread::sleep(Duration::from_millis(SETTLE_MS));
                last = pb::change_count();
                handle_clipboard_update(&app);
            });
        }
    });
}

/// macOS 没有独立的「延迟窗口操作 worker」：粘贴时序只依赖一次应用激活 + 按键，
/// 直接在新线程里做即可。保留该函数是为了与 Windows 版的调用点保持同一接口。
pub fn init_win_op_worker() {}

// ---------------------------------------------------------------------------
// 剪贴板写入（回声指纹与 Windows 版同口径）
// ---------------------------------------------------------------------------

/// 写文本到剪贴板；`html` 是可选富文本片段（与纯文本同源）
pub fn set_clipboard(text: &str, html: Option<&str>) -> Result<(), String> {
    pb::write_text(text, html)?;
    record_self_set(hash_text(text, html));
    Ok(())
}

/// 写图片到剪贴板（读快照文件字节）
pub fn set_clipboard_image(path: &str) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取图片快照失败: {e}"))?;
    set_clipboard_image_bytes(&bytes)
}

/// 写图片字节到剪贴板（非 PNG 格式先转码成 PNG；PNG 原样写）
pub fn set_clipboard_image_bytes(bytes: &[u8]) -> Result<(), String> {
    let png = ensure_png(bytes)?;
    pb::write_image_png(&png)?;
    record_self_set(hash_bytes(&png));
    Ok(())
}

/// 把任意图片字节统一成 PNG（已是 PNG 则原样返回，避免二次编码劣化）
fn ensure_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
    const PNG_MAGIC: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if bytes.starts_with(PNG_MAGIC) {
        return Ok(bytes.to_vec());
    }
    let img = image::load_from_memory(bytes).map_err(|e| format!("解码图片失败: {e}"))?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| format!("编码 PNG 失败: {e}"))?;
    Ok(out.into_inner())
}

/// 写文件列表到剪贴板（Finder 里可 ⌘V 粘贴到目录）
pub fn set_clipboard_files(paths: &[String]) -> Result<(), String> {
    let existing: Vec<String> = paths
        .iter()
        .filter(|p| std::path::Path::new(p.as_str()).exists())
        .cloned()
        .collect();
    if existing.is_empty() {
        return Err("文件已不存在，无法粘贴".into());
    }
    pb::write_files(&existing)?;
    record_self_set(hash_files(&existing));
    Ok(())
}

/// 快照字节按目标扩展名转码（png/bmp/jpg；目标与源一致则原样返回）。
///
/// Windows 版还要处理「BMP 文件头 ↔ CF_DIB」的剥离/补齐，macOS 侧剪贴板统一是
/// PNG/TIFF，落盘快照恒为真图片文件，这里只做格式转码。
pub fn transcode_image_bytes(bytes: &[u8], dest_ext: &str) -> Result<Vec<u8>, String> {
    let dest = dest_ext.trim_start_matches('.').to_ascii_lowercase();
    let src = image::guess_format(bytes).ok();
    let matches_dest = matches!(
        (src, dest.as_str()),
        (Some(image::ImageFormat::Png), "png")
            | (Some(image::ImageFormat::Bmp), "bmp")
            | (Some(image::ImageFormat::Jpeg), "jpg" | "jpeg")
            | (Some(image::ImageFormat::Gif), "gif")
            | (Some(image::ImageFormat::WebP), "webp")
    );
    if matches_dest {
        return Ok(bytes.to_vec());
    }
    let target = match dest.as_str() {
        "png" => image::ImageFormat::Png,
        "bmp" => image::ImageFormat::Bmp,
        "jpg" | "jpeg" => image::ImageFormat::Jpeg,
        other => return Err(format!("不支持的目标图片格式: {other}")),
    };
    let img = image::load_from_memory(bytes).map_err(|e| format!("解码图片失败: {e}"))?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, target)
        .map_err(|e| format!("转码图片失败: {e}"))?;
    Ok(out.into_inner())
}

// ---------------------------------------------------------------------------
// 粘贴注入（激活目标应用 + 合成 ⌘V）
// ---------------------------------------------------------------------------

/// 合成一次 ⌘V。需要「辅助功能」权限（TCC）；未授权时 CGEvent 静默丢弃事件，
/// 故调用前必须先查 [`crate::macos::accessibility_trusted`]。
fn send_cmd_v() {
    use objc2_core_graphics::{
        CGEvent, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    };
    /// kVK_ANSI_V
    const KEY_V: u16 = 9;
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        log::warn!("[剪贴板] 无法创建 CGEventSource，粘贴按键未发送");
        return;
    };
    for key_down in [true, false] {
        let Some(event) = CGEvent::new_keyboard_event(Some(&source), KEY_V, key_down) else {
            log::warn!("[剪贴板] 无法创建 ⌘V 按键事件");
            return;
        };
        CGEvent::set_flags(
            Some(&event),
            objc2_core_graphics::CGEventFlags::MaskCommand,
        );
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        // 两拍之间留一点间隔，某些应用对「同一 tick 内的按下+抬起」不敏感
        std::thread::sleep(Duration::from_millis(12));
    }
}

/// 粘贴到唤起浮层前的前台应用：
/// - 目标是本应用主窗口（前台上是我们自己）：隐藏浮层后直接派发事件给主窗 JS 插入，
///   不注入按键（WebView 的焦点时序不可靠，注入 ⌘V 常落空）；
/// - 外部应用：重新激活它 →（有辅助功能权限时）合成 ⌘V。
///
/// 关于 `clipboard_paste_method`：该配置只有 Windows 的按键组合（auto / ctrl_v /
/// ctrl_shift_v / shift_insert），没有「不自动粘贴」选项，macOS 上也无需选择——
/// 固定合成 ⌘V（未授予辅助功能权限时不发按键，退化为「已复制，请手动 ⌘V」）。
///
/// 图片/文件（content 为空）不做「派发插入」——主窗没有对应插入语义，统一走 ⌘V，
/// 由目标应用自己按剪贴板格式取用。
pub fn paste_to_previous_window(app: &AppHandle, content: &str, html: Option<&str>) {
    if let Some(win) = app.get_webview_window(CLIPBOARD_WINDOW_LABEL) {
        hide_overlay_window(&win);
    }
    let prev = app
        .state::<ClipboardState>()
        .prev_app
        .lock()
        .map(|g| g.clone())
        .unwrap_or(None);
    let Some(prev) = prev else {
        log::warn!("[剪贴板] 未记录到唤起前应用，仅写入剪贴板");
        return;
    };

    // 本应用主窗口 + 文本：直接交给前端插回原输入框；其它自有窗口（同 pid）走 ⌘V 注入
    if !content.is_empty() && prev.is_main_window {
        let payload = serde_json::json!({ "content": content, "html": html });
        if let Err(e) = app.emit_to("main", "clipboard-paste-request", payload) {
            log::warn!("[剪贴板] 向主窗口派发插入请求失败: {e}");
        }
        return;
    }

    // 外部应用：先还焦点，再注入按键
    let trusted = crate::macos::accessibility_trusted();
    std::thread::spawn(move || {
        // 每次 ObjC 调用都可能产生 autorelease 对象；线程不退出，必须每轮排空。
        objc2::rc::autoreleasepool(|_| {
            pb::activate_app(prev.pid);
            if !trusted {
                log::warn!(
                    "[剪贴板] 未授予「辅助功能」权限，已复制到剪贴板，请手动 ⌘V（目标应用：{}）",
                    prev.name
                );
                return;
            }
            // 激活是异步的：轮询前台是否真的切到目标应用再发按键（上限 600ms）。
            // 不能盲等固定 120ms——目标在其它 Space / 激活被系统拒绝时，⌘V 会打进
            // 当前前台（可能是 x-hub 自己的窗口），把剪贴板内容粘到错误的地方。
            let mut activated = false;
            for _ in 0..60 {
                std::thread::sleep(Duration::from_millis(10));
                if pb::is_frontmost(prev.pid) {
                    activated = true;
                    break;
                }
            }
            if !activated {
                log::warn!(
                    "[剪贴板] 等待「{}」激活超时（600ms），已写入剪贴板，请手动 ⌘V",
                    prev.name
                );
                return;
            }
            // 前台已切换，再留一点沉降时间让目标窗口成为 key window
            std::thread::sleep(Duration::from_millis(50));
            log::info!("[剪贴板] 向「{}」注入 ⌘V", prev.name);
            send_cmd_v();
        });
    });
}

// ---------------------------------------------------------------------------
// 浮层窗口
// ---------------------------------------------------------------------------

/// 构建剪贴板浮层窗口（visible=false；显示时机由调用方决定）
fn build_overlay_window(app: &AppHandle) -> tauri::Result<tauri::WebviewWindow> {
    let builder = tauri::WebviewWindowBuilder::new(
        app,
        CLIPBOARD_WINDOW_LABEL,
        // 轻量入口 clipboard.html（与 Windows 侧同口径：只挂 ClipboardOverlay，不加载整包 SPA）
        WebviewUrl::App("clipboard.html".into()),
    )
    .title("剪贴板历史")
    .inner_size(CLIPBOARD_WIDTH, CLIPBOARD_HEIGHT)
    .resizable(false)
    .decorations(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .visible(false)
    .background_color(tauri::window::Color(0, 0, 0, 0))
    .additional_browser_args(crate::ADDITIONAL_BROWSER_ARGS);
    // macOS 上系统阴影配透明窗会在圆角外缘留一圈灰边，面板自带 CSS 阴影即可
    let builder = builder.shadow(false);
    let win = builder.build()?;

    // 失焦即收起：macOS 没有等价的「全局鼠标钩子」（那需要辅助功能权限 + 事件 tap），
    // 而浮层是可激活窗口，点外部/切应用必然失焦 —— 用失焦收起即可得到与 Windows
    // 鼠标钩子相同的体感，且零额外权限。
    let win_for_events = win.clone();
    win.on_window_event(move |event| {
        if let tauri::WindowEvent::Focused(false) = event {
            let app = win_for_events.app_handle().clone();
            if win_for_events.is_visible().unwrap_or(false) {
                hide_overlay(&app);
            }
        }
    });
    Ok(win)
}

/// 启动时预创建浮层窗口（隐藏常驻）：唤起即为 show + 定位的快操作
pub fn init_overlay_window(app: &AppHandle) {
    if app.get_webview_window(CLIPBOARD_WINDOW_LABEL).is_some() {
        return;
    }
    match build_overlay_window(app) {
        Ok(_) => log::info!("剪贴板浮层窗口已预创建（隐藏常驻）"),
        Err(e) => log::warn!("剪贴板浮层窗口预创建失败: {e}"),
    }
}

/// 把浮层定位到光标右下角，并夹进光标所在屏的工作区（不被 Dock/菜单栏切掉）
fn anchor_to_cursor(win: &tauri::WebviewWindow) {
    let Ok(cursor) = win.cursor_position() else {
        return;
    };
    let Ok(size) = win.outer_size() else {
        return;
    };
    let (w, h) = (size.width as i32, size.height as i32);
    let mut x = cursor.x.round() as i32 + 14;
    let mut y = cursor.y.round() as i32 + 14;

    // 找光标所在的显示器工作区（多屏/副屏时不能用主屏兜底）
    let monitors = win.available_monitors().unwrap_or_default();
    let area = monitors
        .iter()
        .find(|m| {
            let p = m.position();
            let s = m.size();
            let cx = cursor.x.round() as i32;
            let cy = cursor.y.round() as i32;
            cx >= p.x && cx < p.x + s.width as i32 && cy >= p.y && cy < p.y + s.height as i32
        })
        .map(|m| {
            let wa = m.work_area();
            (
                wa.position.x,
                wa.position.y,
                wa.size.width as i32,
                wa.size.height as i32,
            )
        });
    if let Some((ax, ay, aw, ah)) = area {
        x = x.clamp(ax, (ax + aw - w).max(ax));
        y = y.clamp(ay, (ay + ah - h).max(ay));
    }
    let _ = win.set_position(tauri::Position::Physical(tauri::PhysicalPosition::new(x, y)));
}

/// 唤起 / 收起浮层（全局快捷键、命令层共用）
pub fn toggle_overlay(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(CLIPBOARD_WINDOW_LABEL) {
        if win.is_visible().unwrap_or(false) {
            log::info!("[剪贴板] toggle 时已可见，执行收起");
            hide_overlay(app);
            return;
        }
    }
    log::info!("[剪贴板] toggle 唤起");

    // 记录唤起前的前台应用（粘贴/归还焦点时用），必须在激活本应用之前取
    let mut prev = pb::frontmost_app();
    if let Some(p) = prev.as_mut() {
        // pid 相同还不够：本应用还有独立对话窗/便签窗等可输入窗口（同一个 pid）。
        // 只有主窗聚焦才走 JS 直插；其它自有窗口按外部应用处理（激活 + 合成 ⌘V）。
        p.is_main_window = p.pid == std::process::id() as i32
            && app
                .get_webview_window("main")
                .map(|w| w.is_focused().unwrap_or(false))
                .unwrap_or(false);
    }
    if let Ok(mut guard) = app.state::<ClipboardState>().prev_app.lock() {
        *guard = prev;
    }

    let Some(win) = app.get_webview_window(CLIPBOARD_WINDOW_LABEL) else {
        if let Ok(win) = build_overlay_window(app) {
            log::info!("[剪贴板] 浮层窗口已补建");
            show_ready_overlay(&win, app);
        }
        return;
    };
    show_ready_overlay(&win, app);
}

/// 显示就绪的浮层：定位到光标附近 + 应用前置 + 通知页面刷新数据
fn show_ready_overlay(win: &tauri::WebviewWindow, app: &AppHandle) {
    // 浮层又显示了：让「隐藏后 60ms 归还焦点」的线程看到代次已变而放弃（避免刚打开又被收起）
    app.state::<ClipboardState>()
        .focus_epoch
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    crate::webview_mem::on_shown(app, CLIPBOARD_WINDOW_LABEL);
    // 应用先到前台，窗口才能拿到键盘焦点（否则搜索框输入不进去）
    crate::macos::activate(app);
    anchor_to_cursor(win);
    let _ = win.show();
    let _ = win.set_focus();
    let _ = app.emit_to(CLIPBOARD_WINDOW_LABEL, "clipboard-shown", ());
}

/// 激活浮层（用户点搜索框、或需要键盘输入时调用）
pub fn activate_overlay(app: &AppHandle) {
    crate::macos::activate(app);
    if let Some(win) = app.get_webview_window(CLIPBOARD_WINDOW_LABEL) {
        let _ = win.set_focus();
    }
}

/// 仅隐藏窗口（不归还焦点、不派发事件）
fn hide_overlay_window(win: &tauri::WebviewWindow) {
    crate::webview_mem::on_hidden(win.app_handle(), win.label());
    let _ = win.hide();
    // 通知页面清空列表与图片预览：缩略图是解码后的位图，隐藏后仍占 renderer 堆
    let _ = win
        .app_handle()
        .emit_to(CLIPBOARD_WINDOW_LABEL, "clipboard-hidden", ());
}

/// 收起浮层并把焦点还给唤起前的应用
pub fn hide_overlay(app: &AppHandle) {
    let Some(win) = app.get_webview_window(CLIPBOARD_WINDOW_LABEL) else {
        return;
    };
    let was_visible = win.is_visible().unwrap_or(false);
    hide_overlay_window(&win);
    if !was_visible {
        return;
    }
    let prev = app
        .state::<ClipboardState>()
        .prev_app
        .lock()
        .map(|g| g.clone())
        .unwrap_or(None);
    // 只在「焦点还在本应用」时归还，避免把用户刚点开的其它应用又抢回旧的
    if let Some(prev) = prev {
        if prev.pid != std::process::id() as i32 {
            // 记下代次：线程醒来时若代次已变（这 60ms 里又唤起过浮层 / 又收过一次）
            // 就不归还焦点——否则会把刚重新打开的浮层抢焦点 → 触发失焦收起 → 刚开就关。
            let epoch = app
                .state::<ClipboardState>()
                .focus_epoch
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            let app_handle = app.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(60));
                if app_handle
                    .state::<ClipboardState>()
                    .focus_epoch
                    .load(std::sync::atomic::Ordering::SeqCst)
                    != epoch
                {
                    return;
                }
                // 失焦收起有两种：① 用户点了外部应用（前台已变成别人）→ 绝不能抢焦点；
                // ② 我们自己收起浮层但应用仍活跃 → frontmost 还是本进程，才归还给 prev。
                let still_ours =
                    pb::frontmost_app().map(|a| a.pid) == Some(std::process::id() as i32);
                if still_ours {
                    pb::activate_app(prev.pid);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_url_decoding_handles_escapes() {
        assert_eq!(
            pb::file_url_to_path("file:///Users/me/My%20File.png").as_deref(),
            Some("/Users/me/My File.png")
        );
        assert_eq!(
            pb::file_url_to_path("file://localhost/Users/me/a.txt").as_deref(),
            Some("/Users/me/a.txt")
        );
        assert_eq!(pb::file_url_to_path("https://example.com"), None);
    }

    #[test]
    fn png_bytes_pass_through_without_reencoding() {
        // 一个最小合法 PNG（1×1 透明）——ensure_png 必须原样返回，不重新编码
        const PNG: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, b'I', b'D', b'A', b'T', 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
        ];
        assert_eq!(ensure_png(PNG).unwrap(), PNG.to_vec());
    }

    /// 真实读写系统剪贴板（默认跳过：会动用户的剪贴板，只有显式要求时才跑）。
    /// 跑法：`cargo test --lib write_read_roundtrip_against_nspasteboard -- --ignored`
    #[test]
    #[ignore = "会改动真实剪贴板，默认不跑"]
    fn write_read_roundtrip_against_nspasteboard() {
        let previous = pb::read_text();
        let probe = format!("x-hub 剪贴板自检 {}", std::process::id());
        pb::write_text(&probe, Some("<b>x-hub</b>")).expect("写剪贴板应成功");
        let (text, html) = pb::read_text().expect("写进去的内容应当能读回来");
        assert_eq!(text, probe);
        assert!(html.is_some(), "富文本片段应当能读回来");
        // 还原用户原来的剪贴板内容
        match previous {
            Some((t, h)) => {
                let _ = pb::write_text(&t, h.as_deref());
            }
            None => {
                let board = pb::pasteboard();
                board.clearContents();
            }
        }
    }

    #[test]
    fn echo_fingerprint_expires() {
        clear_self_set_fingerprint();
        record_self_set(42);
        assert!(is_self_set(42));
        assert!(!is_self_set(43));
        clear_self_set_fingerprint();
        assert!(!is_self_set(42));
    }
}
