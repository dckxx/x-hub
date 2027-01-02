//! 业务行 ⇄ 明文载荷（docs/sync-protocol.md §5）。
//!
//! 规则：
//! - 字段名与桌面 `models.rs` 逐字一致（snake_case）；时间在载荷里一律 ms。
//! - 本地专有字段（`id` / `version` / `remind_fired` / `remind_notify_mode`）**不进载荷**——
//!   它们是单机状态，同步会把一台设备的通知状态强加给另一台。
//! - `x` 对象存手机专有键的透传缓存（sync_x 表）：构建载荷时并入，应用载荷时回存。
//! - 应用远端载荷必须发生在引擎的 guard 事务内（本模块不再自己开关 guard）。
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::db::{format_local_ts_ms, parse_local_ts_ms};
use crate::models::{Note, Resource, Snippet, Todo};
use crate::sync::engine::SCHEMA_REV;
use crate::sync::repo;

/// 应用远端载荷的结果（引擎据此决定是否延迟重试子待办）
#[derive(Debug, PartialEq)]
pub enum ApplyOutcome {
    Inserted,
    Updated,
    /// 远端是墓碑：本地行已删/未建，只留墓碑
    Tombstoned,
    /// 载荷指向速记「AI 记忆」文件夹（或本地同 uid 行就在 AI 记忆里）：不参与云同步，整条忽略
    /// （不落库、不删本地记忆笔记；2027-01-01 用户要求 AI 记忆不上云）
    Ignored,
    /// parent_uid 指向的父行本地还没有（引擎排完父再试一次）
    Deferred,
}

// ---------------- x 透传 ----------------

fn x_get(conn: &Connection, entity: &str, uid: &str) -> Value {
    let raw: Option<String> = conn
        .query_row("SELECT json FROM sync_x WHERE entity = ? AND uid = ?", params![entity, uid], |r| r.get(0))
        .ok();
    raw.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| json!({}))
}

fn x_put(conn: &Connection, entity: &str, uid: &str, x: &Value) {
    let json = x.to_string();
    conn.execute(
        "INSERT INTO sync_x (entity, uid, json) VALUES (?, ?, ?)
         ON CONFLICT(entity, uid) DO UPDATE SET json = excluded.json",
        params![entity, uid, json],
    )
    .ok(); // x 是尽力而为的透传缓存，写失败不应中断同步
}

// ---------------- 时间换算 ----------------

fn ts_text(ms: Value) -> Option<String> {
    ms.as_i64().map(format_local_ts_ms)
}

fn ts_ms(text: &str) -> Value {
    parse_local_ts_ms(text).map(|v| json!(v)).unwrap_or(Value::Null)
}

/// 载荷里该写哪个 `updated_at`：**以信封口径为准**。
///
/// 背景（2026-12-06 实测分叉 659ms）：引擎用 `sync_updated_at` 作为信封时间戳
/// （LWW 依据 + 进 AEAD 的 AAD），而各 `*_payload` 过去直接写业务列的 `updated_at`。
/// 这两个值会分叉：信封戳是整数 ms（触发器写入，且严格单调 +1），业务列是文本 ms；
/// 旧触发器还会在只改本地专有列时推进信封戳（2026-12-21 已改为 `AFTER UPDATE OF
/// <同步列>`，本地列不再推进，见 db.rs）。
///
/// 分叉的后果：对端用 `信封值` 解密（AAD 校验通过），却把 `载荷值` 写进本地
/// `sync_updated_at`——于是同一份数据在两台设备上的 LWW 时间戳不一致，
/// 多设备下会来回「谁更新」抖动。
///
/// 因此这里统一取 `sync_updated_at`（回退解析 `updated_at` 文本，与 `row_sync_ms`
/// 同一优先级）。业务展示用的 `updated_at` 列保持原语义、不受影响。
fn payload_updated_at(conn: &Connection, entity: &str, rowid: i64, fallback_text: &str) -> Value {
    let Some(table) = super::table_of(entity) else {
        return ts_ms(fallback_text);
    };
    let ms: Option<Option<i64>> = conn
        .query_row(
            &format!("SELECT sync_updated_at FROM {table} WHERE id = ?1"),
            params![rowid],
            |r| r.get(0),
        )
        .ok();
    match ms {
        // 有 envelope 值就用它
        Some(Some(v)) => json!(v),
        // 行存在但还没被触发过：回退解析业务列
        Some(None) => ts_ms(fallback_text),
        // 行读不到（不应发生）：回退业务列，绝不写 Null（接收侧要求它是 i64）
        None => ts_ms(fallback_text),
    }
}

// ---------------- Todo ----------------

/// 待办标签快照：桌面 todo_tags/todo_tag_links ↔ [{name,color}]
///
/// 读失败（DB 异常）返回 **Null**（= 载荷里省略这个键），而不是空数组：
/// 接收侧把「空数组」解释为「这条待办现在没有标签」，会先清空再重建——
/// 读失败时发一份空数组，等于让对端把用户已有的标签删光。
/// Null 语义是「我不知道」，接收侧据此跳过标签处理。
fn todo_tags_read(conn: &Connection, todo_id: i64) -> Value {
    let mut stmt = match conn.prepare(
        "SELECT t.name, t.color FROM todo_tags t
           JOIN todo_tag_links l ON l.tag_id = t.id
          WHERE l.todo_id = ? ORDER BY t.name",
    ) {
        Ok(s) => s,
        Err(e) => {
            log::warn!("[云同步] 读待办标签失败（载荷将省略 tags 键）: {e}");
            return Value::Null;
        }
    };
    // 逐行读错同样返回 Null（整份标签不可信），不返回「读到几行算几行」的半截清单
    let mut tags: Vec<Value> = Vec::new();
    match stmt.query_map(params![todo_id], |r| {
        Ok(json!({ "name": r.get::<_, String>(0)?, "color": r.get::<_, String>(1)? }))
    }) {
        Ok(rows) => {
            for r in rows {
                match r {
                    Ok(v) => tags.push(v),
                    Err(e) => {
                        log::warn!("[云同步] 读待办标签行失败（载荷将省略 tags 键）: {e}");
                        return Value::Null;
                    }
                }
            }
        }
        Err(e) => {
            log::warn!("[云同步] 查待办标签失败（载荷将省略 tags 键）: {e}");
            return Value::Null;
        }
    }
    Value::Array(tags)
}

/// 接收侧写回待办标签：全量替换本条的关联（先清后建，与对端的「标签快照」语义一致）。
///
/// 颜色口径（2026-12-22 修「只改颜色对端不更新」）：同名标签命中时，载荷**带非空 color**
/// 才更新 `todo_tags.color`——标签是全局对象，一条待办的快照改了它的颜色，对端理应跟上；
/// 载荷缺 color 键（旧客户端）或 color 为空串（未设色 / 默认色，如小程序没改过色的标签）
/// 则不动，免得把用户在本地挑好的颜色冲成默认值。
fn todo_tags_write(conn: &Connection, todo_id: i64, tags: &Value) {
    // 先记下这条待办原先挂的标签名：写完新关联后只清理「这次被换掉的旧名」里已无任何
    // 关联的标签（对端改名后旧名残留）。**不能全表删零关联标签**——用户刚建还没用、
    // 或删掉最后一条待办后留下的标签定义都是合法数据（repo::todo_tag 的测试明确保留它们）。
    let old_names: Vec<String> = match conn.prepare(
        "SELECT t.name FROM todo_tags t JOIN todo_tag_links l ON l.tag_id = t.id WHERE l.todo_id = ?1",
    ) {
        Ok(mut stmt) => stmt
            .query_map(params![todo_id], |r| r.get(0))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    conn.execute("DELETE FROM todo_tag_links WHERE todo_id = ?1", params![todo_id]).ok();
    for t in tags.as_array().unwrap_or(&vec![]) {
        let (name, color) = match (t.get("name").and_then(Value::as_str), t.get("color").and_then(Value::as_str)) {
            (Some(n), c) => (n, c.unwrap_or("")),
            _ => continue,
        };
        let incoming_color: Option<&str> = t.get("color").and_then(Value::as_str);
        let existing: Option<i64> = conn
            .query_row("SELECT id FROM todo_tags WHERE name = ?1", params![name], |r| r.get(0))
            .ok();
        let tag_id = match existing {
            Some(id) => {
                // 空串 = 未设色 / 默认色（小程序没改过色的标签会这么发）：不覆盖本地自选颜色
                if let Some(color) = incoming_color.filter(|c| !c.is_empty()) {
                    conn.execute("UPDATE todo_tags SET color = ?2 WHERE id = ?1", params![id, color]).ok();
                }
                id
            }
            None => {
                if conn
                    .execute("INSERT INTO todo_tags (name, color) VALUES (?1, ?2)", params![name, color])
                    .is_err()
                {
                    continue;
                }
                conn.last_insert_rowid()
            }
        };
        conn.execute(
            "INSERT OR IGNORE INTO todo_tag_links (todo_id, tag_id) VALUES (?1, ?2)",
            params![todo_id, tag_id],
        )
        .ok();
    }
    for name in old_names {
        if let Err(e) = conn.execute(
            "DELETE FROM todo_tags WHERE name = ?1 AND id NOT IN (SELECT tag_id FROM todo_tag_links)",
            params![name],
        ) {
            log::warn!("[云同步] 清理被换掉的旧待办标签失败: {name} {e}");
        }
    }
}

/// 笔记标签写入（find-or-create 到 `tags` 表 + `note_tags` 关联）。
/// 载荷里标签是名字数组（桌面 tags 表没有颜色）；手机端若传对象形态也认。
/// ⚠️ 只在载荷**带 tags 键**时调用——旧载荷/精简载荷不带这个键，不能当成「标签被清空」。
fn note_tags_write(conn: &Connection, note_id: i64, tags: &Value) {
    // 同待办侧：只清理这条笔记这次被换掉的旧标签名里、已无任何关联的非内置标签，
    // 不碰与本次应用无关的零关联标签（用户建好还没用、或删掉最后一条笔记后留下的定义）。
    let old_names: Vec<String> = match conn.prepare(
        "SELECT t.name FROM tags t JOIN note_tags l ON l.tag_id = t.id WHERE l.note_id = ?1",
    ) {
        Ok(mut stmt) => stmt
            .query_map(params![note_id], |r| r.get(0))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    conn.execute("DELETE FROM note_tags WHERE note_id = ?1", params![note_id]).ok();
    for t in tags.as_array().unwrap_or(&vec![]) {
        let name = t
            .as_str()
            .map(str::to_owned)
            .or_else(|| t.get("name").and_then(Value::as_str).map(str::to_owned));
        let Some(name) = name else { continue };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let existing: Option<i64> = conn
            .query_row("SELECT id FROM tags WHERE name = ?1", params![name], |r| r.get(0))
            .ok();
        let tag_id = match existing {
            Some(id) => id,
            None => {
                if conn.execute("INSERT INTO tags (name) VALUES (?1)", params![name]).is_err() {
                    continue;
                }
                conn.last_insert_rowid()
            }
        };
        conn.execute(
            "INSERT OR IGNORE INTO note_tags (note_id, tag_id) VALUES (?1, ?2)",
            params![note_id, tag_id],
        )
        .ok();
    }
    for name in old_names {
        if let Err(e) = conn.execute(
            "DELETE FROM tags WHERE name = ?1 AND builtin = 0 AND id NOT IN (SELECT tag_id FROM note_tags)",
            params![name],
        ) {
            log::warn!("[云同步] 清理被换掉的旧笔记标签失败: {name} {e}");
        }
    }
}


/// 本地待办 → 明文载荷
pub fn todo_payload(conn: &Connection, t: &Todo) -> String {
    let uid: Option<String> = conn
        .query_row("SELECT sync_uid FROM todos WHERE id = ?1", params![t.id], |r| r.get(0))
        .ok();
    let uid = uid.unwrap_or_default();
    let parent_uid: Option<String> = t
        .parent_id
        .and_then(|pid| conn.query_row("SELECT sync_uid FROM todos WHERE id = ?1", params![pid], |r| r.get(0)).ok());
    let fields = json!({
        "title": t.title,
        "done": t.done,
        "priority": t.priority,
        // 四象限归置（v0.9.14）：随待办同步；老版本客户端按未知字段忽略
        "quadrant": t.quadrant,
        "created_at": ts_ms(&t.created_at),
        "updated_at": payload_updated_at(conn, "todo", t.id, &t.updated_at),
        "completed_at": t.completed_at.as_deref().map(ts_ms).unwrap_or(Value::Null),
        "due_at": t.due_at.map(|v| json!(v)).unwrap_or(Value::Null),
        "remind_at": t.remind_at.map(|v| json!(v)).unwrap_or(Value::Null),
        "parent_uid": parent_uid,
        "sort_order": t.sort_order,
        "description": t.description,
        "pinned": t.pinned,
        "repeat_mode": t.repeat_mode,
        "repeat_every": t.repeat_every,
        "repeat_unit": t.repeat_unit,
        "repeat_weekdays": t.repeat_weekdays,
        "repeat_month_day": t.repeat_month_day,
        "repeat_month_nth": t.repeat_month_nth,
        "repeat_end_mode": t.repeat_end_mode,
        "repeat_end_at": t.repeat_end_at,
        "repeat_count": t.repeat_count,
        "repeat_done_count": t.repeat_done_count,
        "repeat_last_done_at": t.repeat_last_done_at.as_deref().map(ts_ms).unwrap_or(Value::Null),
        "tags": todo_tags_read(conn, t.id),
    });
    let payload = json!({
        "v": SCHEMA_REV,
        "kind": "todo",
        "uid": uid,
        "fields": fields,
        "x": x_get(conn, "todo", &uid),
    });
    payload.to_string()
}

/// 远端待办载荷 → 本地行（调用方已保证 LWW 胜出且处于 guard 事务）
pub fn apply_todo(conn: &Connection, payload: &Value) -> Result<ApplyOutcome, String> {
    let uid = payload["uid"].as_str().ok_or("载荷缺 uid")?;
    let fields = &payload["fields"];
    let remote_ms = fields.get("updated_at").and_then(Value::as_i64).ok_or("载荷缺 updated_at")?;
    let deleted_ms = fields.get("deleted_at").and_then(Value::as_i64);
    let updated_text = format_local_ts_ms(remote_ms);

    let parent_id: Option<i64> = match fields.get("parent_uid").and_then(Value::as_str) {
        Some(puid) if !puid.is_empty() => {
            match conn.query_row("SELECT id FROM todos WHERE sync_uid = ?1", params![puid], |r| r.get(0)) {
                Ok(id) => Some(id),
                Err(_) => return Ok(ApplyOutcome::Deferred),
            }
        }
        _ => None,
    };

    if deleted_ms.is_some() {
        // 远端墓碑：删本地行（触发器被 guard 静默），墓碑显式记录
        conn.execute("DELETE FROM todos WHERE sync_uid = ?1", params![uid]).map_err(|e| e.to_string())?;
        repo::tombstone_add(conn, "todo", uid, deleted_ms.unwrap_or(remote_ms)).map_err(|e| e.to_string())?;
        return Ok(ApplyOutcome::Tombstoned);
    }

    let existing: Option<i64> = conn
        .query_row("SELECT id FROM todos WHERE sync_uid = ?1", params![uid], |r| r.get(0))
        .ok();
    let val = |k: &str| fields.get(k).cloned().unwrap_or(Value::Null);
    let opt_i64 = |k: &str| val(k).as_i64();
    let opt_text = |k: &str| val(k).as_str().map(str::to_owned);
    let created_text = ts_text(val("created_at")).unwrap_or_else(|| updated_text.clone());
    let repeat_last = ts_text(val("repeat_last_done_at"));

    if let Some(id) = existing {
        // ⚠️ quadrant 必须按「载荷有没有这个键」分别处理，不能统一 unwrap_or(4)：
        // 小程序端没有四象限概念（它用 x.important 表达「重要」维度），它推上来的载荷
        // 里根本没有 quadrant 键。旧实现用 unwrap_or(4) 兜底，等于「手机碰一次待办，
        // 桌面辛苦拖出来的四象限归置被重置成不重要·不紧急」——这是静默数据丢失。
        // 现在的口径：键存在 → 采用；键缺失 → 该列原样不动。
        let quadrant_patch = match val("quadrant").as_i64() {
            Some(q) => format!("quadrant={q}, "),
            None => String::new(),
        };
        conn.execute(
            &format!(
                "UPDATE todos SET title=?1, done=?2, priority=?3, {quadrant_patch}created_at=?4,
                   updated_at=?5, completed_at=?6, due_at=?7, remind_at=?8, parent_id=?9,
                   sort_order=?10, description=?11, pinned=?12, repeat_mode=?13, repeat_every=?14,
                   repeat_unit=?15, repeat_weekdays=?16, repeat_month_day=?17, repeat_month_nth=?18,
                   repeat_end_mode=?19, repeat_end_at=?20, repeat_count=?21, repeat_done_count=?22,
                   repeat_last_done_at=?23, sync_updated_at=?24
                 WHERE id=?25"
            ),
            params![
                val("title").as_str().unwrap_or(""),
                val("done").as_bool().unwrap_or(false) as i64,
                val("priority").as_i64().unwrap_or(0),
                created_text,
                updated_text,
                ts_text(val("completed_at")),
                opt_i64("due_at"),
                opt_i64("remind_at"),
                parent_id,
                val("sort_order").as_i64(),
                val("description").as_str().unwrap_or(""),
                val("pinned").as_bool().unwrap_or(false) as i64,
                val("repeat_mode").as_str().unwrap_or("once"),
                opt_i64("repeat_every"),
                opt_text("repeat_unit"),
                opt_i64("repeat_weekdays"),
                opt_i64("repeat_month_day"),
                opt_i64("repeat_month_nth"),
                opt_text("repeat_end_mode"),
                opt_i64("repeat_end_at"),
                opt_i64("repeat_count"),
                val("repeat_done_count").as_i64().unwrap_or(0),
                repeat_last,
                remote_ms,
                id,
            ],
        )
        .map_err(|e| e.to_string())?;
        // ⚠️ 只在载荷**带 tags 键**时才写标签（与 note_tags_write 同口径）。
        // todo_tags_write 的第一步是 `DELETE ... WHERE todo_id = ?`，无条件调用时
        // 「载荷缺这个键」会被当成「这条待办现在没有标签」——手机端只要没给某条待办
        // 打过标签（空数组）或字段缺失，就会把桌面上已有的标签清空。
        // 这是静默数据丢失，且与 quadrant 那个 bug 同源（缺键 ≠ 清空）。
        if let Some(tags) = fields.get("tags") {
            todo_tags_write(conn, id, tags);
        }
        if let Some(x) = payload.get("x") { x_put(conn, "todo", uid, x); }
        return Ok(ApplyOutcome::Updated);
    }

    conn.execute(
        "INSERT INTO todos (title, done, priority, quadrant, created_at, updated_at, completed_at, due_at, remind_at,
           parent_id, sort_order, description, pinned, repeat_mode, repeat_every, repeat_unit, repeat_weekdays,
           repeat_month_day, repeat_month_nth, repeat_end_mode, repeat_end_at, repeat_count, repeat_done_count,
           repeat_last_done_at, sync_uid, sync_updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26)",
        params![
            val("title").as_str().unwrap_or(""),
            val("done").as_bool().unwrap_or(false) as i64,
            val("priority").as_i64().unwrap_or(0),
            val("quadrant").as_i64().unwrap_or(4),
            created_text,
            updated_text,
            ts_text(val("completed_at")),
            opt_i64("due_at"),
            opt_i64("remind_at"),
            parent_id,
            val("sort_order").as_i64(),
            val("description").as_str().unwrap_or(""),
            val("pinned").as_bool().unwrap_or(false) as i64,
            val("repeat_mode").as_str().unwrap_or("once"),
            opt_i64("repeat_every"),
            opt_text("repeat_unit"),
            opt_i64("repeat_weekdays"),
            opt_i64("repeat_month_day"),
            opt_i64("repeat_month_nth"),
            opt_text("repeat_end_mode"),
            opt_i64("repeat_end_at"),
            opt_i64("repeat_count"),
            val("repeat_done_count").as_i64().unwrap_or(0),
            repeat_last,
            uid,
            remote_ms,
        ],
    )
    .map_err(|e| e.to_string())?;
    let id = conn.last_insert_rowid();
    // 插入路径同样只看「载荷有没有这个键」：没有就不建关联（新行本来也无标签可保）
    if let Some(tags) = fields.get("tags") {
        todo_tags_write(conn, id, tags);
    }
    if let Some(x) = payload.get("x") { x_put(conn, "todo", uid, x); }
    Ok(ApplyOutcome::Inserted)
}

// ---------------- Note ----------------

/// 文件夹路径 ↔ id（`工作/项目` 形式；逐级 find-or-create，删除语义不在此处理）
fn folder_path_of(conn: &Connection, folder_id: Option<i64>) -> Option<String> {
    let mut names: Vec<String> = Vec::new();
    let mut cur = folder_id;
    while let Some(fid) = cur {
        let row: Option<(String, Option<i64>)> = conn
            .query_row("SELECT name, parent_id FROM note_folders WHERE id = ?1", params![fid], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .ok();
        match row {
            Some((name, parent)) => {
                names.push(name);
                cur = parent;
            }
            None => break,
        }
    }
    if names.is_empty() { None } else { names.reverse(); Some(names.join("/")) }
}

fn folder_id_of_path(conn: &Connection, path: &str) -> Option<i64> {
    let mut parent: Option<i64> = None;
    for seg in path.split('/').filter(|s| !s.is_empty()) {
        let found: Option<i64> = match parent {
            Some(pid) => conn
                .query_row("SELECT id FROM note_folders WHERE name = ?1 AND parent_id = ?2", params![seg, pid], |r| r.get(0))
                .ok(),
            None => conn
                .query_row("SELECT id FROM note_folders WHERE name = ?1 AND parent_id IS NULL", params![seg], |r| r.get(0))
                .ok(),
        };
        parent = match found {
            Some(id) => Some(id),
            None => {
                conn.execute("INSERT INTO note_folders (name, parent_id) VALUES (?1, ?2)", params![seg, parent]).ok()?;
                Some(conn.last_insert_rowid())
            }
        };
    }
    parent
}

/// 本地笔记 → 明文载荷
pub fn note_payload(conn: &Connection, n: &Note) -> String {
    let uid: Option<String> = conn
        .query_row("SELECT sync_uid FROM notes WHERE id = ?1", params![n.id], |r| r.get(0))
        .ok();
    let uid = uid.unwrap_or_default();
    let deleted_ms = n.deleted_at.as_deref().and_then(parse_local_ts_ms);
    let tags: Vec<String> = {
        // 读失败按空标签处理（标签是附属信息，不能因此让整条记录推不出去）
        match conn.prepare(
            "SELECT t.name FROM tags t JOIN note_tags l ON l.tag_id = t.id WHERE l.note_id = ?1 ORDER BY t.name",
        ) {
            Ok(mut stmt) => stmt
                .query_map(params![n.id], |r| r.get(0))
                .map(|rows| rows.filter_map(|r| r.ok()).collect())
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    };
    // x 透传缓存 + 本端算出的图片资产清单。
    // 资产清单每次按当前正文重算（不写回 sync_x）：它必须永远与 content 一致，
    // 缓存反而会出现「图片删了清单还留着」的脏数据。
    let mut x = x_get(conn, "note", &uid);
    if let Value::Object(map) = &mut x {
        match super::assets::assets_x_value(&n.content) {
            Value::Null => {
                map.remove(super::assets::ASSETS_X_KEY);
            }
            ids => {
                map.insert(super::assets::ASSETS_X_KEY.to_string(), ids);
            }
        }
    }
    let payload = json!({
        "v": SCHEMA_REV,
        "kind": "note",
        "uid": uid,
        "fields": {
            "title": n.title,
            "content": n.content,
            "created_at": ts_ms(&n.created_at),
            "updated_at": payload_updated_at(conn, "note", n.id, &n.updated_at),
            "deleted_at": deleted_ms,
            "folder": folder_path_of(conn, n.folder_id),
            "tags": tags,
            "source_url": n.source_url,
            "icon": n.icon,
            "sort_order": n.sort_order,
            // 笔记形态（text / sheet）：不带它的话远端一律按 text 落库，
            // 表格笔记会在对端退化成「正文只有 xhub-sheet: 协议 URL」的文本笔记
            "kind": n.kind,
        },
        "x": x,
    });
    payload.to_string()
}

/// 远端笔记载荷 → 本地行
pub fn apply_note(conn: &Connection, payload: &Value) -> Result<ApplyOutcome, String> {
    let uid = payload["uid"].as_str().ok_or("载荷缺 uid")?;
    let fields = &payload["fields"];
    let remote_ms = fields.get("updated_at").and_then(Value::as_i64).ok_or("载荷缺 updated_at")?;
    let deleted_ms = fields.get("deleted_at").and_then(Value::as_i64);
    let updated_text = format_local_ts_ms(remote_ms);
    let val = |k: &str| fields.get(k).cloned().unwrap_or(Value::Null);

    // 「AI 记忆」文件夹不参与云同步（2027-01-01）：远端载荷的 folder 指向 AI 记忆子树 → 忽略
    // （不建文件夹、不落库、不删本地记忆笔记）；本地同 uid 行本身就在 AI 记忆里 → 也忽略，
    // 防止旧设备推来的普通载荷把本地记忆笔记覆盖或移出、或墓碑把它删掉。
    if fields.get("folder").and_then(Value::as_str).is_some_and(|p| path_targets_memory(conn, p)) {
        return Ok(ApplyOutcome::Ignored);
    }
    if let Some(id) = conn.query_row("SELECT id FROM notes WHERE sync_uid = ?1", params![uid], |r| r.get::<_, i64>(0)).ok() {
        let folder: Option<i64> = conn
            .query_row("SELECT folder_id FROM notes WHERE id = ?1", params![id], |r| Ok(r.get::<_, Option<i64>>(0)?))
            .ok()
            .flatten();
        if note_is_memory(conn, folder) {
            return Ok(ApplyOutcome::Ignored);
        }
    }

    if deleted_ms.is_some() {
        conn.execute("DELETE FROM notes WHERE sync_uid = ?1", params![uid]).map_err(|e| e.to_string())?;
        repo::tombstone_add(conn, "note", uid, deleted_ms.unwrap_or(remote_ms)).map_err(|e| e.to_string())?;
        return Ok(ApplyOutcome::Tombstoned);
    }

    let existing: Option<i64> = conn
        .query_row("SELECT id FROM notes WHERE sync_uid = ?1", params![uid], |r| r.get(0))
        .ok();
    // 区分「缺键」与「显式 null」（与 apply_bookmark 的 category/description 同一哨兵口径）：
    //   · 缺键 = 对端不掌握这个字段（旧载荷 / 还没建模 folder 的小程序版本）→ 保留本地 folder_id
    //   · 显式 null / 空串 = 用户把笔记移出了文件夹 → 移到树根（NULL）
    //   · 路径串 = 移到该路径（缺失的文件夹按需补建）
    // 旧实现 `val("folder").as_str()` 对缺键与 null 都得 None、一律写 NULL——
    // 旧设备只要推一次标题改动，桌面端精心整理的文件夹归属就被抹成「未归类」。
    let folder_id: Option<Option<i64>> = match fields.get("folder") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(v.as_str().and_then(|p| folder_id_of_path(conn, p))),
    };
    let opt_text = |k: &str| val(k).as_str().map(str::to_owned);
    let created_text = ts_text(val("created_at")).unwrap_or_else(|| updated_text.clone());
    // 形态只认 text / sheet，其余（旧载荷缺字段）按 text
    let kind = match val("kind").as_str() {
        Some("sheet") => "sheet",
        _ => "text",
    };

    if let Some(id) = existing {
        // folder_id 用哨兵开关：带 ?5=1 才改写。不能写成 `CASE WHEN ?5 IS NULL`——
        // 那会把「显式移到根」（值本身就是 NULL）误判成缺键而保留旧值。
        conn.execute(
            "UPDATE notes SET title=?1, content=?2, created_at=?3, updated_at=?4,
                folder_id=CASE WHEN ?5 = 1 THEN ?6 ELSE folder_id END,
                source_url=?7, deleted_at=NULL, icon=?8, sort_order=?9, kind=?10, sync_updated_at=?11
             WHERE id=?12",
            params![
                val("title").as_str().unwrap_or(""),
                val("content").as_str().unwrap_or(""),
                created_text,
                updated_text,
                folder_id.is_some() as i64,
                folder_id.flatten(),
                opt_text("source_url").unwrap_or_default(),
                opt_text("icon"),
                val("sort_order").as_i64(),
                kind,
                remote_ms,
                id,
            ],
        )
        .map_err(|e| e.to_string())?;
        if let Some(tags) = fields.get("tags") {
            note_tags_write(conn, id, tags);
        }
        if let Some(x) = payload.get("x") { x_put(conn, "note", uid, x); }
        return Ok(ApplyOutcome::Updated);
    }

    conn.execute(
        "INSERT INTO notes (title, content, created_at, updated_at, folder_id, source_url, deleted_at,
           icon, sort_order, kind, sync_uid, sync_updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,NULL,?7,?8,?9,?10,?11)",
        params![
            val("title").as_str().unwrap_or(""),
            val("content").as_str().unwrap_or(""),
            created_text,
            updated_text,
            // 新建行没有「原值」可保留：缺键就是树根
            folder_id.flatten(),
            opt_text("source_url").unwrap_or_default(),
            opt_text("icon"),
            val("sort_order").as_i64(),
            kind,
            uid,
            remote_ms,
        ],
    )
    .map_err(|e| e.to_string())?;
    let new_id = conn.last_insert_rowid();
    if let Some(tags) = fields.get("tags") {
        note_tags_write(conn, new_id, tags);
    }
    if let Some(x) = payload.get("x") { x_put(conn, "note", uid, x); }
    Ok(ApplyOutcome::Inserted)
}

/// 该文件夹是否在速记「AI 记忆」内置文件夹的子树内（含自身）：云同步排除范围。
/// 沿 parent_id 向上找，遇到 `builtin = 1 AND name = 'AI 记忆'` 即命中；防御成环。
pub fn note_is_memory(conn: &Connection, folder_id: Option<i64>) -> bool {
    let mut cur = folder_id;
    let mut hops = 0usize;
    while let Some(fid) = cur {
        hops += 1;
        if hops > 10_000 {
            break;
        }
        let row: Option<(String, Option<i64>, i64)> = conn
            .query_row(
                "SELECT name, parent_id, builtin FROM note_folders WHERE id = ?1",
                params![fid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok();
        match row {
            Some((name, parent, builtin)) => {
                if builtin != 0 && name == crate::repo::note::MEMORY_FOLDER {
                    return true;
                }
                cur = parent;
            }
            None => break,
        }
    }
    false
}

/// 载荷里的 folder 路径是否指向 AI 记忆子树：首段是「AI 记忆」且根级存在同名内置文件夹
fn path_targets_memory(conn: &Connection, path: &str) -> bool {
    let first = path.split('/').next().unwrap_or("");
    if first != crate::repo::note::MEMORY_FOLDER {
        return false;
    }
    conn.query_row(
        "SELECT builtin FROM note_folders WHERE name = ?1 AND parent_id IS NULL LIMIT 1",
        params![first],
        |r| r.get::<_, i64>(0),
    )
    .ok()
    .map(|b| b != 0)
    .unwrap_or(false)
}

// ---------------- Bookmark（书签；业务表 resources 的 kind='web' 行） ----------------

/// 本地书签 → 明文载荷。
///
/// **不同步的字段（重要）**：
/// - `remark`：DPAPI 加密的敏感备注（可能存网页账号密码）。云同步是端到端加密的，
///   但把敏感凭据异机同步等于扩大了泄露面，且小程序端没有"备注"的展示与加密语义。
///   桌面侧保留本机，不随书签走。
/// - `icon`：速达图标是本机提取的 PNG 文件名，小程序的图标是按域名首字母生成的色块，
///   两边形态不同；传过去只会是个打不开的文件名。
/// - `last_launched_at` / `sort_order` / `zone_id` / `args`：分别是本机使用记录、
///   本机排序位、本机分区、启动参数，都与「收藏了这个网址」无关。
pub fn bookmark_payload(conn: &Connection, r: &Resource) -> String {
    let uid: Option<String> = conn
        .query_row("SELECT sync_uid FROM resources WHERE id = ?1", params![r.id], |row| row.get(0))
        .ok();
    let uid = uid.unwrap_or_default();
    json!({
        "v": SCHEMA_REV,
        "kind": "bookmark",
        "uid": uid,
        "fields": {
            "name": r.name,
            "url": r.target,
            // 小类名（resources.category = 小类名；NULL = 未归类）
            "category": r.category,
            "description": r.description,
            "created_at": ts_ms(&r.created_at),
            "updated_at": payload_updated_at(conn, "bookmark", r.id, &r.updated_at),
        },
        "x": x_get(conn, "bookmark", &uid),
    })
    .to_string()
}

/// 远端书签载荷 → 本地 resources 行（kind 恒为 web）。
///
/// 去重口径：sync_uid 优先；找不到时按「同 name + 同 target」认领存量行——
/// 与提示词一致，避免首次同步时桌面已有的网页和手机端已有的书签变成两条重复。
pub fn apply_bookmark(conn: &Connection, payload: &Value) -> Result<ApplyOutcome, String> {
    let uid = payload["uid"].as_str().ok_or("载荷缺 uid")?;
    let fields = &payload["fields"];
    let remote_ms = fields.get("updated_at").and_then(Value::as_i64).ok_or("载荷缺 updated_at")?;
    let deleted_ms = fields.get("deleted_at").and_then(Value::as_i64);
    let updated_text = format_local_ts_ms(remote_ms);
    let val = |k: &str| fields.get(k).cloned().unwrap_or(Value::Null);

    if deleted_ms.is_some() {
        // 先取出图标路径再删行：远端删掉的书签若是某份 favicon 的最后一个引用，顺手清理
        // 文件（与本地删除同一口径，见 repo::resource::purge_icon_if_orphaned；本文件的
        // `repo` 是 sync::repo，数据层要写全路径）
        let icon: Option<String> = conn
            .query_row(
                "SELECT icon FROM resources WHERE sync_uid = ?1 AND kind = 'web'",
                params![uid],
                |r| r.get(0),
            )
            .ok();
        conn.execute("DELETE FROM resources WHERE sync_uid = ?1 AND kind = 'web'", params![uid])
            .map_err(|e| e.to_string())?;
        if let Some(icon) = icon {
            crate::repo::resource::purge_icon_if_orphaned(
                conn,
                &icon,
                &crate::paths::data_root().join("icons"),
            );
        }
        repo::tombstone_add(conn, "bookmark", uid, deleted_ms.unwrap_or(remote_ms))
            .map_err(|e| e.to_string())?;
        return Ok(ApplyOutcome::Tombstoned);
    }

    let name = val("name").as_str().unwrap_or("").to_string();
    let url = val("url").as_str().unwrap_or("").to_string();
    // 空网址的书签没有意义，且会让小程序页面点不动——直接拒收而不是写脏数据
    if url.trim().is_empty() || name.trim().is_empty() {
        return Err("书签载荷缺 name 或 url".into());
    }
    // 区分「缺键」与「显式 null」：
    //   · 缺键 = 对端不掌握这个字段（旧载荷 / 精简载荷）→ 保留本地值
    //   · 显式 null = 用户把分类/说明清空了 → 写 NULL
    // 旧实现 `val(...).as_str().map(...)` 对两者都得到 None，一律写 NULL，
    // 「手机改个名字」就把桌面的分类和说明抹掉了（与 todo tags 同源的静默数据丢失）。
    let category: Option<Option<String>> = match fields.get("category") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(v.as_str().filter(|s| !s.trim().is_empty()).map(str::to_owned)),
    };
    let description: Option<Option<String>> = match fields.get("description") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(v.as_str().map(str::to_owned)),
    };
    let created_text = ts_text(val("created_at")).unwrap_or_else(|| updated_text.clone());

    // 手机端带来的分类名在本端的小类表里可能还不存在：补建一行。
    // 不补建的话资源挂着表里没有的小类名，速达页的小类 chip 是按
    // resource_subcategories 渲染的（Suda.vue 的 subTabs），这条书签在任何 chip
    // 下都筛不出来，用户会以为「同步丢了」。
    if let Some(Some(cat)) = &category {
        ensure_web_subcategory(conn, cat);
    }

    let existing: Option<i64> = conn
        .query_row("SELECT id FROM resources WHERE sync_uid = ?1", params![uid], |r| r.get(0))
        .ok();

    if let Some(id) = existing {
        conn.execute(
            // ?3 / ?5 是「缺键」哨兵：绑 1 = 这条载荷根本没提这个字段 → 保留原列值；
            // 绑 0 = 载荷给了值（可能是 null = 用户清空）→ 用 ?4 / ?6 覆盖。
            // ⚠️ 不能用 `CASE WHEN ?3 IS NULL`——绑的是 0/1 不是 NULL，那个条件永假。
            "UPDATE resources SET name=?1, target=?2,
               category=CASE WHEN ?3 = 1 THEN category ELSE ?4 END,
               description=CASE WHEN ?5 = 1 THEN description ELSE ?6 END,
               created_at=?7, updated_at=?8, sync_updated_at=?9
             WHERE id=?10",
            params![
                name,
                url,
                category.is_none() as i64,     // ?3
                category.clone().flatten(),    // ?4（NULL = 清空）
                description.is_none() as i64,  // ?5
                description.clone().flatten(), // ?6（NULL = 清空）
                created_text,
                updated_text,
                remote_ms,
                id,
            ],
        )
        .map_err(|e| e.to_string())?;
        if let Some(x) = payload.get("x") {
            x_put(conn, "bookmark", uid, x);
        }
        return Ok(ApplyOutcome::Updated);
    }

    // 存量认领：同名字同网址且还没有 uid 的 web 资源
    let twin: Option<i64> = conn
        .query_row(
            "SELECT id FROM resources
              WHERE sync_uid IS NULL AND kind = 'web' AND name = ?1 AND target = ?2
              ORDER BY id LIMIT 1",
            params![name, url],
            |r| r.get(0),
        )
        .ok();
    if let Some(id) = twin {
        conn.execute(
            // 哨兵语义同上：?2 / ?4 绑 1 = 缺键保留原值，绑 0 = 用 ?3 / ?5 覆盖
            "UPDATE resources SET sync_uid=?1,
               category=CASE WHEN ?2 = 1 THEN category ELSE ?3 END,
               description=CASE WHEN ?4 = 1 THEN description ELSE ?5 END,
               created_at=?6, updated_at=?7, sync_updated_at=?8
             WHERE id=?9",
            params![
                uid,
                category.is_none() as i64,
                category.clone().flatten(),
                description.is_none() as i64,
                description.clone().flatten(),
                created_text,
                updated_text,
                remote_ms,
                id,
            ],
        )
        .map_err(|e| e.to_string())?;
        if let Some(x) = payload.get("x") {
            x_put(conn, "bookmark", uid, x);
        }
        return Ok(ApplyOutcome::Updated);
    }

    conn.execute(
        "INSERT INTO resources (kind, name, target, category, description, created_at, updated_at, sync_uid, sync_updated_at)
         VALUES ('web', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            name,
            url,
            category.clone().flatten(),
            description.clone().flatten(),
            created_text,
            updated_text,
            uid,
            remote_ms,
        ],
    )
    .map_err(|e| e.to_string())?;
    if let Some(x) = payload.get("x") {
        x_put(conn, "bookmark", uid, x);
    }
    Ok(ApplyOutcome::Inserted)
}

/// 确保「网页」大类下存在该名字的小类（同名字幂等；建表失败只落日志，不让整条同步失败）。
///
/// 只补 web 大类：书签只对应网页，app/file 不参与同步。
/// 排序位排在末尾（create 内部取 MAX+1），不改动用户已有的默认小类。
fn ensure_web_subcategory(conn: &Connection, name: &str) {
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    let exists: bool = conn
        .query_row(
            "SELECT 1 FROM resource_subcategories WHERE kind = 'web' AND name = ?1",
            params![name],
            |_| Ok(true),
        )
        .unwrap_or(false);
    if exists {
        return;
    }
    if let Err(e) = crate::repo::subcategory::create(conn, "web", name) {
        // DUP = 并发/列表过期导致同名已存在，无害；其它错误也只是少一个 chip，不该中断同步
        log::warn!("[云同步] 补建书签小类「{name}」失败: {e}");
    }
}

// ---------------- Prompt（提示词；业务表 snippets） ----------------

/// 本地提示词 → 明文载荷。
///
/// **不发 copy_count / last_copied_at**：这两个是每台设备自己的使用统计，
/// 同步会把一台机器的复制次数强加给另一台（同 remind_fired 的口径）。
/// 载荷里也没有它们，接收侧自然就不会覆盖——不需要额外的「忽略字段」逻辑。
pub fn prompt_payload(conn: &Connection, p: &Snippet) -> String {
    let uid: Option<String> = conn
        .query_row("SELECT sync_uid FROM snippets WHERE id = ?1", params![p.id], |r| r.get(0))
        .ok();
    let uid = uid.unwrap_or_default();
    let payload = json!({
        "v": SCHEMA_REV,
        "kind": "prompt",
        "uid": uid,
        "fields": {
            "title": p.title,
            "content": p.content,
            "tags": p.tags,
            "is_pinned": p.is_pinned,
            "created_at": ts_ms(&p.created_at),
            "updated_at": payload_updated_at(conn, "prompt", p.id, &p.updated_at),
        },
        "x": x_get(conn, "prompt", &uid),
    });
    payload.to_string()
}

/// 远端提示词载荷 → 本地行。
///
/// 去重口径：按 sync_uid 找行；找不到时再看「同标题 + 同内容」——手机和桌面各自
/// 建过同名同内容的提示词（比如首次同步前的存量）不该变成两条重复条目。
/// 命中存量行时补上 sync_uid 并更新，而不是新插一条。
pub fn apply_prompt(conn: &Connection, payload: &Value) -> Result<ApplyOutcome, String> {
    let uid = payload["uid"].as_str().ok_or("载荷缺 uid")?;
    let fields = &payload["fields"];
    let remote_ms = fields.get("updated_at").and_then(Value::as_i64).ok_or("载荷缺 updated_at")?;
    let deleted_ms = fields.get("deleted_at").and_then(Value::as_i64);
    let updated_text = format_local_ts_ms(remote_ms);
    let val = |k: &str| fields.get(k).cloned().unwrap_or(Value::Null);

    if deleted_ms.is_some() {
        conn.execute("DELETE FROM snippets WHERE sync_uid = ?1", params![uid])
            .map_err(|e| e.to_string())?;
        repo::tombstone_add(conn, "prompt", uid, deleted_ms.unwrap_or(remote_ms))
            .map_err(|e| e.to_string())?;
        return Ok(ApplyOutcome::Tombstoned);
    }

    let title = val("title").as_str().unwrap_or("").to_string();
    let content = val("content").as_str().unwrap_or("").to_string();
    // 标签在载荷里是字符串数组；手机端若传逗号分隔串也认（容错，不强制）
    //
    // ⚠️ 这里必须区分「载荷没这个键」和「载荷给了空数组」：
    //   · 缺键 = 对端不掌握这个字段（旧版客户端 / 精简载荷）→ 保留本地值
    //   · 空数组 = 用户真的把标签全删了 → 清空
    // 旧实现统一 `_ => Vec::new()`，缺键时也把本地标签清空 —— 与 todo 的 tags /
    // quadrant 那个 bug 同源的静默数据丢失（手机上改个标题，桌面辛苦打的标签就没了）。
    let tags: Option<Vec<String>> = match fields.get("tags") {
        Some(Value::Array(arr)) => Some(
            arr.iter()
                .filter_map(|t| {
                    t.as_str()
                        .map(str::to_owned)
                        .or_else(|| t.get("name").and_then(Value::as_str).map(str::to_owned))
                })
                .collect(),
        ),
        Some(Value::String(s)) => Some(
            s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
        ),
        _ => None,
    };
    // 缺键时沿用本地已存的标签串（等价于「这条 UPDATE 不动 tags 列」）
    let tags_encoded: Option<String> = match &tags {
        Some(v) => Some(v.join(",")),
        None => None,
    };
    // is_pinned 同理：缺键 ≠ 取消置顶
    let is_pinned: Option<i64> = fields.get("is_pinned").and_then(Value::as_bool).map(|b| b as i64);
    let created_text = ts_text(val("created_at")).unwrap_or_else(|| updated_text.clone());

    let existing: Option<i64> = conn
        .query_row("SELECT id FROM snippets WHERE sync_uid = ?1", params![uid], |r| r.get(0))
        .ok();

    if let Some(id) = existing {
        // COALESCE 让缺键的列保持原值：参数传 NULL 就等价于「不写这一列」。
        // （tags / is_pinned 是 NOT NULL DEFAULT，COALESCE(NULL, 原值) 即可）
        conn.execute(
            "UPDATE snippets SET title=?1, content=?2,
               tags=COALESCE(?3, tags), is_pinned=COALESCE(?4, is_pinned),
               created_at=?5, updated_at=?6, sync_updated_at=?7
             WHERE id=?8",
            params![
                title,
                content,
                tags_encoded,
                is_pinned,
                created_text,
                updated_text,
                remote_ms,
                id,
            ],
        )
        .map_err(|e| e.to_string())?;
        if let Some(x) = payload.get("x") {
            x_put(conn, "prompt", uid, x);
        }
        return Ok(ApplyOutcome::Updated);
    }

    // 存量去重：同标题同内容且尚未拿到 uid 的行视为同一条（首次同步前后各建过一份的场景）。
    // 只认 sync_uid IS NULL 的行——已有 uid 的是另一条独立记录，不能吞并。
    let twin: Option<i64> = conn
        .query_row(
            "SELECT id FROM snippets
              WHERE sync_uid IS NULL AND title = ?1 AND content = ?2
              ORDER BY id LIMIT 1",
            params![title, content],
            |r| r.get(0),
        )
        .ok();
    if let Some(id) = twin {
        conn.execute(
            "UPDATE snippets SET sync_uid=?1, tags=COALESCE(?2, tags), is_pinned=COALESCE(?3, is_pinned),
               created_at=?4, updated_at=?5, sync_updated_at=?6
             WHERE id=?7",
            params![
                uid,
                tags_encoded,
                is_pinned,
                created_text,
                updated_text,
                remote_ms,
                id,
            ],
        )
        .map_err(|e| e.to_string())?;
        if let Some(x) = payload.get("x") {
            x_put(conn, "prompt", uid, x);
        }
        return Ok(ApplyOutcome::Updated);
    }

    // 新建行没有「本地原值」可保留，缺键时落空标签 / 未置顶（这是唯一允许兜底的场景）
    conn.execute(
        "INSERT INTO snippets (title, content, tags, is_pinned, created_at, updated_at, sync_uid, sync_updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            title,
            content,
            tags_encoded.unwrap_or_default(),
            is_pinned.unwrap_or(0),
            created_text,
            updated_text,
            uid,
            remote_ms,
        ],
    )
    .map_err(|e| e.to_string())?;
    if let Some(x) = payload.get("x") {
        x_put(conn, "prompt", uid, x);
    }
    Ok(ApplyOutcome::Inserted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[test]
    fn todo_payload_apply_roundtrip() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "给花浇水 🌱", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let todo = crate::repo::todo::list(&conn).unwrap().remove(0);
        let payload = todo_payload(&conn, &todo);
        let v: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(v["kind"], "todo");
        assert_eq!(v["fields"]["title"], "给花浇水 🌱");
        assert_eq!(v["fields"]["repeat_mode"], "once");

        // 全新库上应用（模拟对端）：插入行并保持字段一致
        let fresh = db::init_in_memory().unwrap();
        repo::apply_begin(&fresh).unwrap();
        let outcome = apply_todo(&fresh, &v).unwrap();
        repo::apply_end(&fresh).unwrap();
        assert_eq!(outcome, ApplyOutcome::Inserted);

        let round = crate::repo::todo::list(&fresh).unwrap().remove(0);
        assert_eq!(round.title, "给花浇水 🌱");
        assert_eq!(round.repeat_mode, "once");
        assert_eq!(round.priority, todo.priority);
        // 载荷里的 updated_at 取的是**信封口径**（sync_updated_at），不是业务列
        // updated_at —— 见 payload_updated_at 的注释。对端落库后两边都该是信封值。
        let sent_ms = v["fields"]["updated_at"].as_i64().expect("载荷必须带 updated_at");
        assert_eq!(
            crate::db::parse_local_ts_ms(&round.updated_at),
            Some(sent_ms),
            "对端落库的 updated_at 必须等于载荷里的（信封）时间戳"
        );
        let local_env: i64 = conn
            .query_row("SELECT sync_updated_at FROM todos WHERE id = ?1", params![todo.id], |r| r.get(0))
            .unwrap();
        assert_eq!(sent_ms, local_env, "载荷时间戳必须与本地信封时间戳一致（不能分叉）");
        // 触发器被 guard 静默：应用远端不产生新的本地 outbox
        assert_eq!(repo::outbox_list(&fresh, 10).unwrap().len(), 0);
    }

    /// 回归：载荷的 updated_at 必须取信封值，而不是业务列 updated_at。
    ///
    /// 背景（2026-12-06 实测分叉 659ms）：旧触发器对任何 UPDATE 都推进 `sync_updated_at`，
    /// 只改本地专有列（`resource::touch`）时业务列 `updated_at` 不变、信封戳却往前走，
    /// 两者分叉后对端用信封值解密、却把载荷值当新的 LWW 时间戳写库，多设备下反复「谁更新」。
    /// 2026-12-21 起触发器改为 `AFTER UPDATE OF <同步列>`：本地专有列不再推进信封戳，
    /// 所以这里改成用**同步列**（`name`）的编辑来制造「信封 ≠ 业务列」——编辑会同时推
    /// `updated_at` 和 `sync_updated_at`，但两者精度不同（文本 ms vs 整数 ms），仍能验证
    /// 载荷跟随的是信封值。另断言 touch 之后信封戳纹丝不动（本地列不标脏）。
    #[test]
    fn payload_timestamp_follows_envelope_not_business_column() {
        let conn = db::init_in_memory().unwrap();
        let r = crate::repo::resource::create(
            &conn,
            crate::models::ResourceKind::Web,
            "站点",
            "https://a.example",
            None, None, None, None, None, None, None,
        )
        .unwrap();
        repo::ensure_uids(&conn).unwrap();
        // create 的 INSERT 触发器已经把它塞进 outbox 了，先清掉再验证 touch
        repo::outbox_clear(&conn, "bookmark", r.id).unwrap();
        let before: i64 = conn
            .query_row("SELECT sync_updated_at FROM resources WHERE id = ?1", params![r.id], |r| r.get(0))
            .unwrap();
        // touch 只写 last_launched_at（本机统计）：不碰 updated_at，也不该推进信封戳
        std::thread::sleep(std::time::Duration::from_millis(5));
        crate::repo::resource::touch(&conn, r.id).unwrap();
        let after_touch: i64 = conn
            .query_row("SELECT sync_updated_at FROM resources WHERE id = ?1", params![r.id], |r| r.get(0))
            .unwrap();
        assert_eq!(before, after_touch, "本地专有列（last_launched_at）不该推进 sync_updated_at");
        assert_eq!(repo::outbox_list(&conn, 10).unwrap().len(), 0, "touch 不该标脏");

        // 编辑同步列：updated_at 与 sync_updated_at 都推进，载荷必须取信封值
        conn.execute("UPDATE resources SET name = '站点2' WHERE id = ?1", params![r.id]).unwrap();
        let row = crate::repo::resource::get(&conn, r.id).unwrap();
        let payload: Value = serde_json::from_str(&bookmark_payload(&conn, &row)).unwrap();
        let payload_ms = payload["fields"]["updated_at"].as_i64().unwrap();
        let envelope_ms: i64 = conn
            .query_row("SELECT sync_updated_at FROM resources WHERE id = ?1", params![r.id], |r| r.get(0))
            .unwrap();
        assert_eq!(
            payload_ms, envelope_ms,
            "载荷时间戳必须跟随信封（sync_updated_at），否则两端 LWW 判定会分叉"
        );
    }

    #[test]
    fn apply_tombstone_removes_row_and_records() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "会删的", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let todo = crate::repo::todo::list(&conn).unwrap().remove(0);
        let payload: Value = serde_json::from_str(&todo_payload(&conn, &todo)).unwrap();
        let mut tomb = payload.clone();
        tomb["fields"]["deleted_at"] = json!(1_730_000_999_999i64);

        let outcome = apply_todo(&conn, &tomb).unwrap();
        assert_eq!(outcome, ApplyOutcome::Tombstoned);
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM todos", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0, "远端墓碑必须删除本地行");
        let uid = payload["uid"].as_str().unwrap();
        assert_eq!(repo::tombstone_get(&conn, "todo", uid).unwrap(), Some(1_730_000_999_999));
    }

    #[test]
    fn child_defers_until_parent_exists() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "父", None, None).unwrap();
        let parent = crate::repo::todo::list(&conn).unwrap().remove(0);
        crate::repo::todo::create(&conn, "子", Some(parent.id), None).unwrap();
        repo::ensure_uids(&conn).unwrap();

        let child = crate::repo::todo::list(&conn).unwrap().into_iter().find(|t| t.parent_id.is_some()).unwrap();
        let child_payload: Value = serde_json::from_str(&todo_payload(&conn, &child)).unwrap();

        // 空库先来子：父 uid 不存在 → Deferred（绝不落成顶级待办）
        let fresh = db::init_in_memory().unwrap();
        let outcome = apply_todo(&fresh, &child_payload).unwrap();
        assert_eq!(outcome, ApplyOutcome::Deferred);
        let n: i64 = fresh.query_row("SELECT COUNT(*) FROM todos", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "Deferred 不得写入");

        // 父来了之后再应用子：正常插入并接上 parent_id
        let parent_payload: Value = serde_json::from_str(&todo_payload(&conn, &parent)).unwrap();
        repo::apply_begin(&fresh).unwrap();
        assert_eq!(apply_todo(&fresh, &parent_payload).unwrap(), ApplyOutcome::Inserted);
        assert_eq!(apply_todo(&fresh, &child_payload).unwrap(), ApplyOutcome::Inserted);
        repo::apply_end(&fresh).unwrap();
        let linked: Option<i64> = fresh
            .query_row("SELECT t.parent_id FROM todos t JOIN todos p ON p.id = t.parent_id WHERE t.title = '子'", [], |r| r.get(0))
            .ok();
        assert!(linked.is_some(), "子待办必须挂到远端父行上");
    }

    #[test]
    fn note_payload_apply_roundtrip_with_folder() {
        let conn = db::init_in_memory().unwrap();
        let folder = crate::repo::note_folder::create(&conn, "工作/项目", None).map(|f| f.id).ok();
        let note = crate::repo::note::create_in(&conn, "标题", "正文", folder, "").unwrap();
        repo::ensure_uids(&conn).unwrap();
        let payload: Value = serde_json::from_str(&note_payload(&conn, &note)).unwrap();
        assert_eq!(payload["fields"]["folder"], "工作/项目");

        let fresh = db::init_in_memory().unwrap();
        repo::apply_begin(&fresh).unwrap();
        assert_eq!(apply_note(&fresh, &payload).unwrap(), ApplyOutcome::Inserted);
        repo::apply_end(&fresh).unwrap();
        let got = crate::repo::note::list(&fresh).unwrap().remove(0);
        assert_eq!(got.content, "正文");
        assert!(got.folder_id.is_some(), "远端文件夹路径必须在本端落成真实文件夹");
        let fname: String = fresh
            .query_row("SELECT name FROM note_folders WHERE id = ?1", params![got.folder_id.unwrap()], |r| r.get(0))
            .unwrap();
        assert_eq!(fname, "项目");
    }

    /// 载荷缺 `folder` 键时必须**保留**本地 folder_id；显式 null / 空串才是移到根；带路径才移到该路径。
    ///
    /// 背景：旧设备 / 尚未建模 folder 的小程序版本推来的载荷没有这个键，旧实现一律写 NULL，
    /// 「手机改个标题」就把桌面端整理好的文件夹归属抹成未归类。
    #[test]
    fn apply_note_missing_folder_key_keeps_local_folder() {
        let conn = db::init_in_memory().unwrap();
        let work = crate::repo::note_folder::create(&conn, "工作", None).unwrap();
        let life = crate::repo::note_folder::create(&conn, "生活", None).unwrap();
        let note = crate::repo::note::create_in(&conn, "标题", "正文", Some(work.id), "").unwrap();
        repo::ensure_uids(&conn).unwrap();
        let uid = repo::uid_of(&conn, "note", note.id).ok().flatten().unwrap();
        let base_ms: i64 = parse_local_ts_ms(&note.updated_at).unwrap_or(1_700_000_000_000);

        let apply = |extra: Value, ms: i64| -> ApplyOutcome {
            // 基础字段 + 按需塞进 folder 键（extra 为 Null 表示完全不带这个键）
            let mut fields = json!({ "title": "新标题", "content": "新正文", "updated_at": ms });
            if let Some((k, v)) = extra.as_object().and_then(|m| m.keys().next().map(|k| (k.clone(), m[k].clone()))) {
                fields[k] = v;
            }
            let payload = json!({ "v": 1, "kind": "note", "uid": uid, "fields": fields, "x": {} });
            repo::apply_begin(&conn).unwrap();
            let out = apply_note(&conn, &payload).unwrap();
            repo::apply_end(&conn).unwrap();
            out
        };
        let folder_of = |id: i64| -> Option<i64> {
            conn.query_row("SELECT folder_id FROM notes WHERE id = ?1", params![id], |r| r.get(0)).unwrap()
        };

        // ① 缺键（旧载荷）→ 保留「工作」
        assert_eq!(apply(Value::Null, base_ms + 1000), ApplyOutcome::Updated);
        assert_eq!(folder_of(note.id), Some(work.id), "缺 folder 键必须保留本地文件夹归属");
        let title: String = conn.query_row("SELECT title FROM notes WHERE id = ?1", params![note.id], |r| r.get(0)).unwrap();
        assert_eq!(title, "新标题", "其它字段照常更新");

        // ② 显式 null → 移到树根
        assert_eq!(apply(json!({ "folder": Value::Null }), base_ms + 2000), ApplyOutcome::Updated);
        assert_eq!(folder_of(note.id), None, "显式 null = 用户把笔记移出了文件夹");

        // 放回「生活」，再测空串与路径
        conn.execute("UPDATE notes SET folder_id = ?1 WHERE id = ?2", params![life.id, note.id]).unwrap();

        // ③ 空串 → 同样移到树根
        assert_eq!(apply(json!({ "folder": "" }), base_ms + 3000), ApplyOutcome::Updated);
        assert_eq!(folder_of(note.id), None, "空串 = 移到根");

        // ④ 带路径 → 移到该路径，本地没有的文件夹按需补建
        assert_eq!(apply(json!({ "folder": "工作/项目X" }), base_ms + 4000), ApplyOutcome::Updated);
        let got = folder_of(note.id).expect("带路径必须落到文件夹");
        let (name, parent): (String, Option<i64>) = conn
            .query_row("SELECT name, parent_id FROM note_folders WHERE id = ?1", params![got], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(name, "项目X");
        assert_eq!(parent, Some(work.id), "路径按 / 分段，父文件夹复用已有的「工作」");
    }

    /// 新建行（INSERT 路径）没有原值可保留：缺 folder 键就是树根，不能 panic 也不能写错
    #[test]
    fn apply_note_insert_without_folder_key_goes_to_root() {
        let conn = db::init_in_memory().unwrap();
        let payload = json!({
            "v": 1, "kind": "note", "uid": "01NEWWITHOUTFOLDER",
            "fields": { "title": "t", "content": "c", "updated_at": 1_700_000_000_000i64 },
            "x": {},
        });
        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_note(&conn, &payload).unwrap(), ApplyOutcome::Inserted);
        repo::apply_end(&conn).unwrap();
        let got = crate::repo::note::list(&conn).unwrap().remove(0);
        assert_eq!(got.folder_id, None);
    }

    /// 表格笔记的形态与标签必须随载荷过去：形态丢了会在对端退化成文本笔记（正文只剩协议 URL），
    /// 标签丢了等于多端标签静默失配（2026-11-05 修）
    #[test]
    fn note_payload_keeps_kind_and_tags() {
        let conn = db::init_in_memory().unwrap();
        let created = crate::repo::note::create(&conn, "表格").unwrap();
        conn.execute(
            "UPDATE notes SET kind = 'sheet', content = 'xhub-sheet:abc', updated_at = ?1 WHERE id = ?2",
            params!["2030-01-02 03:04:05.000000", created.id],
        )
        .unwrap();
        let tag = crate::repo::tag::create(&conn, "工作").unwrap();
        crate::repo::tag::set_note_tags(&conn, created.id, &[tag.id]).unwrap();
        // 必须从库里重新读：note_payload 的形态取自传入的 Note 结构而不是再查一次
        let note = crate::repo::note::get(&conn, created.id).unwrap();

        let payload: Value = serde_json::from_str(&note_payload(&conn, &note)).unwrap();
        assert_eq!(payload["fields"]["kind"], "sheet");
        assert_eq!(payload["fields"]["tags"][0], "工作");

        let fresh = db::init_in_memory().unwrap();
        repo::apply_begin(&fresh).unwrap();
        assert_eq!(apply_note(&fresh, &payload).unwrap(), ApplyOutcome::Inserted);
        repo::apply_end(&fresh).unwrap();
        let got = crate::repo::note::list(&fresh).unwrap().remove(0);
        assert_eq!(got.kind, "sheet", "形态必须跟着同步");
        assert_eq!(got.content, "xhub-sheet:abc");
        let tags: Vec<String> = {
            let mut stmt = fresh
                .prepare("SELECT t.name FROM tags t JOIN note_tags l ON l.tag_id = t.id WHERE l.note_id = ?1")
                .unwrap();
            let rows = stmt.query_map(params![got.id], |r| r.get(0)).unwrap();
            rows.filter_map(|r| r.ok()).collect()
        };
        assert_eq!(tags, vec!["工作".to_string()], "标签必须跟着同步");

        // 再应用一次同一条记录（走更新路径）：标签要被"重写"，不能叠加也不能被忽略
        let mut payload2 = payload.clone();
        payload2["fields"]["tags"] = json!(["工作", "生活"]);
        payload2["fields"]["updated_at"] = json!(note_updated_ms(&payload) + 5000);
        repo::apply_begin(&fresh).unwrap();
        let _ = apply_note(&fresh, &payload2);
        repo::apply_end(&fresh).unwrap();
        let count: i64 = fresh.query_row("SELECT COUNT(*) FROM note_tags", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 2, "更新路径要按载荷重写标签");
    }

    /// 守卫：不含 quadrant 键的载荷**不得**改动本地四象限归置。
    /// 小程序端没有这个字段（它用 x.important），手机碰一次待办就 reset 是静默数据丢失。
    #[test]
    fn apply_todo_without_quadrant_keeps_local_value() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "重要紧急的事", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let todo = crate::repo::todo::list(&conn).unwrap().remove(0);
        // 本地设为「重要 · 紧急」
        conn.execute("UPDATE todos SET quadrant = 1 WHERE id = ?1", params![todo.id]).unwrap();

        let payload: Value = serde_json::from_str(&todo_payload(&conn, &todo)).unwrap();
        // 模拟小程序载荷：删掉 quadrant 键，更新时间推进
        let mut from_phone = payload.clone();
        from_phone["fields"].as_object_mut().unwrap().remove("quadrant");
        from_phone["fields"]["title"] = json!("手机改过标题");
        from_phone["fields"]["updated_at"] = json!(payload["fields"]["updated_at"].as_i64().unwrap() + 1000);

        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_todo(&conn, &from_phone).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        let after = crate::repo::todo::get(&conn, todo.id).unwrap();
        assert_eq!(after.title, "手机改过标题", "其它字段照常更新");
        assert_eq!(after.quadrant, 1, "缺 quadrant 键时四象限必须原样保留，不能被重置成 4");
    }

    /// 反向守卫：载荷带 quadrant 时必须采纳（否则桌面之间的改动同步不了）
    #[test]
    fn apply_todo_with_quadrant_adopts_it() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "任务", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let todo = crate::repo::todo::list(&conn).unwrap().remove(0);
        let payload: Value = serde_json::from_str(&todo_payload(&conn, &todo)).unwrap();
        let mut from_desktop = payload.clone();
        from_desktop["fields"]["quadrant"] = json!(3);
        from_desktop["fields"]["updated_at"] = json!(payload["fields"]["updated_at"].as_i64().unwrap() + 1000);

        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_todo(&conn, &from_desktop).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();
        assert_eq!(crate::repo::todo::get(&conn, todo.id).unwrap().quadrant, 3);
    }

    /// 提示词往返：标签/置顶跟着走，复制统计**不得**跟着走
    #[test]
    fn prompt_payload_apply_roundtrip() {
        let conn = db::init_in_memory().unwrap();
        let created = crate::repo::snippet::create(
            &conn,
            "翻译助手",
            "把下面内容翻译成英文",
            &["写作".to_string(), "翻译".to_string()],
        )
        .unwrap();
        crate::repo::snippet::toggle_pin(&conn, created.id).unwrap();
        crate::repo::snippet::record_copy(&conn, created.id).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let prompt = crate::repo::snippet::get(&conn, created.id).unwrap();

        let payload: Value = serde_json::from_str(&prompt_payload(&conn, &prompt)).unwrap();
        assert_eq!(payload["kind"], "prompt");
        assert_eq!(payload["fields"]["title"], "翻译助手");
        assert_eq!(payload["fields"]["tags"][1], "翻译");
        assert_eq!(payload["fields"]["is_pinned"], true);
        // 本机使用统计不进载荷（否则会把一台机器的复制次数广播出去）
        assert!(payload["fields"].get("copy_count").is_none(), "复制次数不得同步");
        assert!(payload["fields"].get("last_copied_at").is_none(), "最后复制时间不得同步");

        // 对端应用
        let fresh = db::init_in_memory().unwrap();
        repo::apply_begin(&fresh).unwrap();
        assert_eq!(apply_prompt(&fresh, &payload).unwrap(), ApplyOutcome::Inserted);
        repo::apply_end(&fresh).unwrap();
        let got = crate::repo::snippet::list(&fresh).unwrap().remove(0);
        assert_eq!(got.title, "翻译助手");
        assert_eq!(got.tags, vec!["写作".to_string(), "翻译".to_string()]);
        assert!(got.is_pinned);
        assert_eq!(got.copy_count, 0, "对端复制次数从 0 起算，不继承来源设备");

        // 远端墓碑
        let mut tomb = payload.clone();
        tomb["fields"]["deleted_at"] = json!(1_730_000_999_999i64);
        repo::apply_begin(&fresh).unwrap();
        assert_eq!(apply_prompt(&fresh, &tomb).unwrap(), ApplyOutcome::Tombstoned);
        repo::apply_end(&fresh).unwrap();
        assert!(crate::repo::snippet::list(&fresh).unwrap().is_empty(), "墓碑必须删除提示词");
    }

    /// 守卫：载荷**不带 tags / is_pinned 键**时不得改动本地值（缺键 ≠ 清空）。
    ///
    /// 回归背景（2026-12-06）：`apply_prompt` 旧实现用 `unwrap_or(false)` / 空数组兜底，
    /// 手机推一条精简载荷上来（只带 title/content/updated_at）就把桌面辛苦打的标签、
    /// 置顶状态全抹掉。与 todo 的 quadrant / tags 那个 bug 同源。
    #[test]
    fn apply_prompt_without_tags_or_pinned_keys_keeps_local() {
        let conn = db::init_in_memory().unwrap();
        let made = crate::repo::snippet::create(&conn, "提示词", "原文", &["工作".to_string()]).unwrap();
        crate::repo::snippet::toggle_pin(&conn, made.id).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let uid: String = conn
            .query_row("SELECT sync_uid FROM snippets WHERE id = ?1", params![made.id], |r| r.get(0))
            .unwrap();

        // 精简载荷：没有 tags、没有 is_pinned
        let payload = json!({
            "v": 1, "kind": "prompt", "uid": uid,
            "fields": {
                "title": "提示词",
                "content": "手机改过的正文",
                "updated_at": 2_000_000_000_000i64,
            },
            "x": {},
        });
        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_prompt(&conn, &payload).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        let got = crate::repo::snippet::get(&conn, made.id).unwrap();
        assert_eq!(got.content, "手机改过的正文", "正文照常更新");
        assert_eq!(got.tags, vec!["工作".to_string()], "缺 tags 键不得清空本地标签");
        assert!(got.is_pinned, "缺 is_pinned 键不得取消本地置顶");
    }

    /// 反向守卫：显式给空数组 / false 时必须生效（用户真的清空了）
    #[test]
    fn apply_prompt_with_explicit_empty_values_clears_local() {
        let conn = db::init_in_memory().unwrap();
        let made = crate::repo::snippet::create(&conn, "提示词", "原文", &["工作".to_string()]).unwrap();
        crate::repo::snippet::toggle_pin(&conn, made.id).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let uid: String = conn
            .query_row("SELECT sync_uid FROM snippets WHERE id = ?1", params![made.id], |r| r.get(0))
            .unwrap();

        let payload = json!({
            "v": 1, "kind": "prompt", "uid": uid,
            "fields": {
                "title": "提示词",
                "content": "原文",
                "tags": [],
                "is_pinned": false,
                "updated_at": 2_000_000_000_000i64,
            },
            "x": {},
        });
        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_prompt(&conn, &payload).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        let got = crate::repo::snippet::get(&conn, made.id).unwrap();
        assert!(got.tags.is_empty(), "显式空数组必须清空标签");
        assert!(!got.is_pinned, "显式 false 必须取消置顶");
    }

    /// 守卫：书签载荷缺 category / description 键时不得抹掉本地值。
    /// 手机端只改书签名字时推上来的就是这种精简载荷。
    #[test]
    fn apply_bookmark_without_category_or_description_keeps_local() {
        let conn = db::init_in_memory().unwrap();
        let r = crate::repo::resource::create(
            &conn, crate::models::ResourceKind::Web, "GitHub", "https://github.com",
            Some("开发"), None, None, None, None, None, None,
        )
        .unwrap();
        // 说明字段走 SQL 补（create 的 description 参数位在上面已给 None）
        conn.execute("UPDATE resources SET description = '代码托管' WHERE id = ?1", params![r.id]).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let uid: String = conn
            .query_row("SELECT sync_uid FROM resources WHERE id = ?1", params![r.id], |r| r.get(0))
            .unwrap();

        let payload = json!({
            "v": 1, "kind": "bookmark", "uid": uid,
            "fields": { "name": "GitHub 改名", "url": "https://github.com",
                        "updated_at": 2_000_000_000_000i64 },
            "x": {},
        });
        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_bookmark(&conn, &payload).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        let got = crate::repo::resource::get(&conn, r.id).unwrap();
        assert_eq!(got.name, "GitHub 改名", "名字照常更新");
        assert_eq!(got.category.as_deref(), Some("开发"), "缺 category 键不得抹掉分类");
        assert_eq!(got.description.as_deref(), Some("代码托管"), "缺 description 键不得抹掉说明");
    }

    /// 反向守卫：显式 null 表示「清空」，必须落地
    #[test]
    fn apply_bookmark_with_explicit_null_clears_category() {
        let conn = db::init_in_memory().unwrap();
        let r = crate::repo::resource::create(
            &conn, crate::models::ResourceKind::Web, "站点", "https://a.example",
            Some("开发"), None, None, None, None, None, None,
        )
        .unwrap();
        conn.execute("UPDATE resources SET description = '说明' WHERE id = ?1", params![r.id]).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let uid: String = conn
            .query_row("SELECT sync_uid FROM resources WHERE id = ?1", params![r.id], |r| r.get(0))
            .unwrap();

        let payload = json!({
            "v": 1, "kind": "bookmark", "uid": uid,
            "fields": { "name": "站点", "url": "https://a.example", "category": null,
                        "description": null, "updated_at": 2_000_000_000_000i64 },
            "x": {},
        });
        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_bookmark(&conn, &payload).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        let got = crate::repo::resource::get(&conn, r.id).unwrap();
        assert_eq!(got.category, None, "显式 null 必须清空分类");
        assert_eq!(got.description, None, "显式 null 必须清空说明");
    }

    /// 入站书签的小类必须在 resource_subcategories 里补建一行，
    /// 否则速达页的小类 chip 里筛不到它（chip 是按这张表渲染的）。
    #[test]
    fn apply_bookmark_creates_missing_web_subcategory() {
        let conn = db::init_in_memory().unwrap();
        let before: i64 = conn
            .query_row("SELECT COUNT(*) FROM resource_subcategories WHERE kind = 'web'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(before, 0, "前置条件：网页大类一开始没有小类");

        let payload = json!({
            "v": 1, "kind": "bookmark", "uid": "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "fields": { "name": "MDN", "url": "https://developer.mozilla.org",
                        "category": "前端文档", "updated_at": 2_000_000_000_000i64 },
            "x": {},
        });
        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_bookmark(&conn, &payload).unwrap(), ApplyOutcome::Inserted);
        repo::apply_end(&conn).unwrap();

        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM resource_subcategories WHERE kind = 'web' AND name = '前端文档'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "入站书签的分类必须补建到小类表，否则 chip 里筛不出来");

        // 重复应用同一条不该产生重复小类
        let mut again = payload.clone();
        again["fields"]["updated_at"] = json!(2_000_000_001_000i64);
        repo::apply_begin(&conn).unwrap();
        let _ = apply_bookmark(&conn, &again);
        repo::apply_end(&conn).unwrap();
        let dup: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM resource_subcategories WHERE kind = 'web' AND name = '前端文档'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dup, 1, "补建必须幂等");
    }

    /// 存量去重：手机与桌面各建过同标题同内容的提示词，同步后不该变成两条
    #[test]
    fn apply_prompt_dedupes_existing_twin_without_uid() {
        let conn = db::init_in_memory().unwrap();
        let made = crate::repo::snippet::create(&conn, "同一条", "同样的内容", &[]).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let payload: Value = serde_json::from_str(&prompt_payload(&conn, &crate::repo::snippet::get(&conn, made.id).unwrap())).unwrap();

        let fresh = db::init_in_memory().unwrap();
        // 对端先有一条同标题同内容的本地行（还没有 sync_uid）
        let twin = crate::repo::snippet::create(&fresh, "同一条", "同样的内容", &[]).unwrap();
        repo::apply_begin(&fresh).unwrap();
        assert_eq!(apply_prompt(&fresh, &payload).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&fresh).unwrap();

        let all = crate::repo::snippet::list(&fresh).unwrap();
        assert_eq!(all.len(), 1, "同标题同内容应合并成一条，而不是新增重复项");
        assert_eq!(all[0].id, twin.id, "沿用本地那一条");
        let uid: Option<String> = fresh
            .query_row("SELECT sync_uid FROM snippets WHERE id = ?1", params![twin.id], |r| r.get(0))
            .unwrap();
        assert!(uid.is_some(), "存量行被补上 uid 后应视为已同步");
    }

    /// 去重的**边界**：已有 sync_uid 的本地行不得被同标题同内容的远端载荷吞并。
    ///
    /// 这条是刻意保留的保守语义，不是遗漏：
    /// - 合并只在「本地这行还没拿到 uid」的窄窗口内发生（用户刚建完、还没推送，
    ///   此刻对端推来同内容的行——大概率是同一条数据的两份出身）。
    /// - 一旦本地行已有 uid，它就是一条**独立登记过的记录**。此时按标题+内容合并
    ///   会静默吞掉用户故意建的两条同名提示词（例如「翻译」这条模板针对不同场景
    ///   建了两份、内容恰好一样），那是新的数据丢失。
    /// 代价是：两台机器在同步开启前各建过一份同内容提示词，首次同步后会各留一条。
    /// 这是权衡后的接受值——用户能看见两条重复并手动删一条，但看不见被吞掉的那条。
    #[test]
    fn apply_prompt_does_not_merge_rows_that_already_have_uid() {
        let conn = db::init_in_memory().unwrap();
        let made = crate::repo::snippet::create(&conn, "同一条", "同样的内容", &[]).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let payload: Value =
            serde_json::from_str(&prompt_payload(&conn, &crate::repo::snippet::get(&conn, made.id).unwrap()))
                .unwrap();

        let fresh = db::init_in_memory().unwrap();
        // 对端有一条同标题同内容的行，但**已经有 uid**（= 已独立登记过的记录）
        crate::repo::snippet::create(&fresh, "同一条", "同样的内容", &[]).unwrap();
        repo::ensure_uids(&fresh).unwrap();
        repo::apply_begin(&fresh).unwrap();
        assert_eq!(apply_prompt(&fresh, &payload).unwrap(), ApplyOutcome::Inserted);
        repo::apply_end(&fresh).unwrap();

        assert_eq!(
            crate::repo::snippet::list(&fresh).unwrap().len(),
            2,
            "已有 uid 的行是独立记录，不得被同标题同内容的远端载荷吞并"
        );
    }

    /// 书签往返：只带 name/url/category/description + 时间；
    /// **敏感备注（remark）与图标绝不上云**
    #[test]
    fn bookmark_payload_roundtrip_and_excludes_remark() {
        let conn = db::init_in_memory().unwrap();
        let r = crate::repo::resource::create(
            &conn,
            crate::models::ResourceKind::Web,
            "GitHub",
            "https://github.com",
            Some("开发"),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        // 写入敏感备注（DPAPI 加密落盘），确认它不会出现在载荷里
        conn.execute(
            "UPDATE resources SET remark = 'dp1:encrypted_secret', description = '代码托管' WHERE id = ?1",
            params![r.id],
        )
        .unwrap();
        repo::ensure_uids(&conn).unwrap();
        let row = crate::repo::resource::list_all(&conn).unwrap().remove(0);

        let payload: Value = serde_json::from_str(&bookmark_payload(&conn, &row)).unwrap();
        assert_eq!(payload["kind"], "bookmark");
        assert_eq!(payload["fields"]["name"], "GitHub");
        assert_eq!(payload["fields"]["url"], "https://github.com");
        assert_eq!(payload["fields"]["category"], "开发");
        assert_eq!(payload["fields"]["description"], "代码托管");
        // 敏感 / 本机字段一律不出现
        for k in ["remark", "icon", "args", "sort_order", "zone_id", "last_launched_at"] {
            assert!(
                payload["fields"].get(k).is_none(),
                "书签载荷不得包含 {k}（本机字段或敏感备注）"
            );
        }

        // 对端应用
        let fresh = db::init_in_memory().unwrap();
        repo::apply_begin(&fresh).unwrap();
        assert_eq!(apply_bookmark(&fresh, &payload).unwrap(), ApplyOutcome::Inserted);
        repo::apply_end(&fresh).unwrap();
        let got = crate::repo::resource::list_all(&fresh).unwrap().remove(0);
        assert_eq!(got.name, "GitHub");
        assert_eq!(got.target, "https://github.com");
        assert!(matches!(got.kind, crate::models::ResourceKind::Web));
        assert_eq!(got.category.as_deref(), Some("开发"));
    }

    /// 空网址载荷必须被拒（否则小程序会出现点不动的书签）
    #[test]
    fn apply_bookmark_rejects_empty_url() {
        let conn = db::init_in_memory().unwrap();
        let payload = json!({
            "v": 1, "kind": "bookmark", "uid": "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "fields": { "name": "坏数据", "url": "", "updated_at": 1730000000000i64 },
            "x": {},
        });
        assert!(apply_bookmark(&conn, &payload).is_err(), "空 url 必须拒收");
    }

    /// 只有 kind=web 的行产生 bookmark 同步事件；app/file 不参与
    #[test]
    fn only_web_resources_enter_sync_outbox() {
        let conn = db::init_in_memory().unwrap();
        for (kind, name, target) in [
            (crate::models::ResourceKind::Web, "网页", "https://example.com"),
            (crate::models::ResourceKind::App, "程序", "C:/app.exe"),
            (crate::models::ResourceKind::File, "文件", "C:/doc.txt"),
        ] {
            crate::repo::resource::create(
                &conn, kind, name, target, None, None, None, None, None, None, None,
            )
            .unwrap();
        }

        let entities: Vec<(String, String)> = {
            let mut stmt = conn
                .prepare("SELECT entity, op FROM sync_outbox ORDER BY rowid_ref")
                .unwrap();
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            rows.filter_map(|r| r.ok()).collect()
        };
        assert_eq!(entities.len(), 1, "只有网页资源该进 outbox，实际: {entities:?}");
        assert_eq!(entities[0].0, "bookmark");
        assert_eq!(entities[0].1, "upsert");
    }

    /// 网页改成程序（web → app）要发墓碑：语义上这个书签没了
    #[test]
    fn converting_web_to_app_emits_tombstone() {
        let conn = db::init_in_memory().unwrap();
        let r = crate::repo::resource::create(
            &conn,
            crate::models::ResourceKind::Web,
            "先当书签",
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
        repo::ensure_uids(&conn).unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();

        conn.execute("UPDATE resources SET kind = 'app' WHERE id = ?1", params![r.id]).unwrap();

        let ops: Vec<(String, Option<String>)> = {
            let mut stmt = conn
                .prepare("SELECT op, uid FROM sync_outbox WHERE entity = 'bookmark'")
                .unwrap();
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            rows.filter_map(|r| r.ok()).collect()
        };
        assert_eq!(ops.len(), 1, "web→app 必须产生一条 sync_outbox 记录");
        assert_eq!(ops[0].0, "delete", "必须是墓碑而不是 upsert");
        assert!(ops[0].1.is_some(), "墓碑要带 uid（否则推不出去）");
    }

    /// 守卫：载荷**不带 tags 键**时不得改动本地待办标签。
    /// 场景：手机端某条待办没有标签 → 推上来 fields 里没有 tags（或为空）→
    /// 旧实现无条件 DELETE 再重建，把桌面上已有标签清空。这是静默数据丢失。
    #[test]
    fn apply_todo_without_tags_key_keeps_local_tags() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "有标签的待办", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let todo = crate::repo::todo::list(&conn).unwrap().remove(0);
        // 桌面打两个标签
        let work = crate::repo::todo_tag::create(&conn, "工作", "#5b5cf3").unwrap();
        let life = crate::repo::todo_tag::create(&conn, "生活", "#f6b515").unwrap();
        crate::repo::todo_tag::set_todo_tags(&conn, todo.id, &[work.id, life.id]).unwrap();
        let before = todo_tag_names(&conn, todo.id);
        assert_eq!(before.len(), 2, "前置条件：桌面已有 2 个标签");

        // 模拟手机端载荷：整条都在，就是没有 tags 键
        let payload: Value = serde_json::from_str(&todo_payload(&conn, &todo)).unwrap();
        let mut from_phone = payload.clone();
        from_phone["fields"].as_object_mut().unwrap().remove("tags");
        from_phone["fields"]["title"] = json!("手机改过标题");
        from_phone["fields"]["updated_at"] =
            json!(payload["fields"]["updated_at"].as_i64().unwrap() + 1000);

        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_todo(&conn, &from_phone).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        let after = todo_tag_names(&conn, todo.id);
        assert_eq!(after.len(), 2, "缺 tags 键时本地标签必须原样保留，实际: {after:?}");
        assert_eq!(crate::repo::todo::get(&conn, todo.id).unwrap().title, "手机改过标题");
    }

    /// 反向守卫：载荷显式带空标签数组时**必须**清空（用户真的把标签删了）
    #[test]
    fn apply_todo_with_explicit_empty_tags_clears_local_tags() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "待办", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let todo = crate::repo::todo::list(&conn).unwrap().remove(0);
        let tag = crate::repo::todo_tag::create(&conn, "旧标签", "#999999").unwrap();
        crate::repo::todo_tag::set_todo_tags(&conn, todo.id, &[tag.id]).unwrap();

        let payload: Value = serde_json::from_str(&todo_payload(&conn, &todo)).unwrap();
        let mut from_phone = payload.clone();
        from_phone["fields"]["tags"] = json!([]); // 显式空数组 = 用户清空了标签
        from_phone["fields"]["updated_at"] =
            json!(payload["fields"]["updated_at"].as_i64().unwrap() + 1000);

        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_todo(&conn, &from_phone).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();
        assert!(
            todo_tag_names(&conn, todo.id).is_empty(),
            "显式空数组必须清空标签（与「缺键」区分开）"
        );
    }

    /// 某条待办当前挂的标签名（按名排序，便于断言）
    fn todo_tag_names(conn: &Connection, todo_id: i64) -> Vec<String> {
        let mut stmt = conn
            .prepare(
                "SELECT t.name FROM todo_tags t
                   JOIN todo_tag_links l ON l.tag_id = t.id
                  WHERE l.todo_id = ?1 ORDER BY t.name",
            )
            .unwrap();
        let rows = stmt.query_map(params![todo_id], |r| r.get::<_, String>(0)).unwrap();
        rows.filter_map(|r| r.ok()).collect()
    }

    fn note_updated_ms(payload: &Value) -> i64 {
        payload["fields"]["updated_at"].as_i64().unwrap()
    }

    /// 某条笔记当前挂的标签名（按名排序）
    fn note_tag_names(conn: &Connection, note_id: i64) -> Vec<String> {
        let mut stmt = conn
            .prepare("SELECT t.name FROM tags t JOIN note_tags l ON l.tag_id = t.id WHERE l.note_id = ?1 ORDER BY t.name")
            .unwrap();
        let rows = stmt.query_map(params![note_id], |r| r.get::<_, String>(0)).unwrap();
        rows.filter_map(|r| r.ok()).collect()
    }

    fn tag_color(conn: &Connection, name: &str) -> String {
        conn.query_row("SELECT color FROM todo_tags WHERE name = ?1", params![name], |r| r.get(0)).unwrap()
    }

    fn tag_exists(conn: &Connection, name: &str) -> bool {
        conn.query_row("SELECT 1 FROM todo_tags WHERE name = ?1", params![name], |_| Ok(())).is_ok()
    }

    fn note_tag_exists(conn: &Connection, name: &str) -> bool {
        conn.query_row("SELECT 1 FROM tags WHERE name = ?1", params![name], |_| Ok(())).is_ok()
    }

    fn tag_is_builtin(conn: &Connection, name: &str) -> bool {
        conn.query_row("SELECT builtin FROM tags WHERE name = ?1", params![name], |r| r.get::<_, i64>(0)).unwrap() == 1
    }

    /// 构造一条带标签快照的 todo 载荷（走更新路径）
    fn todo_payload_with_tags(conn: &Connection, todo_id: i64, tags: Value) -> Value {
        let todo = crate::repo::todo::get(conn, todo_id).unwrap();
        let mut payload: Value = serde_json::from_str(&todo_payload(conn, &todo)).unwrap();
        payload["fields"]["tags"] = tags;
        // 抬戳确保走 UPDATE 路径（apply_todo 内部比戳）
        payload["fields"]["updated_at"] = json!(payload["fields"]["updated_at"].as_i64().unwrap() + 1000);
        payload
    }

    /// 修「待办标签只改颜色、对端同名标签颜色不变」：同名命中 + 载荷带 color → 更新颜色
    #[test]
    fn apply_todo_updates_color_of_same_name_tag() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "待办", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let todo = crate::repo::todo::list(&conn).unwrap().remove(0);
        let tag = crate::repo::todo_tag::create(&conn, "工作", "#999999").unwrap();
        crate::repo::todo_tag::set_todo_tags(&conn, todo.id, &[tag.id]).unwrap();
        assert_eq!(tag_color(&conn, "工作"), "#999999");

        let from_phone = todo_payload_with_tags(&conn, todo.id, json!([{ "name": "工作", "color": "#ff0000" }]));
        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_todo(&conn, &from_phone).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        assert_eq!(tag_color(&conn, "工作"), "#ff0000", "同名标签颜色要跟着载荷更新");
        assert_eq!(todo_tag_names(&conn, todo.id), vec!["工作".to_string()], "关联不变");
    }

    /// 载荷**缺 color 键**（旧客户端）→ 不碰本地已有的颜色，不能冲成空串
    #[test]
    fn apply_todo_tag_without_color_key_keeps_local_color() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "待办", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let todo = crate::repo::todo::list(&conn).unwrap().remove(0);
        let tag = crate::repo::todo_tag::create(&conn, "工作", "#123456").unwrap();
        crate::repo::todo_tag::set_todo_tags(&conn, todo.id, &[tag.id]).unwrap();

        let from_phone = todo_payload_with_tags(&conn, todo.id, json!([{ "name": "工作" }]));
        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_todo(&conn, &from_phone).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        assert_eq!(tag_color(&conn, "工作"), "#123456", "缺 color 键不得改色");
        assert_eq!(todo_tag_names(&conn, todo.id), vec!["工作".to_string()]);
    }

    /// 载荷 color 为空串（小程序没改过色的标签会这么发）→ 同样不覆盖本地自选颜色
    #[test]
    fn apply_todo_tag_with_empty_color_keeps_local_color() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "待办", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let todo = crate::repo::todo::list(&conn).unwrap().remove(0);
        let tag = crate::repo::todo_tag::create(&conn, "工作", "#123456").unwrap();
        crate::repo::todo_tag::set_todo_tags(&conn, todo.id, &[tag.id]).unwrap();

        let from_phone = todo_payload_with_tags(&conn, todo.id, json!([{ "name": "工作", "color": "" }]));
        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_todo(&conn, &from_phone).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        assert_eq!(tag_color(&conn, "工作"), "#123456", "空串 color 不得把本地自选颜色清掉");
        assert_eq!(todo_tag_names(&conn, todo.id), vec!["工作".to_string()]);
    }

    /// 改名残留：对端把唯一的「工作」改成「事业」→ 旧名「工作」失去最后一个关联，必须清掉
    #[test]
    fn apply_todo_rename_sweeps_orphan_tag() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "待办", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let todo = crate::repo::todo::list(&conn).unwrap().remove(0);
        let work = crate::repo::todo_tag::create(&conn, "工作", "#111111").unwrap();
        crate::repo::todo_tag::set_todo_tags(&conn, todo.id, &[work.id]).unwrap();

        let renamed = todo_payload_with_tags(&conn, todo.id, json!([{ "name": "事业", "color": "#111111" }]));
        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_todo(&conn, &renamed).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        assert_eq!(todo_tag_names(&conn, todo.id), vec!["事业".to_string()]);
        assert!(!tag_exists(&conn, "工作"), "失去最后一个关联的旧名标签必须清理");
        assert!(tag_exists(&conn, "事业"));
    }

    /// 守卫：旧名仍被**另一条**待办引用时不得删
    #[test]
    fn apply_todo_rename_keeps_tag_still_linked_elsewhere() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "待办 A", None, None).unwrap();
        crate::repo::todo::create(&conn, "待办 B", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let mut list = crate::repo::todo::list(&conn).unwrap();
        list.sort_by_key(|t| t.id);
        let (a, b) = (&list[0], &list[1]);
        let work = crate::repo::todo_tag::create(&conn, "工作", "#111111").unwrap();
        crate::repo::todo_tag::set_todo_tags(&conn, a.id, &[work.id]).unwrap();
        crate::repo::todo_tag::set_todo_tags(&conn, b.id, &[work.id]).unwrap();

        // A 改名，B 不动
        let renamed = todo_payload_with_tags(&conn, a.id, json!([{ "name": "事业", "color": "#111111" }]));
        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_todo(&conn, &renamed).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        assert!(tag_exists(&conn, "工作"), "B 还挂着它，不能删");
        assert_eq!(todo_tag_names(&conn, b.id), vec!["工作".to_string()]);
        assert_eq!(todo_tag_names(&conn, a.id), vec!["事业".to_string()]);
    }

    /// 清理只能动「这条待办这次被换掉的旧名」：与本条无关的零关联标签（用户刚建好还没用、
    /// 删掉最后一条待办后留下的定义）是合法数据，同步应用不得顺手删掉。
    #[test]
    fn apply_todo_keeps_unrelated_zero_link_tags() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "待办", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let todo = crate::repo::todo::list(&conn).unwrap().remove(0);
        let idle = crate::repo::todo_tag::create(&conn, "闲置", "#123456").unwrap();
        assert!(todo_tag_names(&conn, todo.id).is_empty(), "刚建的标签不挂任何待办");
        let work = crate::repo::todo_tag::create(&conn, "工作", "#111111").unwrap();
        crate::repo::todo_tag::set_todo_tags(&conn, todo.id, &[work.id]).unwrap();

        let renamed = todo_payload_with_tags(&conn, todo.id, json!([{ "name": "事业", "color": "#111111" }]));
        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_todo(&conn, &renamed).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        assert!(tag_exists(&conn, "事业"));
        assert!(!tag_exists(&conn, "工作"), "本条被换掉的旧名仍清理");
        assert!(tag_exists(&conn, "闲置"), "与本条无关的零关联标签不得被删");
        assert_eq!(tag_color(&conn, "闲置"), "#123456", "标签定义原样保留");
        let _ = idle;
    }

    /// 笔记侧同款：改名后旧名标签失去最后一个关联 → 清掉；内置「剪藏」永不被删
    #[test]
    fn apply_note_rename_sweeps_orphan_tag_but_keeps_builtin() {
        let conn = db::init_in_memory().unwrap();
        let created = crate::repo::note::create(&conn, "笔记").unwrap();
        repo::ensure_uids(&conn).unwrap();
        let old = crate::repo::tag::create(&conn, "旧名").unwrap();
        crate::repo::tag::set_note_tags(&conn, created.id, &[old.id]).unwrap();
        // 内置标签「剪藏」建库时就有、没有任何笔记挂着，也不得被 sweep 删掉
        assert!(tag_is_builtin(&conn, "剪藏"));

        let note = crate::repo::note::get(&conn, created.id).unwrap();
        let mut payload: Value = serde_json::from_str(&note_payload(&conn, &note)).unwrap();
        payload["fields"]["tags"] = json!(["新名"]);
        payload["fields"]["updated_at"] = json!(note_updated_ms(&payload) + 5000);

        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_note(&conn, &payload).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        assert_eq!(note_tag_names(&conn, created.id), vec!["新名".to_string()]);
        assert!(!note_tag_exists(&conn, "旧名"), "孤儿笔记标签必须清理");
        assert!(note_tag_exists(&conn, "剪藏"), "内置标签不参与清理");
    }

    /// 笔记侧同款：与本条无关的零关联标签（用户建好还没用）不得被这次应用顺手删掉。
    #[test]
    fn apply_note_keeps_unrelated_zero_link_tags() {
        let conn = db::init_in_memory().unwrap();
        let created = crate::repo::note::create(&conn, "笔记").unwrap();
        repo::ensure_uids(&conn).unwrap();
        let idle = crate::repo::tag::create(&conn, "闲置").unwrap();
        let old = crate::repo::tag::create(&conn, "旧名").unwrap();
        crate::repo::tag::set_note_tags(&conn, created.id, &[old.id]).unwrap();

        let note = crate::repo::note::get(&conn, created.id).unwrap();
        let mut payload: Value = serde_json::from_str(&note_payload(&conn, &note)).unwrap();
        payload["fields"]["tags"] = json!(["新名"]);
        payload["fields"]["updated_at"] = json!(note_updated_ms(&payload) + 5000);

        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_note(&conn, &payload).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        assert_eq!(note_tag_names(&conn, created.id), vec!["新名".to_string()]);
        assert!(!note_tag_exists(&conn, "旧名"), "本条被换掉的旧名仍清理");
        assert!(note_tag_exists(&conn, "闲置"), "与本条无关的零关联标签不得被删");
        let _ = idle;
    }

    /// guard 内的清理与改色不得触发脏标：应用完 outbox 仍为空、戳不动
    #[test]
    fn tag_sweep_and_color_update_do_not_mark_dirty() {
        let conn = db::init_in_memory().unwrap();
        crate::repo::todo::create(&conn, "待办", None, None).unwrap();
        repo::ensure_uids(&conn).unwrap();
        let todo = crate::repo::todo::list(&conn).unwrap().remove(0);
        let keep = crate::repo::todo_tag::create(&conn, "保留", "#111111").unwrap();
        let gone = crate::repo::todo_tag::create(&conn, "将删", "#222222").unwrap();
        crate::repo::todo_tag::set_todo_tags(&conn, todo.id, &[keep.id, gone.id]).unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();

        // 同时触发改色（保留 → 新色）和孤儿清理（将删 失去最后一个关联）
        let from_phone = todo_payload_with_tags(&conn, todo.id, json!([{ "name": "保留", "color": "#abcdef" }]));
        repo::apply_begin(&conn).unwrap();
        assert_eq!(apply_todo(&conn, &from_phone).unwrap(), ApplyOutcome::Updated);
        repo::apply_end(&conn).unwrap();

        assert_eq!(tag_color(&conn, "保留"), "#abcdef");
        assert!(!tag_exists(&conn, "将删"));
        let dirty: i64 = conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(dirty, 0, "guard 内清理/改色不得标脏");
        let after: i64 = conn
            .query_row("SELECT sync_updated_at FROM todos WHERE id = ?1", params![todo.id], |r| r.get(0))
            .unwrap();
        // 戳 = 信封戳（apply 按 updated_at 写），只断言它没被触发器再抬
        assert_eq!(after, from_phone["fields"]["updated_at"].as_i64().unwrap(), "戳必须是信封戳，不被触发器抬高");
    }

    /// 回归：「AI 记忆」文件夹不参与云同步（2027-01-01）——远端载荷 folder 指向 AI 记忆子树
    /// 或本地同 uid 行就在 AI 记忆里时整条忽略：不落库、不建文件夹、不删本地记忆笔记。
    #[test]
    fn apply_note_ignores_memory_folder_payloads() {
        use crate::repo::note::{self, MEMORY_FOLDER};
        let conn = db::init_in_memory().unwrap();
        let mem = crate::repo::note_folder::builtin_id_by_name(&conn, MEMORY_FOLDER).unwrap().unwrap();

        // 1) 远端载荷 folder = 「AI 记忆」：本地没有这篇笔记 → 忽略，不新建
        let mut payload = json!({
            "v": SCHEMA_REV, "kind": "note", "uid": "01MEMORYREMOTE0000000000001",
            "fields": {
                "title": "远端记忆", "content": "x", "updated_at": 1_730_000_000_000i64,
                "created_at": 1_730_000_000_000i64, "folder": "AI 记忆", "kind": "text", "tags": []
            },
            "x": {},
        });
        assert_eq!(apply_note(&conn, &payload).unwrap(), ApplyOutcome::Ignored);
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM notes", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "远端 AI 记忆笔记不得落库");
        // 子文件夹路径同样忽略
        payload["fields"]["folder"] = json!("AI 记忆/子目录");
        assert_eq!(apply_note(&conn, &payload).unwrap(), ApplyOutcome::Ignored);
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM notes", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);

        // 2) 本地记忆笔记（同 uid）：远端普通载荷不能覆盖它，远端墓碑也不能删它
        let local = note::create_in(&conn, "本地记忆", "本地内容", Some(mem), "").unwrap();
        conn.execute("UPDATE notes SET sync_uid = '01MEMORYLOCAL00000000000001' WHERE id = ?1", params![local.id]).unwrap();
        let mut normal = payload.clone();
        normal["uid"] = json!("01MEMORYLOCAL00000000000001");
        normal["fields"]["folder"] = json!(null);
        normal["fields"]["title"] = json!("远端改名");
        assert_eq!(apply_note(&conn, &normal).unwrap(), ApplyOutcome::Ignored);
        assert_eq!(note::get(&conn, local.id).unwrap().title, "本地记忆");
        let mut tomb = normal.clone();
        tomb["fields"]["deleted_at"] = json!(1_730_000_999_999i64);
        assert_eq!(apply_note(&conn, &tomb).unwrap(), ApplyOutcome::Ignored);
        assert!(note::get(&conn, local.id).is_ok(), "远端墓碑不得删本地记忆笔记");
    }
}
