//! Diagnostic scanner for words without a JMdict definition, with example sentences and TSV export.

use std::collections::HashMap;
use std::io::Write;
use std::ops::Range;

use anyhow::Result;

use crate::dictionary::Definitions;
use crate::models::Chapter;
use crate::tokenizer::{is_katakana_word, JapaneseTokenizer, ParsedWord, WordKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    Word,
    Katakana,
    ProperNoun,
    Grammar,
    Fragment,
}

impl Category {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Word => "word",
            Self::Katakana => "katakana",
            Self::ProperNoun => "proper_noun",
            Self::Grammar => "grammar",
            Self::Fragment => "fragment",
        }
    }

    pub fn all() -> [Self; 5] {
        [Self::Word, Self::Katakana, Self::ProperNoun, Self::Grammar, Self::Fragment]
    }
}

pub fn classify(word: &ParsedWord) -> Category {
    if word.proper_noun {
        Category::ProperNoun
    } else {
        match word.kind {
            WordKind::Grammar => Category::Grammar,
            WordKind::Fragment => Category::Fragment,
            WordKind::Word if is_katakana_word(&word.base_word) => Category::Katakana,
            WordKind::Word | WordKind::Number => Category::Word,
        }
    }
}

fn word_kind_str(kind: WordKind) -> &'static str {
    match kind {
        WordKind::Word => "Word",
        WordKind::Grammar => "Grammar",
        WordKind::Fragment => "Fragment",
        WordKind::Number => "Number",
    }
}

/// Matches `viewer/src/usage.rs`: looks up `base_word`, and for contractions (`WordKind::Grammar`
/// where `pronunciation != base_word`, e.g. `ん` -> `の`) also checks `pronunciation`.
pub fn has_definition(definitions: &Definitions, word: &ParsedWord) -> bool {
    if word.kind == WordKind::Number {
        return true;
    }
    if definitions.has_definition(&word.base_word, &word.pronunciation, &word.pos) {
        return true;
    }
    word.kind == WordKind::Grammar
        && !word.pronunciation.is_empty()
        && word.pronunciation != word.base_word
        && definitions.contains(&word.pronunciation)
}

fn is_sentence_end(c: char) -> bool {
    matches!(c, '。' | '！' | '？' | '!' | '?')
}

fn is_closing_bracket(c: char) -> bool {
    matches!(c, '」' | '』' | '）' | ')' | '】' | '”' | '"')
}

fn truncate_prefix(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let skip = count - max_chars;
        let tail: String = s.chars().skip(skip).collect();
        format!("…{tail}")
    }
}

fn truncate_suffix(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

pub fn sanitize_inline(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\t' | '\r' | '\n' => ' ',
            _ => c,
        })
        .collect()
}

/// Extracts the sentence around `span` in `text`, highlighting the target span as `[target]`.
pub fn extract_sentence(text: &str, span: Range<usize>) -> String {
    assert!(span.start <= span.end && span.end <= text.len(), "invalid span {span:?} for len {}", text.len());
    assert!(text.is_char_boundary(span.start) && text.is_char_boundary(span.end), "non-char-boundary span {span:?}");

    let para_start = text[..span.start].rfind('\n').map_or(0, |i| i + 1);
    let para_end = text[span.end..].find('\n').map_or(text.len(), |i| span.end + i);
    let para = &text[para_start..para_end];
    let local_start = span.start - para_start;
    let local_end = span.end - para_start;

    let sent_start = if let Some((idx, ch)) = para[..local_start].char_indices().rfind(|&(_, c)| is_sentence_end(c)) {
        let mut cursor = idx + ch.len_utf8();
        for (off, c) in para[cursor..local_start].char_indices() {
            if is_closing_bracket(c) || c.is_whitespace() {
                cursor = idx + ch.len_utf8() + off + c.len_utf8();
            } else {
                break;
            }
        }
        cursor.min(local_start)
    } else {
        para[..local_start].char_indices().find(|&(_, c)| !c.is_whitespace()).map_or(local_start, |(i, _)| i)
    };

    let sent_end = if let Some((rel_idx, ch)) = para[local_end..].char_indices().find(|&(_, c)| is_sentence_end(c)) {
        let mut cursor = local_end + rel_idx + ch.len_utf8();
        while let Some(c) = para[cursor..].chars().next() {
            if is_sentence_end(c) {
                cursor += c.len_utf8();
            } else {
                break;
            }
        }
        while let Some(c) = para[cursor..].chars().next() {
            if is_closing_bracket(c) {
                cursor += c.len_utf8();
            } else {
                break;
            }
        }
        cursor
    } else {
        let trimmed_len = para[local_end..].trim_end().len();
        local_end + trimmed_len
    };

    let prefix = truncate_prefix(&sanitize_inline(&para[sent_start..local_start]), 120);
    let target = sanitize_inline(&para[local_start..local_end]);
    let suffix = truncate_suffix(&sanitize_inline(&para[local_end..sent_end]), 120);
    format!("{prefix}[{target}]{suffix}")
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntryKey {
    pub base_word: String,
    pub pos: String,
    pub kind: &'static str,
    pub proper_noun: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Example {
    pub chapter_index: usize,
    pub chapter_title: String,
    pub sentence: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingEntry {
    pub key: EntryKey,
    pub category: Category,
    pub count: usize,
    pub chapters: usize,
    last_chapter_pos: Option<usize>,
    pub reading: String,
    pub surface: String,
    pub next_token: String,
    pub merged_hint: String,
    pub examples: Vec<Example>,
}

#[derive(Debug, Clone)]
pub struct BookReport {
    pub total_checked: usize,
    pub total_missing: usize,
    pub entries: Vec<MissingEntry>,
}

fn find_merged_hint(definitions: &Definitions, prev_surface: Option<&str>, surface: &str, next_surface: Option<&str>) -> String {
    if let Some(next) = next_surface {
        let cand = format!("{surface}{next}");
        if definitions.contains(&cand) {
            return cand;
        }
    }
    if let Some(prev) = prev_surface {
        let cand = format!("{prev}{surface}");
        if definitions.contains(&cand) {
            return cand;
        }
    }
    if let (Some(prev), Some(next)) = (prev_surface, next_surface) {
        let cand = format!("{prev}{surface}{next}");
        if definitions.contains(&cand) {
            return cand;
        }
    }
    String::new()
}

#[allow(clippy::too_many_arguments)]
fn record_missing(
    map: &mut HashMap<EntryKey, MissingEntry>,
    chapter_pos: usize,
    chapter: &Chapter,
    word: &ParsedWord,
    surface: &str,
    next_token: &str,
    merged_hint: &str,
    span: Range<usize>,
    max_examples: usize,
) {
    let key = EntryKey {
        base_word: word.base_word.clone(),
        pos: word.pos.clone(),
        kind: word_kind_str(word.kind),
        proper_noun: word.proper_noun,
    };
    let entry = map.entry(key.clone()).or_insert_with(|| MissingEntry {
        key,
        category: classify(word),
        count: 0,
        chapters: 0,
        last_chapter_pos: None,
        reading: word.pronunciation.clone(),
        surface: sanitize_inline(surface),
        next_token: sanitize_inline(next_token),
        merged_hint: merged_hint.to_string(),
        examples: Vec::new(),
    });
    entry.count += 1;
    if entry.last_chapter_pos != Some(chapter_pos) {
        entry.chapters += 1;
        entry.last_chapter_pos = Some(chapter_pos);
    }
    if entry.merged_hint.is_empty() && !merged_hint.is_empty() {
        entry.merged_hint = merged_hint.to_string();
        entry.surface = sanitize_inline(surface);
        entry.next_token = sanitize_inline(next_token);
        let sentence = extract_sentence(&chapter.text, span);
        if max_examples > 0 && !entry.examples.iter().any(|e| e.sentence == sentence) {
            if entry.examples.len() < max_examples {
                entry.examples.push(Example {
                    chapter_index: chapter.index,
                    chapter_title: sanitize_inline(&chapter.title),
                    sentence,
                });
            } else {
                entry.examples[0] = Example {
                    chapter_index: chapter.index,
                    chapter_title: sanitize_inline(&chapter.title),
                    sentence,
                };
            }
        }
        return;
    }
    if entry.examples.len() < max_examples {
        let sentence = extract_sentence(&chapter.text, span);
        if !entry.examples.iter().any(|e| e.sentence == sentence) {
            entry.examples.push(Example {
                chapter_index: chapter.index,
                chapter_title: sanitize_inline(&chapter.title),
                sentence,
            });
        }
    }
}

/// Incremental scanner over a book's chapters, allowing frame-budgeted progress in the UI.
pub struct UnknownWordScanner {
    next_chapter: usize,
    max_examples: usize,
    total_checked: usize,
    total_missing: usize,
    map: HashMap<EntryKey, MissingEntry>,
}

impl UnknownWordScanner {
    pub fn new(max_examples: usize) -> Self {
        Self {
            next_chapter: 0,
            max_examples,
            total_checked: 0,
            total_missing: 0,
            map: HashMap::new(),
        }
    }

    pub fn next_chapter(&self) -> usize {
        self.next_chapter
    }

    pub fn progress(&self, total_chapters: usize) -> f32 {
        if total_chapters == 0 {
            1.0
        } else {
            self.next_chapter as f32 / total_chapters as f32
        }
    }

    /// Scan at least one remaining chapter until all chapters are done or `should_stop()` returns `true`.
    pub fn step(
        &mut self,
        chapters: &[Chapter],
        tokenizer: &mut JapaneseTokenizer,
        definitions: &Definitions,
        mut should_stop: impl FnMut() -> bool,
    ) -> Result<bool> {
        while let Some(chapter) = chapters.get(self.next_chapter) {
            let chapter_pos = self.next_chapter;
            self.next_chapter += 1;
            let words = tokenizer.tokenize(&chapter.text)?;
            for (idx, word) in words.iter().enumerate() {
                if word.kind != WordKind::Number {
                    self.total_checked += 1;
                    if !has_definition(definitions, word) {
                        self.total_missing += 1;
                        let prev_surface = (idx > 0 && words[idx - 1].span.end == word.span.start)
                            .then(|| &chapter.text[words[idx - 1].span.clone()]);
                        let next_surface = (idx + 1 < words.len() && words[idx + 1].span.start == word.span.end)
                            .then(|| &chapter.text[words[idx + 1].span.clone()]);
                        let surface = &chapter.text[word.span.clone()];
                        let merged_hint = find_merged_hint(definitions, prev_surface, surface, next_surface);
                        record_missing(
                            &mut self.map,
                            chapter_pos,
                            chapter,
                            word,
                            surface,
                            next_surface.unwrap_or(""),
                            &merged_hint,
                            word.span.clone(),
                            self.max_examples,
                        );
                    }
                }

                // Also check counted affixes (e.g. kanji prefixes stored with WordKind::Word)
                for affix in word.affixes.iter().filter(|a| a.kind == WordKind::Word) {
                    self.total_checked += 1;
                    if !has_definition(definitions, affix) {
                        self.total_missing += 1;
                        let surface = &chapter.text[affix.span.clone()];
                        let merged_hint = find_merged_hint(definitions, None, surface, None);
                        record_missing(
                            &mut self.map,
                            chapter_pos,
                            chapter,
                            affix,
                            surface,
                            "",
                            &merged_hint,
                            affix.span.clone(),
                            self.max_examples,
                        );
                    }
                }
            }
            if should_stop() {
                break;
            }
        }
        Ok(self.next_chapter >= chapters.len())
    }

    pub fn finish(self) -> BookReport {
        let mut entries: Vec<MissingEntry> = self.map.into_values().collect();
        entries.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then(b.chapters.cmp(&a.chapters))
                .then(a.key.base_word.cmp(&b.key.base_word))
        });
        BookReport {
            total_checked: self.total_checked,
            total_missing: self.total_missing,
            entries,
        }
    }
}

pub fn scan_chapters(
    tokenizer: &mut JapaneseTokenizer,
    definitions: &Definitions,
    chapters: &[Chapter],
    max_examples: usize,
) -> Result<BookReport> {
    let mut scanner = UnknownWordScanner::new(max_examples);
    scanner.step(chapters, tokenizer, definitions, || false)?;
    Ok(scanner.finish())
}

pub fn write_tsv_to<W: Write>(w: &mut W, entries: &[MissingEntry]) -> std::io::Result<()> {
    writeln!(w, "count\tchapters\tcategory\tword\treading\tpos\tkind\tproper_noun\tsurface\tnext_token\tmerged_hint\tchapter\tsentence")?;
    for entry in entries {
        if entry.examples.is_empty() {
            writeln!(
                w,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t\t",
                entry.count,
                entry.chapters,
                entry.category.as_str(),
                sanitize_inline(&entry.key.base_word),
                sanitize_inline(&entry.reading),
                sanitize_inline(&entry.key.pos),
                entry.key.kind,
                entry.key.proper_noun,
                entry.surface,
                entry.next_token,
                sanitize_inline(&entry.merged_hint),
            )?;
        } else {
            for ex in &entry.examples {
                writeln!(
                    w,
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}: {}\t{}",
                    entry.count,
                    entry.chapters,
                    entry.category.as_str(),
                    sanitize_inline(&entry.key.base_word),
                    sanitize_inline(&entry.reading),
                    sanitize_inline(&entry.key.pos),
                    entry.key.kind,
                    entry.key.proper_noun,
                    entry.surface,
                    entry.next_token,
                    sanitize_inline(&entry.merged_hint),
                    ex.chapter_index,
                    ex.chapter_title,
                    ex.sentence,
                )?;
            }
        }
    }
    w.flush()
}

pub fn format_tsv(entries: &[MissingEntry]) -> String {
    let mut buf = Vec::new();
    let _ = write_tsv_to(&mut buf, entries);
    String::from_utf8(buf).expect("TSV output is valid UTF-8")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_sentence_around_span() {
        let text = "　最初の文だ。次の文で、ぎゅっと抱きしめた！　「本当に？」\n　別の段落。";
        let start = text.find("ぎゅっ").unwrap();
        let end = start + "ぎゅっ".len();
        assert_eq!(extract_sentence(text, start..end), "次の文で、[ぎゅっ]と抱きしめた！");

        let start2 = text.find("最初").unwrap();
        let end2 = start2 + "最初".len();
        assert_eq!(extract_sentence(text, start2..end2), "[最初]の文だ。");

        let start3 = text.find("本当").unwrap();
        let end3 = start3 + "本当".len();
        assert_eq!(extract_sentence(text, start3..end3), "「[本当]に？」");

        let start4 = text.find("別").unwrap();
        let end4 = start4 + "別".len();
        assert_eq!(extract_sentence(text, start4..end4), "[別]の段落。");
    }

    #[cfg(feature = "embed-dict")]
    #[test]
    fn incremental_scanner_matches_full_scan_and_formats_tsv() {
        let definitions = Definitions::embedded();
        let mut tokenizer = JapaneseTokenizer::new(None, true).unwrap();
        let chapters = vec![
            Chapter {
                index: 1,
                title: "第一話".to_string(),
                text: "本を読む。謎の言葉ズビャグォンを見た。".to_string(),
            },
            Chapter {
                index: 2,
                title: "第二話".to_string(),
                text: "またズビャグォンが出た。".to_string(),
            },
        ];

        let full = scan_chapters(&mut tokenizer, &definitions, &chapters, 1).unwrap();
        let mut inc = UnknownWordScanner::new(1);
        assert_eq!(inc.next_chapter(), 0);
        assert_eq!(inc.progress(chapters.len()), 0.0);
        assert!(!inc.step(&chapters, &mut tokenizer, &definitions, || true).unwrap());
        assert_eq!(inc.next_chapter(), 1);
        assert!((inc.progress(chapters.len()) - 0.5).abs() < 1e-6);
        assert!(inc.step(&chapters, &mut tokenizer, &definitions, || true).unwrap());
        assert_eq!(inc.progress(chapters.len()), 1.0);
        let inc_report = inc.finish();

        assert_eq!(inc_report.total_checked, full.total_checked);
        assert_eq!(inc_report.total_missing, full.total_missing);
        assert_eq!(inc_report.entries, full.entries);

        let tsv = format_tsv(&inc_report.entries);
        let mut lines = tsv.lines();
        assert_eq!(
            lines.next().unwrap(),
            "count\tchapters\tcategory\tword\treading\tpos\tkind\tproper_noun\tsurface\tnext_token\tmerged_hint\tchapter\tsentence"
        );
        let row = lines.find(|l| l.contains("ズビャグォン")).unwrap();
        assert!(row.starts_with("2\t2\tkatakana\tズビャグォン\t"));
        assert!(row.contains("1: 第一話\t謎の言葉[ズビャグォン]を見た。"));
    }
}
