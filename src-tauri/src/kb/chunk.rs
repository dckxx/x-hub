//! 结构优先的分块（docs/knowledge-base-builtin-plan.md §6.3 / §7.8.3）。
//!
//! 默认单层：按 Markdown 标题 / DOCX 标题 / PDF 页边界/空行构造 Section，再按
//! 500–800 字封块、相邻短段合并、块间约 80 字重叠；硬上限 1,000 字。
//! 可选父子分块：父块 1,200–2,000 字（`is_parent=1`，不进 FTS/向量），
//! 子块 300–450 字 + 约 50 字重叠（`parent_id` 指回父块）。
//!
//! 预算：正文分组上限取 `CHUNK_MAX - 120 = 680`，为标题前缀（最多 160 字）与
//! 重叠尾巴（80 字）留出余量，保证最终块不超过 1,000 字硬上限。

use super::parse::{Block, ParsedDocument};

pub const CHUNK_TARGET: usize = 700;
pub const CHUNK_MIN: usize = 500;
pub const CHUNK_MAX: usize = 800;
pub const CHUNK_ABSOLUTE_MAX: usize = 1000;
pub const OVERLAP: usize = 80;

pub const PARENT_TARGET: usize = 1600;
pub const PARENT_MAX: usize = 2000;
pub const CHILD_TARGET: usize = 380;
pub const CHILD_MIN: usize = 300;
pub const CHILD_MAX: usize = 450;
pub const CHILD_OVERLAP: usize = 50;

const HEADING_PREFIX_MAX: usize = 160;
const BODY_BUDGET: usize = CHUNK_MAX - 120;

/// 待入库的块（`parent_index` 是本批次 `chunks` 数组里的下标，写库时换成真实 id）。
#[derive(Debug, Clone)]
pub struct ChunkDraft {
    pub page: Option<i64>,
    pub heading: String,
    pub text: String,
    pub char_len: i64,
    pub is_parent: bool,
    pub parent_index: Option<usize>,
    pub context_prefix: String,
}

impl ChunkDraft {
    fn new(page: Option<i64>, heading: &str, text: String) -> Self {
        let char_len = text.chars().count() as i64;
        Self {
            page,
            heading: clamp_heading(heading),
            text,
            char_len,
            is_parent: false,
            parent_index: None,
            context_prefix: String::new(),
        }
    }
}

fn clamp_heading(h: &str) -> String {
    let h = h.trim();
    if h.chars().count() <= HEADING_PREFIX_MAX {
        return h.to_string();
    }
    let mut s: String = h.chars().take(HEADING_PREFIX_MAX).collect();
    s.push('…');
    s
}

#[derive(Debug, Clone)]
struct Section {
    heading: String,
    paragraphs: Vec<(Option<i64>, String)>,
}

fn build_sections(blocks: &[Block]) -> Vec<Section> {
    let mut sections: Vec<Section> = Vec::new();
    let mut stack: Vec<(u8, String)> = Vec::new();
    let mut cur: Section = Section { heading: String::new(), paragraphs: Vec::new() };
    let mut has_para = false;

    for block in blocks {
        match block {
            Block::Heading { level, text, .. } => {
                if has_para {
                    sections.push(std::mem::replace(
                        &mut cur,
                        Section { heading: String::new(), paragraphs: Vec::new() },
                    ));
                    has_para = false;
                }
                while stack.last().is_some_and(|(l, _)| *l >= *level) {
                    stack.pop();
                }
                stack.push((*level, text.trim().to_string()));
                cur = Section {
                    heading: stack
                        .iter()
                        .map(|(_, t)| t.clone())
                        .filter(|t| !t.is_empty())
                        .collect::<Vec<_>>()
                        .join(" / "),
                    paragraphs: Vec::new(),
                };
            }
            Block::Para { text, page } => {
                if text.trim().is_empty() {
                    continue;
                }
                cur.paragraphs.push((*page, text.trim().to_string()));
                has_para = true;
            }
        }
    }
    if has_para {
        sections.push(cur);
    }
    sections
}

fn is_sentence_end(c: char) -> bool {
    matches!(c, '。' | '！' | '？' | '!' | '?' | '；' | ';' | '\n')
}

/// 把一段超长文字按句子边界拆开，再按 `max` 字符封成若干片（保留标点）。
fn split_long_text(text: &str, max: usize) -> Vec<String> {
    let max = max.max(1);
    let mut sentences: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        cur.push(ch);
        if is_sentence_end(ch) {
            let t = cur.trim();
            if !t.is_empty() {
                sentences.push(t.to_string());
            }
            cur.clear();
        }
    }
    if !cur.trim().is_empty() {
        sentences.push(cur.trim().to_string());
    }
    let mut out: Vec<String> = Vec::new();
    let mut buf = String::new();
    let mut buf_len = 0usize;
    let push_buf = |out: &mut Vec<String>, buf: &mut String, buf_len: &mut usize| {
        if !buf.is_empty() {
            out.push(std::mem::take(buf));
            *buf_len = 0;
        }
    };
    for s in sentences {
        let slen = s.chars().count();
        if slen > max {
            push_buf(&mut out, &mut buf, &mut buf_len);
            let chars: Vec<char> = s.chars().collect();
            for piece in chars.chunks(max) {
                out.push(piece.iter().collect());
            }
            continue;
        }
        if buf_len + slen > max {
            push_buf(&mut out, &mut buf, &mut buf_len);
        }
        buf.push_str(&s);
        buf_len += slen;
    }
    push_buf(&mut out, &mut buf, &mut buf_len);
    out
}

/// 把 section 的段落拆成长度不超过 `limit` 的单元（保留页码）。
fn make_units(paragraphs: &[(Option<i64>, String)], limit: usize) -> Vec<(Option<i64>, String)> {
    let mut out = Vec::new();
    for (page, p) in paragraphs {
        let len = p.chars().count();
        if len <= limit {
            out.push((*page, p.clone()));
        } else {
            for piece in split_long_text(p, limit) {
                out.push((*page, piece));
            }
        }
    }
    out
}

/// 贪心合组：相邻单元合并到不超过 `max`；末尾不足 80 字的小尾巴尽量并入上一组。
fn group_units(units: Vec<(Option<i64>, String)>, max: usize) -> Vec<(Option<i64>, String)> {
    let mut groups: Vec<(Option<i64>, String)> = Vec::new();
    for (page, unit) in units {
        let ulen = unit.chars().count();
        if let Some((_, last)) = groups.last_mut() {
            let llen = last.chars().count();
            if llen + 1 + ulen <= max {
                if !last.is_empty() {
                    last.push('\n');
                }
                last.push_str(&unit);
                continue;
            }
        }
        groups.push((page, unit));
    }
    if groups.len() >= 2 {
        let last_len = groups.last().map(|(_, t)| t.chars().count()).unwrap_or(0);
        if last_len < 80 {
            let prev_len = groups[groups.len() - 2].1.chars().count();
            if prev_len + 1 + last_len <= CHUNK_ABSOLUTE_MAX - 180 {
                let (_, tail) = groups.pop().unwrap();
                if let Some((_, prev)) = groups.last_mut() {
                    prev.push('\n');
                    prev.push_str(&tail);
                }
            }
        }
    }
    groups
}

/// 取上一块末尾约 `max` 字的尾巴（优先从一个完整句子的开头起）。
fn overlap_tail(prev: &str, max: usize) -> String {
    let chars: Vec<char> = prev.chars().collect();
    if chars.len() <= 1 {
        return String::new();
    }
    let start = chars.len().saturating_sub(max);
    let slice = &chars[start..];
    let mut cut = 0usize;
    for (i, c) in slice.iter().enumerate() {
        if is_sentence_end(*c) && i + 1 < slice.len() {
            cut = i + 1;
            break;
        }
    }
    let tail: String = slice[cut..].iter().collect();
    let tail = tail.trim().to_string();
    if tail.chars().count() < 20 {
        slice.iter().collect::<String>().trim().to_string()
    } else {
        tail
    }
}

fn compose_chunk(
    heading: &str,
    groups: &[(Option<i64>, String)],
    with_heading: bool,
    last_tail: &mut String,
) -> Vec<ChunkDraft> {
    let mut out = Vec::new();
    for (i, (page, body)) in groups.iter().enumerate() {
        let mut text = String::new();
        if i == 0 && with_heading && !heading.trim().is_empty() {
            text.push_str(&clamp_heading(heading));
            text.push('\n');
        }
        if !last_tail.is_empty() && !body.starts_with(last_tail.as_str()) {
            text.push_str(last_tail);
        }
        text.push_str(body);
        let draft = ChunkDraft::new(*page, heading, text);
        *last_tail = overlap_tail(&draft.text, OVERLAP);
        out.push(draft);
    }
    out
}

/// 默认单层分块。
pub fn chunk_single_layer(sections: &[Section]) -> Vec<ChunkDraft> {
    let mut out = Vec::new();
    let mut last_tail = String::new();
    for section in sections {
        if section.paragraphs.is_empty() {
            continue;
        }
        let units = make_units(&section.paragraphs, BODY_BUDGET);
        let groups = group_units(units, BODY_BUDGET);
        out.extend(compose_chunk(&section.heading, &groups, true, &mut last_tail));
    }
    out
}

/// 父子分块：长小节建父块（不进 FTS/向量）+ 子块；短小节（< 300 字）保持单块。
pub fn chunk_parent_child(sections: &[Section]) -> Vec<ChunkDraft> {
    let mut out: Vec<ChunkDraft> = Vec::new();
    for section in sections {
        if section.paragraphs.is_empty() {
            continue;
        }
        let body_len: usize = section
            .paragraphs
            .iter()
            .map(|(_, p)| p.chars().count())
            .sum::<usize>()
            + section.paragraphs.len().saturating_sub(1);
        if body_len < CHILD_MIN {
            // 短小节不建父子：与默认路径同口径的单个块
            let units = make_units(&section.paragraphs, BODY_BUDGET);
            let groups = group_units(units, BODY_BUDGET);
            let mut tail = String::new();
            out.extend(compose_chunk(&section.heading, &groups, true, &mut tail));
            continue;
        }
        let units = make_units(&section.paragraphs, PARENT_MAX);
        let parents = group_units(units, PARENT_MAX);
        for (parent_page, parent_body) in parents {
            let mut parent_text = String::new();
            if !section.heading.trim().is_empty() {
                parent_text.push_str(&clamp_heading(&section.heading));
                parent_text.push('\n');
            }
            parent_text.push_str(&parent_body);
            let parent_index = out.len();
            out.push(ChunkDraft {
                page: parent_page,
                heading: clamp_heading(&section.heading),
                char_len: parent_text.chars().count() as i64,
                text: parent_text,
                is_parent: true,
                parent_index: None,
                context_prefix: String::new(),
            });

            let child_units = make_units(&[(parent_page, parent_body)], CHILD_MAX);
            let child_groups = group_units(child_units, CHILD_MAX);
            let mut prev_tail = String::new();
            for (child_page, child_body) in child_groups {
                let mut text = String::new();
                if !prev_tail.is_empty() && !child_body.starts_with(prev_tail.as_str()) {
                    text.push_str(&prev_tail);
                }
                text.push_str(&child_body);
                let char_len = text.chars().count() as i64;
                prev_tail = overlap_tail(&text, CHILD_OVERLAP);
                out.push(ChunkDraft {
                    page: child_page,
                    heading: clamp_heading(&section.heading),
                    text,
                    char_len,
                    is_parent: false,
                    parent_index: Some(parent_index),
                    context_prefix: String::new(),
                });
            }
        }
    }
    out
}

/// 入口：按是否开启父子分块返回块草稿（按文档顺序；父块排在其子块之前）。
pub fn chunk_document(doc: &ParsedDocument, parent_child: bool) -> Vec<ChunkDraft> {
    let sections = build_sections(&doc.blocks);
    if parent_child {
        chunk_parent_child(&sections)
    } else {
        chunk_single_layer(&sections)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kb::parse::{parse_markdown_text, Block};

    fn doc_with(paras: &[(&str, usize)]) -> ParsedDocument {
        let mut blocks = Vec::new();
        for (heading, n) in paras {
            blocks.push(Block::Heading { level: 2, text: (*heading).into(), page: None });
            let body = "这是一个用于测试的句子，包含足够长度的内容来构成知识片段。".repeat(*n);
            blocks.push(Block::Para { text: body, page: None });
        }
        ParsedDocument { title: "测试".into(), blocks, page_count: None }
    }

    #[test]
    fn heading_path_and_first_chunk_heading_text() {
        let md = "# 产品手册\n\n## 2.4 定价结论\n\n当前月付续费率为 23%，我们建议把年付设为主推方案。\n\n## 2.5 折扣策略\n\n年付折扣定为 8 折。";
        let d = parse_markdown_text(md, "产品手册");
        let chunks = chunk_document(&d, false);
        assert!(chunks.len() >= 2);
        assert!(chunks.iter().any(|c| c.heading == "产品手册 / 2.4 定价结论"));
        assert!(chunks.iter().any(|c| c.heading == "产品手册 / 2.5 折扣策略"));
        assert!(chunks.iter().any(|c| c.text.contains("2.4 定价结论") && c.text.contains("当前月付续费率")));
        assert_eq!(chunks[0].page, None);
        for c in &chunks {
            assert!(c.char_len <= CHUNK_ABSOLUTE_MAX as i64, "块超硬上限: {}", c.char_len);
            assert_eq!(c.char_len, c.text.chars().count() as i64);
            assert!(!c.is_parent);
        }
    }

    #[test]
    fn short_paragraphs_merge_into_a_chunk_and_long_ones_split() {
        let d = doc_with(&[("A", 0)]);
        // 用一个很短的 section 验证合并（原 text 为空 -> 没有块）
        assert!(chunk_document(&ParsedDocument { title: "t".into(), blocks: d.blocks.clone(), page_count: None }, false).is_empty());
        let mut blocks = vec![Block::Heading { level: 2, text: "小节".into(), page: None }];
        for _ in 0..8 {
            blocks.push(Block::Para { text: "短段内容。".repeat(6), page: None });
        }
        // 再加一个超长段（远大于 800 字）
        blocks.push(Block::Para { text: "这是一个很长的句子。".repeat(300), page: None });
        let doc = ParsedDocument { title: "t".into(), blocks, page_count: None };
        let chunks = chunk_document(&doc, false);
        assert!(chunks.len() > 2, "超长段必须被切开");
        assert!(chunks.iter().all(|c| c.char_len <= CHUNK_ABSOLUTE_MAX as i64));
    }

    #[test]
    fn consecutive_chunks_overlap_and_page_is_preserved() {
        let blocks = vec![
            Block::Para { text: "第一页讲定价。".repeat(110), page: Some(1) },
            Block::Para { text: "第二页讲折扣。".repeat(110), page: Some(2) },
        ];
        let doc = ParsedDocument { title: "t".into(), blocks, page_count: Some(2) };
        let chunks = chunk_document(&doc, false);
        assert!(chunks.len() >= 2);
        assert_eq!(chunks[0].page, Some(1));
        assert!(chunks.iter().any(|c| c.page == Some(2)));
        // 后面块的开头应含上一块的一部分尾文（抽查倒数 20 字符）
        let prev = &chunks[0].text;
        let tail: String = prev.chars().skip(prev.chars().count().saturating_sub(15)).collect();
        assert!(chunks[1].text.contains(&tail), "下一块应带上一块尾部的重叠");
    }

    #[test]
    fn parent_child_flags_and_parent_links_are_consistent() {
        let d = doc_with(&[("第一章", 30)]);
        let chunks = chunk_document(&d, true);
        let parents: Vec<(usize, &ChunkDraft)> = chunks
            .iter()
            .enumerate()
            .filter(|(_, c)| c.is_parent)
            .collect();
        assert!(!parents.is_empty(), "长小节必须生成父块");
        let children: Vec<&ChunkDraft> = chunks.iter().filter(|c| !c.is_parent).collect();
        assert!(!children.is_empty());
        for child in children {
            let pidx = child.parent_index.expect("子块必须指向父块");
            assert!(chunks[pidx].is_parent);
            assert!(child.char_len <= (CHILD_MAX + CHILD_OVERLAP + 10) as i64, "child len {}", child.char_len);
        }
        for (idx, p) in parents {
            assert!(!chunks[idx..].iter().take(1).any(|c| c.is_parent && c.text.is_empty()));
            assert!(p.char_len <= PARENT_MAX as i64 + HEADING_PREFIX_MAX as i64 + 2);
        }
    }

    #[test]
    fn short_section_stays_single_chunk_in_parent_child_mode() {
        let blocks = vec![
            Block::Heading { level: 2, text: "短节".into(), page: None },
            Block::Para { text: "只有一小段话。".into(), page: None },
        ];
        let doc = ParsedDocument { title: "t".into(), blocks, page_count: None };
        let chunks = chunk_document(&doc, true);
        assert_eq!(chunks.len(), 1);
        assert!(!chunks[0].is_parent);
        assert!(chunks[0].parent_index.is_none());
    }
}
