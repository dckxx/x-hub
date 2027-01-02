//! 资料解析：md / txt / docx / pdf（文字层）/ html。
//! 只做本地提取，不做 OCR；扫描版 PDF 明确走 `NeedsOcr`，不假装可检索。

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use quick_xml::events::Event;
use quick_xml::Reader;
use scraper::{Html, Selector};

/// 解析后的结构块（标题 / 正文段落）。正文块携带起始页码（PDF）或 None。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading { level: u8, text: String, page: Option<i64> },
    Para { text: String, page: Option<i64> },
}

#[derive(Debug, Clone)]
pub struct ParsedDocument {
    pub title: String,
    pub blocks: Vec<Block>,
    pub page_count: Option<i64>,
}

#[derive(Debug, Clone)]
pub enum ParsedContent {
    Parsed(ParsedDocument),
    NeedsOcr { page_count: i64 },
}

impl ParsedDocument {
    /// 去掉标题后的正文总字数（按字符计，含空白前先过滤）
    pub fn text_char_count(&self) -> usize {
        self.blocks
            .iter()
            .map(|b| match b {
                Block::Heading { text, .. } | Block::Para { text, .. } => {
                    text.chars().filter(|c| !c.is_whitespace()).count()
                }
            })
            .sum()
    }
}

/// 按扩展名解析文件。
pub fn parse_file(path: &Path, ext: &str, fallback_title: &str) -> Result<ParsedContent, String> {
    let ext = ext.trim_start_matches('.').to_ascii_lowercase();
    match ext.as_str() {
        "md" | "markdown" | "txt" => {
            let raw = read_text_file(path)?;
            let doc = if ext == "txt" {
                parse_plain_text(&raw, fallback_title)
            } else {
                parse_markdown_text(&raw, fallback_title)
            };
            Ok(ParsedContent::Parsed(doc))
        }
        "docx" => parse_docx(path, fallback_title).map(ParsedContent::Parsed),
        "pdf" => parse_pdf(path, fallback_title),
        "html" | "htm" => {
            let bytes = std::fs::read(path).map_err(|e| format!("读取文件失败：{e}"))?;
            let html = decode_html(&bytes, "");
            parse_html(&html, fallback_title).map(ParsedContent::Parsed)
        }
        _ => Err(format!(
            "不支持的文件格式「.{ext}」：目前支持 Markdown、TXT、DOCX、有文字层的 PDF 与 HTML"
        )),
    }
}

fn read_text_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取文件失败：{e}"))?;
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok(s.to_string()),
        Err(_) => {
            // 中文资料常见 GBK 编码：UTF-8 解不开时用 GBK 再试一次（lossy 保底，不假装完整）
            let (cow, _, had_errors) = encoding_rs::GBK.decode(bytes);
            if !had_errors {
                Ok(cow.into_owned())
            } else {
                Ok(String::from_utf8_lossy(bytes).into_owned())
            }
        }
    }
}

/// HTML 字节 → 字符串：优先按 Content-Type 的 charset，其次猜 UTF-8，失败回退 GBK。
pub fn decode_html(bytes: &[u8], content_type: &str) -> String {
    let ct_lower = content_type.to_ascii_lowercase();
    if let Some(pos) = ct_lower.find("charset=") {
        let label = ct_lower[pos + 8..]
            .split(|c: char| c == ';' || c.is_whitespace())
            .next()
            .unwrap_or("")
            .trim_matches('"');
        if let Some(enc) = encoding_rs::Encoding::for_label(label.as_bytes()) {
            let (cow, _, _) = enc.decode(bytes);
            return cow.into_owned();
        }
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    let (cow, _, _) = encoding_rs::GBK.decode(bytes);
    cow.into_owned()
}

fn clean_heading_text(raw: &str) -> String {
    raw.trim().trim_end_matches('#').trim().to_string()
}

/// Markdown / 纯文本 → Block 列表。围栏代码块里不识别标题。
pub fn parse_markdown_text(raw: &str, title: &str) -> ParsedDocument {
    let raw = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let mut blocks: Vec<Block> = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let mut in_code = false;

    fn flush(blocks: &mut Vec<Block>, para: &mut Vec<String>) {
        if para.is_empty() {
            return;
        }
        let text = para.join("\n").trim().to_string();
        para.clear();
        if !text.is_empty() {
            blocks.push(Block::Para { text, page: None });
        }
    }

    for line in raw.replace("\r\n", "\n").replace('\r', "\n").lines() {
        let trimmed = line.trim_start();
        let fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if fence {
            in_code = !in_code;
            if let Some(p) = para.last_mut() {
                p.push_str("\n");
                p.push_str(line);
            } else {
                para.push(line.to_string());
            }
            continue;
        }
        if !in_code {
            let hashes = trimmed.chars().take_while(|&c| c == '#').count();
            if (1..=6).contains(&hashes) {
                let rest = &trimmed[hashes..];
                if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t') {
                    flush(&mut blocks, &mut para);
                    let text = clean_heading_text(rest);
                    if !text.is_empty() {
                        blocks.push(Block::Heading {
                            level: hashes as u8,
                            text,
                            page: None,
                        });
                    }
                    continue;
                }
            }
        }
        if line.trim().is_empty() {
            flush(&mut blocks, &mut para);
        } else {
            para.push(line.trim_end().to_string());
        }
    }
    flush(&mut blocks, &mut para);

    let heading_title = blocks.iter().find_map(|b| match b {
        Block::Heading { level: 1, text, .. } if !text.is_empty() => Some(text.clone()),
        _ => None,
    });
    let title = match title.trim() {
        "" => heading_title.unwrap_or_else(|| "未命名资料".to_string()),
        t => t.to_string(),
    };
    ParsedDocument { title, blocks, page_count: None }
}

pub fn parse_plain_text(raw: &str, title: &str) -> ParsedDocument {
    let raw = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let blocks = raw
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split("\n\n")
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .map(|p| Block::Para { text: p.to_string(), page: None })
        .collect::<Vec<_>>();
    ParsedDocument {
        title: if title.trim().is_empty() { "未命名资料".into() } else { title.trim().into() },
        blocks,
        page_count: None,
    }
}

fn local_name(qname: &str) -> String {
    let s = qname.rsplit(':').next().unwrap_or("");
    s.to_string()
}

fn attr_val(e: &quick_xml::events::BytesStart<'_>, reader: &Reader<&[u8]>, wanted_suffix: &str) -> Option<String> {
    for a in e.attributes().with_checks(false).flatten() {
        let name = local_name(a.key.as_ref());
        if name == wanted_suffix {
            if let Ok(v) = a.unescape_value() {
                return Some(v.into_owned());
            }
            let _ = reader;
        }
    }
    None
}

/// 读取 word/styles.xml：styleId → 标题级别（1..=4）。兼容中文 Word 的「标题 1」与 outlineLvl。
fn docx_heading_styles(styles_xml: Option<&str>) -> HashMap<String, u8> {
    let mut map = HashMap::new();
    let Some(xml) = styles_xml else { return map };
    let mut reader = Reader::from_str(xml);
    let mut cur_id: Option<String> = None;
    let mut cur_level: Option<u8> = None;
    let mut is_style = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "style" {
                    is_style = true;
                    cur_id = attr_val(&e, &reader, "styleId");
                    cur_level = None;
                } else if is_style && name == "outlineLvl" {
                    if let Some(v) = attr_val(&e, &reader, "val").and_then(|v| v.parse::<i64>().ok()) {
                        if (0..=8).contains(&v) {
                            cur_level = Some((v + 1).min(4) as u8);
                        }
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                let name = local_name(e.name().as_ref());
                if is_style && name == "outlineLvl" {
                    if let Some(v) = attr_val(&e, &reader, "val").and_then(|v| v.parse::<i64>().ok()) {
                        if (0..=8).contains(&v) {
                            cur_level = Some((v + 1).min(4) as u8);
                        }
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref());
                if is_style && name == "style" {
                    if let Some(id) = cur_id.take() {
                        let lower = id.to_ascii_lowercase();
                        let level = cur_level.or_else(|| {
                            if let Some(rest) = lower.strip_prefix("heading") {
                                rest.trim().parse::<u8>().ok().filter(|n| (1..=6).contains(n))
                            } else if let Some(rest) = lower.strip_prefix("标题") {
                                rest.trim().parse::<u8>().ok().filter(|n| (1..=6).contains(n))
                            } else {
                                None
                            }
                        });
                        if let Some(lv) = level {
                            map.insert(id, lv.min(4));
                        }
                    }
                    is_style = false;
                    cur_level = None;
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
    }
    map
}

/// DOCX 内部 XML 的解压上限：防压缩炸弹（100 MB 的 zip 解压出几 GB 的 XML 吃光内存）
const MAX_DOCX_XML_BYTES: u64 = 64 * 1024 * 1024;

fn zip_entry_string(zip: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<String> {
    let mut f = zip.by_name(name).ok()?;
    if f.size() > MAX_DOCX_XML_BYTES {
        return None;
    }
    let mut s = String::new();
    f.take(MAX_DOCX_XML_BYTES + 1).read_to_string(&mut s).ok()?;
    if s.len() as u64 > MAX_DOCX_XML_BYTES {
        return None;
    }
    Some(s)
}

pub fn parse_docx(path: &Path, fallback_title: &str) -> Result<ParsedDocument, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("打开 DOCX 失败：{e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("DOCX 不是有效的压缩包：{e}"))?;
    let document_xml = zip_entry_string(&mut archive, "word/document.xml")
        .ok_or_else(|| "DOCX 缺少 word/document.xml".to_string())?;
    let styles_xml = zip_entry_string(&mut archive, "word/styles.xml");
    let heading_styles = docx_heading_styles(styles_xml.as_deref());

    let mut blocks: Vec<Block> = Vec::new();
    let mut reader = Reader::from_str(&document_xml);
    reader.config_mut().trim_text(false);
    let mut in_p = false;
    let mut in_t = false;
    let mut p_style: Option<String> = None;
    let mut p_text = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "p" {
                    in_p = true;
                    p_style = None;
                    p_text.clear();
                } else if in_p && name == "pStyle" {
                    p_style = attr_val(&e, &reader, "val");
                } else if in_p && name == "t" {
                    in_t = true;
                } else if in_p && name == "tab" {
                    p_text.push('\t');
                } else if in_p && name == "br" {
                    p_text.push('\n');
                }
            }
            Ok(Event::Empty(e)) => {
                let name = local_name(e.name().as_ref());
                if in_p && name == "pStyle" {
                    p_style = attr_val(&e, &reader, "val");
                } else if in_p && name == "tab" {
                    p_text.push('\t');
                } else if in_p && name == "br" {
                    p_text.push('\n');
                }
            }
            Ok(Event::Text(e)) => {
                if in_t {
                    p_text.push_str(&e.xml10_content());
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "t" {
                    in_t = false;
                } else if name == "p" && in_p {
                    let text = p_text.trim().to_string();
                    if !text.is_empty() {
                        let level = p_style.as_deref().and_then(|s| heading_styles.get(s).copied());
                        match level {
                            Some(lv) => blocks.push(Block::Heading { level: lv, text, page: None }),
                            None => blocks.push(Block::Para { text, page: None }),
                        }
                    }
                    in_p = false;
                    in_t = false;
                    p_style = None;
                    p_text.clear();
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("DOCX XML 解析失败：{e}")),
            _ => {}
        }
    }

    let doc = ParsedDocument {
        title: if fallback_title.trim().is_empty() { "未命名资料".into() } else { fallback_title.trim().into() },
        blocks,
        page_count: None,
    };
    if doc.text_char_count() == 0 {
        return Err("DOCX 中没有可提取的文字".into());
    }
    Ok(doc)
}

fn normalize_pdf_line(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 页眉/页脚指纹：忽略页码里的具体数字（「第 1 页」与「第 2 页」视为同一条页脚）。
fn pdf_boundary_key(line: &str) -> String {
    normalize_pdf_line(line)
        .chars()
        .map(|c| if c.is_ascii_digit() { '#' } else { c })
        .collect()
}

fn pdf_pages_to_blocks(pages: &[Vec<String>]) -> Vec<Block> {
    let mut blocks = Vec::new();
    for (i, lines) in pages.iter().enumerate() {
        let mut para: Vec<&str> = Vec::new();
        for line in lines {
            if line.trim().is_empty() {
                if !para.is_empty() {
                    blocks.push(Block::Para {
                        text: para.join("\n").trim().to_string(),
                        page: Some(i as i64 + 1),
                    });
                    para.clear();
                }
            } else {
                para.push(line);
            }
        }
        if !para.is_empty() {
            blocks.push(Block::Para {
                text: para.join("\n").trim().to_string(),
                page: Some(i as i64 + 1),
            });
        }
    }
    blocks
}

/// 去掉在多数页面的页首/页尾重复出现的短行（页眉、页脚、页码）；返回清洗后的页行。
fn clean_pdf_headers(pages: Vec<String>) -> Vec<Vec<String>> {
    let mut all_lines: Vec<Vec<String>> = pages
        .iter()
        .map(|p| {
            p.replace("\r\n", "\n")
                .replace('\r', "\n")
                .lines()
                .map(|l| l.trim_end().to_string())
                .collect()
        })
        .collect();
    if all_lines.len() >= 2 {
        let mut freq: HashMap<String, usize> = HashMap::new();
        for lines in &all_lines {
            let nonempty: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter(|(_, l)| !l.trim().is_empty())
                .map(|(i, _)| i)
                .collect();
            let mut seen: HashSet<String> = HashSet::new();
            let mut boundary: Vec<&String> = Vec::new();
            boundary.extend(nonempty.iter().take(2).map(|&i| &lines[i]));
            boundary.extend(nonempty.iter().rev().take(2).map(|&i| &lines[i]));
            for l in boundary {
                let key = pdf_boundary_key(l);
                let n = key.chars().count();
                if (1..=80).contains(&n) && seen.insert(key.clone()) {
                    *freq.entry(key).or_insert(0) += 1;
                }
            }
        }
        let threshold = ((all_lines.len() as f64) * 0.6).ceil() as usize;
        let repeated: HashSet<String> = freq
            .into_iter()
            .filter(|(_, c)| *c >= 2 && *c >= threshold)
            .map(|(k, _)| k)
            .collect();
        if !repeated.is_empty() {
            for lines in &mut all_lines {
                let nonempty: Vec<usize> = lines
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| !l.trim().is_empty())
                    .map(|(i, _)| i)
                    .collect();
                let mut drop_idx: HashSet<usize> = HashSet::new();
                for &i in nonempty.iter().take(2).chain(nonempty.iter().rev().take(2)) {
                    if repeated.contains(&pdf_boundary_key(&lines[i])) {
                        drop_idx.insert(i);
                    }
                }
                for i in drop_idx {
                    lines[i] = String::new();
                }
            }
        }
    }
    all_lines
}

pub fn parse_pdf(path: &Path, fallback_title: &str) -> Result<ParsedContent, String> {
    // 先检测加密：给出可读提示，而不是把解密错误塞进泛化解析失败
    match lopdf::Document::load(path) {
        Ok(doc) => {
            if doc.is_encrypted() {
                return Err("PDF 已加密，暂不支持（请先去除密码保护再导入）".into());
            }
        }
        Err(e) => {
            let msg = e.to_string();
            if msg.to_lowercase().contains("password") || msg.to_lowercase().contains("encrypt") {
                return Err("PDF 已加密，暂不支持（请先去除密码保护再导入）".into());
            }
            return Err(format!("PDF 打开失败：{msg}"));
        }
    }
    let pages = pdf_extract::extract_text_by_pages(path)
        .map_err(|e| format!("PDF 文字提取失败：{e}"))?;
    if pages.is_empty() {
        return Err("PDF 中没有可提取的页".into());
    }
    let page_count = pages.len() as i64;
    let raw_total: usize = pages
        .iter()
        .map(|p| p.chars().filter(|c| !c.is_whitespace()).count())
        .sum();
    // 阈值：平均每页不足 30 个非空白字符 → 视作扫描件（只标记，不 OCR）
    if raw_total < (pages.len() * 30).max(1) {
        return Ok(ParsedContent::NeedsOcr { page_count });
    }
    let cleaned = clean_pdf_headers(pages);
    let blocks = pdf_pages_to_blocks(&cleaned);
    let title = if fallback_title.trim().is_empty() { "未命名资料".into() } else { fallback_title.trim().into() };
    Ok(ParsedContent::Parsed(ParsedDocument {
        title,
        blocks,
        page_count: Some(page_count),
    }))
}

fn normalize_html_text(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 静态 HTML 正文抽取：标题 h1-h6 按层级记，段落按 DOM 顺序输出。
pub fn parse_html(html: &str, fallback_title: &str) -> Result<ParsedDocument, String> {
    let doc = Html::parse_document(html);
    let title_sel = Selector::parse("title").unwrap();
    let title = doc
        .select(&title_sel)
        .next()
        .map(|e| normalize_html_text(&e.text().collect::<Vec<_>>().join(" ")))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| fallback_title.trim().to_string());
    let title = if title.is_empty() { "未命名资料".to_string() } else { title };

    let root_sel = Selector::parse("article, main, [role=main], body").unwrap();
    let root = doc.select(&root_sel).next();
    let block_sel = Selector::parse(
        "h1, h2, h3, h4, h5, h6, p, li, pre, blockquote, td, th, dt, dd",
    )
    .unwrap();
    let mut blocks: Vec<Block> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if let Some(root) = root {
        for el in root.select(&block_sel) {
            let tag = el.value().name();
            let text = normalize_html_text(&el.text().collect::<Vec<_>>().join(" "));
            if text.is_empty() {
                continue;
            }
            let key = format!("{tag}:{text}");
            if !seen.insert(key) {
                continue;
            }
            let is_heading = matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
            if is_heading {
                let lv = tag[1..].parse::<u8>().unwrap_or(1).min(4);
                blocks.push(Block::Heading { level: lv, text, page: None });
            } else if tag == "li" || tag == "td" || tag == "th" || tag == "dt" || tag == "dd" {
                blocks.push(Block::Para { text: format!("• {text}"), page: None });
            } else {
                blocks.push(Block::Para { text, page: None });
            }
        }
    }
    // 兜底：如果 article/main 里没有任何块（少见），用 body 再抽一遍
    if blocks.is_empty() {
        if let Some(body) = doc.select(&Selector::parse("body").unwrap()).next() {
            for el in body.select(&block_sel) {
                let text = normalize_html_text(&el.text().collect::<Vec<_>>().join(" "));
                if text.is_empty() {
                    continue;
                }
                if let Some(rest) = el.value().name().strip_prefix('h') {
                    if let Ok(lv) = rest.parse::<u8>() {
                        blocks.push(Block::Heading { level: lv.min(4), text, page: None });
                        continue;
                    }
                }
                blocks.push(Block::Para { text, page: None });
            }
        }
    }
    if blocks.is_empty() {
        return Err("这个网页没有可提取的正文（可能需要登录或由脚本渲染），请换一个静态页面或直接导入文件".into());
    }
    Ok(ParsedDocument { title, blocks, page_count: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc_fixture() -> std::path::PathBuf {
        let dir = std::env::temp_dir();
        let p = dir.join(format!("xhub-kb-fixture-{}-{}.docx", std::process::id(), chrono::Utc::now().timestamp_micros()));
        let f = std::fs::File::create(&p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opt = zip::write::SimpleFileOptions::default();
        z.start_file("word/document.xml", opt).unwrap();
        use std::io::Write;
        z.write_all(r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>第一章 定价</w:t></w:r></w:p>
<w:p><w:r><w:t>年付方案打八折，</w:t></w:r><w:r><w:t>按月续费率为 23%。</w:t></w:r></w:p>
<w:tbl><w:tr><w:tc><w:p><w:r><w:t>表格里的年付说明</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
</w:body></w:document>"#.as_bytes()).unwrap();
        z.start_file("word/styles.xml", opt).unwrap();
        z.write_all(r#"<?xml version="1.0" encoding="UTF-8"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>
</w:styles>"#.as_bytes()).unwrap();
        z.finish().unwrap();
        p
    }

    #[test]
    fn markdown_parses_headings_paragraphs_and_code_fences() {
        let md = "# 产品手册\n\n开头一段。\n\n## 2.4 定价\n\n当前月付续费率为 23%。\n\n```\n# 这不是标题\ncode\n```\n\n## 2.5 折扣\n\n年付八折。";
        let d = parse_markdown_text(md, "产品手册");
        assert_eq!(d.title, "产品手册");
        assert!(matches!(&d.blocks[0], Block::Heading { level: 1, text, .. } if text == "产品手册"));
        let h2: Vec<_> = d.blocks.iter().filter_map(|b| match b { Block::Heading { level: 2, text, .. } => Some(text.as_str()), _ => None }).collect();
        assert_eq!(h2, vec!["2.4 定价", "2.5 折扣"]);
        assert!(d.blocks.iter().any(|b| matches!(b, Block::Para { text, .. } if text.contains("# 这不是标题"))));
    }

    #[test]
    fn plain_text_splits_blank_lines() {
        let d = parse_plain_text("第一段\n第二行\n\n第二段", "txt");
        assert_eq!(d.blocks.len(), 2);
        assert_eq!(d.text_char_count(), "第一段第二行第二段".chars().count());
    }

    #[test]
    fn docx_reads_heading_styles_and_paragraph_text() {
        let p = doc_fixture();
        let d = parse_docx(&p, "测试文档").unwrap();
        assert!(d.blocks.iter().any(|b| matches!(b, Block::Heading { level: 1, text, .. } if text == "第一章 定价")));
        assert!(d.blocks.iter().any(|b| matches!(b, Block::Para { text, .. } if text.contains("年付方案打八折") && text.contains("按月续费率为 23%"))));
        assert!(d.blocks.iter().any(|b| matches!(b, Block::Para { text, .. } if text.contains("表格里的年付说明"))));
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn html_extracts_title_and_main_blocks() {
        let html = r#"<html><head><title>定价策略</title></head><body><nav>导航菜单</nav><article><h1>定价策略</h1><p>年付八折。</p><ul><li>首月年付占比 34%</li></ul></article></body></html>"#;
        let d = parse_html(html, "备用标题").unwrap();
        assert_eq!(d.title, "定价策略");
        assert!(d.blocks.iter().any(|b| matches!(b, Block::Para { text, .. } if text.contains("年付八折"))));
        assert!(d.blocks.iter().any(|b| matches!(b, Block::Para { text, .. } if text.contains("34%"))));
    }

    /// 真实中文 PDF 样例（手动跑）：XHUB_TEST_PDF_PATH 指向一份带文字层的 PDF。
    /// 只输出抽取摘要，不打印原文全文。
    #[test]
    #[ignore]
    fn live_chinese_pdf_fixture_extracts_pages() {
        let path = std::env::var("XHUB_TEST_PDF_PATH").expect("需要 XHUB_TEST_PDF_PATH");
        let parsed = parse_file(Path::new(&path), "pdf", "年度订阅测试").expect("PDF 应可解析");
        match parsed {
            ParsedContent::Parsed(doc) => {
                let text: String = doc.blocks.iter().map(|b| match b { Block::Para { text, .. } => text.as_str(), Block::Heading { text, .. } => text.as_str() }).collect::<Vec<_>>().join("\n");
                let nonws = text.chars().filter(|c| !c.is_whitespace()).count();
                eprintln!("[live] PDF pages={:?} blocks={} chars={} has_year_pay={} has_25={}", doc.page_count, doc.blocks.len(), nonws, text.contains("年付续费率"), text.contains("八折"));
                assert_eq!(doc.page_count, Some(2));
                assert!(nonws > 100, "应抽出足够正文");
                assert!(text.contains("年付续费率"), "应抽出中文正文：{}", &text.chars().take(200).collect::<String>());
                assert!(text.contains("八折"));
                assert!(doc.blocks.iter().any(|b| matches!(b, Block::Para { page: Some(1), .. })));
                assert!(doc.blocks.iter().any(|b| matches!(b, Block::Para { page: Some(2), .. })));
                // 页眉/页脚（含页码）不应进入块；正文页 2 仍应在
                assert!(!text.contains("内部资料 · 定价评审"), "重复页眉应被清理");
                assert!(!text.contains("第 1 页"), "重复页码页脚应被清理");
            }
            ParsedContent::NeedsOcr { .. } => panic!("带文字层的中文 PDF 不应判为扫描件"),
        }
    }

    #[test]
    fn pdf_header_cleanup_removes_repeated_boundary_lines() {
        let pages = vec![
            "XX 公司资料\n第一页正文，关于年付。\n内部资料\n第 1 页".to_string(),
            "XX 公司资料\n第二页正文，也讲年付。\n内部资料\n第 2 页".to_string(),
            "XX 公司资料\n第三页正文，讲的还是年付。\n内部资料\n第 3 页".to_string(),
        ];
        let cleaned = clean_pdf_headers(pages);
        assert!(!cleaned[0].iter().any(|l| l.contains("XX 公司资料")));
        assert!(!cleaned[1].iter().any(|l| l.contains("第 2 页")));
        assert!(cleaned[0].iter().any(|l| l.contains("第一页正文")));
    }
}
