//! 云同步（docs/sync-protocol.md）。
//!
//! 分层：crypto（P0）→ repo（outbox/墓碑/meta/guard）→ map（业务行 ⇄ 明文载荷）
//! → engine（拉-合-推）→ api / pairing / commands。跨端一致性锚点：
//! `test_vectors.json`（由小程序仓 scripts/gen-sync-vectors.mjs 生成）。

pub mod api;
pub mod assets;
pub mod commands;
pub mod crypto;
pub mod engine;
pub mod map;
pub mod pairing;
pub mod repo;

/// 参与同步的实体清单（**唯一真相源**）。
///
/// 历史包袱：实体清单曾以 `if entity == "todo" { "todos" } else { "notes" }` 的形式
/// 散在 engine / repo 共 8 处。加第三个实体时，任何一处漏改的后果都是「新实体被当成
/// note 处理」——静默写错表、不报错，排查成本极高。现在只在这里声明。
///
/// ⚠️ 三端必须同步扩展，少改任意一处都会让该实体失效：
/// - 桌面：本文件（+ 业务表的 sync_uid / sync_updated_at 列与触发器，见 db.rs::migrate_sync）
/// - 小程序：`src/sync/engine.ts` 的实体分发（那里所有非 todo 都走 note 分支）
/// - 服务端：`x-hub-server/src/modules/sync/routes.ts` 的 `ENTITIES` 白名单
///   （不在白名单 → 整条按 `invalid_entity` 拒收）
pub const ENTITIES: &[&str] = &["todo", "note", "prompt", "bookmark"];

/// 笔记参与云同步的 SQL 谓词（2027-01-01）：只同步文本笔记，并排除速记「AI 记忆」内置文件夹
/// （含其子文件夹）里的笔记——用户要求 AI 记忆不参与云同步。
///
/// 判定走 `note_folders` 递归子树（`builtin = 1 AND name = 'AI 记忆'` 为根）；谓词里的表名 `notes`
/// 与 `mark_all_dirty_if_first_push` / `repush_if_schema_stale` 的 `SELECT id FROM notes WHERE ...`
/// 以及 `assets.rs` 的 `SELECT content FROM notes WHERE ...` 一致。
/// ⚠️ `db.rs::migrate_sync` 的 note 触发器（ins / upd / leave / tag）里有一份等价的内联条件，
/// 改这里必须同步改那边（触发器 SQL 不能引用 Rust 常量）。
pub const NOTE_SYNC_FILTER: &str = concat!(
    "kind = 'text' AND NOT EXISTS (",
    "WITH RECURSIVE mem(id) AS (",
    "SELECT id FROM note_folders WHERE builtin = 1 AND name = 'AI 记忆' ",
    "UNION ALL ",
    "SELECT f.id FROM note_folders f JOIN mem ON f.parent_id = mem.id ",
    ") SELECT 1 FROM mem WHERE mem.id = notes.folder_id",
    ")"
);

/// 实体 → 业务表名。未知实体返回 `None`：**调用方必须显式跳过并记日志**，
/// 绝不能回落成 notes（那就是历史 bug 的复现路径）。
pub fn table_of(entity: &str) -> Option<&'static str> {
    match entity {
        "todo" => Some("todos"),
        "note" => Some("notes"),
        // 提示词百宝箱：业务表沿用历史命名 snippets；同步实体名用 prompt
        // （与小程序 pages/prompts 对齐，避免既有扩展桥的 snippets.* 能力跟着改名）
        "prompt" => Some("snippets"),
        // 书签：速达 resources 里 kind='web' 的行（app/file 不参与，触发器已按 kind 过滤）
        "bookmark" => Some("resources"),
        _ => None,
    }
}

/// 实体 → **参与同步的行**的 SQL 谓词（None = 该表全部行都参与）。
///
/// 与 `table_of` 分开的原因：有些业务表里只有一部分行属于同步语义。
/// 谁用到这个谓词：`engine::mark_all_dirty_if_first_push`（首推标脏）与
/// `db.rs::migrate_sync` 的触发器 WHEN 条件。**两处必须一致**——不一致的后果是
/// 首推把不该同步的行标脏，而构建载荷时又查不到它，`?` 直接把整批打断（见
/// `build_push_items` 里 `load_bookmark` 的 `ok_or`）。
pub fn row_filter_of(entity: &str) -> Option<&'static str> {
    match entity {
        // 书签 = 速达里的网页；app/file 是本机程序与文件，跨端无意义
        "bookmark" => Some("kind = 'web'"),
        // 表格笔记正文是一个 xhub-sheet 协议 URL，实体文件在本机 notes/files/ 下，
        // 对端既没有那个文件也没有协议处理器（协议 §12/§8.5 明确把表格笔记排除）；
        // 「AI 记忆」文件夹（含子文件夹）里的笔记是 AI 内部记忆，同样不参与同步（NOTE_SYNC_FILTER）
        "note" => Some(NOTE_SYNC_FILTER),
        _ => None,
    }
}

/// 实体的中文名（日志/错误提示用）
pub fn label_of(entity: &str) -> &'static str {
    match entity {
        "todo" => "待办",
        "note" => "速记",
        "prompt" => "提示词",
        "bookmark" => "书签",
        _ => "未知实体",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 守卫：ENTITIES 与 table_of 必须严格一一对应。
    /// 少了映射 → 该实体永远推不出去；多了映射 → 服务端按 invalid_entity 拒收、白占 outbox。
    #[test]
    fn entity_table_mapping_is_consistent() {
        for e in ENTITIES {
            assert!(table_of(e).is_some(), "实体 {e} 必须映射到业务表");
            assert_ne!(label_of(e), "未知实体", "实体 {e} 必须有可读中文名");
        }
        // 实体数变更时这条会失败：提醒你同步改小程序 engine.ts 与服务端 ENTITIES
        assert_eq!(
            ENTITIES.len(),
            4,
            "新增/删除同步实体必须同步改小程序 engine.ts 分发与服务端 ENTITIES 白名单"
        );
        assert_eq!(table_of("不存在"), None);
    }

    /// 每个实体映射到的业务表必须真的存在 sync_uid 列（否则 outbox 的 uid 回填会失败）
    #[test]
    fn every_entity_table_has_sync_columns() {
        let conn = crate::db::init_in_memory().unwrap();
        for e in ENTITIES {
            let table = table_of(e).unwrap();
            let cols: Vec<String> = conn
                .prepare(&format!("PRAGMA table_info({table})"))
                .unwrap()
                .query_map([], |r| r.get(1))
                .unwrap()
                .collect::<rusqlite::Result<Vec<String>>>()
                .unwrap();
            for col in ["sync_uid", "sync_updated_at"] {
                assert!(
                    cols.iter().any(|c| c == col),
                    "表 {table}（实体 {e}）缺 {col} 列——migrate_sync 没给它补列"
                );
            }
        }
    }

    /// 守卫：首推标脏的口径必须与触发器口径一致。
    ///
    /// 回归背景（2026-12-06 实测）：`mark_all_dirty_if_first_push` 曾经对 resources 表
    /// 无条件 `SELECT id`，把 app/file 也标了脏；而构建载荷的 `load_bookmark` 带
    /// `AND kind='web'`，查不到就 `ok_or("bookmark 行消失")?` 打断整批 ——
    /// **任何装过程序/文件速达项的机器，第一次开同步一条都推不上去**，
    /// 报错还是一句无从排查的「bookmark 行消失」。
    ///
    /// 这条测试用「真实的混合数据」跑一遍首推 + 构建批次：既锁住标的行数，
    /// 也锁住「全流程不报错」。
    #[test]
    fn first_push_only_marks_syncable_rows_and_builds_without_error() {
        let conn = crate::db::init_in_memory().unwrap();
        // 速达：一个网页 + 一个程序 + 一个文件（真实机器的常态）
        for (kind, name, target) in [
            (crate::models::ResourceKind::Web, "站点", "https://a.example"),
            (crate::models::ResourceKind::App, "程序", "C:/a.exe"),
            (crate::models::ResourceKind::File, "文件", "C:/b.txt"),
        ] {
            crate::repo::resource::create(&conn, kind, name, target, None, None, None, None, None, None, None)
                .unwrap();
        }
        // 笔记：一篇文本 + 一篇表格（表格笔记不参与同步）
        crate::repo::note::create(&conn, "文本笔记").unwrap();
        conn.execute(
            "INSERT INTO notes (title, content, kind) VALUES ('表格', 'http://xhub-sheet.localhost/aaaa1111bbbb2222.xlsx', 'sheet')",
            [],
        )
        .unwrap();
        // 一个待办、一条提示词
        crate::repo::todo::create(&conn, "待办", None, None).unwrap();
        crate::repo::snippet::create(&conn, "提示词", "内容", &[]).unwrap();

        // 清掉建行时触发器写进来的 outbox，只观察首推自己标了哪些
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        let marked = super::engine::mark_all_dirty_if_first_push(&conn).unwrap();
        assert_eq!(marked, 4, "只该标脏 web 资源 / 文本笔记 / 待办 / 提示词 共 4 条");

        // 关键断言：整批必须构建成功（旧实现在这里 Err("bookmark 行消失")）
        let key = [7u8; 32];
        let batch = super::engine::build_push_items(&conn, &key, 100, super::engine::PUSH_BATCH_BYTES)
            .expect("首推必须能构建出批次，不能因为 app/file 被误标脏而整批失败");
        assert_eq!(batch.items.len(), 4, "四条同步记录都要进批");
        assert!(batch.oversize.is_empty());
        let entities: Vec<&str> = batch.items.iter().filter_map(|i| i["entity"].as_str()).collect();
        assert!(entities.contains(&"bookmark"), "书签要在（网页）");
        assert!(entities.contains(&"note"), "文本笔记要在");
        assert!(entities.contains(&"todo") && entities.contains(&"prompt"), "待办与提示词要在");
        assert_eq!(
            entities.iter().filter(|e| **e == "bookmark").count(),
            1,
            "程序与文件不能混进来"
        );
    }

    /// 回归：只改标签必须产生待推送记录。
    ///
    /// 旧实现标签关联表上没有触发器，改完 outbox 是 0 条（实测）。待办标签此前
    /// 「看起来能用」纯属巧合——编辑弹窗顺带写了别的字段，父行被更新才捎上标签快照。
    ///
    /// 注意**不含附件**：todo 载荷里没有附件字段，附件也不走 assets 通道，
    /// 所以附件变更刻意不标脏（标了只会推出一条附件信息没变的空载荷，见 db.rs 注释）。
    #[test]
    fn tag_changes_mark_parent_dirty() {
        let conn = crate::db::init_in_memory().unwrap();
        let todo = crate::repo::todo::create(&conn, "带标签的待办", None, None).unwrap();
        let note = crate::repo::note::create(&conn, "带标签的笔记").unwrap();
        super::repo::ensure_uids(&conn).unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();

        // —— 待办标签：只加关联，不碰 todos 行 ——
        let ttag = crate::repo::todo_tag::create(&conn, "工作", "#5b5cf3").unwrap();
        crate::repo::todo_tag::set_todo_tags(&conn, todo.id, &[ttag.id]).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM sync_outbox WHERE entity = 'todo'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "只改待办标签也必须标脏父待办");

        // —— 笔记标签 ——
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        let ntag = crate::repo::tag::create(&conn, "工作").unwrap();
        crate::repo::tag::set_note_tags(&conn, note.id, &[ntag.id]).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM sync_outbox WHERE entity = 'note'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "只改笔记标签也必须标脏父笔记");

        // —— 标签快照确实进了载荷：推送时对端能拿到 {name,color} ——
        let t = crate::repo::todo::get(&conn, todo.id).unwrap();
        let payload: serde_json::Value =
            serde_json::from_str(&super::map::todo_payload(&conn, &t)).unwrap();
        assert_eq!(payload["fields"]["tags"][0]["name"], "工作");
        assert_eq!(payload["fields"]["tags"][0]["color"], "#5b5cf3");
    }

    /// 回归：**重命名/改色标签**也要重推挂着它的父行。
    ///
    /// 标签在两个实体里都是「父行载荷中的快照」（todo 是 {name,color}，
    /// note 是名字数组）。改标签表本身时关联表毫无动静，父行不会标脏——
    /// 实测改完 outbox 是 0 条，对端就永远看到旧名字。
    #[test]
    fn renaming_tag_marks_attached_parents_dirty() {
        let conn = crate::db::init_in_memory().unwrap();
        let todo = crate::repo::todo::create(&conn, "待办", None, None).unwrap();
        let note = crate::repo::note::create(&conn, "笔记").unwrap();
        let ttag = crate::repo::todo_tag::create(&conn, "旧名", "#111111").unwrap();
        crate::repo::todo_tag::set_todo_tags(&conn, todo.id, &[ttag.id]).unwrap();
        let ntag = crate::repo::tag::create(&conn, "旧名").unwrap();
        crate::repo::tag::set_note_tags(&conn, note.id, &[ntag.id]).unwrap();
        super::repo::ensure_uids(&conn).unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();

        // 只改标签的名字与颜色，不碰父行
        crate::repo::todo_tag::update(&conn, ttag.id, "新名", "#222222").unwrap();
        crate::repo::tag::rename(&conn, ntag.id, "新名").unwrap();

        let todo_dirty: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_outbox WHERE entity = 'todo'", [], |r| r.get(0))
            .unwrap();
        let note_dirty: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_outbox WHERE entity = 'note'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(todo_dirty, 1, "改待办标签名必须标脏挂着它的待办（快照里的名字变了）");
        assert_eq!(note_dirty, 1, "改笔记标签名必须标脏挂着它的笔记");

        // 新名字要真的进载荷（不只是「标脏了但内容没变」）
        let t = crate::repo::todo::get(&conn, todo.id).unwrap();
        let payload: serde_json::Value =
            serde_json::from_str(&super::map::todo_payload(&conn, &t)).unwrap();
        assert_eq!(payload["fields"]["tags"][0]["name"], "新名");
        assert_eq!(payload["fields"]["tags"][0]["color"], "#222222");
    }

    /// 回归：**文件夹改名**要让其下的笔记重推。
    ///
    /// 笔记载荷里的 folder 是路径字符串（`工作/项目`）。目录改名等价于这些笔记的
    /// folder 字段变了，但 `note_folder::rename` 只写 note_folders 一行、不碰 notes，
    /// 实测改完 outbox 是 0 条 —— 载荷里路径已经变了，对端永远收不到，两边目录树对不上。
    #[test]
    fn renaming_folder_marks_contained_notes_dirty() {
        let conn = crate::db::init_in_memory().unwrap();
        let folder = crate::repo::note_folder::create(&conn, "旧文件夹", None).unwrap();
        let note = crate::repo::note::create_in(&conn, "笔记", "正文", Some(folder.id), "").unwrap();
        // 表格笔记不在同步范围，改名也不该标脏它
        conn.execute(
            "INSERT INTO notes (title, content, folder_id, kind) VALUES ('表格', 'x', ?1, 'sheet')",
            rusqlite::params![folder.id],
        )
        .unwrap();
        super::repo::ensure_uids(&conn).unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();

        crate::repo::note_folder::rename(&conn, folder.id, "新文件夹").unwrap();

        let dirty: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_outbox WHERE entity = 'note'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(dirty, 1, "只有那篇文本笔记该被标脏（表格笔记不参与同步）");

        // 载荷里的 folder 必须已经是新路径
        let after = crate::repo::note::get(&conn, note.id).unwrap();
        let payload: serde_json::Value =
            serde_json::from_str(&super::map::note_payload(&conn, &after)).unwrap();
        assert_eq!(payload["fields"]["folder"], "新文件夹");
    }

    /// 回归：表格笔记不参与同步（协议 §12/§8.5）。
    /// 旧实现的 notes 触发器没有 kind 过滤，表格笔记被推上云，手机点开只得到
    /// 「表格文档读取失败」（正文是一个只在本机有效的协议 URL）。
    #[test]
    fn sheet_notes_never_enter_outbox() {
        let conn = crate::db::init_in_memory().unwrap();
        conn.execute(
            "INSERT INTO notes (title, content, kind) VALUES ('表格', 'http://xhub-sheet.localhost/aaaa1111bbbb2222.xlsx', 'sheet')",
            [],
        )
        .unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "新建表格笔记不该进 outbox");

        // 文本笔记照常进
        crate::repo::note::create(&conn, "文本").unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "文本笔记必须照常进 outbox");

        // 表格笔记被改写也不该被标脏
        conn.execute("UPDATE notes SET title = '表格改名' WHERE kind = 'sheet'", []).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM sync_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "表格笔记的更新不得产生新的脏标记");
    }

    /// 回归：「AI 记忆」文件夹（含子文件夹）里的笔记不参与云同步（2027-01-01 用户要求）。
    /// 新建 / 更新 / 打标签都不进 outbox；首推不标脏；普通笔记照常进。
    #[test]
    fn memory_notes_never_enter_outbox() {
        use crate::repo::note::{self, MEMORY_FOLDER};
        let conn = crate::db::init_in_memory().unwrap();
        let mem = crate::repo::note_folder::builtin_id_by_name(&conn, MEMORY_FOLDER)
            .unwrap()
            .expect("内置「AI 记忆」文件夹应存在");
        let outbox_notes = |conn: &rusqlite::Connection| -> i64 {
            conn.query_row("SELECT COUNT(*) FROM sync_outbox WHERE entity = 'note'", [], |r| r.get(0)).unwrap()
        };

        // 记忆文件夹里的新笔记：不进 outbox
        let n = note::create_in(&conn, "记忆", "内容", Some(mem), "").unwrap();
        assert_eq!(outbox_notes(&conn), 0, "AI 记忆里的新笔记不该进 outbox");
        // 更新（标题 / 正文 / folder_id）也不进
        note::update(&conn, n.id, "记忆改名", "改过").unwrap();
        assert_eq!(outbox_notes(&conn), 0, "AI 记忆笔记的更新不该进 outbox");
        // 子文件夹同样排除（递归子树）
        let sub = crate::repo::note_folder::create(&conn, "子目录", Some(mem)).unwrap();
        let n2 = note::create_in(&conn, "记忆2", "x", Some(sub.id), "").unwrap();
        assert_eq!(outbox_notes(&conn), 0, "AI 记忆子文件夹里的笔记同样不该进 outbox");
        // 标签变化也不进
        let tag = crate::repo::tag::create(&conn, "标签").unwrap();
        crate::repo::tag::set_note_tags(&conn, n2.id, &[tag.id]).unwrap();
        assert_eq!(outbox_notes(&conn), 0, "AI 记忆笔记打标签不该进 outbox");
        // 普通笔记照常进
        let normal = note::create(&conn, "普通").unwrap();
        assert_eq!(outbox_notes(&conn), 1, "普通文本笔记必须照常进 outbox");
        let _ = normal;
    }

    /// 移入 / 移出「AI 记忆」：移入发 delete + 墓碑（清云端副本，本地保留）；移出重新标脏 upsert。
    #[test]
    fn moving_into_and_out_of_memory_folder_retires_and_revives() {
        use crate::repo::note::{self, MEMORY_FOLDER};
        let conn = crate::db::init_in_memory().unwrap();
        let mem = crate::repo::note_folder::builtin_id_by_name(&conn, MEMORY_FOLDER).unwrap().unwrap();
        let n = note::create(&conn, "普通笔记").unwrap();
        super::repo::ensure_uids(&conn).unwrap();
        let uid = super::repo::uid_of(&conn, "note", n.id).unwrap().unwrap();
        // 模拟它曾同步成功（有行级 rev 记录）
        conn.execute(
            "INSERT INTO sync_schema_rev(entity, uid, rev) VALUES ('note', ?1, 1)",
            rusqlite::params![uid],
        )
        .unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();

        // 移入 AI 记忆 → outbox 变成 delete + 墓碑，rev 清掉；本地笔记还在
        note::set_folder(&conn, n.id, Some(mem)).unwrap();
        let (op, out_uid): (String, Option<String>) = conn
            .query_row(
                "SELECT op, uid FROM sync_outbox WHERE entity = 'note' AND rowid_ref = ?1",
                rusqlite::params![n.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(op, "delete", "移入 AI 记忆应发 delete 清云端");
        assert_eq!(out_uid.as_deref(), Some(uid.as_str()));
        assert!(super::repo::tombstone_get(&conn, "note", &uid).unwrap().is_some(), "应留墓碑");
        assert!(note::get(&conn, n.id).is_ok(), "本地笔记保留");
        let rev: i64 = conn
            .query_row("SELECT COUNT(*) FROM sync_schema_rev WHERE entity='note' AND uid=?1", rusqlite::params![uid], |r| r.get(0))
            .unwrap();
        assert_eq!(rev, 0);

        // 移出 AI 记忆 → 重新标脏 upsert（build 时清墓碑并提戳，见 engine 测试）
        note::set_folder(&conn, n.id, None).unwrap();
        let op: String = conn
            .query_row(
                "SELECT op FROM sync_outbox WHERE entity = 'note' AND rowid_ref = ?1",
                rusqlite::params![n.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(op, "upsert", "移出 AI 记忆应重新标脏");
    }

    /// 首推 / schema 兜底重推都不标脏记忆笔记。
    #[test]
    fn first_push_skips_memory_notes() {
        use crate::repo::note::{self, MEMORY_FOLDER};
        let conn = crate::db::init_in_memory().unwrap();
        let mem = crate::repo::note_folder::builtin_id_by_name(&conn, MEMORY_FOLDER).unwrap().unwrap();
        note::create_in(&conn, "记忆", "x", Some(mem), "").unwrap();
        note::create(&conn, "普通").unwrap();
        conn.execute("DELETE FROM sync_outbox", []).unwrap();
        let marked = super::engine::mark_all_dirty_if_first_push(&conn).unwrap();
        assert_eq!(marked, 1, "首推只该标普通文本笔记");
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM sync_outbox WHERE entity = 'note'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
    }
}
