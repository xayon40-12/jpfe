//! What the app remembers between sessions (`state.json` in its storage), and the clock its records are
//! stamped with, so that two devices' copies can be merged record by record (see [`crate::sync`]).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::book::{SavedBook, Settings};
use crate::fonts::FontSettings;
use crate::reader::{self, BookReaderState};
use crate::srs::SrsSettings;
use crate::theme::{ColorSettings, ThemeMode};

/// Log scale of each plot by default, in storage order: new words, characters, density, words learned so far.
pub const DEFAULT_LOG_SCALES: [bool; 4] = [true; 4];

/// Which columns are shown by default in horizontal Statistics mode (`Books`, `SRS`, `Words`).
pub const DEFAULT_STATS_COLUMNS: [bool; 3] = [true, true, true];

fn default_stats_columns() -> [bool; 3] {
    DEFAULT_STATS_COLUMNS
}

/// Active sub-tab in the Statistics view (vertical mode, and last focused column in horizontal mode).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StatsTab {
    #[default]
    Books,
    Srs,
    Words,
}

/// Everything remembered between sessions, besides the files and analyses.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedState {
    pub settings: Settings,
    /// Log scale of each plot, in the order of [`DEFAULT_LOG_SCALES`] (a list, so states saved with fewer plots load)
    pub log_scales: Vec<bool>,
    pub shown: Option<u64>,
    pub next_id: u64,
    pub books: Vec<SavedBook>,
    /// Show load times and storage errors in the sidebar (this device only, never synced)
    pub debug: bool,
    pub reader_font_size: f32,
    /// Vertical text (縦書き) in the reader
    pub reader_vertical: bool,
    /// One page at a time in the reader, rather than scrolling
    pub reader_paginate: bool,
    /// Every word in the reader on a fill colored by its parts
    pub reader_highlight: bool,
    /// Space above kana before pitch-accent lines, as a share of the reading's font size
    pub reader_pitch_gap: f32,
    /// Seconds without interaction before the reader's top and bottom bars auto-hide
    pub reader_bar_hide_secs: f32,
    /// Active sub-tab in the Statistics view (local-only per-device preference)
    pub stats_tab: StatsTab,
    /// Visible columns in horizontal Statistics mode: Books, SRS, Words (local-only per-device preference)
    #[serde(default = "default_stats_columns")]
    pub stats_columns: [bool; 3],
    /// Light / dark / auto appearance preference
    pub theme_mode: ThemeMode,
    /// Customizable dictionary window HSL color scheme
    pub colors: ColorSettings,
    /// Spaced repetition flashcard settings (retention target, daily review budget, new cap, adapted alpha)
    pub srs: SrsSettings,
    /// Horizon (days) shown in the incoming SRS reviews forecast chart
    pub srs_forecast_days: usize,
    /// Horizon (days) shown in the SRS review accuracy chart
    pub srs_accuracy_days: usize,
    /// Japanese font selection and flashcard font randomization settings
    pub fonts: FontSettings,
    /// When the synced settings (the word-list settings, the plots' scales and the reader's settings) last
    /// changed, in milliseconds since 1970-01-01 UTC; 0 if they never changed since sync came
    pub settings_modified: u64,
    /// What the reader remembers of each book (where it was left), by book id
    pub reader_books: BTreeMap<u64, BookReaderState>,
    /// The view showing, reopened when the app starts again
    pub view: ViewState,
    /// Books removed, by hash, with when: kept so that another device does not bring them back, unless it
    /// adds the book again later
    pub removed: BTreeMap<String, u64>,
}

/// Which view was showing, so the app reopens it: the reader on the same book (at its saved place), or the
/// statistics. Saved with the settings; two copies of it (from two devices) merge by keeping the one
/// `modified` last.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewState {
    /// The book shown in the reader (or active in flashcards); `None` for the statistics
    pub reading: Option<u64>,
    /// Whether the flashcards view is showing
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub flashcards: bool,
    /// When the view last changed, in milliseconds since 1970-01-01 UTC
    pub modified: u64,
}

impl Default for SavedState {
    fn default() -> Self {
        Self {
            settings: Settings::default(),
            log_scales: DEFAULT_LOG_SCALES.to_vec(),
            shown: None,
            next_id: 0,
            books: Vec::new(),
            debug: false,
            reader_font_size: reader::DEFAULT_FONT_SIZE,
            reader_vertical: reader::DEFAULT_VERTICAL,
            reader_paginate: reader::DEFAULT_PAGINATE,
            reader_highlight: reader::DEFAULT_HIGHLIGHT,
            reader_pitch_gap: reader::DEFAULT_PITCH_GAP,
            reader_bar_hide_secs: reader::DEFAULT_BAR_HIDE_SECS,
            stats_tab: StatsTab::default(),
            stats_columns: DEFAULT_STATS_COLUMNS,
            theme_mode: ThemeMode::default(),
            colors: ColorSettings::default(),
            srs: SrsSettings::default(),
            srs_forecast_days: crate::srs::DEFAULT_CHART_DAYS,
            srs_accuracy_days: crate::srs::DEFAULT_CHART_DAYS,
            fonts: FontSettings::default(),
            settings_modified: 0,
            reader_books: BTreeMap::new(),
            view: ViewState::default(),
            removed: BTreeMap::new(),
        }
    }
}

impl SavedState {
    /// Read a saved state; a missing or unreadable one is the default. States saved before sync get the
    /// oldest possible time (1) on what was set then, so that it wins over a new device's defaults but loses
    /// to any change made since.
    pub fn load(bytes: Option<&[u8]>) -> Self {
        let mut state: SavedState = bytes.and_then(|b| serde_json::from_slice(b).ok()).unwrap_or_default();
        state.srs_forecast_days = crate::srs::sanitize_chart_days(state.srs_forecast_days);
        state.srs_accuracy_days = crate::srs::sanitize_chart_days(state.srs_accuracy_days);
        state.reader_bar_hide_secs = if state.reader_bar_hide_secs.is_finite() {
            state.reader_bar_hide_secs.clamp(*reader::BAR_HIDE_SECS.start(), *reader::BAR_HIDE_SECS.end())
        } else {
            reader::DEFAULT_BAR_HIDE_SECS
        };
        if !state.stats_columns.iter().any(|&v| v) {
            state.stats_columns = DEFAULT_STATS_COLUMNS;
        }
        if state.settings_modified == 0 && !state.has_default_settings() {
            state.settings_modified = 1;
        }
        for book in &mut state.books {
            book.modified = book.modified.max(1);
        }
        state
    }

    /// Whether the synced settings are all at their defaults.
    pub fn has_default_settings(&self) -> bool {
        let default = SavedState::default();
        (self.settings, &self.log_scales, self.reader_font_size, self.reader_vertical, self.reader_paginate, self.reader_highlight, self.reader_pitch_gap, self.reader_bar_hide_secs, self.theme_mode, self.colors, self.srs, &self.fonts)
            == (default.settings, &default.log_scales, default.reader_font_size, default.reader_vertical, default.reader_paginate, default.reader_highlight, default.reader_pitch_gap, default.reader_bar_hide_secs, default.theme_mode, default.colors, default.srs, &default.fonts)
            && (self.srs_forecast_days, self.srs_accuracy_days) == (default.srs_forecast_days, default.srs_accuracy_days)
    }
}

/// Now, in milliseconds since 1970-01-01 UTC.
pub fn now_millis() -> u64 {
    web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The time to stamp a change of a record last stamped `previous` with: now, or just after `previous` if that
/// is later (another device's clock ahead of this one's). A change made here so always replaces the record it
/// changes, and a timestamp from the future never makes a record unchangeable.
pub fn stamp(previous: u64) -> u64 {
    stamp_at(now_millis(), previous)
}

pub fn stamp_at(now: u64, previous: u64) -> u64 {
    now.max(previous.saturating_add(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_saved_before_the_reader_remembered_places_load() {
        let old = r#"{"settings":{},"shown":0,"next_id":1,"books":[{"id":0,"name":"本","file_name":"本.epub","learned":2}],"reader_font_size":24.0,"reader_vertical":false}"#;
        let state = SavedState::load(Some(old.as_bytes()));
        assert_eq!(state.books.len(), 1);
        assert_eq!(state.reader_font_size, 24.0);
        assert!(state.reader_paginate);
        assert!(!state.reader_highlight);
        assert_eq!(state.reader_pitch_gap, reader::DEFAULT_PITCH_GAP);
        assert_eq!(state.theme_mode, ThemeMode::Auto);
        assert_eq!(state.colors, ColorSettings::default());
        assert!(state.reader_books.is_empty());
        // The statistics, as before
        assert_eq!(state.view, ViewState::default());

        // Places saved with the book's progress, before the reader stopped using it
        let with_learned = r#"{"reader_books":{"7":{"chapter":3,"offset":120,"text":"探す文","learned":2,"modified":5}}}"#;
        let state = SavedState::load(Some(with_learned.as_bytes()));
        assert_eq!(state.reader_books.get(&7).map(|p| (p.chapter, p.offset)), Some((3, 120)));

        let mut state = SavedState::default();
        let place = BookReaderState { chapter: 3, offset: 120, text: "探す文".into(), modified: 1_800_000_000_000 };
        state.reader_books.insert(7, place.clone());
        state.view = ViewState { reading: Some(7), flashcards: false, modified: 1_800_000_000_001 };
        let json = serde_json::to_string(&state).unwrap();
        let back: SavedState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.reader_books.get(&7), Some(&place));
        assert_eq!(back.view, state.view);
        assert_eq!(back.theme_mode, ThemeMode::Auto);
        assert_eq!(back.colors, ColorSettings::default());
        assert_eq!(back.srs, SrsSettings::default());
        assert_eq!(back.srs_forecast_days, crate::srs::DEFAULT_CHART_DAYS);
        assert_eq!(back.srs_accuracy_days, crate::srs::DEFAULT_CHART_DAYS);
        assert_eq!(back.fonts, FontSettings::default());
        assert!(!back.view.flashcards);
    }

    #[test]
    fn states_saved_before_sync_load_with_the_oldest_times() {
        // Changed settings and a book, without hashes or times
        let old = r#"{"settings":{"min_chapters":5},"next_id":1,"books":[{"id":0,"name":"本","file_name":"本.epub","learned":2}],"reader_books":{"0":{"chapter":1,"offset":0,"text":"","modified":1700000000000}}}"#;
        let state = SavedState::load(Some(old.as_bytes()));
        assert_eq!(state.settings_modified, 1);
        assert_eq!(state.books[0].hash, None);
        assert_eq!(state.books[0].modified, 1);
        assert!(state.removed.is_empty());
        // Settings left at their defaults were never set: a new device's synced settings win
        let state = SavedState::load(Some(br#"{"reader_font_size":20.0}"#));
        assert_eq!(state.settings_modified, 0);
        assert_eq!(state.fonts, FontSettings::default());
        // Missing or damaged
        assert_eq!(SavedState::load(None), SavedState::default());
        assert_eq!(SavedState::load(Some(b"{not json")), SavedState::default());
        // A saved state keeps its times and hashes
        let mut state = SavedState::default();
        state.books.push(SavedBook { id: 3, hash: Some("ab".into()), modified: 42, ..SavedBook::default() });
        state.removed.insert("cd".into(), 7);
        state.settings_modified = 9;
        let back = SavedState::load(Some(&serde_json::to_vec(&state).unwrap()));
        assert_eq!(back, state);
    }

    #[test]
    fn srs_chart_days_load_sanitize_and_mark_modified() {
        let legacy = SavedState::load(Some(br#"{"reader_font_size":20.0}"#));
        assert_eq!(legacy.srs_forecast_days, crate::srs::DEFAULT_CHART_DAYS);
        assert_eq!(legacy.srs_accuracy_days, crate::srs::DEFAULT_CHART_DAYS);
        assert_eq!(legacy.settings_modified, 0);

        let invalid = SavedState::load(Some(br#"{"srs_forecast_days":0,"srs_accuracy_days":99}"#));
        assert_eq!(invalid.srs_forecast_days, crate::srs::DEFAULT_CHART_DAYS);
        assert_eq!(invalid.srs_accuracy_days, crate::srs::DEFAULT_CHART_DAYS);
        assert_eq!(invalid.settings_modified, 0);

        let changed = SavedState::load(Some(br#"{"srs_forecast_days":7,"srs_accuracy_days":30}"#));
        assert_eq!(changed.srs_forecast_days, 7);
        assert_eq!(changed.srs_accuracy_days, 30);
        assert_eq!(changed.settings_modified, 1);

        let roundtrip = SavedState::load(Some(&serde_json::to_vec(&changed).unwrap()));
        assert_eq!(roundtrip.srs_forecast_days, 7);
        assert_eq!(roundtrip.srs_accuracy_days, 30);
    }

    #[test]
    fn prefer_kanji_front_defaults_true_and_tracks_modified() {
        let legacy = SavedState::load(Some(br#"{"srs":{"target_retention":0.85}}"#));
        assert!(legacy.srs.prefer_kanji_front);
        assert!(legacy.srs.show_all_kanji_front);
        assert_eq!(legacy.settings_modified, 0);

        let changed = SavedState::load(Some(br#"{"srs":{"prefer_kanji_front":false}}"#));
        assert!(!changed.srs.prefer_kanji_front);
        assert!(changed.srs.show_all_kanji_front);
        assert_eq!(changed.settings_modified, 1);

        let changed_all = SavedState::load(Some(br#"{"srs":{"show_all_kanji_front":false}}"#));
        assert!(changed_all.srs.prefer_kanji_front);
        assert!(!changed_all.srs.show_all_kanji_front);
        assert_eq!(changed_all.settings_modified, 1);

        let roundtrip = SavedState::load(Some(&serde_json::to_vec(&changed_all).unwrap()));
        assert!(!roundtrip.srs.show_all_kanji_front);
        assert!(roundtrip.srs.history_swipe_down);

        let changed_swipe = SavedState::load(Some(br#"{"srs":{"history_swipe_down":false}}"#));
        assert!(!changed_swipe.srs.history_swipe_down);
        assert_eq!(changed_swipe.settings_modified, 1);

        let roundtrip_swipe = SavedState::load(Some(&serde_json::to_vec(&changed_swipe).unwrap()));
        assert!(!roundtrip_swipe.srs.history_swipe_down);
    }

    #[test]
    fn a_change_always_replaces_the_record_it_changes() {
        assert_eq!(stamp_at(1000, 10), 1000);
        // Another device's clock was ahead: just after its time
        assert_eq!(stamp_at(1000, 5000), 5001);
        assert_eq!(stamp_at(1000, u64::MAX), u64::MAX);
    }

    #[test]
    fn reader_bar_hide_secs_and_stats_layout_load_sanitize_and_track_modified() {
        let legacy = SavedState::load(Some(br#"{"reader_font_size":20.0}"#));
        assert_eq!(legacy.reader_bar_hide_secs, 3.0);
        assert_eq!(legacy.reader_bar_hide_secs, reader::DEFAULT_BAR_HIDE_SECS);
        assert_eq!(legacy.stats_tab, StatsTab::Books);
        assert_eq!(legacy.stats_columns, DEFAULT_STATS_COLUMNS);
        assert_eq!(legacy.settings_modified, 0);

        let clamped = SavedState::load(Some(br#"{"reader_bar_hide_secs":99.0,"stats_tab":"words","stats_columns":[false,false,false]}"#));
        assert_eq!(clamped.reader_bar_hide_secs, *reader::BAR_HIDE_SECS.end());
        assert_eq!(clamped.stats_tab, StatsTab::Words);
        assert_eq!(clamped.stats_columns, DEFAULT_STATS_COLUMNS);
        assert_eq!(clamped.settings_modified, 1);

        let local_only = SavedState::load(Some(br#"{"stats_tab":"srs","stats_columns":[true,false,true]}"#));
        assert_eq!(local_only.stats_tab, StatsTab::Srs);
        assert_eq!(local_only.stats_columns, [true, false, true]);
        assert_eq!(local_only.settings_modified, 0);

        let roundtrip = SavedState::load(Some(&serde_json::to_vec(&local_only).unwrap()));
        assert_eq!(roundtrip.stats_tab, StatsTab::Srs);
        assert_eq!(roundtrip.stats_columns, [true, false, true]);
    }
}
