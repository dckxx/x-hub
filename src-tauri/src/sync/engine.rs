//! 同步引擎：拉-合-推的 DB 编排（docs/sync-protocol.md §6）。
//!
//! 锁纪律：所有函数都是**同步**的 DB 操作，HTTP 由 commands 层在锁外穿插——
//! 绝不跨 await 持 DbState 锁（与 agent 工具的短连接纪律一致）。
//!
//! LWW 口径：本端时间戳 = `sync_updated_at`（NULL 时回退解析 updated_at 文本），
//! 同戳再比协议级 `schema_rev`（每行已见 rev 持久化在 `sync_schema_rev`，缺省 1）。
//! 远端更新 / 同戳 rev 更高 → guard 下走 map::apply_*；本地更新 / 同戳 rev 更高 →
//! 重新标脏等下轮推（计 local_newer）；两者都相同 → 已收敛跳过。

use base64::Engine as _;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use super::crypto::{open_record, seal_record};
use super::repo::{self, OutboxEntry};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// meta 键：拉取游标 / 空间绑定 / 初始全量推送标记
pub const META_PULL_SEQ: &str = "pull_seq";
pub const META_SPACE: &str = "space_id";
pub const META_DEVICE: &str = "device_id";
pub const META_KEY_VERSION: &str = "key_version";
pub const META_INITIAL_PUSHED: &str = "initial_pushed";
/// meta 键：本机最后一次**成功全量重推**时的 schema 版本（见 [`SCHEMA_REV`]）。
/// 缺失 = v1：下一次 `sync_now` 在 pull 之后触发一次全量重推（[`repush_if_schema_stale`]）。
pub const META_PAYLOAD_SCHEMA_VERSION: &str = "payload_schema_version";
/// 当前协议 schema 版本（三端统一契约：push item 顶层 `schema_rev`、`/sync/changes` 每条
/// 带同名字段，缺省按 1）——**给任何 `map::*_payload` 加新键时必须 bump**，否则老库
/// 不会重推、对端永远看不到新键。
/// - v1：2026-12-21 之前上云的载荷（不带 rev、meta 键缺失亦视为 v1）——可能缺 tags /
///   folder / quadrant / description 等后来才加进载荷的键；
/// - v2：2026-12-21 起的载荷构造（速记 folder 全键、待办/速记 tags 全键进载荷）。
/// 本端构造的一切载荷 `v` 都等于它，信封 `schema_rev` 同值；对端校验两者必须相等。
pub const SCHEMA_REV: i64 = 2;

/// 单批推送的条数 / 字节预算：服务端上限是 200 条、2MB（协议 §7.3），这里各留一半。
/// **两个都必须遵守**——只限条数时，100 条大笔记仍会超 2MB 被整批 413 退回，
/// 而退回后队列头不变，下次重试还是同一批，同步就此卡死。
pub const PUSH_BATCH_ITEMS: usize = 100;
pub const PUSH_BATCH_BYTES: usize = 1024 * 1024;
/// 批间等待：服务端每空间 2s 一次的推送频率窗口（协议 §7.3），多留 200ms 抖动余量
pub const PUSH_MIN_INTERVAL_MS: u64 = 2_200;
/// 服务端单条记录的密文上限（字节）= SYNC_MAX_RECORD_BYTES 默认 2MiB（协议 §7.3）。
/// 客户端按此默认值做**本地预检**：超限条目不再发送、直接清 outbox（与服务端按条
/// rejected 同语义——这条数据重试永远不会成功），避免它堵住队列头把同步卡死。
/// 上限是**运行时自适应**的：部署的服务端可能比默认值旧/小（实测旧版 256KB 且整批
/// 413），push 收到整批 `RECORD_TOO_LARGE` 时 commands 层调 shrink_record_limit
/// 收紧阈值，重建批次后超限条目直接走本地预检，不再反复撞 413。
pub const MAX_RECORD_CT_BYTES: usize = 2 * 1024 * 1024;
/// 预检阈值的运行时值（初始 = 服务端默认上限；收到整批 TOO_LARGE 时向下收紧）
static RECORD_LIMIT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(MAX_RECORD_CT_BYTES);

/// 当前生效的单条密文预检阈值
pub fn record_limit() -> usize {
    RECORD_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

/// 收紧单条预检阈值（push 收到整批 TOO_LARGE 时调用）。下限 64KB 防误伤：
/// 即使异常响应也不该把预检收到正常数据都发不出去的程度。
pub fn shrink_record_limit(below: usize) {
    let v = below.max(64 * 1024);
    RECORD_LIMIT.store(v, std::sync::atomic::Ordering::Relaxed);
}

// ---------------- 状态 ----------------

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub space_id: Option<String>,
    pub device_id: Option<String>,
    pub key_ready: bool,
    pub pull_seq: i64,
    pub pending: i64,
    pub key_version: i64,
}

pub fn status(conn: &Connection) -> Status {
    // 空串一律当未设置：sync_disable 早期写过空串，若按 is_some() 判，关闭后仍显示「已开启」，
    // 而 SyncPanel 只在 !paired 时才渲染口令入口 → 用户再也开不回来
    let meta = |k: &str| repo::meta_get(conn, k).ok().flatten().filter(|v| !v.trim().is_empty());
    let space_id = meta(META_SPACE);
    let device_id = meta(META_DEVICE);
    let key_ready = super::crypto::load_record_key().is_some();
    let pull_seq: i64 = meta(META_PULL_SEQ).and_then(|v| v.parse().ok()).unwrap_or(0);
    let pending: i64 = conn
        .query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0))
        .unwrap_or(0);
    let key_version: i64 = meta(META_KEY_VERSION).and_then(|v| v.parse().ok()).unwrap_or(1);
    Status { space_id, device_id, key_ready, pull_seq, pending, key_version }
}

// ---------------- 本端时间戳 ----------------

/// 行的 LWW 时间戳：sync_updated_at 优先，NULL 回退解析 updated_at 文本，再回退当前时间
pub fn row_sync_ms(conn: &Connection, entity: &str, rowid: i64) -> i64 {
    let Some(table) = super::table_of(entity) else {
        // 未知实体：返回当前时间让 LWW 判定为「相等」，不会把数据写错表
        log::warn!("[云同步] row_sync_ms 收到未知实体: {entity}");
        return now_ms();
    };
    let sql = format!("SELECT sync_updated_at, updated_at FROM {table} WHERE id = ?1");
    let row: Option<(Option<i64>, String)> = conn
        .query_row(&sql, params![rowid], |r| Ok((r.get(0)?, r.get(1)?)))
        .ok();
    match row {
        Some((Some(ms), _)) => ms,
        Some((None, text)) => crate::db::parse_local_ts_ms(&text).unwrap_or_else(|| now_ms()),
        None => now_ms(),
    }
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn uid_of_row(conn: &Connection, entity: &str, rowid: i64) -> Option<String> {
    repo::uid_of(conn, entity, rowid).ok().flatten()
}

// ---------------- 初始全量推送 ----------------

/// 首次同步（云端为空）时把全部本地行标脏——"本地优先"的落云动作。
/// 只做一次（meta 标记）；此后增量全部交给触发器。
///
/// ⚠️ 必须按 `row_filter_of` 过滤：`bookmark` 实体映射到 resources 表，但表里还装着
/// app/file；`note` 实体映射到 notes 表，但 kind='sheet' 不参与同步。
/// 不过滤的后果（2026-12-06 实测）：首推把 app/file 也标脏 → 构建载荷时
/// `load_bookmark` 带 `AND kind='web'` 查不到 → `ok_or("bookmark 行消失")?` 直接
/// 打断整批 → **第一次开同步一条都推不上去**，还报一句无从排查的错。
pub fn mark_all_dirty_if_first_push(conn: &Connection) -> rusqlite::Result<usize> {
    if repo::meta_get(conn, META_INITIAL_PUSHED)?.is_some() {
        return Ok(0);
    }
    let mut total = 0;
    for entity in super::ENTITIES {
        let Some(table) = super::table_of(entity) else { continue };
        let where_clause = super::row_filter_of(entity)
            .map(|f| format!(" WHERE {f}"))
            .unwrap_or_default();
        let ids: Vec<i64> = {
            let mut stmt = conn.prepare(&format!("SELECT id FROM {table}{where_clause} ORDER BY id"))?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<Vec<i64>>>()?
        };
        for id in ids {
            conn.execute(
                "INSERT INTO sync_outbox (entity, rowid_ref, op, uid) VALUES (?1, ?2, 'upsert', NULL)
                 ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert'",
                params![entity, id],
            )?;
            total += 1;
        }
    }
    repo::meta_set(conn, META_INITIAL_PUSHED, "1")?;
    // 首推上去的就是当前 schema 的载荷，不需要再触发一次重推
    repo::meta_set(conn, META_PAYLOAD_SCHEMA_VERSION, &SCHEMA_REV.to_string())?;
    Ok(total)
}

/// 行级已见 `schema_rev` 的读：`sync_schema_rev` 侧表里没有记录 = 缺省 1
/// （老客户端不带 rev 的记录 / 从未同步过的行）。
pub fn row_schema_rev(conn: &Connection, entity: &str, uid: &str) -> rusqlite::Result<i64> {
    let rev: Option<i64> = conn
        .query_row("SELECT rev FROM sync_schema_rev WHERE entity = ?1 AND uid = ?2", params![entity, uid], |r| r.get(0))
        .ok();
    Ok(rev.unwrap_or(1).max(1))
}

/// 行级已见 `schema_rev` 的写（upsert）：apply 成功后记远端 rev，推送成功（ok/equal）后
/// 记本端推上去的 rev。
pub fn set_row_schema_rev(conn: &Connection, entity: &str, uid: &str, rev: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO sync_schema_rev (entity, uid, rev) VALUES (?1, ?2, ?3)
         ON CONFLICT(entity, uid) DO UPDATE SET rev = excluded.rev",
        params![entity, uid, rev.max(1)],
    )?;
    Ok(())
}

/// 删除/墓碑后清掉行级 rev：行已不存在，这条记录不再有用（本地缺失 → 远端记录直接应用，
/// 不靠 rev 裁决），留着只会让侧表随删除无限增长。
pub fn clear_row_schema_rev(conn: &Connection, entity: &str, uid: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM sync_schema_rev WHERE entity = ?1 AND uid = ?2", params![entity, uid])?;
    Ok(())
}

/// schema 版本落后时，把**全部可同步行**重新标脏，让下一轮 push 用当前载荷构造重新
/// 上传一遍——给云端存量密文补上后来才加进载荷的键（tags / folder 等），小程序等对端
/// 才看得到。
///
/// 触发条件（二者任一）：
/// - meta `payload_schema_version` 缺失或 < [`SCHEMA_REV`]（从未做过当前版本的全量重推）；
/// - meta 已是当前版本，但仍有行的行级 rev < [`SCHEMA_REV`]——上一版「原戳 +1ms」桥接
///   跑过的库会落在这里：meta 写过了、行级 rev 却仍是缺省 1，兜底再推一遍把它们抬上来。
///
/// 返回 `None` = 已是当前、什么都没做；`Some(n)` = 落后，本次标脏 n 行。
///
/// **只入 outbox，不碰时间戳**：`sync_updated_at` 与墓碑原样保留，信封 `schema_rev` 以
/// [`SCHEMA_REV`] 推上去，服务端同戳比 rev 必然接受（云端存量 rev ≤ 1）。手机若已编辑
/// （戳更大）服务端判 stale、不覆盖，本地下一轮 pull 吸收后按「手机戳 + 1」再推。
/// 这是协议级的版本语义，不再是改时间戳的临时桥接。
///
/// 必须在 pull **之后**调：先把手机的新编辑拉下来 apply，再按当前本地内容重推，
/// 补的 tags 才不是旧值。
///
/// 已在 outbox 里的行不重复标（outbox 同键 upsert 本就幂等，跳过只为少一条 SQL）。
///
/// **不写版本号**：由 `sync_now` 在 push 全部成功且 outbox 空后才写（中断 / stale 时版本号
/// 不动，下次同步自动续推；已推成功又被重推一次只是多传一遍相同内容，无害）。
pub fn repush_if_schema_stale(conn: &Connection) -> rusqlite::Result<Option<usize>> {
    let meta_stale = payload_schema_version(conn)? < SCHEMA_REV;
    let mut total = 0;
    for entity in super::ENTITIES {
        let Some(table) = super::table_of(entity) else { continue };
        let where_clause = super::row_filter_of(entity)
            .map(|f| format!(" WHERE {f} AND"))
            .unwrap_or_else(|| " WHERE".to_string());
        // meta 落后 → 全部可同步行；meta 已当前 → 只挑行级 rev 仍落后的行
        let ids: Vec<i64> = {
            let mut stmt = conn.prepare(&format!(
                "SELECT id FROM {table}{where_clause} NOT EXISTS (
                     SELECT 1 FROM sync_outbox o WHERE o.entity = ?1 AND o.rowid_ref = {table}.id
                 ) AND (?2 = 1 OR COALESCE((
                     SELECT r.rev FROM sync_schema_rev r WHERE r.entity = ?1 AND r.uid = {table}.sync_uid
                 ), 1) < ?3) ORDER BY id"
            ))?;
            let rows = stmt.query_map(params![entity, meta_stale as i64, SCHEMA_REV], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<Vec<i64>>>()?
        };
        for id in ids {
            conn.execute(
                "INSERT INTO sync_outbox (entity, rowid_ref, op, uid) VALUES (?1, ?2, 'upsert', NULL)
                 ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert'",
                params![entity, id],
            )?;
            total += 1;
        }
    }
    if total == 0 && !meta_stale {
        return Ok(None);
    }
    Ok(Some(total))
}

/// 本机记录的 schema 版本（meta 缺失 / 不可解析 = v1）
pub fn payload_schema_version(conn: &Connection) -> rusqlite::Result<i64> {
    Ok(repo::meta_get(conn, META_PAYLOAD_SCHEMA_VERSION)?
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(1))
}

/// 重建云端（删旧空间 → 建新空间）之前的本地重置：清空 outbox 与墓碑、删掉「首推已标脏」
/// 标记，再把当前全部可同步行重新标脏，让首推把本机数据整份推上空白的云端。
///
/// 墓碑必须清：它们记的是「在**旧**空间里删掉的 uid」，新空间里根本没有这些记录，
/// 推上去只是多余上传；旧空间的删除历史对新空间没有任何意义。
/// `sync_uid` 列**保留**：ULID 与空间无关，沿用即可。
pub fn reset_for_full_repush(conn: &Connection) -> rusqlite::Result<usize> {
    conn.execute("DELETE FROM sync_outbox", [])?;
    conn.execute("DELETE FROM sync_tombstones", [])?;
    repo::meta_del(conn, META_INITIAL_PUSHED)?;
    mark_all_dirty_if_first_push(conn)
}

// ---------------- 推送批次构建 ----------------

/// 推送批次：`items` 与 `consumed` **逐条对齐**（下标必须一一对应，调用方按 results
/// 下标回查 outbox 行）；`skipped` 是"无需上云、直接清掉"的条目（从未拿到 uid 就删掉的行）。
#[derive(Debug, Default)]
pub struct PushBatch {
    pub items: Vec<Value>,
    pub consumed: Vec<OutboxEntry>,
    pub skipped: Vec<OutboxEntry>,
    /// 本地预检出的超限条目（密文 > MAX_RECORD_CT_BYTES）：调用方清 outbox、
    /// 计入 rejected 上报到界面；明细日志在 build_push_items 内已打。
    pub oversize: Vec<OutboxEntry>,
}

/// outbox → 加密后的推送条目。delete 条目从 outbox.uid + 墓碑表取证。
/// **先推后清**：只有服务端确认才对 `consumed` 做 clear_consumed。
///
/// ⚠️ items 与 consumed 必须严格等长：旧实现跳过条目时只跳过 item、仍返回全量 entries，
/// 调用方按 results 下标取 entries 会**整体错位 → 清掉本该推送的另外一行**（本地改动
/// 从此不再上云，而被跳过的条目永久滞留在 outbox）。
///
/// `max_bytes` 是单批密文总字节预算（按 base64 长度估算）：服务端对批总量有硬上限，
/// 超了一次 413 整批退回，而 100 条大笔记能轻松超过 2MB。**单条超过预算时照常带上**
/// ——它必须被单独送一次，否则永远轮不到（也让服务端有机会按条 rejected）。
pub fn build_push_items(
    conn: &Connection,
    record_key: &[u8; 32],
    limit: usize,
    max_bytes: usize,
) -> Result<PushBatch, String> {
    // 推送前置：给还没有 uid 的行惰性发 ULID（SQLite 触发器造不出 ULID）
    repo::ensure_uids(conn).map_err(|e| e.to_string())?;
    let entries = repo::outbox_list(conn, limit as i64).map_err(|e| e.to_string())?;
    let mut batch = PushBatch::default();
    let mut bytes = 0usize;
    for mut e in entries {
        // 「AI 记忆」文件夹里的笔记不参与云同步（2027-01-01）：
        // - outbox 里残留的 upsert 若行现在落在 AI 记忆子树内：曾同步过（有行级 rev 或墓碑）→
        //   转成 delete 清掉云端副本；从未同步过的直接跳过（清 outbox）。
        // - 行从 AI 记忆移出后重新进入同步范围（存在墓碑）：清墓碑并把 sync_updated_at 提到
        //   墓碑之后，保证 LWW 能覆盖云端墓碑（否则旧戳会被服务端 stale 拒掉、永远推不上去）。
        if e.entity == "note" && e.op == "upsert" {
            if let Some(n) = load_note(conn, e.rowid) {
                if super::map::note_is_memory(conn, n.folder_id) {
                    let row_uid = uid_of_row(conn, "note", e.rowid);
                    let ever: bool = row_uid.as_deref().is_some_and(|u| {
                        repo::tombstone_get(conn, "note", u).ok().flatten().is_some()
                            || conn
                                .query_row(
                                    "SELECT 1 FROM sync_schema_rev WHERE entity = 'note' AND uid = ?1",
                                    params![u],
                                    |_| Ok(()),
                                )
                                .is_ok()
                    });
                    if let (true, Some(uid)) = (ever, row_uid) {
                        let ts = repo::tombstone_get(conn, "note", &uid).ok().flatten().unwrap_or_else(now_ms);
                        e.op = "delete".into();
                        e.uid = Some(uid.clone());
                        let _ = repo::tombstone_add(conn, "note", &uid, ts);
                        let _ = conn.execute("DELETE FROM sync_schema_rev WHERE entity = 'note' AND uid = ?1", params![uid]);
                    } else {
                        batch.skipped.push(e);
                        continue;
                    }
                } else if let Some(uid) = uid_of_row(conn, "note", e.rowid) {
                    if let Some(ts) = repo::tombstone_get(conn, "note", &uid).ok().flatten() {
                        let _ = conn.execute("DELETE FROM sync_tombstones WHERE entity = 'note' AND uid = ?1", params![uid]);
                        let bumped = now_ms().max(ts + 1);
                        let _ = conn.execute(
                            "UPDATE notes SET sync_updated_at = MAX(COALESCE(sync_updated_at, 0), ?1) WHERE id = ?2",
                            params![bumped, e.rowid],
                        );
                    }
                }
            }
        }
        let uid = match (e.op.as_str(), e.uid.as_deref()) {
            ("delete", Some(uid)) => uid.to_string(),
            ("delete", None) => {
                // 行在拿到 uid 前就删了 = 从未上云，没有可推送的内容，直接清
                batch.skipped.push(e);
                continue;
            }
            _ => match uid_of_row(conn, &e.entity, e.rowid) {
                Some(uid) => uid,
                None => {
                    batch.skipped.push(e);
                    continue;
                }
            },
        };
        // 触发器 / 首推 / 重推写进 outbox 的 upsert 条目 uid 是 NULL（业务行本身已有
        // sync_uid，ensure_uids 只回填「业务行也没有 uid」的新行）。把实际推送用的 uid
        // 回写到条目上：sync_now 的 rev_acks 按 entry.uid 记行级 schema_rev，缺了它
        // → rev 永远停在 1 → 下一轮 repush_if_schema_stale 的 rev 兜底又把这些行全部
        // 重新标脏，变成每轮同步全量重推。
        e.uid = Some(uid.clone());
        let env_updated_at = match e.op.as_str() {
            "delete" => repo::tombstone_get(conn, &e.entity, &uid).ok().flatten().unwrap_or_else(now_ms),
            _ => row_sync_ms(conn, &e.entity, e.rowid),
        };
        let deleted_at = if e.op == "delete" { Some(env_updated_at) } else { None };
        // 载荷：upsert 用业务行；delete 用最小占位（服务端不读内容，但解密需要合法密文）。
        // ⚠️ 占位载荷**必须带 updated_at + deleted_at**：接收侧 apply_todo/apply_note 第一句
        // 就要 `fields.updated_at`，缺了它远端删除 100% 失败（表现为「删了又复活」）
        let payload_json = if e.op == "delete" {
            json!({
                "v": SCHEMA_REV,
                "kind": e.entity,
                "uid": uid,
                "fields": { "updated_at": env_updated_at, "deleted_at": env_updated_at },
                "x": {},
            })
            .to_string()
        } else {
            // 按实体显式分发：新增实体忘了在这里加分支时，会走到 None 分支被跳过并告警，
            // 而不是被当成 note 塞进笔记表（历史 bug 的复现路径）。
            //
            // ⚠️ 行取不到时一律进 `skipped`（清掉 outbox），**绝不 `?` 打断整批**：
            // outbox 是触发器/首推写进来的，里面混进一行查不到的表行（app/file 被误标脏、
            // 表格笔记、或用户在标脏与推送之间删掉了这行）是完全可能的。一行坏数据
            // 打断整批的后果是这台设备的同步永久卡死（队列头不变，每轮重试同一批）——
            // 与 commands 层「rejected 必须丢弃、只有 stale 才重试」是同一条口径。
            let payload = match e.entity.as_str() {
                "todo" => load_todo(conn, e.rowid).map(|t| super::map::todo_payload(conn, &t)),
                "note" => load_note(conn, e.rowid).map(|n| super::map::note_payload(conn, &n)),
                "prompt" => load_prompt(conn, e.rowid).map(|p| super::map::prompt_payload(conn, &p)),
                "bookmark" => load_bookmark(conn, e.rowid).map(|r| super::map::bookmark_payload(conn, &r)),
                other => {
                    log::warn!("[云同步] 未知实体 {} 无法构建载荷，已跳过", other);
                    batch.skipped.push(e);
                    continue;
                }
            };
            let Some(payload) = payload else {
                log::warn!(
                    "[云同步] {} 行 id={} 取不到（可能不属于同步范围或已被删除），跳过该条",
                    e.entity,
                    e.rowid
                );
                batch.skipped.push(e);
                continue;
            };
            payload
        };
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
        let ct = seal_record(record_key, &e.entity, &uid, env_updated_at, &payload_json, &nonce)?;
        // 单条密文超过服务端上限（运行时阈值，初始 2MiB、整批 413 后自适应收紧）：
        // 本地直接跳过并清 outbox。这条数据重试永远不会成功（服务端按条 rejected /
        // 旧版整批 413 都一样），留着它只会堵住队列头把整台设备的同步卡死
        // （2026-11 实测）。日志带实体 / uid / 标题 / 密文与明文大小 / 上限，
        // 排查时不用再猜是哪条、有多大。
        let limit = record_limit();
        if e.op != "delete" && ct.len() > limit {
            let title = row_title(conn, &e.entity, e.rowid);
            log::warn!(
                "[云同步] 单条超限不上云: {} uid={} 「{}」 密文 {} B / 明文约 {} B（上限 {} B）——该条已跳过，可拆分内容后重试",
                e.entity,
                uid,
                title,
                ct.len(),
                payload_json.len(),
                limit
            );
            batch.oversize.push(e);
            continue;
        }
        let ct_b64 = B64.encode(ct);
        // 字节预算：本批已非空且再加这条会超 → 停在这里，剩下的留到下一批。
        // 批内第一条永远放行（单条超预算也必须能送出去，见函数头注释）。
        let item_bytes = ct_b64.len() + 64;
        if !batch.items.is_empty() && bytes + item_bytes > max_bytes {
            break;
        }
        bytes += item_bytes;
        batch.items.push(json!({
            "entity": e.entity,
            "uid": uid,
            "updated_at": env_updated_at,
            "deleted_at": deleted_at,
            // 协议级 schema 版本：服务端同戳比 rev；delete 也带，接收侧按它校验载荷 `v`
            "schema_rev": SCHEMA_REV,
            "key_version": key_version_of(conn),
            "nonce": B64.encode(nonce),
            "payload_ct": ct_b64,
        }));
        batch.consumed.push(e);
    }
    Ok(batch)
}


/// 服务端确认的条目清 outbox；stale 保留（引擎随后重拉收敛）。
/// ⚠️ 不记行级 rev：rejected / oversize / skipped 也走这里清队列，它们并没推成功。
/// 推送成功（ok/equal）的 rev 由调用方按服务端回的 rev 显式写（见 `sync_now`）。
pub fn clear_consumed(conn: &Connection, consumed: &[OutboxEntry]) -> rusqlite::Result<()> {
    for e in consumed {
        repo::outbox_clear(conn, &e.entity, e.rowid)?;
    }
    Ok(())
}

/// 行标题（日志可读性）：notes / todos 都有 title 列；查失败返回空串
fn row_title(conn: &Connection, entity: &str, rowid: i64) -> String {
    let Some(table) = super::table_of(entity) else { return String::new() };
    conn.query_row(
        &format!("SELECT title FROM {table} WHERE id = ?1"),
        params![rowid],
        |r| r.get::<_, String>(0),
    )
    .unwrap_or_default()
}

fn key_version_of(conn: &Connection) -> i64 {
    repo::meta_get(conn, META_KEY_VERSION).ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(1)
}

// ---------------- 远端变更应用 ----------------

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyStats {
    pub applied: usize,
    pub local_newer: usize,
    pub tombstoned: usize,
    /// 远端载荷落在「AI 记忆」子树 / 保护本地记忆笔记而被忽略的条数（不落库、不重试）
    pub ignored: usize,
    pub deferred: usize,
    pub failed: usize,
    /// 其中「当前 key_version 的行解不开」的条数。只有这类失败值得让上层停住游标：
    /// 旧 key_version 的行是换口令后的历史密文，本来就解不开，跳过即可。
    pub failed_current: usize,
}

/// 远端 changes 页 → 本地。deferred 的 uid 由调用方在父行落库后重试。
pub fn apply_remote_changes(
    conn: &Connection,
    record_key: &[u8; 32],
    changes: &[Value],
    local_key_version: i64,
) -> Result<(ApplyStats, Vec<String>), String> {
    let mut stats = ApplyStats::default();
    let mut deferred = Vec::new();
    for change in changes {
        let entity = change["entity"].as_str().unwrap_or_default().to_string();
        let uid = change["uid"].as_str().unwrap_or_default().to_string();
        // 缺 key_version 字段时按「当前版本」处理：保守猜测（当成历史版本会被静默丢弃，
        // 当成当前版本最多是多重试一轮）
        let is_cur_key = change["key_version"].as_i64().unwrap_or(local_key_version) == local_key_version;
        if entity.is_empty() || uid.is_empty() {
            count_failed(&mut stats, is_cur_key);
            continue;
        }
        let remote_ms = change["updated_at"].as_i64().unwrap_or(0);
        // 信封 rev：老客户端 / 老服务端不带 → 缺省 1。非正数一律按 1
        let remote_rev = change["schema_rev"].as_i64().unwrap_or(1).max(1);
        let local_ms = local_ms_by_uid(conn, &entity, &uid);

        match local_ms {
            Some(local) if local > remote_ms => {
                // 本地较新：重新标脏，等下轮推回去（LWW 由服务端最终裁决）
                mark_dirty_by_uid(conn, &entity, &uid).map_err(|e| e.to_string())?;
                stats.local_newer += 1;
                continue;
            }
            Some(local) if local == remote_ms => {
                // 时间戳相等 → 比协议级 schema_rev（不需要解密）：
                // - 远端 rev 更高：远端是新 schema 的载荷，落到下方正常应用路径；
                // - 本地 rev 更高：本地是新 schema、远端是老版本，保留本地并标脏推回；
                // - 相同：本地不脏 = 已收敛（多半是本端刚推上去的回声），跳过；
                //         本地还脏 = 服务端已定胜负（同戳同 rev 先到者胜），放弃本地、应用远端
                //         （协议 §6.3；否则本地内容推上去只会得到 equal，永远分叉）。
                // 比不了 rev 的年代（两端都没有 rev）在此按「相同」处理——与老行为一致。
                let local_rev = row_schema_rev(conn, &entity, &uid).map_err(|e| e.to_string())?;
                if remote_rev < local_rev {
                    mark_dirty_by_uid(conn, &entity, &uid).map_err(|e| e.to_string())?;
                    stats.local_newer += 1;
                    continue;
                }
                if remote_rev == local_rev && !is_row_dirty(conn, &entity, &uid) {
                    continue;
                }
            }
            _ => {}
        }

        // 远端较新 / 本地缺失 / 同戳 rev 更高：解密 → guard 下应用
        let kv = change["key_version"].as_i64().unwrap_or(local_key_version);
        let nonce = match change["nonce"].as_str().map(|s| B64.decode(s)) {
            Some(Ok(v)) if v.len() == 24 => v,
            _ => {
                log::warn!("[云同步] 远端记录 nonce 非法: entity={entity} uid={uid} updated_at={remote_ms} kv={kv}");
                count_failed(&mut stats, is_cur_key);
                continue;
            }
        };
        let ct = match change["payload_ct"].as_str().map(|s| B64.decode(s)) {
            Some(Ok(v)) => v,
            _ => {
                log::warn!("[云同步] 远端记录 payload_ct 非法: entity={entity} uid={uid} updated_at={remote_ms} kv={kv}");
                count_failed(&mut stats, is_cur_key);
                continue;
            }
        };
        let mut payload: Value = match open_record(record_key, &entity, &uid, remote_ms, nonce.as_slice().try_into().unwrap(), &ct) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(e) => {
                    log::warn!("[云同步] 远端记录 JSON 非法: entity={entity} uid={uid} updated_at={remote_ms} rev={remote_rev} kv={kv}: {e}");
                    count_failed(&mut stats, is_cur_key);
                    continue;
                }
            },
            Err(e) => {
                // 解密失败：口令不符（当前版本）或 key_version 落后（旧版本，属正常）。
                // 只有当前版本解不开才值得让上层停游标重试。
                log::warn!("[云同步] 远端记录解密失败: entity={entity} uid={uid} updated_at={remote_ms} rev={remote_rev} kv={kv} local_kv={local_key_version}: {e}");
                count_failed(&mut stats, is_cur_key);
                continue;
            }
        };
        // 信封 `schema_rev` 必须等于载荷 `v`（载荷缺 v 按 1）：不等说明发送端契约错位，
        // 按失败计数、不应用——绝不能让一份「信封说 v2、内容是 v1」的载荷进库。
        let payload_v = payload["v"].as_i64().unwrap_or(1).max(1);
        if payload_v != remote_rev {
            log::warn!("[云同步] schema_rev 与载荷 v 不一致，跳过应用: entity={entity} uid={uid} schema_rev={remote_rev} v={payload_v}");
            count_failed(&mut stats, is_cur_key);
            continue;
        }
        // 墓碑载荷兼容（跨端契约）：小程序端删除只发 `fields: {}`，删除时刻只在信封
        // `deleted_at` / `updated_at` 上；桌面 apply_* 却从载荷 fields 读这两个键。
        // 不补就会「载荷缺 updated_at」→ 当前版本记录失败、游标卡住（2026-12-22 实测 2 条），
        // 或 deleted_at 丢失被当成正常行复活。信封字段是服务端透传的权威值，补进载荷即可。
        // 只补缺键（or_insert）：正常载荷里已有的值原样保留。
        if let Some(deleted_ms) = change["deleted_at"].as_i64() {
            if let Some(fields) = payload["fields"].as_object_mut() {
                fields.entry("updated_at").or_insert(json!(remote_ms));
                fields.entry("deleted_at").or_insert(json!(deleted_ms));
            }
        }
        // 远端胜出即清算本行未推的本地脏标（内容已是远端版本，再推只是冗余）
        let pending_rowid: Option<i64> = super::table_of(&entity).and_then(|table| {
            conn.query_row(
                &format!("SELECT id FROM {table} WHERE sync_uid = ?1"),
                params![uid],
                |r| r.get(0),
            )
            .ok()
        });
        if let Some(rid) = pending_rowid {
            let _ = conn.execute("DELETE FROM sync_outbox WHERE entity = ? AND rowid_ref = ?", params![entity, rid]);
        }
        let guard = repo::apply_begin(conn);
        if guard.is_err() {
            count_failed(&mut stats, is_cur_key);
            continue;
        }
        let outcome = match entity.as_str() {
            "todo" => super::map::apply_todo(conn, &payload),
            "note" => super::map::apply_note(conn, &payload),
            "prompt" => super::map::apply_prompt(conn, &payload),
            "bookmark" => super::map::apply_bookmark(conn, &payload),
            other => {
                log::warn!("[云同步] 未知实体 {}，跳过应用", other);
                let _ = repo::apply_end(conn);
                count_failed(&mut stats, is_cur_key);
                continue;
            }
        };
        let _ = repo::apply_end(conn);
        match outcome {
            Ok(super::map::ApplyOutcome::Inserted) | Ok(super::map::ApplyOutcome::Updated) => {
                stats.applied += 1;
                record_applied_rev(conn, &entity, &uid, remote_rev)?;
            }
            Ok(super::map::ApplyOutcome::Tombstoned) => {
                stats.tombstoned += 1;
                // 行已删，行级 rev 不再有用（本地缺失 → 远端永远优先应用，不靠 rev 裁决）；
                // 清掉它，避免侧表随删除/墓碑无限增长。
                clear_row_schema_rev(conn, &entity, &uid).map_err(|e| e.to_string())?;
            }
            Ok(super::map::ApplyOutcome::Ignored) => {
                stats.ignored += 1;
                // 记下已见 rev 让游标前进（不标脏、不落库）：AI 记忆笔记的远端载荷忽略
                set_row_schema_rev(conn, &entity, &uid, remote_rev).map_err(|e| e.to_string())?;
            }
            Ok(super::map::ApplyOutcome::Deferred) => {
                deferred.push(uid);
                stats.deferred += 1;
            }
            Err(e) => {
                log::warn!("[云同步] 远端记录应用失败: entity={entity} uid={uid} updated_at={remote_ms} rev={remote_rev}: {e}");
                count_failed(&mut stats, is_cur_key);
            }
        }
    }
    Ok((stats, deferred))
}

/// apply 成功后记下「本地已见」的远端 rev。
///
/// 远端 rev 低于本端 [`SCHEMA_REV`] 时，本地行仍是一份老 schema 的内容——立刻标脏，
/// 让下一轮 push 用当前载荷构造以 rev = SCHEMA_REV 重推上去；否则老设备写回的 rev1
/// 会永远停在云端，其它新设备永远收不到补齐的键。
fn record_applied_rev(conn: &Connection, entity: &str, uid: &str, remote_rev: i64) -> Result<(), String> {
    set_row_schema_rev(conn, entity, uid, remote_rev).map_err(|e| e.to_string())?;
    if remote_rev < SCHEMA_REV {
        mark_dirty_by_uid(conn, entity, uid).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 记一次应用失败；当前 key_version 的失败额外计入 failed_current（决定上层是否停游标）
fn count_failed(stats: &mut ApplyStats, is_current_key: bool) {
    stats.failed += 1;
    if is_current_key {
        stats.failed_current += 1;
    }
}

fn local_rowid_by_uid(conn: &Connection, entity: &str, uid: &str) -> Option<i64> {
    let table = super::table_of(entity)?;
    let sql = format!("SELECT id FROM {table} WHERE sync_uid = ?1");
    conn.query_row(&sql, params![uid], |r| r.get(0)).ok()
}

fn local_ms_by_uid(conn: &Connection, entity: &str, uid: &str) -> Option<i64> {
    let rowid = local_rowid_by_uid(conn, entity, uid)?;
    Some(row_sync_ms(conn, entity, rowid))
}

/// 这一行在本地还有未推送的改动（outbox 里有它的条目）。
/// 用于同戳同 rev 的裁决：脏 → 服务端已定胜负、应用远端；不脏 → 已收敛跳过。
fn is_row_dirty(conn: &Connection, entity: &str, uid: &str) -> bool {
    let Some(rowid) = local_rowid_by_uid(conn, entity, uid) else {
        return false;
    };
    conn.query_row(
        "SELECT 1 FROM sync_outbox WHERE entity = ?1 AND rowid_ref = ?2",
        params![entity, rowid],
        |_| Ok(()),
    )
    .is_ok()
}

/// 本地较新 → 重新标脏（outbox 同键 upsert 幂等）
pub fn mark_dirty_by_uid(conn: &Connection, entity: &str, uid: &str) -> rusqlite::Result<()> {
    let Some(table) = super::table_of(entity) else {
        return Ok(()); // 未知实体：没有可标脏的表，静默跳过（上层按 failed 记账）
    };
    let rowid: Option<i64> = conn.query_row(&format!("SELECT id FROM {table} WHERE sync_uid = ?1"), params![uid], |r| r.get(0)).ok();
    if let Some(rowid) = rowid {
        conn.execute(
            "INSERT INTO sync_outbox (entity, rowid_ref, op, uid) VALUES (?1, ?2, 'upsert', ?3)
             ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert'",
            params![entity, rowid, uid],
        )?;
    }
    Ok(())
}

// ---------------- 载荷行加载 ----------------

fn load_todo(conn: &Connection, id: i64) -> Option<crate::models::Todo> {
    let sql = format!("SELECT {} FROM todos WHERE id = ?1", crate::repo::todo::COLS);
    conn.query_row(&sql, params![id], |r| todo_row_to_model(r)).ok()
}

/// 提示词行加载：直接复用 repo 的 row_to_snippet（它已处理 tags 列的编解码），
/// 不另写一份列序——两处列序漂移会静默读错字段。
fn load_prompt(conn: &Connection, id: i64) -> Option<crate::models::Snippet> {
    conn.query_row(
        "SELECT id, title, content, is_pinned, copy_count, last_copied_at, created_at, updated_at, tags
           FROM snippets WHERE id = ?1",
        params![id],
        crate::repo::snippet::row_to_snippet,
    )
    .ok()
}

/// 书签行加载：复用 repo 的 row_to_resource（列序以 repo 为唯一真相源）
fn load_bookmark(conn: &Connection, id: i64) -> Option<crate::models::Resource> {
    conn.query_row(
        "SELECT id, kind, name, target, category, icon, args, sort_order, last_launched_at,
                created_at, updated_at, zone_id, description, remark, remark_label, is_command,
                allow_multi
           FROM resources WHERE id = ?1 AND kind = 'web'",
        params![id],
        crate::repo::resource::row_to_resource,
    )
    .ok()
}

fn load_note(conn: &Connection, id: i64) -> Option<crate::models::Note> {
    let sql = format!("SELECT {} FROM notes WHERE id = ?1", crate::repo::note::NOTE_COLS);
    conn.query_row(&sql, params![id], |r| note_row_to_model(r)).ok()
}

// repo 模块的行转换是私有 fn——这里用等价的列序读取（列清单以 repo 常量为准，避免双写漂移）。
// 若 repo 增列，此处的编译期断言（下方 tests::cols_aligned）会先炸。
fn todo_row_to_model(r: &rusqlite::Row) -> rusqlite::Result<crate::models::Todo> {
    // 列序必须与 repo::todo::COLS 逐字一致（quadrant 在最后一位）
    Ok(crate::models::Todo {
        id: r.get(0)?,
        title: r.get(1)?,
        done: r.get::<_, i64>(2)? != 0,
        priority: r.get(3)?,
        created_at: r.get(4)?,
        updated_at: r.get(5)?,
        completed_at: r.get(6)?,
        due_at: r.get(7)?,
        remind_at: r.get(8)?,
        remind_fired: r.get::<_, i64>(9)? != 0,
        parent_id: r.get(10)?,
        sort_order: r.get(11)?,
        version: r.get(12)?,
        description: r.get(13)?,
        pinned: r.get::<_, i64>(14)? != 0,
        repeat_mode: r.get(15)?,
        repeat_every: r.get(16)?,
        repeat_unit: r.get(17)?,
        repeat_weekdays: r.get(18)?,
        repeat_month_day: r.get(19)?,
        repeat_month_nth: r.get(20)?,
        repeat_end_mode: r.get(21)?,
        repeat_end_at: r.get(22)?,
        repeat_count: r.get(23)?,
        repeat_done_count: r.get(24)?,
        repeat_last_done_at: r.get(25)?,
        remind_notify_mode: r.get(26)?,
        quadrant: r.get(27)?,
    })
}

fn note_row_to_model(r: &rusqlite::Row) -> rusqlite::Result<crate::models::Note> {
    Ok(crate::models::Note {
        id: r.get(0)?,
        title: r.get(1)?,
        content: r.get(2)?,
        created_at: r.get(3)?,
        updated_at: r.get(4)?,
        folder_id: r.get(5)?,
        source_url: r.get(6)?,
        deleted_at: r.get(7)?,
        icon: r.get(8)?,
        sort_order: r.get(9)?,
        kind: r.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn keys() -> [u8; 32] {
        let mut k = [0u8; 32];
        getrandom::fill(&mut k).unwrap();
        k
    }

    /// 构造一条远端 change（todo）：载荷 `v` 与信封 `schema_rev` 分别指定，用来锁
    /// 「解密后校验 payload.v == schema_rev」的契约。`envelope_rev = None` 模拟老客户端不带该键。
    fn sealed_change(
        key: &[u8; 32],
        uid: &str,
        ms: i64,
        title: &str,
        payload_v: i64,
        envelope_rev: Option<i64>,
    ) -> Value {
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).unwrap();
        let payload = json!({
            "v": payload_v, "kind": "todo", "uid": uid,
            "fields": { "title": title, "updated_at": ms, "repeat_mode": "once" },
            "x": {},
        });
        let ct = seal_record(key, "todo", uid, ms, &payload.to_string(), &nonce).unwrap();
        let mut change = json!({
            "entity": "todo", "uid": uid, "updated_at": ms, "deleted_at": Value::Null,
            "key_version": 1, "nonce": B64.encode(nonce), "payload_ct": B64.encode(ct),
        });
        if let Some(rev) = envelope_rev {
            change["schema_rev"] = json!(rev);
        }
        change
    }

    /// 建一条本地待办并返回 (id, uid, sync 戳)。outbox 清空，行级 rev 保持缺省 1。
    fn seeded_todo(conn: &Connection) -> (i64, String, i64) {
        crate::repo::todo::create(conn, "本地版本", None, None).unwrap();
        repo::ensure_uids(conn).unwrap();
        let t = crate::repo::todo::list(conn).unwrap().remove(0);
        let uid = repo::uid_of(conn, "todo", t.id).ok().flatten().unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        (t.id, uid, row_sync_ms(conn, "todo", t.id))
    }

    fn title_of(conn: &Connection, id: i64) -> String {
        conn.query_row("SELECT title FROM todos WHERE id = ?1", params![id], |r| r.get(0)).unwrap()
    }

    #[test]
    fn initial_push_marks_all_and_push_items_decrypt_back() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "t1", None, None).unwrap();
        crate::repo::note::create(&conn, "n1").unwrap();
        let n = mark_all_dirty_if_first_push(&conn).unwrap();
        assert_eq!(n, 2, "两行全标脏");
        assert_eq!(mark_all_dirty_if_first_push(&conn).unwrap(), 0, "meta 标记后不重复");

        let key = keys();
        let batch = build_push_items(&conn, &key, 10, PUSH_BATCH_BYTES).unwrap();
        assert_eq!(batch.items.len(), 2);
        assert_eq!(batch.consumed.len(), 2, "items 与 consumed 必须逐条对齐");
        assert!(batch.skipped.is_empty());
        // 密文能解回来且载荷就是业务内容
        for item in &batch.items {
            let nonce = B64.decode(item["nonce"].as_str().unwrap()).unwrap();
            let ct = B64.decode(item["payload_ct"].as_str().unwrap()).unwrap();
            let pt = open_record(&key, item["entity"].as_str().unwrap(), item["uid"].as_str().unwrap(), item["updated_at"].as_i64().unwrap(), nonce.as_slice().try_into().unwrap(), &ct).unwrap();
            let v: Value = serde_json::from_str(&pt).unwrap();
            assert_eq!(v["kind"], item["entity"]);
            assert!(v["fields"].is_object(), "载荷必须是业务字段对象");
        }
    }

    /// 重建云端前的本地重置：outbox 与墓碑清空、「首推已标脏」标记摘掉、当前全部可同步行
    /// 重新标脏，且重建后的批次必须能整批构建（锁住「不漏行、不带旧墓碑」两条口径）。
    #[test]
    fn reset_for_full_repush_clears_outbox_tombstones_and_remarks_all() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "旧待办", None, None).unwrap();
        crate::repo::note::create(&conn, "旧笔记").unwrap();
        assert_eq!(mark_all_dirty_if_first_push(&conn).unwrap(), 2);
        // 模拟「首推早已推完」：outbox 清空；再留一条旧空间里的删除墓碑
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        crate::sync::repo::tombstone_add(&conn, "todo", "01OLDSPACEUID", now_ms()).unwrap();
        // 重建前本地新增的一行（从未标脏）
        crate::repo::snippet::create(&conn, "新提示词", "内容", &[]).unwrap();
        conn.execute("DELETE FROM sync_outbox WHERE entity = 'prompt'", []).unwrap();

        let marked = reset_for_full_repush(&conn).unwrap();
        assert_eq!(marked, 3, "当前全部可同步行（待办/笔记/提示词）都要重新标脏");

        let outbox: i64 = conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(outbox, 3, "outbox 里只能有重新标脏的行，不能夹带旧的");
        let tombstones: i64 = conn.query_row("SELECT COUNT(*) FROM sync_tombstones", [], |r| r.get(0)).unwrap();
        assert_eq!(tombstones, 0, "旧空间的墓碑对新空间无意义，必须清掉");
        assert_eq!(
            crate::sync::repo::meta_get(&conn, META_INITIAL_PUSHED).unwrap().as_deref(),
            Some("1"),
            "重置后「首推已标脏」标记要重新立起来，否则下次首推会再标一遍"
        );

        let key = keys();
        let batch = build_push_items(&conn, &key, 10, PUSH_BATCH_BYTES).unwrap();
        assert_eq!(batch.items.len(), 3, "三行全部可构建，不带墓碑条目");
        assert!(batch.items.iter().all(|i| i["deleted_at"].is_null()), "重建首推不应有任何删除条目");
    }

    #[test]
    fn apply_remote_lww_and_local_newer_remarks_dirty() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "本地较新", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let t = crate::repo::todo::list(&conn).unwrap().remove(0);
        let uid = repo::uid_of(&conn, "todo", t.id).ok().flatten().unwrap();
        let local_ms = row_sync_ms(&conn, "todo", t.id);

        let key = keys();
        let mk = |title: &str, ms: i64| {
            let mut nonce = [0u8; 24];
            getrandom::fill(&mut nonce).unwrap();
            let payload = json!({
                "v": 1, "kind": "todo", "uid": uid,
                "fields": { "title": title, "updated_at": ms, "repeat_mode": "once" },
                "x": {},
            });
            let ct = seal_record(&key, "todo", &uid, ms, &payload.to_string(), &nonce).unwrap();
            json!({
                "entity": "todo", "uid": uid, "updated_at": ms, "deleted_at": Value::Null,
                "key_version": 1, "nonce": B64.encode(nonce), "payload_ct": B64.encode(ct),
            })
        };

        // 远端更旧 → 本地保留并重新标脏
        let older = mk("远端旧版", local_ms - 1);
        let (stats, _) = apply_remote_changes(&conn, &key, &[older], 1).unwrap();
        assert_eq!(stats.local_newer, 1);
        assert_eq!(repo::outbox_list(&conn, 10).unwrap().len(), 1, "本地较新必须重新标脏");

        // 远端更新 → 覆盖本地（guard 下）。远端是 rev1（老客户端）：应用后本地必须标脏，
        // 下一轮以当前 schema 重推补齐键——这正是「旧设备写回的 rev1 不能永远停在云端」的兜底
        let newer = mk("远端新版", local_ms + 5000);
        let (stats, _) = apply_remote_changes(&conn, &key, &[newer], 1).unwrap();
        assert_eq!(stats.applied, 1);
        let title: String = conn.query_row("SELECT title FROM todos WHERE id = ?1", params![t.id], |r| r.get(0)).unwrap();
        assert_eq!(title, "远端新版");
        assert_eq!(row_schema_rev(&conn, "todo", &uid).unwrap(), 1, "apply 成功后记下远端 rev");
        let dirty: i64 = conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(dirty, 1, "远端 rev1 < SCHEMA_REV：应用后标脏，下轮以当前 schema 重推");

        // 相等戳且 rev 相同、本地不脏 → 收敛跳过（先清掉上一步 rev1 重推留下的脏标）
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        let same = mk("远端新版", local_ms + 5000);
        let (stats, _) = apply_remote_changes(&conn, &key, &[same], 1).unwrap();
        assert_eq!(stats.applied + stats.local_newer, 0, "相等戳 + 相同 rev + 本地不脏不再动作");
    }

    /// 同戳同 rev、但本地还有未推的脏标记：服务端已定胜负（同戳同 rev 先到者胜），
    /// 必须应用远端并清算本地脏标——不能当已收敛跳过，否则本地内容推上去只会得到
    /// equal，本地永远保留自己的版本（协议 §6.3）。
    #[test]
    fn same_timestamp_same_rev_dirty_local_applies_remote() {
        let conn = db::init_in_memory().unwrap();
        let (tid, uid, local_ms) = seeded_todo(&conn);
        set_row_schema_rev(&conn, "todo", &uid, SCHEMA_REV).unwrap();
        conn.execute("UPDATE todos SET title = '本地未推' WHERE id = ?1", params![tid]).unwrap();
        conn.execute("UPDATE todos SET sync_updated_at = ?1 WHERE id = ?2", params![local_ms, tid]).unwrap();
        assert_eq!(outbox_count(&conn), 1, "本地编辑留下脏标");
        let key = keys();
        let change = sealed_change(&key, &uid, local_ms, "远端胜出", SCHEMA_REV, Some(SCHEMA_REV));
        let (stats, _) = apply_remote_changes(&conn, &key, &[change], 1).unwrap();
        assert_eq!(stats.applied, 1);
        assert_eq!(stats.local_newer, 0);
        assert_eq!(title_of(&conn, tid), "远端胜出", "同戳同 rev 且本地脏：应用远端");
        assert_eq!(outbox_count(&conn), 0, "远端胜出后本地脏标被清算");
    }

    /// 同戳、远端 rev 更高（对端已是新 schema、本地还是旧版本内容）：不解密直接采远端，
    /// 行级 rev 抬到远端 rev；rev 已是 SCHEMA_REV 时不再标脏
    #[test]
    fn same_timestamp_higher_remote_rev_applies_and_records_rev() {
        let conn = db::init_in_memory().unwrap();
        let (tid, uid, local_ms) = seeded_todo(&conn);
        assert_eq!(row_schema_rev(&conn, "todo", &uid).unwrap(), 1, "从未同步过的行 rev 缺省 1");
        let key = keys();

        let change = sealed_change(&key, &uid, local_ms, "远端 v2", SCHEMA_REV, Some(SCHEMA_REV));
        let (stats, _) = apply_remote_changes(&conn, &key, &[change], 1).unwrap();
        assert_eq!(stats.applied, 1);
        assert_eq!(stats.local_newer + stats.failed, 0);
        assert_eq!(title_of(&conn, tid), "远端 v2", "同戳 rev 更高：远端胜出");
        assert_eq!(row_schema_rev(&conn, "todo", &uid).unwrap(), SCHEMA_REV, "行级 rev 抬到远端 rev");
        assert_eq!(outbox_count(&conn), 0, "rev 已是当前：不标脏");
        assert_eq!(row_sync_ms(&conn, "todo", tid), local_ms, "信封戳不动");
    }

    /// 同戳、远端 rev 更低（本地是新 schema、对端推来旧版本）：保留本地并标脏推回
    #[test]
    fn same_timestamp_lower_remote_rev_keeps_local_and_remarks_dirty() {
        let conn = db::init_in_memory().unwrap();
        let (tid, uid, local_ms) = seeded_todo(&conn);
        set_row_schema_rev(&conn, "todo", &uid, SCHEMA_REV).unwrap();
        let key = keys();

        // 老客户端不带 schema_rev（缺省 1）、载荷 v=1
        let change = sealed_change(&key, &uid, local_ms, "远端旧 schema", 1, None);
        let (stats, _) = apply_remote_changes(&conn, &key, &[change], 1).unwrap();
        assert_eq!(stats.local_newer, 1, "本地 rev 更高：本地胜");
        assert_eq!(stats.applied + stats.failed, 0);
        assert_eq!(title_of(&conn, tid), "本地版本", "本地内容不动");
        assert_eq!(outbox_count(&conn), 1, "必须重新标脏，把新 schema 推回去覆盖旧版本");
        assert_eq!(row_schema_rev(&conn, "todo", &uid).unwrap(), SCHEMA_REV, "本地 rev 不被拉低");
    }

    /// 信封 `schema_rev` 与载荷 `v` 不一致（两个方向都试）：按失败计数、绝不应用
    #[test]
    fn payload_v_must_match_envelope_schema_rev() {
        for (payload_v, envelope_rev) in [(1, Some(SCHEMA_REV)), (SCHEMA_REV, Some(1)), (SCHEMA_REV, None)] {
            let conn = db::init_in_memory().unwrap();
            let key = keys();
            let uid = "01MISSING0000000000000000X";
            // 本地没有这条 → 走正常应用路径，只有 v 校验能拦住它
            let change = sealed_change(&key, uid, 1_700_000_000_000, "不该落库", payload_v, envelope_rev);
            let (stats, _) = apply_remote_changes(&conn, &key, &[change], 1).unwrap();
            assert_eq!(stats.failed, 1, "v={payload_v} schema_rev={envelope_rev:?}");
            assert_eq!(stats.applied, 0);
            let n: i64 = conn
                .query_row("SELECT COUNT(*) FROM todos WHERE sync_uid = ?1", params![uid], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "契约错位的载荷不得进库");
            assert_eq!(row_schema_rev(&conn, "todo", uid).unwrap(), 1, "失败的条目不记 rev");
        }
    }

    /// 本地缺失、远端是老设备写的 rev1：照常应用（内容仍有效），但行级 rev 记 1 并标脏，
    /// 下一轮 push 以 rev=SCHEMA_REV 重推，让新键补齐后才停止
    #[test]
    fn applied_old_rev_row_is_remarked_dirty_for_repush() {
        let conn = db::init_in_memory().unwrap();
        let key = keys();
        let uid = "01OLDCLIENT00000000000000X";
        let change = sealed_change(&key, uid, 1_700_000_000_000, "老设备写的", 1, None);
        let (stats, _) = apply_remote_changes(&conn, &key, &[change.clone()], 1).unwrap();
        assert_eq!(stats.applied, 1);
        assert_eq!(row_schema_rev(&conn, "todo", uid).unwrap(), 1);
        assert_eq!(outbox_count(&conn), 1, "rev 落后：标脏等下轮以当前 schema 重推");

        // 模拟那一轮推送成功（sync_now 按服务端回的 rev 写行级 rev）→ 同一条 rev1 回声再来
        // 应判「本地 rev 更高」而不是重放 apply
        set_row_schema_rev(&conn, "todo", uid, SCHEMA_REV).unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        let (stats, _) = apply_remote_changes(&conn, &key, &[change], 1).unwrap();
        assert_eq!(stats.applied, 0, "rev 更低的回声不得重放");
        assert_eq!(stats.local_newer, 1, "本地 rev 更高：标脏把新版本推回去");
    }

    /// 行级 rev 读写 helper：缺省 1、upsert 覆盖、非正数钳到 1
    #[test]
    fn row_schema_rev_defaults_to_one_and_upserts() {
        let conn = db::init_in_memory().unwrap();
        assert_eq!(row_schema_rev(&conn, "todo", "nope").unwrap(), 1);
        set_row_schema_rev(&conn, "todo", "u1", 5).unwrap();
        assert_eq!(row_schema_rev(&conn, "todo", "u1").unwrap(), 5);
        set_row_schema_rev(&conn, "todo", "u1", 0).unwrap();
        assert_eq!(row_schema_rev(&conn, "todo", "u1").unwrap(), 1, "非正数按 1");
        set_row_schema_rev(&conn, "todo", "u1", 7).unwrap();
        assert_eq!(row_schema_rev(&conn, "todo", "u1").unwrap(), 7, "upsert 覆盖不重复插入");
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM sync_schema_rev", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }

    /// 造一行「老库」数据：可同步的四种实体各一条、戳固定成一个很小的值、不在 outbox 里。
    /// 返回 (todo id, note id, prompt id, bookmark id) 与固定戳。
    fn legacy_rows(conn: &Connection) -> (i64, i64, i64, i64, i64) {
        let t = crate::repo::todo::create(conn, "老待办", None, None).unwrap();
        let n = crate::repo::note::create(conn, "老笔记").unwrap();
        let p = crate::repo::snippet::create(conn, "老提示词", "内容", &[]).unwrap();
        let b = crate::repo::resource::create(
            conn,
            crate::models::ResourceKind::Web,
            "老书签",
            "https://example.com",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        // 不同步的实体：速达里的 app/file 不参与，不应被标脏
        crate::repo::resource::create(
            conn,
            crate::models::ResourceKind::App,
            "本机程序",
            r"C:\Windows\notepad.exe",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let old = 1_700_000_000_000_i64; // 2023-11 的固定戳
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        conn.execute("UPDATE todos SET sync_updated_at = ?1", params![old]).unwrap();
        conn.execute("UPDATE notes SET sync_updated_at = ?1", params![old]).unwrap();
        conn.execute("UPDATE snippets SET sync_updated_at = ?1", params![old]).unwrap();
        conn.execute("UPDATE resources SET sync_updated_at = ?1 WHERE kind = 'web'", params![old]).unwrap();
        (t.id, n.id, p.id, b.id, old)
    }

    fn outbox_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0)).unwrap()
    }

    /// 老库（meta 缺失 = v1）：全部四种可同步实体各入 outbox 一条，**时间戳原样不动**
    /// （不再是「原戳 + 1」的临时桥接，靠信封 `schema_rev` 让服务端同戳必接受），
    /// 不参与同步的行（app/file）不动；重推出来的信封戳 = 原戳、rev = SCHEMA_REV、
    /// 载荷 v 与信封 rev 相等
    #[test]
    fn repush_if_schema_stale_marks_all_entities_without_touching_stamps() {
        let conn = db::init_in_memory().unwrap();
        let (tid, nid, pid, bid, old) = legacy_rows(&conn);
        assert_eq!(payload_schema_version(&conn).unwrap(), 1, "meta 缺失视为 v1");

        let marked = repush_if_schema_stale(&conn).unwrap();
        assert_eq!(marked, Some(4), "待办/笔记/提示词/网页书签各一条");
        for (entity, id) in [("todo", tid), ("note", nid), ("prompt", pid), ("bookmark", bid)] {
            assert_eq!(row_sync_ms(&conn, entity, id), old, "{entity} 戳不动");
        }
        assert_eq!(outbox_count(&conn), 4);
        // app 行插入时触发器按 kind 过滤不标脏、也不写戳 → 仍是 NULL，重推不得碰它
        let app_row: Option<i64> = conn
            .query_row("SELECT sync_updated_at FROM resources WHERE kind = 'app'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(app_row, None, "app 行不参与同步，戳不被重推改动");
        let app_dirty: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_outbox WHERE entity = 'bookmark' AND rowid_ref NOT IN (SELECT id FROM resources WHERE kind = 'web')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(app_dirty, 0, "app 行不得进 bookmark 的 outbox");

        // 重推后版本号**不**由本函数写——留给 sync_now 在全部推成功后写
        assert_eq!(payload_schema_version(&conn).unwrap(), 1);
        // 下一轮再调：已排队的行不重复标（中断续推靠的就是 outbox 还在）
        assert_eq!(repush_if_schema_stale(&conn).unwrap(), Some(0));
        assert_eq!(row_sync_ms(&conn, "todo", tid), old);

        let key = keys();
        let batch = build_push_items(&conn, &key, 10, PUSH_BATCH_BYTES).unwrap();
        assert_eq!(batch.items.len(), 4);
        for item in &batch.items {
            assert_eq!(item["updated_at"].as_i64().unwrap(), old, "信封戳 = 原戳");
            assert_eq!(item["schema_rev"].as_i64().unwrap(), SCHEMA_REV, "信封带当前 rev");
            let nonce: [u8; 24] = B64.decode(item["nonce"].as_str().unwrap()).unwrap().try_into().unwrap();
            let ct = B64.decode(item["payload_ct"].as_str().unwrap()).unwrap();
            let entity = item["entity"].as_str().unwrap();
            let uid = item["uid"].as_str().unwrap();
            let plain = open_record(&key, entity, uid, old, &nonce, &ct).unwrap();
            let payload: Value = serde_json::from_str(&plain).unwrap();
            assert_eq!(payload["v"].as_i64().unwrap(), SCHEMA_REV, "载荷 v 必须等于信封 rev，否则对端拒收");
        }
    }

    /// meta 已当前 **且** 每行行级 rev 已当前 → 什么都不做
    #[test]
    fn repush_if_schema_stale_noop_when_version_and_row_revs_current() {
        let conn = db::init_in_memory().unwrap();
        let (tid, nid, pid, bid, old) = legacy_rows(&conn);
        // ensure_uids 只给已在 outbox 的行分配 uid：先让 meta 落后把行入队，再分配
        repo::meta_del(&conn, META_PAYLOAD_SCHEMA_VERSION).unwrap();
        assert_eq!(repush_if_schema_stale(&conn).unwrap(), Some(4));
        repo::ensure_uids(&conn).unwrap();
        repo::meta_set(&conn, META_PAYLOAD_SCHEMA_VERSION, &SCHEMA_REV.to_string()).unwrap();
        for (entity, id) in [("todo", tid), ("note", nid), ("prompt", pid), ("bookmark", bid)] {
            let uid = repo::uid_of(&conn, entity, id).ok().flatten().unwrap();
            set_row_schema_rev(&conn, entity, &uid, SCHEMA_REV).unwrap();
        }
        conn.execute("DELETE FROM sync_outbox", []).unwrap();

        assert_eq!(repush_if_schema_stale(&conn).unwrap(), None);
        assert_eq!(outbox_count(&conn), 0);
        assert_eq!(row_sync_ms(&conn, "todo", tid), old);
    }

    /// 兜底：meta 已当前但行级 rev 仍是缺省 1（上一版「原戳 +1ms」桥接跑过的库：版本号写过了、
    /// 行级 rev 却没记）→ 仍要全量入 outbox 再推一遍，且只挑 rev 落后的行、不碰时间戳
    #[test]
    fn repush_if_schema_stale_falls_back_to_row_rev_when_meta_current() {
        let conn = db::init_in_memory().unwrap();
        let (tid, _nid, _pid, _bid, old) = legacy_rows(&conn);
        repo::meta_set(&conn, META_PAYLOAD_SCHEMA_VERSION, &SCHEMA_REV.to_string()).unwrap();

        // 行还没 uid（ensure_uids 只给已入队的行分配）→ 按缺省 rev 1 命中兜底
        assert_eq!(repush_if_schema_stale(&conn).unwrap(), Some(4), "行级 rev 缺省 1 → 兜底重推");
        assert_eq!(row_sync_ms(&conn, "todo", tid), old, "兜底同样不动戳");
        assert_eq!(repush_if_schema_stale(&conn).unwrap(), None, "已排队的不再标，没有新行要标就是 None");

        // 模拟 push：build_push_items 的 ensure_uids 给入队行分配 uid，todo 已以 rev2 推成功
        // → 清掉它的队列项并记 rev → 再调只剩另外三条
        repo::ensure_uids(&conn).unwrap();
        let uid = repo::uid_of(&conn, "todo", tid).ok().flatten().unwrap();
        set_row_schema_rev(&conn, "todo", &uid, SCHEMA_REV).unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        assert_eq!(repush_if_schema_stale(&conn).unwrap(), Some(3));
        let todo_queued: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_outbox WHERE entity = 'todo'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(todo_queued, 0, "rev 已当前的行不再入队");
    }

    /// 首推 / 重建云端（reset_for_full_repush）推上去的就是当前 schema 的载荷，
    /// 标脏的同时把版本号写上；排队中的行不重复标、推成功（行级 rev 记上）后不再触发重推
    #[test]
    fn initial_push_and_reset_write_schema_version() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "t", None, None).unwrap();
        assert_eq!(payload_schema_version(&conn).unwrap(), 1);

        mark_all_dirty_if_first_push(&conn).unwrap();
        assert_eq!(payload_schema_version(&conn).unwrap(), SCHEMA_REV);
        assert_eq!(outbox_count(&conn), 1);
        assert_eq!(repush_if_schema_stale(&conn).unwrap(), None, "排队中的行不重复标");

        // 模拟首推成功：build_push_items 的 ensure_uids 分配 uid、sync_now 按服务端回的 rev
        // 写行级 rev、清 outbox → 彻底安静
        let t = crate::repo::todo::list(&conn).unwrap().remove(0);
        repo::ensure_uids(&conn).unwrap();
        let uid = repo::uid_of(&conn, "todo", t.id).ok().flatten().unwrap();
        set_row_schema_rev(&conn, "todo", &uid, SCHEMA_REV).unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        assert_eq!(repush_if_schema_stale(&conn).unwrap(), None, "推成功的行不再重推");

        // 人为退回旧版本号 → reset_for_full_repush 也要把它写回当前
        repo::meta_set(&conn, META_PAYLOAD_SCHEMA_VERSION, "1").unwrap();
        reset_for_full_repush(&conn).unwrap();
        assert_eq!(payload_schema_version(&conn).unwrap(), SCHEMA_REV);
    }

    /// 混进 outbox 的未登记实体不该让重推循环 panic，也不会被二次处理；重推不碰时间戳
    #[test]
    fn repush_if_schema_stale_ignores_unknown_entity_gracefully() {
        let conn = db::init_in_memory().unwrap();
        let (tid, _, _, _, old) = legacy_rows(&conn);
        repush_if_schema_stale(&conn).unwrap();
        assert_eq!(row_sync_ms(&conn, "todo", tid), old);
        // 未登记的实体即便混进 outbox 也不该在重推时被二次处理
        conn.execute("INSERT INTO sync_outbox (entity, rowid_ref, op, uid) VALUES ('bogus', 1, 'upsert', NULL)", []).unwrap();
        repush_if_schema_stale(&conn).unwrap();
        let bogus: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_outbox WHERE entity = 'bogus'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(bogus, 1, "未知实体留在 outbox 里，由 build_push_items 按 skipped 处理");
    }

    /// 已同步过的行再本地编辑：触发器写的 outbox 条目 uid 是 NULL（业务行本身已有
    /// sync_uid，ensure_uids 只回填新行），build_push_items 必须把实际推送用的 uid
    /// 回填进 consumed —— sync_now 的 rev_acks 按 consumed.uid 记行级 schema_rev，
    /// 缺了它 rev 永远停在 1，下一轮 rev 兜底会把全库重新标脏、每轮同步都全量重推。
    #[test]
    fn build_push_items_fills_consumed_uid_for_existing_rows() {
        let conn = db::init_in_memory().unwrap();
        let (tid, uid, _ms) = seeded_todo(&conn);
        conn.execute("UPDATE todos SET title = '再次编辑' WHERE id = ?1", params![tid]).unwrap();
        let key = keys();
        let batch = build_push_items(&conn, &key, 10, PUSH_BATCH_BYTES).unwrap();
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.items[0]["uid"].as_str().unwrap(), uid);
        assert_eq!(batch.consumed[0].uid.as_deref(), Some(uid.as_str()), "consumed 要带 uid，rev_acks 才能落账");

        // 按 ok 回来的 rev 落账后，rev 兜底不再把这些行重新标脏
        let rev = batch.items[0]["schema_rev"].as_i64().unwrap();
        set_row_schema_rev(&conn, "todo", &uid, rev).unwrap();
        clear_consumed(&conn, &batch.consumed).unwrap();
        repo::meta_set(&conn, META_PAYLOAD_SCHEMA_VERSION, &SCHEMA_REV.to_string()).unwrap();
        assert_eq!(repush_if_schema_stale(&conn).unwrap(), None, "rev 落账后不再重推");
    }

    /// 重推「已有 sync_uid 的存量行」：repush 入队的 outbox 条目 uid 是 NULL，
    /// 推成功后必须靠 consumed.uid 把行级 rev 写成 2，否则下一轮又会被 rev 兜底全量重标。
    #[test]
    fn repush_of_row_with_existing_uid_acks_via_consumed_uid() {
        let conn = db::init_in_memory().unwrap();
        let (_tid, uid, old) = seeded_todo(&conn);
        assert_eq!(payload_schema_version(&conn).unwrap(), 1, "meta 缺失视为 v1");
        assert_eq!(repush_if_schema_stale(&conn).unwrap(), Some(1), "meta 缺失 → 重推");
        let key = keys();
        let batch = build_push_items(&conn, &key, 10, PUSH_BATCH_BYTES).unwrap();
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.items[0]["uid"].as_str().unwrap(), uid);
        assert_eq!(batch.items[0]["updated_at"].as_i64().unwrap(), old, "重推不碰时间戳");
        assert_eq!(batch.consumed[0].uid.as_deref(), Some(uid.as_str()), "已有 uid 的行也要把 uid 带进 consumed");

        // 模拟 push ok：按服务端回的 rev 落账 + 清 outbox + 写 meta
        let rev = batch.items[0]["schema_rev"].as_i64().unwrap();
        set_row_schema_rev(&conn, "todo", &uid, rev).unwrap();
        clear_consumed(&conn, &batch.consumed).unwrap();
        repo::meta_set(&conn, META_PAYLOAD_SCHEMA_VERSION, &SCHEMA_REV.to_string()).unwrap();
        assert_eq!(repush_if_schema_stale(&conn).unwrap(), None, "ack 后不再重推");
    }

    #[test]
    fn delete_item_carries_uid_and_tombstone() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "会删", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let t = crate::repo::todo::list(&conn).unwrap().remove(0);
        conn.execute("DELETE FROM todos WHERE id = ?1", params![t.id]).unwrap();
        let key = keys();
        let batch = build_push_items(&conn, &key, 10, PUSH_BATCH_BYTES).unwrap();
        let items = &batch.items;
        let entries = &batch.consumed;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["deleted_at"].as_i64().unwrap() > 0, true, "delete 条目必须带 deleted_at");
        assert_eq!(entries[0].op, "delete");
        clear_consumed(&conn, entries).unwrap();
        assert_eq!(repo::outbox_list(&conn, 10).unwrap().len(), 0, "确认后清 outbox");
        assert!(repo::tombstone_get(&conn, "todo", &items[0]["uid"].as_str().unwrap()).unwrap().is_some());

        // 删除载荷必须能被对端应用掉：占位载荷缺 updated_at 会让远端删除 100% 失败
        // （表现为「这台删了、那台又推回来」），2026-11-05 修
        let nonce = B64.decode(items[0]["nonce"].as_str().unwrap()).unwrap();
        let ct = B64.decode(items[0]["payload_ct"].as_str().unwrap()).unwrap();
        let pt = open_record(
            &key,
            "todo",
            items[0]["uid"].as_str().unwrap(),
            items[0]["updated_at"].as_i64().unwrap(),
            nonce.as_slice().try_into().unwrap(),
            &ct,
        )
        .unwrap();
        let payload: Value = serde_json::from_str(&pt).unwrap();
        assert!(payload["fields"]["updated_at"].as_i64().is_some(), "占位载荷必须带 updated_at");
        assert!(payload["fields"]["deleted_at"].as_i64().is_some(), "占位载荷必须带 deleted_at");

        // 对端：另一台机器上应用这条删除 → 应被墓碑化而不是报错
        let peer = db::init_in_memory().unwrap();
        crate::repo::todo::create(&peer, "会删", None, None).unwrap();
        repo::ensure_uids(&peer).unwrap();
        // 两台机器的 uid 不同（各自 ULID），这里直接改写对端行的 uid 对齐
        peer.execute("UPDATE todos SET sync_uid = ?1", params![items[0]["uid"].as_str().unwrap()]).unwrap();
        repo::apply_begin(&peer).unwrap();
        let outcome = super::super::map::apply_todo(&peer, &payload).unwrap();
        repo::apply_end(&peer).unwrap();
        assert_eq!(outcome, super::super::map::ApplyOutcome::Tombstoned);
        let left: i64 = peer.query_row("SELECT COUNT(*) FROM todos", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0, "远端删除落地");
    }

    /// 小程序端墓碑载荷的 fields 是 `{}`（删除时刻只在信封 deleted_at/updated_at 上）：
    /// 桌面 apply_* 从 fields 读 updated_at/deleted_at，不补会被判失败并把游标卡在墓碑前
    /// （表现：点同步弹「有 1 条未处理」，反复重试同一页）。信封字段必须补进载荷。
    #[test]
    fn phone_tombstone_with_empty_fields_is_applied_from_envelope() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::note::create(&conn, "要被手机删掉").unwrap();
        repo::ensure_uids(&conn).unwrap();
        let n = crate::repo::note::list(&conn).unwrap().remove(0);
        let uid = repo::uid_of(&conn, "note", n.id).ok().flatten().unwrap();
        set_row_schema_rev(&conn, "note", &uid, SCHEMA_REV).unwrap();
        let ms = now_ms() + 5000; // 比本地新 → 走应用路径
        let key = keys();
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).unwrap();
        // 与小程序一致：v=SCHEMA_REV，fields 为空，删除时刻只在信封
        let payload = json!({ "v": SCHEMA_REV, "kind": "note", "uid": uid, "fields": {}, "x": {} });
        let ct = seal_record(&key, "note", &uid, ms, &payload.to_string(), &nonce).unwrap();
        let change = json!({
            "entity": "note", "uid": uid, "updated_at": ms, "deleted_at": ms,
            "schema_rev": SCHEMA_REV, "key_version": 1,
            "nonce": B64.encode(nonce), "payload_ct": B64.encode(ct),
        });
        let (stats, _) = apply_remote_changes(&conn, &key, &[change], 1).unwrap();
        assert_eq!(stats.failed, 0, "空 fields 的墓碑必须按信封补全后应用，不能算失败");
        assert_eq!(stats.failed_current, 0);
        assert_eq!(stats.tombstoned, 1, "墓碑落地而不是被当正常行复活");
        assert!(crate::repo::note::list(&conn).unwrap().is_empty(), "远端删除落地");
        assert!(repo::tombstone_get(&conn, "note", &uid).unwrap().is_some());
        let rev_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sync_schema_rev WHERE entity='note' AND uid=?1",
                params![uid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rev_rows, 0, "墓碑应用后行级 rev 从侧表清掉");
    }

    #[test]
    fn skipped_entries_never_shift_consumed_index() {
        // 行在拿到 uid 前就删了：没有可推送内容 → 进 skipped，且不占 items 下标，
        // 后面的条目不能因此错位（旧实现会清掉别人的 outbox）
        let conn = db::init_in_memory().unwrap();
        conn.execute("INSERT INTO todos (title) VALUES ('never-synced')", []).unwrap();
        let ghost = conn.last_insert_rowid();
        conn.execute("DELETE FROM todos WHERE id = ?1", params![ghost]).unwrap();
        crate::repo::todo::create(&conn, "会推", None, None).unwrap();
        let key = keys();
        let batch = build_push_items(&conn, &key, 10, PUSH_BATCH_BYTES).unwrap();
        assert_eq!(batch.items.len(), 1, "只有一行可推");
        assert_eq!(batch.consumed.len(), 1, "consumed 与 items 等长");
        assert_eq!(batch.skipped.len(), 1, "无 uid 的删除进 skipped");
        assert_eq!(batch.consumed[0].op, "upsert");
        assert!(batch.consumed[0].uid.is_some(), "consumed 指向真正要推的那一行");
        assert_eq!(batch.skipped[0].op, "delete");
        assert!(batch.skipped[0].uid.is_none(), "被跳过的是从未拿到 uid 的删除");
    }

    #[test]
    fn byte_budget_splits_batch_and_oversize_row_still_goes_alone() {
        let _limit_guard = lock_record_limit();
        // 单批必须同时守住条数与字节：100 条大笔记能轻松超服务端批总量 → 整批 413，
        // 而队列头不变，下次重试还是同一批，同步就此永久卡死（2026-11 实测）。
        let conn = db::init_in_memory().unwrap();
        // 一条远超单批预算的大笔记（600KB 正文 → 密文 base64 约 800KB）
        let big = "x".repeat(600 * 1024);
        crate::repo::note::create(&conn, &big).unwrap();
        crate::repo::todo::create(&conn, "小的", None, None).unwrap();
        let key = keys();

        // 批预算 512KB：大笔记（密文 base64 约 800KB）自己就超了，小待办不能再挤进同一批
        let b1 = build_push_items(&conn, &key, 100, 512 * 1024).unwrap();
        assert_eq!(b1.items.len(), 1, "大笔记独占一批，小条目留到下一批");
        assert_eq!(b1.consumed.len(), 1, "items 与 consumed 对齐");
        assert_eq!(b1.consumed[0].entity, "note");

        // 即使预算小到装不下任何一条，也不能返回空批（否则这行永远轮不到）
        let b2 = build_push_items(&conn, &key, 100, 1024).unwrap();
        assert_eq!(b2.items.len(), 1, "单条超预算也必须单独送一次");
        assert_eq!(b2.consumed[0].entity, "note");
    }

    /// 进程级 RECORD_LIMIT 是全局单例（运行时自适应阈值），并行测试里谁收紧谁还原
    /// 存在窗口：byte_budget 的 800KB 大笔记会被别例的 64KB 阈值误判成超限
    /// （实测踩过：加测后调度一变就间歇红）。三个碰阈值的用例共用这把测试锁互斥；
    /// 锁中毒（有测试 panic）时强行进入，避免连环失败。
    fn lock_record_limit() -> std::sync::MutexGuard<'static, ()> {
        static RECORD_LIMIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        RECORD_LIMIT_LOCK.lock().unwrap_or_else(|p| p.into_inner())
    }

    #[test]
    fn record_over_server_limit_is_prechecked_out_with_details() {
        let _limit_guard = lock_record_limit();
        // 单条密文超服务端上限（2MiB）：本地预检直接跳过 + 清 outbox（oversize 列表），
        // 不入 items/consumed——发送只会被拒，留着它就堵住队列头（2026-11 实测卡死）。
        // 小条目不受影响，照常进批。
        let conn = db::init_in_memory().unwrap();
        let big = "x".repeat(MAX_RECORD_CT_BYTES + 1024 * 1024);
        crate::repo::note::create(&conn, "超大笔记占位标题").unwrap();
        crate::repo::note::update(&conn, 1, "超大笔记占位标题", &format!("这是一条超限笔记的正文前缀{big}")).unwrap();
        crate::repo::note::create(&conn, "正常小笔记").unwrap();
        let key = keys();

        let batch = build_push_items(&conn, &key, 100, PUSH_BATCH_BYTES).unwrap();
        assert_eq!(batch.items.len(), 1, "只有小笔记进批");
        assert_eq!(batch.consumed.len(), 1);
        assert_eq!(batch.consumed[0].entity, "note");
        assert_eq!(batch.oversize.len(), 1, "超限条目进 oversize 待清");
        assert_eq!(batch.oversize[0].entity, "note");

        // 清掉超限条目 + 推送完成的正常条目后不再复现（outbox 已空）
        clear_consumed(&conn, &batch.oversize).unwrap();
        clear_consumed(&conn, &batch.consumed).unwrap();
        let again = build_push_items(&conn, &key, 100, PUSH_BATCH_BYTES).unwrap();
        assert!(again.items.is_empty());
        assert!(again.oversize.is_empty());
    }

    #[test]
    fn shrink_record_limit_adapts_to_older_server() {
        let _limit_guard = lock_record_limit();
        // 部署的服务端可能比默认上限旧/小（实测旧版 256KB 且整批 413）：
        // commands 层收到整批 TOO_LARGE 后调 shrink_record_limit 收紧阈值，
        // 重建批次时超限条目直接走本地预检，不再反复撞 413。
        shrink_record_limit(64 * 1024);
        let conn = db::init_in_memory().unwrap();
        let medium = "y".repeat(300 * 1024); // 300KB：默认 2MiB 下合法，64KB 阈值下超限
        crate::repo::note::create(&conn, "中型笔记").unwrap();
        crate::repo::note::update(&conn, 1, "中型笔记", &medium).unwrap();
        let key = keys();

        let batch = build_push_items(&conn, &key, 100, PUSH_BATCH_BYTES).unwrap();
        assert_eq!(batch.items.len(), 0, "收紧后超限条目不再进批");
        assert_eq!(batch.oversize.len(), 1);
        // 下限钳制：收得再狠也不能低于 64KB
        shrink_record_limit(16);
        assert_eq!(record_limit(), 64 * 1024);
        // 还原默认（其他测试用默认阈值）
        shrink_record_limit(MAX_RECORD_CT_BYTES);
        assert_eq!(record_limit(), MAX_RECORD_CT_BYTES);
    }

    /// 回归：关闭同步后再重新开启（新空间）必须重新全量标脏。
    ///
    /// 旧实现 `sync_disable` 只删 space / device / pull_seq 三个 meta，**不删
    /// `initial_pushed`**；而 `mark_all_dirty_if_first_push` 只认这个标记。
    /// 结果：用户关掉同步、过阵子用新空间重新开 → 返回 0，本地存量一条都不上云，
    /// 云端永远是空的（实测）。这里锁住「重置后必须能重新标脏」的口径。
    #[test]
    fn reenable_after_disable_marks_everything_dirty_again() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "已有数据", None, None).unwrap();
        crate::repo::note::create(&conn, "已有笔记").unwrap();

        // 首次开启：全量标脏，随后推送完成
        let first = mark_all_dirty_if_first_push(&conn).unwrap();
        assert_eq!(first, 2);
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        assert_eq!(mark_all_dirty_if_first_push(&conn).unwrap(), 0, "标记已存在，不重复标脏");

        // 模拟 sync_disable 的重置动作（口径与 commands::sync_disable 保持一致）
        for k in [META_SPACE, META_DEVICE, META_PULL_SEQ, META_INITIAL_PUSHED] {
            repo::meta_del(&conn, k).unwrap();
        }
        conn.execute("DELETE FROM sync_outbox", []).unwrap();

        // 重新开启（新空间）：必须重新全量标脏，否则新空间永远收不到存量数据
        let again = mark_all_dirty_if_first_push(&conn).unwrap();
        assert_eq!(again, 2, "重新开启必须重新全量标脏（否则云端永远空着）");
    }

    /// 「AI 记忆」文件夹里的笔记不参与云同步（2027-01-01）：
    /// - 从未同步过的记忆笔记即使混进 outbox upsert 也被跳过（清 outbox）；
    /// - 曾同步过的记忆笔记混进 upsert 时转成 delete（清云端副本，本地保留）；
    /// - 从 AI 记忆移出的笔记重新同步：清墓碑并把戳提到墓碑之后，LWW 才能覆盖云端墓碑。
    #[test]
    fn build_push_items_handles_memory_notes() {
        use crate::repo::note::{self, MEMORY_FOLDER};
        let conn = db::init_in_memory().unwrap();
        let mem = crate::repo::note_folder::builtin_id_by_name(&conn, MEMORY_FOLDER).unwrap().unwrap();
        let key = keys();

        // 1) 从未同步过的记忆笔记：outbox 里即便有 upsert 也跳过
        let never = note::create_in(&conn, "记忆-从未同步", "x", Some(mem), "").unwrap();
        conn.execute(
            "INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('note', ?1, 'upsert', NULL)
             ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert'",
            params![never.id],
        )
        .unwrap();
        let batch = build_push_items(&conn, &key, 100, PUSH_BATCH_BYTES).unwrap();
        assert!(batch.items.is_empty(), "从未同步过的记忆笔记不该被推");
        assert_eq!(batch.skipped.len(), 1);
        assert_eq!(batch.skipped[0].rowid, never.id);

        // 2) 曾同步过的记忆笔记：upsert 转 delete
        let synced = note::create(&conn, "普通-曾同步").unwrap();
        repo::ensure_uids(&conn).unwrap();
        let uid = uid_of_row(&conn, "note", synced.id).unwrap();
        conn.execute(
            "INSERT INTO sync_schema_rev(entity, uid, rev) VALUES ('note', ?1, 1)",
            params![uid],
        )
        .unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        note::set_folder(&conn, synced.id, Some(mem)).unwrap(); // 触发器写 delete
        // 模拟文件夹移动 / 标签触发把它的 outbox 条目变回 upsert
        conn.execute(
            "INSERT INTO sync_outbox(entity, rowid_ref, op, uid) VALUES ('note', ?1, 'upsert', NULL)
             ON CONFLICT(entity, rowid_ref) DO UPDATE SET op = 'upsert'",
            params![synced.id],
        )
        .unwrap();
        let batch = build_push_items(&conn, &key, 100, PUSH_BATCH_BYTES).unwrap();
        assert_eq!(batch.items.len(), 1, "曾同步过的记忆笔记要发 delete 清云端");
        assert_eq!(batch.consumed[0].op, "delete");
        assert_eq!(batch.consumed[0].uid.as_deref(), Some(uid.as_str()));
        assert!(repo::tombstone_get(&conn, "note", &uid).unwrap().is_some());
        assert!(note::get(&conn, synced.id).is_ok(), "本地记忆笔记保留");

        // 3) 从 AI 记忆移出：清墓碑、提戳、正常推 upsert
        note::set_folder(&conn, synced.id, None).unwrap();
        let ts = repo::tombstone_get(&conn, "note", &uid).unwrap().unwrap();
        let batch = build_push_items(&conn, &key, 100, PUSH_BATCH_BYTES).unwrap();
        assert_eq!(batch.items.len(), 1, "移出 AI 记忆后要重新上云");
        assert_eq!(batch.consumed[0].op, "upsert");
        assert!(repo::tombstone_get(&conn, "note", &uid).is_err(), "重新同步后墓碑应清掉");
        let bumped: i64 = conn
            .query_row("SELECT sync_updated_at FROM notes WHERE id = ?1", params![synced.id], |r| r.get(0))
            .unwrap();
        assert!(bumped > ts, "sync_updated_at 必须晚于墓碑，LWW 才能覆盖云端墓碑（bumped={bumped}, ts={ts}）");
    }
}
