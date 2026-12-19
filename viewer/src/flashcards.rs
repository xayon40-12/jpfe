//! SRS flashcards: learning words in order of first appearance per chapter, showing the reader's
//! dictionary window (with clickable kanji) and the first sentence on the back, swipe / arrow-key
//! grading, and vertical-swipe / return-to-current history navigation with overwrite.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use egui::{pos2, vec2, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui};
use jpfe::tokenizer::{base_word_of_key, is_cjk_kanji, JapaneseTokenizer, ParsedWord, WordKind};

use crate::book::Book;
use crate::fonts::{FlashcardFontConfig, FrontFontOption};
use crate::reader::{self, Lookup, WordDisplay};
use crate::srs::{
    self, CardState, ReviewEvent, SrsSettings, GRADE_AGAIN, GRADE_GOOD,
};
use crate::theme::{self, Palette};
use crate::usage::{usage, Next, Part};

/// Maximum number of recent reviewed cards kept in the session history buffer.
const MAX_HISTORY: usize = 200;
/// Number of other cards shown before a failed (`Again`) card reappears in the same session.
const RELEARN_COOLDOWN_CARDS: u32 = 3;
/// Card body maximum width on wide screens.
const CARD_MAX_WIDTH: f32 = 620.0;
/// Horizontal drag distance before locking into a swipe (vs vertical scroll).
const SWIPE_LOCK_PX: f32 = 14.0;
/// Duration to hold the front of a card before peeking in the default font.
const HOLD_PEEK_SECS: f64 = 0.18;

/// Context for one vocabulary item in a chapter.
#[derive(Clone, Debug)]
pub struct WordContext {
    pub key: String,
    pub display_word: String,
    pub kanji_display_word: String,
    pub kanji_spellings: Vec<String>,
    pub parsed: ParsedWord,
    pub next: Next,
    pub surface: String,
    pub sentence: String,
    pub highlight: Range<usize>,
    pub book_hash: Option<String>,
    pub chapter: usize,
    pub chapter_label: String,
    /// 0-based index of this word's first occurrence among the chapter's listed words.
    pub word_index: usize,
}

impl WordContext {
    /// Spelling shown on the front of the card according to the `prefer_kanji_front` setting.
    pub fn front_word(&self, prefer_kanji: bool) -> &str {
        if prefer_kanji {
            &self.kanji_display_word
        } else {
            &self.display_word
        }
    }

    /// Spellings to display on the front of the card (one per line, most frequent first).
    pub fn front_words(&self, prefer_kanji: bool, show_all_kanji: bool) -> Vec<&str> {
        let primary = self.front_word(prefer_kanji);
        if show_all_kanji && self.kanji_spellings.len() > 1 && primary.chars().any(is_cjk_kanji) {
            self.kanji_spellings.iter().map(String::as_str).collect()
        } else {
            vec![primary]
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChapterProgress {
    pub chapter: usize,
    pub chapter_label: String,
    pub learned_words: usize,
    pub total_to_learn: usize,
    pub first_unknown_index: usize,
    pub total_chapter_words: usize,
}

impl ChapterProgress {
    /// Percentage of the chapter covered before the first unknown word (`0.0..=100.0`).
    pub fn coverage_pct(&self) -> f64 {
        if self.total_chapter_words == 0 {
            100.0
        } else {
            (self.first_unknown_index.min(self.total_chapter_words) as f64 / self.total_chapter_words as f64) * 100.0
        }
    }
}

struct CachedChapter {
    words: Vec<WordContext>,
    total_words: usize,
}

#[derive(Default)]
struct ChapterCache {
    generation: u64,
    chapters: HashMap<(u64, usize), CachedChapter>,
    extra: HashMap<(u64, usize, String), Option<WordContext>>,
}

impl ChapterCache {
    fn sync_generation(&mut self, generation: u64) {
        if self.generation != generation {
            self.generation = generation;
            self.chapters.clear();
            self.extra.clear();
        }
    }

    /// Tokenize `chapter` of `book` (if not cached) and return its listed words and total listed word count.
    fn chapter(&mut self, book: &Book, chapter: usize, tokenizer: &mut JapaneseTokenizer, generation: u64) -> &CachedChapter {
        self.sync_generation(generation);
        let key = (book.id, chapter);
        self.chapters.entry(key).or_insert_with(|| extract_chapter_words(book, chapter, tokenizer))
    }

    /// Tokenize `chapter` of `book` (if not cached) and return its listed words in order of first appearance.
    fn chapter_words(&mut self, book: &Book, chapter: usize, tokenizer: &mut JapaneseTokenizer, generation: u64) -> &[WordContext] {
        &self.chapter(book, chapter, tokenizer, generation).words
    }

    /// Find the first occurrence of `word_key` in `book`'s `chapter` (even if not in `book.words[chapter]`).
    fn find_word(&mut self, book: &Book, chapter: usize, word_key: &str, tokenizer: &mut JapaneseTokenizer, generation: u64) -> Option<WordContext> {
        let list = self.chapter_words(book, chapter, tokenizer, generation);
        if let Some(found) = list.iter().find(|c| c.key == word_key) {
            return Some(found.clone());
        }
        let extra_key = (book.id, chapter, word_key.to_string());
        if let Some(cached) = self.extra.get(&extra_key) {
            return cached.clone();
        }
        let found = find_word_in_chapter(book, chapter, word_key, tokenizer);
        self.extra.insert(extra_key, found.clone());
        found
    }
}

/// Extract the listed words of `book`'s `chapter` sorted strictly by first appearance (`span.start`),
/// along with each word's 0-based listed-word index and the chapter's total listed word count.
fn extract_chapter_words(book: &Book, chapter: usize, tokenizer: &mut JapaneseTokenizer) -> CachedChapter {
    let total_words = book.chapter_word_count(chapter);
    let Some(listed) = book.words.get(chapter) else {
        return CachedChapter { words: Vec::new(), total_words };
    };
    if listed.is_empty() {
        return CachedChapter { words: Vec::new(), total_words };
    }
    let text = book.chapter_text(chapter);
    if text.is_empty() {
        return CachedChapter { words: Vec::new(), total_words };
    }
    let allowed: HashSet<&str> = listed.iter().map(String::as_str).collect();
    let mut parsed = match tokenizer.tokenize(text) {
        Ok(tokens) => tokens,
        Err(e) => {
            log::warn!("Flashcards: {e:#}");
            return CachedChapter { words: Vec::new(), total_words };
        }
    };
    parsed.sort_by_key(|w| w.span.start);

    let include_particles = book.include_particles;
    let mut out = Vec::with_capacity(allowed.len());
    let mut seen: HashSet<String> = HashSet::with_capacity(allowed.len());
    let chapter_label = book.chapter_label(chapter);
    let mut word_index: usize = 0;

    for i in 0..parsed.len() {
        let top = &parsed[i];
        let following = parsed.get(i + 1).filter(|w| w.span.start == top.span.end);
        if top.is_listed(include_particles) {
            let top_key = top.key().into_owned();
            if allowed.contains(top_key.as_str()) && seen.insert(top_key.clone()) {
                out.push(build_context(book, chapter, &chapter_label, text, top, Next::after(top, following), top_key, word_index));
            }
            word_index += 1;
        }
        for affix in &top.affixes {
            if affix.is_listed(include_particles) {
                let affix_key = affix.key().into_owned();
                if allowed.contains(affix_key.as_str()) && seen.insert(affix_key.clone()) {
                    out.push(build_context(book, chapter, &chapter_label, text, affix, Next::Nothing, affix_key, word_index));
                }
                word_index += 1;
            }
        }
    }
    CachedChapter { words: out, total_words: word_index }
}

/// Fallback when a previously learned word is no longer in `book.words[chapter]` (e.g. settings changed).
fn find_word_in_chapter(book: &Book, chapter: usize, target_key: &str, tokenizer: &mut JapaneseTokenizer) -> Option<WordContext> {
    let text = book.chapter_text(chapter);
    if text.is_empty() {
        return None;
    }
    let mut parsed = tokenizer.tokenize(text).ok()?;
    parsed.sort_by_key(|w| w.span.start);
    let chapter_label = book.chapter_label(chapter);
    for i in 0..parsed.len() {
        let top = &parsed[i];
        let following = parsed.get(i + 1).filter(|w| w.span.start == top.span.end);
        if top.key() == target_key {
            return Some(build_context(book, chapter, &chapter_label, text, top, Next::after(top, following), target_key.to_string(), 0));
        }
        for affix in &top.affixes {
            if affix.key() == target_key {
                return Some(build_context(book, chapter, &chapter_label, text, affix, Next::Nothing, target_key.to_string(), 0));
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn build_context(
    book: &Book,
    chapter: usize,
    chapter_label: &str,
    text: &str,
    word: &ParsedWord,
    next: Next,
    key: String,
    word_index: usize,
) -> WordContext {
    let surface = text.get(word.span.clone()).unwrap_or(&word.spelling).to_string();
    let (sentence, highlight) = reader::extract_sentence(text, word.span.clone());
    let display_word = book.spelling(&key).to_string();
    let kanji_display_word = book.kanji_spelling(&key).to_string();
    let kanji_spellings = book.kanji_spellings(&key).into_iter().map(str::to_string).collect();
    WordContext {
        key,
        display_word,
        kanji_display_word,
        kanji_spellings,
        parsed: word.clone(),
        next,
        surface,
        sentence,
        highlight,
        book_hash: book.hash.clone(),
        chapter,
        chapter_label: chapter_label.to_string(),
        word_index,
    }
}

/// Fallback context when the source book/chapter is unavailable or the tokenizer is still loading.
fn synthetic_context(key: &str, active_book: Option<&Book>) -> WordContext {
    let (base, pron, homograph) = match key.split_once('【').and_then(|(b, rest)| rest.strip_suffix('】').map(|r| (b, r))) {
        Some((b, r)) => (b.to_string(), r.to_string(), Some(r.to_string())),
        None => (key.to_string(), String::new(), None),
    };
    let display_word = active_book.map_or_else(|| base.clone(), |b| b.spelling(key).to_string());
    let kanji_display_word = active_book.map_or_else(|| base.clone(), |b| b.kanji_spelling(key).to_string());
    let kanji_spellings = active_book.map_or_else(Vec::new, |b| b.kanji_spellings(key).into_iter().map(str::to_string).collect());
    let parsed = ParsedWord {
        base_word: base,
        spelling: display_word.clone(),
        pronunciation: pron,
        pos: String::new(),
        span: 0..0,
        kind: WordKind::Word,
        affixes: Vec::new(),
        forms: Vec::new(),
        homograph,
        written_reading: None,
        proper_noun: false,
    };
    WordContext {
        key: key.to_string(),
        display_word,
        kanji_display_word,
        kanji_spellings,
        parsed,
        next: Next::Nothing,
        surface: String::new(),
        sentence: String::new(),
        highlight: 0..0,
        book_hash: None,
        chapter: 0,
        chapter_label: String::new(),
        word_index: 0,
    }
}

/// One card in the session's review history buffer (for Previous / Next / Current browsing & overwrite).
#[derive(Clone, Debug, PartialEq)]
pub struct HistoryEntry {
    pub t: u64,
    pub word: String,
    pub grade: u8,
    pub book_hash: Option<String>,
    pub chapter: Option<usize>,
}

#[derive(Clone, Debug)]
struct ActiveCard {
    word: String,
    kind: CardOrigin,
    context: Option<WordContext>,
    shown_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CardOrigin {
    Relearning,
    Due,
    New { chapter: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragLock {
    Horizontal,
    VerticalHistory,
    Scroll,
}

#[derive(Clone, Copy, Debug)]
struct SwipeDrag {
    origin: Pos2,
    delta: egui::Vec2,
    locked: Option<DragLock>,
    pressed_at: f64,
    peeked_default: bool,
    can_swipe_down: bool,
    can_swipe_up: bool,
    in_scroll_zone: bool,
    started_in_card: bool,
}

#[derive(Clone, Debug)]
struct RolledFrontFont {
    key: (Option<usize>, String, u64),
    font_id: String,
    rolled_from_multi: bool,
}

/// Action requested by the flashcard view for `ViewerApp` to persist and sync.
#[derive(Debug, Clone, PartialEq)]
pub enum FlashcardAction {
    GradeNew {
        t: u64,
        word: String,
        grade: u8,
        book_hash: Option<String>,
        chapter: Option<usize>,
    },
    Overwrite {
        t: u64,
        word: String,
        grade: u8,
        history_index: usize,
    },
    Delete {
        word: String,
    },
    /// Rolled font id disabled from the flashcard front random pool via the card popover.
    DisableFrontFont {
        font_id: String,
    },
}

pub struct Flashcards {
    /// Active book id feeding new cards.
    pub book: u64,
    cache: ChapterCache,
    states: HashMap<String, CardState>,
    deleted: HashSet<String>,
    states_key: Option<(u64, SrsSettingsKey)>,
    history: Vec<HistoryEntry>,
    history_seeded: bool,
    history_cursor: Option<usize>,
    current: Option<ActiveCard>,
    current_revealed: bool,
    history_revealed: bool,
    sentence_expanded: bool,
    last_dict_scroll: Option<((Option<usize>, String, u64), f32)>,
    extra_new_today: usize,
    relearn_cooldown: HashMap<String, u32>,
    drag: Option<SwipeDrag>,
    kanji_popup: Option<reader::KanjiPopup>,
    pending_delete: Option<(String, String)>,
    font_popup_open: bool,
    #[cfg(test)]
    last_delete_btn_rect: Rect,
    #[cfg(test)]
    last_font_btn_rect: Rect,
    #[cfg(test)]
    last_sentence_rect: Rect,
    #[cfg(test)]
    last_current_btn_rect: Rect,
    #[cfg(test)]
    last_card_rect: Rect,
    #[cfg(test)]
    last_dict_scroll_y: f32,
    popups: u64,
    hint_dismissed: bool,
    card_serial: u64,
    max_event_t: u64,
    rng_state: u64,
    front_font: Option<RolledFrontFont>,
}

#[derive(Clone, Copy, PartialEq)]
struct SrsSettingsKey {
    target_retention_bp: u32,
    daily_budget: usize,
    max_new_per_day: usize,
    alpha_bp: u32,
}

impl From<&SrsSettings> for SrsSettingsKey {
    fn from(s: &SrsSettings) -> Self {
        Self {
            target_retention_bp: (s.target_retention * 10_000.0).round() as u32,
            daily_budget: s.daily_budget,
            max_new_per_day: s.max_new_per_day,
            alpha_bp: (s.alpha * 10_000.0).round() as u32,
        }
    }
}

impl Flashcards {
    pub fn new(book: u64) -> Self {
        Self {
            book,
            cache: ChapterCache::default(),
            states: HashMap::new(),
            deleted: HashSet::new(),
            states_key: None,
            history: Vec::new(),
            history_seeded: false,
            history_cursor: None,
            current: None,
            current_revealed: false,
            history_revealed: false,
            sentence_expanded: false,
            last_dict_scroll: None,
            extra_new_today: 0,
            relearn_cooldown: HashMap::new(),
            drag: None,
            kanji_popup: None,
            pending_delete: None,
            font_popup_open: false,
            #[cfg(test)]
            last_delete_btn_rect: Rect::NOTHING,
            #[cfg(test)]
            last_font_btn_rect: Rect::NOTHING,
            #[cfg(test)]
            last_sentence_rect: Rect::NOTHING,
            #[cfg(test)]
            last_current_btn_rect: Rect::NOTHING,
            #[cfg(test)]
            last_card_rect: Rect::NOTHING,
            #[cfg(test)]
            last_dict_scroll_y: 0.0,
            popups: 0,
            hint_dismissed: false,
            card_serial: 0,
            max_event_t: 0,
            rng_state: 0,
            front_font: None,
        }
    }

    fn next_random_usize(&mut self, len: usize, now_ms: u64) -> usize {
        if self.rng_state == 0 {
            self.rng_state = (now_ms ^ self.book.wrapping_mul(0x9E37_79B9_7F4A_7C15)) | 1;
        }
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng_state = x;
        (x as usize) % len
    }

    fn resolve_front_font(
        &mut self,
        card_key: (Option<usize>, String, u64),
        fonts: &FlashcardFontConfig,
        revealed: bool,
        now_ms: u64,
    ) -> Option<FrontFontOption> {
        if fonts.random_pool.is_empty() {
            self.front_font = None;
            return None;
        }
        let needs_roll = match &self.front_font {
            None => true,
            Some(rolled) => {
                rolled.key != card_key
                    || !fonts.random_pool.iter().any(|o| o.id == rolled.font_id)
                    || (!rolled.rolled_from_multi && fonts.random_pool.len() > 1 && !revealed)
            }
        };
        if needs_roll {
            let idx = self.next_random_usize(fonts.random_pool.len(), now_ms);
            let picked = &fonts.random_pool[idx];
            self.front_font = Some(RolledFrontFont {
                key: card_key,
                font_id: picked.id.clone(),
                rolled_from_multi: fonts.random_pool.len() > 1,
            });
        }
        let rolled = self.front_font.as_ref()?;
        let opt = fonts.random_pool.iter().find(|o| o.id == rolled.font_id)?;
        Some(opt.clone())
    }

    /// Switch the active book feeding new cards.
    pub fn set_book(&mut self, book: u64) {
        if self.book != book {
            self.book = book;
            self.reset_current();
        }
    }

    /// Clear any active card and transient popup/drag state (e.g., after importing reviews).
    pub fn reset_current(&mut self) {
        self.current = None;
        self.current_revealed = false;
        self.sentence_expanded = false;
        self.last_dict_scroll = None;
        self.card_serial = self.card_serial.wrapping_add(1);
        self.kanji_popup = None;
        self.pending_delete = None;
        self.font_popup_open = false;
        self.drag = None;
    }

    fn reset_history_transient(&mut self) {
        self.sentence_expanded = false;
        self.last_dict_scroll = None;
        self.kanji_popup = None;
        self.pending_delete = None;
        self.font_popup_open = false;
        self.drag = None;
    }

    fn go_history_prev(&mut self) {
        if self.history.is_empty() || self.history_cursor == Some(0) {
            return;
        }
        self.history_cursor = Some(match self.history_cursor {
            None => self.history.len() - 1,
            Some(i) => i.saturating_sub(1),
        });
        self.history_revealed = false;
        self.reset_history_transient();
    }

    fn go_history_next(&mut self) {
        let Some(i) = self.history_cursor else {
            return;
        };
        self.history_cursor = if i + 1 < self.history.len() {
            Some(i + 1)
        } else {
            None
        };
        self.history_revealed = false;
        self.reset_history_transient();
    }

    fn go_history_current(&mut self) {
        if self.history_cursor.is_none() {
            return;
        }
        self.history_cursor = None;
        self.reset_history_transient();
    }

    /// Recompute FSRS states if `events_version` or `srs_settings` changed, and seed/sync history.
    pub fn sync_events(&mut self, events: &[ReviewEvent], events_version: u64, srs_settings: &SrsSettings) {
        let key = (events_version, SrsSettingsKey::from(srs_settings));
        if self.states_key != Some(key) {
            self.max_event_t = events.iter().map(|e| e.t).max().unwrap_or(0);
            self.deleted = srs::deleted_words(events);
            self.states = srs::replay(events, srs_settings);
            self.states_key = Some(key);
            if !self.history_seeded {
                self.seed_history(events);
            } else {
                self.reconcile_history(events);
            }
        }
    }

    fn seed_history(&mut self, events: &[ReviewEvent]) {
        self.history_seeded = true;
        let mut ordered: Vec<&ReviewEvent> = events
            .iter()
            .filter(|e| e.g != srs::GRADE_DELETED && e.g != srs::GRADE_IMPORTED && !self.deleted.contains(&e.w))
            .collect();
        ordered.sort_by(|a, b| a.t.cmp(&b.t).then_with(|| a.w.cmp(&b.w)));
        let start = ordered.len().saturating_sub(MAX_HISTORY);
        self.history = ordered[start..]
            .iter()
            .map(|e| HistoryEntry { t: e.t, word: e.w.clone(), grade: e.g, book_hash: e.b.clone(), chapter: e.c })
            .collect();
        self.history_cursor = None;
    }

    fn reconcile_history(&mut self, events: &[ReviewEvent]) {
        self.history.retain(|entry| !self.deleted.contains(&entry.word));
        // Keep history entries up to date with any remote overwrites, and append any newly synced events
        for entry in &mut self.history {
            if let Some(ev) = events.iter().find(|e| e.t == entry.t && e.w == entry.word) {
                entry.grade = ev.g;
            }
        }
        if let Some(cursor) = self.history_cursor {
            if cursor >= self.history.len() {
                self.history_cursor = None;
            }
        }
        if self.history.is_empty() && !events.is_empty() {
            self.seed_history(events);
        }
    }

    /// Record a newly created event in local session state & history.
    pub fn on_graded_new(&mut self, event: &ReviewEvent) {
        self.max_event_t = self.max_event_t.max(event.t);
        for count in self.relearn_cooldown.values_mut() {
            *count = count.saturating_sub(1);
        }
        if event.g == GRADE_AGAIN {
            self.relearn_cooldown.insert(event.w.clone(), RELEARN_COOLDOWN_CARDS);
        } else {
            self.relearn_cooldown.remove(&event.w);
        }
        self.history.push(HistoryEntry {
            t: event.t,
            word: event.w.clone(),
            grade: event.g,
            book_hash: event.b.clone(),
            chapter: event.c,
        });
        if self.history.len() > MAX_HISTORY {
            let overflow = self.history.len() - MAX_HISTORY;
            self.history.drain(..overflow);
            if let Some(c) = &mut self.history_cursor {
                *c = c.saturating_sub(overflow);
            }
        }
        self.current = None;
        self.current_revealed = false;
        self.sentence_expanded = false;
        self.last_dict_scroll = None;
        self.card_serial = self.card_serial.wrapping_add(1);
        self.kanji_popup = None;
        self.font_popup_open = false;
        self.drag = None;
        self.hint_dismissed = true;
    }

    /// Update history cursor after overwriting a past review.
    pub fn on_overwritten(&mut self, history_index: usize, new_grade: u8) {
        if let Some(entry) = self.history.get_mut(history_index) {
            entry.grade = new_grade;
        }
        if history_index + 1 < self.history.len() {
            self.history_cursor = Some(history_index + 1);
            self.history_revealed = false;
        } else {
            self.history_cursor = None;
            self.current_revealed = false;
        }
        self.sentence_expanded = false;
        self.last_dict_scroll = None;
        self.kanji_popup = None;
        self.font_popup_open = false;
        self.drag = None;
        self.hint_dismissed = true;
    }

    /// Remove a permanently deleted card from local session state, history, and current queue.
    pub fn on_deleted(&mut self, word: &str) {
        self.deleted.insert(word.to_string());
        self.states.remove(word);
        self.relearn_cooldown.remove(word);
        let prev_cursor = self.history_cursor;
        let mut removed_before_or_at = 0usize;
        let mut idx = 0usize;
        self.history.retain(|entry| {
            let keep = entry.word != word;
            if !keep && prev_cursor.is_some_and(|c| idx <= c) {
                removed_before_or_at += 1;
            }
            idx += 1;
            keep
        });
        self.history_cursor = match prev_cursor {
            Some(_) if self.history.is_empty() => None,
            Some(c) => {
                let adjusted = c.saturating_sub(removed_before_or_at);
                (adjusted < self.history.len()).then_some(adjusted)
            }
            None => None,
        };
        if self.history_cursor.is_some() {
            self.history_revealed = false;
        }
        if self.current.as_ref().is_some_and(|c| c.word == word) {
            self.current = None;
            self.current_revealed = false;
            self.sentence_expanded = false;
            self.last_dict_scroll = None;
            self.card_serial = self.card_serial.wrapping_add(1);
        }
        self.kanji_popup = None;
        self.drag = None;
        self.pending_delete = None;
        self.font_popup_open = false;
    }

    /// Ensure `self.current` holds the next card to study (if any).
    fn ensure_current(
        &mut self,
        books: &[Book],
        generation: u64,
        tokenizer: Option<&mut JapaneseTokenizer>,
        lookup: Option<&Lookup>,
        srs_settings: &SrsSettings,
        now_ms: u64,
    ) {
        let today = srs::study_day(now_ms);
        let max_event_t = self.max_event_t;
        // Validate pinned card if its origin is no longer valid (e.g. overwritten in history or deleted)
        if let Some(active) = &mut self.current {
            let still_valid = !self.deleted.contains(&active.word)
                && match active.kind {
                    CardOrigin::Relearning => self.states.get(&active.word).is_some_and(|s| s.relearning),
                    CardOrigin::Due => self.states.get(&active.word).is_some_and(|s| !s.relearning && s.due_day <= today),
                    CardOrigin::New { .. } => !self.states.contains_key(&active.word),
                };
            if still_valid {
                if active.shown_ms <= max_event_t || srs::study_day(active.shown_ms) != today {
                    active.shown_ms = now_ms.max(max_event_t.saturating_add(1));
                }
            } else {
                self.current = None;
                self.current_revealed = false;
                self.sentence_expanded = false;
                self.last_dict_scroll = None;
                self.card_serial = self.card_serial.wrapping_add(1);
            }
        }
        if self.current.is_some() {
            return;
        }
        self.current = self.pick_next_card(books, generation, tokenizer, lookup, srs_settings, now_ms);
        self.current_revealed = false;
        self.sentence_expanded = false;
        self.last_dict_scroll = None;
        self.card_serial = self.card_serial.wrapping_add(1);
    }

    fn pick_next_card(
        &mut self,
        books: &[Book],
        generation: u64,
        tokenizer: Option<&mut JapaneseTokenizer>,
        lookup: Option<&Lookup>,
        srs_settings: &SrsSettings,
        now_ms: u64,
    ) -> Option<ActiveCard> {
        let today = srs::study_day(now_ms);
        let shown_ms = now_ms.max(self.max_event_t.saturating_add(1));

        // 1. Ready relearning cards
        let mut ready_relearn: Vec<(&String, &CardState)> = self
            .states
            .iter()
            .filter(|(w, s)| {
                s.relearning
                    && (self.relearn_cooldown.get(*w).copied().unwrap_or(0) == 0 || now_ms >= s.relearn_due_ms)
            })
            .collect();
        ready_relearn.sort_by(|a, b| a.1.last_review_ms.cmp(&b.1.last_review_ms).then_with(|| a.0.cmp(b.0)));
        if let Some((word, _)) = ready_relearn.first() {
            return Some(ActiveCard { word: (*word).clone(), kind: CardOrigin::Relearning, context: None, shown_ms });
        }

        // 2. Due multi-day cards
        let mut due: Vec<(&String, &CardState)> = self
            .states
            .iter()
            .filter(|(_, s)| !s.relearning && s.due_day <= today)
            .collect();
        due.sort_by(|a, b| {
            a.1.due_day
                .cmp(&b.1.due_day)
                .then_with(|| a.1.last_review_ms.cmp(&b.1.last_review_ms))
                .then_with(|| a.0.cmp(b.0))
        });
        if let Some((word, _)) = due.first() {
            return Some(ActiveCard { word: (*word).clone(), kind: CardOrigin::Due, context: None, shown_ms });
        }

        // 3. New words from active book (starting after Learned up to, in chapter first-appearance order)
        let quota = srs::daily_new_quota(&self.states, today, srs_settings) + self.extra_new_today;
        let introduced = srs::new_introduced_today(&self.states, today);
        if introduced < quota {
            if let (Some(book), Some(tok), Some(lookup)) = (books.iter().find(|b| b.id == self.book), tokenizer, lookup) {
                let known_elsewhere: HashSet<&str> = books.iter().flat_map(|b| b.learned_words()).collect();
                let start_chapter = book.learned.map_or(0, |pos| pos + 1);
                for ch in start_chapter..book.chapters.len() {
                    let has_unseen = book.words[ch].iter().any(|w| {
                        !self.deleted.contains(w.as_str())
                            && !self.states.contains_key(w.as_str())
                            && !known_elsewhere.contains(w.as_str())
                            && lookup.words.contains(base_word_of_key(w))
                    });
                    if !has_unseen {
                        continue;
                    }
                    let list = self.cache.chapter_words(book, ch, tok, generation);
                    if let Some(ctx) = list.iter().find(|c| {
                        !self.deleted.contains(&c.key)
                            && !self.states.contains_key(&c.key)
                            && !known_elsewhere.contains(c.key.as_str())
                            && lookup.words.has_definition(&c.parsed.base_word, &c.parsed.pronunciation, &c.parsed.pos)
                    }) {
                        return Some(ActiveCard {
                            word: ctx.key.clone(),
                            kind: CardOrigin::New { chapter: ch },
                            context: Some(ctx.clone()),
                            shown_ms,
                        });
                    }
                }
            }
        }

        // 4. Any remaining relearning cards (so failed cards finish before ending the session)
        let mut rest_relearn: Vec<(&String, &CardState)> = self.states.iter().filter(|(_, s)| s.relearning).collect();
        rest_relearn.sort_by(|a, b| a.1.last_review_ms.cmp(&b.1.last_review_ms).then_with(|| a.0.cmp(b.0)));
        if let Some((word, _)) = rest_relearn.first() {
            return Some(ActiveCard { word: (*word).clone(), kind: CardOrigin::Relearning, context: None, shown_ms });
        }

        None
    }

    fn resolve_context(
        &mut self,
        word_key: &str,
        preferred_book: Option<&str>,
        preferred_chapter: Option<usize>,
        books: &[Book],
        generation: u64,
        tokenizer: Option<&mut JapaneseTokenizer>,
    ) -> WordContext {
        let active_book = books.iter().find(|b| b.id == self.book);
        let state_source = self.states.get(word_key).map(|s| (s.source_book.as_deref(), s.source_chapter));
        let (src_hash, src_ch) = match (preferred_book, preferred_chapter) {
            (Some(b), Some(c)) => (Some(b), Some(c)),
            _ => match state_source {
                Some((b, c)) => (b, c),
                None => (None, None),
            },
        };

        if let Some(tok) = tokenizer {
            // Try preferred/recorded source book & chapter first
            if let (Some(hash), Some(ch)) = (src_hash, src_ch) {
                if let Some(book) = books.iter().find(|b| b.hash.as_deref() == Some(hash) && ch < b.chapters.len()) {
                    if let Some(ctx) = self.cache.find_word(book, ch, word_key, tok, generation) {
                        return ctx;
                    }
                }
            }
            // Next try active book's first occurrence chapter, then any other loaded book
            for book in active_book.into_iter().chain(books.iter().filter(|b| b.id != self.book)) {
                if let Some(ch) = book.first_chapter_of(word_key) {
                    if let Some(ctx) = self.cache.find_word(book, ch, word_key, tok, generation) {
                        return ctx;
                    }
                }
            }
        }

        synthetic_context(word_key, active_book)
    }

    fn due_and_new_counts(&self, books: &[Book], lookup: Option<&Lookup>, srs_settings: &SrsSettings, now_ms: u64) -> (usize, usize, usize) {
        let today = srs::study_day(now_ms);
        let due_count = self.states.values().filter(|s| s.relearning || s.due_day <= today).count();
        let quota = srs::daily_new_quota(&self.states, today, srs_settings) + self.extra_new_today;
        let introduced = srs::new_introduced_today(&self.states, today);
        let mut new_left = quota.saturating_sub(introduced);
        if let (Some(book), Some(lookup)) = (books.iter().find(|b| b.id == self.book), lookup) {
            let known_elsewhere: HashSet<&str> = books.iter().flat_map(|b| b.learned_words()).collect();
            let start = book.learned.map_or(0, |p| p + 1);
            let available: usize = book.words[start..]
                .iter()
                .flat_map(|ws| ws.iter())
                .filter(|w| {
                    !self.deleted.contains(w.as_str())
                        && !self.states.contains_key(w.as_str())
                        && !known_elsewhere.contains(w.as_str())
                        && lookup.words.contains(base_word_of_key(w))
                })
                .take(new_left)
                .count();
            new_left = available;
        } else {
            new_left = 0;
        }
        (due_count, new_left, quota)
    }

    /// Progress in the current chapter being learned (the first chapter after `book.learned`
    /// that still has unlearned words, or the last non-empty chapter if all are learned).
    pub fn chapter_progress(
        &mut self,
        books: &[Book],
        generation: u64,
        tokenizer: Option<&mut JapaneseTokenizer>,
        lookup: Option<&Lookup>,
    ) -> Option<ChapterProgress> {
        let book = books.iter().find(|b| b.id == self.book)?;
        let tok = tokenizer?;
        let lookup = lookup?;
        let start_chapter = book.learned.map_or(0, |pos| pos + 1);
        if start_chapter >= book.chapters.len() {
            return None;
        }
        let known_elsewhere: HashSet<&str> = books.iter().flat_map(|b| b.learned_words()).collect();
        for ch in start_chapter..book.chapters.len() {
            let has_unseen = book.words[ch].iter().any(|w| {
                !self.deleted.contains(w.as_str())
                    && !is_word_learned(&self.states, w.as_str())
                    && !known_elsewhere.contains(w.as_str())
                    && lookup.words.contains(base_word_of_key(w))
            });
            if !has_unseen {
                continue;
            }
            let cached = self.cache.chapter(book, ch, tok, generation);
            let mut learned_words = 0usize;
            let mut total_to_learn = 0usize;
            let mut first_unknown_index = None;
            for c in &cached.words {
                if self.deleted.contains(&c.key)
                    || known_elsewhere.contains(c.key.as_str())
                    || !lookup.words.has_definition(&c.parsed.base_word, &c.parsed.pronunciation, &c.parsed.pos)
                {
                    continue;
                }
                total_to_learn += 1;
                if is_word_learned(&self.states, &c.key) {
                    learned_words += 1;
                } else if first_unknown_index.is_none() {
                    first_unknown_index = Some(c.word_index);
                }
            }
            if let Some(idx) = first_unknown_index {
                return Some(ChapterProgress {
                    chapter: ch,
                    chapter_label: book.chapter_label(ch),
                    learned_words,
                    total_to_learn,
                    first_unknown_index: idx,
                    total_chapter_words: cached.total_words,
                });
            }
        }
        // Fallback when all remaining chapters have 0 unknown words left
        for ch in (start_chapter..book.chapters.len()).rev() {
            let has_candidates = book.words[ch].iter().any(|w| {
                !self.deleted.contains(w.as_str())
                    && !known_elsewhere.contains(w.as_str())
                    && lookup.words.contains(base_word_of_key(w))
            });
            if !has_candidates {
                continue;
            }
            let cached = self.cache.chapter(book, ch, tok, generation);
            let total_to_learn = cached
                .words
                .iter()
                .filter(|c| {
                    !self.deleted.contains(&c.key)
                        && !known_elsewhere.contains(c.key.as_str())
                        && lookup.words.has_definition(&c.parsed.base_word, &c.parsed.pronunciation, &c.parsed.pos)
                })
                .count();
            if total_to_learn > 0 {
                return Some(ChapterProgress {
                    chapter: ch,
                    chapter_label: book.chapter_label(ch),
                    learned_words: total_to_learn,
                    total_to_learn,
                    first_unknown_index: cached.total_words,
                    total_chapter_words: cached.total_words,
                });
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut Ui,
        books: &[Book],
        generation: u64,
        mut tokenizer: Option<&mut JapaneseTokenizer>,
        lookup: Option<&Lookup>,
        srs_settings: &SrsSettings,
        now_ms: u64,
        font_size: f32,
        pitch_gap: f32,
        fonts: &FlashcardFontConfig,
        palette: Palette,
        show_settings: bool,
    ) -> Option<FlashcardAction> {
        let mut action = None;
        let ctx = ui.ctx().clone();

        if let Some(cursor) = self.history_cursor {
            if cursor >= self.history.len() {
                self.history_cursor = None;
            }
        }
        if self.history_cursor.is_none() {
            self.ensure_current(books, generation, tokenizer.as_deref_mut(), lookup, srs_settings, now_ms);
        }

        let (due_count, new_left, _quota) = self.due_and_new_counts(books, lookup, srs_settings, now_ms);
        let chapter_progress = self.chapter_progress(books, generation, tokenizer.as_deref_mut(), lookup);

        // Status line (Due/New or History counter)
        ui.horizontal_wrapped(|ui| {
            if let Some(i) = self.history_cursor {
                ui.label(
                    RichText::new(format!("History {}/{}", i + 1, self.history.len()))
                        .small()
                        .color(palette.accent),
                );
            } else {
                ui.label(
                    RichText::new(format!("Due: {due_count} · New today: {new_left}"))
                        .small()
                        .color(palette.secondary_text),
                );
            }
        });
        if let Some(progress) = &chapter_progress {
            let pct = progress.coverage_pct();
            let metrics = format!("· {}/{} learned · {pct:.1}% covered", progress.learned_words, progress.total_to_learn);
            let hover = format!(
                "{}\nLearned {} / {} words to learn in this chapter\nChapter covered: {} / {} words ({pct:.1}%)",
                progress.chapter_label,
                progress.learned_words,
                progress.total_to_learn,
                progress.first_unknown_index,
                progress.total_chapter_words,
            );
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                let font_id = egui::TextStyle::Small.resolve(ui.style());
                let metrics_galley = ui.painter().layout_no_wrap(metrics.clone(), font_id.clone(), palette.secondary_text);
                let title_galley = ui.painter().layout_no_wrap(progress.chapter_label.clone(), font_id, palette.secondary_text);
                let max_title_w = (ui.available_width() - metrics_galley.size().x - ui.spacing().item_spacing.x).max(40.0);
                let title_w = (title_galley.size().x + 2.0).min(max_title_w);
                let row_h = metrics_galley.size().y.max(title_galley.size().y);
                ui.allocate_ui_with_layout(vec2(title_w, row_h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(&progress.chapter_label).small().color(palette.secondary_text)).truncate())
                        .on_hover_text(&hover);
                });
                ui.label(RichText::new(&metrics).small().color(palette.secondary_text))
                    .on_hover_text(&hover);
            });
        }
        ui.add_space(6.0);

        // Determine active display target (history entry vs current card)
        let viewing_history = self.history_cursor.and_then(|i| self.history.get(i).cloned().map(|e| (i, e)));
        if viewing_history.is_none() && self.current.is_none() {
            #[cfg(test)]
            {
                self.last_current_btn_rect = Rect::NOTHING;
            }
            let empty_area = ui.available_rect_before_wrap();
            self.empty_state_ui(ui, books, tokenizer.is_some(), palette);
            if !self.history.is_empty() && !show_settings {
                let down_is_prev = srs_settings.history_swipe_down;
                if !ctx.egui_wants_keyboard_input() {
                    let (down_key, up_key) = ctx.input(|i| (i.key_pressed(egui::Key::ArrowDown), i.key_pressed(egui::Key::ArrowUp)));
                    if (down_is_prev && down_key && !up_key) || (!down_is_prev && up_key && !down_key) {
                        self.go_history_prev();
                        ctx.request_repaint();
                        return None;
                    }
                }
                let (pressed, down, origin, pos, now_sec) = ctx.input(|i| {
                    (
                        i.pointer.primary_pressed(),
                        i.pointer.primary_down(),
                        i.pointer.press_origin(),
                        i.pointer.latest_pos(),
                        i.time,
                    )
                });
                if pressed {
                    if let Some(orig) = origin.filter(|o| empty_area.contains(*o) && ctx.layer_id_at(*o) == Some(ui.layer_id())) {
                        self.drag = Some(SwipeDrag {
                            origin: orig,
                            delta: egui::Vec2::ZERO,
                            locked: None,
                            pressed_at: now_sec,
                            peeked_default: false,
                            can_swipe_down: down_is_prev,
                            can_swipe_up: !down_is_prev,
                            in_scroll_zone: false,
                            started_in_card: false,
                        });
                    }
                } else if down {
                    if let (Some(mut drag), Some(pos)) = (self.drag, pos) {
                        drag.delta = pos - drag.origin;
                        let toward_prev = if down_is_prev { drag.delta.y > 12.0 } else { drag.delta.y < -12.0 };
                        if drag.locked.is_none() && toward_prev && drag.delta.y.abs() > drag.delta.x.abs() * 1.3 {
                            drag.locked = Some(DragLock::VerticalHistory);
                        }
                        self.drag = Some(drag);
                        if drag.locked == Some(DragLock::VerticalHistory) {
                            let threshold = (empty_area.height() * 0.12).clamp(44.0, 96.0);
                            let ready = drag.delta.y.abs() >= threshold;
                            let (label, y) = if down_is_prev {
                                (if ready { "↓ Release for previous" } else { "↓ Previous" }, empty_area.top() + 20.0)
                            } else {
                                (if ready { "↑ Release for previous" } else { "↑ Previous" }, empty_area.bottom() - 20.0)
                            };
                            let banner = Rect::from_center_size(pos2(empty_area.center().x, y), vec2(180.0, 26.0));
                            ui.painter().rect_filled(banner, CornerRadius::same(6), palette.accent);
                            ui.painter().text(banner.center(), Align2::CENTER_CENTER, label, FontId::proportional(13.0), theme::contrast_text(palette.accent));
                            ctx.request_repaint();
                        }
                    }
                } else if let Some(drag) = self.drag.take() {
                    if drag.locked == Some(DragLock::VerticalHistory) {
                        let threshold = (empty_area.height() * 0.12).clamp(44.0, 96.0);
                        let triggered = if down_is_prev { drag.delta.y >= threshold } else { drag.delta.y <= -threshold };
                        if triggered {
                            self.go_history_prev();
                            ctx.request_repaint();
                        }
                    }
                }
            } else {
                self.drag = None;
            }
            return None;
        }

        let (word_key, badge_text, history_info, word_ctx, card_t) = if let Some((hist_idx, entry)) = viewing_history {
            let context = self.resolve_context(
                &entry.word,
                entry.book_hash.as_deref(),
                entry.chapter,
                books,
                generation,
                tokenizer,
            );
            let badge = if entry.grade == GRADE_AGAIN {
                "Reviewed · Wrong".to_string()
            } else {
                "Reviewed · Correct".to_string()
            };
            let entry_t = entry.t;
            (entry.word.clone(), badge, Some((hist_idx, entry)), context, entry_t)
        } else {
            let active = self.current.clone().unwrap();
            let context = match active.context {
                Some(c) => c,
                None => self.resolve_context(&active.word, None, None, books, generation, tokenizer),
            };
            let badge = match active.kind {
                CardOrigin::Relearning => "Relearning".to_string(),
                CardOrigin::Due => "Review".to_string(),
                CardOrigin::New { .. } => {
                    if context.chapter_label.is_empty() || !context.sentence.is_empty() {
                        "New".to_string()
                    } else {
                        format!("New · {}", context.chapter_label)
                    }
                }
            };
            (active.word, badge, None, context, active.shown_ms)
        };

        let revealed = if history_info.is_some() { self.history_revealed } else { self.current_revealed };
        let front_word = word_ctx.front_word(srs_settings.prefer_kanji_front);
        let front_words = word_ctx.front_words(srs_settings.prefer_kanji_front, srs_settings.show_all_kanji_front);
        let body = reader::popup_body(font_size);
        let modal_open = show_settings || self.pending_delete.is_some();
        let card_key = (self.history_cursor, word_key.clone(), if history_info.is_some() { 0 } else { self.card_serial });
        let active_front_font = self.resolve_front_font(card_key.clone(), fonts, revealed, now_ms);
        let random_active = active_front_font.is_some();
        if revealed || modal_open || !random_active {
            self.font_popup_open = false;
        }
        let (now_sec, pointer_down) = ctx.input(|i| (i.time, i.pointer.primary_down()));
        if !revealed && !modal_open && !self.font_popup_open && random_active && pointer_down {
            if let Some(drag) = &mut self.drag {
                if drag.locked.is_none() {
                    let elapsed = now_sec - drag.pressed_at;
                    if elapsed >= HOLD_PEEK_SECS {
                        drag.peeked_default = true;
                    } else {
                        ctx.request_repaint_after(std::time::Duration::from_secs_f64((HOLD_PEEK_SECS - elapsed).max(0.0)));
                    }
                }
            }
        }
        let peeking_default = !revealed && pointer_down && self.drag.is_some_and(|d| d.peeked_default && d.locked.is_none());

        // Keyboard shortcuts (ignored when settings/confirm modal open or a widget owns keyboard input)
        if !show_settings && !ctx.egui_wants_keyboard_input() {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                if self.pending_delete.is_some() {
                    self.pending_delete = None;
                } else if self.font_popup_open {
                    self.font_popup_open = false;
                } else if self.kanji_popup.is_some() {
                    self.kanji_popup = None;
                } else {
                    self.sentence_expanded = false;
                }
            }
            if !modal_open {
                if ctx.input(|i| i.key_pressed(egui::Key::Space) || i.key_pressed(egui::Key::Enter)) {
                    if history_info.is_some() {
                        self.history_revealed = !self.history_revealed;
                    } else {
                        self.current_revealed = !self.current_revealed;
                    }
                    self.sentence_expanded = false;
                    self.last_dict_scroll = None;
                    self.font_popup_open = false;
                }
                if self.kanji_popup.is_none() && !self.font_popup_open {
                    let (left, right, down_key, up_key) = ctx.input(|i| {
                        (
                            i.key_pressed(egui::Key::ArrowLeft),
                            i.key_pressed(egui::Key::ArrowRight),
                            i.key_pressed(egui::Key::ArrowDown),
                            i.key_pressed(egui::Key::ArrowUp),
                        )
                    });
                    if left != right {
                        let grade = if left { GRADE_AGAIN } else { GRADE_GOOD };
                        action = Some(make_action(card_t, &word_key, grade, &word_ctx, &history_info));
                    } else if down_key != up_key {
                        let go_prev = (down_key && srs_settings.history_swipe_down) || (up_key && !srs_settings.history_swipe_down);
                        if go_prev {
                            self.go_history_prev();
                        } else {
                            self.go_history_next();
                        }
                        ctx.request_repaint();
                        return None;
                    }
                }
            }
        }

        // Card layout: centered column up to CARD_MAX_WIDTH, filling available height cleanly on phones
        let area = ui.available_rect_before_wrap();
        let card_width = (area.width() - 8.0).clamp(240.0, CARD_MAX_WIDTH);
        let side_margin = ((area.width() - card_width) / 2.0).max(0.0);
        let buttons_h = 42.0;
        let gap = 10.0;
        let bottom_pad = 4.0;
        let card_outer_h = (area.height() - buttons_h - gap - bottom_pad).max(180.0);

        let mut card_rect = Rect::NOTHING;
        let mut sentence_rect = Rect::NOTHING;
        let mut dict_scroll_y: Option<f32> = None;
        let was_expanded = self.sentence_expanded;
        let has_sentence = !word_ctx.sentence.is_empty();
        let mut delete_btn_rect = Rect::NOTHING;
        let mut delete_clicked = false;
        let mut font_btn_rect = Rect::NOTHING;
        let mut font_btn_clicked = false;
        let mut current_btn_rect = Rect::NOTHING;
        let mut return_to_current = false;
        let mut clicked_kanji: Option<char> = None;
        let mut flip_requested = false;
        let mut swipe_grade: Option<u8> = None;
        let mut button_grade: Option<u8> = None;

        // Current visual drag offset if locked into a horizontal swipe or vertical history swipe
        let drag_dx = self
            .drag
            .filter(|d| d.locked == Some(DragLock::Horizontal))
            .map_or(0.0, |d| d.delta.x.clamp(-70.0, 70.0));
        let drag_dy = self
            .drag
            .filter(|d| d.locked == Some(DragLock::VerticalHistory))
            .map_or(0.0, |d| {
                if d.delta.y > 0.0 && d.can_swipe_down {
                    d.delta.y.clamp(0.0, 56.0)
                } else if d.delta.y < 0.0 && d.can_swipe_up {
                    d.delta.y.clamp(-56.0, 0.0)
                } else {
                    0.0
                }
            });
        let base_left = area.left() + side_margin;
        let base_card_rect = Rect::from_min_size(pos2(base_left, area.top()), vec2(card_width, card_outer_h));
        let scroll_zone = back_scroll_zone(base_card_rect);
        let card_left = base_left + drag_dx;
        let card_top = area.top() + drag_dy;
        let card_col_rect = Rect::from_min_size(pos2(card_left, card_top), vec2(card_width, card_outer_h));
        let buttons_rect = Rect::from_min_size(pos2(base_left, area.bottom() - buttons_h - bottom_pad), vec2(card_width, buttons_h));
        let panel_swipe_rect = Rect::from_min_max(area.min, pos2(area.right(), buttons_rect.top()));

        ui.scope_builder(egui::UiBuilder::new().max_rect(card_col_rect), |ui| {
            ui.set_clip_rect(area.expand(2.0));
            ui.set_width(card_width);
            let mut frame = theme::card(palette);
            if let Some(d) = self.drag.filter(|d| d.locked == Some(DragLock::Horizontal)) {
                let color = if d.delta.x < 0.0 {
                    palette.button_red
                } else {
                    palette.button_green
                };
                frame = frame.stroke(Stroke::new(2.0, color));
            } else if self.drag.is_some_and(|d| d.locked == Some(DragLock::VerticalHistory)) {
                frame = frame.stroke(Stroke::new(2.0, palette.accent));
            }
            let inner_w = (card_width - 24.0).max(180.0);
            let inner_h = (card_outer_h - 26.0).max(140.0);
            let card_resp = frame.show(ui, |ui| {
                ui.set_width(inner_w);
                ui.set_min_height(inner_h);
                if !revealed {
                    // Front of card: header row with subtle top-left font button, centered badge,
                    // and subtle top-right delete icon, plus centered word body
                    let card_inner_left = ui.cursor().left();
                    let card_inner_top = ui.cursor().top();
                    let item_gap = ui.spacing().item_spacing.y;
                    let header_h = 26.0;
                    let body_h = (inner_h - header_h - item_gap).max(114.0);
                    let header_rect = Rect::from_min_size(pos2(card_inner_left, card_inner_top), vec2(inner_w, header_h));
                    let front_rect = Rect::from_min_size(pos2(card_inner_left, header_rect.bottom() + item_gap), vec2(inner_w, body_h));

                    ui.scope_builder(egui::UiBuilder::new().max_rect(header_rect), |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(4.0);
                            ui.label(RichText::new(&badge_text).small().color(palette.secondary_text));
                        });
                    });
                    if random_active {
                        ui.scope_builder(egui::UiBuilder::new().max_rect(header_rect), |ui| {
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                let font_resp = font_info_button(ui, self.font_popup_open, palette);
                                font_btn_rect = font_resp.rect;
                                if font_resp.clicked() {
                                    font_btn_clicked = true;
                                }
                            });
                        });
                    }
                    ui.scope_builder(egui::UiBuilder::new().max_rect(header_rect), |ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let del_resp = delete_card_button(ui, palette);
                            delete_btn_rect = del_resp.rect;
                            if del_resp.clicked() {
                                delete_clicked = true;
                            }
                        });
                    });
                    let resp = ui.interact(front_rect, ui.scope_id().with("flashcard-front-body"), Sense::click_and_drag());
                    ui.scope_builder(egui::UiBuilder::new().max_rect(front_rect), |ui| {
                        ui.vertical_centered(|ui| {
                            let word_size = (font_size * 2.4).clamp(36.0, 64.0);
                            let words_h = (front_words.len() as f32) * word_size * 1.25;
                            let hint_h = if !peeking_default && !self.hint_dismissed { 36.0 } else { 0.0 };
                            ui.add_space(((body_h - (words_h + hint_h).max(90.0)) * 0.45).max(12.0));
                            let word_family = if peeking_default {
                                egui::FontFamily::Proportional
                            } else if let Some(FrontFontOption { family: Some(family), .. }) = &active_front_font {
                                family.clone()
                            } else {
                                egui::FontFamily::Proportional
                            };
                            for w in &front_words {
                                ui.label(RichText::new(*w).font(FontId::new(word_size, word_family.clone())));
                            }
                            if !peeking_default && !self.hint_dismissed {
                                ui.add_space(18.0);
                                let hint = if random_active {
                                    "Tap or Space to reveal · Hold for default font · Swipe or ← / → to grade"
                                } else {
                                    "Tap or Space to reveal · Swipe or ← / → to grade"
                                };
                                ui.label(RichText::new(hint).small().color(palette.secondary_text));
                            }
                        });
                    });
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
                        && self.drag.is_none_or(|d| !matches!(d.locked, Some(DragLock::Horizontal | DragLock::VerticalHistory)) && !d.peeked_default)
                        && !delete_clicked
                        && !font_btn_clicked
                        && !self.font_popup_open
                        && !modal_open
                    {
                        flip_requested = true;
                    }
                    ui.advance_cursor_after_rect(Rect::from_min_max(header_rect.min, front_rect.max));
                } else {
                    // Back of card: optional history banner + top-right delete icon, dictionary window, then first sentence at bottom
                    let card_inner_bottom = ui.cursor().top() + inner_h;
                    ui.horizontal(|ui| {
                        let left_w = (inner_w - 30.0).max(100.0);
                        ui.allocate_ui_with_layout(vec2(left_w, 26.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(&badge_text).small().color(palette.secondary_text));
                                if let Some((_, ref entry)) = history_info {
                                    let label = if entry.grade == GRADE_AGAIN {
                                        RichText::new("Swipe or ← / → to overwrite").small().color(palette.orange)
                                    } else {
                                        RichText::new("Swipe or ← / → to overwrite").small().color(palette.secondary_text)
                                    };
                                    ui.label(label);
                                }
                            });
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let del_resp = delete_card_button(ui, palette);
                            delete_btn_rect = del_resp.rect;
                            if del_resp.clicked() {
                                delete_clicked = true;
                            }
                        });
                    });
                    ui.separator();

                    let used = lookup.map(|l| usage(&l.words, &word_ctx.parsed, word_ctx.next));
                    let book_spellings: Vec<&str> = word_ctx.kanji_spellings.iter().map(String::as_str).collect();
                    let surface = if word_ctx.surface.is_empty() {
                        front_word
                    } else {
                        word_ctx.surface.as_str()
                    };
                    let sent_inner_w = (inner_w - 20.0).max(100.0);
                    let item_gap = body * 0.35;
                    let text_color = ui.visuals().text_color();
                    let allow_drag_scroll = match self.drag {
                        Some(d) => d.in_scroll_zone && !matches!(d.locked, Some(DragLock::Horizontal | DragLock::VerticalHistory)),
                        None => true,
                    };
                    let scroll_source = egui::scroll_area::ScrollSource {
                        scroll_bar: false,
                        drag: if allow_drag_scroll {
                            egui::scroll_area::DragScroll::Always
                        } else {
                            egui::scroll_area::DragScroll::Never
                        },
                        mouse_wheel: true,
                    };

                    if has_sentence && !self.sentence_expanded {
                        let chevron_w = 16.0;
                        let line_w = (sent_inner_w - chevron_w).max(60.0);
                        let collapsed_galley = collapsed_sentence_galley(
                            ui,
                            &word_ctx.sentence,
                            &word_ctx.highlight,
                            body * 1.05,
                            line_w,
                            fonts.text_family.clone(),
                            palette,
                        );
                        let row_h = collapsed_galley.size().y.max(16.0);
                        let box_h = row_h + 12.0;
                        let reserve = box_h + 24.0;
                        let dict_h = (card_inner_bottom - ui.cursor().top() - reserve).max(100.0);
                        let dict_out = egui::ScrollArea::vertical()
                            .id_salt(("flashcard-dict", &word_key, self.history_cursor))
                            .max_height(dict_h)
                            .auto_shrink([false, false])
                            .scroll_source(scroll_source)
                            .show(ui, |ui| {
                                clicked_kanji = reader::word_ui(
                                    ui,
                                    &word_ctx.parsed,
                                    surface,
                                    &book_spellings,
                                    lookup,
                                    used.as_ref(),
                                    WordDisplay::Dictionary,
                                    body,
                                    pitch_gap,
                                    palette,
                                );
                            });
                        dict_scroll_y = Some(dict_out.state.clamped_offset().y);

                        ui.separator();
                        let frame_resp = egui::Frame::new()
                            .fill(palette.sidebar)
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(egui::Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                let (rect, _) = ui.allocate_exact_size(vec2(sent_inner_w, row_h), Sense::hover());
                                if ui.is_rect_visible(rect) {
                                    let galley_y = rect.center().y - collapsed_galley.size().y * 0.5;
                                    ui.painter().galley(pos2(rect.left(), galley_y), collapsed_galley, text_color);
                                    ui.painter().text(
                                        pos2(rect.right() - 6.0, rect.center().y),
                                        Align2::CENTER_CENTER,
                                        "▾",
                                        FontId::proportional(11.0),
                                        palette.secondary_text,
                                    );
                                }
                            });
                        sentence_rect = frame_resp.response.rect;
                        if !modal_open {
                            frame_resp.response.on_hover_cursor(egui::CursorIcon::PointingHand);
                        }
                    } else {
                        let (wr_job, wr_h) = if has_sentence {
                            if let Some(reading) = &word_ctx.parsed.written_reading {
                                let mut parts = vec![(surface, text_color)];
                                parts.extend(reader::readings_parts(&[reading.as_str()], palette));
                                let mut job = reader::colored(ui, &parts, body * 0.95, false);
                                job.wrap.max_width = sent_inner_w;
                                let h = ui.painter().layout_job(job.clone()).size().y + item_gap;
                                (Some(job), h)
                            } else {
                                (None, 0.0)
                            }
                        } else {
                            (None, 0.0)
                        };
                        let (forms_job, forms_h) = if has_sentence && !word_ctx.parsed.forms.is_empty() {
                            let forms_text = word_ctx.parsed.forms.join(", ");
                            let mut job = reader::colored(ui, &[(&forms_text, palette.grammar)], body * 0.9, false);
                            job.wrap.max_width = sent_inner_w;
                            let h = ui.painter().layout_job(job.clone()).size().y + item_gap;
                            (Some(job), h)
                        } else {
                            (None, 0.0)
                        };
                        let usage_badge = if has_sentence {
                            used.as_ref().filter(|u| u.part != Part::Faint)
                        } else {
                            None
                        };
                        let badge_h = if usage_badge.is_some() {
                            (body * 0.75 * 1.35 + 8.0).max(ui.spacing().interact_size.y) + item_gap
                        } else {
                            0.0
                        };
                        let has_meta = wr_job.is_some() || forms_job.is_some() || usage_badge.is_some();

                        let (sent_job, sent_text_h, chrome_h, box_h, reserve) = if has_sentence {
                            let job = sentence_job(ui, &word_ctx.sentence, &word_ctx.highlight, body * 1.05, sent_inner_w, fonts.text_family.clone(), palette);
                            let text_h = ui.painter().layout_job(job.clone()).size().y;
                            let ch_h = if word_ctx.chapter_label.is_empty() { 0.0 } else { 15.0 + item_gap };
                            let meta_h = (if has_meta { 2.0 } else { 0.0 }) + wr_h + forms_h + badge_h;
                            let chrome_h = 20.0 + ch_h + meta_h + 4.0;
                            let natural_h = text_h + chrome_h;
                            let avail_h = (card_inner_bottom - ui.cursor().top()).max(140.0);
                            let max_box_h = (inner_h * 0.48)
                                .max(chrome_h + 44.0)
                                .min((avail_h - 100.0 - 24.0).max(chrome_h + 36.0));
                            let box_h = natural_h.min(max_box_h);
                            (Some(job), text_h, chrome_h, box_h, box_h + 24.0)
                        } else {
                            (None, 0.0, 0.0, 0.0, 0.0)
                        };

                        let dict_h = (card_inner_bottom - ui.cursor().top() - reserve).max(100.0);
                        let dict_out = egui::ScrollArea::vertical()
                            .id_salt(("flashcard-dict", &word_key, self.history_cursor))
                            .max_height(dict_h)
                            .auto_shrink([false, false])
                            .scroll_source(scroll_source)
                            .show(ui, |ui| {
                                clicked_kanji = reader::word_ui(
                                    ui,
                                    &word_ctx.parsed,
                                    surface,
                                    &book_spellings,
                                    lookup,
                                    used.as_ref(),
                                    WordDisplay::Dictionary,
                                    body,
                                    pitch_gap,
                                    palette,
                                );
                            });
                        dict_scroll_y = Some(dict_out.state.clamped_offset().y);

                        if let Some(job) = sent_job {
                            ui.separator();
                            let needs_scroll = sent_text_h + chrome_h > box_h;
                            let frame_resp = egui::Frame::new()
                                .fill(palette.sidebar)
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(egui::Margin::same(10))
                                .show(ui, |ui| {
                                    ui.set_width(sent_inner_w);
                                    ui.spacing_mut().item_spacing.y = item_gap;
                                    if !word_ctx.chapter_label.is_empty() {
                                        ui.horizontal(|ui| {
                                            ui.set_width(sent_inner_w);
                                            ui.label(RichText::new(&word_ctx.chapter_label).small().color(palette.secondary_text));
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                ui.label(RichText::new("▴").small().color(palette.secondary_text));
                                            });
                                        });
                                    }
                                    if needs_scroll {
                                        let max_text_h = (box_h - chrome_h).max(36.0);
                                        egui::ScrollArea::vertical()
                                            .id_salt(("flashcard-sent", &word_key, self.history_cursor))
                                            .max_height(max_text_h)
                                            .auto_shrink([false, true])
                                            .scroll_source(scroll_source)
                                            .show(ui, |ui| {
                                                ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Wrap));
                                            });
                                    } else {
                                        ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Wrap));
                                    }
                                    if has_meta {
                                        ui.add_space(2.0);
                                    }
                                    if let Some(job) = wr_job {
                                        ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Wrap));
                                    }
                                    if let Some(job) = forms_job {
                                        ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Wrap));
                                    }
                                    if let Some(u) = usage_badge {
                                        reader::usage_marker_ui(ui, u, body, palette);
                                    }
                                });
                            sentence_rect = frame_resp.response.rect;
                            if word_ctx.chapter_label.is_empty() && ui.is_rect_visible(sentence_rect) {
                                ui.painter().text(
                                    pos2(sentence_rect.right() - 10.0, sentence_rect.top() + 10.0),
                                    Align2::RIGHT_TOP,
                                    "▴",
                                    FontId::proportional(11.0),
                                    palette.secondary_text,
                                );
                            }
                            if !modal_open {
                                frame_resp.response.on_hover_cursor(egui::CursorIcon::PointingHand);
                            }
                        }
                    }
                }
            });
            card_rect = card_resp.response.rect;

            // Drag feedback banner when actively swiping left/right or up/down for history
            if let Some(d) = self.drag.filter(|d| d.locked == Some(DragLock::Horizontal)) {
                let threshold = (card_rect.width() * 0.18).clamp(48.0, 110.0);
                let ready = d.delta.x.abs() >= threshold;
                let (label, color) = if d.delta.x < 0.0 {
                    (if ready { "← Release for Wrong" } else { "← Wrong" }, palette.button_red)
                } else {
                    (if ready { "Release for Correct →" } else { "Correct →" }, palette.button_green)
                };
                let banner = Rect::from_center_size(pos2(card_rect.center().x, card_rect.top() + 20.0), vec2(180.0, 26.0));
                ui.painter().rect_filled(banner, CornerRadius::same(6), color);
                ui.painter().text(banner.center(), Align2::CENTER_CENTER, label, FontId::proportional(13.0), theme::contrast_text(color));
            } else if let Some(d) = self.drag.filter(|d| d.locked == Some(DragLock::VerticalHistory)) {
                let v_threshold = (card_rect.height() * 0.12).clamp(44.0, 96.0);
                let down_is_prev = srs_settings.history_swipe_down;
                let to_current = self.history_cursor.is_some_and(|i| i + 1 >= self.history.len());
                if d.delta.y > 0.0 && d.can_swipe_down {
                    let ready = d.delta.y >= v_threshold;
                    let label = if down_is_prev {
                        if ready { "↓ Release for previous" } else { "↓ Previous" }
                    } else if to_current {
                        if ready { "↓ Release for current" } else { "↓ Current" }
                    } else if ready {
                        "↓ Release for next"
                    } else {
                        "↓ Next"
                    };
                    let banner = Rect::from_center_size(pos2(card_rect.center().x, card_rect.top() + 20.0), vec2(180.0, 26.0));
                    ui.painter().rect_filled(banner, CornerRadius::same(6), palette.accent);
                    ui.painter().text(banner.center(), Align2::CENTER_CENTER, label, FontId::proportional(13.0), theme::contrast_text(palette.accent));
                } else if d.delta.y < 0.0 && d.can_swipe_up {
                    let ready = -d.delta.y >= v_threshold;
                    let label = if !down_is_prev {
                        if ready { "↑ Release for previous" } else { "↑ Previous" }
                    } else if to_current {
                        if ready { "↑ Release for current" } else { "↑ Current" }
                    } else if ready {
                        "↑ Release for next"
                    } else {
                        "↑ Next"
                    };
                    let banner = Rect::from_center_size(pos2(card_rect.center().x, card_rect.bottom() - 20.0), vec2(180.0, 26.0));
                    ui.painter().rect_filled(banner, CornerRadius::same(6), palette.accent);
                    ui.painter().text(banner.center(), Align2::CENTER_CENTER, label, FontId::proportional(13.0), theme::contrast_text(palette.accent));
                }
            }
        });

        let dict_offset_changed = match (dict_scroll_y, &self.last_dict_scroll) {
            (Some(y), Some((prev_key, prev_y))) if *prev_key == card_key => (y - prev_y).abs() > 1.0,
            _ => false,
        };
        self.last_dict_scroll = dict_scroll_y.map(|y| (card_key.clone(), y));

        // Action buttons pinned cleanly above the bottom edge of the viewport
        ui.scope_builder(egui::UiBuilder::new().max_rect(buttons_rect), |ui| {
            ui.add_enabled_ui(!modal_open, |ui| {
                ui.horizontal(|ui| {
                    let btn_gap = 8.0;
                    ui.spacing_mut().item_spacing.x = btn_gap;
                    let in_history = history_info.is_some();
                    let cur_btn_w = buttons_h;
                    let main_w = if in_history { (card_width - cur_btn_w - btn_gap).max(160.0) } else { card_width };
                    if !revealed {
                        if ui.add_sized([main_w, buttons_h], theme::primary_button("Show answer (Space)", palette)).clicked() {
                            flip_requested = true;
                        }
                    } else {
                        let card_state = self.states.get(&word_key);
                        let good_hint = srs::preview_next_interval(card_state, &word_key, GRADE_GOOD, card_t, srs_settings);
                        let again_hint = srs::preview_next_interval(card_state, &word_key, GRADE_AGAIN, card_t, srs_settings);
                        let half = ((main_w - btn_gap) / 2.0).max(80.0);
                        let wrong_btn = egui::Button::new(format!("← Wrong ({again_hint})"))
                            .stroke(Stroke::new(1.0, palette.button_red));
                        if ui.add_sized([half, buttons_h], wrong_btn).clicked() {
                            button_grade = Some(GRADE_AGAIN);
                        }
                        let right_btn = egui::Button::new(
                            RichText::new(format!("Correct ({good_hint}) →")).color(theme::contrast_text(palette.button_green)),
                        )
                        .fill(palette.button_green)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(6));
                        if ui.add_sized([half, buttons_h], right_btn).clicked() {
                            button_grade = Some(GRADE_GOOD);
                        }
                    }
                    if in_history {
                        let cur_resp = return_to_current_button(ui, vec2(cur_btn_w, buttons_h), srs_settings.history_swipe_down, palette);
                        current_btn_rect = cur_resp.rect;
                        if cur_resp.clicked() {
                            return_to_current = true;
                        }
                    }
                });
            });
        });
        ui.advance_cursor_after_rect(area);

        if delete_clicked {
            self.pending_delete = Some((word_key.clone(), front_word.to_string()));
            self.font_popup_open = false;
            self.drag = None;
            self.kanji_popup = None;
        }
        if font_btn_clicked && !delete_clicked {
            self.font_popup_open = !self.font_popup_open;
            self.drag = None;
            self.kanji_popup = None;
        }
        #[cfg(test)]
        {
            self.last_delete_btn_rect = delete_btn_rect;
            self.last_font_btn_rect = font_btn_rect;
            self.last_sentence_rect = sentence_rect;
            self.last_current_btn_rect = current_btn_rect;
            self.last_card_rect = card_rect;
            self.last_dict_scroll_y = dict_scroll_y.unwrap_or(0.0);
        }

        if return_to_current {
            self.go_history_current();
            ctx.request_repaint();
            return None;
        }

        if flip_requested {
            self.font_popup_open = false;
            self.sentence_expanded = false;
            self.last_dict_scroll = None;
            if history_info.is_some() {
                self.history_revealed = true;
            } else {
                self.current_revealed = true;
            }
        }

        // Swipe & click gesture tracking on the card body (front or back)
        if self.kanji_popup.is_none() && self.pending_delete.is_none() && !self.font_popup_open {
            let (pressed, down, clicked, origin, pos, release_pos) = ctx.input(|i| {
                (
                    i.pointer.primary_pressed(),
                    i.pointer.primary_down(),
                    i.pointer.primary_clicked(),
                    i.pointer.press_origin(),
                    i.pointer.latest_pos(),
                    i.pointer.interact_pos().or(i.pointer.latest_pos()),
                )
            });
            if pressed && !show_settings && !delete_clicked && !font_btn_clicked {
                if let Some(orig) = origin.filter(|o| {
                    panel_swipe_rect.union(card_rect).contains(*o)
                        && !delete_btn_rect.contains(*o)
                        && !font_btn_rect.contains(*o)
                        && ctx.layer_id_at(*o) == Some(ui.layer_id())
                }) {
                    let can_prev = !self.history.is_empty() && self.history_cursor != Some(0);
                    let can_next = self.history_cursor.is_some();
                    let down_is_prev = srs_settings.history_swipe_down;
                    let down_has_target = if down_is_prev { can_prev } else { can_next };
                    let up_has_target = if down_is_prev { can_next } else { can_prev };
                    let in_scroll_zone = revealed && scroll_zone.contains(orig);
                    let started_in_card = card_rect.contains(orig);
                    let (can_swipe_down, can_swipe_up) = if in_scroll_zone {
                        (false, false)
                    } else {
                        (down_has_target, up_has_target)
                    };
                    self.drag = Some(SwipeDrag {
                        origin: orig,
                        delta: egui::Vec2::ZERO,
                        locked: None,
                        pressed_at: now_sec,
                        peeked_default: false,
                        can_swipe_down,
                        can_swipe_up,
                        in_scroll_zone,
                        started_in_card,
                    });
                    if !revealed && random_active {
                        ctx.request_repaint_after(std::time::Duration::from_secs_f64(HOLD_PEEK_SECS));
                    }
                }
            } else if down {
                if let (Some(mut drag), Some(pos)) = (self.drag, pos) {
                    drag.delta = pos - drag.origin;
                    if drag.locked.is_none() {
                        if drag.started_in_card && drag.delta.x.abs() > SWIPE_LOCK_PX && drag.delta.x.abs() > drag.delta.y.abs() * 1.3 {
                            drag.locked = Some(DragLock::Horizontal);
                        } else if drag.delta.y.abs() > 12.0 {
                            if (drag.delta.y > 0.0 && drag.can_swipe_down) || (drag.delta.y < 0.0 && drag.can_swipe_up) {
                                drag.locked = Some(DragLock::VerticalHistory);
                            } else {
                                drag.locked = Some(DragLock::Scroll);
                            }
                        }
                    }
                    self.drag = Some(drag);
                    if matches!(drag.locked, Some(DragLock::Horizontal | DragLock::VerticalHistory)) {
                        ctx.request_repaint();
                    }
                }
            } else if let Some(drag) = self.drag.take() {
                if drag.locked == Some(DragLock::Horizontal) {
                    let threshold = (card_rect.width() * 0.18).clamp(48.0, 110.0);
                    if drag.delta.x <= -threshold {
                        swipe_grade = Some(GRADE_AGAIN);
                    } else if drag.delta.x >= threshold {
                        swipe_grade = Some(GRADE_GOOD);
                    }
                } else if drag.locked == Some(DragLock::VerticalHistory) {
                    let v_threshold = (card_rect.height() * 0.12).clamp(44.0, 96.0);
                    let down_is_prev = srs_settings.history_swipe_down;
                    if drag.delta.y >= v_threshold && drag.can_swipe_down {
                        if down_is_prev {
                            self.go_history_prev();
                        } else {
                            self.go_history_next();
                        }
                        ctx.request_repaint();
                    } else if drag.delta.y <= -v_threshold && drag.can_swipe_up {
                        if down_is_prev {
                            self.go_history_next();
                        } else {
                            self.go_history_prev();
                        }
                        ctx.request_repaint();
                    }
                } else if drag.locked.is_none()
                    && revealed
                    && drag.started_in_card
                    && !show_settings
                    && !delete_clicked
                    && clicked_kanji.is_none()
                    && action.is_none()
                    && button_grade.is_none()
                {
                    let same_spot = release_pos.is_some_and(|p| p.distance(drag.origin) <= 6.0);
                    if (clicked || same_spot)
                        && release_pos.is_some_and(|p| {
                            card_rect.contains(p) && !delete_btn_rect.contains(p) && ctx.layer_id_at(p) == Some(ui.layer_id())
                        })
                    {
                        let tapped_sentence = has_sentence
                            && sentence_rect.contains(drag.origin)
                            && release_pos.is_some_and(|p| sentence_rect.contains(p));
                        if tapped_sentence {
                            self.sentence_expanded = !self.sentence_expanded;
                            ctx.request_repaint();
                        } else {
                            if history_info.is_some() {
                                self.history_revealed = false;
                            } else {
                                self.current_revealed = false;
                            }
                            self.sentence_expanded = false;
                        }
                    }
                }
            }
            if was_expanded && revealed && !modal_open && self.kanji_popup.is_none() {
                let wheel_scrolled_card = ctx.input(|i| {
                    i.smooth_scroll_delta.y.abs() > 0.5
                        && i.pointer.latest_pos().is_some_and(|p| card_rect.contains(p) && !sentence_rect.contains(p))
                });
                let drag_scrolled_card = self.drag.is_some_and(|d| d.locked == Some(DragLock::Scroll) && d.in_scroll_zone && !sentence_rect.contains(d.origin));
                if dict_offset_changed || wheel_scrolled_card || drag_scrolled_card {
                    self.sentence_expanded = false;
                    ctx.request_repaint();
                }
            }
        } else {
            self.drag = None;
            if self.kanji_popup.is_some() && !modal_open && clicked_kanji.is_none() && !delete_clicked {
                let clicked_card = ctx.input(|i| {
                    i.pointer
                        .primary_clicked()
                        .then(|| i.pointer.interact_pos())
                        .flatten()
                });
                if let Some(pos) = clicked_card {
                    if ctx.layer_id_at(pos) == Some(ui.layer_id()) {
                        self.kanji_popup = None;
                    }
                }
            }
        }

        if let Some(grade) = swipe_grade.or(button_grade) {
            action = Some(make_action(card_t, &word_key, grade, &word_ctx, &history_info));
        }

        // Font info & disable popover (opened from top-left Aa button on the front of the card)
        if self.font_popup_open && !modal_open && !revealed {
            if let Some(ref font_opt) = active_front_font {
                let screen = ctx.content_rect();
                let scrim_resp = egui::Area::new(egui::Id::unique("flashcard-font-scrim"))
                    .order(egui::Order::Middle)
                    .fixed_pos(screen.min)
                    .interactable(true)
                    .show(&ctx, |ui| ui.allocate_exact_size(screen.size(), Sense::click_and_drag()).1)
                    .inner;
                let scrim_dismissed = (scrim_resp.clicked() || scrim_resp.drag_stopped()) && !font_btn_clicked;

                let mut disable_font_id: Option<String> = None;
                let popup_anchor = pos2(font_btn_rect.left(), font_btn_rect.bottom() + 6.0);
                let popup_resp = egui::Area::new(egui::Id::unique("flashcard-font-popup"))
                    .order(egui::Order::Foreground)
                    .interactable(true)
                    .pivot(Align2::LEFT_TOP)
                    .fixed_pos(popup_anchor)
                    .constrain(true)
                    .show(&ctx, |ui| {
                        egui::Frame::popup(ui.style())
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_min_width(150.0);
                                ui.label(RichText::new(&font_opt.name).strong());
                                ui.add_space(6.0);
                                if font_opt.family.is_some() {
                                    if ui.button("Disable font").clicked() {
                                        disable_font_id = Some(font_opt.id.clone());
                                    }
                                } else {
                                    ui.label(
                                        RichText::new("UI default (always enabled)")
                                            .small()
                                            .color(palette.secondary_text),
                                    );
                                }
                            });
                    });
                let popup_rect = popup_resp.response.rect;
                if let Some(font_id) = disable_font_id {
                    self.font_popup_open = false;
                    action = Some(FlashcardAction::DisableFrontFont { font_id });
                } else if scrim_dismissed {
                    let click_in_popup = ctx
                        .input(|i| i.pointer.interact_pos().or(i.pointer.latest_pos()))
                        .is_some_and(|p| popup_rect.contains(p));
                    if !click_in_popup {
                        self.font_popup_open = false;
                    }
                }
            }
        }

        // Permanent delete confirmation modal
        if let Some((del_key, del_display)) = self.pending_delete.clone() {
            let screen = ctx.content_rect();
            egui::Area::new(egui::Id::unique("flashcard-delete-scrim"))
                .order(egui::Order::Middle)
                .fixed_pos(screen.min)
                .interactable(true)
                .show(&ctx, |ui| {
                    let (_, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                    ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(90));
                    if resp.clicked() {
                        // Keep modal explicit until user confirms or cancels
                    }
                });

            let mut open = true;
            let mut cancel = false;
            let mut confirm = false;
            let modal_w = 320.0_f32.min((screen.width() - 32.0).max(220.0));
            egui::Window::new("Delete card?")
                .id(egui::Id::unique("flashcard-delete-confirm"))
                .order(egui::Order::Foreground)
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(modal_w)
                .max_width(modal_w)
                .show(&ctx, |ui| {
                    ui.label(format!("Permanently delete 「{del_display}」 from your flashcard deck?"));
                    ui.add_space(4.0);
                    ui.label(RichText::new("This word will not appear in your flashcards again.").small().color(palette.secondary_text));
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let del_btn = egui::Button::new(RichText::new("Delete permanently").color(theme::contrast_text(palette.button_red)))
                                .fill(palette.button_red)
                                .stroke(Stroke::NONE)
                                .corner_radius(CornerRadius::same(6));
                            if ui.add(del_btn).clicked() {
                                confirm = true;
                            }
                        });
                    });
                });
            if confirm {
                self.pending_delete = None;
                action = Some(FlashcardAction::Delete { word: del_key });
            } else if cancel || !open {
                self.pending_delete = None;
            }
        }

        // Kanji popup handling (same KANJIDIC window as the reader)
        if let Some(kanji) = clicked_kanji {
            self.popups += 1;
            let width = reader::popup_width(&ctx, font_size, reader::KANJI_POPUP_WIDTH);
            let screen = ctx.content_rect();
            let (anchor, pivot) = if card_rect.right() + 8.0 + width <= screen.right() {
                (card_rect.right_top() + vec2(8.0, 0.0), Align2::LEFT_TOP)
            } else if card_rect.left() - 8.0 - width >= screen.left() {
                (card_rect.left_top() - vec2(8.0, 0.0), Align2::RIGHT_TOP)
            } else {
                (pos2(screen.center().x, card_rect.center().y), Align2::CENTER_CENTER)
            };
            self.kanji_popup = Some(reader::KanjiPopup::new(kanji, anchor, pivot, self.popups));
        }

        let mut kanji_action = None;
        if let (Some(popup), Some(lookup)) = (&self.kanji_popup, lookup) {
            let max_width = (ctx.content_rect().width() - 24.0).max(200.0);
            let max_height = ctx.content_rect().height() * 0.7;
            let mut open = true;
            egui::Window::new("Kanji")
                .id(egui::Id::unique(("flashcard-kanji", popup.id)))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .pivot(popup.pivot)
                .default_pos(popup.anchor)
                .default_width(reader::popup_width(&ctx, font_size, reader::KANJI_POPUP_WIDTH))
                .max_width(max_width)
                .show(&ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt(("flashcard-kanji-scroll", popup.id, popup.kanji))
                        .max_height(max_height)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            kanji_action = reader::kanji_ui(ui, popup.kanji, popup.previous(), &lookup.kanji, body, palette);
                        });
                });
            if !open {
                self.kanji_popup = None;
            }
        }
        if let (Some(popup), Some(act)) = (&mut self.kanji_popup, kanji_action) {
            match act {
                reader::KanjiAction::Open(c) => popup.push(c),
                reader::KanjiAction::Back => popup.back(),
            }
        }

        action
    }

    fn empty_state_ui(&mut self, ui: &mut Ui, books: &[Book], dictionary_ready: bool, palette: Palette) {
        ui.vertical_centered(|ui| {
            ui.add_space(48.0);
            if !dictionary_ready {
                ui.spinner();
                ui.add_space(8.0);
                ui.label(RichText::new("Loading dictionary…").color(palette.secondary_text));
                return;
            }
            if books.is_empty() {
                ui.label(RichText::new("No books open").heading());
                ui.label(RichText::new("Open an EPUB or PDF book first to study its vocabulary.").color(palette.secondary_text));
                return;
            }
            ui.label(RichText::new("All caught up for today!").heading());
            ui.add_space(6.0);
            ui.label(
                RichText::new("No due reviews or new words left under today's pacing limit.")
                    .color(palette.secondary_text),
            );
            ui.add_space(12.0);
            if ui.add(theme::primary_button("Study 5 more new words", palette)).clicked() {
                self.extra_new_today += 5;
                self.current = None;
            }
        });
    }
}

/// Central scrollable region on the back of a flashcard, leaving borders/margins for vertical history swipes.
fn back_scroll_zone(card_rect: Rect) -> Rect {
    let edge_x = (card_rect.width() * 0.14).clamp(36.0, 64.0);
    let edge_y = (card_rect.height() * 0.09).clamp(44.0, 60.0);
    Rect::from_min_max(
        pos2(
            (card_rect.left() + edge_x).min(card_rect.center().x),
            (card_rect.top() + edge_y).min(card_rect.center().y),
        ),
        pos2(
            (card_rect.right() - edge_x).max(card_rect.center().x),
            (card_rect.bottom() - edge_y).max(card_rect.center().y),
        ),
    )
}

fn is_word_learned(states: &HashMap<String, CardState>, word: &str) -> bool {
    states.get(word).is_some_and(|s| s.ever_correct)
}

/// Compact jump-to-current button shown to the right of the bottom actions when browsing history.
fn return_to_current_button(ui: &mut Ui, size: egui::Vec2, point_down: bool, palette: Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered() || resp.is_pointer_button_down_on();
        let fill = if hovered {
            ui.visuals().widgets.hovered.bg_fill
        } else {
            ui.visuals().widgets.inactive.bg_fill
        };
        let stroke = if hovered {
            Stroke::new(1.0, palette.accent)
        } else {
            Stroke::new(1.0, palette.separator)
        };
        let painter = ui.painter();
        painter.rect(rect, CornerRadius::same(6), fill, stroke, egui::StrokeKind::Inside);
        let color = if hovered { palette.accent } else { ui.visuals().text_color() };
        let icon_stroke = Stroke::new(1.75, color);
        let cx = rect.center().x;
        let cy = rect.center().y;
        if point_down {
            painter.line_segment([pos2(cx - 6.0, cy + 6.5), pos2(cx + 6.0, cy + 6.5)], icon_stroke);
            painter.line_segment([pos2(cx, cy - 7.0), pos2(cx, cy + 2.5)], icon_stroke);
            painter.line_segment([pos2(cx - 4.5, cy - 2.0), pos2(cx, cy + 2.5)], icon_stroke);
            painter.line_segment([pos2(cx + 4.5, cy - 2.0), pos2(cx, cy + 2.5)], icon_stroke);
        } else {
            painter.line_segment([pos2(cx - 6.0, cy - 6.5), pos2(cx + 6.0, cy - 6.5)], icon_stroke);
            painter.line_segment([pos2(cx, cy - 2.5), pos2(cx, cy + 7.0)], icon_stroke);
            painter.line_segment([pos2(cx - 4.5, cy + 2.0), pos2(cx, cy - 2.5)], icon_stroke);
            painter.line_segment([pos2(cx + 4.5, cy + 2.0), pos2(cx, cy - 2.5)], icon_stroke);
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Return to current card")
}

/// Minimalist light-grey trashbin icon button for permanently deleting a card.
fn delete_card_button(ui: &mut Ui, palette: Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered() || resp.is_pointer_button_down_on();
        let color = if hovered {
            palette.button_red
        } else {
            palette.secondary_text.gamma_multiply(0.50)
        };
        let stroke = Stroke::new(1.25, color);
        let cx = rect.center().x;
        let cy = rect.center().y;
        let painter = ui.painter();
        // Lid handle & lid bar
        painter.line_segment([pos2(cx - 2.0, cy - 6.5), pos2(cx + 2.0, cy - 6.5)], stroke);
        painter.line_segment([pos2(cx - 5.5, cy - 4.5), pos2(cx + 5.5, cy - 4.5)], stroke);
        // Tapered bin body
        painter.add(egui::Shape::closed_line(
            vec![
                pos2(cx - 4.2, cy - 4.5),
                pos2(cx + 4.2, cy - 4.5),
                pos2(cx + 3.4, cy + 6.5),
                pos2(cx - 3.4, cy + 6.5),
            ],
            stroke,
        ));
        // Inner vertical ribs
        painter.line_segment([pos2(cx - 1.3, cy - 2.0), pos2(cx - 1.1, cy + 4.2)], Stroke::new(1.0, color));
        painter.line_segment([pos2(cx + 1.3, cy - 2.0), pos2(cx + 1.1, cy + 4.2)], Stroke::new(1.0, color));
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Delete card permanently")
}

/// Minimalist light-grey `Aa` button at the top left of a card to inspect or disable its font.
fn font_info_button(ui: &mut Ui, active: bool, palette: Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = active || resp.hovered() || resp.is_pointer_button_down_on();
        let color = if hovered {
            palette.accent
        } else {
            palette.secondary_text.gamma_multiply(0.50)
        };
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, "Aa", FontId::proportional(13.5), color);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Font info")
}

fn make_action(t: u64, word: &str, grade: u8, ctx: &WordContext, history_info: &Option<(usize, HistoryEntry)>) -> FlashcardAction {
    match history_info {
        Some((history_index, entry)) => FlashcardAction::Overwrite {
            t: entry.t,
            word: entry.word.clone(),
            grade,
            history_index: *history_index,
        },
        None => FlashcardAction::GradeNew {
            t,
            word: word.to_string(),
            grade,
            book_hash: ctx.book_hash.clone(),
            chapter: Some(ctx.chapter),
        },
    }
}

fn append_highlighted_sentence(
    job: &mut egui::text::LayoutJob,
    text: &str,
    highlight: &Range<usize>,
    font: &FontId,
    text_color: Color32,
    palette: Palette,
) {
    let hl_start = highlight.start.min(text.len());
    let hl_end = highlight.end.clamp(hl_start, text.len());
    if hl_start < hl_end && text.is_char_boundary(hl_start) && text.is_char_boundary(hl_end) {
        if hl_start > 0 {
            job.append(&text[..hl_start], 0.0, egui::TextFormat { font_id: font.clone(), color: text_color, ..Default::default() });
        }
        job.append(
            &text[hl_start..hl_end],
            0.0,
            egui::TextFormat {
                font_id: font.clone(),
                color: palette.link,
                background: palette.link.gamma_multiply(0.14),
                ..Default::default()
            },
        );
        if hl_end < text.len() {
            job.append(&text[hl_end..], 0.0, egui::TextFormat { font_id: font.clone(), color: text_color, ..Default::default() });
        }
    } else {
        job.append(text, 0.0, egui::TextFormat { font_id: font.clone(), color: text_color, ..Default::default() });
    }
}

fn sentence_job(ui: &Ui, sentence: &str, highlight: &Range<usize>, size: f32, max_width: f32, text_family: egui::FontFamily, palette: Palette) -> egui::text::LayoutJob {
    let text_color = ui.visuals().text_color();
    let mut job = egui::text::LayoutJob::default();
    let font = FontId::new(size, text_family);
    append_highlighted_sentence(&mut job, sentence, highlight, &font, text_color, palette);
    job.wrap.max_width = max_width;
    job
}

fn collapsed_sentence_galley(
    ui: &Ui,
    sentence: &str,
    highlight: &Range<usize>,
    size: f32,
    max_width: f32,
    text_family: egui::FontFamily,
    palette: Palette,
) -> std::sync::Arc<egui::Galley> {
    let hl_start = sentence.floor_char_boundary(highlight.start.min(sentence.len()));
    let hl_end = sentence.ceil_char_boundary(highlight.end.clamp(hl_start, sentence.len())).max(hl_start);
    let full_job = sentence_job(ui, sentence, &(hl_start..hl_end), size, max_width, text_family.clone(), palette);
    let full_galley = ui.painter().layout_job(full_job);
    if full_galley.rows.len() <= 1 {
        return full_galley;
    }

    let mut row_ranges: Vec<Range<usize>> = Vec::with_capacity(full_galley.rows.len());
    let mut byte_idx = 0usize;
    for placed in &full_galley.rows {
        let mut row_start = None;
        for glyph in &placed.row.glyphs {
            while let Some(c) = sentence[byte_idx..].chars().next() {
                if c != glyph.chr && matches!(c, ' ' | '\n' | '\r') {
                    byte_idx += c.len_utf8();
                } else {
                    break;
                }
            }
            if row_start.is_none() {
                row_start = Some(byte_idx);
            }
            if let Some(c) = sentence[byte_idx..].chars().next() {
                byte_idx += c.len_utf8();
            }
        }
        let start = row_start.unwrap_or(byte_idx);
        row_ranges.push(start..byte_idx);
    }

    let row_idx = row_ranges
        .iter()
        .position(|r| r.start <= hl_start && hl_start < r.end)
        .or_else(|| row_ranges.iter().rposition(|r| r.start <= hl_start))
        .unwrap_or(0);
    let mut slice_start = row_ranges.get(row_idx).map_or(0, |r| r.start).min(hl_start);

    let text_color = ui.visuals().text_color();
    let font = FontId::new(size, text_family);
    let ellipsis_w = ui.painter().layout_no_wrap("…".to_string(), font.clone(), palette.secondary_text).size().x;
    let trailing_w = if hl_end < sentence.len() { ellipsis_w } else { 0.0 };
    while slice_start < hl_start {
        let lead_w = if slice_start > 0 { ellipsis_w } else { 0.0 };
        let prefix_w = ui.painter().layout_no_wrap(sentence[slice_start..hl_end].to_string(), font.clone(), text_color).size().x;
        if lead_w + prefix_w + trailing_w <= max_width {
            break;
        }
        let Some(c) = sentence[slice_start..].chars().next() else {
            break;
        };
        slice_start += c.len_utf8();
    }

    let mut job = egui::text::LayoutJob::default();
    if slice_start > 0 {
        job.append("…", 0.0, egui::TextFormat { font_id: font.clone(), color: palette.secondary_text, ..Default::default() });
    }
    let rel_hl = (hl_start - slice_start)..(hl_end - slice_start);
    append_highlighted_sentence(&mut job, &sentence[slice_start..], &rel_hl, &font, text_color, palette);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width);
    ui.painter().layout_job(job)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::{PendingBook, SavedBook, Settings};
    use jpfe::models::Chapter;

    fn tokenizer() -> JapaneseTokenizer {
        JapaneseTokenizer::new(None, true).unwrap()
    }

    fn make_book(chapters: &[(&str, &str)], learned: Option<usize>) -> Book {
        let mut tok = tokenizer();
        let chs: Vec<Chapter> = chapters
            .iter()
            .enumerate()
            .map(|(i, (title, text))| Chapter { index: i, title: (*title).into(), text: (*text).into() })
            .collect();
        let saved = SavedBook { id: 0, name: "Test".into(), file_name: "test.epub".into(), learned, hash: Some("h0".into()), modified: 1 };
        let mut pending = PendingBook::parse_chapters_for_test(saved, chs);
        while !pending.step(&mut tok, false, web_time::Instant::now() + web_time::Duration::from_secs(10)).unwrap() {}
        pending.finish(&Settings { target_percentage: 100.0, min_book_count: 1, min_chapters: 1, ..Settings::default() }, None)
    }

    #[test]
    fn chapter_words_are_ordered_by_first_appearance_not_frequency() {
        // "犬" appears once at the start; "猫" appears 4 times later.
        let mut tok = tokenizer();
        let book = make_book(&[("第1話", "犬が走る。猫は寝る。猫は食べる。猫は歩く。猫は見る。")], None);
        // Book frequency order puts 猫 before 犬:
        assert!(book.words[0].iter().position(|w| w == "猫") < book.words[0].iter().position(|w| w == "犬"));
        // Flashcards order puts 犬 before 猫:
        let mut cache = ChapterCache::default();
        let ordered = cache.chapter_words(&book, 0, &mut tok, 1);
        let keys: Vec<&str> = ordered.iter().map(|c| c.key.as_str()).collect();
        let dog_pos = keys.iter().position(|&k| k == "犬").unwrap();
        let cat_pos = keys.iter().position(|&k| k == "猫").unwrap();
        assert!(dog_pos < cat_pos, "expected 犬 before 猫 in first-appearance order: {keys:?}");
        // Verify first sentence is extracted for 犬
        assert_eq!(ordered[dog_pos].sentence, "犬が走る。");
    }

    #[test]
    fn starts_from_chapter_after_learned_up_to() {
        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let book = make_book(
            &[
                ("第0話", "犬がいる。"),
                ("第1話", "猫がいる。"),
                ("第2話", "鳥がいる。"),
            ],
            Some(1),
        );
        let mut fc = Flashcards::new(book.id);
        let settings = SrsSettings::default();
        let now_ms = 1_800_000_000_000;
        let next = fc.pick_next_card(&[book], 1, Some(&mut tok), Some(&lookup), &settings, now_ms).unwrap();
        assert_eq!(next.word, "鳥");
        assert_eq!(next.kind, CardOrigin::New { chapter: 2 });
    }

    #[test]
    fn history_navigation_and_overwrite_recomputes_state() {
        let mut log = vec![
            ReviewEvent { t: 1_800_000_000_000, w: "猫".into(), g: GRADE_AGAIN, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: 1_800_000_010_000, w: "犬".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
        ];
        let settings = SrsSettings::default();
        let mut fc = Flashcards::new(0);
        fc.sync_events(&log, 1, &settings);
        assert!(fc.states["猫"].relearning);
        assert_eq!(fc.history.len(), 2);

        // Step back to "猫" (index 0) and overwrite Again -> Good
        assert!(srs::overwrite_review(&mut log, 1_800_000_000_000, "猫", GRADE_GOOD, 1_800_000_050_000));
        fc.on_overwritten(0, GRADE_GOOD);
        fc.sync_events(&log, 2, &settings);
        assert!(!fc.states["猫"].relearning);
        assert_eq!(fc.history[0].grade, GRADE_GOOD);
        assert_eq!(fc.history_cursor, Some(1));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn clicking_back_of_card_flips_to_front_and_front_click_flips_back() {
        use egui::{Event, Modifiers, PointerButton, RawInput};

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let book = make_book(&[("第1話", "犬が走る。")], None);
        let books = [book];
        let mut fc = Flashcards::new(books[0].id);
        let settings = SrsSettings::default();
        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        let mut run = |time: f64, events: Vec<Event>| -> bool {
            let input = RawInput {
                time: Some(time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 700.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    fc.ui(ui, &books, 1, Some(&mut tok), Some(&lookup), &settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, &FlashcardFontConfig::default(), palette, false);
                });
            });
            output.textures_delta.clear();
            fc.current_revealed
        };

        // Initial render on front, then hover mid before clicking
        assert!(!run(1.0, vec![]));
        let mid = pos2(200.0, 300.0);
        assert!(!run(1.05, vec![Event::PointerMoved(mid)]));

        // Click on the middle of the front card -> flips to back
        run(1.1, vec![
            Event::PointerButton { pos: mid, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
        ]);
        assert!(run(1.2, vec![
            Event::PointerButton { pos: mid, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
        ]));

        // Hover and click on a non-clickable spot on the back card -> flips back to front
        let back_spot = pos2(200.0, 420.0);
        assert!(run(1.25, vec![Event::PointerMoved(back_spot)]));
        run(1.3, vec![
            Event::PointerButton { pos: back_spot, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
        ]);
        assert!(!run(1.4, vec![
            Event::PointerButton { pos: back_spot, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
        ]));
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn collect_text_positions(shape: &egui::epaint::Shape, out: &mut Vec<(String, f32)>) {
        match shape {
            egui::epaint::Shape::Text(text) => out.push((text.galley.text().to_string(), text.pos.y)),
            egui::epaint::Shape::Vec(shapes) => {
                for s in shapes {
                    collect_text_positions(s, out);
                }
            }
            _ => {}
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn card_back_keeps_dictionary_order_and_puts_conjugation_and_usage_below_sentence() {
        use egui::{Event, Modifiers, PointerButton, RawInput};

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let book = make_book(&[("第1話", "犬が走った。大丈夫負けない。")], None);
        let books = [book];
        let settings = SrsSettings::default();
        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        let mut t = 1.0_f64;
        let mut render_back = |target_key: &str| -> (Vec<(String, f32)>, Vec<(String, f32)>) {
            let mut fc = Flashcards::new(books[0].id);
            let word_ctx = fc.cache.find_word(&books[0], 0, target_key, &mut tok, 1).unwrap();
            fc.current = Some(ActiveCard {
                word: target_key.to_string(),
                kind: CardOrigin::New { chapter: 0 },
                context: Some(word_ctx),
                shown_ms: now_ms,
            });
            fc.current_revealed = true;
            let mut run_frame = |fc: &mut Flashcards, events: Vec<Event>| -> Vec<(String, f32)> {
                t += 0.05;
                let input = RawInput {
                    time: Some(t),
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(420.0, 760.0))),
                    events,
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        fc.ui(ui, &books, 1, Some(&mut tok), Some(&lookup), &settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, &FlashcardFontConfig::default(), palette, false);
                    });
                });
                output.textures_delta.clear();
                let mut items = Vec::new();
                for clipped in &output.shapes {
                    collect_text_positions(&clipped.shape, &mut items);
                }
                items
            };

            let collapsed_items = run_frame(&mut fc, vec![]);
            let sent_pos = fc.last_sentence_rect.center();
            run_frame(&mut fc, vec![Event::PointerMoved(sent_pos)]);
            run_frame(&mut fc, vec![Event::PointerButton { pos: sent_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
            run_frame(&mut fc, vec![Event::PointerButton { pos: sent_pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
            let expanded_items = run_frame(&mut fc, vec![]);
            assert!(fc.sentence_expanded);
            (collapsed_items, expanded_items)
        };

        // 1. Conjugated verb "走る" in "犬が走った。" -> collapsed hides metadata; expanded puts conjugation & "as used here" below sentence
        let (run_collapsed, run_items) = render_back("走る");
        assert!(run_collapsed.iter().any(|(t, _)| t.contains("走った")));
        assert!(!run_collapsed.iter().any(|(t, _)| t.contains("past (た)")));
        assert!(!run_collapsed.iter().any(|(t, _)| t.contains("as used here:")));
        let sent_y = run_items.iter().find(|(t, _)| t.contains("走った")).map(|(_, y)| *y).unwrap();
        let form_y = run_items.iter().find(|(t, _)| t.contains("past (た)")).map(|(_, y)| *y).unwrap();
        let used_y = run_items.iter().find(|(t, _)| t.contains("as used here:")).map(|(_, y)| *y).unwrap();
        assert!(form_y > sent_y, "conjugation must appear below example sentence: {run_items:?}");
        assert!(used_y > sent_y, "'as used here' must appear below example sentence: {run_items:?}");
        assert_eq!(run_items.iter().filter(|(t, _)| t.contains("as used here:")).count(), 1);
        assert_eq!(run_items.iter().filter(|(t, _)| t.contains("past (た)")).count(), 1);

        // 2. "大丈夫" in "大丈夫負けない。" -> dictionary senses stay 1. then 2., and "as used here: adverb (sense 2)" sits below sentence
        let (dj_collapsed, dj_items) = render_back("大丈夫");
        assert!(!dj_collapsed.iter().any(|(t, _)| t.contains("as used here:")));
        let head_y = dj_items.iter().find(|(t, _)| t == "大").map(|(_, y)| *y).unwrap();
        let read_y = dj_items.iter().find(|(t, _)| t.contains("だいじょうぶ")).map(|(_, y)| *y).unwrap();
        assert!(read_y > head_y, "pronunciation must start on a new line: {dj_items:?}");
        let s1_y = dj_items.iter().find(|(t, _)| t.starts_with("1. ")).map(|(_, y)| *y).unwrap();
        let s2_y = dj_items.iter().find(|(t, _)| t.starts_with("2. ")).map(|(_, y)| *y).unwrap();
        assert!(s1_y < s2_y, "SRS dictionary must keep sense 1. before 2.: {dj_items:?}");
        let dj_sent_y = dj_items.iter().find(|(t, _)| t.contains("負けない")).map(|(_, y)| *y).unwrap();
        let dj_used_y = dj_items
            .iter()
            .find(|(t, _)| t.contains("as used here: adverb (sense 2)"))
            .map(|(_, y)| *y)
            .unwrap();
        assert!(dj_used_y > dj_sent_y, "'as used here' must appear below example sentence: {dj_items:?}");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn example_sentence_collapses_to_target_line_and_toggles_on_click_or_card_scroll() {
        use egui::{Event, Modifiers, PointerButton, RawInput};

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let long_sentence = "朝早く起きて冷たい水で顔を洗い、静かな道をしばらく歩いたあとで、公園のベンチに座った猫が静かに昼寝を始めたのを見つめていた。";
        let book = make_book(&[("第1話：長い朝", long_sentence)], None);
        let books = [book];
        let settings = SrsSettings::default();
        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        let mut fc = Flashcards::new(books[0].id);
        let word_ctx = fc.cache.find_word(&books[0], 0, "猫", &mut tok, 1).unwrap();
        fc.current = Some(ActiveCard {
            word: "猫".into(),
            kind: CardOrigin::New { chapter: 0 },
            context: Some(word_ctx),
            shown_ms: now_ms,
        });
        fc.current_revealed = true;

        fn collect_rendered_lines(shape: &egui::epaint::Shape, out: &mut Vec<(String, usize)>) {
            match shape {
                egui::epaint::Shape::Text(text) => {
                    let rendered: String = text
                        .galley
                        .rows
                        .iter()
                        .map(|r| r.row.glyphs.iter().map(|g| g.chr).collect::<String>())
                        .collect::<Vec<_>>()
                        .join("\n");
                    out.push((rendered, text.galley.rows.len()));
                }
                egui::epaint::Shape::Vec(shapes) => {
                    for s in shapes {
                        collect_rendered_lines(s, out);
                    }
                }
                _ => {}
            }
        }

        let mut t = 1.0_f64;
        let mut run = |fc: &mut Flashcards, events: Vec<Event>| -> Vec<(String, usize)> {
            t += 0.05;
            let input = RawInput {
                time: Some(t),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(360.0, 680.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    fc.ui(ui, &books, 1, Some(&mut tok), Some(&lookup), &settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, &FlashcardFontConfig::default(), palette, false);
                });
            });
            output.textures_delta.clear();
            let mut items = Vec::new();
            for clipped in &output.shapes {
                collect_rendered_lines(&clipped.shape, &mut items);
            }
            items
        };

        let click = |fc: &mut Flashcards, run: &mut dyn FnMut(&mut Flashcards, Vec<Event>) -> Vec<(String, usize)>, pos: Pos2| {
            run(fc, vec![Event::PointerMoved(pos)]);
            run(fc, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
            run(fc, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        };

        // 1. Collapsed by default: strictly 1 visual line containing the target word ("猫"), omitting start/end lines & metadata
        let collapsed_texts = run(&mut fc, vec![]);
        assert!(!fc.sentence_expanded);
        assert!(fc.last_sentence_rect.height() < 60.0, "collapsed box too tall: {}", fc.last_sentence_rect.height());
        let (line_text, row_count) = collapsed_texts
            .iter()
            .find(|(s, _)| s.contains('猫') && s.contains('…'))
            .expect("expected truncated single line containing 猫");
        assert_eq!(*row_count, 1, "collapsed sentence must render on a single row: {line_text}");
        assert!(!line_text.contains("朝早く"), "collapsed line should start at the line containing 猫, got: {line_text}");
        assert!(!line_text.contains("見つめて"), "collapsed line should omit trailing lines, got: {line_text}");
        assert_eq!(collapsed_texts.iter().filter(|(s, _)| s.contains("第1話：長い朝")).count(), 1);
        assert!(!collapsed_texts.iter().any(|(s, _)| s.contains("as used here:")));

        let collapsed_h = fc.last_sentence_rect.height();

        // 2. Clicking sentence area expands it without flipping the card
        let pos = fc.last_sentence_rect.center();
        click(&mut fc, &mut run, pos);
        let expanded_texts = run(&mut fc, vec![]);
        assert!(fc.current_revealed);
        assert!(fc.sentence_expanded);
        assert!(fc.last_sentence_rect.height() > collapsed_h + 20.0);
        assert!(expanded_texts.iter().any(|(s, _)| s.contains("朝早く")));
        assert_eq!(expanded_texts.iter().filter(|(s, _)| s.contains("第1話：長い朝")).count(), 2);
        assert!(expanded_texts.iter().any(|(s, _)| s.contains("as used here:")));

        // 3. Clicking sentence area again collapses it without flipping the card
        let pos = fc.last_sentence_rect.center();
        click(&mut fc, &mut run, pos);
        run(&mut fc, vec![]);
        assert!(fc.current_revealed);
        assert!(!fc.sentence_expanded);

        // 4. Expand again, then mouse-wheel scroll in card dictionary area (outside sentence_rect) -> collapses
        let pos = fc.last_sentence_rect.center();
        click(&mut fc, &mut run, pos);
        run(&mut fc, vec![]);
        assert!(fc.sentence_expanded);
        let dict_pos = pos2(180.0, 250.0);
        assert!(!fc.last_sentence_rect.contains(dict_pos));
        run(&mut fc, vec![
            Event::PointerMoved(dict_pos),
            Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -40.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: Modifiers::NONE },
        ]);
        run(&mut fc, vec![]);
        assert!(fc.current_revealed);
        assert!(!fc.sentence_expanded);

        // 5. Expand again, then vertical touch/pointer drag in dictionary area (> 12px) -> collapses and stays revealed after release
        let pos = fc.last_sentence_rect.center();
        click(&mut fc, &mut run, pos);
        run(&mut fc, vec![]);
        assert!(fc.sentence_expanded);
        run(&mut fc, vec![Event::PointerMoved(dict_pos)]);
        run(&mut fc, vec![Event::PointerButton { pos: dict_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        run(&mut fc, vec![Event::PointerMoved(dict_pos - vec2(0.0, 30.0))]);
        run(&mut fc, vec![]);
        assert!(!fc.sentence_expanded);
        run(&mut fc, vec![Event::PointerButton { pos: dict_pos - vec2(0.0, 30.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        assert!(fc.current_revealed);
        assert!(!fc.sentence_expanded);

        // 6. Expand again, then scroll inside sentence_rect -> remains expanded
        let pos = fc.last_sentence_rect.center();
        click(&mut fc, &mut run, pos);
        run(&mut fc, vec![]);
        assert!(fc.sentence_expanded);
        let sent_pos = fc.last_sentence_rect.center();
        run(&mut fc, vec![
            Event::PointerMoved(sent_pos),
            Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -24.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: Modifiers::NONE },
        ]);
        run(&mut fc, vec![]);
        assert!(fc.sentence_expanded);

        // 7. Tap outside sentence_rect on the back -> flips to front and resets sentence_expanded
        click(&mut fc, &mut run, dict_pos);
        assert!(!fc.current_revealed);
        assert!(!fc.sentence_expanded);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn find_text_rect(shape: &egui::epaint::Shape, needle: &str) -> Option<Rect> {
        match shape {
            egui::epaint::Shape::Text(text) if text.galley.text().contains(needle) => {
                Some(Rect::from_min_size(text.pos, text.galley.size()))
            }
            egui::epaint::Shape::Vec(shapes) => shapes.iter().find_map(|s| find_text_rect(s, needle)),
            _ => None,
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn delete_button_opens_confirmation_and_permanently_deletes_card() {
        use egui::{Event, Modifiers, PointerButton, RawInput};

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let book = make_book(&[("第1話", "ズビャグォンが走る。犬が歩く。")], None);
        let books = [book];
        let settings = SrsSettings::default();
        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        // 1. Undefined word is never introduced as a new card
        let mut fc = Flashcards::new(books[0].id);
        let picked = fc.pick_next_card(&books, 1, Some(&mut tok), Some(&lookup), &settings, now_ms).unwrap();
        assert_eq!(picked.word, "走る");

        // 2. Legacy undefined word in user's review log can be permanently deleted via the top-right trashbin
        let mut log = vec![
            ReviewEvent { t: now_ms - 1000, w: "ズビャグォン".into(), g: GRADE_AGAIN, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
        ];
        fc.sync_events(&log, 1, &settings);

        let mut run = |fc: &mut Flashcards, time: f64, events: Vec<Event>| -> (Option<FlashcardAction>, Vec<egui::epaint::ClippedShape>) {
            let input = RawInput {
                time: Some(time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 700.0))),
                events,
                ..Default::default()
            };
            let mut act = None;
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    act = fc.ui(ui, &books, 1, Some(&mut tok), Some(&lookup), &settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, &FlashcardFontConfig::default(), palette, false);
                });
            });
            output.textures_delta.clear();
            (act, output.shapes)
        };

        // Render initial front card ("ズビャグォン" is due/relearning)
        run(&mut fc, 1.0, vec![]);
        assert_eq!(fc.current.as_ref().map(|c| c.word.as_str()), Some("ズビャグォン"));
        assert!(!fc.current_revealed);

        // Click the top-right trashbin inside the card
        let trash_pos = fc.last_delete_btn_rect.center();
        run(&mut fc, 1.05, vec![Event::PointerMoved(trash_pos)]);
        run(&mut fc, 1.1, vec![Event::PointerButton { pos: trash_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        run(&mut fc, 1.2, vec![Event::PointerButton { pos: trash_pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        assert!(fc.pending_delete.is_some(), "clicking top-right trashbin must open confirmation");
        assert!(!fc.current_revealed, "clicking trashbin must not flip the card");
        let (_, shapes) = run(&mut fc, 1.22, vec![]);

        // Cancel keeps the card
        let cancel_rect = shapes.iter().find_map(|s| find_text_rect(&s.shape, "Cancel")).unwrap();
        let cancel_pos = cancel_rect.center();
        run(&mut fc, 1.25, vec![Event::PointerMoved(cancel_pos)]);
        run(&mut fc, 1.3, vec![Event::PointerButton { pos: cancel_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        let (act, _) = run(&mut fc, 1.4, vec![Event::PointerButton { pos: cancel_pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        assert!(act.is_none());
        assert!(fc.pending_delete.is_none());
        assert_eq!(fc.current.as_ref().map(|c| c.word.as_str()), Some("ズビャグォン"));

        // Re-open trashbin and click "Delete permanently"
        run(&mut fc, 1.45, vec![Event::PointerMoved(trash_pos)]);
        run(&mut fc, 1.5, vec![Event::PointerButton { pos: trash_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        run(&mut fc, 1.6, vec![Event::PointerButton { pos: trash_pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        let (_, shapes) = run(&mut fc, 1.62, vec![]);
        let confirm_rect = shapes.iter().find_map(|s| find_text_rect(&s.shape, "Delete permanently")).unwrap();
        let confirm_pos = confirm_rect.center();
        run(&mut fc, 1.65, vec![Event::PointerMoved(confirm_pos)]);
        run(&mut fc, 1.7, vec![Event::PointerButton { pos: confirm_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        let (act, _) = run(&mut fc, 1.8, vec![Event::PointerButton { pos: confirm_pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        assert_eq!(act, Some(FlashcardAction::Delete { word: "ズビャグォン".into() }));

        // Applying tombstone removes it from states, history, and future pick_next_card calls
        log.push(ReviewEvent { t: now_ms, w: "ズビャグォン".into(), g: srs::GRADE_DELETED, m: None, b: None, c: None, s: None, d: None });
        fc.on_deleted("ズビャグォン");
        fc.sync_events(&log, 2, &settings);
        assert!(!fc.states.contains_key("ズビャグォン"));
        assert!(!fc.history.iter().any(|h| h.word == "ズビャグォン"));
        let next = fc.pick_next_card(&books, 1, Some(&mut tok), Some(&lookup), &settings, now_ms).unwrap();
        assert_ne!(next.word, "ズビャグォン");
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn find_text_font_family(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Option<egui::FontFamily> {
        fn walk(shape: &egui::epaint::Shape, needle: &str) -> Option<egui::FontFamily> {
            match shape {
                egui::epaint::Shape::Text(text) if text.galley.text() == needle => {
                    text.galley.job.sections.first().map(|s| s.format.font_id.family.clone())
                }
                egui::epaint::Shape::Vec(shapes) => shapes.iter().find_map(|s| walk(s, needle)),
                _ => None,
            }
        }
        shapes.iter().find_map(|s| walk(&s.shape, needle))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn random_font_front_hold_peeks_default_font_without_showing_name_or_flipping() {
        use crate::fonts::FrontFontOption;
        use egui::{Event, Modifiers, PointerButton, RawInput};

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let book = make_book(&[("第1話", "犬が走る。")], None);
        let books = [book];
        let mut fc = Flashcards::new(books[0].id);
        let settings = SrsSettings::default();
        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        let custom_family = crate::fonts::named_family("yuji-boku");
        let font_cfg = FlashcardFontConfig {
            default_name: "Default (System)".into(),
            random_pool: vec![FrontFontOption {
                id: "yuji-boku".into(),
                name: "Yuji Boku".into(),
                family: Some(custom_family.clone()),
            }],
            ..Default::default()
        };

        let mut run = |time: f64, events: Vec<Event>| -> (bool, Vec<egui::epaint::ClippedShape>) {
            let input = RawInput {
                time: Some(time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 700.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    fc.ui(ui, &books, 1, Some(&mut tok), Some(&lookup), &settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, &font_cfg, palette, false);
                });
            });
            output.textures_delta.clear();
            (fc.current_revealed, output.shapes)
        };

        // Initial front renders in the rolled random font without showing the font name
        let (revealed, shapes) = run(1.0, vec![]);
        assert!(!revealed);
        assert_eq!(find_text_font_family(&shapes, "犬"), Some(custom_family.clone()));
        assert!(!shapes.iter().any(|s| find_text_rect(&s.shape, "Yuji Boku").is_some()));

        let mid = pos2(200.0, 300.0);
        run(1.05, vec![Event::PointerMoved(mid)]);
        run(1.1, vec![Event::PointerButton { pos: mid, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);

        // Holding >= HOLD_PEEK_SECS switches to the default Proportional font without displaying the font name text
        let (revealed, held_shapes) = run(1.35, vec![]);
        assert_eq!(find_text_font_family(&held_shapes, "犬"), Some(egui::FontFamily::Proportional));
        assert!(!held_shapes.iter().any(|s| find_text_rect(&s.shape, "Yuji Boku").is_some()));
        assert!(!revealed);

        // Releasing after hold returns to the random font without flipping the card
        let (revealed, released_shapes) = run(1.4, vec![
            Event::PointerButton { pos: mid, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
        ]);
        assert!(!revealed, "releasing after hold peek must not flip the card");
        assert_eq!(find_text_font_family(&released_shapes, "犬"), Some(custom_family));
        assert!(!released_shapes.iter().any(|s| find_text_rect(&s.shape, "Yuji Boku").is_some()));

        // A quick tap (< HOLD_PEEK_SECS) still flips the card
        run(2.0, vec![Event::PointerButton { pos: mid, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        let (revealed, _) = run(2.05, vec![Event::PointerButton { pos: mid, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        assert!(revealed, "quick tap should still flip the card");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn font_logo_popover_shows_name_closes_outside_and_disables_font() {
        use crate::fonts::FrontFontOption;
        use egui::{Event, Key, Modifiers, PointerButton, RawInput};

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let book = make_book(&[("第1話", "犬が走る。")], None);
        let books = [book];
        let mut fc = Flashcards::new(books[0].id);
        let settings = SrsSettings::default();
        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        let mut run = |fc: &mut Flashcards, cfg: &FlashcardFontConfig, time: f64, events: Vec<Event>| -> (Option<FlashcardAction>, Vec<egui::epaint::ClippedShape>) {
            let input = RawInput {
                time: Some(time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 700.0))),
                events,
                ..Default::default()
            };
            let mut act = None;
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    act = fc.ui(ui, &books, 1, Some(&mut tok), Some(&lookup), &settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, cfg, palette, false);
                });
            });
            output.textures_delta.clear();
            (act, output.shapes)
        };

        macro_rules! click {
            ($fc:expr, $cfg:expr, $t:expr, $pos:expr) => {{
                let pos = $pos;
                run($fc, $cfg, $t, vec![Event::PointerMoved(pos)]);
                $t += 0.05;
                run($fc, $cfg, $t, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
                $t += 0.05;
                let res = run($fc, $cfg, $t, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
                $t += 0.05;
                let _ = $t;
                res
            }};
        }

        // 1. Font logo is hidden when random_pool is empty
        let empty_cfg = FlashcardFontConfig::default();
        let (_, shapes) = run(&mut fc, &empty_cfg, 1.0, vec![]);
        assert_eq!(fc.last_font_btn_rect, Rect::NOTHING);
        assert!(!shapes.iter().any(|s| find_text_rect(&s.shape, "Aa").is_some()));

        // 2. Shown at top left symmetric with the top-right delete button when random_pool is non-empty
        let custom_family = crate::fonts::named_family("yuji-boku");
        let mut custom_cfg = FlashcardFontConfig {
            default_name: "Default (System)".into(),
            random_pool: vec![FrontFontOption {
                id: "yuji-boku".into(),
                name: "Yuji Boku".into(),
                family: Some(custom_family),
            }],
            ..Default::default()
        };
        let (_, shapes) = run(&mut fc, &custom_cfg, 1.1, vec![]);
        assert_ne!(fc.last_font_btn_rect, Rect::NOTHING);
        assert!((fc.last_font_btn_rect.top() - fc.last_delete_btn_rect.top()).abs() < 1.0);
        assert!((fc.last_font_btn_rect.bottom() - fc.last_delete_btn_rect.bottom()).abs() < 1.0);
        assert!(fc.last_font_btn_rect.left() < 60.0);
        assert!(shapes.iter().any(|s| find_text_rect(&s.shape, "Aa").is_some()));

        let font_btn_pos = fc.last_font_btn_rect.center();
        let mut t = 1.2;

        // 3. Clicking font logo opens popover showing font name and "Disable font" without flipping
        let (act, _) = click!(&mut fc, &custom_cfg, t, font_btn_pos);
        assert!(act.is_none());
        assert!(!fc.current_revealed);
        assert!(fc.font_popup_open);
        let (_, shapes) = run(&mut fc, &custom_cfg, t, vec![]);
        t += 0.05;
        let name_rect = shapes.iter().find_map(|s| find_text_rect(&s.shape, "Yuji Boku")).unwrap();
        let disable_rect = shapes.iter().find_map(|s| find_text_rect(&s.shape, "Disable font")).unwrap();

        // 4. Clicking inside the popover on the font name keeps it open
        click!(&mut fc, &custom_cfg, t, name_rect.center());
        assert!(fc.font_popup_open);
        assert!(!fc.current_revealed);

        // 5. Clicking outside the popover closes it without flipping the card
        let outside = pos2(300.0, 350.0);
        click!(&mut fc, &custom_cfg, t, outside);
        assert!(!fc.font_popup_open);
        assert!(!fc.current_revealed);

        // 6. Reopen and press Escape to close it
        click!(&mut fc, &custom_cfg, t, font_btn_pos);
        assert!(fc.font_popup_open);
        run(&mut fc, &custom_cfg, t, vec![Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
        t += 0.05;
        assert!(!fc.font_popup_open);

        // 7. Reopen and click "Disable font" -> closes popover and emits DisableFrontFont
        click!(&mut fc, &custom_cfg, t, font_btn_pos);
        assert!(fc.font_popup_open);
        let (act, _) = click!(&mut fc, &custom_cfg, t, disable_rect.center());
        assert_eq!(act, Some(FlashcardAction::DisableFrontFont { font_id: "yuji-boku".into() }));
        assert!(!fc.font_popup_open);

        // 8. When rolled font is UI default (family: None), popover shows "UI default (always enabled)" without Disable button
        custom_cfg.random_pool = vec![FrontFontOption {
            id: crate::fonts::BUILTIN_FONT_ID.into(),
            name: "Default (System)".into(),
            family: None,
        }];
        click!(&mut fc, &custom_cfg, t, font_btn_pos);
        assert!(fc.font_popup_open);
        let (_, shapes) = run(&mut fc, &custom_cfg, t, vec![]);
        let _ = t;
        assert!(shapes.iter().any(|s| find_text_rect(&s.shape, "Default (System)").is_some()));
        assert!(shapes.iter().any(|s| find_text_rect(&s.shape, "UI default (always enabled)").is_some()));
        assert!(!shapes.iter().any(|s| find_text_rect(&s.shape, "Disable font").is_some()));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn card_back_renders_example_sentence_in_text_family_and_dictionary_in_proportional() {
        use egui::RawInput;

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let book = make_book(&[("第1話", "猫が走る。")], None);
        let books = [book];
        let settings = SrsSettings::default();
        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        let text_family = crate::fonts::text_family_name();
        let mut defs = egui::FontDefinitions::default();
        let prop = defs.families[&egui::FontFamily::Proportional].clone();
        defs.families.insert(text_family.clone(), prop);
        ctx.set_fonts(defs);

        let mut fc = Flashcards::new(books[0].id);
        let word_ctx = fc.cache.find_word(&books[0], 0, "猫", &mut tok, 1).unwrap();
        fc.current = Some(ActiveCard {
            word: "猫".into(),
            kind: CardOrigin::New { chapter: 0 },
            context: Some(word_ctx),
            shown_ms: now_ms,
        });
        fc.current_revealed = true;
        let font_cfg = FlashcardFontConfig {
            default_name: "Default (System)".into(),
            random_pool: Vec::new(),
            text_family: text_family.clone(),
        };
        let input = RawInput {
            time: Some(1.0),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(420.0, 760.0))),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                fc.ui(ui, &books, 1, Some(&mut tok), Some(&lookup), &settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, &font_cfg, palette, false);
            });
        });
        output.textures_delta.clear();

        fn find_family_containing(shape: &egui::epaint::Shape, needle: &str) -> Option<egui::FontFamily> {
            match shape {
                egui::epaint::Shape::Text(t) if t.galley.text().contains(needle) => {
                    t.galley.job.sections.first().map(|s| s.format.font_id.family.clone())
                }
                egui::epaint::Shape::Vec(v) => v.iter().find_map(|s| find_family_containing(s, needle)),
                _ => None,
            }
        }
        let sent_fam = output.shapes.iter().find_map(|s| find_family_containing(&s.shape, "猫が走る"));
        let dict_fam = output.shapes.iter().find_map(|s| find_family_containing(&s.shape, "ねこ"));
        assert_eq!(sent_fam, Some(text_family));
        assert_eq!(dict_fam, Some(egui::FontFamily::Proportional));
    }

    #[test]
    fn chapter_progress_tracks_learned_count_and_first_unknown_word_coverage() {
        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let book = make_book(
            &[
                ("第0話", "犬が走る。猫は寝る。猫は食べる。猫は歩く。"),
                ("第1話", "鳥が飛ぶ。"),
            ],
            None,
        );
        let books = [book];
        let settings = SrsSettings::default();
        let mut t = 1_800_000_000_000_u64;
        let mut fc = Flashcards::new(books[0].id);

        // Initially: 0/6 learned, first unknown is 犬 at index 0 out of 8 listed words
        let p0 = fc.chapter_progress(&books, 1, Some(&mut tok), Some(&lookup)).unwrap();
        assert_eq!(p0.chapter, 0);
        assert_eq!(p0.learned_words, 0);
        assert_eq!(p0.total_to_learn, 6);
        assert_eq!(p0.first_unknown_index, 0);
        assert_eq!(p0.total_chapter_words, 8);
        assert!((p0.coverage_pct() - 0.0).abs() < 1e-9);

        // Grading 犬 Wrong (Again) keeps it unlearned: 0/6 learned, first unknown still 犬 at index 0 (0.0%)
        let mut log = vec![ReviewEvent { t, w: "犬".into(), g: GRADE_AGAIN, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None }];
        fc.sync_events(&log, 1, &settings);
        let p_again = fc.chapter_progress(&books, 1, Some(&mut tok), Some(&lookup)).unwrap();
        assert_eq!(p_again.learned_words, 0);
        assert_eq!(p_again.total_to_learn, 6);
        assert_eq!(p_again.first_unknown_index, 0);
        assert!((p_again.coverage_pct() - 0.0).abs() < 1e-9);

        // Grading 犬 Good marks it learned -> 1/6 learned, first unknown is 走る at index 1 (12.5%)
        t += 1000;
        log.push(ReviewEvent { t, w: "犬".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None });
        fc.sync_events(&log, 2, &settings);
        let p1 = fc.chapter_progress(&books, 1, Some(&mut tok), Some(&lookup)).unwrap();
        assert_eq!(p1.learned_words, 1);
        assert_eq!(p1.total_to_learn, 6);
        assert_eq!(p1.first_unknown_index, 1);
        assert!((p1.coverage_pct() - 12.5).abs() < 1e-9);

        // A later lapse (Again) on 犬 keeps it counted as learned (1/6, 12.5%)
        t += srs::MS_PER_DAY * 3;
        log.push(ReviewEvent { t, w: "犬".into(), g: GRADE_AGAIN, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None });
        fc.sync_events(&log, 3, &settings);
        let p_lapse = fc.chapter_progress(&books, 1, Some(&mut tok), Some(&lookup)).unwrap();
        assert_eq!(p_lapse.learned_words, 1);
        assert_eq!(p_lapse.first_unknown_index, 1);
        assert!((p_lapse.coverage_pct() - 12.5).abs() < 1e-9);

        // Learn 走る, 猫, 寝る -> 4/6 learned; repeated 猫 at index 4 is skipped so first unknown is 食べる at index 5 (62.5%)
        for w in ["走る", "猫", "寝る"] {
            t += 1000;
            log.push(ReviewEvent { t, w: w.into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None });
        }
        fc.sync_events(&log, 4, &settings);
        let p2 = fc.chapter_progress(&books, 1, Some(&mut tok), Some(&lookup)).unwrap();
        assert_eq!(p2.learned_words, 4);
        assert_eq!(p2.total_to_learn, 6);
        assert_eq!(p2.first_unknown_index, 5);
        assert!((p2.coverage_pct() - 62.5).abs() < 1e-9);

        // Deleted word (食べる) and word learned in another book (歩く) are excluded from total_to_learn and skipped
        let mut other_book = make_book(&[("他", "歩く。")], Some(0));
        other_book.id = 1;
        other_book.hash = Some("h1".into());
        let two_books = [make_book(&[("第0話", "犬が走る。猫は寝る。猫は食べる。猫は歩く。"), ("第1話", "鳥が飛ぶ。")], None), other_book];
        t += 1000;
        log.push(ReviewEvent { t, w: "食べる".into(), g: srs::GRADE_DELETED, m: None, b: None, c: None, s: None, d: None });
        fc.sync_events(&log, 5, &settings);
        let p_filtered = fc.chapter_progress(&two_books, 2, Some(&mut tok), Some(&lookup)).unwrap();
        // Chapter 0 now has 4/4 learned, so progress advances to Chapter 1 (鳥, 飛ぶ)
        assert_eq!(p_filtered.chapter, 1);
        assert_eq!(p_filtered.learned_words, 0);
        assert_eq!(p_filtered.total_to_learn, 2);
        assert_eq!(p_filtered.first_unknown_index, 0);

        // Remove the deletion & extra book; finish chapter 0 normally -> advances to chapter 1
        log.pop();
        for w in ["食べる", "歩く"] {
            t += 1000;
            log.push(ReviewEvent { t, w: w.into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None });
        }
        fc.sync_events(&log, 6, &settings);
        let p_ch1 = fc.chapter_progress(&books, 1, Some(&mut tok), Some(&lookup)).unwrap();
        assert_eq!(p_ch1.chapter, 1);
        assert_eq!(p_ch1.learned_words, 0);
        assert_eq!(p_ch1.total_to_learn, 2);
        assert_eq!(p_ch1.first_unknown_index, 0);

        // Finish chapter 1 as well -> falls back to final chapter at 2/2 and 100.0%
        for w in ["鳥", "飛ぶ"] {
            t += 1000;
            log.push(ReviewEvent { t, w: w.into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(1), s: None, d: None });
        }
        fc.sync_events(&log, 7, &settings);
        let p_done = fc.chapter_progress(&books, 1, Some(&mut tok), Some(&lookup)).unwrap();
        assert_eq!(p_done.chapter, 1);
        assert_eq!(p_done.learned_words, 2);
        assert_eq!(p_done.total_to_learn, 2);
        assert_eq!(p_done.first_unknown_index, p_done.total_chapter_words);
        assert!((p_done.coverage_pct() - 100.0).abs() < 1e-9);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn ui_renders_chapter_progress_across_due_and_caught_up_states() {
        use egui::RawInput;

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let book = make_book(&[("第0話", "犬が走る。猫は寝る。猫は食べる。猫は歩く。")], None);
        let books = [book];
        let settings = SrsSettings { max_new_per_day: 5, ..SrsSettings::default() };
        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        let mut fc = Flashcards::new(books[0].id);
        let mut render_texts = |fc: &mut Flashcards, log: &[ReviewEvent], ver: u64, time: f64| -> Vec<String> {
            fc.sync_events(log, ver, &settings);
            let input = RawInput {
                time: Some(time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(420.0, 760.0))),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    fc.ui(ui, &books, 1, Some(&mut tok), Some(&lookup), &settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, &FlashcardFontConfig::default(), palette, false);
                });
            });
            output.textures_delta.clear();
            let mut items = Vec::new();
            for clipped in &output.shapes {
                collect_text_positions(&clipped.shape, &mut items);
            }
            items.into_iter().map(|(t, _)| t).collect()
        };

        // 1. New card: 0/6 learned · 0.0% covered
        let texts_0 = render_texts(&mut fc, &[], 1, 1.0);
        assert!(texts_0.iter().any(|t| t.contains("0/6 learned · 0.0% covered")), "missing initial progress: {texts_0:?}");

        // 2. Relearning card (犬 failed 2 minutes ago, never Correct): still shows 0/6 learned · 0.0% covered
        let log_relearn = vec![ReviewEvent { t: now_ms - 120_000, w: "犬".into(), g: GRADE_AGAIN, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None }];
        let texts_1 = render_texts(&mut fc, &log_relearn, 2, 2.0);
        assert!(texts_1.iter().any(|t| t.contains("0/6 learned · 0.0% covered")), "relearning card must not count as learned yet: {texts_1:?}");

        // 3. Due review card (犬 answered Good 10 days ago): shows 1/6 learned · 12.5% covered
        let log_due = vec![ReviewEvent { t: now_ms - 10 * srs::MS_PER_DAY, w: "犬".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None }];
        fc.current = None;
        let texts_2 = render_texts(&mut fc, &log_due, 3, 3.0);
        assert!(texts_2.iter().any(|t| t.contains("1/6 learned · 12.5% covered")), "missing progress on due card: {texts_2:?}");

        // 4. Caught-up empty state (5 new words introduced today == max_new_per_day): shows 5/6 learned · 87.5% covered
        let log_caught_up: Vec<ReviewEvent> = ["犬", "走る", "猫", "寝る", "食べる"]
            .into_iter()
            .enumerate()
            .map(|(i, w)| ReviewEvent { t: now_ms - 10_000 + i as u64 * 1000, w: w.into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None })
            .collect();
        fc.current = None;
        let texts_3 = render_texts(&mut fc, &log_caught_up, 4, 4.0);
        assert!(texts_3.iter().any(|t| t.contains("All caught up for today!")), "expected caught-up state: {texts_3:?}");
        assert!(texts_3.iter().any(|t| t.contains("5/6 learned · 87.5% covered")), "missing progress on caught-up screen: {texts_3:?}");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn correct_button_interval_stays_fixed_across_frames_and_matches_scheduled_fuzz() {
        use egui::{Event, Modifiers, PointerButton, RawInput};

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let book = make_book(&[("第1話", "猫が走る。")], None);
        let books = [book];
        let settings = SrsSettings::default();
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        // Seed a due card whose next Good interval lands around ~55 days (~1.8-1.9 mo),
        // where different millisecond timestamps would cross the 1.8 / 1.9 mo boundary under ±5% fuzz.
        let base_ms: u64 = 1_800_000_000_000;
        let mut log = vec![
            ReviewEvent { t: base_ms - 50 * srs::MS_PER_DAY, w: "猫".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: base_ms - 47 * srs::MS_PER_DAY, w: "猫".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: base_ms - 35 * srs::MS_PER_DAY, w: "猫".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
        ];
        let mut fc = Flashcards::new(books[0].id);
        fc.sync_events(&log, 1, &settings);

        let mut run_at = |fc: &mut Flashcards, now_ms: u64, time: f64, events: Vec<Event>| -> (Option<FlashcardAction>, Vec<egui::epaint::ClippedShape>) {
            let input = RawInput {
                time: Some(time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 700.0))),
                events,
                ..Default::default()
            };
            let mut act = None;
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    act = fc.ui(ui, &books, 1, Some(&mut tok), Some(&lookup), &settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, &FlashcardFontConfig::default(), palette, false);
                });
            });
            output.textures_delta.clear();
            (act, output.shapes)
        };

        // Card first appears at base_ms, locking shown_ms = base_ms, then is flipped.
        run_at(&mut fc, base_ms, 1.0, vec![]);
        fc.current_revealed = true;

        let find_correct_label = |shapes: &[egui::epaint::ClippedShape]| -> String {
            let mut items = Vec::new();
            for clipped in shapes {
                collect_text_positions(&clipped.shape, &mut items);
            }
            items.into_iter().map(|(t, _)| t).find(|t| t.starts_with("Correct (")).unwrap()
        };

        let (_, shapes_0) = run_at(&mut fc, base_ms, 1.05, vec![]);
        let first_label = find_correct_label(&shapes_0);

        // Advance now_ms across 20 frames (simulating scrolling/swiping); the label stays fixed.
        for i in 1..=20u64 {
            let (_, shapes) = run_at(&mut fc, base_ms + i * 37, 1.05 + i as f64 * 0.02, vec![]);
            assert_eq!(find_correct_label(&shapes), first_label, "Correct label oscillated on frame {i}");
        }

        // Click Correct at a later now_ms; GradeNew carries base_ms and replay matches the exact shown interval.
        let (_, shapes_click) = run_at(&mut fc, base_ms + 5000, 1.5, vec![]);
        let btn_rect = shapes_click.iter().find_map(|s| find_text_rect(&s.shape, "Correct (")).unwrap();
        let pos = btn_rect.center();
        run_at(&mut fc, base_ms + 5000, 1.55, vec![Event::PointerMoved(pos)]);
        run_at(&mut fc, base_ms + 5000, 1.60, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        let (act, _) = run_at(&mut fc, base_ms + 5000, 1.65, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        let Some(FlashcardAction::GradeNew { t, word, grade, book_hash, chapter }) = act else {
            panic!("expected GradeNew action, got {act:?}");
        };
        assert_eq!(grade, GRADE_GOOD);
        assert_eq!(t, base_ms);

        log.push(ReviewEvent { t, w: word.clone(), g: grade, m: None, b: book_hash, c: chapter, s: None, d: None });
        let replayed = &srs::replay(&log, &settings)[&word];
        let days = replayed.interval_days.round() as u64;
        let expected_hint = if days <= 1 {
            "1 day".to_string()
        } else if days < 30 {
            format!("{days} days")
        } else if days < 365 {
            format!("{:.1} mo", days as f64 / 30.0)
        } else {
            format!("{:.1} yr", days as f64 / 365.0)
        };
        assert_eq!(first_label, format!("Correct ({expected_hint}) →"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn front_prefers_kanji_when_present_in_book_and_respects_setting() {
        use egui::RawInput;

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        // "できる" appears twice in kana and once in kanji "出来る" -> usual spelling is "できる", kanji spelling is "出来る".
        // "ねこ" appears only in kana -> stays "ねこ" even when prefer_kanji_front is true.
        let book = make_book(&[("第1話", "できる。できる。出来る。")], None);
        let kana_only_book = make_book(&[("第1話", "ねこ。")], None);
        let books_kanji = [book];
        let books_kana = [kana_only_book];

        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        let mut render_front = |fc: &mut Flashcards, books: &[Book], settings: &SrsSettings, time: f64| -> Vec<String> {
            fc.sync_events(&[], 1, settings);
            let input = RawInput {
                time: Some(time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 700.0))),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    fc.ui(ui, books, 1, Some(&mut tok), Some(&lookup), settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, &FlashcardFontConfig::default(), palette, false);
                });
            });
            output.textures_delta.clear();
            let mut items = Vec::new();
            for clipped in &output.shapes {
                collect_text_positions(&clipped.shape, &mut items);
            }
            items.into_iter().map(|(t, _)| t).collect()
        };

        let mut fc = Flashcards::new(books_kanji[0].id);
        let prefer_kanji = SrsSettings::default();
        assert!(prefer_kanji.prefer_kanji_front);
        let texts_kanji = render_front(&mut fc, &books_kanji, &prefer_kanji, 1.0);
        assert!(texts_kanji.iter().any(|t| t == "出来る"), "expected kanji front 出来る: {texts_kanji:?}");

        // Toggling prefer_kanji_front off immediately switches the same active card to most-frequent kana ("できる").
        let prefer_freq = SrsSettings { prefer_kanji_front: false, ..SrsSettings::default() };
        let texts_freq = render_front(&mut fc, &books_kanji, &prefer_freq, 2.0);
        assert!(texts_freq.iter().any(|t| t == "できる"), "expected most-frequent front できる: {texts_freq:?}");

        // When the book never uses kanji for a word, prefer_kanji_front still displays kana.
        let mut fc_kana = Flashcards::new(books_kana[0].id);
        let texts_kana_only = render_front(&mut fc_kana, &books_kana, &prefer_kanji, 3.0);
        assert!(texts_kana_only.iter().any(|t| t == "ねこ"), "expected kana front ねこ: {texts_kana_only:?}");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn front_shows_all_kanji_spellings_sorted_by_frequency_then_first_appearance() {
        use egui::RawInput;

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let make_custom_book = |id: u64, spellings: &[&str]| -> Book {
            let text = "可愛い。";
            let tokens: Vec<ParsedWord> = spellings
                .iter()
                .map(|sp| ParsedWord {
                    base_word: "可愛い".into(),
                    spelling: (*sp).into(),
                    pronunciation: "かわいい".into(),
                    pos: "形容詞".into(),
                    span: 0.."可愛い".len(),
                    kind: WordKind::Word,
                    affixes: Vec::new(),
                    forms: Vec::new(),
                    homograph: None,
                    written_reading: None,
                    proper_noun: false,
                })
                .collect();
            let saved = SavedBook { id, name: "Test".into(), file_name: "test.epub".into(), learned: None, hash: Some(format!("h{id}")), modified: 1 };
            let ch = vec![Chapter { index: 0, title: "第1話".into(), text: text.into() }];
            PendingBook::from_tokens_for_test(saved, ch, vec![tokens])
                .finish(&Settings { target_percentage: 100.0, min_book_count: 1, min_chapters: 1, ..Settings::default() }, None)
        };

        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        let mut render_positions = |fc: &mut Flashcards, books: &[Book], settings: &SrsSettings, time: f64| -> Vec<(String, f32)> {
            fc.sync_events(&[], 1, settings);
            let input = RawInput {
                time: Some(time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 700.0))),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    fc.ui(ui, books, 1, Some(&mut tok), Some(&lookup), settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, &FlashcardFontConfig::default(), palette, false);
                });
            });
            output.textures_delta.clear();
            let mut items = Vec::new();
            for clipped in &output.shapes {
                collect_text_positions(&clipped.shape, &mut items);
            }
            items
        };

        // Kana 3x, 可哀い 2x, 可愛い 1x -> usual spelling is かわいい, kanji spellings are ["可哀い", "可愛い"].
        let books_kana_top = [make_custom_book(10, &["かわいい", "かわいい", "かわいい", "可愛い", "可哀い", "可哀い"])];
        let mut fc_kana_top = Flashcards::new(10);

        // 1. Default (prefer_kanji_front: true, show_all_kanji_front: true): shows 可哀い above 可愛い.
        let pos_all = render_positions(&mut fc_kana_top, &books_kana_top, &SrsSettings::default(), 1.0);
        let y_kaai = pos_all.iter().find(|(t, _)| t == "可哀い").expect("missing 可哀い").1;
        let y_kawaii = pos_all.iter().find(|(t, _)| t == "可愛い").expect("missing 可愛い").1;
        assert!(y_kaai < y_kawaii, "expected most frequent kanji 可哀い above 可愛い ({y_kaai} < {y_kawaii})");

        // 2. show_all_kanji_front: false -> shows only most frequent kanji (可哀い).
        let single_kanji = SrsSettings { show_all_kanji_front: false, ..SrsSettings::default() };
        let pos_single = render_positions(&mut fc_kana_top, &books_kana_top, &single_kanji, 2.0);
        assert!(pos_single.iter().any(|(t, _)| t == "可哀い"));
        assert!(!pos_single.iter().any(|(t, _)| t == "可愛い"));

        // 3. prefer_kanji_front: false, show_all_kanji_front: true when kana is most frequent -> shows only kana.
        let no_prefer = SrsSettings { prefer_kanji_front: false, show_all_kanji_front: true, ..SrsSettings::default() };
        let pos_kana = render_positions(&mut fc_kana_top, &books_kana_top, &no_prefer, 3.0);
        assert!(pos_kana.iter().any(|(t, _)| t == "かわいい"));
        assert!(!pos_kana.iter().any(|(t, _)| t == "可哀い" || t == "可愛い"));

        // 4. prefer_kanji_front: false, show_all_kanji_front: true when kanji is most frequent -> shows all kanji spellings.
        let books_kanji_top = [make_custom_book(11, &["かわいい", "可愛い", "可哀い", "可哀い", "可哀い"])];
        let mut fc_kanji_top = Flashcards::new(11);
        let pos_kanji_top = render_positions(&mut fc_kanji_top, &books_kanji_top, &no_prefer, 4.0);
        let y1 = pos_kanji_top.iter().find(|(t, _)| t == "可哀い").expect("missing 可哀い").1;
        let y2 = pos_kanji_top.iter().find(|(t, _)| t == "可愛い").expect("missing 可愛い").1;
        assert!(y1 < y2);

        // 5. Tie between two kanji spellings -> first appearance on top.
        let books_tie = [make_custom_book(12, &["可愛い", "可哀い", "可哀い", "可愛い"])];
        let mut fc_tie = Flashcards::new(12);
        let pos_tie = render_positions(&mut fc_tie, &books_tie, &SrsSettings::default(), 5.0);
        let yt1 = pos_tie.iter().find(|(t, _)| t == "可愛い").expect("missing 可愛い").1;
        let yt2 = pos_tie.iter().find(|(t, _)| t == "可哀い").expect("missing 可哀い").1;
        assert!(yt1 < yt2, "expected first-appearing 可愛い above tied 可哀い ({yt1} < {yt2})");

        // 6. Back of card shows book kanji spellings separated by ・, followed by remaining JMdict spellings with ", ".
        let tsutome_tokens: Vec<ParsedWord> = ["務め", "務め", "努め"]
            .iter()
            .map(|sp| ParsedWord {
                base_word: "務め".into(),
                spelling: (*sp).into(),
                pronunciation: "つとめ".into(),
                pos: "名詞".into(),
                span: 0.."務め".len(),
                kind: WordKind::Word,
                affixes: Vec::new(),
                forms: Vec::new(),
                homograph: None,
                written_reading: None,
                proper_noun: false,
            })
            .collect();
        let books_back = [PendingBook::from_tokens_for_test(
            SavedBook { id: 13, name: "Back".into(), file_name: "back.epub".into(), learned: None, hash: Some("h13".into()), modified: 1 },
            vec![Chapter { index: 0, title: "第1話".into(), text: "務め。".into() }],
            vec![tsutome_tokens],
        )
        .finish(&Settings { target_percentage: 100.0, min_book_count: 1, min_chapters: 1, ..Settings::default() }, None)];
        let mut fc_back = Flashcards::new(13);
        let _ = render_positions(&mut fc_back, &books_back, &SrsSettings::default(), 6.0);
        fc_back.current_revealed = true;
        let pos_back = render_positions(&mut fc_back, &books_back, &SrsSettings::default(), 7.0);
        let dot_idx = pos_back.iter().position(|(t, _)| t == "・").expect("missing ・ on back headword");
        let comma_idx = pos_back.iter().position(|(t, _)| t == ", ").expect("missing ', ' for remaining JMdict spellings");
        assert!(dot_idx < comma_idx, "book spellings with ・ should appear before remaining JMdict spellings: {pos_back:?}");
        assert!(pos_back[comma_idx..].iter().any(|(t, _)| t == "勤"), "expected remaining JMdict spelling 勤め after ', ': {pos_back:?}");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn vertical_swipe_navigates_history_and_bottom_button_returns_to_current() {
        use egui::{Event, Modifiers, PointerButton, RawInput};

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let book = make_book(&[("第1話", "犬が走る。猫は寝る。鳥が飛ぶ。")], None);
        let books = [book];
        let settings = SrsSettings::default();
        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        let log = vec![
            ReviewEvent { t: now_ms - 20_000, w: "犬".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 10_000, w: "猫".into(), g: GRADE_AGAIN, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
        ];
        let mut fc = Flashcards::new(books[0].id);
        fc.sync_events(&log, 1, &settings);

        let mut t = 1.0_f64;
        let mut run = |fc: &mut Flashcards, events: Vec<Event>| -> Vec<String> {
            t += 0.05;
            let input = RawInput {
                time: Some(t),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 700.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    fc.ui(ui, &books, 1, Some(&mut tok), Some(&lookup), &settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, &FlashcardFontConfig::default(), palette, false);
                });
            });
            output.textures_delta.clear();
            let mut items = Vec::new();
            for clipped in &output.shapes {
                collect_text_positions(&clipped.shape, &mut items);
            }
            items.into_iter().map(|(s, _)| s).collect()
        };

        let drag = |fc: &mut Flashcards, run: &mut dyn FnMut(&mut Flashcards, Vec<Event>) -> Vec<String>, from: Pos2, to: Pos2| {
            run(fc, vec![Event::PointerMoved(from)]);
            run(fc, vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
            run(fc, vec![Event::PointerMoved(to)]);
            run(fc, vec![Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        };

        // Initially on current card: no top ‹ › Current buttons, no bottom-right return-to-current button
        let texts = run(&mut fc, vec![]);
        assert_eq!(fc.history_cursor, None);
        assert_eq!(fc.last_current_btn_rect, Rect::NOTHING);
        assert!(!texts.iter().any(|s| s == "Current"));

        // Swipe down on card front -> moves to most recent history entry (index 1, 猫), showing front by default
        let mid = pos2(200.0, 260.0);
        drag(&mut fc, &mut run, mid, mid + vec2(0.0, 120.0));
        run(&mut fc, vec![]);
        assert_eq!(fc.history_cursor, Some(1));
        assert!(!fc.history_revealed);
        assert_ne!(fc.last_current_btn_rect, Rect::NOTHING);

        // Swipe down again -> moves to older history entry (index 0, 犬), showing front by default
        drag(&mut fc, &mut run, mid, mid + vec2(0.0, 120.0));
        run(&mut fc, vec![]);
        assert_eq!(fc.history_cursor, Some(0));
        assert!(!fc.history_revealed);

        // Swipe up -> moves forward to index 1 (猫), showing front by default
        drag(&mut fc, &mut run, mid + vec2(0.0, 120.0), mid);
        run(&mut fc, vec![]);
        assert_eq!(fc.history_cursor, Some(1));
        assert!(!fc.history_revealed);

        // Swipe down back to index 0, then click the bottom-right return-to-current button -> jumps straight to None
        drag(&mut fc, &mut run, mid, mid + vec2(0.0, 120.0));
        run(&mut fc, vec![]);
        assert_eq!(fc.history_cursor, Some(0));
        assert!(!fc.history_revealed);
        let cur_pos = fc.last_current_btn_rect.center();
        run(&mut fc, vec![Event::PointerMoved(cur_pos)]);
        run(&mut fc, vec![Event::PointerButton { pos: cur_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        run(&mut fc, vec![Event::PointerButton { pos: cur_pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        run(&mut fc, vec![]);
        assert_eq!(fc.history_cursor, None);
        assert_eq!(fc.last_current_btn_rect, Rect::NOTHING);

        // Swipe down from caught-up empty state enters history (index 5) on its front
        let all_done_log = vec![
            ReviewEvent { t: now_ms - 60_000, w: "犬".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 50_000, w: "走る".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 40_000, w: "猫".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 30_000, w: "寝る".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 20_000, w: "鳥".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 10_000, w: "飛ぶ".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
        ];
        let mut fc_empty = Flashcards::new(books[0].id);
        fc_empty.sync_events(&all_done_log, 1, &settings);
        let empty_texts = run(&mut fc_empty, vec![]);
        assert!(empty_texts.iter().any(|s| s.contains("All caught up")));
        drag(&mut fc_empty, &mut run, mid, mid + vec2(0.0, 120.0));
        run(&mut fc_empty, vec![]);
        assert_eq!(fc_empty.history_cursor, Some(5));
        assert!(!fc_empty.history_revealed);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn history_swipe_steps_forward_one_by_one_to_current_and_respects_direction_setting() {
        use egui::{Event, Modifiers, PointerButton, RawInput};

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        // Words with multi-sense definitions (走る, 見る, 行く, 立つ) that make the dictionary ScrollArea tall
        let book = make_book(&[("第1話", "走る。見る。行く。立つ。犬。")], None);
        let books = [book];
        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        let log = vec![
            ReviewEvent { t: now_ms - 40_000, w: "走る".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 30_000, w: "見る".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 20_000, w: "行く".into(), g: GRADE_AGAIN, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 10_000, w: "立つ".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
        ];

        let mut t = 1.0_f64;
        let mut run = |fc: &mut Flashcards, settings: &SrsSettings, events: Vec<Event>| -> Vec<String> {
            t += 0.05;
            let input = RawInput {
                time: Some(t),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 560.0))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    fc.ui(ui, &books, 1, Some(&mut tok), Some(&lookup), settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, &FlashcardFontConfig::default(), palette, false);
                });
            });
            output.textures_delta.clear();
            let mut items = Vec::new();
            for clipped in &output.shapes {
                collect_text_positions(&clipped.shape, &mut items);
            }
            items.into_iter().map(|(s, _)| s).collect()
        };

        let drag = |fc: &mut Flashcards, settings: &SrsSettings, run: &mut dyn FnMut(&mut Flashcards, &SrsSettings, Vec<Event>) -> Vec<String>, from: Pos2, to: Pos2| {
            run(fc, settings, vec![Event::PointerMoved(from)]);
            run(fc, settings, vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
            run(fc, settings, vec![Event::PointerMoved(to)]);
            run(fc, settings, vec![Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        };

        // 1. Default (history_swipe_down: true): go back 3 cards, then forward one by one all the way to current
        let default_settings = SrsSettings::default();
        assert!(default_settings.history_swipe_down);
        let mut fc = Flashcards::new(books[0].id);
        fc.sync_events(&log, 1, &default_settings);
        run(&mut fc, &default_settings, vec![]);

        let mid = pos2(200.0, 220.0);
        drag(&mut fc, &default_settings, &mut run, mid, mid + vec2(0.0, 120.0));
        run(&mut fc, &default_settings, vec![]);
        assert_eq!(fc.history_cursor, Some(3));
        assert!(!fc.history_revealed);

        drag(&mut fc, &default_settings, &mut run, mid, mid + vec2(0.0, 120.0));
        run(&mut fc, &default_settings, vec![]);
        assert_eq!(fc.history_cursor, Some(2));
        assert!(!fc.history_revealed);

        drag(&mut fc, &default_settings, &mut run, mid, mid + vec2(0.0, 120.0));
        run(&mut fc, &default_settings, vec![]);
        assert_eq!(fc.history_cursor, Some(1));
        assert!(!fc.history_revealed);

        // Now step forward one by one all the way to None
        drag(&mut fc, &default_settings, &mut run, mid + vec2(0.0, 120.0), mid);
        run(&mut fc, &default_settings, vec![]);
        assert_eq!(fc.history_cursor, Some(2));
        assert!(!fc.history_revealed);

        drag(&mut fc, &default_settings, &mut run, mid + vec2(0.0, 120.0), mid);
        run(&mut fc, &default_settings, vec![]);
        assert_eq!(fc.history_cursor, Some(3));
        assert!(!fc.history_revealed);

        drag(&mut fc, &default_settings, &mut run, mid + vec2(0.0, 120.0), mid);
        run(&mut fc, &default_settings, vec![]);
        assert_eq!(fc.history_cursor, None);

        // 2. Reversed (history_swipe_down: false): swipe UP goes back, swipe DOWN goes forward to current
        let rev_settings = SrsSettings { history_swipe_down: false, ..SrsSettings::default() };
        drag(&mut fc, &rev_settings, &mut run, mid + vec2(0.0, 120.0), mid);
        run(&mut fc, &rev_settings, vec![]);
        assert_eq!(fc.history_cursor, Some(3));
        assert!(!fc.history_revealed);

        drag(&mut fc, &rev_settings, &mut run, mid + vec2(0.0, 120.0), mid);
        run(&mut fc, &rev_settings, vec![]);
        assert_eq!(fc.history_cursor, Some(2));
        assert!(!fc.history_revealed);

        drag(&mut fc, &rev_settings, &mut run, mid, mid + vec2(0.0, 120.0));
        run(&mut fc, &rev_settings, vec![]);
        assert_eq!(fc.history_cursor, Some(3));
        assert!(!fc.history_revealed);

        drag(&mut fc, &rev_settings, &mut run, mid, mid + vec2(0.0, 120.0));
        run(&mut fc, &rev_settings, vec![]);
        assert_eq!(fc.history_cursor, None);

        // 3. Reversed direction in caught-up empty state: swipe UP enters history
        let full_log = vec![
            ReviewEvent { t: now_ms - 50_000, w: "走る".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 40_000, w: "見る".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 30_000, w: "行く".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 20_000, w: "立つ".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 10_000, w: "犬".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
        ];
        let mut fc_empty = Flashcards::new(books[0].id);
        fc_empty.sync_events(&full_log, 1, &rev_settings);
        let empty_texts = run(&mut fc_empty, &rev_settings, vec![]);
        assert!(empty_texts.iter().any(|s| s.contains("All caught up")));
        drag(&mut fc_empty, &rev_settings, &mut run, mid + vec2(0.0, 120.0), mid);
        run(&mut fc_empty, &rev_settings, vec![]);
        assert_eq!(fc_empty.history_cursor, Some(4));
        assert!(!fc_empty.history_revealed);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn back_side_center_scrolls_while_borders_and_margins_navigate_history() {
        use egui::{Event, Modifiers, PointerButton, RawInput};

        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let book = make_book(&[("第1話", "走る。見る。行く。立つ。犬。")], None);
        let books = [book];
        let settings = SrsSettings::default();
        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        let log = vec![
            ReviewEvent { t: now_ms - 40_000, w: "走る".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 30_000, w: "見る".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 20_000, w: "行く".into(), g: GRADE_AGAIN, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: now_ms - 10_000, w: "立つ".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0), s: None, d: None },
        ];
        let mut fc = Flashcards::new(books[0].id);
        fc.sync_events(&log, 1, &settings);

        let mut t = 1.0_f64;
        let mut run_sized = |fc: &mut Flashcards, width: f32, height: f32, events: Vec<Event>| {
            t += 0.05;
            let input = RawInput {
                time: Some(t),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, height))),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    fc.ui(ui, &books, 1, Some(&mut tok), Some(&lookup), &settings, now_ms, 20.0, reader::DEFAULT_PITCH_GAP, &FlashcardFontConfig::default(), palette, false);
                });
            });
            output.textures_delta.clear();
        };

        let click_at = |fc: &mut Flashcards, run_sized: &mut dyn FnMut(&mut Flashcards, f32, f32, Vec<Event>), w: f32, h: f32, pos: Pos2| {
            run_sized(fc, w, h, vec![Event::PointerMoved(pos)]);
            run_sized(fc, w, h, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
            run_sized(fc, w, h, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
            run_sized(fc, w, h, vec![]);
        };
        let drag_sized = |fc: &mut Flashcards, run_sized: &mut dyn FnMut(&mut Flashcards, f32, f32, Vec<Event>), w: f32, h: f32, from: Pos2, to: Pos2| {
            run_sized(fc, w, h, vec![Event::PointerMoved(from)]);
            run_sized(fc, w, h, vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
            run_sized(fc, w, h, vec![Event::PointerMoved(from.lerp(to, 0.5))]);
            run_sized(fc, w, h, vec![Event::PointerMoved(to)]);
            run_sized(fc, w, h, vec![Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
            run_sized(fc, w, h, vec![]);
        };

        // Phone-sized viewport (400x520): swipe down into history -> opens on front
        run_sized(&mut fc, 400.0, 520.0, vec![]);
        let card = fc.last_card_rect;
        drag_sized(&mut fc, &mut run_sized, 400.0, 520.0, card.center(), card.center() + vec2(0.0, 120.0));
        assert_eq!(fc.history_cursor, Some(3));
        assert!(!fc.history_revealed);

        // Reveal back of card, then drag vertically in the center -> scrolls dictionary without changing history
        let center = fc.last_card_rect.center();
        click_at(&mut fc, &mut run_sized, 400.0, 520.0, center);
        assert!(fc.history_revealed);
        assert_eq!(fc.last_dict_scroll_y, 0.0);
        let center = fc.last_card_rect.center();
        drag_sized(&mut fc, &mut run_sized, 400.0, 520.0, center, center - vec2(0.0, 120.0));
        assert!(fc.last_dict_scroll_y > 0.0, "expected center drag on back side to scroll dictionary");
        assert_eq!(fc.history_cursor, Some(3));
        assert!(fc.history_revealed);

        // Left border inside card on back -> swipes back to index 2 and opens front
        let card = fc.last_card_rect;
        let left_border = pos2(card.left() + 12.0, card.center().y - 40.0);
        drag_sized(&mut fc, &mut run_sized, 400.0, 520.0, left_border, left_border + vec2(0.0, 110.0));
        assert_eq!(fc.history_cursor, Some(2));
        assert!(!fc.history_revealed);

        // Reveal index 2 back, right border inside card -> swipes forward to index 3 and opens front
        let center = fc.last_card_rect.center();
        click_at(&mut fc, &mut run_sized, 400.0, 520.0, center);
        assert!(fc.history_revealed);
        let card = fc.last_card_rect;
        let right_border = pos2(card.right() - 12.0, card.center().y + 40.0);
        drag_sized(&mut fc, &mut run_sized, 400.0, 520.0, right_border, right_border - vec2(0.0, 110.0));
        assert_eq!(fc.history_cursor, Some(3));
        assert!(!fc.history_revealed);

        // Reveal index 3 back, top border -> swipes back to index 2 and opens front
        let center = fc.last_card_rect.center();
        click_at(&mut fc, &mut run_sized, 400.0, 520.0, center);
        assert!(fc.history_revealed);
        let card = fc.last_card_rect;
        let top_border = pos2(card.center().x, card.top() + 16.0);
        drag_sized(&mut fc, &mut run_sized, 400.0, 520.0, top_border, top_border + vec2(0.0, 110.0));
        assert_eq!(fc.history_cursor, Some(2));
        assert!(!fc.history_revealed);

        // Reveal index 2 back, bottom border -> swipes forward to index 3 and opens front
        let center = fc.last_card_rect.center();
        click_at(&mut fc, &mut run_sized, 400.0, 520.0, center);
        assert!(fc.history_revealed);
        let card = fc.last_card_rect;
        let bottom_border = pos2(card.center().x, card.bottom() - 16.0);
        drag_sized(&mut fc, &mut run_sized, 400.0, 520.0, bottom_border, bottom_border - vec2(0.0, 110.0));
        assert_eq!(fc.history_cursor, Some(3));
        assert!(!fc.history_revealed);

        // Wide viewport (800x520): outer panel margins left and right of the card also navigate history
        run_sized(&mut fc, 800.0, 520.0, vec![]);
        let center = fc.last_card_rect.center();
        click_at(&mut fc, &mut run_sized, 800.0, 520.0, center);
        assert!(fc.history_revealed);
        let card = fc.last_card_rect;
        assert!(card.left() > 40.0);
        let outer_left = pos2(20.0, card.center().y - 40.0);
        drag_sized(&mut fc, &mut run_sized, 800.0, 520.0, outer_left, outer_left + vec2(0.0, 110.0));
        assert_eq!(fc.history_cursor, Some(2));
        assert!(!fc.history_revealed);

        let center = fc.last_card_rect.center();
        click_at(&mut fc, &mut run_sized, 800.0, 520.0, center);
        assert!(fc.history_revealed);
        let card = fc.last_card_rect;
        let outer_right = pos2(780.0, card.center().y + 40.0);
        drag_sized(&mut fc, &mut run_sized, 800.0, 520.0, outer_right, outer_right - vec2(0.0, 110.0));
        assert_eq!(fc.history_cursor, Some(3));
        assert!(!fc.history_revealed);
    }
}
