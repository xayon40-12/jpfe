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

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::time::Instant;

use jpfe::dictionary::Definitions;
use jpfe::epub::extract_epub_chapters;
use jpfe::missing::{extract_sentence, scan_chapters, write_tsv_to, Category, MissingEntry};
use jpfe::models::Chapter;
use jpfe::pdf::extract_pdf_chapters;
use jpfe::tokenizer::JapaneseTokenizer;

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
    write_tsv_to(&mut w, entries)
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
        let report = scan_chapters(&mut tokenizer, &definitions, &chapters, max_examples)
            .expect("scanning chapters succeeds");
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

    let report = scan_chapters(&mut tokenizer, &definitions, &chapters, 1).unwrap();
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
