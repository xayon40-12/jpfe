//! SRS flashcards: learning words in order of first appearance per chapter, showing the reader's
//! dictionary window (with clickable kanji) and the first sentence on the back, swipe / arrow-key
//! grading, and Previous / Next / Current history navigation with overwrite.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use egui::{pos2, vec2, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui};
use jpfe::tokenizer::{base_word_of_key, JapaneseTokenizer, ParsedWord, WordKind};

use crate::book::Book;
use crate::fonts::FlashcardFontConfig;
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
    pub parsed: ParsedWord,
    pub next: Next,
    pub surface: String,
    pub sentence: String,
    pub highlight: Range<usize>,
    pub book_hash: Option<String>,
    pub chapter: usize,
    pub chapter_label: String,
}

#[derive(Default)]
struct ChapterCache {
    generation: u64,
    chapters: HashMap<(u64, usize), Vec<WordContext>>,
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

    /// Tokenize `chapter` of `book` (if not cached) and return its listed words in order of first appearance.
    fn chapter_words(&mut self, book: &Book, chapter: usize, tokenizer: &mut JapaneseTokenizer, generation: u64) -> &[WordContext] {
        self.sync_generation(generation);
        let key = (book.id, chapter);
        self.chapters.entry(key).or_insert_with(|| extract_chapter_words(book, chapter, tokenizer))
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

/// Extract the listed words of `book`'s `chapter` sorted strictly by first appearance (`span.start`).
fn extract_chapter_words(book: &Book, chapter: usize, tokenizer: &mut JapaneseTokenizer) -> Vec<WordContext> {
    let Some(listed) = book.words.get(chapter) else {
        return Vec::new();
    };
    if listed.is_empty() {
        return Vec::new();
    }
    let text = book.chapter_text(chapter);
    if text.is_empty() {
        return Vec::new();
    }
    let allowed: HashSet<&str> = listed.iter().map(String::as_str).collect();
    let mut parsed = match tokenizer.tokenize(text) {
        Ok(tokens) => tokens,
        Err(e) => {
            log::warn!("Flashcards: {e:#}");
            return Vec::new();
        }
    };
    parsed.sort_by_key(|w| w.span.start);

    let mut out = Vec::with_capacity(allowed.len());
    let mut seen: HashSet<String> = HashSet::with_capacity(allowed.len());
    let chapter_label = book.chapter_label(chapter);

    for i in 0..parsed.len() {
        let top = &parsed[i];
        let following = parsed.get(i + 1).filter(|w| w.span.start == top.span.end);
        let top_key = top.key().into_owned();
        if allowed.contains(top_key.as_str()) && seen.insert(top_key.clone()) {
            out.push(build_context(book, chapter, &chapter_label, text, top, Next::after(top, following), top_key));
        }
        for affix in &top.affixes {
            let affix_key = affix.key().into_owned();
            if allowed.contains(affix_key.as_str()) && seen.insert(affix_key.clone()) {
                out.push(build_context(book, chapter, &chapter_label, text, affix, Next::Nothing, affix_key));
            }
        }
    }
    out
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
            return Some(build_context(book, chapter, &chapter_label, text, top, Next::after(top, following), target_key.to_string()));
        }
        for affix in &top.affixes {
            if affix.key() == target_key {
                return Some(build_context(book, chapter, &chapter_label, text, affix, Next::Nothing, target_key.to_string()));
            }
        }
    }
    None
}

fn build_context(
    book: &Book,
    chapter: usize,
    chapter_label: &str,
    text: &str,
    word: &ParsedWord,
    next: Next,
    key: String,
) -> WordContext {
    let surface = text.get(word.span.clone()).unwrap_or(&word.spelling).to_string();
    let (sentence, highlight) = reader::extract_sentence(text, word.span.clone());
    let display_word = book.spelling(&key).to_string();
    WordContext {
        key,
        display_word,
        parsed: word.clone(),
        next,
        surface,
        sentence,
        highlight,
        book_hash: book.hash.clone(),
        chapter,
        chapter_label: chapter_label.to_string(),
    }
}

/// Fallback context when the source book/chapter is unavailable or the tokenizer is still loading.
fn synthetic_context(key: &str, active_book: Option<&Book>) -> WordContext {
    let (base, pron, homograph) = match key.split_once('【').and_then(|(b, rest)| rest.strip_suffix('】').map(|r| (b, r))) {
        Some((b, r)) => (b.to_string(), r.to_string(), Some(r.to_string())),
        None => (key.to_string(), String::new(), None),
    };
    let display_word = active_book.map_or_else(|| base.clone(), |b| b.spelling(key).to_string());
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
        parsed,
        next: Next::Nothing,
        surface: String::new(),
        sentence: String::new(),
        highlight: 0..0,
        book_hash: None,
        chapter: 0,
        chapter_label: String::new(),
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CardOrigin {
    Relearning,
    Due,
    New { chapter: usize },
}

#[derive(Clone, Copy, Debug)]
struct SwipeDrag {
    origin: Pos2,
    delta: egui::Vec2,
    locked: Option<bool>,
    pressed_at: f64,
    peeked_default: bool,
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
    extra_new_today: usize,
    relearn_cooldown: HashMap<String, u32>,
    drag: Option<SwipeDrag>,
    kanji_popup: Option<reader::KanjiPopup>,
    pending_delete: Option<(String, String)>,
    #[cfg(test)]
    last_delete_btn_rect: Rect,
    popups: u64,
    hint_dismissed: bool,
    card_serial: u64,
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
            history_revealed: true,
            extra_new_today: 0,
            relearn_cooldown: HashMap::new(),
            drag: None,
            kanji_popup: None,
            pending_delete: None,
            #[cfg(test)]
            last_delete_btn_rect: Rect::NOTHING,
            popups: 0,
            hint_dismissed: false,
            card_serial: 0,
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
    ) -> Option<(Option<egui::FontFamily>, String)> {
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
        Some((opt.family.clone(), opt.name.clone()))
    }

    /// Switch the active book feeding new cards.
    pub fn set_book(&mut self, book: u64) {
        if self.book != book {
            self.book = book;
            self.current = None;
            self.current_revealed = false;
            self.card_serial = self.card_serial.wrapping_add(1);
            self.kanji_popup = None;
            self.pending_delete = None;
            self.drag = None;
        }
    }

    /// Recompute FSRS states if `events_version` or `srs_settings` changed, and seed/sync history.
    pub fn sync_events(&mut self, events: &[ReviewEvent], events_version: u64, srs_settings: &SrsSettings) {
        let key = (events_version, SrsSettingsKey::from(srs_settings));
        if self.states_key != Some(key) {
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
            .filter(|e| e.g != srs::GRADE_DELETED && !self.deleted.contains(&e.w))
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
        self.card_serial = self.card_serial.wrapping_add(1);
        self.kanji_popup = None;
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
            self.history_revealed = true;
        } else {
            self.history_cursor = None;
            self.current_revealed = false;
        }
        self.kanji_popup = None;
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
        if self.current.as_ref().is_some_and(|c| c.word == word) {
            self.current = None;
            self.current_revealed = false;
            self.card_serial = self.card_serial.wrapping_add(1);
        }
        self.kanji_popup = None;
        self.drag = None;
        self.pending_delete = None;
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
        // Validate pinned card if its origin is no longer valid (e.g. overwritten in history or deleted)
        if let Some(active) = &self.current {
            let still_valid = !self.deleted.contains(&active.word)
                && match active.kind {
                    CardOrigin::Relearning => self.states.get(&active.word).is_some_and(|s| s.relearning),
                    CardOrigin::Due => self.states.get(&active.word).is_some_and(|s| !s.relearning && s.due_day <= today),
                    CardOrigin::New { .. } => !self.states.contains_key(&active.word),
                };
            if !still_valid {
                self.current = None;
                self.current_revealed = false;
                self.card_serial = self.card_serial.wrapping_add(1);
            }
        }
        if self.current.is_some() {
            return;
        }
        self.current = self.pick_next_card(books, generation, tokenizer, lookup, srs_settings, now_ms);
        self.current_revealed = false;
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
            return Some(ActiveCard { word: (*word).clone(), kind: CardOrigin::Relearning, context: None });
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
            return Some(ActiveCard { word: (*word).clone(), kind: CardOrigin::Due, context: None });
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
                        });
                    }
                }
            }
        }

        // 4. Any remaining relearning cards (so failed cards finish before ending the session)
        let mut rest_relearn: Vec<(&String, &CardState)> = self.states.iter().filter(|(_, s)| s.relearning).collect();
        rest_relearn.sort_by(|a, b| a.1.last_review_ms.cmp(&b.1.last_review_ms).then_with(|| a.0.cmp(b.0)));
        if let Some((word, _)) = rest_relearn.first() {
            return Some(ActiveCard { word: (*word).clone(), kind: CardOrigin::Relearning, context: None });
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

        // Navigation & status strip: ‹ › Current + status counter
        ui.horizontal_wrapped(|ui| {
            let can_prev = !self.history.is_empty() && self.history_cursor != Some(0);
            let can_next = self.history_cursor.is_some();
            if ui.add_enabled(can_prev, egui::Button::new("‹")).on_hover_text("Previous reviewed card").clicked() {
                self.history_cursor = Some(match self.history_cursor {
                    None => self.history.len() - 1,
                    Some(i) => i.saturating_sub(1),
                });
                self.history_revealed = true;
                self.kanji_popup = None;
                self.pending_delete = None;
                self.drag = None;
            }
            if ui.add_enabled(can_next, egui::Button::new("›")).on_hover_text("Next reviewed card").clicked() {
                self.history_cursor = match self.history_cursor {
                    Some(i) if i + 1 < self.history.len() => Some(i + 1),
                    _ => None,
                };
                self.history_revealed = true;
                self.kanji_popup = None;
                self.pending_delete = None;
                self.drag = None;
            }
            if ui.add_enabled(can_next, egui::Button::new("Current")).on_hover_text("Return to current card").clicked() {
                self.history_cursor = None;
                self.kanji_popup = None;
                self.pending_delete = None;
                self.drag = None;
            }
            ui.add_space(6.0);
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
        ui.add_space(6.0);

        // Determine active display target (history entry vs current card)
        let viewing_history = self.history_cursor.and_then(|i| self.history.get(i).cloned().map(|e| (i, e)));
        if viewing_history.is_none() && self.current.is_none() {
            self.empty_state_ui(ui, books, tokenizer.is_some(), palette);
            return None;
        }

        let (word_key, badge_text, history_info, word_ctx) = if let Some((hist_idx, entry)) = viewing_history {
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
            (entry.word.clone(), badge, Some((hist_idx, entry)), context)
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
            (active.word, badge, None, context)
        };

        let revealed = if history_info.is_some() { self.history_revealed } else { self.current_revealed };
        let body = reader::popup_body(font_size);
        let modal_open = show_settings || self.pending_delete.is_some();
        let card_key = (self.history_cursor, word_key.clone(), if history_info.is_some() { 0 } else { self.card_serial });
        let active_front_font = self.resolve_front_font(card_key, fonts, revealed, now_ms);
        let random_active = active_front_font.is_some();
        let (now_sec, pointer_down) = ctx.input(|i| (i.time, i.pointer.primary_down()));
        if !revealed && !modal_open && random_active && pointer_down {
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
                } else {
                    self.kanji_popup = None;
                }
            }
            if !modal_open {
                if ctx.input(|i| i.key_pressed(egui::Key::Space) || i.key_pressed(egui::Key::Enter)) {
                    if history_info.is_some() {
                        self.history_revealed = !self.history_revealed;
                    } else {
                        self.current_revealed = !self.current_revealed;
                    }
                }
                if self.kanji_popup.is_none() {
                    let (left, right) = ctx.input(|i| (i.key_pressed(egui::Key::ArrowLeft), i.key_pressed(egui::Key::ArrowRight)));
                    if left != right {
                        let grade = if left { GRADE_AGAIN } else { GRADE_GOOD };
                        action = Some(make_action(&word_key, grade, &word_ctx, &history_info));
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
        let mut delete_btn_rect = Rect::NOTHING;
        let mut delete_clicked = false;
        let mut clicked_kanji: Option<char> = None;
        let mut flip_requested = false;
        let mut swipe_grade: Option<u8> = None;
        let mut button_grade: Option<u8> = None;

        // Current visual drag offset if locked into a horizontal swipe (only the card moves; buttons stay fixed)
        let drag_dx = self
            .drag
            .filter(|d| d.locked == Some(true))
            .map_or(0.0, |d| d.delta.x.clamp(-70.0, 70.0));
        let base_left = area.left() + side_margin;
        let card_left = base_left + drag_dx;
        let card_col_rect = Rect::from_min_size(pos2(card_left, area.top()), vec2(card_width, card_outer_h));
        let buttons_rect = Rect::from_min_size(pos2(base_left, area.bottom() - buttons_h - bottom_pad), vec2(card_width, buttons_h));

        ui.scope_builder(egui::UiBuilder::new().max_rect(card_col_rect), |ui| {
            ui.set_clip_rect(area.expand(2.0));
            ui.set_width(card_width);
            let mut frame = theme::card(palette);
            if let Some(d) = self.drag.filter(|d| d.locked == Some(true)) {
                let color = if d.delta.x < 0.0 {
                    Color32::from_rgb(0xE0, 0x4F, 0x5F)
                } else {
                    palette.green
                };
                frame = frame.stroke(Stroke::new(2.0, color));
            }
            let inner_w = (card_width - 24.0).max(180.0);
            let inner_h = (card_outer_h - 26.0).max(140.0);
            let card_resp = frame.show(ui, |ui| {
                ui.set_width(inner_w);
                ui.set_min_height(inner_h);
                if !revealed {
                    // Front of card: header row with centered badge and subtle top-right delete icon
                    let header_h = 26.0;
                    let (header_rect, _) = ui.allocate_exact_size(vec2(inner_w, header_h), Sense::hover());
                    ui.scope_builder(egui::UiBuilder::new().max_rect(header_rect), |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(4.0);
                            ui.label(RichText::new(&badge_text).small().color(palette.secondary_text));
                        });
                    });
                    ui.scope_builder(egui::UiBuilder::new().max_rect(header_rect), |ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let del_resp = delete_card_button(ui, palette);
                            delete_btn_rect = del_resp.rect;
                            if del_resp.clicked() {
                                delete_clicked = true;
                            }
                        });
                    });
                    let body_h = (inner_h - header_h).max(114.0);
                    let (front_rect, resp) = ui.allocate_exact_size(vec2(inner_w, body_h), Sense::click_and_drag());
                    ui.scope_builder(egui::UiBuilder::new().max_rect(front_rect), |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(((body_h - 90.0) * 0.45).max(12.0));
                            let word_size = (font_size * 2.4).clamp(36.0, 64.0);
                            let word_family = if peeking_default {
                                egui::FontFamily::Proportional
                            } else if let Some((Some(family), _)) = &active_front_font {
                                family.clone()
                            } else {
                                egui::FontFamily::Proportional
                            };
                            ui.label(RichText::new(&word_ctx.display_word).font(FontId::new(word_size, word_family)));
                            if peeking_default {
                                if let Some((_, ref font_name)) = active_front_font {
                                    ui.add_space(10.0);
                                    ui.label(RichText::new(font_name).small().color(palette.secondary_text));
                                }
                            } else if !self.hint_dismissed {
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
                        && self.drag.is_none_or(|d| d.locked != Some(true) && !d.peeked_default)
                        && !delete_clicked
                        && !modal_open
                    {
                        flip_requested = true;
                    }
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
                    let surface = if word_ctx.surface.is_empty() {
                        word_ctx.display_word.as_str()
                    } else {
                        word_ctx.surface.as_str()
                    };
                    let has_sentence = !word_ctx.sentence.is_empty();
                    let sent_inner_w = (inner_w - 20.0).max(100.0);
                    let item_gap = body * 0.35;
                    let text_color = ui.visuals().text_color();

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

                    let scroll_source = if self.drag.is_some_and(|d| d.locked == Some(true)) {
                        egui::scroll_area::ScrollSource { drag: egui::scroll_area::DragScroll::Never, ..Default::default() }
                    } else {
                        egui::scroll_area::ScrollSource::default()
                    };
                    let dict_h = (card_inner_bottom - ui.cursor().top() - reserve).max(100.0);
                    egui::ScrollArea::vertical()
                        .id_salt(("flashcard-dict", &word_key, self.history_cursor))
                        .max_height(dict_h)
                        .auto_shrink([false, false])
                        .scroll_source(scroll_source)
                        .show(ui, |ui| {
                            clicked_kanji = reader::word_ui(
                                ui,
                                &word_ctx.parsed,
                                surface,
                                lookup,
                                used.as_ref(),
                                WordDisplay::Dictionary,
                                body,
                                pitch_gap,
                                palette,
                            );
                        });

                    if let Some(job) = sent_job {
                        ui.separator();
                        let needs_scroll = sent_text_h + chrome_h > box_h;
                        egui::Frame::new()
                            .fill(palette.sidebar)
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_width(sent_inner_w);
                                ui.spacing_mut().item_spacing.y = item_gap;
                                if !word_ctx.chapter_label.is_empty() {
                                    ui.label(RichText::new(&word_ctx.chapter_label).small().color(palette.secondary_text));
                                }
                                if needs_scroll {
                                    let max_text_h = (box_h - chrome_h).max(36.0);
                                    egui::ScrollArea::vertical()
                                        .id_salt(("flashcard-sent", &word_key, self.history_cursor))
                                        .max_height(max_text_h)
                                        .auto_shrink([false, true])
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
                    }
                }
            });
            card_rect = card_resp.response.rect;

            // Drag feedback banner when actively swiping left/right
            if let Some(d) = self.drag.filter(|d| d.locked == Some(true)) {
                let threshold = (card_rect.width() * 0.18).clamp(48.0, 110.0);
                let ready = d.delta.x.abs() >= threshold;
                let (label, color) = if d.delta.x < 0.0 {
                    (if ready { "← Release for Wrong" } else { "← Wrong" }, Color32::from_rgb(0xE0, 0x4F, 0x5F))
                } else {
                    (if ready { "Release for Correct →" } else { "Correct →" }, palette.green)
                };
                let banner = Rect::from_center_size(pos2(card_rect.center().x, card_rect.top() + 20.0), vec2(180.0, 26.0));
                ui.painter().rect_filled(banner, CornerRadius::same(6), color);
                ui.painter().text(banner.center(), Align2::CENTER_CENTER, label, FontId::proportional(13.0), Color32::WHITE);
            }
        });

        // Action buttons pinned cleanly above the bottom edge of the viewport
        ui.scope_builder(egui::UiBuilder::new().max_rect(buttons_rect), |ui| {
            ui.add_enabled_ui(!modal_open, |ui| {
                ui.horizontal(|ui| {
                    if !revealed {
                        if ui.add_sized([card_width, buttons_h], theme::primary_button("Show answer (Space)", palette)).clicked() {
                            flip_requested = true;
                        }
                    } else {
                        let card_state = self.states.get(&word_key);
                        let good_hint = srs::preview_next_interval(card_state, &word_key, GRADE_GOOD, now_ms, srs_settings);
                        let again_hint = srs::preview_next_interval(card_state, &word_key, GRADE_AGAIN, now_ms, srs_settings);
                        let half = ((card_width - 8.0) / 2.0).max(100.0);
                        let wrong_btn = egui::Button::new(format!("← Wrong ({again_hint})"))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(0xE0, 0x4F, 0x5F)));
                        if ui.add_sized([half, buttons_h], wrong_btn).clicked() {
                            button_grade = Some(GRADE_AGAIN);
                        }
                        let right_btn = egui::Button::new(
                            RichText::new(format!("Correct ({good_hint}) →")).color(Color32::WHITE),
                        )
                        .fill(palette.green)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(6));
                        if ui.add_sized([half, buttons_h], right_btn).clicked() {
                            button_grade = Some(GRADE_GOOD);
                        }
                    }
                });
            });
        });
        ui.advance_cursor_after_rect(area);

        if delete_clicked {
            self.pending_delete = Some((word_key.clone(), word_ctx.display_word.clone()));
            self.drag = None;
            self.kanji_popup = None;
        }
        #[cfg(test)]
        {
            self.last_delete_btn_rect = delete_btn_rect;
        }

        if flip_requested {
            if history_info.is_some() {
                self.history_revealed = true;
            } else {
                self.current_revealed = true;
            }
        }

        // Swipe & click gesture tracking on the card body (front or back)
        if self.kanji_popup.is_none() && self.pending_delete.is_none() {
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
            if pressed && !show_settings && !delete_clicked {
                if let Some(orig) = origin.filter(|o| {
                    card_rect.contains(*o) && !delete_btn_rect.contains(*o) && ctx.layer_id_at(*o) == Some(ui.layer_id())
                }) {
                    self.drag = Some(SwipeDrag {
                        origin: orig,
                        delta: egui::Vec2::ZERO,
                        locked: None,
                        pressed_at: now_sec,
                        peeked_default: false,
                    });
                    if !revealed && random_active {
                        ctx.request_repaint_after(std::time::Duration::from_secs_f64(HOLD_PEEK_SECS));
                    }
                }
            } else if down {
                if let (Some(mut drag), Some(pos)) = (self.drag, pos) {
                    drag.delta = pos - drag.origin;
                    if drag.locked.is_none() {
                        if drag.delta.x.abs() > SWIPE_LOCK_PX && drag.delta.x.abs() > drag.delta.y.abs() * 1.3 {
                            drag.locked = Some(true);
                        } else if drag.delta.y.abs() > 12.0 {
                            drag.locked = Some(false);
                        }
                    }
                    self.drag = Some(drag);
                    if drag.locked == Some(true) {
                        ctx.request_repaint();
                    }
                }
            } else if let Some(drag) = self.drag.take() {
                if drag.locked == Some(true) {
                    let threshold = (card_rect.width() * 0.18).clamp(48.0, 110.0);
                    if drag.delta.x <= -threshold {
                        swipe_grade = Some(GRADE_AGAIN);
                    } else if drag.delta.x >= threshold {
                        swipe_grade = Some(GRADE_GOOD);
                    }
                } else if drag.locked.is_none()
                    && revealed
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
                        if history_info.is_some() {
                            self.history_revealed = false;
                        } else {
                            self.current_revealed = false;
                        }
                    }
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
            action = Some(make_action(&word_key, grade, &word_ctx, &history_info));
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
                            let del_btn = egui::Button::new(RichText::new("Delete permanently").color(Color32::WHITE))
                                .fill(Color32::from_rgb(0xE0, 0x4F, 0x5F))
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

/// Minimalist light-grey trashbin icon button for permanently deleting a card.
fn delete_card_button(ui: &mut Ui, palette: Palette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered() || resp.is_pointer_button_down_on();
        let color = if hovered {
            Color32::from_rgb(0xE0, 0x4F, 0x5F)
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

fn make_action(word: &str, grade: u8, ctx: &WordContext, history_info: &Option<(usize, HistoryEntry)>) -> FlashcardAction {
    match history_info {
        Some((history_index, entry)) => FlashcardAction::Overwrite {
            t: entry.t,
            word: entry.word.clone(),
            grade,
            history_index: *history_index,
        },
        None => FlashcardAction::GradeNew {
            word: word.to_string(),
            grade,
            book_hash: ctx.book_hash.clone(),
            chapter: Some(ctx.chapter),
        },
    }
}

fn sentence_job(ui: &Ui, sentence: &str, highlight: &Range<usize>, size: f32, max_width: f32, text_family: egui::FontFamily, palette: Palette) -> egui::text::LayoutJob {
    let text_color = ui.visuals().text_color();
    let mut job = egui::text::LayoutJob::default();
    let font = FontId::new(size, text_family);
    let hl_start = highlight.start.min(sentence.len());
    let hl_end = highlight.end.clamp(hl_start, sentence.len());
    if hl_start < hl_end && sentence.is_char_boundary(hl_start) && sentence.is_char_boundary(hl_end) {
        if hl_start > 0 {
            job.append(&sentence[..hl_start], 0.0, egui::TextFormat { font_id: font.clone(), color: text_color, ..Default::default() });
        }
        job.append(
            &sentence[hl_start..hl_end],
            0.0,
            egui::TextFormat {
                font_id: font.clone(),
                color: palette.link,
                background: palette.link.gamma_multiply(0.14),
                ..Default::default()
            },
        );
        if hl_end < sentence.len() {
            job.append(&sentence[hl_end..], 0.0, egui::TextFormat { font_id: font, color: text_color, ..Default::default() });
        }
    } else {
        job.append(sentence, 0.0, egui::TextFormat { font_id: font, color: text_color, ..Default::default() });
    }
    job.wrap.max_width = max_width;
    job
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
            ReviewEvent { t: 1_800_000_000_000, w: "猫".into(), g: GRADE_AGAIN, m: None, b: Some("h0".into()), c: Some(0) },
            ReviewEvent { t: 1_800_000_010_000, w: "犬".into(), g: GRADE_GOOD, m: None, b: Some("h0".into()), c: Some(0) },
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
        let mut tok = tokenizer();
        let lookup = Lookup::embedded();
        let book = make_book(&[("第1話", "犬が走った。大丈夫負けない。")], None);
        let books = [book];
        let settings = SrsSettings::default();
        let now_ms = 1_800_000_000_000;
        let palette = Palette::of(&egui::Visuals::light());
        let ctx = egui::Context::default();
        theme::apply(&ctx);

        let mut render_back = |target_key: &str| -> Vec<(String, f32)> {
            let mut fc = Flashcards::new(books[0].id);
            let word_ctx = fc.cache.find_word(&books[0], 0, target_key, &mut tok, 1).unwrap();
            fc.current = Some(ActiveCard {
                word: target_key.to_string(),
                kind: CardOrigin::New { chapter: 0 },
                context: Some(word_ctx),
            });
            fc.current_revealed = true;
            let input = egui::RawInput {
                time: Some(1.0),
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
            items
        };

        // 1. Conjugated verb "走る" in "犬が走った。" -> conjugation & "as used here" appear below sentence
        let run_items = render_back("走る");
        let sent_y = run_items.iter().find(|(t, _)| t.contains("走った")).map(|(_, y)| *y).unwrap();
        let form_y = run_items.iter().find(|(t, _)| t.contains("past (た)")).map(|(_, y)| *y).unwrap();
        let used_y = run_items.iter().find(|(t, _)| t.contains("as used here:")).map(|(_, y)| *y).unwrap();
        assert!(form_y > sent_y, "conjugation must appear below example sentence: {run_items:?}");
        assert!(used_y > sent_y, "'as used here' must appear below example sentence: {run_items:?}");
        assert_eq!(run_items.iter().filter(|(t, _)| t.contains("as used here:")).count(), 1);
        assert_eq!(run_items.iter().filter(|(t, _)| t.contains("past (た)")).count(), 1);

        // 2. "大丈夫" in "大丈夫負けない。" -> dictionary senses stay 1. then 2., and "as used here: adverb (sense 2)" sits below sentence
        let dj_items = render_back("大丈夫");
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
            ReviewEvent { t: now_ms - 1000, w: "ズビャグォン".into(), g: GRADE_AGAIN, m: None, b: Some("h0".into()), c: Some(0) },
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
        log.push(ReviewEvent { t: now_ms, w: "ズビャグォン".into(), g: srs::GRADE_DELETED, m: None, b: None, c: None });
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
    fn random_font_front_hold_shows_default_font_and_name_without_flipping() {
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

        // Holding >= HOLD_PEEK_SECS switches to the default Proportional font and subtly shows the font name
        let (revealed, held_shapes) = run(1.35, vec![]);
        assert_eq!(find_text_font_family(&held_shapes, "犬"), Some(egui::FontFamily::Proportional));
        assert!(held_shapes.iter().any(|s| find_text_rect(&s.shape, "Yuji Boku").is_some()));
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
}
