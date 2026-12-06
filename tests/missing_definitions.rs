//! Diagnostic integration test that scans EPUB/PDF books and reports every tokenized word
//! without a JMdict definition along with the sentence where it appeared.
//!
//! Run on a specific book (recommended in `--release` for speed):
//! ```bash
//! BOOK=source/無職転生.epub cargo test --release --test missing_definitions -- --ignored --nocapture
//! ```
//!
//! Run on all books in `source/` (or filter by substring, e.g. `BOOK=無職転生`):
//! ```bash
//! cargo test --release --test missing_definitions -- --ignored --nocapture
//! ```
//!
//! Optional environment variables:
//! - `BOOK`: path to an `.epub`/`.pdf`, or filename substring in `source/` (default: all books in `source/`)
//! - `OUT`: output TSV path (single book) or output directory (multiple books; default: `target/missing_definitions/<book>.tsv`)
//! - `LIMIT`: max rows printed per stdout summary section (default: `50`, `0` = all)
//! - `EXAMPLES`: max example sentences saved per unique missing entry (default: `1`)

#![cfg(feature = "embed-dict")]

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Instant;

use jpfe::dictionary::Definitions;
use jpfe::epub::extract_epub_chapters;
use jpfe::models::Chapter;
use jpfe::pdf::extract_pdf_chapters;
use jpfe::tokenizer::{is_katakana_word, JapaneseTokenizer, ParsedWord, WordKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Category {
    Word,
    Katakana,
    ProperNoun,
    Grammar,
    Fragment,
}

impl Category {
    fn as_str(self) -> &'static str {
        match self {
            Self::Word => "word",
            Self::Katakana => "katakana",
            Self::ProperNoun => "proper_noun",
            Self::Grammar => "grammar",
            Self::Fragment => "fragment",
        }
    }

    fn all() -> [Self; 5] {
        [Self::Word, Self::Katakana, Self::ProperNoun, Self::Grammar, Self::Fragment]
    }
}

fn classify(word: &ParsedWord) -> Category {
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
fn has_definition(definitions: &Definitions, word: &ParsedWord) -> bool {
    if word.kind == WordKind::Number {
        return true;
    }
    if !definitions.lookup(&word.base_word).is_empty() {
        return true;
    }
    if word.kind == WordKind::Grammar && word.pronunciation != word.base_word && !definitions.lookup(&word.pronunciation).is_empty() {
        return true;
    }
    false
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

fn sanitize_inline(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\t' | '\r' | '\n' => ' ',
            _ => c,
        })
        .collect()
}

/// Extracts the sentence around `span` in `text`, highlighting the target span as `[target]`.
fn extract_sentence(text: &str, span: Range<usize>) -> String {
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
struct EntryKey {
    base_word: String,
    pos: String,
    kind: &'static str,
    proper_noun: bool,
}

#[derive(Debug, Clone)]
struct Example {
    chapter_index: usize,
    chapter_title: String,
    sentence: String,
}

#[derive(Debug, Clone)]
struct MissingEntry {
    key: EntryKey,
    category: Category,
    count: usize,
    chapters: usize,
    last_chapter_pos: Option<usize>,
    reading: String,
    surface: String,
    next_token: String,
    merged_hint: String,
    examples: Vec<Example>,
}

struct BookReport {
    total_checked: usize,
    total_missing: usize,
    entries: Vec<MissingEntry>,
}

fn find_merged_hint(definitions: &Definitions, prev_surface: Option<&str>, surface: &str, next_surface: Option<&str>) -> String {
    if let Some(next) = next_surface {
        let cand = format!("{surface}{next}");
        if !definitions.lookup(&cand).is_empty() {
            return cand;
        }
    }
    if let Some(prev) = prev_surface {
        let cand = format!("{prev}{surface}");
        if !definitions.lookup(&cand).is_empty() {
            return cand;
        }
    }
    if let (Some(prev), Some(next)) = (prev_surface, next_surface) {
        let cand = format!("{prev}{surface}{next}");
        if !definitions.lookup(&cand).is_empty() {
            return cand;
        }
    }
    String::new()
}

fn scan_chapters(tokenizer: &mut JapaneseTokenizer, definitions: &Definitions, chapters: &[Chapter], max_examples: usize) -> BookReport {
    let mut map: HashMap<EntryKey, MissingEntry> = HashMap::new();
    let mut total_checked = 0usize;
    let mut total_missing = 0usize;

    for (chapter_pos, chapter) in chapters.iter().enumerate() {
        let words = tokenizer.tokenize(&chapter.text).expect("tokenizing chapter succeeds");
        for (idx, word) in words.iter().enumerate() {
            if word.kind != WordKind::Number {
                total_checked += 1;
                if !has_definition(definitions, word) {
                    total_missing += 1;
                    let prev_surface = (idx > 0 && words[idx - 1].span.end == word.span.start)
                        .then(|| &chapter.text[words[idx - 1].span.clone()]);
                    let next_surface = (idx + 1 < words.len() && words[idx + 1].span.start == word.span.end)
                        .then(|| &chapter.text[words[idx + 1].span.clone()]);
                    let surface = &chapter.text[word.span.clone()];
                    let merged_hint = find_merged_hint(definitions, prev_surface, surface, next_surface);
                    record_missing(
                        &mut map,
                        chapter_pos,
                        chapter,
                        word,
                        surface,
                        next_surface.unwrap_or(""),
                        &merged_hint,
                        word.span.clone(),
                        max_examples,
                    );
                }
            }

            // Also check counted affixes (e.g. kanji prefixes stored with WordKind::Word)
            for affix in word.affixes.iter().filter(|a| a.kind == WordKind::Word) {
                total_checked += 1;
                if !has_definition(definitions, affix) {
                    total_missing += 1;
                    let surface = &chapter.text[affix.span.clone()];
                    let merged_hint = find_merged_hint(definitions, None, surface, None);
                    record_missing(
                        &mut map,
                        chapter_pos,
                        chapter,
                        affix,
                        surface,
                        "",
                        &merged_hint,
                        affix.span.clone(),
                        max_examples,
                    );
                }
            }
        }
    }

    let mut entries: Vec<MissingEntry> = map.into_values().collect();
    entries.sort_by(|a, b| b.count.cmp(&a.count).then(b.chapters.cmp(&a.chapters)).then(a.key.base_word.cmp(&b.key.base_word)));

    BookReport { total_checked, total_missing, entries }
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
        let sentence = extract_sentence(&chapter.text, span.clone());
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

fn load_book_chapters(path: &Path) -> Vec<Chapter> {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
    match ext.as_str() {
        "epub" => extract_epub_chapters(path).unwrap_or_else(|e| panic!("failed to read EPUB {}: {e:#}", path.display())),
        "pdf" => extract_pdf_chapters(path).unwrap_or_else(|e| panic!("failed to read PDF {}: {e:#}", path.display())),
        _ => panic!("unsupported book format '{}': expected .epub or .pdf", path.display()),
    }
}

fn discover_books(book_env: Option<&str>) -> Vec<PathBuf> {
    if let Some(spec) = book_env.map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = PathBuf::from(spec);
        if candidate.is_file() {
            return vec![candidate];
        }
        let mut matched = source_books();
        matched.retain(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.contains(spec)));
        if matched.is_empty() {
            panic!("BOOK={spec:?} matched no existing file and no .epub/.pdf in source/");
        }
        return matched;
    }
    let all = source_books();
    if all.is_empty() {
        panic!("No .epub or .pdf files found in source/. Pass BOOK=<path> to specify a book.");
    }
    all
}

fn source_books() -> Vec<PathBuf> {
    let Ok(read_dir) = fs::read_dir("source") else {
        return Vec::new();
    };
    let mut books: Vec<PathBuf> = read_dir
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "epub" | "pdf"))
        })
        .collect();
    books.sort();
    books
}

fn resolve_output_path(out_env: Option<&str>, book: &Path, multi_book: bool) -> PathBuf {
    let filename = book.file_name().and_then(|n| n.to_str()).unwrap_or("book");
    let default_name = format!("{filename}.tsv");
    match out_env.map(str::trim).filter(|s| !s.is_empty()) {
        Some(out) => {
            let p = PathBuf::from(out);
            if multi_book || p.is_dir() || out.ends_with('/') {
                p.join(default_name)
            } else {
                p
            }
        }
        None => PathBuf::from("target/missing_definitions").join(default_name),
    }
}

fn write_tsv(path: &Path, entries: &[MissingEntry]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = File::create(path)?;
    let mut w = BufWriter::new(file);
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

fn print_section(title: &str, items: &[&MissingEntry], limit: usize) {
    println!("\n-- {title} ({} unique) --", items.len());
    let take_n = if limit == 0 { items.len() } else { limit.min(items.len()) };
    for entry in items.iter().take(take_n) {
        let ex = entry.examples.first();
        let ch = ex.map_or(String::new(), |e| format!("ch{}", e.chapter_index));
        let sent = ex.map_or("", |e| e.sentence.as_str());
        let hint = if entry.merged_hint.is_empty() {
            String::new()
        } else {
            format!(" -> hint: {}", entry.merged_hint)
        };
        println!(
            "  {:>5}x ({:>3}ch) [{}] {} ({}, {}){}{} | {}",
            entry.count,
            entry.chapters,
            entry.category.as_str(),
            entry.key.base_word,
            entry.reading,
            entry.key.pos,
            hint,
            if ch.is_empty() { String::new() } else { format!(" [{ch}]") },
            sent
        );
    }
}

#[test]
#[ignore = "scans full books in source/; run with --ignored --nocapture"]
fn report_missing_definitions_in_books() {
    let book_env = std::env::var("BOOK").ok();
    let out_env = std::env::var("OUT").ok();
    let limit: usize = std::env::var("LIMIT").ok().and_then(|s| s.parse().ok()).unwrap_or(50);
    let max_examples: usize = std::env::var("EXAMPLES").ok().and_then(|s| s.parse().ok()).unwrap_or(1);

    let books = discover_books(book_env.as_deref());
    let multi = books.len() > 1;

    let t_init = Instant::now();
    let definitions = Definitions::embedded();
    let mut tokenizer = JapaneseTokenizer::new(None, true).expect("embedded tokenizer initializes");
    println!("Loaded JMdict & UniDic in {:?}", t_init.elapsed());

    for book in &books {
        let t0 = Instant::now();
        let chapters = load_book_chapters(book);
        let report = scan_chapters(&mut tokenizer, &definitions, &chapters, max_examples);
        let out_path = resolve_output_path(out_env.as_deref(), book, multi);
        write_tsv(&out_path, &report.entries).unwrap_or_else(|e| panic!("failed to write {}: {e}", out_path.display()));

        let pct = if report.total_checked == 0 {
            0.0
        } else {
            report.total_missing as f64 / report.total_checked as f64 * 100.0
        };
        println!("\n============================================================");
        println!("Book: {}", book.display());
        println!(
            "Chapters: {} | Checked tokens: {} | Missing occurrences: {} ({:.2}%) | Unique missing: {} | Elapsed: {:?}",
            chapters.len(),
            report.total_checked,
            report.total_missing,
            pct,
            report.entries.len(),
            t0.elapsed()
        );
        println!("TSV report: {}", out_path.display());

        println!("\nCategory breakdown:");
        for cat in Category::all() {
            let unique = report.entries.iter().filter(|e| e.category == cat).count();
            let occ: usize = report.entries.iter().filter(|e| e.category == cat).map(|e| e.count).sum();
            println!("  {:12} {:>6} unique, {:>7} occurrences", cat.as_str(), unique, occ);
        }

        let words: Vec<&MissingEntry> = report.entries.iter().filter(|e| e.category == Category::Word).collect();
        print_section("Top missing words (non-katakana, non-proper-noun)", &words, limit);

        let mergeable: Vec<&MissingEntry> = report
            .entries
            .iter()
            .filter(|e| e.category != Category::ProperNoun && !e.merged_hint.is_empty())
            .collect();
        if !mergeable.is_empty() {
            print_section("Top entries with adjacent JMdict merge hint", &mergeable, limit);
        }

        let grammar_or_frag: Vec<&MissingEntry> = report
            .entries
            .iter()
            .filter(|e| matches!(e.category, Category::Grammar | Category::Fragment))
            .collect();
        if !grammar_or_frag.is_empty() {
            print_section("Top missing grammar / fragments", &grammar_or_frag, 20);
        }
    }
}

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

#[test]
fn reports_missing_words_and_skips_defined_words_and_numbers() {
    let definitions = Definitions::embedded();
    let mut tokenizer = JapaneseTokenizer::new(None, true).expect("embedded tokenizer initializes");
    let chapters = vec![Chapter {
        index: 1,
        title: "第一話".to_string(),
        text: "　本を2020冊読む。謎の言葉ズビャグォンを見た。".to_string(),
    }];

    let report = scan_chapters(&mut tokenizer, &definitions, &chapters, 1);
    let words: HashSet<&str> = report.entries.iter().map(|e| e.key.base_word.as_str()).collect();
    assert!(!words.contains("本"));
    assert!(!words.contains("読む"));
    assert!(!words.contains("2020"));
    assert!(!words.contains("冊"));

    let missing = report
        .entries
        .iter()
        .find(|e| e.key.base_word.contains("ズビャグォン"))
        .unwrap_or_else(|| panic!("expected synthetic undefined word in report, got: {:?}", words));
    assert_eq!(missing.count, 1);
    assert_eq!(missing.chapters, 1);
    assert_eq!(missing.category, Category::Katakana);
    assert!(missing.examples[0].sentence.contains('[') && missing.examples[0].sentence.contains(']'));
    assert!(missing.examples[0].sentence.starts_with("謎の言葉"));
}
