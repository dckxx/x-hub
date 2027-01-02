//! AI 助手工作区的数据访问（ADR 0018）。路径校验 / 目录存在性 / 命令语义都在 commands 层，
//! 这里只做表读写与「默认工作区保证存在 + 老会话归入」的迁移。

use crate::models::Workspace;
use crate::repo::now;
use rusqlite::{params, Connection, OptionalExtension, Result};

const COLS: &str = "id, name, path, is_default, created_at, updated_at, memory_note_id";

/// 全部工作区：默认工作区置顶，其余按最近更新倒序
pub fn list(conn: &Connection) -> Result<Vec<Workspace>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLS} FROM workspaces ORDER BY is_default DESC, updated_at DESC, id ASC"
    ))?;
    let rows = stmt.query_map([], row_to_ws)?;
    rows.collect()
}

pub fn get(conn: &Connection, id: i64) -> Result<Workspace> {
    conn.query_row(
        &format!("SELECT {COLS} FROM workspaces WHERE id = ?1"),
        params![id],
        row_to_ws,
    )
}

/// 默认工作区（迁移保证存在；取不到 = 库损坏，直接 Err 让调用方报错）
pub fn get_default(conn: &Connection) -> Result<Workspace> {
    conn.query_row(
        &format!("SELECT {COLS} FROM workspaces WHERE is_default = 1 LIMIT 1"),
        [],
        row_to_ws,
    )
}

pub fn find_by_path(conn: &Connection, path: &str) -> Result<Option<Workspace>> {
    conn.query_row(
        &format!("SELECT {COLS} FROM workspaces WHERE path = ?1"),
        params![path],
        row_to_ws,
    )
    .optional()
}

#[allow(clippy::too_many_arguments)]
pub fn create(conn: &Connection, name: &str, path: &str, is_default: bool) -> Result<Workspace> {
    let ts = now();
    conn.execute(
        "INSERT INTO workspaces (name, path, is_default, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
        params![name, path, is_default, ts],
    )?;
    get(conn, conn.last_insert_rowid())
}

pub fn rename(conn: &Connection, id: i64, name: &str) -> Result<Workspace> {
    conn.execute(
        "UPDATE workspaces SET name = ?1, updated_at = ?2 WHERE id = ?3",
        params![name, now(), id],
    )?;
    get(conn, id)
}

/// 重新定位：同一工作区换目录（名字保留）
pub fn set_path(conn: &Connection, id: i64, path: &str) -> Result<Workspace> {
    conn.execute(
        "UPDATE workspaces SET path = ?1, updated_at = ?2 WHERE id = ?3",
        params![path, now(), id],
    )?;
    get(conn, id)
}

/// 记录工作区记忆笔记 id（速记「AI 记忆」文件夹；0 = 尚无）
pub fn set_memory_note(conn: &Connection, id: i64, note_id: i64) -> Result<()> {
    conn.execute("UPDATE workspaces SET memory_note_id = ?2 WHERE id = ?1", params![id, note_id])?;
    Ok(())
}

/// 工作区记忆笔记当前内容（跨会话共享的项目级事实）：无笔记 / 已删 / 为空 → None
pub fn memory_content(conn: &Connection, ws: &Workspace) -> Result<Option<String>> {
    super::note::memory_note_content(conn, ws.memory_note_id)
}

/// 删除工作区记录（调用方保证不是默认工作区，且已把它的会话归入默认）
pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM workspaces WHERE id = ?1 AND is_default = 0", params![id])?;
    Ok(())
}

/// 把某工作区的全部会话改归另一个工作区（删除工作区时归入默认）
pub fn move_sessions(conn: &Connection, from_ws: i64, to_ws: i64) -> Result<usize> {
    let n = conn.execute(
        "UPDATE chat_sessions SET workspace_id = ?1 WHERE workspace_id = ?2",
        params![to_ws, from_ws],
    )?;
    Ok(n)
}

/// 迁移（幂等）：保证默认工作区存在，老会话（workspace_id = 0）归入它。
/// 默认目录已被用户登记成普通工作区时（先建了恰好同路径的工作区再升级），把那条升为默认而不是撞 UNIQUE。
/// 只写行不建目录——建目录是启动期 `materialize_default` 的事，db 层不碰文件系统
pub fn ensure_default(conn: &Connection) -> Result<Workspace> {
    let path = crate::paths::default_workspace_dir().to_string_lossy().into_owned();
    let ws = match get_default(conn).optional()? {
        Some(ws) => ws,
        None => match find_by_path(conn, &path)? {
            Some(existing) => {
                conn.execute(
                    "UPDATE workspaces SET is_default = 1 WHERE id = ?1",
                    params![existing.id],
                )?;
                get(conn, existing.id)?
            }
            None => create(conn, "默认工作区", &path, true)?,
        },
    };
    conn.execute(
        "UPDATE chat_sessions SET workspace_id = ?1 WHERE workspace_id = 0 OR workspace_id IS NULL",
        params![ws.id],
    )?;
    Ok(ws)
}

fn row_to_ws(row: &rusqlite::Row) -> Result<Workspace> {
    Ok(Workspace {
        id: row.get(0)?,
        name: row.get(1)?,
        path: row.get(2)?,
        is_default: row.get::<_, i64>(3)? != 0,
        dir_exists: true,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
        memory_note_id: row.get(6)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_in_memory;

    #[test]
    fn default_exists_after_migrate_and_adopts_orphan_sessions() {
        // init_in_memory 跑完整迁移：默认工作区存在且唯一；老会话（workspace_id=0）被归入
        let conn = init_in_memory().unwrap();
        let ws = get_default(&conn).unwrap();
        assert!(ws.is_default);
        assert_eq!(ws.name, "默认工作区");
        assert_eq!(list(&conn).unwrap().len(), 1);
        conn.execute(
            "INSERT INTO chat_sessions (title, model_name, workspace_id) VALUES ('老会话', '', 0)",
            [],
        )
        .unwrap();
        ensure_default(&conn).unwrap();
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM chat_sessions WHERE workspace_id = 0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0, "老会话应被回填为默认工作区");
    }

    #[test]
    fn same_path_workspace_gets_promoted_instead_of_conflict() {
        let conn = init_in_memory().unwrap();
        let path = crate::paths::default_workspace_dir().to_string_lossy().into_owned();
        // 先删掉默认行，再以默认路径登记一个普通工作区，模拟「用户先建了同路径工作区」
        let d = get_default(&conn).unwrap();
        conn.execute("DELETE FROM workspaces WHERE id = ?1", params![d.id]).unwrap();
        create(&conn, "我的", &path, false).unwrap();
        let promoted = ensure_default(&conn).unwrap();
        assert!(promoted.is_default);
        assert_eq!(promoted.name, "我的", "升为默认但保留用户起的名字");
        assert_eq!(list(&conn).unwrap().len(), 1, "不能撞 UNIQUE 多出一条");
    }

    #[test]
    fn delete_moves_sessions_and_refuses_default() {
        let conn = init_in_memory().unwrap();
        let d = get_default(&conn).unwrap();
        let other = create(&conn, "项目", "C:/tmp/project", false).unwrap();
        let s1 = crate::repo::chat::create_session_in(&conn, other.id, "chat", "a", "m").unwrap();
        let _s2 = crate::repo::chat::create_session_in(&conn, d.id, "chat", "b", "m").unwrap();
        let moved = move_sessions(&conn, other.id, d.id).unwrap();
        assert_eq!(moved, 1);
        assert_eq!(
            crate::repo::chat::get_session(&conn, s1.id).unwrap().workspace_id,
            d.id
        );
        delete(&conn, other.id).unwrap();
        assert!(list(&conn).unwrap().iter().all(|w| w.id != other.id));
        // 默认工作区 delete 不生效（WHERE is_default = 0 兜底）
        delete(&conn, d.id).unwrap();
        assert!(get(&conn, d.id).is_ok());
    }
}
