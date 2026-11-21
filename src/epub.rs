use std::collections::HashMap;
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use anyhow::{Context, Result};
use epub::doc::{EpubDoc, NavPoint};
use regex::Regex;

use crate::models::Chapter;

pub fn extract_epub_chapters(path: &Path) -> Result<Vec<Chapter>> {
    let doc = EpubDoc::new(path).with_context(|| format!("Failed to open EPUB file: {:?}", path))?;
    Ok(extract_chapters(doc))
}

/// Same as [`extract_epub_chapters`], from the file's contents (for the web viewer).
pub fn extract_epub_chapters_from_bytes(bytes: Vec<u8>) -> Result<Vec<Chapter>> {
    let doc = EpubDoc::from_reader(Cursor::new(bytes)).context("Failed to open EPUB file")?;
    Ok(extract_chapters(doc))
}

fn extract_chapters<R: Read + Seek>(mut doc: EpubDoc<R>) -> Vec<Chapter> {

    // TOC titles by content path (fragment stripped); nested entries override their parents
    fn collect(points: &[NavPoint], titles: &mut HashMap<PathBuf, String>) {
        for p in points {
            let src = p.content.to_string_lossy();
            titles.insert(PathBuf::from(src.split('#').next().unwrap_or_default()), p.label.trim().to_string());
            collect(&p.children, titles);
        }
    }
    let mut toc_titles = HashMap::new();
    collect(&doc.toc, &mut toc_titles);

    let spine: Vec<PathBuf> = doc.spine.iter().filter_map(|s| doc.resources.get(&s.idref)).map(|r| r.path.clone()).collect();
    let mut chapters = Vec::new();
    for file in spine {
        // Skip obvious non-content files
        let name = file.to_string_lossy().to_lowercase();
        if name.contains("cover") || name.contains("information") {
            continue;
        }
        let Some(content) = doc.get_resource_str_by_path(&file) else { continue };
        let Some(Cleaned { title: html_title, heading, text }) = clean_xhtml(&content) else { continue };
        let title = toc_titles.get(&file).cloned().or(html_title).or(heading)
            .unwrap_or_else(|| format!("Chapter {:02}", chapters.len() + 1));
        chapters.push(Chapter { index: 0, title, text });
    }
    crate::models::adjust_chapter_indices(&mut chapters);
    chapters
}

macro_rules! re {
    ($name:ident, $pat:literal) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
    };
}
re!(RE_TITLE, r"(?is)<title\b[^>]*>(.*?)</title>");
re!(RE_HEAD, r"(?is)<head\b[^>]*>.*?</head>");
re!(RE_RT, r"(?is)<rt\b[^>]*>.*?</rt>");
re!(RE_RP, r"(?is)<rp\b[^>]*>.*?</rp>");
re!(RE_BREAK, r"(?i)<(?:br|/p|/div|/h[1-6])\b[^>]*>");
// Whitespace between tags: the file's own line breaks and indentation, which a browser does not show (never the
// full-width space, which is text)
re!(RE_BETWEEN_TAGS, r">[\r\n\t ]+<");
// A <br/> that ends a block adds no line in a browser: <p><br/></p> is one empty line, as <p>text<br/></p> is one line
re!(RE_BLOCK_END_BR, r"(?i)<br\b[^>]*>(</(?:p|div|h[1-6])\s*>)");
re!(RE_HEADING, r"(?is)<h[1-6]\b[^>]*>(.*?)</h[1-6]\s*>");
re!(RE_TAG, r"<[^>]+>");
re!(RE_ENTITY, r"&(#[0-9]+|#[xX][0-9a-fA-F]+|nbsp|quot|apos|lt|gt|amp);");

/// A spine file's text, and what may title it.
struct Cleaned {
    /// The `<title>`, if not empty
    title: Option<String>,
    /// The heading the text started with, which the text leaves out (readers show the chapter's title already)
    heading: Option<String>,
    /// The plain text, ruby readings removed: one line per paragraph, an empty line for each blank paragraph
    text: String,
}

/// The file's text, or `None` when it has none (a cover, an image page).
fn clean_xhtml(xhtml: &str) -> Option<Cleaned> {
    let title = RE_TITLE.captures(xhtml).map(|c| c[1].trim().to_string()).filter(|t| !t.is_empty() && t != "Untitled");
    let text = RE_HEAD.replace_all(xhtml, "");
    // Crucial for Japanese text: drop ruby annotations (<rt>, <rp>) with their contents
    let text = RE_RT.replace_all(&text, "");
    let text = RE_RP.replace_all(&text, "");
    let text = RE_BETWEEN_TAGS.replace_all(&text, "><");
    let text = RE_BLOCK_END_BR.replace_all(&text, "$1");
    // The heading the text starts with (nothing but tags before it): the chapter's title, not its text
    let leading = RE_HEADING.captures(&text).filter(|c| {
        let before = &text[..c.get(0).map_or(0, |m| m.start())];
        decode(&RE_TAG.replace_all(before, "")).trim().is_empty()
    });
    let heading = leading.as_ref().map(|c| decode(&RE_TAG.replace_all(&c[1], "")).trim().to_string()).filter(|h| !h.is_empty());
    let all = to_plain(&text);
    if all.trim().is_empty() {
        return None;
    }
    let text = match leading.and_then(|c| c.get(0)) {
        Some(m) => to_plain(&format!("{}{}", &text[..m.start()], &text[m.end()..])),
        None => all,
    };
    // One line break after the last paragraph, not an empty line per closing block
    let text = format!("{}\n", text.trim_end_matches('\n'));
    Some(Cleaned { title, heading, text })
}

/// The text of markup with whitespace between tags already removed: line breaks for blocks, no tags, entities decoded.
fn to_plain(markup: &str) -> String {
    let text = RE_BREAK.replace_all(markup, "\n");
    decode(&RE_TAG.replace_all(&text, ""))
}

fn decode(text: &str) -> String {
    // Single pass, so an escaped "&amp;lt;" stays "&lt;"
    let text = RE_ENTITY.replace_all(text, |c: &regex::Captures| {
        let entity = &c[1];
        let code = match entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => entity.strip_prefix('#').and_then(|dec| dec.parse().ok()),
        };
        match (entity, code) {
            (_, Some(code)) => char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER).to_string(),
            ("nbsp", _) => " ".into(),
            ("quot", _) => "\"".into(),
            ("apos", _) => "'".into(),
            ("lt", _) => "<".into(),
            ("gt", _) => ">".into(),
            _ => "&".into(),
        }
    });
    text.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(xhtml: &str) -> String {
        clean_xhtml(xhtml).map(|c| c.text).unwrap_or_default()
    }

    #[test]
    fn decodes_named_and_numeric_entities_once() {
        assert_eq!(text("<p>a&#8212;b&#x2014;c&nbsp;&lt;d&gt; &amp;lt; &quot;</p>"), "a—b—c <d> &lt; \"\n");
    }

    #[test]
    fn one_line_per_paragraph_and_one_empty_line_per_blank_paragraph() {
        let xhtml = "<html><head><title>プロローグ</title></head><body><h1>プロローグ</h1><div>\n<p>　一つ目、</p>\n<p>　二つ目。</p>\n<p><br /></p>\n<p>　三つ目。<br/></p>\n</div></body></html>";
        let cleaned = clean_xhtml(xhtml).unwrap();
        assert_eq!(cleaned.text, "　一つ目、\n　二つ目。\n\n　三つ目。\n");
        // The leading heading titles the chapter and is not part of its text
        assert_eq!(cleaned.heading.as_deref(), Some("プロローグ"));
        // A heading after text stays text; the full-width space is text, never whitespace between tags
        assert_eq!(text("<p>前</p><h2>見出し</h2><p>　</p>"), "前\n見出し\n　\n");
        // A file with only a heading still has text: it stays a chapter
        assert_eq!(clean_xhtml("<body><h1>第一部</h1></body>").map(|c| c.text), Some("\n".to_string()));
        assert!(clean_xhtml("<body><img src=\"cover.jpg\"/></body>").is_none());
    }
}
