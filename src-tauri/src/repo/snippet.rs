use crate::models::Snippet;
use crate::repo::now;
use rusqlite::{params, Connection, Result};

/// 标签名最大长度（字符）：标签是给面板上一眼分类用的短词，太长会把 chip 撑爆
const MAX_TAG_LEN: usize = 24;
/// 单条提示词最多挂的标签数：再多就不是分类而是正文了
const MAX_TAGS: usize = 12;

/// 标签数组 → 落库串。逐项 trim、去空、截断超长、去重（保留首次出现顺序）、限量。
/// 落库格式是逗号分隔：标签名本身因此不允许包含逗号（会被替换成空格）。
fn encode_tags(tags: &[String]) -> String {
    let mut out: Vec<String> = Vec::new();
    for raw in tags {
        let name = raw
            .trim()
            .replace(',', " ")
            .replace('，', " ")
            .trim()
            .to_string();
        if name.is_empty() {
            continue;
        }
        // 按字符数截断（不是字节），避免切断多字节汉字
        let name = if name.chars().count() > MAX_TAG_LEN {
            name.chars().take(MAX_TAG_LEN).collect::<String>()
        } else {
            name
        };
        if !out.iter().any(|x| x == &name) {
            out.push(name);
        }
        if out.len() >= MAX_TAGS {
            break;
        }
    }
    out.join(",")
}

/// 落库串 → 标签数组（与 encode_tags 互为逆运算；老库空串 → 空数组）
fn decode_tags(s: &str) -> Vec<String> {
    s.split(',')
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_string())
        .collect()
}

/// 全库出现过的标签名（去重、按首次出现顺序）——弹窗顶部「已有标签」行用它，
/// 也是新建/编辑时标签候选的来源。空标签不返回。
pub fn all_tags(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT tags FROM snippets WHERE tags <> '' ORDER BY id DESC")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut out: Vec<String> = Vec::new();
    for r in rows {
        for t in decode_tags(&r?) {
            if !out.contains(&t) {
                out.push(t);
            }
        }
    }
    Ok(out)
}

/// 置顶优先，其次复制次数，再次最近复制时间，最后按 id 倒序保证唯一性
pub fn list(conn: &Connection) -> Result<Vec<Snippet>> {
    let mut stmt = conn.prepare(
        "SELECT id, title, content, is_pinned, copy_count, last_copied_at, created_at, updated_at, tags
         FROM snippets
         ORDER BY is_pinned DESC, copy_count DESC, last_copied_at DESC, id DESC",
    )?;
    let rows = stmt.query_map([], row_to_snippet)?;
    rows.collect()
}

/// 全局搜索：标题 / 正文 LIKE，排序口径与 list 一致（置顶优先），上限 10 条
pub fn search(conn: &Connection, keyword: &str) -> Result<Vec<Snippet>> {
    let pattern = format!("%{}%", keyword);
    let mut stmt = conn.prepare(
        "SELECT id, title, content, is_pinned, copy_count, last_copied_at, created_at, updated_at, tags
         FROM snippets
         WHERE title LIKE ?1 OR content LIKE ?1
         ORDER BY is_pinned DESC, copy_count DESC, last_copied_at DESC, id DESC
         LIMIT 10",
    )?;
    let rows = stmt.query_map(params![pattern], row_to_snippet)?;
    rows.collect()
}

pub fn get(conn: &Connection, id: i64) -> Result<Snippet> {
    conn.query_row(
        "SELECT id, title, content, is_pinned, copy_count, last_copied_at, created_at, updated_at, tags
         FROM snippets WHERE id = ?1",
        params![id],
        row_to_snippet,
    )
}

pub fn create(conn: &Connection, title: &str, content: &str, tags: &[String]) -> Result<Snippet> {
    let ts = now();
    conn.execute(
        "INSERT INTO snippets (title, content, tags, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
        params![title, content, encode_tags(tags), ts],
    )?;
    get(conn, conn.last_insert_rowid())
}

pub fn update(conn: &Connection, id: i64, title: &str, content: &str, tags: &[String]) -> Result<Snippet> {
    let affected = conn.execute(
        "UPDATE snippets SET title = ?1, content = ?2, tags = ?3, updated_at = ?4 WHERE id = ?5",
        params![title, content, encode_tags(tags), now(), id],
    )?;
    if affected == 0 {
        // 带 NOT_FOUND 前缀：扩展桥调用方据此与服务器错误区分，不再盲目重试
        return Err(rusqlite::Error::InvalidParameterName(format!(
            "NOT_FOUND: 提示词 {id} 不存在"
        )));
    }
    get(conn, id)
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM snippets WHERE id = ?1", params![id])?;
    Ok(())
}

pub fn toggle_pin(conn: &Connection, id: i64) -> Result<Snippet> {
    let affected = conn.execute(
        "UPDATE snippets SET is_pinned = CASE WHEN is_pinned = 1 THEN 0 ELSE 1 END, updated_at = ?1 WHERE id = ?2",
        params![now(), id],
    )?;
    if affected == 0 {
        return Err(rusqlite::Error::InvalidParameterName(format!(
            "NOT_FOUND: 提示词 {id} 不存在"
        )));
    }
    get(conn, id)
}

/// 记一次复制。copy_count / last_copied_at 是**本机统计**、不在同步载荷里：
/// 不碰 `updated_at`——触发器列清单也不含这两列，所以这次写入既不推进 sync_updated_at、
/// 也不进 outbox（旧实现每次复制都把本地戳推到手机编辑之后，等于用「我刚复制过」
/// 压掉「手机刚改了这条」）。
pub fn record_copy(conn: &Connection, id: i64) -> Result<Snippet> {
    conn.execute(
        "UPDATE snippets SET copy_count = copy_count + 1, last_copied_at = ?1 WHERE id = ?2",
        params![now(), id],
    )?;
    get(conn, id)
}

pub fn row_to_snippet(row: &rusqlite::Row) -> Result<Snippet> {
    Ok(Snippet {
        id: row.get(0)?,
        title: row.get(1)?,
        content: row.get(2)?,
        is_pinned: row.get(3)?,
        copy_count: row.get(4)?,
        tags: decode_tags(&row.get::<_, String>(8)?),
        last_copied_at: row.get(5)?,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_in_memory;

    fn setup() -> Connection {
        init_in_memory().unwrap()
    }

    #[test]
    fn create_sets_defaults() {
        let conn = setup();
        let s = create(&conn, "翻译助手", "把下面内容翻译成英文", &[]).unwrap();
        assert_eq!(s.title, "翻译助手");
        assert_eq!(s.content, "把下面内容翻译成英文");
        assert!(!s.is_pinned);
        assert_eq!(s.copy_count, 0);
        assert_eq!(s.last_copied_at, "");
        assert!(!s.created_at.is_empty());
        assert!(!s.updated_at.is_empty());
    }

    #[test]
    fn list_default_sorts_by_id_desc() {
        let conn = setup();
        let a = create(&conn, "A", "内容 A", &[]).unwrap();
        let b = create(&conn, "B", "内容 B", &[]).unwrap();
        let list = list(&conn).unwrap();
        // 未置顶且无复制记录时，按 id DESC
        assert_eq!(list.iter().map(|s| s.id).collect::<Vec<_>>(), vec![b.id, a.id]);
    }

    #[test]
    fn pinned_ranks_above_frequency() {
        let conn = setup();
        let frequent = create(&conn, "高频", "x", &[]).unwrap();
        record_copy(&conn, frequent.id).unwrap();
        record_copy(&conn, frequent.id).unwrap();
        let pinned = create(&conn, "置顶", "x", &[]).unwrap();
        toggle_pin(&conn, pinned.id).unwrap();
        let list = list(&conn).unwrap();
        assert_eq!(list[0].id, pinned.id);
        assert!(list[0].is_pinned);
        assert_eq!(list[1].id, frequent.id);
    }

    #[test]
    fn list_orders_by_copy_count_desc() {
        let conn = setup();
        let a = create(&conn, "A", "x", &[]).unwrap();
        let b = create(&conn, "B", "x", &[]).unwrap();
        record_copy(&conn, a.id).unwrap();
        record_copy(&conn, a.id).unwrap();
        record_copy(&conn, b.id).unwrap();
        let list = list(&conn).unwrap();
        assert_eq!(list[0].id, a.id);
        assert_eq!(list[0].copy_count, 2);
        assert_eq!(list[1].id, b.id);
        assert_eq!(list[1].copy_count, 1);
    }

    #[test]
    fn toggle_pin_flips_and_persists() {
        let conn = setup();
        let s = create(&conn, "T", "C", &[]).unwrap();
        assert!(!s.is_pinned);
        let pinned = toggle_pin(&conn, s.id).unwrap();
        assert!(pinned.is_pinned);
        let unpinned = toggle_pin(&conn, s.id).unwrap();
        assert!(!unpinned.is_pinned);
    }

    #[test]
    fn record_copy_updates_count_and_timestamp() {
        let conn = setup();
        let s = create(&conn, "T", "C", &[]).unwrap();
        let copied = record_copy(&conn, s.id).unwrap();
        assert_eq!(copied.copy_count, 1);
        assert!(!copied.last_copied_at.is_empty());
        let again = record_copy(&conn, s.id).unwrap();
        assert_eq!(again.copy_count, 2);
        // 时间戳单调不减（同秒内可能相等）
        assert!(again.last_copied_at >= copied.last_copied_at);
    }

    #[test]
    fn update_changes_title_and_content() {
        let conn = setup();
        let s = create(&conn, "旧标题", "旧内容", &[]).unwrap();
        let updated = update(&conn, s.id, "新标题", "新内容", &["新标签".to_string()]).unwrap();
        assert_eq!(updated.title, "新标题");
        assert_eq!(updated.content, "新内容");
    }

    #[test]
    fn delete_removes_snippet() {
        let conn = setup();
        let s = create(&conn, "临时", "x", &[]).unwrap();
        delete(&conn, s.id).unwrap();
        assert!(get(&conn, s.id).is_err());
        assert!(list(&conn).unwrap().is_empty());
    }

    #[test]
    fn tags_roundtrip_and_normalization() {
        let conn = setup();
        // trim / 去空 / 去重（保留首现顺序）/ 去逗号
        let s = create(
            &conn,
            "带标签",
            "内容",
            &[
                "  写作  ".to_string(),
                "".to_string(),
                "写作".to_string(),
                "a,b".to_string(),
                "翻译".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(s.tags, vec!["写作", "a b", "翻译"]);

        let updated = update(
            &conn,
            s.id,
            "带标签",
            "内容",
            &["新分类".to_string()],
        )
        .unwrap();
        assert_eq!(updated.tags, vec!["新分类"], "update 以整份标签覆盖");
    }

    #[test]
    fn tags_default_empty_for_legacy_rows() {
        let conn = setup();
        let s = create(&conn, "无标签", "内容", &[]).unwrap();
        assert!(s.tags.is_empty());
        // 直接写空串（模拟老库补列后的存量行）也能正常读
        conn.execute("UPDATE snippets SET tags = '' WHERE id = ?1", params![s.id])
            .unwrap();
        assert!(get(&conn, s.id).unwrap().tags.is_empty());
    }

    #[test]
    fn tags_over_limit_truncated() {
        let conn = setup();
        let many: Vec<String> = (0..20).map(|i| format!("t{i}")).collect();
        let s = create(&conn, "超量", "内容", &many).unwrap();
        assert_eq!(s.tags.len(), MAX_TAGS, "标签数超上限要截断");
        // 超长标签按字符截断，不切开汉字
        let long = "标".repeat(40);
        let s2 = create(&conn, "超长", "内容", &[long]).unwrap();
        assert_eq!(s2.tags[0].chars().count(), MAX_TAG_LEN);
    }

    #[test]
    fn all_tags_dedupes_across_snippets() {
        let conn = setup();
        create(&conn, "A", "x", &["写作".to_string(), "翻译".to_string()]).unwrap();
        create(&conn, "B", "x", &["翻译".to_string(), "编程".to_string()]).unwrap();
        let tags = all_tags(&conn).unwrap();
        assert!(tags.contains(&"写作".to_string()));
        assert!(tags.contains(&"翻译".to_string()));
        assert!(tags.contains(&"编程".to_string()));
        assert_eq!(
            tags.iter().filter(|t| *t == "翻译").count(),
            1,
            "跨条目同名标签只出现一次"
        );
    }
}
