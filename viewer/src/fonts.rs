//! Curated SIL OFL Japanese fonts fetched on demand from a pinned `google/fonts` commit and cached locally.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::platform::{self, Inbox};
use crate::storage::{self, Key};

/// Pinned `google/fonts` commit SHA whose static SIL OFL `.ttf` paths are verified immutable.
pub const GOOGLE_FONTS_COMMIT: &str = "4662aa00aa3cbe69de11428b65ead922c2ab9683";

/// Sentinel id representing the built-in default font (Noto Sans JP on web, system font on desktop).
pub const BUILTIN_FONT_ID: &str = "default";
/// Default Japanese font for reader body text and flashcard example sentences.
pub const DEFAULT_TEXT_FONT_ID: &str = "biz-udpmincho";

/// `egui::FontFamily::Name` key for reader body text and flashcard example sentences.
pub const TEXT_FAMILY_KEY: &str = "jp-text";
/// `egui::FontFamily::Name` key for previewing the built-in Japanese font independently of `ui_font`.
pub const BUILTIN_FAMILY_KEY: &str = "jp-builtin";

const PREVIEW_ZIP: &[u8] = include_bytes!("font_previews.zip");

/// Human-readable label for [`BUILTIN_FONT_ID`].
pub fn builtin_font_name() -> &'static str {
    #[cfg(target_arch = "wasm32")]
    {
        "Default (Noto Sans JP)"
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        "Default (System)"
    }
}

/// One downloadable Japanese font in the curated catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub style: &'static str,
    pub repo_path: &'static str,
    pub approx_bytes: u32,
}

impl FontSpec {
    /// Pinned raw GitHub URL serving the `.ttf` file with permissive CORS headers.
    pub fn url(&self) -> String {
        format!("https://raw.githubusercontent.com/google/fonts/{GOOGLE_FONTS_COMMIT}/{}", self.repo_path)
    }
}

/// Curated set of 17 static SIL OFL Japanese fonts across book, handwritten, brush, and display styles.
pub const CATALOG: &[FontSpec] = &[
    FontSpec { id: "shippori-mincho", name: "Shippori Mincho", style: "Mincho", repo_path: "ofl/shipporimincho/ShipporiMincho-Regular.ttf", approx_bytes: 8_677_284 },
    FontSpec { id: "biz-udpgothic", name: "BIZ UDPGothic", style: "Gothic", repo_path: "ofl/bizudpgothic/BIZUDPGothic-Regular.ttf", approx_bytes: 4_669_688 },
    FontSpec { id: "biz-udpmincho", name: "BIZ UDPMincho", style: "Mincho", repo_path: "ofl/bizudpmincho/BIZUDPMincho-Regular.ttf", approx_bytes: 6_156_444 },
    FontSpec { id: "zen-maru-gothic", name: "Zen Maru Gothic", style: "Rounded", repo_path: "ofl/zenmarugothic/ZenMaruGothic-Regular.ttf", approx_bytes: 3_832_756 },
    FontSpec { id: "klee-one", name: "Klee One", style: "Textbook", repo_path: "ofl/kleeone/KleeOne-Regular.ttf", approx_bytes: 8_724_204 },
    FontSpec { id: "kiwi-maru", name: "Kiwi Maru", style: "Rounded", repo_path: "ofl/kiwimaru/KiwiMaru-Regular.ttf", approx_bytes: 5_065_572 },
    FontSpec { id: "kaisei-decol", name: "Kaisei Decol", style: "Decorative", repo_path: "ofl/kaiseidecol/KaiseiDecol-Regular.ttf", approx_bytes: 4_503_152 },
    FontSpec { id: "zen-kurenaido", name: "Zen Kurenaido", style: "Handwritten", repo_path: "ofl/zenkurenaido/ZenKurenaido-Regular.ttf", approx_bytes: 4_303_112 },
    FontSpec { id: "yomogi", name: "Yomogi", style: "Handwritten", repo_path: "ofl/yomogi/Yomogi-Regular.ttf", approx_bytes: 4_045_904 },
    FontSpec { id: "hachi-maru-pop", name: "Hachi Maru Pop", style: "Handwritten", repo_path: "ofl/hachimarupop/HachiMaruPop-Regular.ttf", approx_bytes: 4_385_624 },
    FontSpec { id: "yuji-syuku", name: "Yuji Syuku", style: "Brush", repo_path: "ofl/yujisyuku/YujiSyuku-Regular.ttf", approx_bytes: 8_430_348 },
    FontSpec { id: "yuji-boku", name: "Yuji Boku", style: "Brush", repo_path: "ofl/yujiboku/YujiBoku-Regular.ttf", approx_bytes: 8_525_588 },
    FontSpec { id: "yuji-mai", name: "Yuji Mai", style: "Brush", repo_path: "ofl/yujimai/YujiMai-Regular.ttf", approx_bytes: 8_496_292 },
    FontSpec { id: "new-tegomin", name: "New Tegomin", style: "Stencil", repo_path: "ofl/newtegomin/NewTegomin-Regular.ttf", approx_bytes: 7_450_688 },
    FontSpec { id: "dotgothic16", name: "DotGothic16", style: "Pixel", repo_path: "ofl/dotgothic16/DotGothic16-Regular.ttf", approx_bytes: 2_069_236 },
    FontSpec { id: "dela-gothic-one", name: "Dela Gothic One", style: "Display", repo_path: "ofl/delagothicone/DelaGothicOne-Regular.ttf", approx_bytes: 2_508_848 },
    FontSpec { id: "reggae-one", name: "Reggae One", style: "Display", repo_path: "ofl/reggaeone/ReggaeOne-Regular.ttf", approx_bytes: 2_153_256 },
];

/// Starter subset enabled by default when the user turns on flashcard font randomization.
pub const STARTER_RANDOM_POOL: &[&str] = &[
    "biz-udpmincho",
    "zen-kurenaido",
    "yuji-boku",
    "dotgothic16",
    "dela-gothic-one",
    "reggae-one",
];

/// Look up a catalog font by id.
pub fn find(id: &str) -> Option<&'static FontSpec> {
    CATALOG.iter().find(|spec| spec.id == id)
}

/// Index of a catalog font in [`CATALOG`] (matching its row in `font_previews.zip`).
pub fn catalog_index(id: &str) -> Option<usize> {
    CATALOG.iter().position(|spec| spec.id == id)
}

/// Display name for either [`BUILTIN_FONT_ID`] or a catalog font id.
pub fn display_name(id: &str) -> &'static str {
    if id == BUILTIN_FONT_ID {
        builtin_font_name()
    } else {
        find(id).map_or_else(|| builtin_font_name(), |spec| spec.name)
    }
}

/// Key used in `egui::FontDefinitions` for a downloaded catalog font.
pub fn family_key(id: &str) -> String {
    format!("jp-font:{id}")
}

/// Named `egui::FontFamily` for rendering text in a specific catalog font.
pub fn named_family(id: &str) -> egui::FontFamily {
    egui::FontFamily::Name(Arc::from(family_key(id)))
}

/// Named `egui::FontFamily` for reader text and flashcard example sentences.
pub fn text_family_name() -> egui::FontFamily {
    egui::FontFamily::Name(Arc::from(TEXT_FAMILY_KEY))
}

/// Named `egui::FontFamily` for previewing the built-in Japanese font.
pub fn builtin_family_name() -> egui::FontFamily {
    egui::FontFamily::Name(Arc::from(BUILTIN_FAMILY_KEY))
}

/// Quick header check so HTML error pages or truncated downloads are never registered as fonts.
pub fn is_valid_font_bytes(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    matches!(&bytes[..4], [0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true" | b"ttcf")
}

/// Decode the embedded `漢字` preview atlas zip into `(cell_w, cell_h, count, alpha_bytes)`.
pub fn decode_preview_atlas(zip_bytes: &[u8]) -> Result<(usize, usize, usize, Vec<u8>), String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes)).map_err(|e| e.to_string())?;
    let mut entry = archive.by_name("previews.bin").map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    if buf.len() < 16 || &buf[..4] != b"JPFP" {
        return Err("Invalid font preview header".into());
    }
    let version = u16::from_le_bytes([buf[4], buf[5]]);
    let cell_w = u16::from_le_bytes([buf[6], buf[7]]) as usize;
    let cell_h = u16::from_le_bytes([buf[8], buf[9]]) as usize;
    let count = u16::from_le_bytes([buf[10], buf[11]]) as usize;
    if version != 1 || count != CATALOG.len() || cell_w == 0 || cell_h == 0 {
        return Err(format!("Unexpected preview atlas metadata: v={version} {cell_w}x{cell_h} count={count}"));
    }
    let expected = 16 + cell_w * cell_h * count;
    if buf.len() != expected {
        return Err(format!("Preview atlas truncated: got {} bytes, expected {expected}", buf.len()));
    }
    Ok((cell_w, cell_h, count, buf[16..].to_vec()))
}

/// Pre-rendered 3x-retina alpha-mask atlas for instant `漢字` previews of all catalog fonts.
pub struct FontPreviewAtlas {
    texture: egui::TextureHandle,
    cell_w: usize,
    cell_h: usize,
    count: usize,
}

impl FontPreviewAtlas {
    fn load(ctx: &egui::Context) -> Result<Self, String> {
        let (cell_w, cell_h, count, alpha) = decode_preview_atlas(PREVIEW_ZIP)?;
        let mut rgba = Vec::with_capacity(alpha.len() * 4);
        for a in alpha {
            rgba.extend_from_slice(&[255, 255, 255, a]);
        }
        let image = egui::ColorImage::from_rgba_unmultiplied([cell_w, cell_h * count], &rgba);
        let texture = ctx.load_texture("jp-font-previews", image, egui::TextureOptions::LINEAR);
        Ok(Self { texture, cell_w, cell_h, count })
    }

    /// Paint row `index` centered inside `rect`, preserving aspect ratio and tinted with `tint`.
    pub fn paint_preview(&self, ui: &egui::Ui, index: usize, rect: egui::Rect, tint: egui::Color32) {
        if index >= self.count || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let aspect = self.cell_w as f32 / self.cell_h as f32;
        let (w, h) = if rect.width() / rect.height() > aspect {
            (rect.height() * aspect, rect.height())
        } else {
            (rect.width(), rect.width() / aspect)
        };
        let fitted = egui::Rect::from_center_size(rect.center(), egui::vec2(w, h));
        let total_h = (self.cell_h * self.count) as f32;
        let y0 = (index * self.cell_h) as f32 + 0.5;
        let y1 = ((index + 1) * self.cell_h) as f32 - 0.5;
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, y0 / total_h), egui::pos2(1.0, y1 / total_h));
        ui.painter().image(self.texture.id(), fitted, uv, tint);
    }
}

/// Persisted and synced user preferences for Japanese fonts and flashcard randomization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FontSettings {
    /// Default Japanese font for UI, word lists, dictionary/kanji popups, and flashcard front default/hold-peek.
    #[serde(alias = "default_font")]
    pub ui_font: String,
    /// Default Japanese font for book text in the reader and example sentences on flashcards.
    pub text_font: String,
    pub random_flashcard_font: bool,
    pub random_pool: BTreeSet<String>,
}

impl Default for FontSettings {
    fn default() -> Self {
        Self {
            ui_font: BUILTIN_FONT_ID.into(),
            text_font: DEFAULT_TEXT_FONT_ID.into(),
            random_flashcard_font: false,
            random_pool: STARTER_RANDOM_POOL.iter().map(|s| (*s).to_string()).collect(),
        }
    }
}

impl FontSettings {
    /// Drop unknown font ids (for forwards/backwards compatibility across versions).
    pub fn sanitized(&self) -> Self {
        let valid_or = |id: &str, fallback: &str| {
            if id == BUILTIN_FONT_ID || find(id).is_some() {
                id.to_string()
            } else {
                fallback.to_string()
            }
        };
        let random_pool = self.random_pool.iter().filter(|id| find(id).is_some()).cloned().collect();
        Self {
            ui_font: valid_or(&self.ui_font, BUILTIN_FONT_ID),
            text_font: valid_or(&self.text_font, DEFAULT_TEXT_FONT_ID),
            random_flashcard_font: self.random_flashcard_font,
            random_pool,
        }
    }

    /// Catalog font ids that should be loaded in memory right now.
    pub fn needed_ids(&self) -> BTreeSet<String> {
        let mut needed = BTreeSet::new();
        for id in [&self.ui_font, &self.text_font] {
            if id != BUILTIN_FONT_ID && find(id).is_some() {
                needed.insert(id.clone());
            }
        }
        if self.random_flashcard_font {
            for id in &self.random_pool {
                if find(id).is_some() {
                    needed.insert(id.clone());
                }
            }
        }
        needed
    }
}

/// One candidate font for the front of a flashcard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontFontOption {
    pub id: String,
    pub name: String,
    /// `None` uses `FontFamily::Proportional` (the active UI default font); `Some` uses the font's named family.
    pub family: Option<egui::FontFamily>,
}

/// Snapshot of font options passed from `ViewerApp` into [`crate::flashcards::Flashcards::ui`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlashcardFontConfig {
    pub default_name: String,
    pub random_pool: Vec<FrontFontOption>,
    pub text_family: egui::FontFamily,
}

impl Default for FlashcardFontConfig {
    fn default() -> Self {
        Self {
            default_name: String::new(),
            random_pool: Vec::new(),
            text_family: egui::FontFamily::Proportional,
        }
    }
}

/// Loading status of a downloadable font.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontLoadState {
    ReadingStorage,
    Downloading,
    Ready,
    Failed(String),
}

/// Coordinates startup base fonts, cached/downloaded catalog fonts, preview atlas, and `egui::FontDefinitions` updates.
#[derive(Default)]
pub struct FontManager {
    base_fonts: Vec<(String, Arc<egui::FontData>, bool)>,
    loaded: BTreeMap<String, Arc<egui::FontData>>,
    states: BTreeMap<String, FontLoadState>,
    applied_signature: Option<(String, String, Vec<String>, usize)>,
    previews: Option<FontPreviewAtlas>,
}

impl FontManager {
    /// Record a startup base font (`system-ui`, `japanese`, or `noto-sans-jp`).
    pub fn add_base_font(&mut self, name: String, bytes: Vec<u8>, primary: bool) {
        self.base_fonts.push((name, Arc::new(egui::FontData::from_owned(bytes)), primary));
    }

    /// Reconcile loaded fonts with `settings`, requesting cached reads for needed fonts and unloading unused ones.
    pub fn sync(&mut self, settings: &FontSettings, inbox: &Inbox, ctx: &egui::Context) {
        let needed = settings.needed_ids();

        let to_unload: Vec<String> = self.loaded.keys().filter(|id| !needed.contains(*id)).cloned().collect();
        for id in to_unload {
            self.loaded.remove(&id);
            if matches!(self.states.get(&id), Some(FontLoadState::Ready)) {
                self.states.remove(&id);
            }
        }

        for id in &needed {
            if !self.states.contains_key(id) {
                self.states.insert(id.clone(), FontLoadState::ReadingStorage);
                storage::read(inbox, ctx, Key::Font(id.clone()));
            }
        }

        self.apply_if_needed(settings, ctx);
    }

    /// Handle a cached font read from local storage (`OPFS` or data dir).
    pub fn on_stored(
        &mut self,
        id: String,
        bytes: Option<Vec<u8>>,
        settings: &FontSettings,
        inbox: &Inbox,
        ctx: &egui::Context,
    ) {
        let needed = settings.needed_ids();
        if let Some(bytes) = bytes.filter(|b| is_valid_font_bytes(b)) {
            if needed.contains(&id) {
                self.loaded.insert(id.clone(), Arc::new(egui::FontData::from_owned(bytes)));
                self.states.insert(id, FontLoadState::Ready);
            } else {
                self.states.remove(&id);
            }
        } else if needed.contains(&id) {
            if let Some(spec) = find(&id) {
                self.states.insert(id.clone(), FontLoadState::Downloading);
                platform::download_font(inbox, ctx, &id, &spec.url());
            } else {
                self.states.remove(&id);
            }
        } else {
            self.states.remove(&id);
        }
    }

    /// Handle a completed HTTP font download.
    pub fn on_downloaded(
        &mut self,
        id: String,
        result: Result<Vec<u8>, String>,
        settings: &FontSettings,
        inbox: &Inbox,
        ctx: &egui::Context,
    ) {
        match result {
            Ok(bytes) if is_valid_font_bytes(&bytes) => {
                storage::write(inbox, ctx, Key::Font(id.clone()), &bytes);
                if settings.needed_ids().contains(&id) {
                    self.loaded.insert(id.clone(), Arc::new(egui::FontData::from_owned(bytes)));
                    self.states.insert(id, FontLoadState::Ready);
                } else {
                    self.states.remove(&id);
                }
            }
            Ok(_) => {
                self.states.insert(id, FontLoadState::Failed("Invalid font file".into()));
            }
            Err(err) => {
                self.states.insert(id, FontLoadState::Failed(err));
            }
        }
    }

    /// Retry downloading a font after a failure.
    pub fn retry(&mut self, id: &str, inbox: &Inbox, ctx: &egui::Context) {
        if let Some(spec) = find(id) {
            self.states.insert(id.to_string(), FontLoadState::Downloading);
            platform::download_font(inbox, ctx, id, &spec.url());
        }
    }

    /// Delete locally cached `.ttf` files for catalog fonts not currently needed.
    pub fn clear_unused_cache(&self, settings: &FontSettings, inbox: &Inbox, ctx: &egui::Context) {
        let needed = settings.needed_ids();
        for spec in CATALOG {
            if !needed.contains(spec.id) {
                storage::remove_font(inbox, ctx, spec.id);
            }
        }
    }

    /// Current loading state for `id`, if active.
    pub fn state_of(&self, id: &str) -> Option<&FontLoadState> {
        self.states.get(id)
    }

    /// Whether `id` is currently loaded in `egui`.
    pub fn is_ready(&self, id: &str) -> bool {
        self.loaded.contains_key(id)
    }

    /// Font family for reader text and flashcard example sentences (safe before `set_fonts` has run).
    pub fn text_family(&self) -> egui::FontFamily {
        if self.applied_signature.is_some() {
            text_family_name()
        } else {
            egui::FontFamily::Proportional
        }
    }

    /// Font family for previewing the built-in Japanese font (safe before `set_fonts` has run).
    pub fn builtin_family(&self) -> egui::FontFamily {
        if self.applied_signature.is_some() {
            builtin_family_name()
        } else {
            egui::FontFamily::Proportional
        }
    }

    fn ensure_previews(&mut self, ctx: &egui::Context) {
        if self.previews.is_none() {
            if let Ok(atlas) = FontPreviewAtlas::load(ctx) {
                self.previews = Some(atlas);
            }
        }
    }

    /// Paint a `漢字` specimen preview for `id` (`BUILTIN_FONT_ID` or catalog font) inside `rect`.
    pub fn paint_font_preview(&mut self, ui: &egui::Ui, id: &str, rect: egui::Rect, tint: egui::Color32) {
        if id == BUILTIN_FONT_ID {
            let size = (rect.height() * 0.85).clamp(11.0, 16.0);
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "漢字",
                egui::FontId::new(size, self.builtin_family()),
                tint,
            );
            return;
        }
        if let Some(idx) = catalog_index(id) {
            self.ensure_previews(ui.ctx());
            if let Some(atlas) = &self.previews {
                atlas.paint_preview(ui, idx, rect, tint);
            }
        }
    }

    fn build_family_order(
        &self,
        base_defaults: Vec<String>,
        primary_custom_key: Option<&str>,
        secondary_custom_key: Option<&str>,
    ) -> Vec<String> {
        if let Some(custom_key) = primary_custom_key {
            let (emoji_defaults, latin_defaults): (Vec<String>, Vec<String>) = base_defaults
                .into_iter()
                .partition(|name| name.to_ascii_lowercase().contains("emoji"));

            let mut order = Vec::new();
            // 1. Non-CJK primary base fonts (e.g. macOS system-ui) keep UI chrome crisp.
            for (name, _, primary) in &self.base_fonts {
                if *primary && name != "noto-sans-jp" {
                    order.push(name.clone());
                }
            }
            // 2. Built-in egui Latin defaults keep English definitions and numbers uniform.
            order.extend(latin_defaults);
            // 3. Chosen custom Japanese font draws Japanese text.
            order.push(custom_key.to_string());
            // 4. Optional secondary custom Japanese font (e.g. UI font when text font misses a glyph).
            if let Some(sec) = secondary_custom_key {
                if sec != custom_key {
                    order.push(sec.to_string());
                }
            }
            // 5. Built-in Japanese fallback fonts catch rare kanji missing from custom fonts.
            for (name, _, primary) in &self.base_fonts {
                if !*primary || name == "noto-sans-jp" {
                    order.push(name.clone());
                }
            }
            // 6. Emoji fallbacks last.
            order.extend(emoji_defaults);
            order
        } else {
            let mut order = base_defaults;
            for (name, _, primary) in &self.base_fonts {
                if *primary {
                    order.insert(0, name.clone());
                } else {
                    order.push(name.clone());
                }
            }
            order
        }
    }

    /// Construct the full `egui::FontDefinitions` for the current `base_fonts`, `loaded` fonts, and `settings`.
    pub fn build_font_definitions(&self, settings: &FontSettings) -> egui::FontDefinitions {
        let mut defs = egui::FontDefinitions::default();
        let default_prop = defs.families.get(&egui::FontFamily::Proportional).cloned().unwrap_or_default();

        for (name, data, _) in &self.base_fonts {
            defs.font_data.insert(name.clone(), data.clone());
        }
        for (id, data) in &self.loaded {
            defs.font_data.insert(family_key(id), data.clone());
        }

        let active_ui_key = (settings.ui_font != BUILTIN_FONT_ID && self.loaded.contains_key(&settings.ui_font))
            .then(|| family_key(&settings.ui_font));
        let active_text_key = (settings.text_font != BUILTIN_FONT_ID && self.loaded.contains_key(&settings.text_font))
            .then(|| family_key(&settings.text_font));

        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            let base_defaults = defs.families.get(&family).cloned().unwrap_or_default();
            let order = self.build_family_order(base_defaults, active_ui_key.as_deref(), None);
            defs.families.insert(family, order);
        }

        let text_order = self.build_family_order(
            default_prop.clone(),
            active_text_key.as_deref(),
            active_ui_key.as_deref(),
        );
        defs.families.insert(text_family_name(), text_order);

        let builtin_order = self.build_family_order(default_prop.clone(), None, None);
        defs.families.insert(builtin_family_name(), builtin_order);

        for id in self.loaded.keys() {
            let key = family_key(id);
            let mut order = vec![key.clone()];
            if let Some(ref ui_key) = active_ui_key {
                if ui_key != &key {
                    order.push(ui_key.clone());
                }
            }
            for (name, _, primary) in &self.base_fonts {
                if !*primary || name == "noto-sans-jp" {
                    order.push(name.clone());
                }
            }
            order.extend(default_prop.iter().cloned());
            defs.families.insert(egui::FontFamily::Name(Arc::from(key)), order);
        }

        defs
    }

    /// Re-apply `FontDefinitions` to `ctx` only when the active UI/text fonts or loaded font set changed.
    pub fn apply_if_needed(&mut self, settings: &FontSettings, ctx: &egui::Context) {
        let effective_ui = if settings.ui_font != BUILTIN_FONT_ID && self.loaded.contains_key(&settings.ui_font) {
            settings.ui_font.clone()
        } else {
            BUILTIN_FONT_ID.into()
        };
        let effective_text = if settings.text_font != BUILTIN_FONT_ID && self.loaded.contains_key(&settings.text_font) {
            settings.text_font.clone()
        } else {
            BUILTIN_FONT_ID.into()
        };
        let loaded_keys: Vec<String> = self.loaded.keys().cloned().collect();
        let sig = (effective_ui, effective_text, loaded_keys, self.base_fonts.len());
        if self.applied_signature.as_ref() != Some(&sig) {
            ctx.set_fonts(self.build_font_definitions(settings));
            ctx.request_repaint();
            self.applied_signature = Some(sig);
        }
    }

    /// Build the ready flashcard font configuration from `settings` and loaded fonts.
    pub fn flashcard_config(&self, settings: &FontSettings) -> FlashcardFontConfig {
        let effective_ui_id = if settings.ui_font != BUILTIN_FONT_ID && self.loaded.contains_key(&settings.ui_font) {
            settings.ui_font.as_str()
        } else {
            BUILTIN_FONT_ID
        };
        let default_name = display_name(effective_ui_id).to_string();
        let text_family = self.text_family();
        if !settings.random_flashcard_font {
            return FlashcardFontConfig { default_name, random_pool: Vec::new(), text_family };
        }

        let mut random_pool = Vec::new();
        random_pool.push(FrontFontOption {
            id: effective_ui_id.to_string(),
            name: default_name.clone(),
            family: None,
        });
        for spec in CATALOG {
            if settings.random_pool.contains(spec.id) && spec.id != effective_ui_id && self.loaded.contains_key(spec.id) {
                random_pool.push(FrontFontOption {
                    id: spec.id.to_string(),
                    name: spec.name.to_string(),
                    family: Some(named_family(spec.id)),
                });
            }
        }
        FlashcardFontConfig { default_name, random_pool, text_family }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn dummy_font_bytes(tag: [u8; 4]) -> Vec<u8> {
        let mut bytes = vec![0u8; 32];
        bytes[..4].copy_from_slice(&tag);
        bytes
    }

    #[test]
    fn catalog_entries_and_starter_pool_are_valid_and_pinned() {
        let mut ids = HashSet::new();
        for spec in CATALOG {
            assert!(ids.insert(spec.id), "duplicate font id {}", spec.id);
            assert_ne!(spec.id, BUILTIN_FONT_ID);
            let url = spec.url();
            assert!(url.starts_with(&format!("https://raw.githubusercontent.com/google/fonts/{GOOGLE_FONTS_COMMIT}/ofl/")));
            assert!(url.ends_with(".ttf"));
        }
        for &id in STARTER_RANDOM_POOL {
            assert!(find(id).is_some(), "starter pool font {id} missing from catalog");
        }
    }

    #[test]
    fn embedded_preview_atlas_decodes_with_ink_in_every_row() {
        let (w, h, count, alpha) = decode_preview_atlas(PREVIEW_ZIP).unwrap();
        assert_eq!((w, h, count), (96, 48, CATALOG.len()));
        assert_eq!(alpha.len(), w * h * count);
        for (i, spec) in CATALOG.iter().enumerate() {
            let row = &alpha[i * w * h..(i + 1) * w * h];
            let max_alpha = *row.iter().max().unwrap_or(&0);
            assert!(max_alpha > 128, "preview row {i} ({}) has no rendered ink", spec.id);
        }
    }

    #[test]
    fn font_settings_default_serde_alias_and_sanitize() {
        let def = FontSettings::default();
        assert_eq!(def.ui_font, BUILTIN_FONT_ID);
        assert_eq!(def.text_font, DEFAULT_TEXT_FONT_ID);
        assert!(!def.random_flashcard_font);
        assert_eq!(def.random_pool.len(), STARTER_RANDOM_POOL.len());
        assert_eq!(def.needed_ids(), [DEFAULT_TEXT_FONT_ID.to_string()].into_iter().collect());

        let json = serde_json::to_string(&def).unwrap();
        let back: FontSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, def);

        // Legacy `default_font` field migrates into `ui_font`
        let legacy: FontSettings = serde_json::from_str(r#"{"default_font":"shippori-mincho"}"#).unwrap();
        assert_eq!(legacy.ui_font, "shippori-mincho");
        assert_eq!(legacy.text_font, DEFAULT_TEXT_FONT_ID);

        let dirty = FontSettings {
            ui_font: "unknown-font".into(),
            text_font: "shippori-mincho".into(),
            random_flashcard_font: true,
            random_pool: ["yuji-boku", "bogus-font"].into_iter().map(String::from).collect(),
        };
        let clean = dirty.sanitized();
        assert_eq!(clean.ui_font, BUILTIN_FONT_ID);
        assert_eq!(clean.text_font, "shippori-mincho");
        assert!(clean.random_flashcard_font);
        assert_eq!(clean.random_pool, ["yuji-boku".to_string()].into_iter().collect());
        assert_eq!(
            clean.needed_ids(),
            ["shippori-mincho".to_string(), "yuji-boku".to_string()].into_iter().collect()
        );
    }

    #[test]
    fn valid_font_bytes_checks_sfnt_headers() {
        assert!(is_valid_font_bytes(&dummy_font_bytes([0x00, 0x01, 0x00, 0x00])));
        assert!(is_valid_font_bytes(&dummy_font_bytes(*b"OTTO")));
        assert!(is_valid_font_bytes(&dummy_font_bytes(*b"true")));
        assert!(is_valid_font_bytes(&dummy_font_bytes(*b"ttcf")));
        assert!(!is_valid_font_bytes(b"404: Not Found"));
        assert!(!is_valid_font_bytes(b"<!DOCTYPE html>"));
        assert!(!is_valid_font_bytes(&[0, 1, 0]));
    }

    #[test]
    fn font_definitions_separate_ui_text_and_builtin_families() {
        let mut mgr = FontManager::default();
        mgr.add_base_font("system-ui".into(), dummy_font_bytes([0, 1, 0, 0]), true);
        mgr.add_base_font("japanese".into(), dummy_font_bytes([0, 1, 0, 0]), false);
        mgr.loaded.insert("klee-one".into(), Arc::new(egui::FontData::from_owned(dummy_font_bytes([0, 1, 0, 0]))));
        mgr.loaded.insert("shippori-mincho".into(), Arc::new(egui::FontData::from_owned(dummy_font_bytes([0, 1, 0, 0]))));
        mgr.loaded.insert("yuji-boku".into(), Arc::new(egui::FontData::from_owned(dummy_font_bytes([0, 1, 0, 0]))));

        // 1. Custom UI font + Default Text font: text stays built-in, UI uses klee-one
        let ui_custom = FontSettings {
            ui_font: "klee-one".into(),
            text_font: BUILTIN_FONT_ID.into(),
            random_flashcard_font: true,
            random_pool: ["yuji-boku".into()].into_iter().collect(),
        };
        let defs = mgr.build_font_definitions(&ui_custom);
        let prop = &defs.families[&egui::FontFamily::Proportional];
        let sys_pos = prop.iter().position(|n| n == "system-ui").unwrap();
        let klee_pos = prop.iter().position(|n| n == &family_key("klee-one")).unwrap();
        let jp_pos = prop.iter().position(|n| n == "japanese").unwrap();
        assert!(sys_pos < klee_pos && klee_pos < jp_pos, "unexpected UI order: {prop:?}");

        let text_fam = &defs.families[&text_family_name()];
        assert!(!text_fam.contains(&family_key("klee-one")), "default text must not use custom UI font: {text_fam:?}");
        assert!(text_fam.contains(&"japanese".to_string()));

        let builtin_fam = &defs.families[&builtin_family_name()];
        assert!(!builtin_fam.contains(&family_key("klee-one")));

        // 2. Default UI font + Custom Text font: UI stays built-in, text uses shippori-mincho
        let text_custom = FontSettings {
            ui_font: BUILTIN_FONT_ID.into(),
            text_font: "shippori-mincho".into(),
            random_flashcard_font: false,
            random_pool: BTreeSet::new(),
        };
        let defs = mgr.build_font_definitions(&text_custom);
        let prop = &defs.families[&egui::FontFamily::Proportional];
        assert!(!prop.contains(&family_key("shippori-mincho")));
        let text_fam = &defs.families[&text_family_name()];
        let ship_pos = text_fam.iter().position(|n| n == &family_key("shippori-mincho")).unwrap();
        let jp_pos = text_fam.iter().position(|n| n == "japanese").unwrap();
        assert!(ship_pos < jp_pos, "custom text font must precede fallback japanese: {text_fam:?}");

        // 3. Both custom: each uses its own font independently
        let both_custom = FontSettings {
            ui_font: "klee-one".into(),
            text_font: "shippori-mincho".into(),
            random_flashcard_font: true,
            random_pool: ["yuji-boku".into()].into_iter().collect(),
        };
        let defs = mgr.build_font_definitions(&both_custom);
        let prop = &defs.families[&egui::FontFamily::Proportional];
        assert!(prop.contains(&family_key("klee-one")));
        assert!(!prop.contains(&family_key("shippori-mincho")));
        let text_fam = &defs.families[&text_family_name()];
        let ship_pos = text_fam.iter().position(|n| n == &family_key("shippori-mincho")).unwrap();
        let klee_pos = text_fam.iter().position(|n| n == &family_key("klee-one")).unwrap();
        assert!(ship_pos < klee_pos, "text font must come before UI secondary fallback: {text_fam:?}");

        let named = &defs.families[&named_family("yuji-boku")];
        assert_eq!(named[0], family_key("yuji-boku"));
        assert_eq!(named[1], family_key("klee-one"));
        assert!(named.contains(&"japanese".to_string()));
    }

    #[test]
    fn flashcard_config_always_includes_ui_default_and_skips_unloaded() {
        let mut mgr = FontManager::default();
        mgr.loaded.insert("yuji-boku".into(), Arc::new(egui::FontData::from_owned(dummy_font_bytes([0, 1, 0, 0]))));
        mgr.loaded.insert("shippori-mincho".into(), Arc::new(egui::FontData::from_owned(dummy_font_bytes([0, 1, 0, 0]))));

        let disabled = FontSettings {
            ui_font: "shippori-mincho".into(),
            text_font: BUILTIN_FONT_ID.into(),
            random_flashcard_font: false,
            random_pool: ["yuji-boku".into()].into_iter().collect(),
        };
        let cfg = mgr.flashcard_config(&disabled);
        assert_eq!(cfg.default_name, "Shippori Mincho");
        assert!(cfg.random_pool.is_empty());

        let enabled = FontSettings {
            ui_font: "shippori-mincho".into(),
            text_font: BUILTIN_FONT_ID.into(),
            random_flashcard_font: true,
            random_pool: ["shippori-mincho", "yuji-boku", "dotgothic16"].into_iter().map(String::from).collect(),
        };
        let cfg = mgr.flashcard_config(&enabled);
        let ids: Vec<&str> = cfg.random_pool.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, ["shippori-mincho", "yuji-boku"]);
        assert!(cfg.random_pool[0].family.is_none());
        assert_eq!(cfg.random_pool[1].family, Some(named_family("yuji-boku")));
    }
}
