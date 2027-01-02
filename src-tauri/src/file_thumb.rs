//! 速达「文件」卡片的预览缩略图（issue #63）。
//!
//! 来源：Windows Shell `IShellItemImageFactory::GetImage(..., SIIGBF_THUMBNAILONLY)`
//! （`app_icon::extract_thumbnail_png`），图片给预览、视频给封面；Shell 没有缩略图的
//! 文件（txt/cfg 等）返回 None，前端回退到扩展名 / 类型图标。
//!
//! 缓存：`数据根/thumbs/<hash(target+mtime+size)>.png`，最长边 256。
//! 只有前端「卡片进入可视区」才调用（懒加载），且命令跑在 blocking 线程池，
//! 不阻塞 UI。缓存键带 mtime+size：文件改过 / 换了 target 自动重新生成。
//! thumbs 是纯缓存：不进备份、不参与迁移（丢了再生成）。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Mutex;

/// 缩略图请求的最长边像素：46px 图标在 3x DPI 下 138px，256 足够且有富余。
const THUMB_SIZE: i32 = 256;

/// 缓存文件数上限：缓存键带 mtime+size，文件频繁改动 / 删除后会留下旧 PNG（永不命中）；
/// 超上限时按最后修改时间淘汰最旧，避免数据根 `thumbs/` 无限增长。
const MAX_CACHED_THUMBS: usize = 512;

/// 清理超出上限的旧缩略图（best-effort，失败只记 debug 日志）。
fn prune_cache(dir: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("png") {
                return None;
            }
            let modified = e.metadata().ok()?.modified().ok()?;
            Some((modified, p))
        })
        .collect();
    if entries.len() <= MAX_CACHED_THUMBS {
        return;
    }
    entries.sort_by_key(|(t, _)| *t);
    let excess = entries.len() - MAX_CACHED_THUMBS;
    for (_, p) in entries.into_iter().take(excess) {
        if let Err(e) = std::fs::remove_file(&p) {
            log::debug!("[缩略图] 清理旧缓存失败 {}: {e}", p.display());
        }
    }
}

/// 缩略图生成串行锁：Shell GetImage 会拉起缩略图处理器 / 解码原图（大图内存可观），
/// 前端又是并发请求；同一时刻只允许一个，防一次性顶爆内存（clipboard_thumb 同款）。
static THUMB_LOCK: Mutex<()> = Mutex::new(());

/// 缩略图缓存目录（lib.rs 的资产协议白名单里有它，目录必须存在）。
pub fn thumbs_dir() -> PathBuf {
    crate::paths::data_root().join("thumbs")
}

/// 缓存文件名：hash(target + mtime_nanos + len) 的 16 位十六进制。
/// 文件内容变了 → mtime / len 变 → 新文件名，旧缓存自然不再命中（超上限由 prune_cache 淘汰）。
fn cache_path(target: &str) -> Option<PathBuf> {
    let meta = std::fs::metadata(target).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hasher = DefaultHasher::new();
    target.hash(&mut hasher);
    mtime.hash(&mut hasher);
    meta.len().hash(&mut hasher);
    Some(thumbs_dir().join(format!("{:016x}.png", hasher.finish())))
}

/// 确保缩略图存在并返回缓存路径。缓存命中直接返回，不触 Shell。
/// 失败 / 无缩略图 → None（调用方回退文件类型图标，不算错误）。
pub fn ensure_thumbnail(target: &str) -> Option<PathBuf> {
    let cache = cache_path(target)?;
    if cache.is_file() {
        return Some(cache);
    }
    let _guard = THUMB_LOCK.lock().ok()?;
    // 锁内复查：前一个等锁的线程可能刚生成好同一个文件
    if cache.is_file() {
        return Some(cache);
    }
    let png = crate::app_icon::extract_thumbnail_png(target, THUMB_SIZE)?;
    if png.is_empty() {
        return None;
    }
    std::fs::create_dir_all(thumbs_dir()).ok()?;
    let tmp = cache.with_extension("png.tmp");
    if std::fs::write(&tmp, png).is_err() {
        return None;
    }
    if let Err(e) = std::fs::rename(&tmp, &cache) {
        let _ = std::fs::remove_file(&tmp);
        log::debug!("[缩略图] 写入缓存失败 {}: {e}", cache.display());
        return None;
    }
    // 仅在真的产出了新缓存时顺手清一次旧文件；命中缓存直接返回（快路径不扫目录）
    prune_cache(&thumbs_dir());
    Some(cache)
}

/// 速达文件缩略图：返回本地缓存 PNG 的绝对路径（前端经 convertFileSrc 转 asset URL）。
/// 没有缩略图 → null（前端回退类型图标），不弹错误。
#[tauri::command]
pub async fn file_thumbnail(path: String) -> Option<String> {
    tauri::async_runtime::spawn_blocking(move || ensure_thumbnail(&path))
        .await
        .ok()
        .flatten()
        .map(|p| p.to_string_lossy().into_owned())
}
