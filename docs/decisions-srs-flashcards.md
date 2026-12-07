# SRS flashcards: decisions and what remains

The viewer gained an **SRS flashcards** mode alongside the statistics and the reader (3 December 2026, commit `88c8a9c`). This document records what was decided and why, what was rejected or adjusted while trying it on a phone screen, and what remains open.

## Decisions

### 1. Navigation and view state
- **Beside the reader button:** a `🃏` button sits right next to `📖` in the sidebar header (`viewer/src/app.rs`), opening flashcards for the currently selected book. The flashcards top bar has `📊` (statistics), `📖` (reader), a book selector to switch which book feeds new words, and `⚙` (settings).
- **View persistence and sync:** `ViewState` and `ViewRecord` (`viewer/src/state.rs`, `viewer/src/sync/mod.rs`) gained a `flashcards: bool` flag (defaulting to `false`, omitted when false so older states and sync docs load without bumping `FORMAT = 1`). Reloading the page or syncing across devices reopens flashcards on the active book without flashing the statistics first.

### 2. Word queue: starting chapter and first-appearance order
- **Start after *Learned up to*:** if a book has *Learned up to* set to chapter `pos`, new words start from `pos + 1` (chapter `0` when unset), skipping any word already in the SRS history or listed in any book's learned chapters (`Book::learned_words`).
- **First-appearance order, not descending frequency:** the viewer's existing `Book::words` lists (`src/frequency.rs`) are sorted by descending frequency in each chapter, not order of appearance. To keep the exact same filtered vocabulary (respecting coverage target, min book count, min chapters, katakana filter, and particle setting) while introducing words as they appear in the story, `viewer/src/flashcards.rs` tokenizes each needed chapter lazily with `JapaneseTokenizer` and orders that chapter's listed words by their first `span.start` in the text. Chapters whose listed words are all already known are skipped without tokenizing.
- **Canonical deduplication:** cards are keyed globally by `ParsedWord::key()` (dictionary form, plus reading for homographs), matching `Book::words`, so words shared across chapters or books keep a single memory state while displaying the active book's usual spelling (`Book::spelling`).
- **Definition-only cards:** both vocabulary lists (`viewer/src/book.rs`) and new SRS card selection (`viewer/src/flashcards.rs`) filter candidates through `Definitions::contains` / `Definitions::has_definition` so words without a JMdict entry are never introduced as new flashcards (while legacy cards already in `reviews.jsonl` remain accessible until deleted).
- **Permanent card deletion:** a subtle light-grey trashbin icon at the top right of each card (front and back) opens a `"Delete card?"` confirmation modal; confirming appends a `GRADE_DELETED = 0` tombstone event to `reviews.jsonl` so `srs::replay` and `merge_reviews` remove the card permanently across synced devices without ever resurrecting it.
- **Continuous chapter progression:** new words pull continuously from chapter to chapter without waiting to finish a chapter's queue, interleaved with all due review cards across books.

### 3. Card UI, first sentence, and interactions
- **Front and back:** the front shows the word prominently (`display_word`) plus a subtle status badge (`New`, `Review`, `Relearning`, or `Reviewed · Correct/Wrong`) and a small hint (`Tap or Space to reveal · Swipe or ← / → to grade`) that disappears after the first review of the session (`hint_dismissed`). When randomized flashcard fonts are enabled in Settings ([font decisions](decisions-fonts.md)), each card picks a random font from the active pool (always including the active default font), and holding the front for 180 ms peeks in the default font while subtly displaying the rolled font's name without flipping on release. The back reuses the reader's `word_ui` (`viewer/src/reader.rs`) in dictionary order (`WordDisplay::Dictionary`: pronunciation starts on a new line below the headword in both the reader and SRS, and SRS keeps JMdict's reading and sense order rather than reordering by the example sentence, with clickable kanji opening `kanji_ui`). The word's **first sentence** from that chapter is pinned at the **bottom** of the card with the target word highlighted, and any sentence-specific counter reading, conjugation forms, and `"as used here"` marker sit directly below the example sentence.
- **Phone-sized full-height layout:** the card fills the available viewport height (`card_col_rect`) with the dictionary scroll area expanding into the remaining space above the sentence box, and the bottom action buttons (`Show answer (Space)` or `← Wrong` / `Correct →` with interval previews) pinned cleanly in a separate `buttons_rect` above the viewport bottom edge so they are neither cropped nor dragged along when swiping.
- **Swiping and keyboard shortcuts:**
  - Dragging left (or pressing `←`) grades **Wrong** (`Again` = 1); dragging right (or pressing `→`) grades **Correct** (`Good` = 3). Both work directly from the **front or back** of the card, since history navigation makes accidental swipes trivial to inspect and overwrite. Only the card translates horizontally during a drag; vertical drags inside the dictionary `ScrollArea` do not trigger a swipe.
  - Tapping/clicking anywhere non-clickable on the front flips to the back; tapping/clicking anywhere non-clickable on the back (outside kanji links and open popups) closes an open Kanji popup first or flips back to the front (`Space` / `Enter` toggles front ↔ back).

### 4. Review history navigation and overwrite
- **`‹`, `›`, and `Current` controls** above the card let the user step back and forth through the last 200 reviewed cards (`HistoryEntry`), inspect the dictionary/sentence/kanji, and swipe or press `←` / `→` again to **overwrite** a past grade rather than only supporting single-step undo.
- Overwriting updates the original event in place (`srs::overwrite_review`) with a stamped modification timestamp `m` (`stamp_at`), recomputes all FSRS states from the log immediately, and advances the history cursor forward one card.

### 5. FSRS-6 scheduler and damped daily pacing
Implemented in `viewer/src/srs.rs`:
- **FSRS-6 (21 default weights)** with binary grading (`Again` = 1, `Good` = 3), power-law forgetting curve, linear-damped difficulty mean reversion, same-day stability updates, and deterministic ±5% interval fuzz (FNV-1a seeded from `(word, timestamp_ms)`) for intervals ≥ 3 days.
- **Hidden reading reinforcement:** default **85%** target retention (configurable `70%–95%` in Settings), assuming reading chapters provides unlogged exposures.
- **Study-day rollover (`03:00 UTC`):** `study_day(ms)` subtracts 3 hours before dividing by `86_400_000 ms`, so late-night reviews belong to the same study day while overnight sleep is counted as `delta_days >= 1`.
- **Same-day relearning:** failed cards (`Again`) stay due on the same day (`RELEARN_DELAY_MS = 60s` and a 3-card session cooldown) until answered `Good`, or appear at the end of the queue if no other cards remain.
- **Damped adaptive new-card controller:**
  - Computes start-of-day instantaneous load $L = (1 + (1 - r_{\text{target}})) \sum_{c:\text{first\_day} < \text{today}} \frac{1}{\max(1, I_c)}$ and sets today's quota to $\operatorname{clamp}(\lfloor (B - L) / \alpha \rfloor,\ 0,\ N_{\max})$ with defaults $B = 250$ reviews/day, $N_{\max} = 40$ new/day, and $\alpha = 6.5$.
  - **Live $\alpha$ adaptation:** once at least 7 study days exist (and at most once every 7 days), updates $\alpha \leftarrow \operatorname{clamp}(\alpha (1 + 0.15 (\bar{A}_{7d} - B)/B),\ 3.0,\ 12.0)$ from the trailing 7-day review count, skipping inactive weeks with zero reviews.

### 6. Event-sourced time series and Dropbox sync
- **Separate `/reviews.jsonl` file:** reviews are stored locally as newline-delimited JSON in `reviews.jsonl` (`Key::Reviews` in `viewer/src/storage.rs`) and synced to `/reviews.jsonl` in Dropbox (`viewer/src/sync/engine.rs`) independently of `/state.json`, so reader page turns do not re-upload the review log and flashcard reviews do not rewrite `state.json`. When neither device has reviews, `/reviews.jsonl` is not created.
- **Conflict-free merge (`merge_reviews`):** local and remote logs merge by set union keyed on `(t, w)`, keeping the event with the highest `effective_modified()` (`m.unwrap_or(t)`) and a deterministic tie-breaker, so offline reviews and overwritten grades across devices combine without data loss.
- **SRS settings sync:** `SrsSettings` (`target_retention`, `daily_budget`, `max_new_per_day`, `alpha`, `alpha_day`) syncs in `SettingsRecord` alongside word-list and reader settings.

## Rejected or replaced approaches
- **Embedding reviews inside `/state.json`:** rejected because every reader page turn and setting change would rewrite and conflict with the growing review log.
- **Using `Book::words` order directly:** rejected once checking `src/frequency.rs` showed `Book::words` is sorted by descending chapter frequency rather than order of appearance in the chapter.
- **Raw `< 24h` check for same-day vs multi-day FSRS reviews:** replaced by `study_day` difference so reviewing at 23:00 and 08:00 the next morning counts as `1` elapsed day.
- **Including today's new cards in `start_of_day_load`:** rejected because introducing a new card would lower today's remaining quota mid-session.
- **Moving the bottom action buttons with the swipe offset:** replaced by keeping `buttons_rect` stationary while only `card_col_rect` slides.
- **Reading `pointer.press_origin()` on the click-release frame:** failed in practice because `egui` clears `press_origin()` on release; replaced by checking the origin stored in `self.drag` on press.
- **Reusing the reader's inline `"as used here"` sense reordering and top-of-card conjugation line on SRS cards:** replaced (5 December 2026) because the example sentence is only one occurrence; the main dictionary now stays in JMdict dictionary order (`WordDisplay::Dictionary`), with counter reading, conjugation forms, and `"as used here"` placed below the example sentence.

## What remains open
- **Personal FSRS weight optimization:** all review events `(t, w, g, m)` are preserved in `/reviews.jsonl`, enabling future local FSRS parameter fitting once enough reviews accumulate.
- **Local timezone study-day rollover:** `study_day` currently uses a fixed `03:00 UTC` offset rather than the device's local timezone offset.
- **Log compaction / yearly sharding:** `/reviews.jsonl` is read and written as a single file (compact for tens of thousands of reviews, a few MB at most, but could be split by year later if needed).
