# Japanese fonts and flashcard font randomization: decisions and self-hosting plan

The viewer supports selecting two independent default Japanese fonts (**UI font** for menus, word lists, dictionary/kanji popups, and flashcard peeks; **Text font** for reader chapters and flashcard example sentences), instant `漢字` specimen previews for every catalog font before downloading, and randomizing the front of SRS flashcards across a curated pool of Japanese typefaces (inspired by [Jitai](https://github.com/marciska/Jitai)).

## Decisions

### 1. Curated SIL OFL catalog fetched on demand from a pinned commit
- **Pinned upstream commit:** `viewer/src/fonts.rs` pins `GOOGLE_FONTS_COMMIT = "4662aa00aa3cbe69de11428b65ead922c2ab9683"` in `google/fonts` and fetches individual static `-Regular.ttf` files directly from `https://raw.githubusercontent.com/google/fonts/<commit>/ofl/...`.
- **17 verified Japanese typefaces** across book, textbook, handwritten, brush, stencil, pixel, and display styles:
  - Mincho / Gothic / Textbook / Rounded: *Shippori Mincho*, *BIZ UDPGothic*, *BIZ UDPMincho*, *Zen Maru Gothic*, *Klee One*, *Kiwi Maru*
  - Handwritten / Brush / Decorative / Display: *Kaisei Decol*, *Zen Kurenaido*, *Yomogi*, *Hachi Maru Pop*, *Yuji Syuku*, *Yuji Boku*, *Yuji Mai*, *New Tegomin*, *DotGothic16*, *Dela Gothic One*, *Reggae One*
  - *Starter random pool* (6 contrasting styles enabled when first turning on randomization): `biz-udpmincho`, `zen-kurenaido`, `yuji-boku`, `dotgothic16`, `dela-gothic-one`, `reggae-one`.
- **Local offline caching:** Downloaded `.ttf` bytes are validated against SFNT/TrueType/OpenType headers (`is_valid_font_bytes`) and stored under `fonts/<id>.ttf` (`Key::Font` in `viewer/src/storage.rs` — OPFS on the web, `dirs::data_dir()/jpfe-viewer/fonts/` on desktop), so each font is fetched over HTTP at most once and continues working offline.

### 2. Why static `.ttf` files from `raw.githubusercontent.com` (not CSS `@font-face` or jsDelivr)
- **`egui` renders glyphs itself (`ab_glyph`):** Unlike browser DOM userscripts (such as Jitai), `jpfe-viewer` renders onto a WebGL/glow canvas and cannot use CSS `@font-face` or subsetted `.woff2` stylesheets; it requires raw `.ttf`/`.otf` bytes passed to `egui::FontData`.
- **Why not jsDelivr `/gh/google/fonts`:** jsDelivr enforces a 50 MB repository/package size cap that rejects the large `google/fonts` repository. `raw.githubusercontent.com` serves individual pinned `.ttf` files directly with `Access-Control-Allow-Origin: *` and zero extra CDN or hosting cost.
- **Why static `-Regular.ttf` files:** Static regular weights avoid variable-font axis (`[wght].ttf`) inconsistencies in `ab_glyph` and keep individual downloads between ~2.1 MB and ~8.7 MB.

### 3. Separate UI and Text default fonts & fallback ordering
- **`ui_font` vs. `text_font`:** `FontSettings` stores two independent defaults:
  - **`ui_font`** (defaults to `default` — Noto Sans JP on web / system font on desktop, with `#[serde(alias = "default_font")]` for backwards compatibility): drives `egui::FontFamily::Proportional` and `Monospace` (menus, word lists, dictionary/kanji popups, and the flashcard front default/hold-peek).
  - **`text_font`** (defaults to `biz-udpmincho`, *BIZ UDPMincho*, chosen over *Shippori Mincho* for easier on-screen legibility and falling back gracefully to the built-in font until cached): drives `egui::FontFamily::Name("jp-text")`, used for chapter body/title rendering in `Reader` (`viewer/src/reader.rs`) and example sentences on `Flashcards` (`viewer/src/flashcards.rs`).
- When a custom Japanese font is active in either chain, `FontManager::build_font_definitions` places:
  1. Non-CJK primary UI fonts (such as macOS `system-ui`) and `egui`'s built-in Latin defaults first, keeping menus, numbers, and English definitions clean even if a brush/display Japanese font is chosen.
  2. The selected custom Japanese font (`jp-font:<id>`).
  3. For `jp-text`, the active `ui_font` (if custom) as a secondary fallback, followed by the built-in Japanese fallback (`noto-sans-jp` on web, `japanese` system CJK font on desktop) so rare kanji missing from stylized fonts still render.
  4. Emoji fallbacks last.
- A dedicated `FontFamily::Name("jp-builtin")` preserves the genuine built-in Japanese font so `"Default (Noto Sans JP)"` / `"Default (System)"` always renders its `漢字` preview accurately even when `ui_font` is customized.
- Each loaded pool font also gets its own `FontFamily::Name("jp-font:<id>")` chain falling back to `ui_font` and the built-in Japanese font.

### 4. Instant `漢字` specimen previews without downloading full fonts
- `scripts/generate-font-previews.py` pre-renders `"漢字"` for all 17 catalog fonts onto a 3x-retina (`96 × 48` px per cell) 8-bit alpha-mask sprite sheet stored in `viewer/src/font_previews.zip` (~14 KB compressed) and embedded via `include_bytes!`.
- `FontPreviewAtlas` (`viewer/src/fonts.rs`) decodes the zip once using the existing `zip` crate, uploads a single `LINEAR` RGBA texture tinted white, and renders any font's `漢字` specimen in light or dark mode inside both the **UI font** / **Text font** dropdown pickers and the **Flashcard font pool** checklist — without downloading multi-MB `.ttf` files or redistributing modified OFL font binaries.

### 5. Random flashcard front font & press-and-hold peek
- When `random_flashcard_font` is enabled in Settings, `Flashcards` (`viewer/src/flashcards.rs`) picks a font uniformly per card from the active pool — **always including the active UI default font** alongside any ready pool fonts.
- **Press-and-hold peek & font info popover:** Holding the pointer down on the front of a card for `HOLD_PEEK_SECS = 0.18` s (without locking into a horizontal swipe) temporarily renders the front word in the UI default font (`FontFamily::Proportional`) without shifting the word or displaying the font name. Releasing after a hold returns to the rolled random font **without** flipping the card; quick taps (`< 0.18` s) and `Space`/`Enter` still flip normally. A subtle grey `Aa` button at the top left of the card (symmetric with the top-right delete icon) opens a small popover showing the current font's name and a **Disable font** button (when a non-default font is active); clicking outside the popover or pressing `Escape` closes it.

### 6. Persistence, sync, and memory hygiene
- `FontSettings` (`ui_font`, `text_font`, `random_flashcard_font`, `random_pool`) is stored in `SavedState::fonts` (`viewer/src/state.rs`) and synced across devices via `SettingsRecord::fonts` (`viewer/src/sync/mod.rs`) without bumping `FORMAT = 1` (`#[serde(default)]`).
- Unchecked fonts (not selected as `ui_font`, `text_font`, or in the active random pool) are unloaded from `egui::FontDefinitions` immediately (keeping WebAssembly memory low, especially on Safari) while their cached `.ttf` files remain on disk/OPFS unless the user clicks **Clear unused font cache**.

---

## Future strategy: Self-hosting compressed fonts on GitHub Pages

We started with on-demand fetches from the pinned `google/fonts` commit to keep the GitHub Pages artifact lean (+0 MB) and avoid redistributing font binaries and licenses right away. If long-term self-containment, guaranteed origin availability behind strict firewalls, or ~30–40% smaller mobile downloads become priorities, the codebase is structured to migrate cleanly to GitHub Pages self-hosting:

1. **Pin font sources in `fonts.lock`:** Mirror `jmdict.lock` at the repo root with the `google/fonts` commit SHA and curated font paths.
2. **Download, compress, and bundle SIL OFL 1.1 licenses in `viewer/build-web-assets.sh`:**
   - Fetch each catalog `.ttf` and `OFL.txt` from the commit in `fonts.lock`.
   - Compress each font with `zstd -19` to `viewer/assets/fonts/<id>.ttf.zst` (~35–50 MB total across all 17 fonts, keeping `viewer/dist` ~90–105 MB — well under GitHub Pages' 1 GB limit).
   - Concatenate per-font copyright notices and SIL OFL 1.1 text into `viewer/assets/fonts/LICENSES.txt` (matching `JMDICT-LICENSE.txt` and `UNIDIC-LICENSE.txt`).
3. **Keep `viewer/assets/fonts/` out of `sw.js` precaching:** Do not add `assets/fonts/` to `PRECACHE_URLS` in `viewer/build-sw.py` so initial PWA installation and updates stay fast and fonts download only when selected/enabled.
4. **Update `.github/workflows/pages.yml`:** Include `fonts.lock` in the `viewer/assets` cache key so GitHub Actions caches the compressed fonts across builds.
5. **Web vs. desktop fetch:** On WASM, fetch `assets/fonts/<id>.ttf.zst` from the same origin and decompress with the existing `ruzstd` decoder before caching the raw `.ttf` in OPFS (`Key::Font`); desktop builds can continue fetching directly from the pinned `google/fonts` commit (or from the published Pages URLs).
