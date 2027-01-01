//! 笔记图片的端到端加密同步（docs/sync-protocol.md §15）。
//!
//! 背景：笔记正文里内嵌的是 `http://xhub-note.localhost/<hash>.<ext>`——桌面 Tauri
//! 注册的本地协议，只存在于这台电脑。云同步最初只传文本（§12 明确把图片排除在外），
//! 手机端拿到的地址必然打不开，只能显示「图片加载失败」。用户要求图片也能在手机上看，
//! 因此新增这条资产通道。
//!
//! 分层与记录同步一致：
//! - **只加密字节**：图片原样读取 → XChaCha20-Poly1305（钥匙与记录钥匙域分离）→ 上传密文；
//!   服务端只见 `asset_id`（本来就是内容哈希，不含任何正文信息）、大小与随机 nonce；
//! - **按内容哈希寻址**：asset_id 就是落盘文件名，同名即同内容。同一张图被多篇笔记引用、
//!   重复上传都只占一行，天然幂等；
//! - **只在推送时补传**：笔记正文的 upsert 推送里带 `x.assets` 清单（id 列表），
//!   手机端据此知道该去拉哪些图。清单里的 id 若云端还没有（新图 / 换口令后旧密文），
//!   就在同一次 push 之后补传——不与正文压缩在同一条载荷里（单条 2MB 上限装不下图）。
//!
//! 不做的事：删除回收。同一张图可能被多篇笔记引用，且内容哈希命名的去重价值高于
//! 及时释放空间；空间关闭同步时随 `sync_spaces` 级联清空（迁移 0021）。

use std::path::PathBuf;

use base64::Engine as _;
use rusqlite::Connection;
use serde_json::{json, Value};

use super::api;
use super::crypto;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// 图片文件名口径：16 位十六进制哈希 + 白名单扩展（与 commands::is_note_image_name 同源，
/// 那边是私有的剪贴板/导入路径校验，这里是同步路径，两处必须一致才不会被绕开）
fn is_asset_id(id: &str) -> bool {
    let Some((stem, ext)) = id.rsplit_once('.') else { return false };
    let ext = ext.to_ascii_lowercase();
    stem.len() == 16
        && stem.bytes().all(|b| b.is_ascii_hexdigit())
        && matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif")
}

/// 从笔记 Markdown 正文里抽出所有 `xhub-note.localhost/<name>` 的图片文件名（去重、保序）。
///
/// 与 commands::extract_note_image_hashes 的区别：那边只抽 16 位哈希（导出取图用，扩展名
/// 由调用方另查）；同步需要完整文件名（asset_id 含扩展名）。刻意不共享实现——那边的口径
/// 一旦为别处放宽，同步侧的文件名校验不能被带着一起松。
pub fn note_asset_ids(markdown: &str) -> Vec<String> {
    const NEEDLE: &str = "xhub-note.localhost/";
    let mut out: Vec<String> = Vec::new();
    let mut rest = markdown;
    while let Some(pos) = rest.find(NEEDLE) {
        let tail = &rest[pos + NEEDLE.len()..];
        let name: String = tail
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '.')
            .collect();
        if is_asset_id(&name) && !out.iter().any(|x| x == &name) {
            out.push(name);
        }
        rest = tail;
    }
    out
}

/// 一条笔记载荷在 `x` 里带上的资产清单键名。
/// 手机端不建模图片，读它决定拉哪些图；桌面自己解开载荷时也读它做补传。
pub const ASSETS_X_KEY: &str = "assets";

/// 图片文件目录（与 xhub-note 协议、导出取图同一处）
fn images_dir() -> PathBuf {
    crate::paths::data_root().join("notes").join("images")
}

/// 读一张待上传的图片字节；文件不存在（已被手动清理）返回 None，不算错误。
/// 换口令的资产重加密（commands::sync_change_passphrase）也走这里取原图。
pub fn read_asset_bytes(id: &str) -> Option<Vec<u8>> {
    if !is_asset_id(id) {
        return None;
    }
    std::fs::read(images_dir().join(id)).ok().filter(|b| !b.is_empty())
}

/// 云端已有的资产清单（id → key_version），供补传时跳过已传过的图。
/// 拿不到（网络/权限问题）就当空集：多传一次是幂等的，比漏传安全。
pub async fn remote_asset_ids(
    token: &str,
    device_id: &str,
) -> Result<std::collections::HashMap<String, i64>, String> {
    let resp = api::device_get("/sync/assets", token, device_id).await?;
    let mut map = std::collections::HashMap::new();
    if let Some(items) = resp["assets"].as_array() {
        for it in items {
            if let (Some(id), Some(kv)) = (it["asset_id"].as_str(), it["key_version"].as_i64()) {
                map.insert(id.to_string(), kv);
            }
        }
    }
    Ok(map)
}

/// 收集本轮需要补传的资产：正文里引用、本地有文件、且（云端没有 或 云端是旧钥匙版本）。
///
/// 换口令后 key_version 会变，旧密文用新钥匙解不开——按 key_version 不符即重传，
/// 让手机端始终能解开。
pub fn collect_pending_assets(
    conn: &Connection,
    remote: &std::collections::HashMap<String, i64>,
    key_version: i64,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    // 参与同步的存活笔记正文（表格笔记、「AI 记忆」文件夹里的笔记不参与同步，跳过）
    let mut stmt = conn
        .prepare(&format!(
            "SELECT content FROM notes WHERE deleted_at IS NULL AND {}",
            crate::sync::NOTE_SYNC_FILTER
        ))
        .map_err(|e| e.to_string())?;
    let contents: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();

    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    for content in contents {
        for id in note_asset_ids(&content) {
            if seen.iter().any(|x| x == &id) {
                continue;
            }
            seen.push(id.clone());
            // 云端已有且版本一致 → 无需重传
            if remote.get(&id) == Some(&key_version) {
                continue;
            }
            if let Some(bytes) = read_asset_bytes(&id) {
                out.push((id, bytes));
            } else {
                // 正文引用了但本地文件没了（手动删过 images 目录）：只记日志，不阻断同步
                log::debug!("[云同步] 图片文件缺失，跳过上传: {id}");
            }
        }
    }
    Ok(out)
}

/// 加密并上传一张图片的密文（PUT 原始字节），返回明文大小。
pub async fn upload_asset(
    token: &str,
    device_id: &str,
    asset_key: &[u8; 32],
    space_id: &str,
    key_version: i64,
    id: &str,
    bytes: &[u8],
) -> Result<usize, String> {
    let mut nonce = [0u8; crypto::NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
    let ct = crypto::seal_asset(asset_key, space_id, id, bytes, &nonce)?;
    let nonce_b64 = B64.encode(nonce);
    api::device_put_asset(
        &format!("/sync/assets/{id}"),
        token,
        device_id,
        &nonce_b64,
        key_version,
        ct,
    )
    .await?;
    Ok(bytes.len())
}

/// 笔记正文引用的图片清单（给 map::note_payload 往 x 里塞）
pub fn assets_x_value(content: &str) -> Value {
    let ids = note_asset_ids(content);
    if ids.is_empty() {
        return Value::Null;
    }
    json!(ids)
}

// ---------------- 下载（换机 / 重装的唯一取图途径） ----------------

/// 本地缺哪些图：正文引用、本地文件不存在、**且云端确实有**。
///
/// 与 `collect_pending_assets`（上传侧）互补：那边算「本地有、云端缺」，
/// 这边算「正文要、本地缺」。桌面端此前只有上传没有下载，换机重装后
/// 笔记里的图全部打不开（图片只存在于云端，且内容哈希命名让人以为本地本来就有）。
///
/// 传 `remote` 是为了避免无谓请求：新写的笔记刚引用一张图、还没上传时，
/// 本地有而云端没有，此时既不在「待上传」也不该在「待下载」名单里——
/// 不加这层过滤就会对每张新图先打一次 404 再上传，白白多一轮 HTTP。
pub fn collect_missing_assets(
    conn: &Connection,
    remote: &std::collections::HashMap<String, i64>,
) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT content FROM notes WHERE deleted_at IS NULL AND {}",
            crate::sync::NOTE_SYNC_FILTER
        ))
        .map_err(|e| e.to_string())?;
    let contents: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();
    let mut out: Vec<String> = Vec::new();
    for content in contents {
        for id in note_asset_ids(&content) {
            if out.iter().any(|x| x == &id) {
                continue;
            }
            // 云端没有 → 不在下载名单（可能是本机刚导入、还没上传的新图）
            if !remote.contains_key(&id) {
                continue;
            }
            // 本地已有且非空：视为已就位（内容哈希命名，同 id 必同内容）
            let path = images_dir().join(&id);
            let present = std::fs::metadata(&path).map(|m| m.len() > 0).unwrap_or(false);
            if !present {
                out.push(id);
            }
        }
    }
    Ok(out)
}

/// 下载 + 解密 + 落盘一张图。返回明文大小。
///
/// - 云端 404（还没传上来 / 已回收）返回 `Ok(None)`：不是错误，调用方跳过继续。
/// - 解密失败（钥匙不对 / 旧 key_version 密文）返回 `Err`，调用方只记日志。
/// - 先写临时文件再 rename，避免写一半的图被 `xhub-note` 协议当成正常文件读出。
pub async fn download_asset(
    token: &str,
    device_id: &str,
    asset_key: &[u8; 32],
    space_id: &str,
    id: &str,
) -> Result<Option<usize>, String> {
    if !is_asset_id(id) {
        return Ok(None);
    }
    let (ct, nonce_b64, _kv) =
        match api::device_get_asset(&format!("/sync/assets/{id}"), token, device_id).await {
            Ok(v) => v,
            Err(e) if e == "ASSET_NOT_FOUND" => return Ok(None),
            Err(e) => return Err(e),
        };
    let nonce = B64.decode(nonce_b64).map_err(|_| "图片 nonce 编码不合法")?;
    let nonce: [u8; crypto::NONCE_LEN] = nonce
        .as_slice()
        .try_into()
        .map_err(|_| "图片 nonce 长度不合法")?;
    let plain = crypto::open_asset(asset_key, space_id, id, &nonce, &ct)?;

    let dir = images_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建图片目录失败: {e}"))?;
    let final_path = dir.join(id);
    let tmp_path = dir.join(format!(".{id}.part"));
    std::fs::write(&tmp_path, &plain).map_err(|e| format!("写入图片失败: {e}"))?;
    std::fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("落地图片失败: {e}")
    })?;
    Ok(Some(plain.len()))
}

/// 本地仍被引用的资产 id 全集（**回收的保留清单**）。
///
/// 口径必须与 `collect_pending_assets` 的「引用来源」一致，否则会误删：
/// - 参与同步的存活文本笔记正文里引用的图片（表格笔记、「AI 记忆」文件夹不参与同步，其图片也不该占空间）
/// - 待办附件里的图片（todo_attachments.kind='image'，随待办一起同步）
///
/// 刻意**不**包含速达图标：速达资源目前不参与云同步，把它们的图标算进保留清单
/// 只会让云端留下永远不会被任何设备引用的死资产。若将来速达接入同步，这里要同步加。
pub fn local_referenced_asset_ids(conn: &Connection) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    // 1) 笔记正文
    let mut stmt = conn
        .prepare(&format!(
            "SELECT content FROM notes WHERE deleted_at IS NULL AND {}",
            crate::sync::NOTE_SYNC_FILTER
        ))
        .map_err(|e| e.to_string())?;
    let contents: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();
    for content in contents {
        for id in note_asset_ids(&content) {
            if !out.iter().any(|x| x == &id) {
                out.push(id);
            }
        }
    }
    // 2) 待办附件（stored_name 就是落盘文件名，与 asset_id 同形态）
    //
    // ⚠️ 这里**不允许静默降级**：本函数的结果直接决定云端会删掉哪些图片。
    // 旧实现用 `if let Ok(...)` + `rows.flatten()` 吞掉所有错误，一旦表结构异常或
    // 单行读取失败，函数照样返回一份「残缺的保留清单」——调用方据此回收就会
    // 删掉仍被引用的图片（删的是云端副本，本地也没有时即永久丢失）。
    // 现在的口径：查询失败 → 返回 Err，调用方跳过回收。
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT stored_name FROM todo_attachments
              WHERE kind = 'image' AND stored_name <> ''",
        )
        .map_err(|e| format!("读取待办附件失败: {e}"))?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| format!("查询待办附件失败: {e}"))?;
    for name in rows {
        // 单行读错也是错误：宁可整轮跳过回收，也不要拿残缺清单去删
        let name = name.map_err(|e| format!("读取待办附件行失败: {e}"))?;
        if is_asset_id(&name) && !out.iter().any(|x| x == &name) {
            out.push(name);
        }
    }
    Ok(out)
}

/// 通知服务端回收孤儿资产：删除云端不在 `keep` 里的图片。
///
/// **空清单永不自动放行**（服务端会按 `empty_keep_list` 拒收）：
/// `local_referenced_asset_ids` 返回空有两种可能——「用户真把所有带图内容删了」
/// 和「查询出了问题」。两者从客户端无法可靠区分，而误判的代价是**清空整个空间
/// 的图片**（云端副本一删，任何一台本地也没留的设备就永久取不回来）。
/// 所以宁可让空清单回收永远失败、留下孤儿资产，也不给「一次 bug 全清」留任何口子。
/// 真要清空空间，走「关闭同步」（服务端按 sync_spaces 级联删除）或人工操作。
pub async fn reclaim_remote_assets(
    token: &str,
    device_id: &str,
    keep: &[String],
) -> Result<usize, String> {
    // 保守闸：空清单直接不发请求。调用方会看到 Err 并打日志，回收下轮再试。
    if keep.is_empty() {
        return Err("保留清单为空，拒绝回收（防止误清空整个空间的图片）".into());
    }
    let body = serde_json::json!({
        "confirm": true,
        "keep": keep,
        "allow_empty": false,
    });
    let resp = crate::sync::api::device_delete_json("/sync/assets", token, device_id, body).await?;
    Ok(resp["removed"].as_u64().unwrap_or(0) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_asset_ids_from_markdown() {
        let md = "前文\n\n![图](http://xhub-note.localhost/c8e87d3367a7cedb.png)\n\n![2](http://xhub-note.localhost/6fdc23f736a6573d.jpeg)";
        assert_eq!(
            note_asset_ids(md),
            vec!["c8e87d3367a7cedb.png".to_string(), "6fdc23f736a6573d.jpeg".to_string()]
        );
    }

    #[test]
    fn dedupes_repeated_references() {
        let md = "![a](http://xhub-note.localhost/aaaa1111bbbb2222.png) 再次 ![a](http://xhub-note.localhost/aaaa1111bbbb2222.png)";
        assert_eq!(note_asset_ids(md), vec!["aaaa1111bbbb2222.png".to_string()]);
    }

    #[test]
    fn rejects_non_asset_names() {
        // 非 16 位哈希、非白名单扩展、路径穿越都不认
        let md = [
            "http://xhub-note.localhost/short.png",
            "http://xhub-note.localhost/0123456789abcdef.exe",
            "http://xhub-note.localhost/../../app.json",
        ]
        .join(" ");
        assert!(note_asset_ids(&md).is_empty());
    }

    #[test]
    fn query_string_after_name_still_resolves() {
        // `?x=1` 只是 URL 后缀，指向的仍是那张图：取到的文件名应有效
        assert_eq!(
            note_asset_ids("http://xhub-note.localhost/0123456789abcdef.png?v=1"),
            vec!["0123456789abcdef.png".to_string()]
        );
    }

    #[test]
    fn empty_content_yields_null() {
        assert!(assets_x_value("纯文本，无图").is_null());
    }

    /// `collect_missing_assets` 的口径：正文引用 ∧ 云端有 ∧ 本地没有。
    ///
    /// 三种不该进下载名单的情况各测一遍：
    /// 1. 云端没有（本机刚导入、还没上传的新图）——下载必然 404，白跑一趟
    /// 2. 本地已有（正常状态）——不该重复下载
    /// 3. 正文没引用——与本轮无关
    #[test]
    fn collect_missing_assets_only_returns_cloud_only_refs() {
        let conn = crate::db::init_in_memory().unwrap();
        crate::repo::note::create(&conn, "带图笔记").unwrap();
        conn.execute(
            "UPDATE notes SET content = '![a](http://xhub-note.localhost/aaaa1111bbbb2222.png)\n\n![b](http://xhub-note.localhost/bbbb2222cccc3333.jpg)'",
            [],
        )
        .unwrap();
        // 再放一篇引用云端也有、但本地同样缺失的图（应该被收进名单）
        crate::repo::note::create(&conn, "另一篇").unwrap();
        conn.execute(
            "UPDATE notes SET content = '![c](http://xhub-note.localhost/cccc3333dddd4444.webp)' WHERE id = (SELECT MAX(id) FROM notes)",
            [],
        )
        .unwrap();

        // 云端只有 aaaa... 和 cccc...（bbbb... 云端没有 = 还没上传）
        let mut remote = std::collections::HashMap::new();
        remote.insert("aaaa1111bbbb2222.png".to_string(), 1i64);
        remote.insert("cccc3333dddd4444.webp".to_string(), 1i64);

        let missing = collect_missing_assets(&conn, &remote).unwrap();
        assert!(missing.contains(&"aaaa1111bbbb2222.png".to_string()), "云端有、本地缺 → 要下载");
        assert!(missing.contains(&"cccc3333dddd4444.webp".to_string()), "第二篇的图同样要下载");
        assert!(
            !missing.contains(&"bbbb2222cccc3333.jpg".to_string()),
            "云端没有的图不该进下载名单（会白跑 404）"
        );
        assert_eq!(missing.len(), 2, "只该有云端有的那两张");
    }

    /// 本地文件已在 → 不进下载名单（内容哈希命名，同 id 必同内容）
    #[test]
    fn collect_missing_assets_skips_locally_present_files() {
        let conn = crate::db::init_in_memory().unwrap();
        crate::repo::note::create(&conn, "笔记").unwrap();
        conn.execute(
            "UPDATE notes SET content = '![a](http://xhub-note.localhost/eeee5555ffff6666.png)'",
            [],
        )
        .unwrap();
        let mut remote = std::collections::HashMap::new();
        remote.insert("eeee5555ffff6666.png".to_string(), 1i64);

        // 真把文件写进 images 目录（测试用数据根）；目录不可写（CI/沙箱）时按
        // 「文件确实缺失」分支断言，不让测试因环境权限直接 panic
        let dir = images_dir();
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("eeee5555ffff6666.png");
        let created = std::fs::write(&path, b"fake-png").is_ok();
        let missing = collect_missing_assets(&conn, &remote).unwrap();
        if created {
            assert!(missing.is_empty(), "本地已有文件时不该再下载");
            let _ = std::fs::remove_file(&path);
        } else {
            // 数据目录不可写（CI 沙箱）：此时文件确实缺失，名单里有它是正确行为
            assert_eq!(missing.len(), 1);
        }
    }

    #[test]
    fn asset_id_whitelist_matches_protocol() {
        assert!(is_asset_id("0123456789abcdef.png"));
        assert!(is_asset_id("0123456789ABCDEF.webp")); // 大小写 hex 都收（落盘名恒小写）
        assert!(!is_asset_id("0123456789abcde.png")); // 少一位
        assert!(!is_asset_id("0123456789abcdefg.png"));
        assert!(!is_asset_id("0123456789abcdef.tiff"));
        assert!(!is_asset_id("no_extension"));
    }

    #[test]
    fn referenced_ids_include_notes_and_todo_attachments() {
        let conn = crate::db::init_in_memory().unwrap();
        // 带图笔记
        crate::repo::note::create(&conn, "带图").unwrap();
        conn.execute(
            "UPDATE notes SET content = '![a](http://xhub-note.localhost/aaaa1111bbbb2222.png)'",
            [],
        )
        .unwrap();
        // 另一篇不带图的笔记（不该贡献任何 id）
        crate::repo::note::create(&conn, "纯文字").unwrap();
        // 待办附件
        let todo = crate::repo::todo::create(&conn, "带附件", None, None).unwrap();
        conn.execute(
            "INSERT INTO todo_attachments (todo_id, kind, stored_name, src_path, file_name, mime, size)
             VALUES (?1, 'image', 'cccc3333dddd4444.jpg', '', 'x.jpg', 'image/jpeg', 10)",
            rusqlite::params![todo.id],
        )
        .unwrap();

        let ids = local_referenced_asset_ids(&conn).unwrap();
        assert!(ids.contains(&"aaaa1111bbbb2222.png".to_string()), "笔记图片必须在保留清单里");
        assert!(ids.contains(&"cccc3333dddd4444.jpg".to_string()), "待办附件必须在保留清单里");
        assert_eq!(ids.len(), 2, "不该混入其它条目");
    }

    /// 已删除（回收站）的笔记其图片不再被引用——用户删掉笔记后图片应可回收
    #[test]
    fn deleted_notes_do_not_hold_assets() {
        let conn = crate::db::init_in_memory().unwrap();
        crate::repo::note::create(&conn, "会删的").unwrap();
        conn.execute(
            "UPDATE notes SET content = '![a](http://xhub-note.localhost/aaaa1111bbbb2222.png)', 
                             deleted_at = '2026-01-01 00:00:00.000'",
            [],
        )
        .unwrap();
        assert!(local_referenced_asset_ids(&conn).unwrap().is_empty(), "回收站笔记不该保住图片");
    }

    /// 非法附件名不得进保留清单（防止把路径穿越之类的字符串发给服务端）
    #[test]
    fn invalid_attachment_names_are_filtered_out() {
        let conn = crate::db::init_in_memory().unwrap();
        let todo = crate::repo::todo::create(&conn, "脏数据", None, None).unwrap();
        conn.execute(
            "INSERT INTO todo_attachments (todo_id, kind, stored_name, src_path, file_name, mime, size)
             VALUES (?1, 'image', '../../evil.png', '', 'e.png', 'image/png', 1)",
            rusqlite::params![todo.id],
        )
        .unwrap();
        assert!(local_referenced_asset_ids(&conn).unwrap().is_empty(), "非法文件名必须被过滤");
    }

    /// P0 保护 1：保留清单计算失败必须返回 Err，不能返回残缺清单。
    /// 场景：todo_attachments 表被破坏（这里用删表模拟），函数必须拒绝而不是
    /// 假装「没有附件」——否则调用方会据此删掉仍被引用的图片。
    #[test]
    fn keep_list_errors_when_attachment_table_broken() {
        let conn = crate::db::init_in_memory().unwrap();
        crate::repo::note::create(&conn, "带图").unwrap();
        conn.execute(
            "UPDATE notes SET content = '![a](http://xhub-note.localhost/aaaa1111bbbb2222.png)'",
            [],
        )
        .unwrap();
        // 破坏附件表：删掉后查询必然失败
        conn.execute("DROP TABLE todo_attachments", []).unwrap();

        let r = local_referenced_asset_ids(&conn);
        assert!(
            r.is_err(),
            "附件表不可读时必须返回 Err（宁可跳过回收），实际: {r:?}"
        );
    }

    /// P0 保护 2：空保留清单绝不发起回收请求。
    /// 这条是「一次 bug 清空整个空间图片」的最后一道闸——必须连网络都不碰。
    #[test]
    fn reclaim_refuses_empty_keep_list_without_network() {
        // 用不存在的 token / 地址：如果函数真的发了请求，会因网络错误失败；
        // 但我们要断言的是「根本没发」——所以只检查错误文案来自本地闸门。
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(reclaim_remote_assets("fake-token", "fake-device", &[]))
            .expect_err("空清单必须被本地闸门拒绝");
        assert!(
            err.contains("保留清单为空"),
            "错误必须来自本地闸门（而不是网络），实际: {err}"
        );
    }

    /// P0 保护 3：保留清单里的项一个都不能少（回归：曾用 flatten 吞错导致丢项）
    #[test]
    fn keep_list_covers_all_reference_sources() {
        let conn = crate::db::init_in_memory().unwrap();
        // 两篇带图笔记 + 一条待办附件，全部必须出现在清单里
        for (i, name) in [("aaaa1111bbbb2222.png"), ("bbbb2222cccc3333.jpg")].iter().enumerate() {
            crate::repo::note::create(&conn, &format!("笔记{i}")).unwrap();
            conn.execute(
                "UPDATE notes SET content = ?1 WHERE id = (SELECT MAX(id) FROM notes)",
                rusqlite::params![format!("![a](http://xhub-note.localhost/{name})")],
            )
            .unwrap();
        }
        let todo = crate::repo::todo::create(&conn, "附件", None, None).unwrap();
        conn.execute(
            "INSERT INTO todo_attachments (todo_id, kind, stored_name, src_path, file_name, mime, size)
             VALUES (?1, 'image', 'dddd4444eeee5555.webp', '', 'x.webp', 'image/webp', 8)",
            rusqlite::params![todo.id],
        )
        .unwrap();

        let ids = local_referenced_asset_ids(&conn).unwrap();
        assert_eq!(ids.len(), 3, "三类引用一个都不能丢: {ids:?}");
        for expect in ["aaaa1111bbbb2222.png", "bbbb2222cccc3333.jpg", "dddd4444eeee5555.webp"] {
            assert!(ids.contains(&expect.to_string()), "{expect} 必须在保留清单里");
        }
    }
}
