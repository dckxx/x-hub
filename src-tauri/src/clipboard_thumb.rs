//! 剪贴板图片快照的列表缩略图（平台无关；Windows `clipboard.rs` 与 macOS `clipboard_mac.rs`
//! 的落盘格式不同，但缩略图只认「快照文件 → PNG 小图」，与平台无关，故单独成模块）。
//!
//! 2026-12-15 列表瘦身配套：浮层列表 `<img>` 原先经 asset 协议直读原图——截图类应用写入的
//! CF_DIB 落盘为**未压缩 .bmp**，一张 1080p 截图约 6 MB、4K 约 25 MB，首屏十几张就是上百 MB IO。
//! 缩略图 PNG 最长边 [`THUMB_MAX`]，只有几 KB～几十 KB。**只用于列表展示**：复制 / 粘贴 /
//! 导出 / 放大预览一律仍走原图路径（`image_path` 不动）。

use crate::repo::clipboard::thumb_path_of;

/// 缩略图最长边（px）：列表 `.cb-thumb` 42px 逻辑尺寸，128 覆盖到 3x DPI
const THUMB_MAX: u32 = 128;
/// 缩略图生成串行锁：4K bmp 解码后 RGBA 达 30+ MB，浮层首开一次触发几十张时并发解码会把内存顶爆
static THUMB_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 确保图片快照的缩略图存在并返回其路径（缓存命中直接返回，不解码）。
///
/// 存量快照无需迁移：首次被请求时现生成并落盘，之后命中缓存；入库时也会预生成一份。
/// 小图（最长边 ≤ [`THUMB_MAX`]）不放大，只重编码为 PNG 统一格式。
pub fn ensure_thumb(image_path: &str) -> Result<String, String> {
    let thumb = thumb_path_of(image_path).ok_or_else(|| "图片快照路径为空".to_string())?;
    if thumb_cached(&thumb) {
        return Ok(thumb.to_string_lossy().into_owned());
    }
    // 串行生成：同一路径被列表并发请求时，后到的等锁出来后直接命中缓存
    let _guard = THUMB_LOCK.lock().map_err(|_| "缩略图锁中毒".to_string())?;
    if thumb_cached(&thumb) {
        return Ok(thumb.to_string_lossy().into_owned());
    }
    let bytes = std::fs::read(image_path).map_err(|e| format!("读取图片快照失败: {}", e))?;
    let img = image::load_from_memory(&bytes).map_err(|e| format!("解码图片失败: {}", e))?;
    // 先缩放再修 alpha：normalize_bmp_alpha 要 to_rgba8() 全量转一遍，4K bmp 先修再缩会白分配
    // 30+MB；缩到 ≤128px 之后再做，内存与耗时都可忽略。alpha 全 0 的图缩放后仍全 0，兜底判定不变
    let (w, h) = (img.width(), img.height());
    let img = if w.max(h) <= THUMB_MAX {
        img
    } else {
        img.thumbnail(THUMB_MAX, THUMB_MAX)
    };
    let img = if is_bmp(&bytes) { normalize_bmp_alpha(img) } else { img };
    // 先写临时文件再 rename：写到一半中断 / 并发读到半个文件，都会被下次当缓存命中
    let tmp = std::path::PathBuf::from(format!("{}.tmp", thumb.display()));
    {
        use std::io::Write as _;
        let f = std::fs::File::create(&tmp).map_err(|e| format!("创建缩略图失败: {}", e))?;
        let mut writer = std::io::BufWriter::new(f);
        img.write_to(&mut writer, image::ImageFormat::Png)
            .map_err(|e| format!("编码缩略图失败: {}", e))?;
        // 必须显式 flush：BufWriter 在块末 drop 时的 flush 错误会被静默吞掉——磁盘满 / 写到一半
        // IO 报错时最后一段缓冲没落盘，半截 tmp 仍会被下面的 rename 成「缓存」，之后命中即破图
        writer.flush().map_err(|e| format!("写入缩略图失败: {}", e))?;
    }
    std::fs::rename(&tmp, &thumb).map_err(|e| format!("写入缩略图失败: {}", e))?;
    Ok(thumb.to_string_lossy().into_owned())
}

/// 删除快照时联动删缩略图（不存在 / 删除失败静默：缩略图只是缓存，原图才是数据）
pub fn remove_thumb(image_path: &str) {
    if let Some(t) = thumb_path_of(image_path) {
        let _ = std::fs::remove_file(t);
    }
}

fn thumb_cached(path: &std::path::Path) -> bool {
    std::fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false)
}

/// BMP 魔数判定（"BM"）：缩略图生成与导出转码共用
pub(crate) fn is_bmp(bytes: &[u8]) -> bool {
    bytes.len() > 2 && &bytes[0..2] == b"BM"
}

/// BMP 解码结果的 alpha 兜底：整图 alpha 全 0 视为不透明，有任一非 0 则是真 alpha 通道，原样保留。
/// 32bpp DIB 的 alpha 字节是 GDI 的未初始化值（通常整图为 0），不兜底会得到整张全透明的 PNG
/// （PNG 源不动，那是真透明）。缩略图生成与 `transcode_image_bytes` 导出转码共用这一份。
pub(crate) fn normalize_bmp_alpha(img: image::DynamicImage) -> image::DynamicImage {
    let mut rgba = img.to_rgba8();
    if !rgba.pixels().any(|p| p[3] != 0) {
        for p in rgba.pixels_mut() {
            p[3] = 255;
        }
    }
    image::DynamicImage::ImageRgba8(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 缩略图生成端到端：bmp 源 alpha 全 0 兜底为不透明、大图缩到最长边 128、落盘为合法 PNG、二次调用命中缓存
    #[test]
    fn ensure_thumb_generates_png_and_caches() {
        let dir = std::env::temp_dir().join(format!("xhub-thumb-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 300×100 的 32bpp BMP，纯色、alpha 全 0（模拟 GDI 未初始化）；纯色是为了缩放滤波后像素仍可精确断言
        let img = image::RgbaImage::from_pixel(300, 100, image::Rgba([7, 10, 20, 0]));
        let src = dir.join("snap_1.bmp");
        img.write_to(&mut std::io::BufWriter::new(std::fs::File::create(&src).unwrap()), image::ImageFormat::Bmp)
            .unwrap();
        let src_str = src.to_string_lossy().into_owned();

        let thumb = std::path::PathBuf::from(ensure_thumb(&src_str).unwrap());
        assert_eq!(thumb, dir.join("snap_1.thumb.png"));
        let decoded = image::open(&thumb).unwrap();
        assert_eq!(decoded.width(), 128, "最长边缩到 128");
        assert!((42..=43).contains(&decoded.height()), "保持宽高比（100×128/300，取整方式交给 image crate）: {}", decoded.height());
        let rgba = decoded.to_rgba8();
        assert!(rgba.pixels().all(|p| p[3] == 255), "alpha 全 0 的 bmp 源兜底为不透明");
        assert_eq!(rgba.get_pixel(0, 0).0[..3], [7, 10, 20], "像素颜色保留");
        // 二次调用命中缓存：把原图删掉再调，仍应直接返回（不再解码）
        std::fs::remove_file(&src).unwrap();
        assert_eq!(ensure_thumb(&src_str).unwrap(), thumb.to_string_lossy());
        // 删除联动
        remove_thumb(&src_str);
        assert!(!thumb.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 小图不放大：最长边 ≤ 128 的快照缩略图保持原尺寸
    #[test]
    fn ensure_thumb_does_not_upscale_small_images() {
        let dir = std::env::temp_dir().join(format!("xhub-thumb-small-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("tiny.png");
        image::RgbaImage::from_pixel(40, 60, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut std::io::BufWriter::new(std::fs::File::create(&src).unwrap()), image::ImageFormat::Png)
            .unwrap();
        let thumb = ensure_thumb(&src.to_string_lossy()).unwrap();
        let decoded = image::open(&thumb).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (40, 60));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_thumb_rejects_empty_path() {
        assert!(ensure_thumb("").is_err());
        assert!(ensure_thumb("   ").is_err());
    }
}
