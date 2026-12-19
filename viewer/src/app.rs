use std::collections::{BTreeMap, HashMap, HashSet};

use egui::{Color32, RichText, Ui};
use egui_plot::{Bar, BarChart, GridInput, GridMark, HLine, HoverPosition, Line, LineStyle, Plot, Points, VLine};
use crate::chart::{format_count, format_ratio, log_ticks};
use jpfe::tokenizer::JapaneseTokenizer;
use web_time::{Duration, Instant};

use crate::book::{Book, BookStats, CacheKey, PendingBook, RestoringBook, SavedBook, Settings};
use crate::flashcards::{FlashcardAction, Flashcards};
use crate::fonts::{self, FontLoadState, FontManager, FontSettings, BUILTIN_FONT_ID};
use crate::platform::{self, FileKind, Inbox, Incoming, WEB_DICTIONARY_FILES};
use crate::reader::{self, BookReaderState, Lookup, Reader};
use crate::srs::{self, ReviewEvent, SrsSettings};
use crate::state::{stamp, SavedState, StatsTab, ViewState, DEFAULT_LOG_SCALES, DEFAULT_STATS_COLUMNS};
use crate::storage::{self, Key};
use crate::sync::{self, account::Account, BookRecord, SettingsRecord, SyncDoc};
use crate::theme::{self, ColorSettings, ColorSpace, LightnessMode, Palette, ThemeMode};
use crate::timeline;

/// Minimum width (in points) required for side-by-side horizontal columns in Statistics.
const HORIZONTAL_MIN_WIDTH: f32 = 600.0;
/// Height of the fixed top navigation band and the Statistics sub-tab band.
const TOP_BAR_HEIGHT: f32 = 36.0;
const SUB_BAR_HEIGHT: f32 = 34.0;
/// Below this the charts stop shrinking and the page scrolls.
const MIN_PLOT_HEIGHT: f32 = 170.0;

fn is_horizontal_layout(size: egui::Vec2) -> bool {
    size.x >= size.y && size.x >= HORIZONTAL_MIN_WIDTH
}

/// Auto-hide state for the Reader's floating top and bottom bars.
struct ReaderOverlayBars {
    visible: bool,
    last_activity: Option<f64>,
    last_pointer_pos: Option<egui::Pos2>,
    revealed_this_frame: bool,
}

impl ReaderOverlayBars {
    fn new() -> Self {
        Self {
            visible: true,
            last_activity: None,
            last_pointer_pos: None,
            revealed_this_frame: false,
        }
    }

    fn show_now(&mut self) {
        self.visible = true;
        self.last_activity = None;
        self.revealed_this_frame = false;
    }

    #[allow(clippy::too_many_arguments)]
    fn update(
        &mut self,
        ctx: &egui::Context,
        top_rect: egui::Rect,
        bottom_rect: egui::Rect,
        delay: f64,
        keep_open: bool,
        dragging_reader: bool,
        reader_layer_id: egui::LayerId,
    ) {
        self.revealed_this_frame = false;
        let (
            now,
            pointer_pos,
            hover_pos,
            primary_clicked,
            primary_pressed,
            primary_down,
            any_touches,
            click_pos,
            press_origin,
        ) = ctx.input(|i| {
            (
                i.time,
                i.pointer.latest_pos(),
                i.pointer.hover_pos(),
                i.pointer.primary_clicked(),
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.any_touches(),
                i.pointer.interact_pos().or(i.pointer.latest_pos()),
                i.pointer.press_origin(),
            )
        });
        let in_zone = |p: egui::Pos2| top_rect.contains(p) || bottom_rect.contains(p);
        let on_reader_layer = |p: egui::Pos2| ctx.layer_id_at(p).is_none_or(|id| id == reader_layer_id);
        let pointer_moved = pointer_pos.is_some() && pointer_pos != self.last_pointer_pos;

        if !self.visible {
            let hover_moved_in_zone = !primary_down
                && !primary_pressed
                && !any_touches
                && !dragging_reader
                && pointer_moved
                && hover_pos.is_some_and(|p| in_zone(p) && on_reader_layer(p));
            let clicked_in_zone = primary_clicked && click_pos.is_some_and(|p| in_zone(p) && on_reader_layer(p));
            if keep_open || hover_moved_in_zone || clicked_in_zone {
                self.visible = true;
                self.last_activity = Some(now);
                self.revealed_this_frame = clicked_in_zone && !keep_open && !hover_moved_in_zone;
            }
        } else {
            let interacting_in_zone = !dragging_reader
                && ((pointer_moved && pointer_pos.is_some_and(in_zone))
                    || (primary_clicked && click_pos.is_some_and(in_zone))
                    || (primary_pressed && press_origin.is_some_and(in_zone))
                    || (primary_down && pointer_pos.is_some_and(in_zone)));
            if keep_open || interacting_in_zone {
                self.last_activity = Some(now);
            } else {
                let since = *self.last_activity.get_or_insert(now);
                if now - since >= delay {
                    self.visible = false;
                }
            }
        }

        self.last_pointer_pos = pointer_pos;
        if self.visible && !keep_open {
            let remaining = (delay - (now - self.last_activity.unwrap_or(now))).max(0.0);
            ctx.request_repaint_after(Duration::from_secs_f64(remaining));
        }
    }
}

/// Render a fixed-rect floating reader overlay bar visible at full opacity from its very first frame
/// (avoiding `egui::Area`'s default first-frame invisible sizing pass and opacity fade-in).
fn show_reader_overlay_bar(
    ctx: &egui::Context,
    id: egui::Id,
    rect: egui::Rect,
    add_contents: impl FnOnce(&mut Ui),
) {
    let layer_id = egui::LayerId::new(egui::Order::Middle, id);
    if egui::AreaState::load(ctx, id).is_none_or(|s| s.size != Some(rect.size())) {
        ctx.memory_mut(|m| {
            m.areas_mut().set_state(
                layer_id,
                egui::AreaState {
                    pivot_pos: Some(rect.min),
                    pivot: egui::Align2::LEFT_TOP,
                    size: Some(rect.size()),
                    interactable: true,
                    last_became_visible_at: None,
                },
            );
        });
    }
    egui::Area::new(id)
        .order(egui::Order::Middle)
        .fixed_pos(rect.min)
        .default_size(rect.size())
        .constrain(false)
        .interactable(true)
        .fade_in(false)
        .show(ctx, |ui| {
            ui.set_min_size(rect.size());
            add_contents(ui);
        });
}

/// Tokenizing time per frame, so the window keeps redrawing while books load.
const WORK_PER_FRAME: Duration = Duration::from_millis(25);

/// On touch screens, holding a finger this long (seconds) on a chart without moving it
/// inspects the chart: the finger then moves the hover instead of scrolling, until it is lifted.
const LONG_PRESS: f64 = 0.4;
/// How far (points) the finger may move during the long press.
const LONG_PRESS_SLOP: f32 = 8.0;

/// Identifies the code that computed a cached analysis (see `build.rs`).
const BUILD_ID: &str = env!("JPFE_BUILD_ID");

enum DictionaryState {
    /// Web only: waiting for the stored dictionary version (and remote version if nothing is stored)
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    Checking { stored_missing: bool },
    /// Web only: files of `version`, read from storage or downloaded (`received` compressed ones;
    /// `compressed` still to unpack, `files` unpacked)
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    Loading { version: String, from_storage: bool, compressed: Vec<(String, Vec<u8>)>, files: HashMap<String, Vec<u8>>, received: usize },
    /// `version` is part of the key of cached analyses
    Ready { tokenizer: Box<JapaneseTokenizer>, version: String },
    Failed(String),
}

/// Web only: a newer dictionary version being fetched one file at a time into OPFS in the background.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
struct BackgroundDictionaryUpdate {
    old_version: String,
    new_version: String,
    next_index: usize,
    finishing_version_write: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum DictionaryAction<'a> {
    Wait,
    UseStored(&'a str),
    Download(&'a str),
    Fail,
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn decide_dictionary<'a>(stored: Option<Option<&'a str>>, remote: Option<Option<&'a str>>) -> DictionaryAction<'a> {
    match (stored, remote) {
        (Some(Some(v)), _) => DictionaryAction::UseStored(v),
        (Some(None), Some(Some(v))) => DictionaryAction::Download(v),
        (Some(None), Some(None)) => DictionaryAction::Fail,
        _ => DictionaryAction::Wait,
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn should_background_update<'a>(loaded: &str, remote: Option<&'a Option<String>>) -> Option<&'a str> {
    match remote {
        Some(Some(new)) if !new.is_empty() && new != loaded => Some(new.as_str()),
        _ => None,
    }
}

fn show_update_banner(ui: &mut Ui, palette: Palette, available: bool, dismissed: &mut bool) {
    if !available || *dismissed {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("A newer version is ready").small().color(palette.secondary_text));
        if ui.small_button("Reload").clicked() {
            platform::reload_page();
        }
        if ui.small_button("Dismiss").clicked() {
            *dismissed = true;
        }
    });
}

/// How long the steps of this page load took, shown in the sidebar (loading is slow on some phones).
struct LoadTimes {
    started: Instant,
    /// Total time of each step, in the order they first happened
    steps: Vec<(&'static str, f64)>,
    /// When the current download or storage read of the dictionary started
    fetching_since: Option<Instant>,
    /// Seconds until the saved books were shown (some may still need analyzing)
    books: Option<f64>,
    /// Seconds until the dictionary and every book were ready
    total: Option<f64>,
}

impl LoadTimes {
    fn new() -> Self {
        Self { started: Instant::now(), steps: Vec::new(), fetching_since: None, books: None, total: None }
    }

    fn add(&mut self, step: &'static str, seconds: f64) {
        match self.steps.iter_mut().find(|(s, _)| *s == step) {
            Some((_, total)) => *total += seconds,
            None => self.steps.push((step, seconds)),
        }
    }

    fn timed<T>(&mut self, step: &'static str, work: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let result = work();
        self.add(step, start.elapsed().as_secs_f64());
        result
    }

    fn fetched(&mut self, step: &'static str) {
        if let Some(since) = self.fetching_since.take() {
            self.add(step, since.elapsed().as_secs_f64());
        }
    }

    fn summary(&self) -> Option<String> {
        let steps: Vec<String> = self.steps.iter().map(|(step, s)| format!("{step} {s:.1} s")).collect();
        let books = self.books.map_or(String::new(), |b| format!("books shown {b:.1} s, "));
        Some(format!("After start: {books}all ready {:.1} s ({})", self.total?, steps.join(", ")))
    }
}

/// `count` per 100 of `total` (0 for an empty chapter).
fn per_100(count: usize, total: usize) -> f64 {
    if total == 0 { 0.0 } else { 100.0 * count as f64 / total as f64 }
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Statistics,
    Reader,
    Flashcards,
}

pub struct ViewerApp {
    inbox: Inbox,
    dictionary: DictionaryState,
    books: Vec<Book>,
    pending: Vec<PendingBook>,
    errors: Vec<String>,
    /// Book whose statistics are shown
    shown: usize,
    /// Bumped whenever books are added or removed, to invalidate `stats`
    generation: u64,
    stats: Option<(StatsKey, BookStats)>,
    /// Log scale of each plot, in the order of [`DEFAULT_LOG_SCALES`]
    log_scales: [bool; 4],
    /// Settings the word lists are built with, and the ones being edited in the settings window
    settings: Settings,
    edited_settings: Settings,
    srs_settings: SrsSettings,
    edited_srs_settings: SrsSettings,
    show_settings: bool,
    settings_was_open: bool,
    settings_open_epoch: u64,
    /// Show load times and storage errors in the sidebar
    debug: bool,
    /// For each book, its words not learned in the other books
    remaining: Option<(StatsKey, Vec<usize>)>,

    view: View,
    /// The chapter being read, kept when going back to the statistics
    reader: Option<Reader>,
    flashcards: Option<Flashcards>,
    reviews: Vec<ReviewEvent>,
    reviews_version: u64,
    reviews_loaded: bool,
    saved_reviews: Option<Vec<ReviewEvent>>,
    reviews_import_status: Option<String>,
    srs_forecast_days: usize,
    srs_states_cache: Option<(u64, u64, HashMap<String, srs::CardState>)>,
    srs_forecast_cache: Option<(ForecastCacheKey, Vec<srs::ForecastDay>)>,
    srs_accuracy_days: usize,
    srs_accuracy_cache: Option<(u64, u64, usize, Vec<srs::DailyReviewAccuracy>)>,
    alpha_checked: bool,
    reader_font_size: f32,
    reader_vertical: bool,
    reader_paginate: bool,
    reader_highlight: bool,
    reader_pitch_gap: f32,
    reader_bar_hide_secs: f32,
    stats_tab: StatsTab,
    stats_columns: [bool; 3],
    reader_bars: ReaderOverlayBars,
    reader_chapter_popup_open: bool,
    theme_mode: ThemeMode,
    applied_theme: Option<ThemeMode>,
    applied_surface: Option<(ColorSpace, u8, u8)>,
    applied_page_bg: Option<Color32>,
    color_settings: ColorSettings,
    font_settings: FontSettings,
    font_manager: FontManager,
    /// Where the reader was left in each book, by book id
    reader_books: BTreeMap<u64, BookReaderState>,
    /// The view showing, as saved
    view_state: ViewState,
    /// When the synced settings last changed, and their values as of then: a change is stamped when they differ
    settings_modified: u64,
    stamped_settings: Option<SettingsRecord>,
    /// Books removed, by hash, with when (see [`SavedState::removed`])
    removed: BTreeMap<String, u64>,
    /// Dropbox sync
    account: Account,
    /// The records last given to the sync, which pushes them when they change
    synced: Option<SyncDoc>,
    /// Books whose file is being read for the sync to upload: id and hash
    sync_reads: HashMap<u64, String>,
    /// A book whose file is read to name it by its hash (states saved before sync), and the books whose file
    /// is missing
    hashing: Option<u64>,
    unhashable: HashSet<u64>,
    /// Books whose stored file is not the book (its hash differs): not uploaded until the file is opened again
    damaged: HashSet<u64>,
    /// A newer place from another device for the book open in the reader, offered rather than applied
    place_offer: Option<(u64, BookReaderState)>,
    /// Whether the first sync since the app started is still to come, and whether the view was switched since:
    /// another device's view is only taken before
    first_sync: bool,
    view_touched: bool,
    ctx: egui::Context,
    /// The book the reader (or flashcards) showed when the app was last closed, reopened once it is ready
    wanted_reader: Option<u64>,
    wanted_flashcards: Option<u64>,
    /// The book selected last (being read, or else shown in the statistics), restored before the others
    first_book: Option<u64>,
    /// Definitions and kanji for the reader (web: once the dictionary is loaded)
    lookup: Option<Lookup>,

    /// The saved state has been read; until then nothing is saved, so it is not overwritten
    state_loaded: bool,
    /// Ids of the books something is stored for, once listed; with the saved state, what new books' ids follow
    stored_books: Option<Vec<u64>>,
    /// Ids of the books in the saved state as it was read
    saved_ids: Vec<u64>,
    /// Whether the browser keeps what is stored, once asked (asked once there are books to keep)
    persistent: Option<bool>,
    persistence_asked: bool,
    /// Last state written to storage
    saved: Option<SavedState>,
    next_id: u64,
    /// Saved books waiting for the dictionary, then the ones whose analysis or file is being read (or whose
    /// word lists are being built)
    to_restore: Vec<SavedBook>,
    restoring: Vec<SavedBook>,
    /// Books of `restoring` whose analysis is decoded, while their word lists are built
    decoded: Vec<RestoringBook>,
    /// Saved shown book, selected once it is restored
    wanted_shown: Option<u64>,
    /// Version of the dictionary being written to storage, and how many of its files are written
    dictionary_writes: Option<(String, usize)>,
    /// Web: latest dictionary version reported by the server (`None` = pending, `Some(None)` = offline/failed)
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    remote_dictionary: Option<Option<String>>,
    /// Web: newer dictionary version being saved one file at a time after startup finishes
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    dictionary_update: Option<BackgroundDictionaryUpdate>,
    /// Web: stored dictionary version whose files were incomplete, so books restored under it are re-analyzed
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    failed_stored_version: Option<String>,
    /// Web: a newer Service Worker or dictionary is ready on disk for the next reload
    update_available: bool,
    update_dismissed: bool,
    storage_error: Option<String>,

    /// A long press on a chart is in progress: the finger moves the hover, the page does not scroll
    inspecting: LongPress,
    /// Where the charts were drawn in the last frame, where a long press starts inspecting
    plot_rects: Vec<egui::Rect>,
    /// Chapter under the finger while inspecting, found while drawing the last frame
    inspected_chapter: Option<f64>,
    /// Day offset under the finger while inspecting the SRS forecast chart
    inspected_srs_day: Option<usize>,
    /// Index under the finger while inspecting the SRS accuracy chart
    inspected_accuracy_day: Option<usize>,
    load_times: LoadTimes,
    /// When this frame started: the dictionary is unpacked in what is left of the frame's time
    frame_started: Instant,
    /// Web: the dictionary file being unpacked, a little each frame
    #[cfg(target_arch = "wasm32")]
    unpacking: Option<(String, platform::Unpacker)>,
    /// Incremental unknown-word debug log export in progress
    unknown_export: Option<UnknownExport>,
    /// Cached unknown-word TSV from the last finished scan `(book_id, generation, file_name, bytes)`
    last_unknown_export: Option<(u64, u64, String, Vec<u8>)>,
}

struct UnknownExport {
    book_id: u64,
    book_name: String,
    scanner: jpfe::missing::UnknownWordScanner,
}

#[derive(PartialEq)]
struct StatsKey {
    generation: u64,
    shown: usize,
    learned: Vec<Option<usize>>,
}

#[derive(PartialEq, Eq)]
struct ForecastCacheKey {
    reviews_version: u64,
    today: u64,
    days: usize,
    target_retention_bits: u64,
    daily_budget: usize,
    max_new_per_day: usize,
    alpha_bits: u64,
    books_generation: u64,
    learned: Vec<Option<usize>>,
    has_lookup: bool,
}

impl ViewerApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx);
        cc.egui_ctx.set_theme(ThemeMode::Auto.preference());
        let inbox = Inbox::default();
        let ctx = &cc.egui_ctx;
        platform::load_assets(&inbox, ctx);
        platform::watch_page_hidden(sync::account::flush_now);
        platform::watch_app_update(&inbox, ctx);
        let account = Account::new(&inbox, ctx);
        storage::read(&inbox, ctx, Key::State);
        storage::read(&inbox, ctx, Key::Reviews);
        storage::list_books(&inbox, ctx);
        let dictionary = match platform::embedded_tokenizer() {
            Some(Ok(tokenizer)) => DictionaryState::Ready { tokenizer: Box::new(tokenizer), version: "embedded".into() },
            Some(Err(e)) => DictionaryState::Failed(e.to_string()),
            None => {
                storage::read(&inbox, ctx, Key::DictionaryVersion);
                DictionaryState::Checking { stored_missing: false }
            }
        };
        Self {
            inbox,
            dictionary,
            books: Vec::new(),
            pending: Vec::new(),
            errors: Vec::new(),
            shown: 0,
            generation: 0,
            stats: None,
            log_scales: DEFAULT_LOG_SCALES,
            settings: Settings::default(),
            edited_settings: Settings::default(),
            srs_settings: SrsSettings::default(),
            edited_srs_settings: SrsSettings::default(),
            show_settings: false,
            settings_was_open: false,
            settings_open_epoch: 0,
            debug: false,
            remaining: None,
            view: View::Statistics,
            reader: None,
            flashcards: None,
            reviews: Vec::new(),
            reviews_version: 0,
            reviews_loaded: false,
            saved_reviews: None,
            reviews_import_status: None,
            srs_forecast_days: srs::DEFAULT_CHART_DAYS,
            srs_states_cache: None,
            srs_forecast_cache: None,
            srs_accuracy_days: srs::DEFAULT_CHART_DAYS,
            srs_accuracy_cache: None,
            alpha_checked: false,
            reader_font_size: reader::DEFAULT_FONT_SIZE,
            reader_vertical: reader::DEFAULT_VERTICAL,
            reader_paginate: reader::DEFAULT_PAGINATE,
            reader_highlight: reader::DEFAULT_HIGHLIGHT,
            reader_pitch_gap: reader::DEFAULT_PITCH_GAP,
            reader_bar_hide_secs: reader::DEFAULT_BAR_HIDE_SECS,
            stats_tab: StatsTab::default(),
            stats_columns: DEFAULT_STATS_COLUMNS,
            reader_bars: ReaderOverlayBars::new(),
            reader_chapter_popup_open: false,
            theme_mode: ThemeMode::default(),
            applied_theme: Some(ThemeMode::Auto),
            applied_surface: Some((ColorSpace::Okhsl, ColorSettings::default().bg_light, ColorSettings::default().bg_dark)),
            applied_page_bg: None,
            color_settings: ColorSettings::default(),
            font_settings: FontSettings::default(),
            font_manager: FontManager::default(),
            reader_books: BTreeMap::new(),
            view_state: ViewState::default(),
            settings_modified: 0,
            stamped_settings: None,
            removed: BTreeMap::new(),
            account,
            synced: None,
            sync_reads: HashMap::new(),
            hashing: None,
            unhashable: HashSet::new(),
            damaged: HashSet::new(),
            place_offer: None,
            first_sync: true,
            view_touched: false,
            ctx: ctx.clone(),
            wanted_reader: None,
            wanted_flashcards: None,
            first_book: None,
            lookup: platform::embedded_lookup(),
            state_loaded: false,
            stored_books: None,
            saved_ids: Vec::new(),
            persistent: None,
            persistence_asked: false,
            saved: None,
            next_id: 0,
            to_restore: Vec::new(),
            restoring: Vec::new(),
            decoded: Vec::new(),
            wanted_shown: None,
            dictionary_writes: None,
            remote_dictionary: None,
            dictionary_update: None,
            failed_stored_version: None,
            update_available: false,
            update_dismissed: false,
            storage_error: None,
            inspecting: LongPress::default(),
            plot_rects: Vec::new(),
            inspected_chapter: None,
            inspected_srs_day: None,
            inspected_accuracy_day: None,
            load_times: LoadTimes::new(),
            frame_started: Instant::now(),
            #[cfg(target_arch = "wasm32")]
            unpacking: None,
            unknown_export: None,
            last_unknown_export: None,
        }
    }

    fn handle_incoming(&mut self, ctx: &egui::Context) {
        let mut deferred = Vec::new();
        // One stored book per frame (its analysis decoded, or its file parsed: up to tens of milliseconds each), so
        // the window keeps redrawing while books are restored
        let mut book_read = false;
        for message in self.inbox.drain() {
            match message {
                Incoming::Stored { key: Key::Analysis(_) | Key::Source(_), .. } if book_read => deferred.push(message),
                Incoming::ReviewsFile { .. } if !self.state_loaded || !self.reviews_loaded => deferred.push(message),
                Incoming::ReviewsFile { name, bytes } => self.import_reviews(ctx, &name, &bytes),
                Incoming::File { ref name, .. } if name.to_ascii_lowercase().ends_with(".jsonl") && (!self.state_loaded || !self.reviews_loaded) => {
                    deferred.push(message);
                }
                Incoming::File { name, bytes } if name.to_ascii_lowercase().ends_with(".jsonl") => {
                    self.import_reviews(ctx, &name, &bytes);
                }
                // New books get ids after the saved and stored ones, so wait until both are known
                Incoming::File { .. } if !self.state_loaded || self.stored_books.is_none() => deferred.push(message),
                Incoming::File { name, bytes } => {
                    // Books are named by their contents: the same file twice is the same book
                    let hash = sync::content_hash(&bytes);
                    if let Some(open) = self.current_state().books.into_iter().find(|b| b.hash.as_deref() == Some(hash.as_str())) {
                        if self.damaged.remove(&open.id) {
                            // Its stored copy was damaged: replaced by the file, and synced again
                            storage::write(&self.inbox, ctx, Key::Source(open.id), &bytes);
                            self.errors.push(format!("{name}: the copy stored here is repaired"));
                            if let Some(engine) = self.account.engine() {
                                engine.borrow_mut().sync_now();
                            }
                        } else {
                            self.errors.push(format!("{name}: already open, as {}", open.name));
                        }
                        continue;
                    }
                    let id = self.next_id;
                    self.next_id += 1;
                    self.ask_persistence(ctx);
                    storage::write(&self.inbox, ctx, Key::Source(id), &bytes);
                    let start = Instant::now();
                    let parsed = self.load_times.timed("reading books", || PendingBook::parse(id, &name, bytes, None));
                    timeline::note(format!("{name}: file parsed in {:.0} ms", timeline::since(start)));
                    match parsed {
                        Ok(mut book) => {
                            // Added again after it was removed: after the removal, so that it comes back everywhere
                            book.saved.modified = stamp(self.removed.remove(&hash).unwrap_or(0));
                            book.saved.hash = Some(hash);
                            self.pending.push(book);
                        }
                        Err(e) => {
                            storage::remove_book(&self.inbox, ctx, id);
                            self.errors.push(format!("{e:#}"));
                        }
                    }
                }
                Incoming::DictionaryVersion(version) => {
                    self.remote_dictionary = Some(version);
                }
                Incoming::DictionaryFile { version, name, bytes } => {
                    match &mut self.dictionary {
                        DictionaryState::Loading { version: cur, compressed, received, from_storage: false, .. } if *cur == version => {
                            match bytes {
                                Ok(bytes) => {
                                    // Stored as downloaded (35 MB in all), and unpacked again on each load
                                    storage::write(&self.inbox, ctx, Key::DictionaryFile { version, name: name.clone() }, &bytes);
                                    compressed.push((name, bytes));
                                    *received += 1;
                                    if *received == WEB_DICTIONARY_FILES.len() {
                                        self.load_times.fetched("downloading the dictionary");
                                    }
                                }
                                Err(e) => self.dictionary = DictionaryState::Failed(format!("Downloading {name}: {e}")),
                            }
                        }
                        _ if self.dictionary_update.as_ref().is_some_and(|u| u.new_version == version) => match bytes {
                            Ok(bytes) => storage::write(&self.inbox, ctx, Key::DictionaryFile { version, name }, &bytes),
                            Err(e) => {
                                platform::log(&format!("Background dictionary update {version} ({name}) failed: {e}"));
                                self.dictionary_update = None;
                            }
                        },
                        _ => {}
                    }
                }
                Incoming::UpdateAvailable => {
                    self.update_available = true;
                }
                Incoming::Stored { key, bytes } => {
                    book_read |= matches!(key, Key::Analysis(_) | Key::Source(_));
                    self.handle_stored(ctx, key, bytes);
                }
                Incoming::Written(Key::DictionaryFile { version, .. }) => {
                    if let Some((write_ver, written)) = &mut self.dictionary_writes {
                        if *write_ver == version {
                            *written += 1;
                            // Written last, so an interrupted download is never taken as complete
                            if *written == WEB_DICTIONARY_FILES.len() {
                                storage::write(&self.inbox, ctx, Key::DictionaryVersion, write_ver.as_bytes());
                                self.dictionary_writes = None;
                            }
                        }
                    }
                    #[cfg(target_arch = "wasm32")]
                    if let Some(upd) = &mut self.dictionary_update {
                        if upd.new_version == version && !upd.finishing_version_write {
                            upd.next_index += 1;
                            if let Some(&next_name) = WEB_DICTIONARY_FILES.get(upd.next_index) {
                                platform::download_dictionary_file(&self.inbox, ctx, &upd.new_version, next_name);
                            } else {
                                upd.finishing_version_write = true;
                                storage::write(&self.inbox, ctx, Key::DictionaryVersion, upd.new_version.as_bytes());
                            }
                        }
                    }
                }
                Incoming::Written(Key::DictionaryVersion) => {
                    #[cfg(target_arch = "wasm32")]
                    if self.dictionary_update.as_ref().is_some_and(|u| u.finishing_version_write) {
                        if let Some(upd) = self.dictionary_update.take() {
                            storage::remove_dictionary_version(&self.inbox, ctx, &upd.old_version);
                            timeline::note(format!("dictionary {} ready for next reload", upd.new_version));
                            self.update_available = true;
                        }
                    }
                }
                Incoming::Written(_) => {}
                Incoming::StoredBooks(ids) => {
                    self.stored_books = Some(ids);
                    self.books_known();
                }
                Incoming::Persistent(granted) => {
                    platform::log(&format!("Persistent storage {}", if granted { "granted" } else { "refused" }));
                    self.persistent = Some(granted);
                }
                Incoming::StorageError(e) => {
                    log::warn!("Storage: {e}");
                    self.storage_error.get_or_insert(e);
                }
                Incoming::Font { name, bytes, primary } => {
                    let start = Instant::now();
                    self.font_manager.add_base_font(name.clone(), bytes, primary);
                    self.font_manager.apply_if_needed(&self.font_settings, ctx);
                    timeline::note(format!("font {name} added in {:.0} ms", timeline::since(start)));
                }
                Incoming::DownloadedFont { id, bytes } => {
                    self.font_manager.on_downloaded(id, bytes, &self.font_settings, &self.inbox, ctx);
                }
                Incoming::Error(e) => self.errors.push(e),
                Incoming::SyncSignIn(result) => {
                    self.account.finish_sign_in(result, ctx);
                    self.first_sync = true;
                }
            }
        }
        if !deferred.is_empty() {
            ctx.request_repaint();
        }
        for message in deferred {
            self.inbox.push(message);
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        for file in dropped {
            platform::read_dropped(&self.inbox, file, ctx);
        }
    }

    fn handle_stored(&mut self, ctx: &egui::Context, key: Key, bytes: Option<Vec<u8>>) {
        match key {
            Key::State => {
                let state = SavedState::load(bytes.as_deref());
                self.settings = state.settings;
                self.edited_settings = state.settings;
                self.srs_settings = state.srs.clamped();
                self.edited_srs_settings = self.srs_settings;
                self.srs_forecast_days = srs::sanitize_chart_days(state.srs_forecast_days);
                self.srs_accuracy_days = srs::sanitize_chart_days(state.srs_accuracy_days);
                self.log_scales = std::array::from_fn(|i| state.log_scales.get(i).copied().unwrap_or(DEFAULT_LOG_SCALES[i]));
                self.debug = state.debug;
                self.reader_font_size = state.reader_font_size.clamp(*reader::FONT_SIZES.start(), *reader::FONT_SIZES.end());
                self.reader_vertical = state.reader_vertical;
                self.reader_paginate = state.reader_paginate;
                self.reader_highlight = state.reader_highlight;
                self.reader_pitch_gap = state.reader_pitch_gap.clamp(*reader::PITCH_GAPS.start(), *reader::PITCH_GAPS.end());
                self.reader_bar_hide_secs = state.reader_bar_hide_secs.clamp(*reader::BAR_HIDE_SECS.start(), *reader::BAR_HIDE_SECS.end());
                self.stats_tab = state.stats_tab;
                self.stats_columns = state.stats_columns;
                self.theme_mode = state.theme_mode;
                self.color_settings = state.colors.clamped();
                self.font_settings = state.fonts.sanitized();
                self.reader_books = state.reader_books.clone();
                self.settings_modified = state.settings_modified;
                self.stamped_settings = Some(SettingsRecord::of(&state));
                self.removed = state.removed.clone();
                self.wanted_reader = if state.view.flashcards { None } else { state.view.reading };
                self.wanted_flashcards = if state.view.flashcards { state.view.reading } else { None };
                self.view_state = state.view.clone();
                self.wanted_shown = state.shown;
                self.first_book = state.view.reading.or(state.shown);
                self.saved_ids = state.books.iter().map(|b| b.id).collect();
                self.next_id = state.next_id;
                if !state.books.is_empty() {
                    self.ask_persistence(ctx);
                }
                self.to_restore = state.books.clone();
                self.saved = Some(state);
                self.state_loaded = true;
                self.books_known();
            }
            Key::Reviews => {
                let loaded = bytes.as_deref().map(srs::decode_jsonl).unwrap_or_default();
                self.reviews = loaded.clone();
                self.reviews_version += 1;
                self.saved_reviews = Some(loaded);
                self.reviews_loaded = true;
            }
            Key::DictionaryVersion => {
                if let DictionaryState::Checking { stored_missing } = &mut self.dictionary {
                    let stored = bytes
                        .and_then(|b| String::from_utf8(b).ok())
                        .map(|v| v.trim().to_string())
                        .filter(|v| !v.is_empty());
                    match stored {
                        Some(version) => {
                            #[cfg(target_arch = "wasm32")]
                            self.read_stored_dictionary(ctx, version);
                            #[cfg(not(target_arch = "wasm32"))]
                            let _ = version;
                        }
                        None => *stored_missing = true,
                    }
                }
            }
            Key::DictionaryFile { version: file_ver, name } => {
                #[cfg(not(target_arch = "wasm32"))]
                let _ = (file_ver, name, bytes);
                #[cfg(target_arch = "wasm32")]
                if let DictionaryState::Loading { version, compressed, received, from_storage: true, .. } = &mut self.dictionary {
                    if *version != file_ver {
                        return;
                    }
                    match bytes {
                        Some(bytes) => {
                            compressed.push((name.clone(), bytes));
                            *received += 1;
                            if *received == WEB_DICTIONARY_FILES.len() {
                                self.load_times.fetched("reading the dictionary");
                            }
                            // One file at a time, to keep memory low
                            let next = WEB_DICTIONARY_FILES.iter().position(|f| *f == name).and_then(|i| WEB_DICTIONARY_FILES.get(i + 1));
                            if let Some(next) = next {
                                storage::read(&self.inbox, ctx, Key::DictionaryFile { version: file_ver, name: (*next).to_string() });
                            }
                        }
                        // Incomplete cache (or upgrading from flat dict/*.zst): fall back to downloading
                        None => {
                            self.unpacking = None;
                            self.failed_stored_version = Some(file_ver);
                            match self.remote_dictionary.clone() {
                                Some(Some(remote)) => self.start_download(ctx, remote),
                                Some(None) => self.dictionary = DictionaryState::Failed("stored dictionary is incomplete; connect to download it".into()),
                                None => self.dictionary = DictionaryState::Checking { stored_missing: true },
                            }
                        }
                    }
                }
            }
            Key::Analysis(id) => {
                let Some(pos) = self.restoring.iter().position(|b| b.id == id) else { return };
                let Some(dictionary) = self.dictionary_version() else { return };
                let key = CacheKey { build: BUILD_ID, dictionary: &dictionary, include_particles: self.settings.include_particles };
                let saved = self.restoring[pos].clone();
                let settings = self.settings;
                let start = Instant::now();
                let book = self.load_times.timed("restoring books", || bytes.and_then(|b| Book::from_analysis(saved, b, &key, &settings)));
                if book.is_none() {
                    timeline::note(format!("{}: to analyze again ({:.0} ms)", self.restoring[pos].name, timeline::since(start)));
                }
                match book {
                    // Its word lists are built next, in `do_work`; it stays in `restoring` until they are
                    Some(book) => self.decoded.push(book),
                    // Missing, or made by another build or dictionary: analyze the book again
                    None => storage::read(&self.inbox, ctx, Key::Source(id)),
                }
            }
            Key::Source(id) => {
                let mut bytes = bytes;
                let restoring = self.restoring.iter().position(|b| b.id == id);
                if let Some(hash) = self.sync_reads.remove(&id) {
                    if let Some(engine) = self.account.engine() {
                        let mut file = if restoring.is_some() { bytes.clone() } else { bytes.take() };
                        // Only the book itself is uploaded: a stored copy that is not (an older version of the app could
                        // store a file twice over in Safari) waits for the file to be opened again
                        if let Some(stored) = file.as_ref().filter(|stored| sync::content_hash(stored) != hash) {
                            let name = self.saved_name(id);
                            let message = format!(
                                "{name}: the copy stored in this browser is damaged ({} bytes), so it is not synced; open the file again to repair it",
                                stored.len()
                            );
                            platform::log(&format!("jpfe sync: {message}"));
                            self.errors.push(message);
                            self.damaged.insert(id);
                            file = None;
                        }
                        engine.borrow_mut().source(&hash, file);
                    }
                }
                if self.hashing == Some(id) {
                    self.hashing = None;
                    match &bytes {
                        Some(file) => self.set_hash(id, sync::content_hash(file)),
                        None => _ = self.unhashable.insert(id),
                    }
                }
                let Some(pos) = restoring else { return };
                let mut saved = self.restoring.remove(pos);
                // Read again for a new build: named by its hash if it was not yet (states saved before sync)
                if saved.hash.is_none() {
                    saved.hash = bytes.as_deref().map(sync::content_hash);
                }
                let start = Instant::now();
                let parsed = self.load_times.timed("reading books", || bytes.map(|b| PendingBook::parse(saved.id, &saved.file_name, b, saved.learned)));
                timeline::note(format!("{}: file parsed in {:.0} ms", saved.name, timeline::since(start)));
                match parsed {
                    Some(Ok(mut book)) => {
                        // Its saved entry as it was (the name may come from another device), with its hash
                        book.saved = SavedBook { id: book.saved.id, file_name: book.saved.file_name, ..saved };
                        self.push_pending(book);
                    }
                    Some(Err(e)) => self.errors.push(format!("{e:#}")),
                    None => self.errors.push(format!("{}: the stored file is missing; open it again", saved.name)),
                }
            }
            Key::Font(id) => {
                self.font_manager.on_stored(id, bytes, &self.font_settings, &self.inbox, ctx);
            }
        }
    }

    /// Queue a book to analyze: the last selected book first, then the others by id (their order on screen),
    /// whatever order their files are read in.
    fn push_pending(&mut self, book: PendingBook) {
        let rank = |id: u64| (Some(id) != self.first_book, id);
        let new = rank(book.saved.id);
        let pos = self.pending.iter().position(|b| rank(b.saved.id) > new).unwrap_or(self.pending.len());
        self.pending.insert(pos, book);
    }

    /// Once both the saved state and the stored books are known: the id of the next new book, which is after
    /// both, and a message about books stored but missing from the saved state (kept, never overwritten).
    fn books_known(&mut self) {
        let (true, Some(stored)) = (self.state_loaded, &self.stored_books) else { return };
        self.next_id = next_book_id(self.next_id, &self.saved_ids, stored);
        let unlisted: Vec<String> = stored.iter().filter(|id| !self.saved_ids.contains(id)).map(|id| format!("books/{id}")).collect();
        if !unlisted.is_empty() {
            let books = if unlisted.len() == 1 { "a book".to_string() } else { format!("{} books", unlisted.len()) };
            self.errors.push(format!("Files of {books} missing from the book list are kept in this browser's storage: {}", unlisted.join(", ")));
        }
    }

    /// Ask the browser to keep the stored books (once).
    fn ask_persistence(&mut self, ctx: &egui::Context) {
        if !std::mem::replace(&mut self.persistence_asked, true) {
            storage::persist(&self.inbox, ctx);
        }
    }

    /// The dictionary version in use, or being loaded. Cached analyses only need this, not
    /// the dictionary itself, so books are restored while the dictionary is still unpacked.
    fn dictionary_version(&self) -> Option<String> {
        match &self.dictionary {
            DictionaryState::Ready { version, .. } | DictionaryState::Loading { version, .. } => Some(version.clone()),
            DictionaryState::Checking { .. } | DictionaryState::Failed(_) => None,
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code, unused_variables))]
    fn start_download(&mut self, ctx: &egui::Context, version: String) {
        if self.failed_stored_version.take().is_some_and(|old| old != version) {
            self.reanalyze_books(ctx);
        }
        self.load_times.fetching_since = Some(Instant::now());
        // Also removes files stored by older versions of the app
        storage::remove_dictionary(&self.inbox, ctx);
        #[cfg(target_arch = "wasm32")]
        platform::download_dictionary(&self.inbox, ctx, &version);
        self.dictionary_writes = Some((version.clone(), 0));
        self.dictionary = DictionaryState::Loading { version, from_storage: false, compressed: Vec::new(), files: HashMap::new(), received: 0 };
    }

    /// Add a ready book, keeping import order and the shown book.
    fn insert_book(&mut self, book: Book) {
        let shown_id = self.wanted_shown.or_else(|| self.books.get(self.shown).map(|b| b.id));
        self.books.push(book);
        self.books.sort_by_key(|b| b.id);
        if let Some(pos) = shown_id.and_then(|id| self.books.iter().position(|b| b.id == id)) {
            self.shown = pos;
            if self.wanted_shown == Some(self.books[pos].id) {
                self.wanted_shown = None;
            }
        }
        self.generation += 1;
    }

    /// Get the dictionary ready, restore saved books, and tokenize pending ones, a little per frame.
    fn do_work(&mut self, ctx: &egui::Context) {
        if self.state_loaded && !self.to_restore.is_empty() && self.dictionary_version().is_some() {
            // The last selected book first, alone, so that it is ready (or analyzed) before the others; they are
            // read once it is no longer being read
            let first = self.first_book.and_then(|id| self.to_restore.iter().position(|b| b.id == id));
            let reading_first = self.first_book.is_some_and(|id| self.restoring.iter().any(|b| b.id == id));
            let batch = match first {
                Some(pos) => vec![self.to_restore.remove(pos)],
                None if reading_first => Vec::new(),
                None => std::mem::take(&mut self.to_restore),
            };
            for saved in batch {
                storage::read(&self.inbox, ctx, Key::Analysis(saved.id));
                self.restoring.push(saved);
            }
        }
        // Word lists of a restored book, in the frame's time
        if let Some(defs) = self.lookup.as_ref().map(|l| &l.words) {
            let mut updated = false;
            for book in &mut self.books {
                if !book.definitions_applied {
                    book.apply(&self.settings, Some(defs));
                    updated = true;
                }
            }
            if updated {
                self.generation += 1;
            }
        }
        if let Some(book) = self.decoded.first_mut() {
            let deadline = self.frame_started + WORK_PER_FRAME;
            let definitions = self.lookup.as_ref().map(|l| &l.words);
            match timeline::step("restoring a book", || book.step(deadline, definitions)) {
                Some(false) => {}
                Some(true) => timeline::step("finishing a restored book", || {
                    let book = self.decoded.remove(0).finish(&self.settings, self.lookup.as_ref().map(|l| &l.words));
                    self.restoring.retain(|b| b.id != book.id);
                    self.insert_book(book);
                }),
                // Damaged: analyze the book again from its file (it stays in `restoring` until it is read)
                None => {
                    let id = self.decoded.remove(0).id();
                    timeline::note(format!("book {id}: stored analysis damaged, analyzed again"));
                    storage::read(&self.inbox, ctx, Key::Source(id));
                }
            }
            ctx.request_repaint();
        }
        if self.state_loaded && self.to_restore.is_empty() && self.restoring.is_empty() && self.load_times.books.is_none() {
            self.load_times.books = Some(self.load_times.started.elapsed().as_secs_f64());
        }

        #[cfg(target_arch = "wasm32")]
        if timeline::step("dictionary", || self.prepare_dictionary(ctx)) {
            ctx.request_repaint();
            return;
        }
        let Some(dictionary) = self.dictionary_version() else { return };

        let all_ready = self.state_loaded && self.to_restore.is_empty() && self.restoring.is_empty() && self.pending.is_empty();
        if all_ready && self.load_times.total.is_none() {
            self.load_times.total = Some(self.load_times.started.elapsed().as_secs_f64());
            if let Some(summary) = self.load_times.summary() {
                platform::log(&summary);
            }
        }
        #[cfg(target_arch = "wasm32")]
        if all_ready && self.dictionary_update.is_none() && !self.update_available {
            if let DictionaryState::Ready { version, .. } = &self.dictionary {
                if let Some(new_ver) = should_background_update(version, self.remote_dictionary.as_ref()) {
                    let new_version = new_ver.to_string();
                    self.dictionary_update = Some(BackgroundDictionaryUpdate {
                        old_version: version.clone(),
                        new_version: new_version.clone(),
                        next_index: 0,
                        finishing_version_write: false,
                    });
                    platform::download_dictionary_file(&self.inbox, ctx, &new_version, WEB_DICTIONARY_FILES[0]);
                }
            }
        }

        let DictionaryState::Ready { tokenizer, .. } = &mut self.dictionary else { return };
        if let (Some(job), Some(lookup)) = (self.unknown_export.as_mut(), self.lookup.as_ref()) {
            if let Some(book) = self.books.iter().find(|b| b.id == job.book_id) {
                let deadline = Instant::now() + WORK_PER_FRAME;
                match job.scanner.step(book.chapter_texts(), tokenizer, &lookup.words, || Instant::now() >= deadline) {
                    Ok(false) => {
                        ctx.request_repaint();
                    }
                    Ok(true) => {
                        let job = self.unknown_export.take().unwrap();
                        let report = job.scanner.finish();
                        let bytes = jpfe::missing::format_tsv(&report.entries).into_bytes();
                        let file_name = format!("{}_unknown_words.tsv", job.book_name);
                        self.last_unknown_export = Some((job.book_id, self.generation, file_name.clone(), bytes.clone()));
                        if let Err(e) = platform::save_file(&file_name, bytes, FileKind::Tsv) {
                            self.errors.push(format!("Export failed: {e:#}"));
                        }
                    }
                    Err(e) => {
                        self.unknown_export = None;
                        self.errors.push(format!("Unknown word export failed: {e:#}"));
                    }
                }
            } else {
                self.unknown_export = None;
            }
        }
        let Some(book) = self.pending.first_mut() else { return };
        let started = Instant::now();
        let stepped = timeline::step("analyzing a book", || book.step(tokenizer, self.settings.include_particles, started + WORK_PER_FRAME));
        self.load_times.add("analyzing books", started.elapsed().as_secs_f64());
        match stepped {
            Ok(false) => {}
            Ok(true) => timeline::step("finishing an analysis", || {
                let start = Instant::now();
                let definitions = self.lookup.as_ref().map(|l| &l.words);
                let book = self.pending.remove(0).finish(&self.settings, definitions);
                let key = CacheKey { build: BUILD_ID, dictionary: &dictionary, include_particles: self.settings.include_particles };
                let bytes = book.analysis_bytes(&key);
                timeline::note(format!("{}: analyzed; word lists and encoding {:.0} ms", book.name, timeline::since(start)));
                storage::write(&self.inbox, ctx, Key::Analysis(book.id), &bytes);
                self.insert_book(book);
            }),
            Err(e) => {
                let book = self.pending.remove(0);
                self.errors.push(format!("{}: {e:#}", book.saved.name));
            }
        }
        ctx.request_repaint();
    }

    /// Web: pick the stored or the downloaded dictionary, and unpack it; true while busy.
    #[cfg(target_arch = "wasm32")]
    fn prepare_dictionary(&mut self, ctx: &egui::Context) -> bool {
        match &mut self.dictionary {
            DictionaryState::Checking { stored_missing } => {
                if *stored_missing {
                    let remote = self.remote_dictionary.as_ref().map(|r| r.as_deref());
                    match decide_dictionary(Some(None), remote) {
                        DictionaryAction::Download(v) => self.start_download(ctx, v.to_string()),
                        DictionaryAction::Fail => self.dictionary = DictionaryState::Failed("could not download it".into()),
                        DictionaryAction::Wait | DictionaryAction::UseStored(_) => {}
                    }
                }
                true
            }
            DictionaryState::Loading { version, from_storage, compressed, files, .. } => {
                // A file at a time, a little of it each frame, in what is left of the frame's time
                if self.unpacking.is_none() {
                    if let Some((name, bytes)) = compressed.pop() {
                        match platform::Unpacker::new(bytes) {
                            Ok(unpacker) => self.unpacking = Some((name, unpacker)),
                            Err(e) => {
                                self.dictionary = DictionaryState::Failed(format!("Unpacking {name}: {e}"));
                                return true;
                            }
                        }
                    }
                }
                if let Some((name, unpacker)) = &mut self.unpacking {
                    let deadline = self.frame_started + WORK_PER_FRAME;
                    match self.load_times.timed("unpacking", || unpacker.step(deadline)) {
                        Ok(Some(data)) => {
                            timeline::note(format!(
                                "{name} unpacked: {} in {:.0} ms over {} frames (at most {:.0} ms in one)",
                                timeline::size(data.len()),
                                unpacker.total_ms,
                                unpacker.frames,
                                unpacker.longest_ms
                            ));
                            files.insert(name.clone(), data);
                            self.unpacking = None;
                        }
                        Ok(None) => {}
                        Err(e) => {
                            self.dictionary = DictionaryState::Failed(format!("Unpacking {name}: {e}"));
                            self.unpacking = None;
                        }
                    }
                } else if files.len() == WEB_DICTIONARY_FILES.len() {
                    let (version, mut files) = (version.clone(), std::mem::take(files));
                    let start = Instant::now();
                    log::info!("Dictionary {version} {}", if *from_storage { "from storage" } else { "downloaded" });
                    let tokenizer = self.load_times.timed("loading the dictionary", || jpfe::tokenizer::tokenizer_from_files(|name| files.remove(name), true));
                    match self.load_times.timed("loading the definitions", || Lookup::from_files(|name| files.remove(name))) {
                        Ok(lookup) => self.lookup = Some(lookup),
                        Err(e) => self.errors.push(format!("Definitions unavailable: {e:#}")),
                    }
                    self.dictionary = match tokenizer {
                        Ok(tokenizer) => DictionaryState::Ready { tokenizer: Box::new(tokenizer), version },
                        Err(e) => DictionaryState::Failed(format!("{e:#}")),
                    };
                    timeline::note(format!("dictionary and definitions loaded in {:.0} ms", timeline::since(start)));
                }
                true
            }
            DictionaryState::Ready { .. } | DictionaryState::Failed(_) => false,
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn read_stored_dictionary(&mut self, ctx: &egui::Context, version: String) {
        self.load_times.fetching_since = Some(Instant::now());
        // The others are read one after the other, as each one arrives
        storage::read(&self.inbox, ctx, Key::DictionaryFile { version: version.clone(), name: WEB_DICTIONARY_FILES[0].to_string() });
        self.dictionary = DictionaryState::Loading { version, from_storage: true, compressed: Vec::new(), files: HashMap::new(), received: 0 };
    }

    /// Everything to remember, written whenever it changes.
    fn current_state(&self) -> SavedState {
        let mut books: Vec<SavedBook> = self
            .books
            .iter()
            .map(Book::saved)
            .chain(self.pending.iter().map(|b| b.saved.clone()))
            .chain(self.restoring.iter().chain(&self.to_restore).cloned())
            .collect();
        books.sort_by_key(|b| b.id);
        SavedState {
            settings: self.settings,
            log_scales: self.log_scales.to_vec(),
            debug: self.debug,
            reader_font_size: self.reader_font_size,
            reader_vertical: self.reader_vertical,
            reader_paginate: self.reader_paginate,
            reader_highlight: self.reader_highlight,
            reader_pitch_gap: self.reader_pitch_gap,
            reader_bar_hide_secs: self.reader_bar_hide_secs,
            stats_tab: self.stats_tab,
            stats_columns: self.stats_columns,
            theme_mode: self.theme_mode,
            colors: self.color_settings,
            srs: self.srs_settings,
            srs_forecast_days: self.srs_forecast_days,
            srs_accuracy_days: self.srs_accuracy_days,
            fonts: self.font_settings.clone(),
            settings_modified: self.settings_modified,
            reader_books: self.reader_books.clone(),
            view: self.view_state.clone(),
            removed: self.removed.clone(),
            shown: self.wanted_shown.or_else(|| self.books.get(self.shown).map(|b| b.id)),
            next_id: self.next_id,
            books,
        }
    }

    fn save_state(&mut self, ctx: &egui::Context) {
        if !self.state_loaded || !self.reviews_loaded {
            return;
        }
        self.stamp_settings(ctx);
        let state = self.current_state();
        if self.saved.as_ref() != Some(&state) {
            if let Ok(json) = serde_json::to_vec(&state) {
                storage::write(&self.inbox, ctx, Key::State, &json);
            }
            self.saved = Some(state);
            self.touch_sync(ctx);
        }
    }

    fn srs_states(&mut self) -> &HashMap<String, srs::CardState> {
        let key = (self.reviews_version, self.srs_settings.target_retention.to_bits());
        if self.srs_states_cache.as_ref().is_none_or(|(v, r, _)| (*v, *r) != key) {
            let states = srs::replay(&self.reviews, &self.srs_settings);
            self.srs_states_cache = Some((key.0, key.1, states));
        }
        &self.srs_states_cache.as_ref().unwrap().2
    }

    fn srs_daily_accuracy(&mut self, today: u64, days: usize) -> &[srs::DailyReviewAccuracy] {
        let key = (self.reviews_version, today, days);
        if self.srs_accuracy_cache.as_ref().is_none_or(|(v, d, n, _)| (*v, *d, *n) != key) {
            let series = srs::daily_review_accuracy(&self.reviews, today, days);
            self.srs_accuracy_cache = Some((key.0, key.1, key.2, series));
        }
        &self.srs_accuracy_cache.as_ref().unwrap().3
    }

    fn available_new_srs_cards(&self, states: &HashMap<String, srs::CardState>, max_needed: usize) -> usize {
        if self.books.is_empty() || max_needed == 0 {
            return 0;
        }
        let deleted = srs::deleted_words(&self.reviews);
        let known_elsewhere: HashSet<&str> = self.books.iter().flat_map(|b| b.learned_words()).collect();
        let mut seen: HashSet<&str> = HashSet::new();
        for book in &self.books {
            let start = book.learned.map_or(0, |p| p + 1);
            for chapter_words in book.words.get(start..).into_iter().flatten() {
                for w in chapter_words {
                    let key = w.as_str();
                    if deleted.contains(key) || states.contains_key(key) || known_elsewhere.contains(key) {
                        continue;
                    }
                    if let Some(lookup) = &self.lookup {
                        if !lookup.words.contains(jpfe::tokenizer::base_word_of_key(key)) {
                            continue;
                        }
                    }
                    if seen.insert(key) && seen.len() >= max_needed {
                        return seen.len();
                    }
                }
            }
        }
        seen.len()
    }

    fn srs_forecast(&mut self, today: u64, days: usize) -> &[srs::ForecastDay] {
        let clamped = self.srs_settings.clamped();
        let key = ForecastCacheKey {
            reviews_version: self.reviews_version,
            today,
            days,
            target_retention_bits: clamped.target_retention.to_bits(),
            daily_budget: clamped.daily_budget,
            max_new_per_day: clamped.max_new_per_day,
            alpha_bits: clamped.alpha.to_bits(),
            books_generation: self.generation,
            learned: self.books.iter().map(|b| b.learned).collect(),
            has_lookup: self.lookup.is_some(),
        };
        if self.srs_forecast_cache.as_ref().is_none_or(|(k, _)| *k != key) {
            let _ = self.srs_states();
            let states = &self.srs_states_cache.as_ref().unwrap().2;
            let available_new = self.available_new_srs_cards(states, days.saturating_mul(clamped.max_new_per_day));
            let series = srs::forecast_incoming_reviews(states, today, days, &clamped, available_new);
            self.srs_forecast_cache = Some((key, series));
        }
        &self.srs_forecast_cache.as_ref().unwrap().1
    }

    fn import_reviews(&mut self, ctx: &egui::Context, name: &str, bytes: &[u8]) {
        let report = srs::decode_jsonl_report(bytes);
        if report.events.is_empty() {
            self.reviews_import_status = Some(format!("{name}: no valid review events found"));
            return;
        }
        let before = self.reviews.len();
        let merged = srs::merge_reviews(&self.reviews, &report.events);
        let added = merged.len().saturating_sub(before);
        self.reviews = merged;
        self.reviews_version += 1;
        if let Some(fc) = &mut self.flashcards {
            fc.reset_current();
        }
        self.ask_persistence(ctx);
        self.save_reviews(ctx);
        let cards = srs::replay(&self.reviews, &self.srs_settings).len();
        let mut status = format!("Imported {} events from {name} ({added} new; {cards} cards total)", report.parsed_lines);
        if report.skipped_lines > 0 {
            status.push_str(&format!(" · {} invalid lines skipped", report.skipped_lines));
        }
        self.reviews_import_status = Some(status);
    }

    fn save_reviews(&mut self, ctx: &egui::Context) {
        if !self.state_loaded || !self.reviews_loaded {
            return;
        }
        if self.saved_reviews.as_ref() != Some(&self.reviews) {
            let bytes = srs::encode_jsonl(&self.reviews);
            storage::write(&self.inbox, ctx, Key::Reviews, &bytes);
            self.saved_reviews = Some(self.reviews.clone());
            if let Some(engine) = self.account.engine() {
                engine.borrow_mut().touch_reviews(ctx.input(|i| i.time), self.reviews.clone());
            }
        }
    }

    /// The synced settings as chosen (the word-list settings being edited, rather than the ones the lists
    /// were last built with).
    fn synced_settings(&self) -> SettingsRecord {
        SettingsRecord {
            modified: self.settings_modified,
            settings: self.edited_settings,
            log_scales: self.log_scales.to_vec(),
            reader_font_size: self.reader_font_size,
            reader_vertical: self.reader_vertical,
            reader_paginate: self.reader_paginate,
            reader_highlight: self.reader_highlight,
            reader_pitch_gap: self.reader_pitch_gap,
            reader_bar_hide_secs: self.reader_bar_hide_secs,
            theme_mode: self.theme_mode,
            colors: self.color_settings,
            srs: self.edited_srs_settings,
            srs_forecast_days: self.srs_forecast_days,
            srs_accuracy_days: self.srs_accuracy_days,
            fonts: self.font_settings.clone(),
        }
    }

    /// Stamp the synced settings with the time they changed (once a slider is let go).
    fn stamp_settings(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        let current = self.synced_settings();
        if let Some(stamped) = &self.stamped_settings {
            // Changed here, rather than taken with its time from another device
            if current.modified == stamped.modified && (SettingsRecord { modified: stamped.modified, ..current }) != *stamped {
                self.settings_modified = stamp(self.settings_modified);
            }
        }
        self.stamped_settings = Some(self.synced_settings());
    }

    /// This device's synced records.
    fn local_records(&self) -> SyncDoc {
        let mut state = self.current_state();
        state.settings = self.edited_settings;
        state.srs = self.edited_srs_settings;
        sync::local_doc(&state)
    }

    /// Tell the sync when the synced records changed.
    fn touch_sync(&mut self, ctx: &egui::Context) {
        let Some(engine) = self.account.engine() else { return };
        let records = self.local_records();
        if self.synced.as_ref() != Some(&records) {
            self.synced = Some(records.clone());
            engine.borrow_mut().touch(ctx.input(|i| i.time), records);
        }
    }

    /// Run the sync (when signed in): name the books saved before sync by their hash, then let the sync engine
    /// handle its replies and start what is due.
    fn sync_step(&mut self, ctx: &egui::Context) {
        self.account.check_revoked();
        let Some(engine) = self.account.engine() else {
            self.synced = None;
            return;
        };
        // New books get ids after the saved and stored ones (downloaded ones too)
        if !self.state_loaded || self.stored_books.is_none() {
            return;
        }
        if self.hashing.is_none() {
            if let Some(book) = self.books.iter().find(|b| b.hash.is_none() && !self.unhashable.contains(&b.id)) {
                self.hashing = Some(book.id);
                storage::read(&self.inbox, ctx, Key::Source(book.id));
            }
        }
        let wait = engine.borrow_mut().poll(ctx.input(|i| i.time), self);
        if let Some(wait) = wait {
            ctx.request_repaint_after(Duration::from_secs_f64(wait.clamp(0.0, 3600.0)));
        }
    }

    /// A book's name, at any stage.
    fn saved_name(&self, id: u64) -> String {
        self.current_state().books.into_iter().find(|b| b.id == id).map(|b| b.name).unwrap_or_default()
    }

    /// The name of the book with this hash, at any stage.
    fn book_with_hash(&self, hash: &str) -> Option<String> {
        self.current_state().books.into_iter().find(|b| b.hash.as_deref() == Some(hash)).map(|b| b.name)
    }

    /// Change a book's saved entry (name, progress, hash, time), at any stage.
    fn set_book(&mut self, saved: SavedBook) {
        let id = saved.id;
        if let Some(book) = self.books.iter_mut().find(|b| b.id == id) {
            book.name = saved.name;
            book.learned = saved.learned.map(|pos| pos.min(book.chapters.len().saturating_sub(1)));
            book.hash = saved.hash;
            book.modified = saved.modified;
            self.generation += 1;
            return;
        }
        for book in self.pending.iter_mut().filter(|b| b.saved.id == id) {
            book.saved = saved.clone();
        }
        for book in self.restoring.iter_mut().chain(self.to_restore.iter_mut()).filter(|b| b.id == id) {
            *book = saved.clone();
        }
        for book in self.decoded.iter_mut().filter(|b| b.id() == id) {
            *book.saved_mut() = saved.clone();
        }
    }

    fn set_hash(&mut self, id: u64, hash: String) {
        if let Some(mut saved) = self.current_state().books.into_iter().find(|b| b.id == id) {
            saved.hash = Some(hash);
            self.set_book(saved);
        }
    }

    /// Take what is newer in another device's records (see [`sync::adopt`]).
    fn adopt_records(&mut self, remote: &SyncDoc) {
        let mut state = self.current_state();
        state.settings = self.edited_settings;
        state.srs = self.edited_srs_settings;
        let open = self.reader.as_ref().filter(|_| self.view == View::Reader).map(|r| r.book);
        let take_view = std::mem::replace(&mut self.first_sync, false)
            && !self.view_touched
            && open.is_none()
            && self.view != View::Flashcards;
        let adopted = sync::adopt(&mut state, remote, open, take_view);
        if adopted.settings {
            // The word lists are rebuilt next frame, as after editing the settings
            self.edited_settings = state.settings;
            self.edited_srs_settings = state.srs.clamped();
            self.srs_settings = self.edited_srs_settings;
            self.srs_forecast_days = srs::sanitize_chart_days(state.srs_forecast_days);
            self.srs_accuracy_days = srs::sanitize_chart_days(state.srs_accuracy_days);
            self.log_scales = std::array::from_fn(|i| state.log_scales.get(i).copied().unwrap_or(DEFAULT_LOG_SCALES[i]));
            self.reader_font_size = state.reader_font_size.clamp(*reader::FONT_SIZES.start(), *reader::FONT_SIZES.end());
            self.reader_vertical = state.reader_vertical;
            self.reader_paginate = state.reader_paginate;
            self.reader_highlight = state.reader_highlight;
            self.reader_pitch_gap = state.reader_pitch_gap.clamp(*reader::PITCH_GAPS.start(), *reader::PITCH_GAPS.end());
            self.reader_bar_hide_secs = state.reader_bar_hide_secs.clamp(*reader::BAR_HIDE_SECS.start(), *reader::BAR_HIDE_SECS.end());
            self.theme_mode = state.theme_mode;
            self.color_settings = state.colors.clamped();
            self.font_settings = state.fonts.sanitized();
            self.settings_modified = state.settings_modified;
            self.stamped_settings = Some(self.synced_settings());
        }
        for id in &adopted.books {
            if let Some(saved) = state.books.iter().find(|b| b.id == *id) {
                self.set_book(saved.clone());
            }
        }
        for &id in &adopted.removed {
            self.forget_book(id);
        }
        self.removed = state.removed;
        // A book left in the reader (behind the statistics) opens at its new place
        if self.reader.as_ref().is_some_and(|r| adopted.places.contains(&r.book)) {
            self.reader = None;
        }
        self.reader_books = state.reader_books;
        self.place_offer = adopted.offered;
        if adopted.view {
            self.view_state = state.view.clone();
            self.wanted_reader = if state.view.flashcards { None } else { state.view.reading };
            self.wanted_flashcards = if state.view.flashcards { state.view.reading } else { None };
            if state.view.reading.is_none() && !state.view.flashcards {
                self.view = View::Statistics;
            }
        }
    }

    /// Take the records of the last sync again (the reader has left a book whose changes waited).
    fn adopt_again(&mut self) {
        let remote = self.account.engine().and_then(|engine| engine.borrow().remote().cloned());
        if let Some(remote) = remote {
            self.adopt_records(&remote);
        }
    }

    /// A book downloaded from another device: stored and analyzed, as a book opened here.
    fn add_downloaded(&mut self, hash: &str, record: &BookRecord, bytes: Vec<u8>, detail: &str) -> Result<(), sync::engine::Rejected> {
        use sync::engine::Rejected;
        let got = sync::content_hash(&bytes);
        if got != hash {
            let short = sync::dropbox::short;
            let message = format!(
                "the downloaded file is damaged: expected SHA-256 {}…, got {}… ({} bytes); {detail}",
                short(hash),
                short(&got),
                bytes.len()
            );
            platform::log(&format!("jpfe sync: {}: {message}", record.name));
            return Err(Rejected::Damaged(message));
        }
        if self.book_with_hash(hash).is_some() {
            return Ok(());
        }
        let id = self.next_id;
        self.next_id += 1;
        let ctx = self.ctx.clone();
        self.ask_persistence(&ctx);
        storage::write(&self.inbox, &ctx, Key::Source(id), &bytes);
        let start = Instant::now();
        let parsed = PendingBook::parse(id, &record.file_name, bytes, record.learned);
        timeline::note(format!("{}: downloaded, file parsed in {:.0} ms", record.name, timeline::since(start)));
        match parsed {
            Ok(mut book) => {
                book.saved.name = record.name.clone();
                book.saved.hash = Some(hash.to_string());
                book.saved.modified = record.modified;
                self.removed.remove(hash);
                self.push_pending(book);
                Ok(())
            }
            Err(e) => {
                storage::remove_book(&self.inbox, &ctx, id);
                Err(Rejected::Other(format!("{e:#}")))
            }
        }
    }

    /// Queue every loaded or restoring book to be tokenized and analyzed again.
    fn reanalyze_books(&mut self, ctx: &egui::Context) {
        self.unknown_export = None;
        self.last_unknown_export = None;
        for book in &mut self.pending {
            book.restart();
        }
        let books: Vec<PendingBook> = self.books.drain(..).map(Book::retokenize).collect();
        self.pending.splice(0..0, books);
        // Books being restored were analyzed with the old setting or dictionary too
        for book in std::mem::take(&mut self.decoded) {
            let id = book.id();
            match book.retokenize() {
                Some(book) => {
                    self.restoring.retain(|b| b.id != id);
                    self.pending.push(book);
                }
                // Its chapters are not decoded yet: from its file
                None => storage::read(&self.inbox, ctx, Key::Source(id)),
            }
        }
        self.generation += 1;
    }

    /// Rebuild the word lists once the edited settings differ, but not while a slider is dragged.
    fn apply_settings(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        let clamped_srs = self.edited_srs_settings.clamped();
        if clamped_srs != self.srs_settings {
            self.srs_settings = clamped_srs;
            self.edited_srs_settings = clamped_srs;
        }
        if self.edited_settings == self.settings {
            return;
        }
        let retokenize = self.edited_settings.include_particles != self.settings.include_particles;
        self.settings = self.edited_settings;
        if retokenize {
            self.reanalyze_books(ctx);
        } else {
            let definitions = self.lookup.as_ref().map(|l| &l.words);
            for book in &mut self.books {
                book.apply(&self.settings, definitions);
            }
            self.generation += 1;
        }
    }

    fn progress_key(&self, shown: usize) -> StatsKey {
        StatsKey { generation: self.generation, shown, learned: self.books.iter().map(|b| b.learned).collect() }
    }

    /// Words of each book not learned in the other books, recomputed when books or progress change.
    fn remaining_counts(&mut self) -> Vec<usize> {
        let key = self.progress_key(0);
        if self.remaining.as_ref().is_none_or(|(k, _)| *k != key) {
            self.remaining = Some((key, Book::remaining_counts(&self.books)));
        }
        self.remaining.as_ref().map(|(_, r)| r.clone()).unwrap_or_default()
    }

    fn settings_window(&mut self, ctx: &egui::Context, palette: Palette) {
        if self.show_settings && !self.settings_was_open {
            self.settings_open_epoch = self.settings_open_epoch.wrapping_add(1);
        }
        let mut numeric_rects = Vec::new();
        let mut open = self.show_settings;
        let epoch = self.settings_open_epoch;
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(380.0)
            .max_width(ctx.content_rect().width() - 24.0)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 48.0])
            .show(ctx, |ui| {
                // Slider tracks use the control fill, which is white on the white window
                ui.visuals_mut().widgets.inactive.bg_fill = palette.separator;
                ui.spacing_mut().slider_width = (ui.available_width() - 105.0).clamp(110.0, 230.0);
                // The settings scroll when the screen is too short for them (phones), under the title and above the
                // buttons, which stay in view. egui's own window scrolling left the end of the settings out of reach
                // on phones.
                let max_height = (ctx.content_rect().height() - 170.0).max(120.0);
                ui.push_id(("settings-session", epoch), |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt(("settings-scroll", epoch))
                        .max_height(max_height)
                        .auto_shrink([false, true])
                        .show(ui, |ui| self.settings_ui(ui, palette, &mut numeric_rects));
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Restore defaults").clicked() {
                        self.edited_settings = Settings::default();
                        self.edited_srs_settings = SrsSettings::default();
                        self.srs_forecast_days = srs::DEFAULT_CHART_DAYS;
                        self.srs_accuracy_days = srs::DEFAULT_CHART_DAYS;
                        self.reader_font_size = reader::DEFAULT_FONT_SIZE;
                        self.reader_vertical = reader::DEFAULT_VERTICAL;
                        self.reader_paginate = reader::DEFAULT_PAGINATE;
                        self.reader_highlight = reader::DEFAULT_HIGHLIGHT;
                        self.reader_pitch_gap = reader::DEFAULT_PITCH_GAP;
                        self.reader_bar_hide_secs = reader::DEFAULT_BAR_HIDE_SECS;
                        self.theme_mode = ThemeMode::default();
                        self.color_settings = ColorSettings::default();
                        self.font_settings = FontSettings::default();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(theme::primary_button("Done", palette)).clicked() {
                            self.show_settings = false;
                        }
                    });
                });
            });
        self.show_settings &= open;
        self.settings_was_open = self.show_settings;
        if !self.show_settings {
            numeric_rects.clear();
        }
        platform::set_numeric_input_rects(&numeric_rects, ctx.zoom_factor());
    }

    /// The settings, in the settings window.
    fn settings_ui(&mut self, ui: &mut Ui, palette: Palette, numeric_rects: &mut Vec<(egui::Rect, bool)>) {
        let note = |ui: &mut Ui, text: &str| {
            ui.label(RichText::new(text).small().color(palette.secondary_text));
            ui.add_space(4.0);
        };
        let section = |ui: &mut Ui, title: &str, body: &mut dyn FnMut(&mut Ui)| {
            egui::CollapsingHeader::new(title).default_open(false).show(ui, |ui| body(ui));
        };

        section(ui, "Appearance", &mut |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.theme_mode, ThemeMode::Auto, "Auto");
                ui.selectable_value(&mut self.theme_mode, ThemeMode::Light, "Light");
                ui.selectable_value(&mut self.theme_mode, ThemeMode::Dark, "Dark");
            });
            note(ui, "Auto follows your device or phone's light/dark mode.");
        });

        section(ui, "Colors", &mut |ui| {
            color_settings_ui(ui, &mut self.color_settings, palette, numeric_rects);
        });

        section(ui, "Fonts", &mut |ui| {
            font_settings_ui(ui, &mut self.font_settings, &mut self.font_manager, &self.inbox, palette);
        });

        section(ui, "Reader", &mut |ui| {
            ui.label("Reader font size");
            let mut font_size = round_decimals(f64::from(self.reader_font_size), 0);
            if numeric_slider(
                ui,
                "reader-font-size",
                &mut font_size,
                f64::from(*reader::FONT_SIZES.start())..=f64::from(*reader::FONT_SIZES.end()),
                1.0,
                0,
                "pt",
                palette,
                numeric_rects,
            ) {
                self.reader_font_size = font_size as f32;
            }
            note(ui, "In the reader, you can also pinch, or scroll with Shift held down.");

            ui.label("Intonation gap");
            let mut pitch_gap = round_decimals(f64::from(self.reader_pitch_gap), 2);
            if numeric_slider(
                ui,
                "reader-pitch-gap",
                &mut pitch_gap,
                f64::from(*reader::PITCH_GAPS.start())..=f64::from(*reader::PITCH_GAPS.end()),
                0.01,
                2,
                "×",
                palette,
                numeric_rects,
            ) {
                self.reader_pitch_gap = pitch_gap as f32;
            }
            note(ui, "Space above kana before pitch-accent lines, as a share of the font size.");

            ui.label("Reader text direction");
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.reader_vertical, true, "Vertical (縦書き)");
                ui.radio_value(&mut self.reader_vertical, false, "Horizontal (横書き)");
            });
            note(ui, "Vertical text reads from top to bottom, in columns from right to left.");
            ui.checkbox(&mut self.reader_paginate, "Paginate");
            note(ui, "One page at a time: drag the page sideways, or press the arrow keys, to turn it. Off, the text scrolls.");
            ui.checkbox(&mut self.reader_highlight, "Highlight words");
            note(ui, "Every word on a color for its part of speech, with its prefix, endings and suffixes in their own colors.");

            ui.label("Reader bar auto-hide");
            let mut hide_secs = round_decimals(f64::from(self.reader_bar_hide_secs), 1);
            if numeric_slider(
                ui,
                "reader-bar-hide",
                &mut hide_secs,
                f64::from(*reader::BAR_HIDE_SECS.start())..=f64::from(*reader::BAR_HIDE_SECS.end()),
                0.1,
                1,
                "s",
                palette,
                numeric_rects,
            ) {
                self.reader_bar_hide_secs = hide_secs as f32;
            }
            note(ui, "Seconds without interacting with the reader's top and bottom bars before they hide.");
        });

        section(ui, "Word lists", &mut |ui| {
            let s = &mut self.edited_settings;
            ui.label("Coverage target");
            numeric_slider(ui, "coverage-target", &mut s.target_percentage, 50.0..=100.0, 0.1, 1, "%", palette, numeric_rects);
            note(ui, "Each chapter's list stops once its words cover this share of the chapter's words.");

            ui.label("Minimum occurrences in the book");
            let mut min_count = s.min_book_count as f64;
            if numeric_slider(ui, "min-book-count", &mut min_count, 1.0..=20.0, 1.0, 0, "", palette, numeric_rects) {
                s.min_book_count = min_count.round() as usize;
            }
            note(ui, "Words that appear fewer times in the whole book are left out.");

            ui.label("Minimum chapters in the book");
            let mut min_chapters = s.min_chapters as f64;
            if numeric_slider(ui, "min-chapters", &mut min_chapters, 1.0..=20.0, 1.0, 0, "", palette, numeric_rects) {
                s.min_chapters = min_chapters.round() as usize;
            }
            note(ui, "Words found in fewer chapters are left out, so that a word repeated in a single scene is not listed.");

            ui.checkbox(&mut s.hide_previous_words, "Only words new to the book");
            note(ui, "Leave out words already listed in an earlier chapter of the same book.");

            ui.checkbox(&mut s.hide_katakana_words, "Leave out katakana-only words");
            note(ui, "Mostly loanwords such as パソコン or エルフ, which are often easy to guess.");

            ui.checkbox(&mut s.include_particles, "Include particles and auxiliary verbs (助詞・助動詞)");
            note(ui, "Changing this analyzes the books again.");
        });

        section(ui, "SRS Flashcards", &mut |ui| {
            ui.label("Target retention");
            let mut retention_pct = (self.edited_srs_settings.target_retention * 100.0).round();
            if numeric_slider(ui, "srs-retention", &mut retention_pct, 70.0..=95.0, 1.0, 0, "%", palette, numeric_rects) {
                self.edited_srs_settings.target_retention = (retention_pct / 100.0).clamp(0.70, 0.95);
            }
            note(ui, "Target recall probability (80–85% keeps reviews light while reading reinforces words).");

            ui.label("Daily review budget");
            let mut daily_budget = self.edited_srs_settings.daily_budget as f64;
            if numeric_slider(ui, "srs-daily-budget", &mut daily_budget, 50.0..=500.0, 1.0, 0, "", palette, numeric_rects) {
                self.edited_srs_settings.daily_budget = daily_budget.round() as usize;
            }
            note(ui, "Target total reviews per day used by the damped new-word pacing controller.");

            ui.label("Max new words per day");
            let mut max_new = self.edited_srs_settings.max_new_per_day as f64;
            if numeric_slider(ui, "srs-max-new", &mut max_new, 5.0..=100.0, 1.0, 0, "", palette, numeric_rects) {
                self.edited_srs_settings.max_new_per_day = max_new.round() as usize;
            }
            let now_ms = crate::state::now_millis();
            let today = srs::study_day(now_ms);
            let preview_states = srs::replay(&self.reviews, &self.edited_srs_settings);
            let quota = srs::daily_new_quota(&preview_states, today, &self.edited_srs_settings);
            note(
                ui,
                &format!("Live damping α: {:.2} · Today's new-word limit: {}", self.edited_srs_settings.alpha, quota),
            );
            ui.checkbox(&mut self.edited_srs_settings.prefer_kanji_front, "Prefer kanji on flashcard front");
            note(
                ui,
                "Show the kanji spelling on the front whenever the book uses it, even if kana is more frequent. Off, uses whichever spelling appears most often in the book.",
            );
            ui.checkbox(&mut self.edited_srs_settings.show_all_kanji_front, "Show all kanji spellings on flashcard front");
            note(
                ui,
                "When a word has multiple kanji spellings in the book, list all of them on the front (most frequent at the top, ties by first appearance).",
            );
            ui.label("Flashcard history swipe");
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(&mut self.edited_srs_settings.history_swipe_down, true, "Swipe down for history");
                ui.radio_value(&mut self.edited_srs_settings.history_swipe_down, false, "Swipe up for history");
            });
            note(
                ui,
                "Direction to swipe to revisit earlier cards; the opposite swipe moves back toward the current card.",
            );
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!self.reviews.is_empty(), egui::Button::new("Export reviews (.jsonl)"))
                    .clicked()
                {
                    if let Err(e) = platform::save_file("reviews.jsonl", srs::encode_jsonl(&self.reviews), FileKind::Jsonl) {
                        self.errors.push(format!("Export failed: {e:#}"));
                    }
                }
                if ui.button("Import reviews (.jsonl)").clicked() {
                    platform::pick_reviews_file(&self.inbox, ui.ctx());
                }
            });
            note(ui, "Importing merges with your existing reviews without overwriting newer history, and syncs via Dropbox if connected.");
            if let Some(status) = &self.reviews_import_status {
                note(ui, status);
            }
        });

        section(ui, "Dropbox sync", &mut |ui| {
            self.account.ui(ui, palette, &self.inbox);
        });

        section(ui, "How to use the reader", &mut |ui| {
            reader_help(ui, self.reader_vertical, self.reader_paginate, palette);
        });

        section(ui, "How to use flashcards", &mut |ui| {
            flashcards_help(ui, self.edited_srs_settings.history_swipe_down, palette);
        });

        section(ui, "Debug & About", &mut |ui| {
            ui.checkbox(&mut self.debug, "Show debug information");
            note(ui, "Load times, memory and storage errors, under the Open button.");
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let small = |text: &str| egui::RichText::new(text).small().color(palette.secondary_text);
                ui.label(small("Words are found with "));
                ui.hyperlink_to(small("UniDic").color(palette.accent), "https://clrd.ninjal.ac.jp/unidic/");
                ui.label(small(" (BSD) and "));
                ui.hyperlink_to(small("JMdict").color(palette.accent), "https://www.edrdg.org/wiki/index.php/JMdict-EDICT_Dictionary_Project");
                ui.label(small(", the property of the EDRDG, used under "));
                ui.hyperlink_to(small("CC BY-SA 4.0").color(palette.accent), "https://www.edrdg.org/edrdg/licence.html");
                ui.label(small("."));
            });
        });
    }

    fn leave_reader(&mut self) {
        self.reader_chapter_popup_open = false;
        match self.place_offer.take() {
            // A newer place from another device, not taken while the book was read: it opens there next time
            Some((id, place)) if self.reader.as_ref().is_some_and(|r| r.book == id) => {
                self.reader_books.insert(id, place);
                self.reader = None;
            }
            offer => {
                self.place_offer = offer;
                self.remember_place();
            }
        }
    }

    /// Show the reader on the book at `pos`, where it was left (in memory, or saved), or else at its first
    /// chapter. The book's *Learned up to* does not move it: readers often learn words chapters ahead.
    fn open_reader(&mut self, pos: usize) {
        let Some(book) = self.books.get(pos) else { return };
        if self.reader.as_ref().is_none_or(|r| r.book != book.id) {
            let reader = match self.reader_books.get(&book.id) {
                Some(saved) if saved.chapter < book.chapters.len() => {
                    let mut reader = Reader::new(book, saved.chapter);
                    reader.go_to(saved.offset, &saved.text);
                    reader
                }
                _ => Reader::new(book, 0),
            };
            self.reader = Some(reader);
        }
        self.reader_bars.show_now();
        self.view = View::Reader;
    }

    /// Show the SRS flashcards view feeding new words from the book at `pos`.
    fn open_flashcards(&mut self, pos: usize) {
        if self.view == View::Reader {
            self.leave_reader();
        }
        let Some(book) = self.books.get(pos) else { return };
        self.shown = pos;
        self.wanted_shown = None;
        self.wanted_reader = None;
        self.wanted_flashcards = None;
        match &mut self.flashcards {
            Some(fc) => fc.set_book(book.id),
            None => self.flashcards = Some(Flashcards::new(book.id)),
        }
        self.view = View::Flashcards;
    }

    /// Reopen the reader (or flashcards) on the book it showed when the app was closed, once that book is ready;
    /// then keep the saved view up to date.
    fn restore_view(&mut self) {
        if let Some(id) = self.wanted_flashcards {
            if let Some(pos) = self.books.iter().position(|b| b.id == id) {
                self.wanted_flashcards = None;
                self.open_flashcards(pos);
            } else if self.saved_book_name(id).is_none() || matches!(self.dictionary, DictionaryState::Failed(_)) {
                self.wanted_flashcards = None;
            }
            return;
        }
        if let Some(id) = self.wanted_reader {
            if let Some(pos) = self.books.iter().position(|b| b.id == id) {
                self.wanted_reader = None;
                self.open_reader(pos);
            } else if self.saved_book_name(id).is_none() || matches!(self.dictionary, DictionaryState::Failed(_)) {
                // The book is gone, or could not be read or analyzed: the statistics instead
                self.wanted_reader = None;
            }
            return;
        }
        let (reading, flashcards) = match self.view {
            View::Reader => (self.reader.as_ref().map(|r| r.book), false),
            View::Flashcards => (self.flashcards.as_ref().map(|f| f.book), true),
            View::Statistics => (None, false),
        };
        if (reading, flashcards) != (self.view_state.reading, self.view_state.flashcards) {
            self.view_state = ViewState { reading, flashcards, modified: stamp(self.view_state.modified) };
            self.view_touched = true;
        }
    }

    /// Save where the reader is in its book (once it differs from the saved place).
    fn remember_place(&mut self) {
        if let Some(reader) = &self.reader {
            self.store_place(reader.book, reader.place());
        }
    }

    fn store_place(&mut self, book: u64, place: BookReaderState) {
        // Reading on here: this place replaces the one another device offered
        let offered = match self.place_offer.take() {
            Some((id, offer)) if id == book => offer.modified,
            offer => {
                self.place_offer = offer;
                0
            }
        };
        let previous = self.reader_books.get(&book);
        if offered > 0 || previous.is_none_or(|saved| !saved.same_place(&place)) {
            let modified = stamp(previous.map_or(0, |p| p.modified).max(offered));
            self.reader_books.insert(book, BookReaderState { modified, ..place });
        }
    }

    /// The name of a book still being restored or analyzed.
    fn saved_book_name(&self, id: u64) -> Option<&str> {
        let saved = self.restoring.iter().chain(&self.to_restore).find(|b| b.id == id);
        saved.or_else(|| self.pending.iter().map(|b| &b.saved).find(|b| b.id == id)).map(|b| b.name.as_str())
    }

    fn main_top_bar_contents(&mut self, ui: &mut Ui, palette: Palette) {
        let active_tab = if (self.view == View::Reader && self.reader.is_some()) || self.wanted_reader.is_some() {
            View::Reader
        } else if (self.view == View::Flashcards && self.flashcards.is_some()) || self.wanted_flashcards.is_some() {
            View::Flashcards
        } else {
            View::Statistics
        };
        let mut target = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if ui.add(main_tab_button("Statistics", active_tab == View::Statistics, true, palette)).clicked() {
                target = Some(View::Statistics);
            }
            let can_read = !self.books.is_empty() || active_tab == View::Reader;
            if ui
                .add(main_tab_button("Reader", active_tab == View::Reader, can_read, palette))
                .on_hover_text("Read the selected book, where you left it")
                .clicked()
            {
                target = Some(View::Reader);
            }
            let can_fc = !self.books.is_empty() || active_tab == View::Flashcards;
            if ui
                .add(main_tab_button("Flashcards", active_tab == View::Flashcards, can_fc, palette))
                .on_hover_text("Study SRS flashcards for the selected book")
                .clicked()
            {
                target = Some(View::Flashcards);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(egui::Button::new("⚙").min_size(egui::vec2(28.0, BAR_HEIGHT)).selected(self.show_settings))
                    .on_hover_text("Settings")
                    .clicked()
                {
                    self.show_settings = !self.show_settings;
                }
            });
        });

        match target {
            Some(View::Statistics) => {
                if self.view == View::Reader {
                    self.leave_reader();
                    self.adopt_again();
                }
                self.wanted_reader = None;
                self.wanted_flashcards = None;
                self.view = View::Statistics;
            }
            Some(View::Reader) => {
                if !self.books.is_empty() {
                    self.wanted_reader = None;
                    self.wanted_flashcards = None;
                    self.open_reader(self.shown);
                }
            }
            Some(View::Flashcards) => {
                if !self.books.is_empty() {
                    self.open_flashcards(self.shown);
                }
            }
            None => {}
        }
    }

    fn statistics_sub_bar_contents(&mut self, ui: &mut Ui, palette: Palette, horizontal: bool) {
        let items = [
            (StatsTab::Books, "Books", 0usize),
            (StatsTab::Srs, "SRS", 1usize),
            (StatsTab::Words, "Words", 2usize),
        ];
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for (tab, label, idx) in items {
                let active = if horizontal { self.stats_columns[idx] } else { self.stats_tab == tab };
                let hint = if horizontal {
                    format!("Show or hide the {label} column")
                } else {
                    format!("Show {label}")
                };
                if ui.add(stats_tab_button(label, active, horizontal, palette)).on_hover_text(hint).clicked() {
                    if horizontal {
                        let visible_count = self.stats_columns.iter().filter(|&&v| v).count();
                        if !self.stats_columns[idx] || visible_count > 1 {
                            self.stats_columns[idx] = !self.stats_columns[idx];
                            if self.stats_columns[idx] {
                                self.stats_tab = tab;
                            }
                        }
                    } else {
                        self.stats_tab = tab;
                    }
                }
            }
        });
    }

    /// The flashcards view, while the book it showed when the app was closed is not ready yet.
    fn opening_flashcards_view(&mut self, ui: &mut Ui, palette: Palette) {
        let name = self.wanted_flashcards.and_then(|id| self.saved_book_name(id)).unwrap_or_default().to_string();
        if !name.is_empty() {
            ui.add(egui::Label::new(RichText::new(name).strong()).truncate());
            ui.add_space(6.0);
        }
        ui.label(RichText::new("Opening the book…").color(palette.secondary_text));
    }

    /// The SRS flashcards view, full screen under the fixed top tab bar.
    fn flashcards_view(&mut self, ui: &mut Ui, palette: Palette) {
        if self.books.is_empty() {
            self.view = View::Statistics;
            return;
        }
        let Some(fc) = self.flashcards.as_mut() else {
            self.view = View::Statistics;
            return;
        };
        if !self.books.iter().any(|b| b.id == fc.book) {
            fc.set_book(self.books[0].id);
        }
        show_update_banner(ui, palette, self.update_available, &mut self.update_dismissed);
        ui.add_space(4.0);

        let now_ms = crate::state::now_millis();
        fc.sync_events(&self.reviews, self.reviews_version, &self.srs_settings);
        let tokenizer = match &mut self.dictionary {
            DictionaryState::Ready { tokenizer, .. } => Some(&mut **tokenizer),
            _ => None,
        };
        let fc_fonts = self.font_manager.flashcard_config(&self.font_settings);
        if let Some(action) = fc.ui(
            ui,
            &self.books,
            self.generation,
            tokenizer,
            self.lookup.as_ref(),
            &self.srs_settings,
            now_ms,
            self.reader_font_size,
            self.reader_pitch_gap,
            &fc_fonts,
            palette,
            self.show_settings,
        ) {
            match action {
                FlashcardAction::GradeNew { t, word, grade, book_hash, chapter } => {
                    let max_t = self.reviews.iter().map(|e| e.t).max().unwrap_or(0);
                    let base_t = if grade == srs::GRADE_AGAIN { now_ms } else { t };
                    let t = base_t.max(max_t.saturating_add(1));
                    let event = ReviewEvent { t, w: word, g: grade, m: None, b: book_hash, c: chapter, s: None, d: None };
                    self.reviews.push(event.clone());
                    self.reviews_version += 1;
                    fc.on_graded_new(&event);
                }
                FlashcardAction::Overwrite { t, word, grade, history_index } => {
                    if srs::overwrite_review(&mut self.reviews, t, &word, grade, now_ms) {
                        self.reviews_version += 1;
                        fc.on_overwritten(history_index, grade);
                    }
                }
                FlashcardAction::Delete { word } => {
                    let max_t = self.reviews.iter().map(|e| e.t).max().unwrap_or(0);
                    let t = now_ms.max(max_t.saturating_add(1));
                    self.reviews.push(ReviewEvent { t, w: word.clone(), g: srs::GRADE_DELETED, m: None, b: None, c: None, s: None, d: None });
                    self.reviews_version += 1;
                    fc.on_deleted(&word);
                }
                FlashcardAction::DisableFrontFont { font_id } => {
                    self.font_settings.random_pool.remove(&font_id);
                    ui.ctx().request_repaint();
                }
            }
        }
    }

    /// The reader, while the book it showed when the app was closed is not ready yet.
    fn opening_reader_view(&mut self, ui: &mut Ui, palette: Palette) {
        let name = self.wanted_reader.and_then(|id| self.saved_book_name(id)).unwrap_or_default().to_string();
        if !name.is_empty() {
            ui.add(egui::Label::new(RichText::new(name).strong()).truncate());
            ui.add_space(6.0);
        }
        ui.label(RichText::new("Opening the book…").color(palette.secondary_text));
    }

    /// The reader, full screen with auto-hiding floating top and bottom overlay bars (no UI reflow).
    fn reader_view(&mut self, ui: &mut Ui, palette: Palette) {
        let ctx = ui.ctx().clone();
        let screen = ctx.content_rect();
        let top_rect = egui::Rect::from_min_size(screen.min, egui::vec2(screen.width(), TOP_BAR_HEIGHT));
        let bottom_rect = egui::Rect::from_min_size(
            egui::pos2(screen.left(), (screen.bottom() - TOP_BAR_HEIGHT).max(screen.top())),
            egui::vec2(screen.width(), TOP_BAR_HEIGHT),
        );

        let (reader_book, mut chapter, offer_taken, response, settled) = {
            let Some(reader) = self.reader.as_mut() else { return };
            let keep_open = self.show_settings || self.reader_chapter_popup_open;
            self.reader_bars.update(
                &ctx,
                top_rect,
                bottom_rect,
                f64::from(self.reader_bar_hide_secs),
                keep_open,
                reader.is_dragging(),
                ui.layer_id(),
            );
            if self.reader_bars.revealed_this_frame {
                reader.suppress_next_click();
            }

            let book = self.books.iter().find(|b| b.id == reader.book);
            // A newer place from another device: the page stays until the reader chooses
            let mut offer_taken = None;
            if let Some((_, place)) = self.place_offer.as_ref().filter(|(id, _)| *id == reader.book) {
                ui.horizontal_wrapped(|ui| {
                    let at = book.filter(|b| place.chapter < b.chapters.len()).map_or_else(String::new, |b| format!(": {}", b.chapter_label(place.chapter)));
                    ui.label(RichText::new(format!("Newer place from another device{at}")).small().color(palette.secondary_text));
                    if ui.small_button("Go there").clicked() {
                        offer_taken = Some(true);
                    }
                    if ui.small_button("Stay here").clicked() {
                        offer_taken = Some(false);
                    }
                });
            }
            show_update_banner(ui, palette, self.update_available, &mut self.update_dismissed);
            if reader.needs_words() {
                if let DictionaryState::Ready { tokenizer, .. } = &mut self.dictionary {
                    // Every word the tokenizer finds can be looked up, whether word lists count it or not
                    let started = Instant::now();
                    timeline::step("tokenizing the chapter", || reader.tokenize(tokenizer));
                    timeline::note(format!("reader: chapter tokenized in {:.0} ms", timeline::since(started)));
                }
            }
            let response = reader.ui(
                ui,
                self.lookup.as_ref(),
                book,
                &mut self.reader_font_size,
                self.reader_vertical,
                self.reader_paginate,
                self.reader_highlight,
                self.reader_pitch_gap,
                self.font_manager.text_family(),
                palette,
            );
            let settled = reader.settled_place(&ctx).map(|place| (reader.book, place));
            (reader.book, reader.chapter, offer_taken, response, settled)
        };

        let mut next_chapter = response.chapter.unwrap_or(chapter);
        let chapter_from_reader = response.chapter.is_some();

        if self.reader_bars.visible {
            let block_reveal_click = self.reader_bars.revealed_this_frame;
            show_reader_overlay_bar(&ctx, egui::Id::unique("reader-top-overlay"), top_rect, |ui| {
                    ui.painter().rect_filled(top_rect, 0.0, palette.sidebar);
                    ui.painter().hline(top_rect.x_range(), top_rect.bottom(), egui::Stroke::new(1.0, palette.separator));
                    let inner = top_rect.shrink2(egui::vec2(12.0, 6.0));
                    ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                        ui.add_enabled_ui(!block_reveal_click, |ui| {
                            self.main_top_bar_contents(ui, palette);
                        });
                    });
                });

            if self.view != View::Reader {
                ctx.request_discard("left reader");
                if ctx.will_discard() {
                    return;
                }
            }

            let mut popup_open = false;
            let book = self.books.iter().find(|b| b.id == reader_book);
            show_reader_overlay_bar(&ctx, egui::Id::unique("reader-bottom-overlay"), bottom_rect, |ui| {
                    ui.painter().rect_filled(bottom_rect, 0.0, palette.sidebar);
                    ui.painter().hline(bottom_rect.x_range(), bottom_rect.top(), egui::Stroke::new(1.0, palette.separator));
                    let bar = bottom_rect.shrink2(egui::vec2(12.0, 6.0));
                    ui.scope_builder(egui::UiBuilder::new().max_rect(bar), |ui| {
                        ui.add_enabled_ui(!block_reveal_click, |ui| {
                            let compact = bar.width() < 520.0;
                            let (gap, arrow_width) = if compact { (2.0, 16.0) } else { (4.0, ARROW_WIDTH) };
                            let padding = ui.spacing().button_padding;
                            if compact {
                                ui.spacing_mut().button_padding.x = (padding.x - 2.0).max(2.0);
                            }
                            let row = |ui: &mut Ui, rect: egui::Rect, layout: egui::Layout, add: &mut dyn FnMut(&mut Ui)| {
                                ui.scope_builder(egui::UiBuilder::new().max_rect(rect).layout(layout), |ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    add(ui);
                                })
                                .response
                                .rect
                            };

                            let right = row(ui, bar, egui::Layout::right_to_left(egui::Align::Center), &mut |ui| {
                                let hint = if self.reader_highlight {
                                    "Highlighting words: click to stop"
                                } else {
                                    "Highlight words, colored by their parts"
                                };
                                if ui
                                    .add(egui::Button::new(HIGHLIGHT_ICON).min_size(egui::vec2(28.0, BAR_HEIGHT)).selected(self.reader_highlight))
                                    .on_hover_text(hint)
                                    .clicked()
                                {
                                    self.reader_highlight = !self.reader_highlight;
                                }
                            });

                            if let Some(book) = book {
                                let arrow_width = button_width(ui, "‹", None, arrow_width).max(button_width(ui, "›", None, arrow_width));
                                let group_width = |list: f32| 2.0 * arrow_width + list + 2.0 * gap;
                                let side_margin = (bar.right() - right.left()) + 2.0 * gap;
                                let widest = 2.0 * (bar.width() / 2.0 - side_margin).max(0.0);
                                let wide_list = (widest - group_width(0.0)).min(MAX_CHAPTER_LIST);
                                let wide = wide_list >= MIN_WIDE_CHAPTER_LIST;
                                let wide_group = group_width(wide_list);
                                let group = if wide {
                                    egui::Rect::from_min_size(egui::pos2(bar.center().x - wide_group / 2.0, bar.top()), egui::vec2(wide_group, BAR_HEIGHT))
                                } else {
                                    egui::Rect::from_min_max(bar.min, egui::pos2((right.left() - gap).max(bar.left()), bar.bottom()))
                                };

                                let next = (chapter + 1 < book.chapters.len()).then_some(chapter + 1);
                                let previous = chapter.checked_sub(1);
                                let ((left, left_hint), (right_ch, right_hint)) = if self.reader_vertical {
                                    ((next, "Next chapter"), (previous, "Previous chapter"))
                                } else {
                                    ((previous, "Previous chapter"), (next, "Next chapter"))
                                };
                                let arrows = wide || group.width() - group_width(0.0) >= MIN_CHAPTER_LIST;
                                let list = if wide {
                                    wide_list
                                } else if arrows {
                                    (group.width() - group_width(0.0)).min(MAX_CHAPTER_LIST)
                                } else {
                                    group.width().max(MIN_CHAPTER_LIST)
                                };
                                row(ui, group, egui::Layout::left_to_right(egui::Align::Center), &mut |ui| {
                                    let arrow = |glyph: &str| egui::Button::new(glyph).min_size(egui::vec2(arrow_width, BAR_HEIGHT));
                                    if arrows && ui.add_enabled(left.is_some(), arrow("‹")).on_hover_text(left_hint).clicked() {
                                        chapter = left.unwrap_or(chapter);
                                    }
                                    ui.allocate_ui_with_layout(egui::vec2(list, BAR_HEIGHT), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                        egui::ComboBox::from_id_salt("reader-chapter")
                                            .width(list)
                                            .height(400.0)
                                            .truncate()
                                            .selected_text(book.chapter_label(chapter))
                                            .show_ui(ui, |ui| {
                                                popup_open = true;
                                                list_rows(ui, |ui| {
                                                    for pos in 0..book.chapters.len() {
                                                        ui.selectable_value(&mut chapter, pos, book.chapter_label(pos));
                                                    }
                                                });
                                            });
                                    });
                                    if arrows && ui.add_enabled(right_ch.is_some(), arrow("›")).on_hover_text(right_hint).clicked() {
                                        chapter = right_ch.unwrap_or(chapter);
                                    }
                                });
                            }
                            ui.spacing_mut().button_padding = padding;
                        });
                    });
                });
            self.reader_chapter_popup_open = popup_open;
            if !chapter_from_reader && chapter != next_chapter {
                next_chapter = chapter;
                ctx.request_repaint();
            }
        } else {
            self.reader_chapter_popup_open = false;
        }

        let book = self.books.iter().find(|b| b.id == reader_book);
        let cur_chapter = self.reader.as_ref().map_or(next_chapter, |r| r.chapter);
        if let Some(book) = book.filter(|_| next_chapter != cur_chapter) {
            let mut next = Reader::new(book, next_chapter);
            if response.chapter == Some(next_chapter) {
                if response.at_end {
                    next.go_to_end();
                }
                // A drag turning pages goes on in that chapter, and can come back
                if let Some(drag) = response.drag {
                    next.continue_drag(drag);
                }
            }
            self.reader = Some(next);
        }
        if let Some((book, place)) = settled {
            self.store_place(book, place);
        }
        match (offer_taken, self.place_offer.take()) {
            (Some(true), Some((id, place))) => {
                if let Some(book) = self.books.iter().find(|b| b.id == id && place.chapter < b.chapters.len()) {
                    let mut reader = Reader::new(book, place.chapter);
                    reader.go_to(place.offset, &place.text);
                    self.reader = Some(reader);
                }
                self.reader_books.insert(id, place);
            }
            // Stay: this place, stamped after the offered one, so it replaces it
            (Some(false), Some((id, offered))) => {
                if let Some(here) = self.reader.as_ref().filter(|r| r.book == id).map(Reader::place) {
                    let previous = self.reader_books.get(&id).map_or(0, |p| p.modified);
                    self.reader_books.insert(id, BookReaderState { modified: stamp(previous.max(offered.modified)), ..here });
                }
            }
            (_, offer) => self.place_offer = offer,
        }
    }

    fn update_banner(&mut self, ui: &mut Ui, palette: Palette) {
        show_update_banner(ui, palette, self.update_available, &mut self.update_dismissed);
    }

    /// Recompute the shown book's statistics if the books or progress changed.
    fn refresh_stats(&mut self) {
        if self.books.is_empty() {
            self.stats = None;
            return;
        }
        self.shown = self.shown.min(self.books.len() - 1);
        let key = self.progress_key(self.shown);
        if self.stats.as_ref().is_none_or(|(k, _)| *k != key) {
            self.stats = Some((key, Book::stats(&self.books, self.shown)));
        }
    }

    fn books_column(&mut self, ui: &mut Ui, palette: Palette) {
        if ui.add(theme::primary_button("Open EPUB or PDF…", palette)).clicked() {
            platform::pick_files(&self.inbox, ui.ctx());
        }
        ui.label(RichText::new("You can also drop files on the window.").small().color(palette.secondary_text));
        if let Some(status) = self.account.status() {
            if status.downloads > 0 {
                let books = if status.downloads == 1 { "a book".to_string() } else { format!("{} books", status.downloads) };
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(format!("Downloading {books} from Dropbox…")).small().color(palette.secondary_text));
                });
            }
        }

        let total = WEB_DICTIONARY_FILES.len();
        match &self.dictionary {
            DictionaryState::Checking { .. } => {
                ui.add(egui::ProgressBar::new(0.0).text("Checking the dictionary…"));
            }
            DictionaryState::Loading { files, received, from_storage: true, .. } => {
                let text = format!("Loading the saved dictionary ({}/{total})…", files.len());
                ui.add(egui::ProgressBar::new((received + files.len()) as f32 / (2 * total) as f32).text(text));
            }
            DictionaryState::Loading { files, received, .. } => {
                let text = if *received < total {
                    format!("Downloading the dictionary ({received}/{total})…")
                } else {
                    format!("Preparing the dictionary ({}/{total})…", files.len())
                };
                ui.add(egui::ProgressBar::new((received + files.len()) as f32 / (2 * total) as f32).text(text));
            }
            DictionaryState::Failed(e) => {
                ui.colored_label(ui.visuals().error_fg_color, format!("Dictionary unavailable: {e}"));
            }
            DictionaryState::Ready { .. } => {}
        }
        if let Some(summary) = self.load_times.summary().filter(|_| self.debug) {
            ui.label(RichText::new(summary).small().color(palette.secondary_text));
        }
        if let Some(bytes) = platform::memory_bytes().filter(|_| self.debug) {
            let text = format!("Memory used at most: {} MB", bytes / 1_000_000);
            ui.label(RichText::new(text).small().color(palette.secondary_text));
        }
        if self.debug {
            egui::CollapsingHeader::new(RichText::new("Startup timeline").small().color(palette.secondary_text)).id_salt("startup-timeline").show(ui, |ui| {
                for line in timeline::lines() {
                    ui.label(RichText::new(line).small().monospace().color(palette.secondary_text));
                }
            });
        }
        if self.debug && self.persistent == Some(false) {
            let text = "This browser did not grant persistent storage: it may clear the saved books when it needs room.";
            ui.label(RichText::new(text).small().color(palette.secondary_text));
        }
        if let Some(e) = &self.storage_error {
            ui.label(RichText::new("Books cannot be saved in this browser, so they will not be kept.").small().color(palette.secondary_text));
            if self.debug {
                ui.label(RichText::new(e).small().color(palette.secondary_text));
            }
        }
        self.update_banner(ui, palette);
        ui.add_space(8.0);

        let remaining = self.remaining_counts();
        // Id of the book to remove, whether it is ready, being analyzed or being restored
        let mut remove = None;
        let remove_button = |ui: &mut Ui, remove: &mut Option<u64>, id: u64| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new("✕").frame(false)).on_hover_text("Remove this book").clicked() {
                    *remove = Some(id);
                }
            });
        };
        {
            let any_learned = self.books.iter().any(|b| b.learned.is_some());
            for (i, book) in self.books.iter_mut().enumerate() {
                let selected = i == self.shown;
                let others_learned = any_learned && remaining[i] < book.words.iter().map(Vec::len).sum();
                // The whole card selects the book; its button and chapter selector take their own clicks
                let card = ui.scope_builder(egui::UiBuilder::new().sense(egui::Sense::click()), |ui| {
                    let hovered = ui.response().hovered();
                    let mut frame = theme::card(palette);
                    if selected {
                        frame = frame.stroke(egui::Stroke::new(1.5, palette.accent));
                    } else if hovered {
                        frame = frame.stroke(egui::Stroke::new(1.0, palette.accent.linear_multiply(0.5)));
                    }
                    frame.show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.add(egui::Label::new(RichText::new(&book.name).strong()).truncate());
                            remove_button(ui, &mut remove, book.id);
                        });
                        let total: usize = book.words.iter().map(Vec::len).sum();
                        ui.label(
                            RichText::new(format!("{} chapters · {} words to learn", book.chapters.len(), format_count(&(total as f64))))
                                .small()
                                .color(palette.secondary_text),
                        );
                        if others_learned {
                            ui.label(
                                RichText::new(format!("{} left after your other books", format_count(&(remaining[i] as f64))))
                                    .small()
                                    .color(palette.accent),
                            );
                        }
                        ui.label(RichText::new("Learned up to (included)").small().color(palette.secondary_text));
                        let selected_text = book.learned.map_or("Not started".to_string(), |pos| book.chapter_label(pos));
                        let before = book.learned;
                        egui::ComboBox::from_id_salt(("learned", i))
                            .width(ui.available_width())
                            .height(400.0)
                            .truncate()
                            .selected_text(selected_text)
                            .show_ui(ui, |ui| {
                                list_rows(ui, |ui| {
                                    ui.selectable_value(&mut book.learned, None, "Not started");
                                    for pos in 0..book.chapters.len() {
                                        let label = book.chapter_label(pos);
                                        ui.selectable_value(&mut book.learned, Some(pos), label);
                                    }
                                });
                            });
                        if book.learned != before {
                            book.modified = stamp(book.modified);
                        }
                    });
                });
                if card.response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.shown = i;
                    self.wanted_shown = None;
                }
                ui.add_space(6.0);
            }
            for book in &self.pending {
                theme::card(palette).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(RichText::new(&book.saved.name).strong()).truncate());
                        remove_button(ui, &mut remove, book.saved.id);
                    });
                    let waiting = !matches!(self.dictionary, DictionaryState::Ready { .. });
                    let text = if waiting { "Waiting for the dictionary…" } else { "Analyzing chapters…" };
                    ui.add(egui::ProgressBar::new(book.progress()).text(text));
                });
                ui.add_space(6.0);
            }
            for saved in self.restoring.iter().chain(&self.to_restore) {
                theme::card(palette).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(RichText::new(&saved.name).strong()).truncate());
                        remove_button(ui, &mut remove, saved.id);
                    });
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("Restoring…").small().color(palette.secondary_text));
                    });
                });
                ui.add_space(6.0);
            }
            if !self.errors.is_empty() {
                for e in &self.errors {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                if ui.small_button("Clear messages").clicked() {
                    self.errors.clear();
                }
            }
        }
        if let Some(id) = remove {
            self.remove_book(ui.ctx(), id);
        }
    }

    /// Remove a book, here and on the other devices (a record of the removal is synced), at any stage: ready,
    /// being analyzed, or being restored (so a book whose analysis makes the page reload can still be removed).
    fn remove_book(&mut self, ctx: &egui::Context, id: u64) {
        let books = self.current_state().books;
        if let Some(book) = books.iter().find(|b| b.id == id) {
            // Not if the same file is open twice (from before books were named by their contents)
            if let Some(hash) = book.hash.as_ref().filter(|h| !books.iter().any(|b| b.id != id && b.hash.as_ref() == Some(*h))) {
                let previous = self.removed.get(hash).copied().unwrap_or(0).max(book.modified);
                self.removed.insert(hash.clone(), stamp(previous));
            }
        }
        self.forget_book(id);
        // Save the book list now, before any further work that could make the page reload
        self.save_state(ctx);
    }

    /// Forget a book and its stored files, at any stage.
    fn forget_book(&mut self, id: u64) {
        if let Some(i) = self.books.iter().position(|b| b.id == id) {
            self.books.remove(i);
            if self.shown > i {
                self.shown -= 1;
            }
            self.generation += 1;
        }
        // Answers still to come for a restored book are ignored once it is no longer listed
        self.pending.retain(|b| b.saved.id != id);
        self.restoring.retain(|b| b.id != id);
        self.decoded.retain(|b| b.id() != id);
        self.to_restore.retain(|b| b.id != id);
        if self.wanted_shown == Some(id) {
            self.wanted_shown = None;
        }
        self.reader_books.remove(&id);
        if self.reader.as_ref().is_some_and(|r| r.book == id) {
            self.reader = None;
        }
        if self.wanted_reader == Some(id) {
            self.wanted_reader = None;
        }
        if self.wanted_flashcards == Some(id) {
            self.wanted_flashcards = None;
        }
        if self.flashcards.as_ref().is_some_and(|f| f.book == id) {
            if let Some(next) = self.books.first() {
                if let Some(fc) = &mut self.flashcards {
                    fc.set_book(next.id);
                }
            } else {
                self.flashcards = None;
                if self.view == View::Flashcards {
                    self.view = View::Statistics;
                }
            }
        }
        if self.place_offer.as_ref().is_some_and(|(book, _)| *book == id) {
            self.place_offer = None;
        }
        if self.unknown_export.as_ref().is_some_and(|j| j.book_id == id) {
            self.unknown_export = None;
        }
        if self.last_unknown_export.as_ref().is_some_and(|(bid, ..)| *bid == id) {
            self.last_unknown_export = None;
        }
        self.sync_reads.remove(&id);
        storage::remove_book(&self.inbox, &self.ctx, id);
    }

    #[allow(clippy::too_many_arguments)]
    fn srs_column(
        &mut self,
        ui: &mut Ui,
        palette: Palette,
        viewport_height: f32,
        stacked: bool,
        finger: Option<egui::Pos2>,
        plot_rects: &mut Vec<egui::Rect>,
    ) -> (Option<usize>, Option<String>, Option<usize>, Option<String>) {
        let mut inspected_srs_day = None;
        let mut srs_tooltip = None;
        let mut inspected_accuracy_day = None;
        let mut accuracy_tooltip = None;

        if self.books.is_empty() && self.reviews.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(if stacked { 16.0 } else { viewport_height / 4.0 });
                ui.label(RichText::new("No SRS cards yet").heading());
                ui.label(RichText::new("Open a book or import reviews.jsonl in Settings to see SRS forecasts and accuracy.").color(palette.secondary_text));
                ui.add_space(8.0);
                if ui.add(theme::primary_button("Open EPUB or PDF…", palette)).clicked() {
                    platform::pick_files(&self.inbox, ui.ctx());
                }
            });
            return (None, None, None, None);
        }

        let card_overhead = 2.0 * 12.0 + 2.0 + 22.0 + 2.0 * ui.spacing().item_spacing.y;
        let plot_height = if stacked {
            MIN_PLOT_HEIGHT
        } else {
            ((viewport_height - 2.0 * card_overhead) / 2.0).clamp(MIN_PLOT_HEIGHT, 340.0)
        };

        let today = srs::study_day(crate::state::now_millis());
        let mut forecast_days = self.srs_forecast_days;
        let mut accuracy_days = self.srs_accuracy_days;
        let accuracy = self.srs_daily_accuracy(today, accuracy_days).to_vec();
        let (total_cards, active_relearning) = {
            let states = self.srs_states();
            (
                states.len(),
                states.values().filter(|c| c.relearning && c.last_day == today).count(),
            )
        };
        let today_acc = accuracy.last().filter(|d| d.day == today).copied().unwrap_or_default();
        let done_today = DoneToday {
            cards: today_acc.unique_cards,
            relearn_swipes: today_acc.total_reviews.saturating_sub(today_acc.unique_cards),
            active_relearning,
        };
        let daily_budget = self.srs_settings.clamped().daily_budget;
        let forecast = self.srs_forecast(today, forecast_days).to_vec();
        let prev_inspected_srs = finger.and(self.inspected_srs_day);
        theme::card(palette).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let drawn = srs_forecast_plot(
                ui,
                &forecast,
                done_today,
                today,
                total_cards,
                daily_budget,
                &mut forecast_days,
                plot_height,
                palette,
                finger,
                prev_inspected_srs,
            );
            plot_rects.push(drawn.rect);
            inspected_srs_day = drawn.inspected;
        });
        self.srs_forecast_days = forecast_days;
        if let Some(day) = inspected_srs_day {
            srs_tooltip = Some(srs_day_tooltip(&forecast, done_today, today, day));
        }
        ui.add_space(6.0);

        let target_retention = self.srs_settings.clamped().target_retention;
        let prev_inspected_accuracy = finger.and(self.inspected_accuracy_day);
        theme::card(palette).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let drawn = srs_accuracy_plot(
                ui,
                &accuracy,
                today,
                target_retention,
                &mut accuracy_days,
                plot_height,
                palette,
                finger,
                prev_inspected_accuracy,
            );
            plot_rects.push(drawn.rect);
            inspected_accuracy_day = drawn.inspected;
        });
        self.srs_accuracy_days = accuracy_days;
        if let Some(idx) = inspected_accuracy_day {
            accuracy_tooltip = Some(srs_accuracy_tooltip(&accuracy, today, idx));
        }

        (inspected_srs_day, srs_tooltip, inspected_accuracy_day, accuracy_tooltip)
    }

    #[allow(clippy::too_many_arguments)]
    fn words_column(
        &mut self,
        ui: &mut Ui,
        palette: Palette,
        viewport_height: f32,
        stacked: bool,
        finger: Option<egui::Pos2>,
        plot_rects: &mut Vec<egui::Rect>,
    ) -> (Option<f64>, Option<String>) {
        let top = ui.cursor().top();
        if self.books.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(if stacked { 16.0 } else { viewport_height / 4.0 });
                ui.label(RichText::new("No books yet").heading());
                ui.label(RichText::new("Open one or more EPUB or PDF files to see their vocabulary statistics.").color(palette.secondary_text));
                ui.add_space(8.0);
                if ui.add(theme::primary_button("Open EPUB or PDF…", palette)).clicked() {
                    platform::pick_files(&self.inbox, ui.ctx());
                }
            });
            return (None, None);
        }

        let shown = self.shown.min(self.books.len() - 1);
        self.shown = shown;
        let mut download = false;
        let mut export_unknown = false;
        let scanning_pct = self
            .unknown_export
            .as_ref()
            .filter(|j| j.book_id == self.books[shown].id)
            .map(|job| (job.scanner.progress(self.books[shown].chapters.len()) * 100.0).round() as u32);
        let can_export_unknown = matches!(self.dictionary, DictionaryState::Ready { .. })
            && self.lookup.is_some()
            && self.unknown_export.is_none();
        let unknown_button = |ui: &mut Ui| -> bool {
            if let Some(pct) = scanning_pct {
                ui.add_enabled(false, egui::Button::new(format!("Scanning unknown words ({pct}%)…")));
                false
            } else {
                ui.add_enabled(can_export_unknown, egui::Button::new("Export unknown words (.tsv)"))
                    .on_hover_text("Export words without a dictionary definition and their example sentences as a debug log (.tsv)")
                    .clicked()
            }
        };
        let book_name = self.books[shown].name.clone();
        let export_label = scanning_pct
            .map(|pct| format!("Scanning unknown words ({pct}%)…"))
            .unwrap_or_else(|| "Export unknown words (.tsv)".to_string());
        let title_font = egui::TextStyle::Body.resolve(ui.style());
        let title_w = ui.painter().layout_no_wrap(book_name.clone(), title_font, Color32::WHITE).size().x;
        let download_w = button_width(ui, "Download word lists (.zip)", None, 0.0);
        let export_w = button_width(ui, &export_label, None, 0.0);
        let single_line = !stacked && (title_w + download_w + export_w + 3.0 * ui.spacing().item_spacing.x + 12.0 <= ui.available_width());
        if single_line {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&book_name).strong());
                let button = theme::primary_button("Download word lists (.zip)", palette);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    download = ui.add(button).clicked();
                    export_unknown = unknown_button(ui);
                });
            });
        } else {
            ui.add(egui::Label::new(RichText::new(&book_name).strong()).wrap());
            ui.horizontal_wrapped(|ui| {
                download = ui.add(theme::primary_button("Download word lists (.zip)", palette)).clicked();
                export_unknown = unknown_button(ui);
            });
        }
        let learned_x = self.books[shown].learned.map(|pos| self.books[shown].chapters[pos].index as f64);
        let others_learning = self.books.iter().enumerate().any(|(i, b)| i != shown && b.learned.is_some());

        self.refresh_stats();
        let Some((_, stats)) = &self.stats else { return (None, None) };
        let excluded = stats.excluded;
        let note = if others_learning {
            format!("{} of this book's words are already learned in your other books and are left out.", format_count(&(excluded as f64)))
        } else {
            "Set your progress in other books to leave out the words you already know.".to_string()
        };
        ui.label(RichText::new(note).small().color(palette.secondary_text));
        ui.add_space(4.0);

        if download {
            let book = &self.books[self.shown];
            let result = stats.words_zip(book).and_then(|bytes| platform::save_file(&format!("{}_words.zip", book.name), bytes, FileKind::Zip));
            if let Err(e) = result {
                self.errors.push(format!("Download failed: {e:#}"));
            }
        }
        if export_unknown {
            let book = &self.books[self.shown];
            if let Some((bid, gen, file_name, bytes)) = &self.last_unknown_export {
                if *bid == book.id && *gen == self.generation {
                    if let Err(e) = platform::save_file(file_name, bytes.clone(), FileKind::Tsv) {
                        self.errors.push(format!("Export failed: {e:#}"));
                    }
                } else {
                    self.unknown_export = Some(UnknownExport {
                        book_id: book.id,
                        book_name: book.name.clone(),
                        scanner: jpfe::missing::UnknownWordScanner::new(1),
                    });
                    ui.ctx().request_repaint();
                }
            } else {
                self.unknown_export = Some(UnknownExport {
                    book_id: book.id,
                    book_name: book.name.clone(),
                    scanner: jpfe::missing::UnknownWordScanner::new(1),
                });
                ui.ctx().request_repaint();
            }
        }

        let metrics = [
            Metric {
                title: "New words to learn",
                hint: None,
                short: "Words",
                scale: 0,
                color: palette.teal,
                value: |s, i| s.chapters[i].filtered_words as f64,
                format: format_count,
                total: false,
            },
            Metric {
                title: "Vocabulary density",
                hint: Some("New words per 100 words of the chapter: the share of its words that are new (particles not counted)"),
                short: "Density",
                scale: 2,
                color: palette.blue,
                value: |s, i| per_100(s.chapters[i].filtered_words, s.chapter_words[i]),
                format: format_ratio,
                total: false,
            },
            Metric {
                title: "Words learned so far",
                hint: Some("All the words to learn from the start of the book up to and including each chapter"),
                short: "Learned",
                scale: 3,
                color: palette.green,
                value: |s, i| s.learned_so_far[i] as f64,
                format: format_count,
                total: true,
            },
            Metric {
                title: "Chapter length (characters)",
                hint: None,
                short: "Characters",
                scale: 1,
                color: palette.purple,
                value: |s, i| s.chapters[i].characters as f64,
                format: format_count,
                total: false,
            },
        ];
        // Fill the window with the cards, each adding its margins, border, title row and the
        // spacing after it; below a minimum height the page scrolls instead
        let card_overhead = 2.0 * 12.0 + 2.0 + 22.0 + 2.0 * ui.spacing().item_spacing.y;
        let header = ui.cursor().top() - top;
        let count = metrics.len() as f32;
        let height = if stacked { MIN_PLOT_HEIGHT } else { ((viewport_height - header - count * card_overhead) / count).max(MIN_PLOT_HEIGHT) };
        let inspect = Inspect { finger, chapter: finger.and(self.inspected_chapter) };
        let mut toggled = None;
        let mut inspected = None;
        for metric in &metrics {
            theme::card(palette).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let log = self.log_scales[metric.scale];
                let drawn = metric_plot(ui, metric, log, stats, learned_x, height, palette, inspect);
                plot_rects.push(drawn.rect);
                inspected = inspected.or(drawn.inspected);
                if drawn.toggle {
                    toggled = Some(metric.scale);
                }
            });
        }
        let chapter_tooltip = inspected.and_then(|x| chapter_text(stats, x));
        if let Some(i) = toggled {
            self.log_scales[i] = !self.log_scales[i];
        }
        (inspected, chapter_tooltip)
    }

    fn statistics_view(&mut self, ui: &mut Ui, palette: Palette, horizontal: bool, scrolling: egui::scroll_area::ScrollSource) {
        let finger = if self.inspecting.active { ui.ctx().input(|i| i.pointer.latest_pos()) } else { None };
        let mut plot_rects = Vec::with_capacity(6);
        let mut inspected_srs_day = None;
        let mut srs_tooltip = None;
        let mut inspected_accuracy_day = None;
        let mut accuracy_tooltip = None;
        let mut inspected_chapter = None;
        let mut chapter_tooltip = None;

        if !horizontal {
            let content = egui::Frame::new().fill(palette.content).inner_margin(egui::Margin::same(14));
            content.show(ui, |ui| {
                let viewport_height = ui.available_height();
                egui::ScrollArea::vertical()
                    .id_salt(("stats-vert", self.stats_tab as u8))
                    .auto_shrink(false)
                    .scroll_source(if self.stats_tab == StatsTab::Books {
                        egui::scroll_area::ScrollSource::default()
                    } else {
                        scrolling
                    })
                    .show(ui, |ui| match self.stats_tab {
                        StatsTab::Books => {
                            egui::Frame::new()
                                .fill(palette.sidebar)
                                .corner_radius(egui::CornerRadius::same(10))
                                .inner_margin(egui::Margin::same(12))
                                .show(ui, |ui| self.books_column(ui, palette));
                        }
                        StatsTab::Srs => {
                            (inspected_srs_day, srs_tooltip, inspected_accuracy_day, accuracy_tooltip) =
                                self.srs_column(ui, palette, viewport_height, true, finger, &mut plot_rects);
                        }
                        StatsTab::Words => {
                            (inspected_chapter, chapter_tooltip) =
                                self.words_column(ui, palette, viewport_height, true, finger, &mut plot_rects);
                        }
                    });
            });
        } else {
            let mut active_cols: Vec<StatsTab> = [StatsTab::Books, StatsTab::Srs, StatsTab::Words]
                .into_iter()
                .enumerate()
                .filter(|&(i, _)| self.stats_columns[i])
                .map(|(_, t)| t)
                .collect();
            if active_cols.is_empty() {
                self.stats_columns = DEFAULT_STATS_COLUMNS;
                active_cols = vec![StatsTab::Books, StatsTab::Srs, StatsTab::Words];
            }

            let avail = ui.available_rect_before_wrap();
            let total_w = avail.width().max(1.0);
            let has_books = active_cols.contains(&StatsTab::Books);
            let widths: Vec<f32> = if active_cols.len() == 1 {
                vec![total_w]
            } else if has_books {
                let books_w = (total_w * 0.27).clamp(240.0, 310.0).min(total_w * 0.45);
                let rest_w = ((total_w - books_w) / (active_cols.len() - 1) as f32).max(120.0);
                active_cols
                    .iter()
                    .map(|&t| if t == StatsTab::Books { books_w } else { rest_w })
                    .collect()
            } else {
                vec![total_w / active_cols.len() as f32; active_cols.len()]
            };

            let mut x = avail.left();
            let multi = active_cols.len() > 1;
            for (idx, (&tab, &col_w)) in active_cols.iter().zip(&widths).enumerate() {
                let col_rect = egui::Rect::from_min_size(egui::pos2(x, avail.top()), egui::vec2(col_w, avail.height()));
                x += col_w;
                if tab == StatsTab::Books && multi {
                    ui.painter().rect_filled(col_rect, 0.0, palette.sidebar);
                }
                if idx > 0 {
                    ui.painter().vline(col_rect.left(), col_rect.y_range(), egui::Stroke::new(1.0, palette.separator));
                }
                let margin = if tab == StatsTab::Books { 14 } else { 18 };
                ui.scope_builder(egui::UiBuilder::new().max_rect(col_rect), |ui| {
                    egui::Frame::new().inner_margin(egui::Margin::same(margin)).show(ui, |ui| {
                        let viewport_height = ui.available_height();
                        egui::ScrollArea::vertical()
                            .id_salt(("stats-col", tab as u8))
                            .auto_shrink(false)
                            .scroll_source(if tab == StatsTab::Books {
                                egui::scroll_area::ScrollSource::default()
                            } else {
                                scrolling
                            })
                            .show(ui, |ui| match tab {
                                StatsTab::Books => self.books_column(ui, palette),
                                StatsTab::Srs => {
                                    (inspected_srs_day, srs_tooltip, inspected_accuracy_day, accuracy_tooltip) =
                                        self.srs_column(ui, palette, viewport_height, false, finger, &mut plot_rects);
                                }
                                StatsTab::Words => {
                                    (inspected_chapter, chapter_tooltip) =
                                        self.words_column(ui, palette, viewport_height, false, finger, &mut plot_rects);
                                }
                            });
                    });
                });
            }
            ui.allocate_rect(avail, egui::Sense::hover());
        }

        self.plot_rects = plot_rects;
        self.inspected_srs_day = inspected_srs_day;
        self.inspected_accuracy_day = inspected_accuracy_day;
        self.inspected_chapter = inspected_chapter;
        if let (Some(finger), Some(text)) = (finger, srs_tooltip.or(accuracy_tooltip).or(chapter_tooltip)) {
            show_inspect_tooltip(ui.ctx(), finger, text);
        }
    }
}

/// How to use the reader, for its current text direction and pagination: a short list at the bottom of the
/// settings window, until the reader's actions have a place of their own.
fn reader_help(ui: &mut Ui, vertical: bool, paginate: bool, palette: Palette) {
    let (next, previous, next_key, previous_key) = if vertical { ("right", "left", "←", "→") } else { ("left", "right", "→", "←") };
    let mut items = vec![
        "Click or tap a word to see its dictionary entry, then a kanji in that window to see the kanji.".to_string(),
        "Escape, or a click beside the words, closes them.".to_string(),
    ];
    if paginate {
        items.push(format!("Drag or swipe toward the {next} for the next page, toward the {previous} for the previous one; keep holding and move back to stay on the page."));
        items.push(format!("The {next_key} key shows the next page, {previous_key} the previous one."));
    } else {
        items.push(if vertical { "The mouse wheel scrolls through the columns.".to_string() } else { "The mouse wheel scrolls through the text.".to_string() });
    }
    items.push("Shift or Cmd/Ctrl + the mouse wheel, or a pinch, changes the font size.".to_string());
    items.push("The top bar switches tabs and opens Settings, and the bottom bar switches chapters and toggles highlighting; both auto-hide when idle and reappear when you tap or move the cursor in their area.".to_string());
    let (next_button, previous_button) = if vertical { ("‹", "›") } else { ("›", "‹") };
    items.push(format!("Beside the chapter list in the bottom bar, {next_button} opens the next chapter and {previous_button} the previous one."));
    items.push(format!("{HIGHLIGHT_ICON} in the bottom bar turns word highlighting on and off."));
    for item in items {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(RichText::new("•").small().color(palette.secondary_text));
            ui.add(egui::Label::new(RichText::new(item).small().color(palette.secondary_text)).wrap());
        });
    }
}

fn flashcards_help(ui: &mut Ui, history_swipe_down: bool, palette: Palette) {
    let history_line = if history_swipe_down {
        "Swipe down (or press ↓) to revisit earlier cards, swipe up (or press ↑) to move forward, or use the return-to-current button at the bottom right. On the back of a card, swipe along the borders or margins to navigate history and drag in the center to scroll."
    } else {
        "Swipe up (or press ↑) to revisit earlier cards, swipe down (or press ↓) to move forward, or use the return-to-current button at the bottom right. On the back of a card, swipe along the borders or margins to navigate history and drag in the center to scroll."
    };
    let items = [
        "Tap the card or press Space/Enter to reveal the first sentence and dictionary.",
        "Click any kanji in the dictionary to look it up; press Escape to close it.",
        "Swipe left (or press ←) for Wrong; swipe right (or press →) for Correct.",
        "When random flashcard fonts are enabled in Settings, press and hold the front of a card to peek in the default font and see the font's name.",
        history_line,
        "Click the trash icon at the top right of a card to permanently delete it from your deck.",
    ];
    for item in items {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(RichText::new("•").small().color(palette.secondary_text));
            ui.add(egui::Label::new(RichText::new(item).small().color(palette.secondary_text)).wrap());
        });
    }
}

/// The width of a button showing `text` (at `size`, or the button font), at least `min`.
fn button_width(ui: &Ui, text: &str, size: Option<f32>, min: f32) -> f32 {
    let font = size.map_or_else(|| egui::TextStyle::Button.resolve(ui.style()), egui::FontId::proportional);
    let text = ui.painter().layout_no_wrap(text.to_string(), font, Color32::WHITE).size().x;
    (text + 2.0 * ui.spacing().button_padding.x).max(min)
}

fn round_decimals(value: f64, decimals: usize) -> f64 {
    let scale = 10f64.powi(decimals as i32);
    let rounded = (value * scale).round() / scale;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn font_picker_ui(
    ui: &mut Ui,
    id_salt: &str,
    label: &str,
    selected_id: &mut String,
    manager: &mut FontManager,
    inbox: &Inbox,
    palette: Palette,
    note_text: &str,
) {
    ui.label(label);
    let selected_label = if *selected_id == BUILTIN_FONT_ID {
        fonts::builtin_font_name().to_string()
    } else if let Some(spec) = fonts::find(selected_id) {
        format!("{} · {}", spec.name, spec.style)
    } else {
        fonts::builtin_font_name().to_string()
    };

    ui.horizontal(|ui| {
        let combo_w = (ui.available_width() - 42.0).clamp(160.0, 260.0);
        egui::ComboBox::from_id_salt(id_salt)
            .width(combo_w)
            .selected_text(selected_label)
            .show_ui(ui, |ui| {
                let mut pick_row = |ui: &mut Ui, id: &str, row_label: &str| {
                    let is_selected = *selected_id == id;
                    let clicked = ui
                        .horizontal(|ui| {
                            let (preview_rect, prev_resp) = ui.allocate_exact_size(egui::vec2(32.0, 16.0), egui::Sense::click());
                            let tint = if is_selected {
                                ui.visuals().strong_text_color()
                            } else {
                                ui.visuals().text_color()
                            };
                            manager.paint_font_preview(ui, id, preview_rect, tint);
                            let label_resp = ui.selectable_label(is_selected, row_label);
                            prev_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() || label_resp.clicked()
                        })
                        .inner;
                    if clicked {
                        *selected_id = id.to_string();
                        ui.close();
                    }
                };

                pick_row(ui, BUILTIN_FONT_ID, fonts::builtin_font_name());
                for spec in fonts::CATALOG {
                    pick_row(ui, spec.id, &format!("{} · {}", spec.name, spec.style));
                }
            });

        let (preview_rect, _) = ui.allocate_exact_size(egui::vec2(32.0, 16.0), egui::Sense::hover());
        manager.paint_font_preview(ui, selected_id, preview_rect, ui.visuals().text_color());
    });

    if *selected_id != BUILTIN_FONT_ID {
        let name = fonts::display_name(selected_id);
        match manager.state_of(selected_id).cloned() {
            Some(FontLoadState::ReadingStorage) | Some(FontLoadState::Downloading) => {
                ui.label(RichText::new(format!("Downloading {name}…")).small().color(palette.secondary_text));
            }
            Some(FontLoadState::Failed(err)) => {
                let id = selected_id.clone();
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("Could not download {name}: {err}")).small().color(palette.orange));
                    if ui.small_button("Retry").clicked() {
                        manager.retry(&id, inbox, ui.ctx());
                    }
                });
            }
            Some(FontLoadState::Ready) | None => {}
        }
    }
    ui.label(RichText::new(note_text).small().color(palette.secondary_text));
    ui.add_space(4.0);
}

fn font_settings_ui(
    ui: &mut Ui,
    settings: &mut FontSettings,
    manager: &mut FontManager,
    inbox: &Inbox,
    palette: Palette,
) {
    font_picker_ui(
        ui,
        "ui-japanese-font",
        "UI font",
        &mut settings.ui_font,
        manager,
        inbox,
        palette,
        "Used for Japanese text in menus, word lists, dictionary popups, and flashcard peeks.",
    );

    font_picker_ui(
        ui,
        "text-japanese-font",
        "Text font",
        &mut settings.text_font,
        manager,
        inbox,
        palette,
        "Used for book text in the reader and example sentences on flashcards.",
    );

    ui.checkbox(&mut settings.random_flashcard_font, "Randomize flashcard front font");
    ui.label(
        RichText::new(
            "Picks a random font on the front of each flashcard (including the UI default font). Hold the front of a card to peek in the UI default font, or tap Aa at the top left to see or disable the current font.",
        )
        .small()
        .color(palette.secondary_text),
    );
    ui.add_space(4.0);

    if settings.random_flashcard_font {
        egui::CollapsingHeader::new("Flashcard font pool").default_open(false).show(ui, |ui| {
            let mut active_total = 1usize;
            let mut ready_count = usize::from(
                settings.ui_font == BUILTIN_FONT_ID || manager.is_ready(&settings.ui_font),
            );
            let mut downloading_count = usize::from(matches!(
                manager.state_of(&settings.ui_font),
                Some(FontLoadState::ReadingStorage) | Some(FontLoadState::Downloading)
            ));
            for spec in fonts::CATALOG {
                if spec.id == settings.ui_font || !settings.random_pool.contains(spec.id) {
                    continue;
                }
                active_total += 1;
                if manager.is_ready(spec.id) {
                    ready_count += 1;
                } else if matches!(
                    manager.state_of(spec.id),
                    Some(FontLoadState::ReadingStorage) | Some(FontLoadState::Downloading)
                ) {
                    downloading_count += 1;
                }
            }

            let summary = if downloading_count > 0 {
                format!("{ready_count}/{active_total} active ready · {downloading_count} downloading")
            } else {
                format!("{ready_count}/{active_total} active ready")
            };
            ui.label(RichText::new(summary).small().color(palette.secondary_text));

            ui.horizontal_wrapped(|ui| {
                if ui.small_button("Starter set").clicked() {
                    settings.random_pool = fonts::STARTER_RANDOM_POOL.iter().map(|s| (*s).to_string()).collect();
                }
                if ui.small_button("All").clicked() {
                    settings.random_pool = fonts::CATALOG.iter().map(|s| s.id.to_string()).collect();
                }
                if ui.small_button("Default only").clicked() {
                    settings.random_pool.clear();
                }
            });
            ui.add_space(4.0);

            let ui_name = fonts::display_name(&settings.ui_font);
            ui.horizontal(|ui| {
                ui.add_enabled_ui(false, |ui| {
                    let mut always = true;
                    ui.checkbox(&mut always, format!("{ui_name} (UI default · always included)"));
                });
                let (preview_rect, _) = ui.allocate_exact_size(egui::vec2(32.0, 16.0), egui::Sense::hover());
                manager.paint_font_preview(ui, &settings.ui_font, preview_rect, ui.visuals().text_color());
            });

            for spec in fonts::CATALOG {
                if spec.id == settings.ui_font {
                    continue;
                }
                let mut enabled = settings.random_pool.contains(spec.id);
                let state = manager.state_of(spec.id).cloned();
                let tag = if spec.id == settings.text_font {
                    format!("{} ({} · text)", spec.name, spec.style)
                } else {
                    format!("{} ({})", spec.name, spec.style)
                };
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut enabled, tag).changed() {
                        if enabled {
                            settings.random_pool.insert(spec.id.to_string());
                        } else {
                            settings.random_pool.remove(spec.id);
                        }
                    }
                    let (preview_rect, _) = ui.allocate_exact_size(egui::vec2(32.0, 16.0), egui::Sense::hover());
                    manager.paint_font_preview(ui, spec.id, preview_rect, ui.visuals().text_color());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        match state {
                            Some(FontLoadState::ReadingStorage) | Some(FontLoadState::Downloading) => {
                                ui.label(RichText::new("Downloading…").small().color(palette.secondary_text));
                            }
                            Some(FontLoadState::Ready) => {
                                ui.label(RichText::new("Ready").small().color(palette.green));
                            }
                            Some(FontLoadState::Failed(err)) => {
                                if ui.small_button("Retry").on_hover_text(err).clicked() {
                                    manager.retry(spec.id, inbox, ui.ctx());
                                }
                            }
                            None => {
                                let mb = f64::from(spec.approx_bytes) / 1_000_000.0;
                                ui.label(RichText::new(format!("{mb:.1} MB")).small().color(palette.secondary_text));
                            }
                        }
                    });
                });
            }
        });
    }

    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new("Fonts from Google Fonts (SIL OFL 1.1), cached locally for offline use.")
                .small()
                .color(palette.secondary_text),
        );
        if ui.small_button("Clear unused font cache").clicked() {
            manager.clear_unused_cache(settings, inbox, ui.ctx());
        }
    });
    ui.add_space(2.0);
}

fn color_settings_ui(
    ui: &mut Ui,
    colors: &mut ColorSettings,
    palette: Palette,
    numeric_rects: &mut Vec<(egui::Rect, bool)>,
) {
    let dark = ui.visuals().dark_mode;

    ui.horizontal(|ui| {
        ui.label("Color space");
        let mut space = colors.space;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.selectable_value(&mut space, ColorSpace::Hsl, "HSL");
            ui.selectable_value(&mut space, ColorSpace::Okhsl, "OKHSL");
        });
        colors.set_space(space);
    });

    let snapshot = colors.clamped();
    ui.horizontal(|ui| {
        ui.label("Global hue");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(format!("{}°", snapshot.hue)).small().monospace().color(palette.secondary_text));
        });
    });
    hue_button_grid(ui, &mut colors.hue, "", snapshot, palette, dark, true);

    ui.label("Saturation");
    let mut sat = f64::from(colors.saturation);
    if numeric_slider(ui, "color-sat", &mut sat, 0.0..=100.0, 1.0, 0, "%", palette, numeric_rects) {
        colors.saturation = sat.round().clamp(0.0, 100.0) as u8;
    }

    let prev_mode = colors.light_mode;
    ui.horizontal(|ui| {
        ui.label("Lightness");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.selectable_value(&mut colors.light_mode, LightnessMode::Separate, "Separate L");
            ui.selectable_value(&mut colors.light_mode, LightnessMode::Symmetric, "Symmetric d");
        });
    });
    if colors.light_mode != prev_mode {
        match colors.light_mode {
            LightnessMode::Symmetric => {
                let half = ((i16::from(snapshot.dark_lightness) - i16::from(snapshot.light_lightness)) / 2).clamp(0, 35);
                colors.contrast_split = half as u8;
                let g_half = ((i16::from(snapshot.graphics_dark_lightness) - i16::from(snapshot.graphics_light_lightness)) / 2).clamp(-35, 35);
                colors.graphics_contrast_split = g_half as i8;
            }
            LightnessMode::Separate => {
                colors.light_lightness = snapshot.effective_lightness(false).clamp(10, 75);
                colors.dark_lightness = snapshot.effective_lightness(true).clamp(35, 92);
                colors.graphics_light_lightness = snapshot.effective_graphics_lightness(false).clamp(10, 92);
                colors.graphics_dark_lightness = snapshot.effective_graphics_lightness(true).clamp(10, 92);
            }
        }
    }

    match colors.light_mode {
        LightnessMode::Symmetric => {
            ui.label("Text Light/Dark d");
            let mut split = f64::from(colors.contrast_split);
            if numeric_slider(ui, "color-split", &mut split, 0.0..=35.0, 1.0, 0, "%", palette, numeric_rects) {
                colors.contrast_split = split.round().clamp(0.0, 35.0) as u8;
            }
            let cur = colors.clamped();
            let mid = cur.mid_lightness();
            let l_light = cur.effective_lightness(false);
            let l_dark = cur.effective_lightness(true);
            ui.label(
                RichText::new(format!("Light L = {l_light}% · Mid = {mid}% · Dark L = {l_dark}%"))
                    .small()
                    .monospace()
                    .color(palette.secondary_text),
            );

            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label("Graphics Light/Dark d");
                graphics_swatch_strip(ui, cur, palette, dark);
            });
            let mut g_split = f64::from(colors.graphics_contrast_split);
            if numeric_slider(ui, "color-graphics-split", &mut g_split, -35.0..=35.0, 1.0, 0, "%", palette, numeric_rects) {
                colors.graphics_contrast_split = g_split.round().clamp(-35.0, 35.0) as i8;
            }
            let g_cur = colors.clamped();
            let g_mid = g_cur.mid_lightness();
            let gl_light = g_cur.effective_graphics_lightness(false);
            let gl_dark = g_cur.effective_graphics_lightness(true);
            ui.label(
                RichText::new(format!("Light L = {gl_light}% · Mid = {g_mid}% · Dark L = {gl_dark}%"))
                    .small()
                    .monospace()
                    .color(palette.secondary_text),
            );
        }
        LightnessMode::Separate => {
            ui.label(if dark { "Text light lightness" } else { "Text light lightness (active)" });
            let mut light_l = f64::from(colors.light_lightness);
            if numeric_slider(ui, "color-light-l", &mut light_l, 10.0..=75.0, 1.0, 0, "%", palette, numeric_rects) {
                colors.light_lightness = light_l.round().clamp(10.0, 75.0) as u8;
            }

            ui.label(if dark { "Text dark lightness (active)" } else { "Text dark lightness" });
            let mut dark_l = f64::from(colors.dark_lightness);
            if numeric_slider(ui, "color-dark-l", &mut dark_l, 35.0..=92.0, 1.0, 0, "%", palette, numeric_rects) {
                colors.dark_lightness = dark_l.round().clamp(35.0, 92.0) as u8;
            }

            let g_cur = colors.clamped();
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label(if dark { "Graphics light lightness" } else { "Graphics light lightness (active)" });
                graphics_swatch_strip(ui, g_cur, palette, dark);
            });
            let mut g_light_l = f64::from(colors.graphics_light_lightness);
            if numeric_slider(ui, "color-graphics-light-l", &mut g_light_l, 10.0..=92.0, 1.0, 0, "%", palette, numeric_rects) {
                colors.graphics_light_lightness = g_light_l.round().clamp(10.0, 92.0) as u8;
            }

            ui.label(if dark { "Graphics dark lightness (active)" } else { "Graphics dark lightness" });
            let mut g_dark_l = f64::from(colors.graphics_dark_lightness);
            if numeric_slider(ui, "color-graphics-dark-l", &mut g_dark_l, 10.0..=92.0, 1.0, 0, "%", palette, numeric_rects) {
                colors.graphics_dark_lightness = g_dark_l.round().clamp(10.0, 92.0) as u8;
            }
        }
    }

    ui.add_space(2.0);
    let bg_snap = colors.clamped();
    let bg_l_hex = theme::hex_string(bg_snap.neutral(i16::from(bg_snap.bg_light)));
    let bg_d_hex = theme::hex_string(bg_snap.neutral(i16::from(bg_snap.bg_dark)));
    ui.horizontal(|ui| {
        ui.label("Backgrounds");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(format!("Light {bg_l_hex} · Dark {bg_d_hex}")).small().monospace().color(palette.secondary_text));
        });
    });
    ui.label(if dark { "Light bg" } else { "Light bg (active)" });
    let mut bg_light = f64::from(colors.bg_light);
    if numeric_slider(ui, "color-bg-light", &mut bg_light, 70.0..=100.0, 1.0, 0, "%", palette, numeric_rects) {
        colors.bg_light = bg_light.round().clamp(70.0, 100.0) as u8;
    }
    ui.label(if dark { "Dark bg (active)" } else { "Dark bg" });
    let mut bg_dark = f64::from(colors.bg_dark);
    if numeric_slider(ui, "color-bg-dark", &mut bg_dark, 0.0..=45.0, 1.0, 0, "%", palette, numeric_rects) {
        colors.bg_dark = bg_dark.round().clamp(0.0, 45.0) as u8;
    }

    ui.add_space(4.0);
    let snapshot = colors.clamped();
    shift_color_picker(ui, "Grammar / POS", &mut colors.grammar_shift, snapshot, palette, dark);
    shift_color_picker(ui, "Kanji link / Highlight", &mut colors.accent_shift, snapshot, palette, dark);
    shift_color_picker(ui, "Reading", &mut colors.reading_shift, snapshot, palette, dark);
    shift_color_picker(ui, "Intonation", &mut colors.pitch_shift, snapshot, palette, dark);
    shift_color_picker(ui, "On'yomi", &mut colors.onyomi_shift, snapshot, palette, dark);
    shift_color_picker(ui, "Marker", &mut colors.marker_shift, snapshot, palette, dark);
}

fn graphics_swatch_strip(ui: &mut Ui, snapshot: ColorSettings, palette: Palette, dark: bool) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let old_spacing = ui.spacing().item_spacing.x;
        ui.spacing_mut().item_spacing.x = 3.0;
        for hue in [0u16, 60, 150, 210, 270, 300].into_iter().rev() {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(11.0, 11.0), egui::Sense::hover());
            if ui.is_rect_visible(rect) {
                ui.painter().rect_filled(rect, 2.0, snapshot.semantic_color(hue, dark));
                ui.painter().rect_stroke(rect, 2.0, egui::Stroke::new(1.0, palette.separator), egui::StrokeKind::Inside);
            }
        }
        ui.spacing_mut().item_spacing.x = old_spacing;
    });
}

fn shift_color_picker(
    ui: &mut Ui,
    label: &str,
    selected: &mut u16,
    snapshot: ColorSettings,
    palette: Palette,
    dark: bool,
) {
    let shift = *selected;
    let eff_hue = snapshot.effective_hue(shift);
    let light_color = snapshot.color(shift, false);
    let dark_color = snapshot.color(shift, true);
    let active_color = if dark { dark_color } else { light_color };

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).strong().color(active_color));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(theme::hex_string(active_color)).small().monospace().color(palette.secondary_text));
            let (chip_rect, _) = ui.allocate_exact_size(egui::vec2(24.0, 13.0), egui::Sense::hover());
            if ui.is_rect_visible(chip_rect) {
                let mid = chip_rect.center().x;
                let left = egui::Rect::from_min_max(chip_rect.min, egui::pos2(mid, chip_rect.max.y));
                let right = egui::Rect::from_min_max(egui::pos2(mid, chip_rect.min.y), chip_rect.max);
                ui.painter().rect_filled(left, 0.0, light_color);
                ui.painter().rect_filled(right, 0.0, dark_color);
                ui.painter().rect_stroke(chip_rect, 2.0, egui::Stroke::new(1.0, palette.separator), egui::StrokeKind::Inside);
            }
            ui.label(RichText::new(format!("+{shift}° ({eff_hue}°)")).small().monospace().color(palette.secondary_text));
        });
    });

    hue_button_grid(ui, selected, "+", snapshot, palette, dark, false);
}

fn hue_button_grid(
    ui: &mut Ui,
    selected: &mut u16,
    prefix: &str,
    snapshot: ColorSettings,
    palette: Palette,
    dark: bool,
    global: bool,
) {
    let cols = 6usize;
    let spacing = 6.0;
    let btn_w = ((ui.available_width() - spacing * (cols as f32 - 1.0)) / cols as f32).max(38.0);
    let old_spacing = ui.spacing().item_spacing;
    ui.spacing_mut().item_spacing = egui::vec2(spacing, spacing);
    for row in theme::HUE_SHIFTS.chunks(cols) {
        ui.horizontal(|ui| {
            for &opt in row {
                let bg = if global {
                    snapshot.swatch_color(opt, dark)
                } else {
                    snapshot.color(opt, dark)
                };
                let fg = theme::contrast_text(bg);
                let is_selected = opt == *selected;
                let mut text = RichText::new(format!("{prefix}{opt}°")).small().monospace().color(fg);
                if is_selected {
                    text = text.strong();
                }
                let stroke = if is_selected {
                    egui::Stroke::NONE
                } else {
                    egui::Stroke::new(1.0, palette.separator)
                };
                let btn = egui::Button::new(text)
                    .fill(bg)
                    .stroke(stroke)
                    .corner_radius(egui::CornerRadius::same(4));
                let resp = ui.add_sized([btn_w, 22.0], btn);
                if is_selected && ui.is_rect_visible(resp.rect) {
                    let painter = ui.painter();
                    painter.rect_stroke(
                        resp.rect,
                        egui::CornerRadius::same(4),
                        egui::Stroke::new(1.5, palette.card),
                        egui::StrokeKind::Outside,
                    );
                    painter.rect_stroke(
                        resp.rect.expand(1.5),
                        egui::CornerRadius::same(5),
                        egui::Stroke::new(3.0, ui.visuals().text_color()),
                        egui::StrokeKind::Outside,
                    );
                }
                if resp.clicked() {
                    *selected = opt;
                }
            }
        });
    }
    ui.spacing_mut().item_spacing = old_spacing;
}

/// A slider paired with a direct `TextEdit` numeric box so tapping the value on mobile touchscreens
/// focuses `eframe`'s `text_agent` immediately and opens the numeric/decimal virtual keyboard.
#[allow(clippy::too_many_arguments)]
fn numeric_slider(
    ui: &mut Ui,
    id_salt: &str,
    value: &mut f64,
    range: std::ops::RangeInclusive<f64>,
    step: f64,
    decimals: usize,
    suffix: &str,
    palette: Palette,
    numeric_rects: &mut Vec<(egui::Rect, bool)>,
) -> bool {
    let initial = round_decimals(*value, decimals);
    *value = initial;
    let edit_id = ui.make_persistent_id(("num-edit", id_salt));
    let formatted = format!("{:.*}", decimals, *value);
    let has_focus = ui.memory(|m| m.has_focus(edit_id));
    let mut buf = if has_focus {
        ui.data_mut(|d| d.get_temp::<String>(edit_id)).unwrap_or_else(|| formatted.clone())
    } else {
        ui.data_mut(|d| d.remove::<String>(edit_id));
        formatted
    };

    ui.horizontal(|ui| {
        let slider_resp = ui.add(
            egui::Slider::new(value, range.clone())
                .show_value(false)
                .step_by(step)
                .clamping(egui::SliderClamping::Edits),
        );
        let edit_resp = ui.add(
            egui::TextEdit::singleline(&mut buf)
                .id(edit_id)
                .desired_width(48.0)
                .align(egui::Align2::RIGHT_CENTER),
        );
        if !suffix.is_empty() {
            ui.label(RichText::new(suffix).color(palette.secondary_text));
        }
        numeric_rects.push((edit_resp.rect, decimals > 0));

        if slider_resp.changed() {
            *value = round_decimals(value.clamp(*range.start(), *range.end()), decimals);
            ui.data_mut(|d| d.remove::<String>(edit_id));
            if edit_resp.has_focus() {
                edit_resp.surrender_focus();
            }
        } else {
            if edit_resp.gained_focus() {
                if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), edit_id) {
                    let ccursor_range = egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(buf.chars().count()),
                    );
                    state.cursor.set_char_range(Some(ccursor_range));
                    state.store(ui.ctx(), edit_id);
                }
            }
            let normalized = buf.trim().replace(',', ".");
            if edit_resp.changed() {
                ui.data_mut(|d| d.insert_temp(edit_id, buf.clone()));
                if let Ok(parsed) = normalized.parse::<f64>() {
                    if parsed.is_finite() && range.contains(&parsed) {
                        *value = round_decimals(parsed, decimals);
                    }
                }
            } else if edit_resp.has_focus() {
                ui.data_mut(|d| d.insert_temp(edit_id, buf.clone()));
            }
            if edit_resp.lost_focus() {
                ui.data_mut(|d| d.remove::<String>(edit_id));
                if !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    if let Ok(parsed) = normalized.parse::<f64>() {
                        if parsed.is_finite() {
                            *value = round_decimals(parsed.clamp(*range.start(), *range.end()), decimals);
                        }
                    }
                }
            }
        }
    });
    (*value - initial).abs() > 1e-9
}

fn main_tab_button(label: &str, active: bool, enabled: bool, palette: Palette) -> egui::Button<'static> {
    let text = if active {
        RichText::new(label).strong().color(theme::contrast_text(palette.button_blue))
    } else if !enabled {
        RichText::new(label).color(palette.secondary_text.gamma_multiply(0.5))
    } else {
        RichText::new(label).color(palette.secondary_text)
    };
    let mut btn = egui::Button::new(text)
        .min_size(egui::vec2(0.0, BAR_HEIGHT))
        .corner_radius(egui::CornerRadius::same(6));
    if active {
        btn = btn.fill(palette.button_blue).stroke(egui::Stroke::NONE);
    } else {
        btn = btn.fill(Color32::TRANSPARENT).stroke(egui::Stroke::NONE);
    }
    btn
}

fn stats_tab_button(label: &str, active: bool, is_toggle: bool, palette: Palette) -> egui::Button<'static> {
    let text = if active {
        RichText::new(label).strong().color(palette.accent)
    } else {
        RichText::new(label).color(palette.secondary_text)
    };
    let (fill, stroke) = if active {
        (palette.accent.gamma_multiply(0.14), egui::Stroke::new(1.0, palette.accent))
    } else if is_toggle {
        (Color32::TRANSPARENT, egui::Stroke::new(1.0, palette.separator))
    } else {
        (Color32::TRANSPARENT, egui::Stroke::NONE)
    };
    egui::Button::new(text)
        .fill(fill)
        .stroke(stroke)
        .min_size(egui::vec2(0.0, BAR_HEIGHT))
        .corner_radius(egui::CornerRadius::same(6))
}

/// Height of the reader's bar, and width of its chapter buttons.
const BAR_HEIGHT: f32 = 24.0;
const ARROW_WIDTH: f32 = 24.0;
/// Width of the chapter list at most, at least when centered (narrower, the controls fill the middle), and at least.
const MAX_CHAPTER_LIST: f32 = 320.0;
const MIN_WIDE_CHAPTER_LIST: f32 = 200.0;
const MIN_CHAPTER_LIST: f32 = 40.0;
/// The highlight toggle's icon (a marker), in the emoji font egui ships.
const HIGHLIGHT_ICON: &str = "🖍";

/// Rows of a drop-down list that fill its width with no gaps, so a click anywhere on a row selects it.
fn list_rows(ui: &mut Ui, rows: impl FnOnce(&mut Ui)) {
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), rows);
}

/// On touch screens, a still long press on a chart starts inspecting it, until the finger is lifted.
#[derive(Default)]
struct LongPress {
    active: bool,
}

impl LongPress {
    /// Returns how long to wait (seconds) before the current press may become long enough.
    fn update(&mut self, input: &egui::InputState, charts: &[egui::Rect]) -> Option<f64> {
        let pointer = &input.pointer;
        if !pointer.primary_down() {
            self.active = false;
            return None;
        }
        if self.active || !input.any_touches() {
            return None;
        }
        let (origin, start, pos) = (pointer.press_origin()?, pointer.press_start_time()?, pointer.latest_pos()?);
        if !charts.iter().any(|r| r.contains(origin)) || origin.distance(pos) > LONG_PRESS_SLOP {
            return None;
        }
        let held = input.time - start;
        self.active = held >= LONG_PRESS;
        (!self.active).then_some(LONG_PRESS - held)
    }
}

struct DrawnSrsPlot {
    rect: egui::Rect,
    inspected: Option<usize>,
}

fn show_inspect_tooltip(ctx: &egui::Context, finger: egui::Pos2, text: String) {
    egui::Area::new(egui::Id::unique("inspected-chapter"))
        .order(egui::Order::Tooltip)
        .pivot(egui::Align2::CENTER_BOTTOM)
        .fixed_pos(finger - egui::vec2(0.0, 28.0))
        .interactable(false)
        .show(ctx, |ui| egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(text)));
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct DoneToday {
    /// Distinct cards already reviewed today.
    cards: usize,
    /// Same-day re-learning swipes already done today (`total_reviews - unique_cards`).
    relearn_swipes: usize,
    /// Cards currently still in `relearning` that were already reviewed today.
    active_relearning: usize,
}

impl DoneToday {
    fn total_swipes(self) -> usize {
        self.cards + self.relearn_swipes
    }
}

/// Remaining `(scheduled, recurring, new_cards, total_cards, relearn)` on `today` after excluding `active_relearning` already counted in `done_today.cards`.
fn day0_remaining(d0: srs::ForecastDay, done_today: DoneToday) -> (usize, usize, usize, usize, usize) {
    let rem_sched = d0.scheduled.saturating_sub(done_today.active_relearning);
    let rem_recurring = d0.projected_recurring();
    let rem_new = d0.projected_new;
    let rem_cards = rem_sched + rem_recurring + rem_new;
    let rem_relearn = d0.projected_swipes.saturating_sub(rem_cards);
    (rem_sched, rem_recurring, rem_new, rem_cards, rem_relearn)
}

fn day_totals(d: srs::ForecastDay, day: usize, done_today: DoneToday) -> (usize, usize) {
    if day == 0 {
        let (_, _, _, rem_cards, _) = day0_remaining(d, done_today);
        (done_today.cards + rem_cards, done_today.total_swipes() + d.projected_swipes)
    } else {
        (d.projected_total(), d.projected_swipes)
    }
}

fn small_colored_job(ui: &Ui, parts: &[(&str, Color32)]) -> egui::text::LayoutJob {
    let font_id = egui::TextStyle::Small.resolve(ui.style());
    let mut job = egui::text::LayoutJob::default();
    for &(text, color) in parts {
        job.append(text, 0.0, egui::TextFormat { font_id: font_id.clone(), color, ..Default::default() });
    }
    job
}

fn srs_day_tooltip(forecast: &[srs::ForecastDay], done_today: DoneToday, today: u64, day: usize) -> String {
    let d = forecast.get(day).copied().unwrap_or_default();
    let cum_sched: usize = forecast.iter().take(day + 1).map(|x| x.scheduled).sum();
    let (cum_cards, cum_swipes) = forecast.iter().enumerate().take(day + 1).fold((0usize, 0usize), |(c_acc, s_acc), (i, &x)| {
        let (c, s) = day_totals(x, i, done_today);
        (c_acc + c, s_acc + s)
    });
    let date = srs::format_study_day_short(today + day as u64);
    let label = if day == 0 {
        format!("Today ({date})")
    } else {
        format!("+{day}d ({date})")
    };

    if day == 0 && done_today.total_swipes() > 0 {
        let done_line = if done_today.relearn_swipes > 0 {
            format!(
                "Done today: {} cards · {} swipes (+{} re-learning)",
                format_count(&(done_today.cards as f64)),
                format_count(&(done_today.total_swipes() as f64)),
                format_count(&(done_today.relearn_swipes as f64)),
            )
        } else {
            format!(
                "Done today: {} cards · {} swipes",
                format_count(&(done_today.cards as f64)),
                format_count(&(done_today.total_swipes() as f64)),
            )
        };
        let rem_lines = if d.projected_swipes > 0 {
            let (_, _, rem_new, rem_cards, _) = day0_remaining(d, done_today);
            if rem_new > 0 {
                format!(
                    "Remaining scheduled: {}\nRemaining projected: ~{} cards (+{} new) · ~{} swipes",
                    format_count(&(d.scheduled as f64)),
                    format_count(&(rem_cards as f64)),
                    format_count(&(rem_new as f64)),
                    format_count(&(d.projected_swipes as f64)),
                )
            } else {
                format!(
                    "Remaining scheduled: {}\nRemaining projected: ~{} cards · ~{} swipes",
                    format_count(&(d.scheduled as f64)),
                    format_count(&(rem_cards as f64)),
                    format_count(&(d.projected_swipes as f64)),
                )
            }
        } else {
            "Remaining today: 0".to_string()
        };
        return format!(
            "{label}\n{done_line}\n{rem_lines}\nCumulative: {} scheduled · ~{} cards · ~{} swipes",
            format_count(&(cum_sched as f64)),
            format_count(&(cum_cards as f64)),
            format_count(&(cum_swipes as f64)),
        );
    }

    let recurring = d.projected_reviews.saturating_sub(d.scheduled);
    let proj_line = match (recurring, d.projected_new) {
        (r, n) if r > 0 && n > 0 => format!(
            "Projected cards: ~{} (+{} recurring, +{} new)",
            format_count(&(d.projected_total() as f64)),
            format_count(&(r as f64)),
            format_count(&(n as f64)),
        ),
        (r, 0) if r > 0 => format!(
            "Projected cards: ~{} (+{} recurring)",
            format_count(&(d.projected_total() as f64)),
            format_count(&(r as f64)),
        ),
        (0, n) if n > 0 => format!(
            "Projected cards: ~{} (+{} new)",
            format_count(&(d.projected_total() as f64)),
            format_count(&(n as f64)),
        ),
        _ => format!("Projected cards: ~{}", format_count(&(d.projected_total() as f64))),
    };
    let relearn = d.projected_relearn();
    let swipes_line = if relearn > 0 {
        format!(
            "Expected total swipes: ~{} (+{} re-learning)",
            format_count(&(d.projected_swipes as f64)),
            format_count(&(relearn as f64)),
        )
    } else {
        format!("Expected total swipes: ~{}", format_count(&(d.projected_swipes as f64)))
    };
    format!(
        "{label}\nScheduled now: {}\n{proj_line}\n{swipes_line}\nCumulative: {} scheduled · ~{} cards · ~{} swipes",
        format_count(&(d.scheduled as f64)),
        format_count(&(cum_sched as f64)),
        format_count(&(cum_cards as f64)),
        format_count(&(cum_swipes as f64)),
    )
}

#[allow(clippy::too_many_arguments)]
fn srs_forecast_plot(
    ui: &mut Ui,
    forecast: &[srs::ForecastDay],
    done_today: DoneToday,
    today: u64,
    total_cards: usize,
    daily_budget: usize,
    horizon: &mut usize,
    height: f32,
    palette: Palette,
    finger: Option<egui::Pos2>,
    inspected_day: Option<usize>,
) -> DrawnSrsPlot {
    let days = forecast.len().max(1);
    let sched_sum: usize = forecast.iter().map(|d| d.scheduled).sum();
    let new_sum: usize = forecast.iter().map(|d| d.projected_new).sum();
    let (cards_sum, swipes_sum, max_swipes) =
        forecast.iter().enumerate().fold((0usize, 0usize, 0usize), |(c_acc, s_acc, max_s), (i, &d)| {
            let (c, s) = day_totals(d, i, done_today);
            (c_acc + c, s_acc + s, max_s.max(s))
        });
    let cards_avg = cards_sum as f64 / days as f64;
    let new_avg = new_sum as f64 / days as f64;
    let swipes_avg = swipes_sum as f64 / days as f64;
    let due_today = forecast.first().map_or(0, |d| d.scheduled);
    let wide = ui.available_width() > 860.0;

    let proj_fill = Color32::from_rgba_unmultiplied(palette.blue.r(), palette.blue.g(), palette.blue.b(), 85);
    let proj_stroke = egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(palette.blue.r(), palette.blue.g(), palette.blue.b(), 150));
    let proj_swatch = Color32::from_rgba_unmultiplied(palette.blue.r(), palette.blue.g(), palette.blue.b(), 130);
    let new_fill = Color32::from_rgba_unmultiplied(palette.purple.r(), palette.purple.g(), palette.purple.b(), 85);
    let new_stroke = egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(palette.purple.r(), palette.purple.g(), palette.purple.b(), 155));
    let new_swatch = Color32::from_rgba_unmultiplied(palette.purple.r(), palette.purple.g(), palette.purple.b(), 155);
    let relearn_fill = Color32::from_rgba_unmultiplied(palette.red.r(), palette.red.g(), palette.red.b(), 95);
    let relearn_stroke = egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(palette.red.r(), palette.red.g(), palette.red.b(), 165));
    let relearn_swatch = Color32::from_rgba_unmultiplied(palette.red.r(), palette.red.g(), palette.red.b(), 165);
    let done_cards_fill = Color32::from_rgba_unmultiplied(palette.green.r(), palette.green.g(), palette.green.b(), 85);
    let done_cards_stroke = egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(palette.green.r(), palette.green.g(), palette.green.b(), 150));
    let done_cards_swatch = Color32::from_rgba_unmultiplied(palette.green.r(), palette.green.g(), palette.green.b(), 145);

    let summary_job = if total_cards == 0 && swipes_sum == 0 {
        small_colored_job(ui, &[("No cards yet · start flashcards or import reviews.jsonl", palette.secondary_text)])
    } else {
        let mut parts: Vec<(String, Color32)> = Vec::new();
        if done_today.total_swipes() > 0 {
            parts.push(("■".into(), done_cards_swatch));
            parts.push((format!(" Today {} ", format_count(&(done_today.cards as f64))), palette.secondary_text));
            if done_today.relearn_swipes > 0 {
                parts.push(("■".into(), relearn_swatch));
                parts.push((format!(" +{}", format_count(&(done_today.relearn_swipes as f64))), palette.secondary_text));
            }
            if due_today > 0 {
                parts.push((format!(" ({} left)", format_count(&(due_today as f64))), palette.secondary_text));
            }
            parts.push((" · ".into(), palette.secondary_text));
        }
        parts.push(("■".into(), palette.blue));
        parts.push((format!(" Scheduled {} · ", format_count(&(sched_sum as f64))), palette.secondary_text));
        parts.push(("■".into(), proj_swatch));
        parts.push((format!(" Cards ~{}/day · ", format_count(&cards_avg.round())), palette.secondary_text));
        let new_rate = if new_sum > 0 && new_avg < 0.5 {
            "<1".to_string()
        } else {
            format_count(&new_avg.round())
        };
        parts.push(("■".into(), new_swatch));
        parts.push((format!(" New ~{new_rate}/day · "), palette.secondary_text));
        parts.push(("■".into(), relearn_swatch));
        let tail = if done_today.total_swipes() == 0 {
            format!(
                " Swipes ~{}/day · today {} ({} cards)",
                format_count(&swipes_avg.round()),
                format_count(&(due_today as f64)),
                format_count(&(total_cards as f64)),
            )
        } else {
            format!(
                " Swipes ~{}/day ({} cards)",
                format_count(&swipes_avg.round()),
                format_count(&(total_cards as f64)),
            )
        };
        parts.push((tail, palette.secondary_text));
        let borrowed: Vec<(&str, Color32)> = parts.iter().map(|(s, c)| (s.as_str(), *c)).collect();
        small_colored_job(ui, &borrowed)
    };

    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Incoming SRS reviews").strong()).on_hover_text(format!(
            "Today (done): light green = cards reviewed, light red = re-learning swipes\n\
             Solid blue: cards already scheduled due each day (today includes remaining overdue and relearning)\n\
             Light blue: FSRS-6 projected recurring reviews\n\
             Light purple: expected new words (from the damped daily quota)\n\
             Light red: expected same-day re-learning swipes (due lapses + new words; full bar = expected total swipes)\n\
             Dashed line: daily review budget ({})",
            format_count(&(daily_budget as f64))
        ));
        for &opt in &srs::CHART_DAY_OPTIONS {
            let selected = *horizon == opt;
            let text = RichText::new(format!("{opt}d"))
                .small()
                .color(if selected { palette.accent } else { palette.secondary_text });
            let text = if selected { text.strong() } else { text };
            let button = egui::Button::new(text).frame(selected).min_size(egui::vec2(26.0, 18.0));
            if ui
                .add(button)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(format!("Show incoming reviews for the next {opt} days"))
                .clicked()
            {
                *horizon = opt;
            }
        }
        if wide {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(summary_job.clone());
            });
        }
    });
    if !wide {
        ui.add(egui::Label::new(summary_job).wrap());
    }

    let done_cards_bars: Vec<Bar> = (done_today.cards > 0)
        .then(|| {
            Bar::new(0.0, done_today.cards as f64)
                .width(0.72)
                .fill(done_cards_fill)
                .stroke(done_cards_stroke)
        })
        .into_iter()
        .collect();
    let done_relearn_bars: Vec<Bar> = (done_today.relearn_swipes > 0)
        .then(|| {
            Bar::new(0.0, done_today.relearn_swipes as f64)
                .base_offset(done_today.cards as f64)
                .width(0.72)
                .fill(relearn_fill)
                .stroke(relearn_stroke)
        })
        .into_iter()
        .collect();

    let mut scheduled_bars = Vec::with_capacity(forecast.len());
    let mut projected_bars = Vec::with_capacity(forecast.len());
    let mut new_bars = Vec::with_capacity(forecast.len());
    let mut relearn_bars = Vec::with_capacity(forecast.len());
    for (i, &d) in forecast.iter().enumerate() {
        let (base, sched, recurring, new_cards, relearn) = if i == 0 {
            let (rem_sched, rem_recurring, rem_new, _, rem_relearn) = day0_remaining(d, done_today);
            (done_today.total_swipes() as f64, rem_sched, rem_recurring, rem_new, rem_relearn)
        } else {
            (0.0, d.scheduled, d.projected_recurring(), d.projected_new, d.projected_relearn())
        };
        if sched > 0 {
            scheduled_bars.push(
                Bar::new(i as f64, sched as f64)
                    .base_offset(base)
                    .width(0.72)
                    .fill(palette.blue),
            );
        }
        if recurring > 0 {
            projected_bars.push(
                Bar::new(i as f64, recurring as f64)
                    .base_offset(base + sched as f64)
                    .width(0.72)
                    .fill(proj_fill)
                    .stroke(proj_stroke),
            );
        }
        if new_cards > 0 {
            new_bars.push(
                Bar::new(i as f64, new_cards as f64)
                    .base_offset(base + (sched + recurring) as f64)
                    .width(0.72)
                    .fill(new_fill)
                    .stroke(new_stroke),
            );
        }
        if relearn > 0 {
            relearn_bars.push(
                Bar::new(i as f64, relearn as f64)
                    .base_offset(base + (sched + recurring + new_cards) as f64)
                    .width(0.72)
                    .fill(relearn_fill)
                    .stroke(relearn_stroke),
            );
        }
    }

    let done_cards_chart = BarChart::new("Reviewed today", done_cards_bars).color(done_cards_swatch);
    let done_relearn_chart = BarChart::new("Re-learning today", done_relearn_bars).color(relearn_swatch);
    let scheduled_chart = BarChart::new("Scheduled reviews", scheduled_bars).color(palette.blue);
    let projected_chart = BarChart::new("Projected recurring reviews", projected_bars).color(proj_swatch);
    let new_chart = BarChart::new("Projected new words", new_bars).color(new_swatch);
    let relearn_chart = BarChart::new("Projected re-learning swipes", relearn_bars).color(relearn_swatch);
    let forecast_for_hover = forecast.to_vec();
    let x_ticks = (ui.available_width() as f64 / 64.0).clamp(4.0, 10.0);
    let y_max = if max_swipes >= daily_budget / 2 {
        max_swipes.max(daily_budget)
    } else {
        max_swipes.max(4)
    };

    let plot = Plot::new(("srs-incoming", *horizon))
        .height(height)
        .sense(egui::Sense::hover())
        .allow_zoom(false)
        .allow_drag(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .allow_axis_zoom_drag(false)
        .y_axis_min_width(48.0)
        .show_grid([false, true])
        .include_x(-0.6)
        .include_x(days as f64 - 0.4)
        .include_y(0.0)
        .include_y(y_max as f64 * 1.12)
        .x_grid_spacer(move |input| nice_grid(input, x_ticks, 1.0))
        .y_grid_spacer(|input| nice_grid(input, 4.0, 1.0))
        .x_axis_formatter(move |mark, _| {
            if mark.value.fract() != 0.0 || mark.value < 0.0 || mark.value >= days as f64 {
                return String::new();
            }
            let d = mark.value as usize;
            if d == 0 { "Today".to_string() } else { format!("+{d}d") }
        })
        .y_axis_formatter(|mark, _| {
            if mark.value >= 0.0 && mark.value.fract() == 0.0 {
                format_count(&mark.value)
            } else {
                String::new()
            }
        })
        .label_formatter(move |pos| {
            let x = match pos {
                HoverPosition::NearDataPoint { position, .. } | HoverPosition::Elsewhere { position } => position.x,
            };
            let idx = x.round();
            if idx < 0.0 || idx >= forecast_for_hover.len() as f64 {
                return None;
            }
            Some(srs_day_tooltip(&forecast_for_hover, done_today, today, idx as usize))
        });

    let shown = plot.show(ui, |plot_ui| {
        plot_ui.hline(
            HLine::new("Daily budget", daily_budget as f64)
                .color(palette.secondary_text.linear_multiply(0.55))
                .width(1.0)
                .style(LineStyle::dashed_dense()),
        );
        if let Some(day) = inspected_day {
            plot_ui.vline(VLine::new("Inspected", day as f64).color(palette.secondary_text).width(1.0));
        }
        plot_ui.bar_chart(done_cards_chart);
        plot_ui.bar_chart(done_relearn_chart);
        plot_ui.bar_chart(scheduled_chart);
        plot_ui.bar_chart(projected_chart);
        plot_ui.bar_chart(new_chart);
        plot_ui.bar_chart(relearn_chart);
        finger
            .filter(|&p| plot_ui.response().rect.contains(p))
            .and_then(|p| {
                let x = plot_ui.plot_from_screen(p).x.round();
                (x >= 0.0 && x < days as f64).then_some(x as usize)
            })
    });
    DrawnSrsPlot { rect: shown.response.rect, inspected: shown.inner }
}

fn srs_accuracy_tooltip(data: &[srs::DailyReviewAccuracy], today: u64, idx: usize) -> String {
    let Some(d) = data.get(idx) else {
        return String::new();
    };
    let days_ago = today.saturating_sub(d.day);
    let date = srs::format_study_day_short(d.day);
    let label = if days_ago == 0 {
        format!("Today ({date})")
    } else {
        format!("-{days_ago}d ({date})")
    };
    if d.unique_cards == 0 {
        return format!("{label}\nNo reviews");
    }
    let rev_pct = d.review_accuracy().unwrap_or(0.0) * 100.0;
    let eff_pct = d.effective_accuracy().unwrap_or(0.0) * 100.0;
    let relearn = d.total_reviews.saturating_sub(d.unique_cards);
    format!(
        "{label}\nReview accuracy: {rev_pct:.1}% ({}/{})\nEffective accuracy: {eff_pct:.1}% ({}/{})\nRe-learning reviews: {}",
        format_count(&(d.first_try_correct as f64)),
        format_count(&(d.unique_cards as f64)),
        format_count(&(d.first_try_correct as f64)),
        format_count(&(d.total_reviews as f64)),
        format_count(&(relearn as f64)),
    )
}

#[allow(clippy::too_many_arguments)]
fn srs_accuracy_plot(
    ui: &mut Ui,
    data: &[srs::DailyReviewAccuracy],
    today: u64,
    target_retention: f64,
    horizon: &mut usize,
    height: f32,
    palette: Palette,
    finger: Option<egui::Pos2>,
    inspected_day: Option<usize>,
) -> DrawnSrsPlot {
    let first_correct: usize = data.iter().map(|d| d.first_try_correct).sum();
    let unique_cards: usize = data.iter().map(|d| d.unique_cards).sum();
    let total_reviews: usize = data.iter().map(|d| d.total_reviews).sum();
    let horizon_days = *horizon;
    let wide = ui.available_width() > 680.0;

    let summary_job = if unique_cards == 0 {
        small_colored_job(ui, &[(&format!("No reviews in the past {horizon_days} days"), palette.secondary_text)])
    } else {
        let rev_pct = 100.0 * first_correct as f64 / unique_cards as f64;
        let eff_pct = 100.0 * first_correct as f64 / total_reviews.max(1) as f64;
        let rev_txt = format!(" Review {rev_pct:.1}% · ");
        let eff_txt = format!(
            " Effective {eff_pct:.1}% ({} cards · {} reviews)",
            format_count(&(unique_cards as f64)),
            format_count(&(total_reviews as f64)),
        );
        small_colored_job(
            ui,
            &[
                ("●", palette.green),
                (&rev_txt, palette.secondary_text),
                ("●", palette.orange),
                (&eff_txt, palette.secondary_text),
            ],
        )
    };

    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("SRS review accuracy").strong()).on_hover_text(format!(
            "Review accuracy: first-try correct / cards reviewed\nEffective accuracy: first-try correct / total reviews (including re-learning)\nDashed line: target retention ({:.0}%)",
            target_retention * 100.0
        ));
        for &opt in &srs::CHART_DAY_OPTIONS {
            let selected = *horizon == opt;
            let text = RichText::new(format!("{opt}d"))
                .small()
                .color(if selected { palette.accent } else { palette.secondary_text });
            let text = if selected { text.strong() } else { text };
            let button = egui::Button::new(text).frame(selected).min_size(egui::vec2(26.0, 18.0));
            if ui
                .add(button)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(format!("Show review accuracy for the past {opt} days"))
                .clicked()
            {
                *horizon = opt;
            }
        }
        if wide {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(summary_job.clone());
            });
        }
    });
    if !wide {
        ui.add(egui::Label::new(summary_job).wrap());
    }

    let len = data.len().max(1);
    let min_x = -((len - 1) as f64);
    let mut review_points = Vec::with_capacity(data.len());
    let mut effective_points = Vec::with_capacity(data.len());
    for d in data {
        let x = -(today.saturating_sub(d.day) as f64);
        if let Some(acc) = d.review_accuracy() {
            review_points.push([x, acc * 100.0]);
        }
        if let Some(eff) = d.effective_accuracy() {
            effective_points.push([x, eff * 100.0]);
        }
    }

    let data_for_hover = data.to_vec();
    let x_ticks = (ui.available_width() as f64 / 64.0).clamp(4.0, 10.0);

    let plot = Plot::new(("srs-accuracy", *horizon))
        .height(height)
        .sense(egui::Sense::hover())
        .allow_zoom(false)
        .allow_drag(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .allow_axis_zoom_drag(false)
        .y_axis_min_width(48.0)
        .show_grid([false, true])
        .include_x(min_x - 0.5)
        .include_x(0.5)
        .include_y(0.0)
        .include_y(104.0)
        .x_grid_spacer(move |input| nice_grid(input, x_ticks, 1.0))
        .y_grid_spacer(|_| {
            [0.0, 25.0, 50.0, 75.0, 100.0]
                .into_iter()
                .map(|value| GridMark { value, step_size: 25.0 })
                .collect()
        })
        .x_axis_formatter(move |mark, _| {
            if mark.value.fract() != 0.0 || mark.value < min_x || mark.value > 0.0 {
                return String::new();
            }
            let offset = (-mark.value) as usize;
            if offset == 0 { "Today".to_string() } else { format!("-{offset}d") }
        })
        .y_axis_formatter(|mark, _| {
            if (0.0..=100.0).contains(&mark.value) && mark.value.fract() == 0.0 {
                format!("{:.0}%", mark.value)
            } else {
                String::new()
            }
        })
        .label_formatter(move |pos| {
            let x = match pos {
                HoverPosition::NearDataPoint { position, .. } | HoverPosition::Elsewhere { position } => position.x,
            };
            let rounded = x.round();
            if rounded < min_x || rounded > 0.0 {
                return None;
            }
            let days_ago = (-rounded) as usize;
            let idx = data_for_hover.len().checked_sub(1 + days_ago)?;
            Some(srs_accuracy_tooltip(&data_for_hover, today, idx))
        });

    let inspected_x = inspected_day.and_then(|idx| data.get(idx)).map(|d| -(today.saturating_sub(d.day) as f64));
    let shown = plot.show(ui, |plot_ui| {
        plot_ui.hline(
            HLine::new("Target retention", target_retention * 100.0)
                .color(palette.secondary_text.linear_multiply(0.55))
                .width(1.0)
                .style(LineStyle::dashed_dense()),
        );
        if let Some(x) = inspected_x {
            plot_ui.vline(VLine::new("Inspected", x).color(palette.secondary_text).width(1.0));
        }
        plot_ui.line(Line::new("Review accuracy", review_points.clone()).color(palette.green).width(2.0));
        plot_ui.points(Points::new("Review accuracy", review_points).color(palette.green).radius(3.2));
        plot_ui.line(Line::new("Effective accuracy", effective_points.clone()).color(palette.orange).width(1.8));
        plot_ui.points(Points::new("Effective accuracy", effective_points).color(palette.orange).radius(2.8));
        finger
            .filter(|&p| plot_ui.response().rect.contains(p))
            .and_then(|p| {
                let rounded = plot_ui.plot_from_screen(p).x.round();
                if rounded < min_x || rounded > 0.0 {
                    return None;
                }
                let days_ago = (-rounded) as usize;
                data.len().checked_sub(1 + days_ago)
            })
    });
    DrawnSrsPlot { rect: shown.response.rect, inspected: shown.inner }
}

struct Metric {
    title: &'static str,
    /// Shown when hovering the title
    hint: Option<&'static str>,
    short: &'static str,
    /// Index of its log scale setting in `log_scales`
    scale: usize,
    color: Color32,
    /// Value for the chapter at a position
    value: fn(&BookStats, usize) -> f64,
    format: fn(&f64) -> String,
    /// Summarized by its last value (a running total) rather than min, average and max
    total: bool,
}

/// A chart being inspected on a touch screen.
#[derive(Clone, Copy)]
struct Inspect {
    /// Where the finger is
    finger: Option<egui::Pos2>,
    /// The chapter under it, to mark in every chart
    chapter: Option<f64>,
}

struct DrawnPlot {
    /// The scale label was clicked
    toggle: bool,
    rect: egui::Rect,
    /// Chapter under the finger, if it is on this plot
    inspected: Option<f64>,
}

/// Draws one plot card.
#[allow(clippy::too_many_arguments)]
fn metric_plot(
    ui: &mut Ui,
    m: &Metric,
    log: bool,
    stats: &BookStats,
    learned_x: Option<f64>,
    height: f32,
    palette: Palette,
    inspect: Inspect,
) -> DrawnPlot {
    let chapters = &stats.chapters;
    let values: Vec<f64> = (0..chapters.len()).map(|i| (m.value)(stats, i)).collect();
    let (min, max) = values.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    let avg = values.iter().sum::<f64>() / values.len().max(1) as f64;
    let f = m.format;
    let mut toggle = false;
    let wide = ui.available_width() > 640.0;
    let summary = if m.total {
        format!("total {}", f(values.last().unwrap_or(&0.0)))
    } else {
        format!("min {} · avg {} · max {}", f(&min), f(&avg), f(&max))
    };
    let summary = RichText::new(summary).small().color(palette.secondary_text);
    ui.horizontal_wrapped(|ui| {
        let title = ui.label(RichText::new(m.title).strong());
        if let Some(hint) = m.hint {
            title.on_hover_text(hint);
        }
        let (scale, other) = if log { ("log scale", "linear") } else { ("linear scale", "log") };
        let button = egui::Button::new(RichText::new(format!("{scale} ⇄")).small().color(palette.accent)).frame(false);
        toggle = ui
            .add(button)
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(format!("Switch to a {other} scale"))
            .clicked();
        if wide {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(summary.clone()));
        }
    });
    if !wide {
        ui.label(summary);
    }

    // Log axes plot log10 of the values; non-positive values cannot be shown there
    let to_y = |v: f64| if log { v.log10() } else { v };
    let points: Vec<[f64; 2]> = chapters
        .iter()
        .zip(&values)
        .filter(|&(_, &v)| !log || v > 0.0)
        .map(|(s, &v)| [s.chapter_index as f64, to_y(v)])
        .collect();

    let x_ticks = (ui.available_width() as f64 / 70.0).clamp(3.0, 12.0);
    // The scale is part of the id, so switching it resets the y range
    let mut plot = Plot::new(("metric", m.short, log))
        .height(height)
        // Hover only: no panning or zooming, and drags go to the page (scrolling on touch screens)
        .sense(egui::Sense::hover())
        .allow_zoom(false)
        .allow_drag(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .allow_axis_zoom_drag(false)
        .link_cursor(egui::Id::unique("chapter-cursor"), [true, false])
        .y_axis_min_width(48.0)
        .show_grid([false, true])
        // Same chapter range in every plot, even when a log plot cannot show its zero values
        .include_x(chapters.first().map_or(0.0, |c| c.chapter_index as f64 - 0.5))
        .include_x(chapters.last().map_or(1.0, |c| c.chapter_index as f64 + 0.5))
        // About one chapter label per 70 points, so labels stay readable on phones
        .x_grid_spacer(move |input| nice_grid(input, x_ticks, 1.0))
        .x_axis_formatter(|mark, _| if mark.value.fract() == 0.0 { format!("{:.0}", mark.value) } else { String::new() })
        .y_axis_formatter(move |mark, _| f(&if log { 10f64.powf(mark.value) } else { mark.value }))
        .label_formatter(move |pos| hover_text(pos, stats));
    plot = if log { plot.y_grid_spacer(log_grid) } else { plot.y_grid_spacer(|input| nice_grid(input, 5.0, 0.0)) };
    let shown = plot.show(ui, |plot_ui| {
        if let Some(x) = learned_x {
            plot_ui.vline(
                VLine::new("Learned up to here", x)
                    .color(palette.secondary_text.linear_multiply(0.55))
                    .width(1.5)
                    .style(LineStyle::dashed_dense()),
            );
        }
        if let Some(x) = inspect.chapter {
            plot_ui.vline(VLine::new("Inspected", x).color(palette.secondary_text).width(1.0));
        }
        plot_ui.line(Line::new(m.short, points.clone()).color(m.color).width(1.8));
        plot_ui.points(Points::new(m.short, points).color(m.color).radius(if chapters.len() <= 60 { 3.0 } else { 1.8 }));
        let finger = inspect.finger.filter(|&p| plot_ui.response().rect.contains(p));
        finger.map(|p| plot_ui.plot_from_screen(p).x.round())
    });
    DrawnPlot { toggle, rect: shown.response.rect, inspected: shown.inner }
}

/// Every metric of the chapter under the cursor.
fn hover_text(pos: &HoverPosition<'_>, stats: &BookStats) -> Option<String> {
    let x = match pos {
        HoverPosition::NearDataPoint { position, .. } | HoverPosition::Elsewhere { position } => position.x,
    };
    chapter_text(stats, x)
}

/// Every metric of the chapter at `x` on the chapter axis.
fn chapter_text(stats: &BookStats, x: f64) -> Option<String> {
    let i = stats.chapters.iter().position(|s| s.chapter_index as f64 == x.round())?;
    let s = &stats.chapters[i];
    Some(format!(
        "{}: {}\nNew words: {}\nDensity: {} per 100 words\nLearned so far: {}\nLength: {} words, {} characters",
        s.chapter_index,
        s.title,
        format_count(&(s.filtered_words as f64)),
        format_ratio(&per_100(s.filtered_words, stats.chapter_words[i])),
        format_count(&(stats.learned_so_far[i] as f64)),
        format_count(&(stats.chapter_words[i] as f64)),
        format_count(&(s.characters as f64)),
    ))
}

/// Evenly spaced grid lines at a 1-2-5 step giving about `target` lines, and at least `min_step` apart.
fn nice_grid(input: GridInput, target: f64, min_step: f64) -> Vec<GridMark> {
    let (lo, hi) = input.bounds;
    let span = hi - lo;
    if span.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
        return Vec::new();
    }
    let raw = span / target;
    let magnitude = 10f64.powf(raw.log10().floor());
    let step = magnitude * [1.0, 2.0, 5.0, 10.0].into_iter().find(|&m| raw <= m * magnitude).unwrap_or(10.0);
    let step = step.max(min_step);
    let first = (lo / step).ceil() as i64;
    let last = (hi / step).floor() as i64;
    (first..=last).map(|k| GridMark { value: k as f64 * step, step_size: step }).collect()
}

/// Grid lines at 1-2-5 steps of a log10 axis.
fn log_grid(input: GridInput) -> Vec<GridMark> {
    let (lo, hi) = input.bounds;
    if hi.partial_cmp(&lo) != Some(std::cmp::Ordering::Greater) || hi - lo > 12.0 {
        return Vec::new();
    }
    log_ticks(10f64.powf(lo), 10f64.powf(hi))
        .into_iter()
        .map(|v| {
            let value = v.log10();
            GridMark { value, step_size: if value.fract().abs() < 1e-9 { 1.0 } else { 0.3 } }
        })
        .collect()
}

impl eframe::App for ViewerApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.frame_started = Instant::now();
        timeline::frame_started();
        let ctx = ui.ctx().clone();
        timeline::step("storage replies", || self.handle_incoming(&ctx));
        timeline::step("settings", || self.apply_settings(&ctx));
        if self.state_loaded {
            self.font_manager.sync(&self.font_settings, &self.inbox, &ctx);
        } else {
            self.font_manager.apply_if_needed(&self.font_settings, &ctx);
        }
        if self.state_loaded && self.reviews_loaded {
            if !self.alpha_checked {
                self.alpha_checked = true;
                let today = srs::study_day(crate::state::now_millis());
                let mut adapted = self.edited_srs_settings;
                if srs::adapt_alpha_if_due(&self.reviews, today, &mut adapted) {
                    self.edited_srs_settings = adapted;
                    self.srs_settings = adapted;
                }
            }
            self.restore_view();
        }
        if let Some(wait) = ctx.input(|i| self.inspecting.update(i, &self.plot_rects)) {
            // Nothing else happens while the finger stays still: wake up when the press is long enough
            ctx.request_repaint_after(Duration::from_secs_f64(wait));
        }
        if self.applied_theme != Some(self.theme_mode) {
            ctx.set_theme(self.theme_mode.preference());
            ctx.request_repaint();
            self.applied_theme = Some(self.theme_mode);
        }
        let surface_key = (self.color_settings.space, self.color_settings.bg_light, self.color_settings.bg_dark);
        if self.applied_surface != Some(surface_key) {
            theme::apply_visuals(&ctx, self.color_settings);
            ctx.request_repaint();
            self.applied_surface = Some(surface_key);
        }
        let palette = Palette::for_theme(ui.visuals(), self.color_settings);
        if self.applied_page_bg != Some(palette.content) {
            platform::sync_page_theme(palette.content);
            self.applied_page_bg = Some(palette.content);
        }
        // While inspecting a chart, dragging moves the hover instead of scrolling
        let scrolling = if self.inspecting.active {
            egui::scroll_area::ScrollSource { drag: egui::scroll_area::DragScroll::Never, ..Default::default() }
        } else {
            egui::scroll_area::ScrollSource::default()
        };

        let reader_frame = egui::Frame::new().fill(palette.content).inner_margin(egui::Margin::symmetric(16, 8));
        let ready = self.state_loaded && self.reviews_loaded;
        let show_fixed_top_bar = ready && !(self.view == View::Reader && self.reader.is_some());
        if show_fixed_top_bar {
            egui::Panel::top("top-bar")
                .exact_size(TOP_BAR_HEIGHT)
                .frame(
                    egui::Frame::new()
                        .fill(palette.sidebar)
                        .inner_margin(egui::Margin::symmetric(12, 6))
                        .stroke(egui::Stroke::NONE),
                )
                .show_separator_line(true)
                .show(ui, |ui| {
                    self.main_top_bar_contents(ui, palette);
                });
        }
        let active_reader = self.view == View::Reader && self.reader.is_some();
        if show_fixed_top_bar && active_reader {
            ctx.request_discard("switched to reader");
            if ctx.will_discard() {
                return;
            }
        }

        if !ready {
            // Nothing until the saved state is read (on the web, from storage, a few frames later): it says
            // whether to show the reader, flashcards or the statistics
            egui::CentralPanel::default().frame(egui::Frame::new().fill(palette.content)).show(ui, |_| {});
        } else if active_reader {
            self.plot_rects.clear();
            egui::CentralPanel::default().frame(reader_frame).show(ui, |ui| self.reader_view(ui, palette));
            if ctx.will_discard() {
                return;
            }
        } else if self.view == View::Flashcards && self.flashcards.is_some() {
            self.plot_rects.clear();
            egui::CentralPanel::default().frame(reader_frame).show(ui, |ui| self.flashcards_view(ui, palette));
        } else if self.wanted_reader.is_some() {
            self.plot_rects.clear();
            egui::CentralPanel::default().frame(reader_frame).show(ui, |ui| self.opening_reader_view(ui, palette));
        } else if self.wanted_flashcards.is_some() {
            self.plot_rects.clear();
            egui::CentralPanel::default().frame(reader_frame).show(ui, |ui| self.opening_flashcards_view(ui, palette));
        } else {
            let horizontal = is_horizontal_layout(ctx.content_rect().size());
            egui::Panel::top("stats-sub-bar")
                .exact_size(SUB_BAR_HEIGHT)
                .frame(
                    egui::Frame::new()
                        .fill(palette.content)
                        .inner_margin(egui::Margin::symmetric(12, 5))
                        .stroke(egui::Stroke::NONE),
                )
                .show_separator_line(true)
                .show(ui, |ui| {
                    self.statistics_sub_bar_contents(ui, palette, horizontal);
                });
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(palette.content))
                .show(ui, |ui| self.statistics_view(ui, palette, horizontal, scrolling));
        }
        self.settings_window(&ctx, palette);
        // After drawing, so the window shows this frame while the slow work runs
        self.do_work(&ctx);
        timeline::step("sync", || self.sync_step(&ctx));
        timeline::step("saving the state", || self.save_state(&ctx));
        timeline::step("saving the reviews", || self.save_reviews(&ctx));
        let loading = !self.state_loaded
            || !self.reviews_loaded
            || !self.to_restore.is_empty()
            || !self.restoring.is_empty()
            || !self.pending.is_empty()
            || matches!(self.dictionary, DictionaryState::Checking { .. } | DictionaryState::Loading { .. });
        timeline::frame_ended(loading);
    }
}

/// The id of the next new book: after every id the saved state used (`saved_next`, `saved`) and every book
/// something is stored for (`stored`), so a new book never takes the files of another.
fn next_book_id(saved_next: u64, saved: &[u64], stored: &[u64]) -> u64 {
    saved.iter().chain(stored).map(|id| id + 1).max().unwrap_or(0).max(saved_next)
}

/// What the sync engine asks of the app.
impl sync::engine::Host for ViewerApp {
    fn local(&self) -> SyncDoc {
        self.local_records()
    }

    fn adopt(&mut self, remote: &SyncDoc) {
        self.adopt_records(remote);
    }

    fn local_reviews(&self) -> Vec<ReviewEvent> {
        self.reviews.clone()
    }

    fn adopt_reviews(&mut self, merged: Vec<ReviewEvent>) {
        let merged = srs::merge_reviews(&self.reviews, &merged);
        if self.reviews != merged {
            self.reviews = merged;
            self.reviews_version += 1;
            let bytes = srs::encode_jsonl(&self.reviews);
            storage::write(&self.inbox, &self.ctx, Key::Reviews, &bytes);
            self.saved_reviews = Some(self.reviews.clone());
        }
    }

    fn local_files(&self) -> Vec<String> {
        self.books.iter().filter_map(|b| b.hash.clone()).collect()
    }

    fn can_download(&self) -> bool {
        self.current_state().books.iter().all(|b| b.hash.is_some() || self.unhashable.contains(&b.id))
    }

    fn read_source(&mut self, hash: &str) -> bool {
        let Some(id) = self.books.iter().find(|b| b.hash.as_deref() == Some(hash)).map(|b| b.id) else { return false };
        if self.damaged.contains(&id) {
            return false;
        }
        self.sync_reads.insert(id, hash.to_string());
        storage::read(&self.inbox, &self.ctx, Key::Source(id));
        true
    }

    fn downloaded(&mut self, hash: &str, record: &BookRecord, bytes: Vec<u8>, detail: &str) -> Result<(), sync::engine::Rejected> {
        self.add_downloaded(hash, record, bytes, detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, Event, Modifiers, PointerButton, RawInput, TouchDeviceId, TouchId, TouchPhase};

    #[test]
    fn new_books_never_take_the_id_of_stored_ones() {
        // Saved state and storage agree
        assert_eq!(next_book_id(2, &[0, 1], &[0, 1]), 2);
        // The saved state is gone or older, but a book is still stored: its files are not overwritten
        assert_eq!(next_book_id(0, &[], &[0]), 1);
        assert_eq!(next_book_id(3, &[0], &[0, 5]), 6);
        // Ids of removed books are not reused either
        assert_eq!(next_book_id(4, &[1], &[1]), 4);
        assert_eq!(next_book_id(0, &[], &[]), 0);
    }

    /// Feeds one frame at `time` and returns whether the chart is being inspected.
    fn frame(ctx: &egui::Context, press: &mut LongPress, time: f64, events: Vec<Event>) -> bool {
        let input = RawInput { time: Some(time), events, ..Default::default() };
        let chart = [egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 200.0))];
        let mut output = ctx.run_ui(input, |ui| {
            ui.ctx().input(|i| press.update(i, &chart));
        });
        // No renderer applies the font texture in tests
        output.textures_delta.clear();
        press.active
    }

    fn touch(phase: TouchPhase, x: f32, y: f32) -> Vec<Event> {
        let pos = pos2(x, y);
        let touch = Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1), phase, pos, force: None };
        match phase {
            TouchPhase::Start => vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }, touch],
            TouchPhase::Move => vec![Event::PointerMoved(pos), touch],
            _ => vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }, touch, Event::PointerGone],
        }
    }

    #[test]
    fn still_long_press_on_a_chart_inspects_until_released() {
        let (ctx, mut press) = (egui::Context::default(), LongPress::default());
        assert!(!frame(&ctx, &mut press, 1.0, touch(TouchPhase::Start, 100.0, 100.0)));
        assert!(!frame(&ctx, &mut press, 1.2, vec![]));
        assert!(frame(&ctx, &mut press, 1.5, vec![]));
        // Dragging keeps inspecting, however far the finger goes
        assert!(frame(&ctx, &mut press, 1.6, touch(TouchPhase::Move, 250.0, 120.0)));
        assert!(!frame(&ctx, &mut press, 1.7, touch(TouchPhase::End, 250.0, 120.0)));
        // A later quick drag scrolls again
        assert!(!frame(&ctx, &mut press, 3.0, touch(TouchPhase::Start, 100.0, 100.0)));
        assert!(!frame(&ctx, &mut press, 3.1, touch(TouchPhase::Move, 100.0, 40.0)));
        assert!(!frame(&ctx, &mut press, 3.6, vec![]));
    }

    #[test]
    fn long_press_outside_charts_or_with_a_mouse_does_not_inspect() {
        let (ctx, mut press) = (egui::Context::default(), LongPress::default());
        assert!(!frame(&ctx, &mut press, 1.0, touch(TouchPhase::Start, 500.0, 500.0)));
        assert!(!frame(&ctx, &mut press, 2.0, vec![]));

        let (ctx, mut press) = (egui::Context::default(), LongPress::default());
        let click = Event::PointerButton { pos: pos2(100.0, 100.0), button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE };
        assert!(!frame(&ctx, &mut press, 1.0, vec![Event::PointerMoved(pos2(100.0, 100.0)), click]));
        assert!(!frame(&ctx, &mut press, 2.0, vec![]));
    }

    #[test]
    fn dictionary_decision_boots_from_stored_before_remote() {
        // Stored version wins immediately, even before remote responds or when offline
        assert_eq!(decide_dictionary(Some(Some("v1")), None), DictionaryAction::UseStored("v1"));
        assert_eq!(decide_dictionary(Some(Some("v1")), Some(None)), DictionaryAction::UseStored("v1"));
        assert_eq!(decide_dictionary(Some(Some("v1")), Some(Some("v2"))), DictionaryAction::UseStored("v1"));
        // Missing stored version waits for remote, then downloads or fails
        assert_eq!(decide_dictionary(Some(None), None), DictionaryAction::Wait);
        assert_eq!(decide_dictionary(None, Some(Some("v2"))), DictionaryAction::Wait);
        assert_eq!(decide_dictionary(Some(None), Some(Some("v2"))), DictionaryAction::Download("v2"));
        assert_eq!(decide_dictionary(Some(None), Some(None)), DictionaryAction::Fail);
    }

    #[test]
    fn background_dictionary_update_triggers_only_on_newer_version() {
        assert_eq!(should_background_update("v1", None), None);
        assert_eq!(should_background_update("v1", Some(&None)), None);
        assert_eq!(should_background_update("v1", Some(&Some(String::new()))), None);
        assert_eq!(should_background_update("v1", Some(&Some("v1".into()))), None);
        assert_eq!(should_background_update("v1", Some(&Some("v2".into()))), Some("v2"));
    }

    #[test]
    fn numeric_slider_opens_ime_on_tap_and_persists_pitch_gap() {
        let mut state = SavedState::default();
        assert_eq!(state.reader_pitch_gap, reader::DEFAULT_PITCH_GAP);
        state.reader_pitch_gap = 0.25;
        let roundtrip = SavedState::load(Some(&serde_json::to_vec(&state).unwrap()));
        assert_eq!(roundtrip.reader_pitch_gap, 0.25);

        let rec = SettingsRecord::of(&state);
        assert_eq!(rec.reader_pitch_gap, 0.25);

        // Tapping the TextEdit inside numeric_slider produces platform_output.ime and keeps focus across frames
        // even when backed by an f32 like reader_pitch_gap (0.05_f32 -> 0.05000000074505806_f64).
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let palette = Palette::of(&egui::Visuals::light());
        let mut gap_f32: f32 = 0.05;
        let mut run = |events: Vec<Event>| {
            let mut rects = Vec::new();
            let input = RawInput {
                screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(380.0, 200.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let mut val = round_decimals(f64::from(gap_f32), 2);
                    if numeric_slider(ui, "test-gap", &mut val, 0.0..=1.0, 0.01, 2, "×", palette, &mut rects) {
                        gap_f32 = val as f32;
                    }
                });
            });
            out.textures_delta.clear();
            (out.platform_output.ime, rects)
        };
        let (ime0, rects) = run(vec![]);
        assert!(ime0.is_none());
        let edit_center = rects[0].0.center();
        assert!(rects[0].1, "decimal flag should be true for 2-decimal slider");
        // Frame 1: pointer press
        let (ime1, _) = run(vec![
            Event::PointerMoved(edit_center),
            Event::PointerButton { pos: edit_center, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
        ]);
        assert!(ime1.is_some(), "pressing numeric box must emit IMEOutput");
        // Frame 2: pointer release
        let (ime2, _) = run(vec![
            Event::PointerButton { pos: edit_center, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
        ]);
        assert!(ime2.is_some(), "releasing numeric box must keep IMEOutput");
        // Frames 3 & 4: idle frames must keep focus and selection intact
        assert!(run(vec![]).0.is_some(), "frame 3 must keep IMEOutput");
        assert!(run(vec![]).0.is_some(), "frame 4 must keep IMEOutput");
        // Typing a value updates gap_f32
        run(vec![
            Event::Text("0.15".into()),
            Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE },
        ]);
        assert_eq!(gap_f32, 0.15_f32);
    }

    #[test]
    fn theme_and_color_settings_persist_sync_and_render_numeric_rects() {
        let mut state = SavedState::default();
        assert_eq!(state.theme_mode, ThemeMode::Auto);
        assert_eq!(state.colors, ColorSettings::default());
        state.theme_mode = ThemeMode::Dark;
        state.colors.space = ColorSpace::Hsl;
        state.colors.light_mode = LightnessMode::Separate;
        state.colors.hue = 90;
        state.colors.contrast_split = 12;
        state.colors.graphics_contrast_split = -8;
        state.colors.bg_light = 92;
        state.colors.bg_dark = 22;
        state.colors.pitch_shift = 120;

        let loaded = SavedState::load(Some(&serde_json::to_vec(&state).unwrap()));
        assert_eq!(loaded.theme_mode, ThemeMode::Dark);
        assert_eq!(loaded.colors, state.colors);

        let rec = SettingsRecord::of(&state);
        assert_eq!(rec.theme_mode, ThemeMode::Dark);
        assert_eq!(rec.colors, state.colors);

        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let mut sym_colors = ColorSettings::default();
        let palette = Palette::for_theme(&egui::Visuals::light(), sym_colors);
        let mut rects = Vec::new();
        let input = RawInput {
            screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(380.0, 600.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input.clone(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                color_settings_ui(ui, &mut sym_colors, palette, &mut rects);
            });
        });
        out.textures_delta.clear();
        assert_eq!(rects.len(), 5, "expected 5 numeric input rects in symmetric mode (saturation, text d, graphics d, bg_light, bg_dark)");
        assert!(rects.iter().all(|&(_, decimal)| !decimal));

        let mut sep_colors = ColorSettings { light_mode: LightnessMode::Separate, ..ColorSettings::default() };
        let mut sep_rects = Vec::new();
        let mut out = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                color_settings_ui(ui, &mut sep_colors, palette, &mut sep_rects);
            });
        });
        out.textures_delta.clear();
        assert_eq!(sep_rects.len(), 7, "expected 7 numeric input rects in separate mode (saturation, text light/dark L, graphics light/dark L, bg_light, bg_dark)");
        assert!(sep_rects.iter().all(|&(_, decimal)| !decimal));
    }

    #[test]
    fn srs_forecast_plot_renders_and_switches_horizons() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let palette = Palette::for_theme(&egui::Visuals::light(), ColorSettings::default());
        let today = 20_796;
        let sample = vec![
            srs::ForecastDay { scheduled: 12, projected_reviews: 12, projected_new: 0, projected_swipes: 14 },
            srs::ForecastDay { scheduled: 8, projected_reviews: 15, projected_new: 5, projected_swipes: 27 },
            srs::ForecastDay { scheduled: 5, projected_reviews: 14, projected_new: 6, projected_swipes: 26 },
        ];
        let tip = srs_day_tooltip(&sample, DoneToday::default(), today, 1);
        assert!(tip.contains("+1d (Dec 10)"));
        assert!(tip.contains("Scheduled now: 8"));
        assert!(tip.contains("Projected cards: ~20 (+7 recurring, +5 new)"));
        assert!(tip.contains("Expected total swipes: ~27 (+7 re-learning)"));
        assert!(tip.contains("Cumulative: 20 scheduled · ~32 cards · ~41 swipes"));

        let done = DoneToday { cards: 150, relearn_swipes: 42, active_relearning: 0 };
        let mut with_done = sample.clone();
        with_done[0] = srs::ForecastDay::default();
        let today_tip = srs_day_tooltip(&with_done, done, today, 0);
        assert!(today_tip.contains("Done today: 150 cards · 192 swipes (+42 re-learning)"));
        assert!(today_tip.contains("Remaining today: 0"));
        assert!(today_tip.contains("Cumulative: 0 scheduled · ~150 cards · ~192 swipes"));

        let next_tip = srs_day_tooltip(&with_done, done, today, 1);
        assert!(next_tip.contains("Cumulative: 8 scheduled · ~170 cards · ~219 swipes"));

        let mut mid_session = sample.clone();
        mid_session[0] = srs::ForecastDay { scheduled: 3, projected_reviews: 3, projected_new: 4, projected_swipes: 10 };
        let mid_tip = srs_day_tooltip(&mid_session, done, today, 0);
        assert!(mid_tip.contains("Remaining scheduled: 3"));
        assert!(mid_tip.contains("Remaining projected: ~7 cards (+4 new) · ~10 swipes"));

        for days in srs::CHART_DAY_OPTIONS {
            for d_today in [DoneToday::default(), done] {
                let mut horizon = days;
                let forecast = vec![
                    srs::ForecastDay { scheduled: 4, projected_reviews: 10, projected_new: 3, projected_swipes: 18 };
                    days
                ];
                let input = RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(520.0, 320.0))),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let drawn = srs_forecast_plot(ui, &forecast, d_today, today, 100, 250, &mut horizon, MIN_PLOT_HEIGHT, palette, None, None);
                        assert!(drawn.rect.height() > 100.0, "unexpected plot height {}", drawn.rect.height());
                        assert!(drawn.rect.width() > 300.0, "unexpected plot width {}", drawn.rect.width());
                    });
                });
                out.textures_delta.clear();
            }
        }
    }

    #[test]
    fn srs_accuracy_plot_renders_tooltips_and_switches_horizons() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let palette = Palette::for_theme(&egui::Visuals::light(), ColorSettings::default());
        let today = 20_799;
        let sample = vec![
            srs::DailyReviewAccuracy { day: today - 2, first_try_correct: 0, unique_cards: 0, total_reviews: 0 },
            srs::DailyReviewAccuracy { day: today - 1, first_try_correct: 8, unique_cards: 10, total_reviews: 13 },
            srs::DailyReviewAccuracy { day: today, first_try_correct: 5, unique_cards: 5, total_reviews: 5 },
        ];

        let empty_tip = srs_accuracy_tooltip(&sample, today, 0);
        assert!(empty_tip.contains("-2d (Dec 10)"));
        assert!(empty_tip.contains("No reviews"));

        let active_tip = srs_accuracy_tooltip(&sample, today, 1);
        assert!(active_tip.contains("-1d (Dec 11)"));
        assert!(active_tip.contains("Review accuracy: 80.0% (8/10)"));
        assert!(active_tip.contains("Effective accuracy: 61.5% (8/13)"));
        assert!(active_tip.contains("Re-learning reviews: 3"));

        let today_tip = srs_accuracy_tooltip(&sample, today, 2);
        assert!(today_tip.contains("Today (Dec 12)"));
        assert!(today_tip.contains("Review accuracy: 100.0% (5/5)"));
        assert!(today_tip.contains("Effective accuracy: 100.0% (5/5)"));

        for days in srs::CHART_DAY_OPTIONS {
            for populated in [true, false] {
                let mut horizon = days;
                let data: Vec<srs::DailyReviewAccuracy> = (0..days)
                    .map(|i| {
                        let day = today.saturating_sub((days - 1 - i) as u64);
                        if !populated || i % 3 == 0 {
                            srs::DailyReviewAccuracy { day, first_try_correct: 0, unique_cards: 0, total_reviews: 0 }
                        } else if i % 2 == 0 {
                            srs::DailyReviewAccuracy { day, first_try_correct: 10, unique_cards: 10, total_reviews: 10 }
                        } else {
                            srs::DailyReviewAccuracy { day, first_try_correct: 8, unique_cards: 10, total_reviews: 13 }
                        }
                    })
                    .collect();
                let input = RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(520.0, 320.0))),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let drawn = srs_accuracy_plot(ui, &data, today, 0.85, &mut horizon, MIN_PLOT_HEIGHT, palette, None, None);
                        assert!(drawn.rect.height() > 100.0, "unexpected plot height {}", drawn.rect.height());
                        assert!(drawn.rect.width() > 300.0, "unexpected plot width {}", drawn.rect.width());
                    });
                });
                out.textures_delta.clear();
            }
        }
    }

    #[test]
    fn reader_overlay_bars_auto_hide_and_reveal_on_interaction() {
        let ctx = egui::Context::default();
        let top_rect = egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(400.0, TOP_BAR_HEIGHT));
        let bottom_rect = egui::Rect::from_min_size(pos2(0.0, 600.0 - TOP_BAR_HEIGHT), egui::vec2(400.0, TOP_BAR_HEIGHT));
        let mut bars = ReaderOverlayBars::new();

        let mut step = |time: f64, events: Vec<Event>, keep_open: bool| -> (bool, bool) {
            let input = RawInput {
                time: Some(time),
                screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(400.0, 600.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    bars.update(ui.ctx(), top_rect, bottom_rect, 1.0, keep_open, false, ui.layer_id());
                });
            });
            out.textures_delta.clear();
            (bars.visible, bars.revealed_this_frame)
        };

        // Starts visible, stays visible before 1.0s, hides at >= 1.0s
        assert_eq!(step(1.0, vec![], false), (true, false));
        assert_eq!(step(1.5, vec![], false), (true, false));
        assert_eq!(step(2.0, vec![], false), (false, false));

        // Stationary cursor or click outside bars does not reveal
        assert_eq!(step(2.1, vec![Event::PointerMoved(pos2(200.0, 300.0))], false), (false, false));

        // Moving cursor into top bar reveals it and keeps it alive while moving inside
        assert_eq!(step(2.2, vec![Event::PointerMoved(pos2(100.0, 12.0))], false), (true, false));
        assert_eq!(step(3.0, vec![Event::PointerMoved(pos2(120.0, 14.0))], false), (true, false));
        // Still inside bar without moving: hides 1.0s after last movement, and stays hidden while stationary
        assert_eq!(step(3.9, vec![], false), (true, false));
        assert_eq!(step(4.0, vec![], false), (false, false));
        assert_eq!(step(4.5, vec![], false), (false, false));

        // Clicking inside hidden bottom bar reveals it and marks revealed_this_frame
        let bottom_pt = pos2(200.0, 585.0);
        step(5.0, vec![Event::PointerMoved(bottom_pt)], false);
        // Move away first so hover doesn't reveal before click, then tap bottom bar directly
        step(5.1, vec![Event::PointerMoved(pos2(200.0, 300.0))], false);
        assert_eq!(step(6.2, vec![], false), (false, false));
        step(6.3, vec![Event::PointerButton { pos: bottom_pt, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }], false);
        assert_eq!(
            step(6.35, vec![Event::PointerButton { pos: bottom_pt, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }], false),
            (true, true)
        );

        // keep_open keeps bars visible beyond delay
        assert_eq!(step(10.0, vec![], true), (true, false));
    }

    #[test]
    fn layout_mode_distinguishes_vertical_and_horizontal() {
        assert!(!is_horizontal_layout(egui::vec2(390.0, 844.0)));
        assert!(!is_horizontal_layout(egui::vec2(550.0, 500.0)));
        assert!(is_horizontal_layout(egui::vec2(667.0, 375.0)));
        assert!(is_horizontal_layout(egui::vec2(1280.0, 800.0)));
    }

    #[test]
    fn reader_overlay_bar_is_visible_on_first_frame() {
        fn find_statistics_opacity(shape: &egui::epaint::Shape) -> Option<f32> {
            match shape {
                egui::epaint::Shape::Text(text) if text.galley.text() == "Statistics" => Some(text.opacity_factor),
                egui::epaint::Shape::Vec(shapes) => shapes.iter().find_map(find_statistics_opacity),
                _ => None,
            }
        }
        fn has_full_fill_rect(shape: &egui::epaint::Shape, rect: egui::Rect, color: egui::Color32) -> bool {
            match shape {
                egui::epaint::Shape::Rect(r) => r.rect == rect && r.fill == color,
                egui::epaint::Shape::Vec(shapes) => shapes.iter().any(|s| has_full_fill_rect(s, rect, color)),
                _ => false,
            }
        }

        let ctx = egui::Context::default();
        let top_rect = egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(400.0, TOP_BAR_HEIGHT));
        let fill = egui::Color32::from_rgb(240, 240, 240);
        let input = RawInput {
            time: Some(1.0),
            screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(400.0, 600.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            let ctx = ui.ctx().clone();
            show_reader_overlay_bar(&ctx, egui::Id::unique("reader-top-overlay"), top_rect, |ui| {
                ui.painter().rect_filled(top_rect, 0.0, fill);
                let _ = ui.button("Statistics");
            });
        });
        out.textures_delta.clear();
        assert!(
            out.shapes.iter().any(|c| has_full_fill_rect(&c.shape, top_rect, fill)),
            "expected reader overlay bar background at full opacity on frame 1"
        );
        let opacity = out.shapes.iter().find_map(|c| find_statistics_opacity(&c.shape));
        assert_eq!(opacity, Some(1.0), "expected reader overlay bar text at full opacity on frame 1");
    }

    #[test]
    fn settings_sections_collapse_every_time_settings_opens() {
        let ctx = egui::Context::default();
        let mut t = 1.0_f64;
        let mut run = |epoch: u64, events: Vec<Event>| -> (bool, egui::Rect) {
            t += 0.05;
            let mut body_shown = false;
            let mut header_rect = egui::Rect::NOTHING;
            let input = RawInput {
                time: Some(t),
                screen_rect: Some(egui::Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(400.0, 600.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.push_id(("settings-session", epoch), |ui| {
                        let resp = egui::CollapsingHeader::new("Appearance").default_open(false).show(ui, |ui| {
                            ui.label("Auto");
                            body_shown = true;
                        });
                        header_rect = resp.header_response.rect;
                    });
                });
            });
            out.textures_delta.clear();
            (body_shown, header_rect)
        };

        // Opening Settings (epoch 1): section starts collapsed
        let (shown, rect) = run(1, vec![]);
        assert!(!shown);

        // Clicking header expands section during epoch 1
        let click_pos = rect.center();
        run(1, vec![Event::PointerMoved(click_pos)]);
        run(1, vec![Event::PointerButton { pos: click_pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        run(1, vec![Event::PointerButton { pos: click_pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        let (shown, _) = run(1, vec![]);
        assert!(shown);

        // Reopening Settings (epoch 2): section starts collapsed again
        let (shown, _) = run(2, vec![]);
        assert!(!shown);
    }
}
