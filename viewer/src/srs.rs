//! FSRS-6 spaced repetition scheduler, event-sourced review log, conflict-free sync merge,
//! and damped adaptive daily new-card controller.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

/// Official FSRS-6 default parameters (21 weights).
pub const DEFAULT_WEIGHTS: [f64; 21] = [
    0.212, 1.2931, 2.3065, 8.2956, 6.4133, 0.8334, 3.0194, 0.001, 1.8722, 0.1666, 0.796,
    1.4835, 0.0614, 0.2629, 1.6483, 0.6014, 1.8729, 0.5425, 0.0912, 0.0658, 0.1542,
];

/// Binary grading grades matching FSRS (1 = Again/Wrong, 3 = Good/Correct),
/// a tombstone grade (0 = Deleted) to permanently remove a card across synced devices,
/// and an imported snapshot grade (5 = Imported) that seeds FSRS stability and difficulty directly.
pub const GRADE_DELETED: u8 = 0;
pub const GRADE_AGAIN: u8 = 1;
pub const GRADE_GOOD: u8 = 3;
pub const GRADE_IMPORTED: u8 = 5;

pub const MS_PER_DAY: u64 = 86_400_000;
/// Study day rolls over at 03:00 UTC (04:00 CET / 05:00 CEST), so late-night study stays on the same day.
pub const DAY_ROLLOVER_MS: u64 = 3 * 3_600_000;
/// Short delay (ms) before a failed card is eligible to reappear within the same session.
pub const RELEARN_DELAY_MS: u64 = 60_000;
/// Horizon choices (days) for the SRS forecast and review accuracy charts.
pub const CHART_DAY_OPTIONS: [usize; 3] = [7, 15, 30];
pub const DEFAULT_CHART_DAYS: usize = 15;

/// Sanitize a stored or synced SRS chart horizon to one of [`CHART_DAY_OPTIONS`].
pub fn sanitize_chart_days(days: usize) -> usize {
    if CHART_DAY_OPTIONS.contains(&days) { days } else { DEFAULT_CHART_DAYS }
}

/// Study day index for a UTC timestamp in milliseconds.
pub fn study_day(ms: u64) -> u64 {
    ms.saturating_sub(DAY_ROLLOVER_MS) / MS_PER_DAY
}

/// Synced SRS settings (retention target, daily review budget, hard new cap, and adapted damping).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SrsSettings {
    /// Target recall probability when scheduling reviews (default 0.85 for reading reinforcement).
    pub target_retention: f64,
    /// Target daily total review budget (default 250).
    pub daily_budget: usize,
    /// Hard upper bound on new cards introduced in a single day (default 40).
    pub max_new_per_day: usize,
    /// Damping factor (approximate near-term reviews generated per new card, adapted weekly).
    pub alpha: f64,
    /// Last study day when live `alpha` adaptation ran (0 before the first adaptation).
    pub alpha_day: u64,
    /// Show the kanji spelling on the front of flashcards whenever the book uses one, instead of whichever
    /// spelling is most frequent in the book (default `true`).
    pub prefer_kanji_front: bool,
    /// When showing kanji on the front of a flashcard and the book uses multiple kanji spellings for that word,
    /// show all of them on separate lines (most frequent at the top, ties by first appearance; default `true`).
    pub show_all_kanji_front: bool,
    /// Swipe down to go back in flashcard review history (and up toward current); false reverses it (default `true`).
    pub history_swipe_down: bool,
}

impl Default for SrsSettings {
    fn default() -> Self {
        Self {
            target_retention: 0.85,
            daily_budget: 250,
            max_new_per_day: 40,
            alpha: 6.5,
            alpha_day: 0,
            prefer_kanji_front: true,
            show_all_kanji_front: true,
            history_swipe_down: true,
        }
    }
}

impl SrsSettings {
    pub fn clamped(self) -> Self {
        Self {
            target_retention: self.target_retention.clamp(0.70, 0.95),
            daily_budget: self.daily_budget.clamp(50, 500),
            max_new_per_day: self.max_new_per_day.clamp(5, 100),
            alpha: self.alpha.clamp(3.0, 12.0),
            alpha_day: self.alpha_day,
            prefer_kanji_front: self.prefer_kanji_front,
            show_all_kanji_front: self.show_all_kanji_front,
            history_swipe_down: self.history_swipe_down,
        }
    }
}

/// One review event in the append-only / overwritable time series (`reviews.jsonl`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewEvent {
    /// Original review timestamp in milliseconds since 1970-01-01 UTC.
    /// Together with `w`, uniquely identifies the event.
    pub t: u64,
    /// Canonical word key (`ParsedWord::key()`).
    pub w: String,
    /// Grade (`1` = Again/Wrong, `3` = Good/Correct, `0` = Deleted, `5` = Imported).
    pub g: u8,
    /// Modification timestamp (ms) when overwritten via history navigation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub m: Option<u64>,
    /// Source book SHA-256 hash when first reviewed (for context lookup).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub b: Option<String>,
    /// Source chapter position (0-based) when first reviewed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub c: Option<usize>,
    /// Seeded FSRS stability in days (only for `GRADE_IMPORTED`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s: Option<f64>,
    /// Seeded FSRS difficulty in `1.0..=10.0` (only for `GRADE_IMPORTED`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub d: Option<f64>,
}

impl ReviewEvent {
    pub fn effective_modified(&self) -> u64 {
        self.m.unwrap_or(self.t)
    }

    /// Deterministic tie-breaker when two versions of `(t, w)` share the same `effective_modified`.
    fn wins_tie_over(&self, other: &Self) -> bool {
        (self.g, &self.b, self.c, self.s.map(f64::to_bits), self.d.map(f64::to_bits))
            > (other.g, &other.b, other.c, other.s.map(f64::to_bits), other.d.map(f64::to_bits))
    }
}

/// Summary of decoding a `reviews.jsonl` file.
#[derive(Debug, Clone, Default)]
pub struct DecodeReport {
    pub events: Vec<ReviewEvent>,
    pub parsed_lines: usize,
    pub skipped_lines: usize,
}

/// Encode events as newline-delimited JSON, sorted by `(t, w)`.
pub fn encode_jsonl(events: &[ReviewEvent]) -> Vec<u8> {
    let normalized = merge_reviews(events, &[]);
    let mut out = String::new();
    for event in &normalized {
        if let Ok(line) = serde_json::to_string(event) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out.into_bytes()
}

/// Decode newline-delimited JSON, counting valid and skipped non-empty lines and normalizing via `merge_reviews`.
pub fn decode_jsonl_report(bytes: &[u8]) -> DecodeReport {
    let text = String::from_utf8_lossy(bytes);
    let mut parsed = Vec::new();
    let mut parsed_lines = 0;
    let mut skipped_lines = 0;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(event) = serde_json::from_str::<ReviewEvent>(trimmed) {
            parsed.push(event);
            parsed_lines += 1;
        } else {
            skipped_lines += 1;
        }
    }
    DecodeReport {
        events: merge_reviews(&parsed, &[]),
        parsed_lines,
        skipped_lines,
    }
}

/// Decode newline-delimited JSON, skipping blank or malformed lines and normalizing via `merge_reviews`.
pub fn decode_jsonl(bytes: &[u8]) -> Vec<ReviewEvent> {
    decode_jsonl_report(bytes).events
}

/// Conflict-free merge of two review logs: deduplicates by `(t, w)`, keeping the event with the
/// newest `effective_modified()` (with a deterministic tie-breaker), and sorts by `(t, w)`.
pub fn merge_reviews(a: &[ReviewEvent], b: &[ReviewEvent]) -> Vec<ReviewEvent> {
    let mut map: BTreeMap<(u64, String), ReviewEvent> = BTreeMap::new();
    for event in a.iter().chain(b.iter()) {
        let key = (event.t, event.w.clone());
        match map.get_mut(&key) {
            Some(existing) => {
                let cmp = event.effective_modified().cmp(&existing.effective_modified());
                if cmp.is_gt() || (cmp.is_eq() && event.wins_tie_over(existing)) {
                    *existing = event.clone();
                }
            }
            None => {
                map.insert(key, event.clone());
            }
        }
    }
    map.into_values().collect()
}

/// Overwrite the grade of an existing review event identified by `(t, word)`, stamping `m` so the
/// update wins across synced devices. Returns `true` if the event was found and modified.
pub fn overwrite_review(log: &mut [ReviewEvent], t: u64, word: &str, new_grade: u8, now_ms: u64) -> bool {
    let Some(event) = log.iter_mut().find(|e| e.t == t && e.w == word) else {
        return false;
    };
    let prev = event.effective_modified();
    event.g = new_grade;
    event.m = Some(crate::state::stamp_at(now_ms, prev));
    true
}

/// Reconstructed FSRS-6 state of one vocabulary item.
#[derive(Debug, Clone, PartialEq)]
pub struct CardState {
    pub s: f64,
    pub d: f64,
    pub reps: u32,
    pub first_day: u64,
    pub last_review_ms: u64,
    pub last_day: u64,
    pub interval_days: f64,
    pub due_day: u64,
    pub relearning: bool,
    pub relearn_due_ms: u64,
    /// True once the card has been graded Correct at least once.
    pub ever_correct: bool,
    pub source_book: Option<String>,
    pub source_chapter: Option<usize>,
}

fn decay_factor(w20: f64) -> f64 {
    0.9_f64.powf(-1.0 / w20) - 1.0
}

fn retrievability(elapsed_days: f64, stability: f64, w20: f64) -> f64 {
    let factor = decay_factor(w20);
    (1.0 + factor * (elapsed_days / stability.max(0.01))).powf(-w20)
}

fn next_interval(r_target: f64, stability: f64, w20: f64) -> f64 {
    let factor = decay_factor(w20);
    (stability / factor) * (r_target.powf(-1.0 / w20) - 1.0)
}

fn init_stability(grade: u8, w: &[f64; 21]) -> f64 {
    let idx = (grade as usize).saturating_sub(1).min(3);
    w[idx].max(0.01)
}

fn init_difficulty(grade: u8, w: &[f64; 21]) -> f64 {
    (w[4] - (w[5] * (f64::from(grade) - 1.0)).exp() + 1.0).clamp(1.0, 10.0)
}

fn next_difficulty(d: f64, grade: u8, w: &[f64; 21]) -> f64 {
    let delta_d = -w[6] * (f64::from(grade) - 3.0);
    let d_prime = d + delta_d * ((10.0 - d) / 9.0);
    (w[7] * init_difficulty(4, w) + (1.0 - w[7]) * d_prime).clamp(1.0, 10.0)
}

fn same_day_stability(s: f64, grade: u8, w: &[f64; 21]) -> f64 {
    let s_new = s * (w[17] * (f64::from(grade) - 3.0 + w[18])).exp() * s.powf(-w[19]);
    if grade >= 3 {
        s_new.max(s).max(0.01)
    } else {
        s_new.max(0.01)
    }
}

fn lapse_stability(d: f64, s: f64, r: f64, w: &[f64; 21]) -> f64 {
    let s_lapse = w[11] * d.powf(-w[12]) * ((s + 1.0).powf(w[13]) - 1.0) * (w[14] * (1.0 - r)).exp();
    s_lapse.min(s * (w[17] * w[18]).exp()).max(0.01)
}

fn recall_stability(d: f64, s: f64, r: f64, grade: u8, w: &[f64; 21]) -> f64 {
    let h = if grade == 2 { w[15] } else { 1.0 };
    let b = if grade == 4 { w[16] } else { 1.0 };
    let mult = 1.0 + w[8].exp() * (11.0 - d) * s.powf(-w[9]) * ((w[10] * (1.0 - r)).exp() - 1.0) * h * b;
    (s * mult).max(0.01)
}

/// Deterministic ±5% fuzz seeded from `(word, timestamp_ms)` via FNV-1a so replays always agree.
fn fuzz_interval(days: f64, word: &str, t_ms: u64) -> f64 {
    if days < 3.0 {
        return days;
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in word.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    for byte in t_ms.to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    // Map to [-1.0, 1.0]
    let unit = ((hash >> 11) as f64) / ((1u64 << 53) as f64);
    let factor = 0.95 + 0.10 * unit;
    (days * factor).round().max(2.0)
}

#[allow(clippy::too_many_arguments)]
fn step_card(
    prev: Option<&CardState>,
    word: &str,
    grade: u8,
    event_ms: u64,
    r_target: f64,
    book: Option<&str>,
    chapter: Option<usize>,
    seed_s: Option<f64>,
    seed_d: Option<f64>,
) -> CardState {
    let w = &DEFAULT_WEIGHTS;
    let event_day = study_day(event_ms);
    if grade == GRADE_IMPORTED {
        let s = seed_s.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(w[2]).max(0.01);
        let d = seed_d.filter(|v| v.is_finite()).unwrap_or(5.0).clamp(1.0, 10.0);
        let days = next_interval(r_target, s, w[20]).round().max(1.0);
        let (reps, first_day, source_book, source_chapter) = match prev {
            None => (1, event_day, book.map(str::to_string), chapter),
            Some(st) => (
                st.reps + 1,
                st.first_day,
                st.source_book.clone().or_else(|| book.map(str::to_string)),
                st.source_chapter.or(chapter),
            ),
        };
        let ever_correct = prev.is_some_and(|st| st.ever_correct) || s >= 0.5;
        return CardState {
            s,
            d,
            reps,
            first_day,
            last_review_ms: event_ms,
            last_day: event_day,
            interval_days: days,
            due_day: event_day + days as u64,
            relearning: false,
            relearn_due_ms: 0,
            ever_correct,
            source_book,
            source_chapter,
        };
    }
    let grade = grade.clamp(1, 4);
    let (s, d, reps, first_day, source_book, source_chapter) = match prev {
        None => (
            init_stability(grade, w),
            init_difficulty(grade, w),
            1,
            event_day,
            book.map(str::to_string),
            chapter,
        ),
        Some(state) => {
            let delta_days = event_day.saturating_sub(state.last_day);
            let d_new = next_difficulty(state.d, grade, w);
            let s_new = if delta_days == 0 {
                same_day_stability(state.s, grade, w)
            } else {
                let r = retrievability(delta_days as f64, state.s, w[20]);
                if grade == 1 {
                    lapse_stability(d_new, state.s, r, w)
                } else {
                    recall_stability(d_new, state.s, r, grade, w)
                }
            };
            let source_book = state.source_book.clone().or_else(|| book.map(str::to_string));
            let source_chapter = state.source_chapter.or(chapter);
            (s_new, d_new, state.reps + 1, state.first_day, source_book, source_chapter)
        }
    };

    let ever_correct = prev.is_some_and(|s| s.ever_correct) || grade != GRADE_AGAIN;

    if grade == GRADE_AGAIN {
        CardState {
            s,
            d,
            reps,
            first_day,
            last_review_ms: event_ms,
            last_day: event_day,
            interval_days: 1.0,
            due_day: event_day,
            relearning: true,
            relearn_due_ms: event_ms.saturating_add(RELEARN_DELAY_MS),
            ever_correct,
            source_book,
            source_chapter,
        }
    } else {
        let raw = next_interval(r_target, s, w[20]).round().max(1.0);
        let days = fuzz_interval(raw, word, event_ms);
        CardState {
            s,
            d,
            reps,
            first_day,
            last_review_ms: event_ms,
            last_day: event_day,
            interval_days: days,
            due_day: event_day + days as u64,
            relearning: false,
            relearn_due_ms: 0,
            ever_correct,
            source_book,
            source_chapter,
        }
    }
}

/// Words permanently deleted from the SRS deck (any event with [`GRADE_DELETED`]).
pub fn deleted_words(events: &[ReviewEvent]) -> HashSet<String> {
    events.iter().filter(|e| e.g == GRADE_DELETED).map(|e| e.w.clone()).collect()
}

/// Replay a review log (sorted by `(t, w)`) to compute the current FSRS-6 state of every word.
/// Words with a [`GRADE_DELETED`] tombstone are omitted completely.
pub fn replay(events: &[ReviewEvent], settings: &SrsSettings) -> HashMap<String, CardState> {
    let settings = settings.clamped();
    let deleted = deleted_words(events);
    let mut ordered: Vec<&ReviewEvent> = events.iter().filter(|e| !deleted.contains(&e.w)).collect();
    ordered.sort_by(|a, b| a.t.cmp(&b.t).then_with(|| a.w.cmp(&b.w)));
    let mut states: HashMap<String, CardState> = HashMap::new();
    for event in ordered {
        let next = step_card(
            states.get(&event.w),
            &event.w,
            event.g,
            event.t,
            settings.target_retention,
            event.b.as_deref(),
            event.c,
            event.s,
            event.d,
        );
        states.insert(event.w.clone(), next);
    }
    states
}

/// Human-readable preview of the next scheduled interval if `card` is graded `grade` right now.
pub fn preview_next_interval(card: Option<&CardState>, word: &str, grade: u8, now_ms: u64, settings: &SrsSettings) -> String {
    if grade == GRADE_AGAIN {
        return "again soon".to_string();
    }
    let settings = settings.clamped();
    let next = step_card(card, word, grade, now_ms, settings.target_retention, None, None, None, None);
    let days = next.interval_days.round() as u64;
    if days <= 1 {
        "1 day".to_string()
    } else if days < 30 {
        format!("{days} days")
    } else if days < 365 {
        let months = days as f64 / 30.0;
        format!("{months:.1} mo")
    } else {
        let years = days as f64 / 365.0;
        format!("{years:.1} yr")
    }
}

/// Instantaneous projected daily review load from cards introduced before `today`,
/// keeping today's new-card quota stable mid-session.
pub fn start_of_day_load(states: &HashMap<String, CardState>, today: u64, r_target: f64) -> f64 {
    let lapse_mult = 1.0 + (1.0 - r_target.clamp(0.70, 0.95));
    let sum: f64 = states
        .values()
        .filter(|c| c.first_day < today)
        .map(|c| 1.0 / c.interval_days.max(1.0))
        .sum();
    lapse_mult * sum
}

/// Total new cards allowed for `today` under the damped feedback controller.
pub fn daily_new_quota(states: &HashMap<String, CardState>, today: u64, settings: &SrsSettings) -> usize {
    let settings = settings.clamped();
    let load = start_of_day_load(states, today, settings.target_retention);
    let raw = ((settings.daily_budget as f64 - load) / settings.alpha).floor();
    raw.clamp(0.0, settings.max_new_per_day as f64) as usize
}

/// Number of words whose first review occurred on `today`.
pub fn new_introduced_today(states: &HashMap<String, CardState>, today: u64) -> usize {
    states.values().filter(|c| c.first_day == today).count()
}

/// Count incoming due reviews for each day in `today .. today + days`.
/// Index `0` is today (including overdue and currently relearning cards);
/// index `k` (`1..days`) counts non-relearning cards with `due_day == today + k`.
pub fn incoming_reviews_by_day(states: &HashMap<String, CardState>, today: u64, days: usize) -> Vec<usize> {
    let mut counts = vec![0; days];
    if days == 0 {
        return counts;
    }
    for card in states.values() {
        if card.relearning || card.due_day <= today {
            counts[0] += 1;
        } else if let Ok(offset) = usize::try_from(card.due_day - today) {
            if offset < days {
                counts[offset] += 1;
            }
        }
    }
    counts
}

/// Scheduled and FSRS-6 projected incoming reviews for one future day (`today + offset`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ForecastDay {
    /// Cards already scheduled as due on this day (index 0 includes overdue and relearning cards).
    pub scheduled: usize,
    /// Projected total due review cards on this day (always `>= scheduled`), including recurring
    /// follow-ups from earlier days in the window and follow-ups of newly introduced cards.
    pub projected_reviews: usize,
    /// Projected new cards introduced on this day by the damped daily quota.
    pub projected_new: usize,
    /// Projected total effective reviews/swipes on this day (always `>= projected_total()`),
    /// including expected same-day re-learning retries of failed due and new cards.
    pub projected_swipes: usize,
}

impl ForecastDay {
    /// Total projected unique cards for the day (`projected_reviews + projected_new`).
    pub fn projected_total(&self) -> usize {
        self.projected_reviews + self.projected_new
    }

    /// Projected recurring review cards above what is already scheduled (`projected_reviews - scheduled`).
    pub fn projected_recurring(&self) -> usize {
        self.projected_reviews.saturating_sub(self.scheduled)
    }

    /// Projected same-day re-learning swipes above unique cards (`projected_swipes - projected_total`).
    pub fn projected_relearn(&self) -> usize {
        self.projected_swipes.saturating_sub(self.projected_total())
    }
}

#[derive(Clone, Copy)]
struct SimCard {
    s: f64,
    d: f64,
    first_day: u64,
    last_day: u64,
    interval_days: f64,
    due_day: u64,
    relearning: bool,
}

fn sim_rand_unit(rng: &mut u64) -> f64 {
    let mut x = *rng;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *rng = x;
    ((x >> 11) as f64) / ((1u64 << 53) as f64)
}

fn sim_fuzz_interval(raw_days: f64, rng: &mut u64) -> f64 {
    if raw_days < 3.0 {
        raw_days
    } else {
        (raw_days * (0.95 + 0.10 * sim_rand_unit(rng))).round().max(2.0)
    }
}

fn sim_relearn_swipes(rng: &mut u64) -> usize {
    let mut tries = 1usize;
    while tries < 5 && sim_rand_unit(rng) >= 0.80 {
        tries += 1;
    }
    tries
}

/// Forward-simulate FSRS-6 reviews and the damped daily new-card controller over `today .. today + days`
/// to predict both already-scheduled reviews and steady-state recurring/new workload.
pub fn forecast_incoming_reviews(
    states: &HashMap<String, CardState>,
    today: u64,
    days: usize,
    settings: &SrsSettings,
    available_new: usize,
) -> Vec<ForecastDay> {
    if days == 0 {
        return Vec::new();
    }
    let scheduled = incoming_reviews_by_day(states, today, days);
    if states.is_empty() && available_new == 0 {
        return vec![ForecastDay::default(); days];
    }

    let settings = settings.clamped();
    let w = &DEFAULT_WEIGHTS;
    let end_day = today.saturating_add(days as u64);
    let lapse_mult = 1.0 + (1.0 - settings.target_retention);
    let introduced_today = new_introduced_today(states, today);

    let mut base_active = Vec::new();
    let mut static_inv_before_today = 0.0_f64;
    let mut static_inv_from_today = 0.0_f64;

    for c in states.values() {
        if c.relearning || c.due_day < end_day {
            base_active.push(SimCard {
                s: c.s,
                d: c.d,
                first_day: c.first_day,
                last_day: c.last_day,
                interval_days: c.interval_days,
                due_day: c.due_day,
                relearning: c.relearning,
            });
        } else {
            let inv = 1.0 / c.interval_days.max(1.0);
            if c.first_day < today {
                static_inv_before_today += inv;
            } else {
                static_inv_from_today += inv;
            }
        }
    }

    base_active.sort_by(|a, b| {
        a.due_day
            .cmp(&b.due_day)
            .then_with(|| a.last_day.cmp(&b.last_day))
            .then_with(|| a.first_day.cmp(&b.first_day))
            .then_with(|| a.relearning.cmp(&b.relearning))
            .then_with(|| a.s.to_bits().cmp(&b.s.to_bits()))
            .then_with(|| a.d.to_bits().cmp(&b.d.to_bits()))
    });

    const TRIALS: usize = 16;
    let mut sum_reviews = vec![0usize; days];
    let mut sum_new = vec![0usize; days];
    let mut sum_swipes = vec![0usize; days];

    for trial in 0..TRIALS {
        let mut rng = (0x9E37_79B9_7F4A_7C15_u64
            ^ today.wrapping_mul(0xBF58_476D_1CE4_E5B9)
            ^ ((trial as u64 + 1).wrapping_mul(0x94D0_49BB_1331_11EB))
            ^ (states.len() as u64))
            | 1;
        let mut active = base_active.clone();
        let mut remaining_new = available_new;

        for k in 0..days {
            let day = today + k as u64;
            let static_inv = static_inv_before_today + if day > today { static_inv_from_today } else { 0.0 };
            let dyn_inv: f64 = active
                .iter()
                .filter(|c| c.first_day < day)
                .map(|c| 1.0 / c.interval_days.max(1.0))
                .sum();
            let load = lapse_mult * (static_inv + dyn_inv);
            let raw_quota = ((settings.daily_budget as f64 - load) / settings.alpha)
                .floor()
                .clamp(0.0, settings.max_new_per_day as f64) as usize;
            let new_quota = if k == 0 {
                raw_quota.saturating_sub(introduced_today)
            } else {
                raw_quota
            }
            .min(remaining_new);

            let mut due_cnt = 0usize;
            let mut swipes_cnt = 0usize;
            for c in &mut active {
                if c.relearning || c.due_day <= day {
                    due_cnt += 1;
                    if c.relearning {
                        swipes_cnt += sim_relearn_swipes(&mut rng);
                        c.d = next_difficulty(c.d, GRADE_GOOD, w);
                        c.s = same_day_stability(c.s, GRADE_GOOD, w);
                    } else {
                        let elapsed = day.saturating_sub(c.last_day).max(1) as f64;
                        let r = retrievability(elapsed, c.s, w[20]);
                        if sim_rand_unit(&mut rng) < r {
                            swipes_cnt += 1;
                            c.d = next_difficulty(c.d, GRADE_GOOD, w);
                            c.s = recall_stability(c.d, c.s, r, GRADE_GOOD, w);
                        } else {
                            swipes_cnt += 1 + sim_relearn_swipes(&mut rng);
                            c.d = next_difficulty(c.d, GRADE_AGAIN, w);
                            c.s = lapse_stability(c.d, c.s, r, w);
                            c.d = next_difficulty(c.d, GRADE_GOOD, w);
                            c.s = same_day_stability(c.s, GRADE_GOOD, w);
                        }
                    }
                    let raw = next_interval(settings.target_retention, c.s, w[20]).round().max(1.0);
                    let ivl = sim_fuzz_interval(raw, &mut rng);
                    c.last_day = day;
                    c.interval_days = ivl;
                    c.due_day = day + ivl as u64;
                    c.relearning = false;
                }
            }

            remaining_new -= new_quota;
            for _ in 0..new_quota {
                let (s, d) = if sim_rand_unit(&mut rng) < 0.25 {
                    swipes_cnt += 1;
                    (init_stability(GRADE_GOOD, w), init_difficulty(GRADE_GOOD, w))
                } else {
                    swipes_cnt += 1 + sim_relearn_swipes(&mut rng);
                    let s0 = init_stability(GRADE_AGAIN, w);
                    let d0 = init_difficulty(GRADE_AGAIN, w);
                    let d1 = next_difficulty(d0, GRADE_GOOD, w);
                    let s1 = same_day_stability(s0, GRADE_GOOD, w);
                    (s1, d1)
                };
                let raw = next_interval(settings.target_retention, s, w[20]).round().max(1.0);
                let ivl = sim_fuzz_interval(raw, &mut rng);
                active.push(SimCard {
                    s,
                    d,
                    first_day: day,
                    last_day: day,
                    interval_days: ivl,
                    due_day: day + ivl as u64,
                    relearning: false,
                });
            }

            sum_reviews[k] += due_cnt;
            sum_new[k] += new_quota;
            sum_swipes[k] += swipes_cnt;
        }
    }

    (0..days)
        .map(|k| {
            let projected_reviews = ((sum_reviews[k] as f64 / TRIALS as f64).round() as usize).max(scheduled[k]);
            let projected_new = (sum_new[k] as f64 / TRIALS as f64).round() as usize;
            let projected_total = projected_reviews + projected_new;
            let projected_swipes = ((sum_swipes[k] as f64 / TRIALS as f64).round() as usize).max(projected_total);
            ForecastDay { scheduled: scheduled[k], projected_reviews, projected_new, projected_swipes }
        })
        .collect()
}

/// Daily SRS review accuracy summary for one study day.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DailyReviewAccuracy {
    /// Study day index (`study_day(t)`).
    pub day: u64,
    /// Distinct cards answered correctly (`g != GRADE_AGAIN`) on their first review that day.
    pub first_try_correct: usize,
    /// Distinct cards reviewed that day (excluding same-day re-learning retries).
    pub unique_cards: usize,
    /// Total real review events that day (including re-learning retries of failed cards).
    pub total_reviews: usize,
}

impl DailyReviewAccuracy {
    /// First-try review accuracy in `0.0..=1.0`, or `None` if no cards were reviewed that day.
    pub fn review_accuracy(&self) -> Option<f64> {
        (self.unique_cards > 0).then(|| self.first_try_correct as f64 / self.unique_cards as f64)
    }

    /// Effective accuracy in `0.0..=1.0` (`first_try_correct / total_reviews`), or `None` if no reviews occurred.
    pub fn effective_accuracy(&self) -> Option<f64> {
        (self.total_reviews > 0).then(|| self.first_try_correct as f64 / self.total_reviews as f64)
    }
}

/// Compute daily first-try review accuracy and effective accuracy over the past `days` study days ending at `today`.
/// Returns entries ordered chronologically from oldest day (`today - (days - 1)`) to `today`.
pub fn daily_review_accuracy(events: &[ReviewEvent], today: u64, days: usize) -> Vec<DailyReviewAccuracy> {
    if days == 0 {
        return Vec::new();
    }
    let start_day = today.saturating_sub((days - 1) as u64);
    let len = (today - start_day + 1) as usize;
    let mut total_reviews = vec![0usize; len];
    let mut first_by_word: Vec<HashMap<&str, (u64, u8)>> = vec![HashMap::new(); len];

    for event in events {
        if event.g == GRADE_DELETED || event.g == GRADE_IMPORTED {
            continue;
        }
        let day = study_day(event.t);
        if day < start_day || day > today {
            continue;
        }
        let idx = (day - start_day) as usize;
        total_reviews[idx] += 1;
        first_by_word[idx]
            .entry(event.w.as_str())
            .and_modify(|(first_t, first_g)| {
                if event.t < *first_t {
                    *first_t = event.t;
                    *first_g = event.g;
                }
            })
            .or_insert((event.t, event.g));
    }

    (0..len)
        .map(|i| {
            let first_try_correct = first_by_word[i].values().filter(|&&(_, g)| g != GRADE_AGAIN).count();
            DailyReviewAccuracy {
                day: start_day + i as u64,
                first_try_correct,
                unique_cards: first_by_word[i].len(),
                total_reviews: total_reviews[i],
            }
        })
        .collect()
}

/// Short calendar date (e.g., `"Dec 9"`) for a Unix study day index (`day = 0` is 1970-01-01),
/// using Howard Hinnant's civil-from-days algorithm.
pub fn format_study_day_short(day: u64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let z = day as i64 + 719_468;
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let month = MONTHS.get((m - 1) as usize).copied().unwrap_or("?");
    format!("{month} {d}")
}

/// Weekly live adaptation of `settings.alpha` using rolling 7-day actual review counts.
/// Returns `true` if `settings` changed.
pub fn adapt_alpha_if_due(events: &[ReviewEvent], today: u64, settings: &mut SrsSettings) -> bool {
    let is_real_review = |e: &&ReviewEvent| e.g != GRADE_DELETED && e.g != GRADE_IMPORTED;
    let Some(earliest) = events.iter().filter(is_real_review).map(|e| study_day(e.t)).min() else {
        return false;
    };
    if today < earliest.saturating_add(7) {
        return false;
    }
    if settings.alpha_day > 0 && today < settings.alpha_day.saturating_add(7) {
        return false;
    }
    let window_start = today - 7;
    let count = events
        .iter()
        .filter(|e| {
            let d = study_day(e.t);
            is_real_review(e) && d >= window_start && d < today
        })
        .count();
    // Skip inactive weeks so taking a break does not artificially deflate alpha
    if count == 0 {
        return false;
    }
    let avg_7d = count as f64 / 7.0;
    let budget = settings.daily_budget.max(1) as f64;
    let eta = 0.15;
    *settings = settings.clamped();
    settings.alpha = (settings.alpha * (1.0 + eta * (avg_7d - budget) / budget)).clamp(3.0, 12.0);
    settings.alpha_day = today;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day_ms(day: u64, hour_utc: u64) -> u64 {
        day * MS_PER_DAY + hour_utc * 3_600_000
    }

    fn rev(t: u64, w: &str, g: u8) -> ReviewEvent {
        ReviewEvent { t, w: w.into(), g, m: None, b: None, c: None, s: None, d: None }
    }

    #[test]
    fn study_day_rolls_over_at_3am_utc() {
        // Day 10 at 23:00 UTC and Day 11 at 02:30 UTC belong to the same study day
        let late = day_ms(10, 23);
        let after_midnight = day_ms(11, 2);
        assert_eq!(study_day(late), study_day(after_midnight));
        // 04:00 UTC on Day 11 is the next study day
        let morning = day_ms(11, 4);
        assert_eq!(study_day(morning), study_day(late) + 1);
    }

    #[test]
    fn fsrs_first_recall_lapse_and_same_day_update() {
        let settings = SrsSettings::default();
        let t0 = day_ms(100, 10);
        let t1 = day_ms(102, 10);
        let t1_same = day_ms(102, 11);
        let t2 = day_ms(108, 10);

        // First review Good
        let log = vec![rev(t0, "猫", GRADE_GOOD)];
        let states = replay(&log, &settings);
        let c0 = &states["猫"];
        assert!((c0.s - DEFAULT_WEIGHTS[2]).abs() < 1e-9);
        assert!(!c0.relearning);
        assert!(c0.interval_days >= 1.0);

        // Multi-day recall grows stability
        let mut log2 = log.clone();
        log2.push(rev(t1, "猫", GRADE_GOOD));
        let c1 = &replay(&log2, &settings)["猫"];
        assert!(c1.s > c0.s, "stability should grow on recall: {} vs {}", c1.s, c0.s);
        assert!(!c1.relearning);

        // Same-day Good keeps stability >= previous
        let mut log_same = log2.clone();
        log_same.push(rev(t1_same, "猫", GRADE_GOOD));
        let c_same = &replay(&log_same, &settings)["猫"];
        assert!(c_same.s >= c1.s);

        // Multi-day lapse sets relearning and reduces stability
        let mut log_lapse = log2;
        log_lapse.push(rev(t2, "猫", GRADE_AGAIN));
        let c_lapse = &replay(&log_lapse, &settings)["猫"];
        assert!(c_lapse.relearning);
        assert!(c_lapse.s < c1.s);
        assert_eq!(c_lapse.due_day, study_day(t2));
        assert_eq!(c_lapse.relearn_due_ms, t2 + RELEARN_DELAY_MS);
    }

    #[test]
    fn jsonl_roundtrip_and_conflict_free_merge_with_overwrite() {
        let a = vec![
            ReviewEvent { t: 1000, w: "猫".into(), g: GRADE_AGAIN, m: None, b: Some("hash1".into()), c: Some(0), s: None, d: None },
            rev(2000, "犬", GRADE_GOOD),
        ];
        let b = vec![
            ReviewEvent { t: 1000, w: "猫".into(), g: GRADE_GOOD, m: Some(5000), b: Some("hash1".into()), c: Some(0), s: None, d: None },
            rev(3000, "鳥", GRADE_GOOD),
        ];
        let ab = merge_reviews(&a, &b);
        let ba = merge_reviews(&b, &a);
        assert_eq!(ab, ba);
        assert_eq!(ab.len(), 3);
        assert_eq!(ab[0].g, GRADE_GOOD);
        assert_eq!(ab[0].m, Some(5000));

        let encoded = encode_jsonl(&ab);
        let decoded = decode_jsonl(&encoded);
        assert_eq!(decoded, ab);

        let mut log = a;
        assert!(overwrite_review(&mut log, 1000, "猫", GRADE_GOOD, 4000));
        assert_eq!(log[0].g, GRADE_GOOD);
        assert_eq!(log[0].m, Some(4000));
        assert!(!overwrite_review(&mut log, 9999, "猫", GRADE_GOOD, 4000));
    }

    #[test]
    fn damped_quota_is_stable_today_and_adapts_to_deck_load() {
        let settings = SrsSettings::default();
        let today = 200;
        let mut states = HashMap::new();
        // Empty deck gives max_new_per_day (floor(250/6.5) = 38 <= 40)
        assert_eq!(daily_new_quota(&states, today, &settings), 38);

        // Introducing cards today does not change today's quota mid-session
        states.insert(
            "今日".into(),
            CardState {
                s: 2.3,
                d: 5.0,
                reps: 1,
                first_day: today,
                last_review_ms: day_ms(today, 10),
                last_day: today,
                interval_days: 1.0,
                due_day: today + 1,
                relearning: false,
                relearn_due_ms: 0,
                ever_correct: true,
                source_book: None,
                source_chapter: None,
            },
        );
        assert_eq!(daily_new_quota(&states, today, &settings), 38);
        assert_eq!(new_introduced_today(&states, today), 1);

        // Active deck from prior days with high instantaneous load reduces quota
        for i in 0..100 {
            states.insert(
                format!("w{i}"),
                CardState {
                    s: 2.3,
                    d: 5.0,
                    reps: 1,
                    first_day: today - 1,
                    last_review_ms: day_ms(today - 1, 10),
                    last_day: today - 1,
                    interval_days: 1.0,
                    due_day: today,
                    relearning: false,
                    relearn_due_ms: 0,
                    ever_correct: true,
                    source_book: None,
                    source_chapter: None,
                },
            );
        }
        assert!(daily_new_quota(&states, today, &settings) < 38);
    }

    #[test]
    fn weekly_alpha_adaptation_adjusts_and_skips_inactive_weeks() {
        let mut settings = SrsSettings::default();
        let start_day = 100;
        // Inactive week: nothing in [100..107)
        let early = vec![rev(day_ms(start_day, 10), "猫", GRADE_GOOD)];
        assert!(!adapt_alpha_if_due(&early, start_day + 14, &mut settings));

        // Heavy week (> 250/day average): alpha increases
        let mut heavy = Vec::new();
        for d in 0..7 {
            for i in 0..300 {
                heavy.push(rev(day_ms(start_day + d, 10) + i, &format!("w{i}"), GRADE_GOOD));
            }
        }
        let before = settings.alpha;
        assert!(adapt_alpha_if_due(&heavy, start_day + 7, &mut settings));
        assert!(settings.alpha > before);
        // Does not run again before another 7 days pass
        assert!(!adapt_alpha_if_due(&heavy, start_day + 8, &mut settings));

        // Light week (< 250/day): alpha decreases
        let mut light_settings = SrsSettings { alpha: 8.0, alpha_day: 0, ..SrsSettings::default() };
        let mut light = Vec::new();
        for d in 0..7 {
            for i in 0..100 {
                light.push(rev(day_ms(start_day + d, 10) + i, &format!("w{i}"), GRADE_GOOD));
            }
        }
        assert!(adapt_alpha_if_due(&light, start_day + 7, &mut light_settings));
        assert!(light_settings.alpha < 8.0);
    }

    #[test]
    fn deleted_tombstone_removes_card_across_replay_sync_and_alpha() {
        let settings = SrsSettings::default();
        let t0 = day_ms(100, 10);
        let t1 = day_ms(102, 10);
        let t2 = day_ms(108, 10);

        let dev_a = vec![
            ReviewEvent { t: t0, w: "猫".into(), g: GRADE_GOOD, m: None, b: Some("h1".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: t1, w: "犬".into(), g: GRADE_AGAIN, m: None, b: Some("h1".into()), c: Some(0), s: None, d: None },
            rev(t2, "猫", GRADE_DELETED),
        ];
        let dev_b = vec![
            ReviewEvent { t: t0, w: "猫".into(), g: GRADE_GOOD, m: None, b: Some("h1".into()), c: Some(0), s: None, d: None },
            ReviewEvent { t: t1 + 500, w: "猫".into(), g: GRADE_GOOD, m: None, b: Some("h1".into()), c: Some(0), s: None, d: None },
        ];

        let merged = merge_reviews(&dev_a, &dev_b);
        let roundtrip = decode_jsonl(&encode_jsonl(&merged));
        assert_eq!(roundtrip, merged);

        let deleted = deleted_words(&roundtrip);
        assert!(deleted.contains("猫"));
        assert!(!deleted.contains("犬"));

        let states = replay(&roundtrip, &settings);
        assert!(!states.contains_key("猫"));
        assert!(states.contains_key("犬"));

        // Tombstones alone do not trigger alpha adaptation
        let mut s = SrsSettings::default();
        let only_deleted = vec![rev(t0, "猫", GRADE_DELETED)];
        assert!(!adapt_alpha_if_due(&only_deleted, 200, &mut s));
    }

    #[test]
    fn ever_correct_tracks_first_good_and_survives_lapses_until_overwritten() {
        let settings = SrsSettings::default();
        let t0 = day_ms(100, 10);
        let t1 = day_ms(100, 11);
        let t2 = day_ms(103, 10);

        // First review Again -> not ever_correct
        let mut log = vec![rev(t0, "猫", GRADE_AGAIN)];
        assert!(!replay(&log, &settings)["猫"].ever_correct);

        // Subsequent Good -> ever_correct becomes true
        log.push(rev(t1, "猫", GRADE_GOOD));
        assert!(replay(&log, &settings)["猫"].ever_correct);

        // Later lapse Again -> ever_correct remains true
        log.push(rev(t2, "猫", GRADE_AGAIN));
        assert!(replay(&log, &settings)["猫"].ever_correct);

        // Overwriting the only Good to Again -> ever_correct reverts to false
        assert!(overwrite_review(&mut log, t1, "猫", GRADE_AGAIN, t2 + 1000));
        assert!(!replay(&log, &settings)["猫"].ever_correct);
    }

    #[test]
    fn imported_seed_preserves_due_day_continues_fsrs_and_skips_alpha() {
        let mut settings = SrsSettings::default();
        let t0 = day_ms(100, 12);
        // Pick stability targeting ~30 days at r=0.85
        let scale = next_interval(settings.target_retention, 1.0, DEFAULT_WEIGHTS[20]);
        let seed_s = (30.0 / scale * 100.0).round() / 100.0;
        let mut log = vec![
            ReviewEvent { t: t0, w: "冒険".into(), g: GRADE_IMPORTED, m: None, b: None, c: None, s: Some(seed_s), d: Some(3.2) },
            ReviewEvent { t: t0 + 1000, w: "魔法".into(), g: GRADE_IMPORTED, m: None, b: None, c: None, s: Some(0.45), d: Some(7.8) },
        ];
        let encoded = encode_jsonl(&log);
        let decoded = decode_jsonl(&encoded);
        assert_eq!(decoded, log);

        let states = replay(&decoded, &settings);
        let c1 = &states["冒険"];
        assert!((c1.s - seed_s).abs() < 1e-9);
        assert!((c1.d - 3.2).abs() < 1e-9);
        assert_eq!(c1.interval_days as u64, 30);
        assert_eq!(c1.due_day, study_day(t0) + 30);
        assert!(!c1.relearning);
        assert!(c1.ever_correct);

        // Lapsed/new imported seed (s < 0.5) has ever_correct == false and 1-day interval
        let c2 = &states["魔法"];
        assert_eq!(c2.interval_days as u64, 1);
        assert_eq!(c2.due_day, study_day(t0) + 1);
        assert!(!c2.ever_correct);

        // Subsequent Good review on 冒険 grows stability cleanly via FSRS-6
        let t1 = day_ms(130, 12);
        log.push(rev(t1, "冒険", GRADE_GOOD));
        let c1_after = &replay(&log, &settings)["冒険"];
        assert!(c1_after.s > c1.s);

        // Subsequent Again review on 冒険 triggers relearning and drops stability
        let mut lapse_log = decoded;
        lapse_log.push(rev(t1, "冒険", GRADE_AGAIN));
        let c1_lapse = &replay(&lapse_log, &settings)["冒険"];
        assert!(c1_lapse.relearning);
        assert!(c1_lapse.s < c1.s);

        // Imported events alone do not trigger alpha adaptation
        let many_imports: Vec<ReviewEvent> = (0..7)
            .flat_map(|d| {
                (0..300).map(move |i| ReviewEvent {
                    t: day_ms(100 + d, 12) + i,
                    w: format!("w{i}"),
                    g: GRADE_IMPORTED,
                    m: None,
                    b: None,
                    c: None,
                    s: Some(10.0),
                    d: Some(5.0),
                })
            })
            .collect();
        assert!(!adapt_alpha_if_due(&many_imports, 107, &mut settings));
    }

    #[test]
    fn decode_jsonl_report_counts_valid_and_skipped_lines() {
        let raw = r#"
{"t":1000,"w":"猫","g":3}

not json
{"t":2000,"w":"犬","g":5,"s":12.5,"d":4.2}
{"broken":true}
"#
        .as_bytes();
        let report = decode_jsonl_report(raw);
        assert_eq!(report.parsed_lines, 2);
        assert_eq!(report.skipped_lines, 2);
        assert_eq!(report.events.len(), 2);
        assert_eq!(report.events[1].g, GRADE_IMPORTED);
        assert_eq!(report.events[1].s, Some(12.5));
    }

    #[test]
    fn incoming_reviews_by_day_buckets_overdue_relearning_and_future_days() {
        let today = 20_796;
        let card = |due_day: u64, relearning: bool| CardState {
            s: 5.0,
            d: 5.0,
            reps: 1,
            first_day: today - 10,
            last_review_ms: day_ms(today - 2, 12),
            last_day: today - 2,
            interval_days: 2.0,
            due_day,
            relearning,
            relearn_due_ms: 0,
            ever_correct: true,
            source_book: None,
            source_chapter: None,
        };
        let mut states = HashMap::new();
        states.insert("overdue".into(), card(today - 3, false));
        states.insert("today".into(), card(today, false));
        // Relearning cards count toward today even if due_day were set later
        states.insert("relearn".into(), card(today + 2, true));
        states.insert("d1_a".into(), card(today + 1, false));
        states.insert("d1_b".into(), card(today + 1, false));
        states.insert("d6".into(), card(today + 6, false));
        states.insert("outside_7d".into(), card(today + 7, false));

        assert!(incoming_reviews_by_day(&states, today, 0).is_empty());
        assert_eq!(incoming_reviews_by_day(&states, today, 7), vec![3, 2, 0, 0, 0, 0, 1]);
        assert_eq!(incoming_reviews_by_day(&states, today, 8), vec![3, 2, 0, 0, 0, 0, 1, 1]);
    }

    #[test]
    fn format_study_day_short_formats_known_dates() {
        assert_eq!(format_study_day_short(0), "Jan 1");
        assert_eq!(format_study_day_short(19_782), "Feb 29");
        assert_eq!(format_study_day_short(20_796), "Dec 9");
    }

    #[test]
    fn preview_next_interval_matches_replayed_fuzzed_interval() {
        let settings = SrsSettings::default();
        let t_prev = day_ms(20_750, 10);
        let t_now = day_ms(20_800, 12);
        let mut log = vec![
            rev(t_prev, "猫", GRADE_GOOD),
            rev(t_prev + 3 * MS_PER_DAY, "猫", GRADE_GOOD),
        ];
        let states_before = replay(&log, &settings);
        let card = &states_before["猫"];

        let preview = preview_next_interval(Some(card), "猫", GRADE_GOOD, t_now, &settings);

        log.push(rev(t_now, "猫", GRADE_GOOD));
        let replayed = &replay(&log, &settings)["猫"];
        let days = replayed.interval_days.round() as u64;
        let expected = if days <= 1 {
            "1 day".to_string()
        } else if days < 30 {
            format!("{days} days")
        } else if days < 365 {
            format!("{:.1} mo", days as f64 / 30.0)
        } else {
            format!("{:.1} yr", days as f64 / 365.0)
        };
        assert_eq!(preview, expected);
    }

    #[test]
    fn daily_review_accuracy_tracks_first_try_and_effective_accuracy() {
        let today = 20_796;
        assert!(daily_review_accuracy(&[], today, 0).is_empty());

        let empty = daily_review_accuracy(&[], today, 5);
        assert_eq!(empty.len(), 5);
        assert_eq!(empty[0].day, today - 4);
        assert_eq!(empty[4].day, today);
        assert!(empty.iter().all(|d| d.unique_cards == 0 && d.review_accuracy().is_none() && d.effective_accuracy().is_none()));

        let d_prev = today - 1;
        let mut log = vec![
            // 2 cards correct on first try on d_prev
            rev(day_ms(d_prev, 10), "猫", GRADE_GOOD),
            rev(day_ms(d_prev, 10) + 1000, "犬", GRADE_GOOD),
            // 1 card failed then re-learned on d_prev
            rev(day_ms(d_prev, 10) + 2000, "鳥", GRADE_AGAIN),
            rev(day_ms(d_prev, 10) + 70_000, "鳥", GRADE_GOOD),
            // 1 card failed twice then passed (submitted unsorted: later Good before earlier Again)
            rev(day_ms(d_prev, 12), "魚", GRADE_GOOD),
            rev(day_ms(d_prev, 10) + 3000, "魚", GRADE_AGAIN),
            rev(day_ms(d_prev, 11), "魚", GRADE_AGAIN),
            // Deleted and imported events are ignored
            rev(day_ms(d_prev, 13), "消", GRADE_DELETED),
            ReviewEvent { t: day_ms(d_prev, 14), w: "入".into(), g: GRADE_IMPORTED, m: None, b: None, c: None, s: Some(5.0), d: Some(4.0) },
            // Study-day rollover: 02:30 UTC on `today` still belongs to `today - 1`; 04:00 UTC belongs to `today`
            rev(day_ms(today, 2) + 1_800_000, "夜", GRADE_GOOD),
            rev(day_ms(today, 4), "朝", GRADE_GOOD),
            // Outside window (older than 3 days, and future day)
            rev(day_ms(today - 3, 12), "昔", GRADE_GOOD),
            rev(day_ms(today + 1, 12), "未来", GRADE_GOOD),
        ];

        let series = daily_review_accuracy(&log, today, 3);
        assert_eq!(series.len(), 3);
        assert_eq!(series[0], DailyReviewAccuracy { day: today - 2, first_try_correct: 0, unique_cards: 0, total_reviews: 0 });

        // On d_prev: 猫, 犬, 夜 = 3 first-try Good; 鳥, 魚 = 2 first-try Again -> 3/5 review accuracy, 3/8 effective
        let prev = series[1];
        assert_eq!(prev.day, d_prev);
        assert_eq!(prev.first_try_correct, 3);
        assert_eq!(prev.unique_cards, 5);
        assert_eq!(prev.total_reviews, 8);
        assert!((prev.review_accuracy().unwrap() - 3.0 / 5.0).abs() < 1e-12);
        assert!((prev.effective_accuracy().unwrap() - 3.0 / 8.0).abs() < 1e-12);

        // On today: 朝 = 1/1
        let cur = series[2];
        assert_eq!(cur.day, today);
        assert_eq!(cur.first_try_correct, 1);
        assert_eq!(cur.unique_cards, 1);
        assert_eq!(cur.total_reviews, 1);
        assert!((cur.review_accuracy().unwrap() - 1.0).abs() < 1e-12);
        assert!((cur.effective_accuracy().unwrap() - 1.0).abs() < 1e-12);

        // Overwriting 鳥's initial Again to Good increases first_try_correct to 4
        assert!(overwrite_review(&mut log, day_ms(d_prev, 10) + 2000, "鳥", GRADE_GOOD, day_ms(today, 5)));
        let updated = daily_review_accuracy(&log, today, 3);
        assert_eq!(updated[1].first_try_correct, 4);
        assert!((updated[1].review_accuracy().unwrap() - 4.0 / 5.0).abs() < 1e-12);
        assert!((updated[1].effective_accuracy().unwrap() - 4.0 / 8.0).abs() < 1e-12);
    }

    #[test]
    fn forecast_incoming_reviews_projects_recurring_and_new_cards() {
        let settings = SrsSettings::default();
        let today = 20_800;

        assert!(forecast_incoming_reviews(&HashMap::new(), today, 0, &settings, 500).is_empty());

        let zero = forecast_incoming_reviews(&HashMap::new(), today, 5, &settings, 0);
        assert_eq!(zero, vec![ForecastDay::default(); 5]);

        // Empty deck with available new cards projects new-card quota + recurring follow-ups
        let from_new = forecast_incoming_reviews(&HashMap::new(), today, 15, &settings, 500);
        assert!(from_new.iter().all(|d| d.scheduled == 0 && d.projected_swipes >= d.projected_total()));
        assert!(from_new[0].projected_new > 0);
        assert!(from_new[0].projected_swipes > from_new[0].projected_total());
        assert!(from_new[1..].iter().any(|d| d.projected_reviews > 0));

        // Respects available_new cap across the window
        let capped = forecast_incoming_reviews(&HashMap::new(), today, 15, &settings, 5);
        assert!(capped.iter().map(|d| d.projected_new).sum::<usize>() <= 5);
        assert!(capped.iter().all(|d| d.projected_swipes >= d.projected_total()));

        // Short-interval active deck generates recurring follow-ups past initial scheduled days
        let mut states = HashMap::new();
        for i in 0..120 {
            states.insert(
                format!("w{i}"),
                CardState {
                    s: 1.0,
                    d: 5.0,
                    reps: 1,
                    first_day: today - 2,
                    last_review_ms: day_ms(today, 10),
                    last_day: today,
                    interval_days: 1.0,
                    due_day: today + 1,
                    relearning: false,
                    relearn_due_ms: 0,
                    ever_correct: true,
                    source_book: None,
                    source_chapter: None,
                },
            );
        }
        let expected_sched = incoming_reviews_by_day(&states, today, 15);
        let forecast = forecast_incoming_reviews(&states, today, 15, &settings, 0);
        assert_eq!(forecast.len(), 15);
        for (k, d) in forecast.iter().enumerate() {
            assert_eq!(d.scheduled, expected_sched[k]);
            assert!(d.projected_reviews >= d.scheduled);
            assert!(d.projected_swipes >= d.projected_total());
        }
        assert!(forecast[1].projected_swipes > forecast[1].projected_total());
        let tail_sched: usize = forecast[2..].iter().map(|d| d.scheduled).sum();
        let tail_proj: usize = forecast[2..].iter().map(|d| d.projected_reviews).sum();
        assert_eq!(tail_sched, 0);
        assert!(tail_proj > 0, "expected recurring reviews past +1d");

        // Deterministic output
        assert_eq!(forecast, forecast_incoming_reviews(&states, today, 15, &settings, 0));
    }
}
