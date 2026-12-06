//! A macOS-like look: system colors, light and dark appearances, rounded controls and hairline borders.

use egui::{Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, Theme, ThemePreference, Visuals};
use serde::{Deserialize, Serialize};

/// Appearance mode chosen by the user (`Auto` follows the OS/browser preference).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Auto,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn preference(self) -> ThemePreference {
        match self {
            Self::Auto => ThemePreference::System,
            Self::Light => ThemePreference::Light,
            Self::Dark => ThemePreference::Dark,
        }
    }
}

pub const HUE_SHIFTS: [u16; 12] = [0, 30, 60, 90, 120, 150, 180, 210, 240, 270, 300, 330];

/// Customizable HSL dictionary color parameters: a single global hue, shared saturation,
/// light/dark lightness levels, and 30-degree relative hue shifts per semantic role.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorSettings {
    pub hue: u16,
    pub saturation: u8,
    pub light_lightness: u8,
    pub dark_lightness: u8,
    pub grammar_shift: u16,
    pub accent_shift: u16,
    pub reading_shift: u16,
    pub pitch_shift: u16,
    pub onyomi_shift: u16,
    pub marker_shift: u16,
}

impl Default for ColorSettings {
    fn default() -> Self {
        Self {
            hue: 240,
            saturation: 80,
            light_lightness: 42,
            dark_lightness: 68,
            grammar_shift: 330,
            accent_shift: 0,
            reading_shift: 30,
            pitch_shift: 60,
            onyomi_shift: 90,
            marker_shift: 120,
        }
    }
}

fn snap_shift(shift: u16) -> u16 {
    let wrapped = shift % 360;
    ((wrapped + 15) / 30 * 30) % 360
}

impl ColorSettings {
    pub fn clamped(self) -> Self {
        Self {
            hue: snap_shift(self.hue),
            saturation: self.saturation.min(100),
            light_lightness: self.light_lightness.clamp(10, 75),
            dark_lightness: self.dark_lightness.clamp(35, 92),
            grammar_shift: snap_shift(self.grammar_shift),
            accent_shift: snap_shift(self.accent_shift),
            reading_shift: snap_shift(self.reading_shift),
            pitch_shift: snap_shift(self.pitch_shift),
            onyomi_shift: snap_shift(self.onyomi_shift),
            marker_shift: snap_shift(self.marker_shift),
        }
    }

    pub fn effective_hue(self, shift: u16) -> u16 {
        (self.hue % 360 + shift % 360) % 360
    }

    pub fn color(self, shift: u16, dark: bool) -> Color32 {
        let clamped = self.clamped();
        let lightness = if dark { clamped.dark_lightness } else { clamped.light_lightness };
        hsl_to_color32(clamped.effective_hue(shift), clamped.saturation, lightness)
    }
}

pub fn hsl_to_color32(h: u16, s: u8, l: u8) -> Color32 {
    let hue = f64::from(h % 360) / 360.0;
    let sat = f64::from(s.min(100)) / 100.0;
    let lig = f64::from(l.min(100)) / 100.0;
    if sat == 0.0 {
        let v = (lig * 255.0).round() as u8;
        return Color32::from_rgb(v, v, v);
    }
    let q = if lig < 0.5 { lig * (1.0 + sat) } else { lig + sat - lig * sat };
    let p = 2.0 * lig - q;
    let hue2rgb = |mut t: f64| -> f64 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            return p + (q - p) * 6.0 * t;
        }
        if t < 1.0 / 2.0 {
            return q;
        }
        if t < 2.0 / 3.0 {
            return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
        }
        p
    };
    let r = (hue2rgb(hue + 1.0 / 3.0) * 255.0).round() as u8;
    let g = (hue2rgb(hue) * 255.0).round() as u8;
    let b = (hue2rgb(hue - 1.0 / 3.0) * 255.0).round() as u8;
    Color32::from_rgb(r, g, b)
}

pub fn relative_luminance(c: Color32) -> f32 {
    let channel = |v: u8| -> f32 {
        let s = f32::from(v) / 255.0;
        if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
}

pub fn contrast_text(bg: Color32) -> Color32 {
    if relative_luminance(bg) > 0.34 { Color32::from_rgb(0x1D, 0x1D, 0x1F) } else { Color32::WHITE }
}

pub fn hex_string(c: Color32) -> String {
    format!("#{:02X}{:02X}{:02X}", c.r(), c.g(), c.b())
}

/// Colors that egui's `Visuals` have no slot for.
#[derive(Clone, Copy)]
pub struct Palette {
    pub sidebar: Color32,
    pub content: Color32,
    pub card: Color32,
    pub separator: Color32,
    pub secondary_text: Color32,
    pub accent: Color32,
    pub orange: Color32,
    pub blue: Color32,
    pub teal: Color32,
    pub purple: Color32,
    pub green: Color32,
    /// Text and accent colors of the dictionary windows, kanji popup, and flashcard highlights
    pub reading: Color32,
    pub pitch: Color32,
    pub grammar: Color32,
    pub onyomi: Color32,
    pub marker: Color32,
    pub link: Color32,
    /// Fills under the reader's words when it highlights them
    pub words: WordFills,
}

/// Fills under the reader's words, by part of the word (see `reader::Part`): opaque tints of the reader's
/// background, pale in light mode and dark in dark mode, so the text on them reads as well as on the background.
#[derive(Clone, Copy)]
pub struct WordFills {
    pub noun: Color32,
    /// A darker tint of the noun's color, for names of people and places
    pub proper_noun: Color32,
    pub verb: Color32,
    /// い- and な-adjectives
    pub adjective: Color32,
    pub adverb: Color32,
    /// A counter, with the number it counts (５冊, 三人)
    pub counter: Color32,
    pub pronoun: Color32,
    /// Interjections, conjunctions, adnominals (この), expressions
    pub other: Color32,
    /// The prefix written before a word (お, ご, 第, 大)
    pub prefix: Color32,
    /// Conjugation endings and auxiliaries after a word (られる, た, て, ない)
    pub ending: Color32,
    /// Suffixes that make another word of the word (さ, ら, たち, っぽい), and suffixes standing alone (家)
    pub suffix: Color32,
    /// Particles and other grammar: quiet, so words stand out
    pub grammar: Color32,
    /// Numbers and fragments
    pub faint: Color32,
}

const LIGHT: Palette = Palette {
    sidebar: Color32::from_rgb(0xF0, 0xF0, 0xF3),
    content: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    separator: Color32::from_rgb(0xDC, 0xDC, 0xE0),
    secondary_text: Color32::from_rgb(0x6E, 0x6E, 0x73),
    accent: Color32::from_rgb(0x00, 0x7A, 0xFF),
    orange: Color32::from_rgb(0xFF, 0x95, 0x00),
    blue: Color32::from_rgb(0x00, 0x7A, 0xFF),
    teal: Color32::from_rgb(0x30, 0xB0, 0xC7),
    purple: Color32::from_rgb(0xAF, 0x52, 0xDE),
    green: Color32::from_rgb(0x34, 0xC7, 0x59),
    reading: Color32::from_rgb(0x6B, 0x15, 0xC1),
    pitch: Color32::from_rgb(0xC1, 0x15, 0xC1),
    grammar: Color32::from_rgb(0x15, 0x6B, 0xC1),
    onyomi: Color32::from_rgb(0xC1, 0x15, 0x6B),
    marker: Color32::from_rgb(0xC1, 0x15, 0x15),
    link: Color32::from_rgb(0x15, 0x15, 0xC1),
    words: WordFills {
        noun: Color32::from_rgb(0xDC, 0xE8, 0xFA),
        proper_noun: Color32::from_rgb(0xBF, 0xD5, 0xF7),
        verb: Color32::from_rgb(0xF9, 0xDA, 0xDA),
        adjective: Color32::from_rgb(0xD9, 0xF0, 0xD6),
        adverb: Color32::from_rgb(0xEA, 0xDC, 0xF8),
        counter: Color32::from_rgb(0xD0, 0xEE, 0xF0),
        pronoun: Color32::from_rgb(0xE8, 0xEE, 0xC4),
        other: Color32::from_rgb(0xEC, 0xE6, 0xDE),
        prefix: Color32::from_rgb(0xFB, 0xE0, 0xC4),
        ending: Color32::from_rgb(0xFA, 0xEF, 0xB4),
        suffix: Color32::from_rgb(0xF6, 0xDA, 0xEC),
        grammar: Color32::from_rgb(0xF1, 0xF1, 0xF3),
        faint: Color32::from_rgb(0xE2, 0xE2, 0xE6),
    },
};

const DARK: Palette = Palette {
    sidebar: Color32::from_rgb(0x26, 0x26, 0x28),
    content: Color32::from_rgb(0x1E, 0x1E, 0x1E),
    card: Color32::from_rgb(0x2A, 0x2A, 0x2C),
    separator: Color32::from_rgb(0x3A, 0x3A, 0x3C),
    secondary_text: Color32::from_rgb(0x98, 0x98, 0x9D),
    accent: Color32::from_rgb(0x0A, 0x84, 0xFF),
    orange: Color32::from_rgb(0xFF, 0x9F, 0x0A),
    blue: Color32::from_rgb(0x0A, 0x84, 0xFF),
    teal: Color32::from_rgb(0x40, 0xC8, 0xE0),
    purple: Color32::from_rgb(0xBF, 0x5A, 0xF2),
    green: Color32::from_rgb(0x30, 0xD1, 0x58),
    reading: Color32::from_rgb(0xAD, 0x6C, 0xEF),
    pitch: Color32::from_rgb(0xEF, 0x6C, 0xEF),
    grammar: Color32::from_rgb(0x6C, 0xAD, 0xEF),
    onyomi: Color32::from_rgb(0xEF, 0x6C, 0xAD),
    marker: Color32::from_rgb(0xEF, 0x6C, 0x6C),
    link: Color32::from_rgb(0x6C, 0x6C, 0xEF),
    words: WordFills {
        noun: Color32::from_rgb(0x25, 0x3A, 0x5C),
        proper_noun: Color32::from_rgb(0x13, 0x2A, 0x58),
        verb: Color32::from_rgb(0x56, 0x2A, 0x30),
        adjective: Color32::from_rgb(0x22, 0x49, 0x2B),
        adverb: Color32::from_rgb(0x43, 0x30, 0x5E),
        counter: Color32::from_rgb(0x1B, 0x4A, 0x50),
        pronoun: Color32::from_rgb(0x3A, 0x47, 0x20),
        other: Color32::from_rgb(0x3D, 0x37, 0x30),
        prefix: Color32::from_rgb(0x57, 0x3A, 0x1E),
        ending: Color32::from_rgb(0x52, 0x45, 0x12),
        suffix: Color32::from_rgb(0x53, 0x2B, 0x47),
        grammar: Color32::from_rgb(0x2C, 0x2C, 0x2E),
        faint: Color32::from_rgb(0x38, 0x38, 0x3B),
    },
};

impl Palette {
    #[cfg(test)]
    pub fn of(visuals: &Visuals) -> Self {
        Self::for_theme(visuals, ColorSettings::default())
    }

    pub fn for_theme(visuals: &Visuals, colors: ColorSettings) -> Self {
        let dark = visuals.dark_mode;
        let mut palette = if dark { DARK } else { LIGHT };
        let c = colors.clamped();
        palette.grammar = c.color(c.grammar_shift, dark);
        palette.link = c.color(c.accent_shift, dark);
        palette.reading = c.color(c.reading_shift, dark);
        palette.pitch = c.color(c.pitch_shift, dark);
        palette.onyomi = c.color(c.onyomi_shift, dark);
        palette.marker = c.color(c.marker_shift, dark);
        palette
    }
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_visuals_of(Theme::Light, visuals(false));
    ctx.set_visuals_of(Theme::Dark, visuals(true));
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::new(11.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(13.0, FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(20.0, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(12.0, FontFamily::Monospace)),
        ]
        .into();
        // Like native apps: text is not selectable, so it does not take clicks meant for what is around it
        style.interaction.selectable_labels = false;
        let spacing = &mut style.spacing;
        spacing.item_spacing = egui::vec2(8.0, 8.0);
        spacing.button_padding = egui::vec2(10.0, 4.0);
        spacing.interact_size.y = 24.0;
        spacing.menu_margin = Margin::same(6);
        spacing.window_margin = Margin::same(12);
        // Narrow enough for phones, where wider tooltips are cut at the screen edge
        spacing.tooltip_width = 300.0;
    });
}

fn visuals(dark: bool) -> Visuals {
    let p = if dark { DARK } else { LIGHT };
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    let text = if dark { Color32::from_rgb(0xF5, 0xF5, 0xF7) } else { Color32::from_rgb(0x1D, 0x1D, 0x1F) };
    let control = if dark { Color32::from_rgb(0x3A, 0x3A, 0x3C) } else { Color32::WHITE };
    let control_hover = if dark { Color32::from_rgb(0x45, 0x45, 0x48) } else { Color32::from_rgb(0xF5, 0xF5, 0xF7) };
    let control_pressed = if dark { Color32::from_rgb(0x52, 0x52, 0x55) } else { Color32::from_rgb(0xE5, 0xE5, 0xEA) };
    let border = if dark { Color32::from_rgb(0x4A, 0x4A, 0x4D) } else { Color32::from_rgb(0xC8, 0xC8, 0xCD) };
    let radius = CornerRadius::same(6);

    v.override_text_color = Some(text);
    v.panel_fill = p.content;
    v.window_fill = p.card;
    v.extreme_bg_color = p.card;
    v.faint_bg_color = p.sidebar;
    v.window_stroke = Stroke::new(1.0, p.separator);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_shadow = Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(if dark { 90 } else { 40 }) };
    v.popup_shadow = Shadow { offset: [0, 3], blur: 12, spread: 0, color: Color32::from_black_alpha(if dark { 80 } else { 30 }) };
    v.hyperlink_color = p.accent;
    v.selection.bg_fill = p.accent.linear_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.striped = false;
    // Sliders: blue filled part, like macOS
    v.slider_trailing_fill = true;
    v.indent_has_left_vline = false;
    v.collapsing_header_frame = false;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.content;
    w.noninteractive.weak_bg_fill = p.content;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.separator);
    w.noninteractive.fg_stroke = Stroke::new(1.0, text);
    for (state, fill) in [(&mut w.inactive, control), (&mut w.hovered, control_hover), (&mut w.active, control_pressed), (&mut w.open, control_hover)] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0, border);
        state.fg_stroke = Stroke::new(1.0, text);
        state.corner_radius = radius;
        state.expansion = 0.0;
    }
    w.noninteractive.corner_radius = radius;
    v
}

/// A filled accent-colored push button, like a default button on macOS.
pub fn primary_button(text: &str, palette: Palette) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(text.to_string()).color(Color32::WHITE))
        .fill(palette.accent)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6))
}

/// A rounded card with a hairline border.
pub fn card(palette: Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(palette.card)
        .stroke(Stroke::new(1.0, palette.separator))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_color_settings_match_expected_light_and_dark_hexes() {
        let c = ColorSettings::default();
        assert_eq!(hex_string(c.color(c.grammar_shift, false)), "#156BC1");
        assert_eq!(hex_string(c.color(c.grammar_shift, true)), "#6CADEF");
        assert_eq!(hex_string(c.color(c.accent_shift, false)), "#1515C1");
        assert_eq!(hex_string(c.color(c.accent_shift, true)), "#6C6CEF");
        assert_eq!(hex_string(c.color(c.reading_shift, false)), "#6B15C1");
        assert_eq!(hex_string(c.color(c.reading_shift, true)), "#AD6CEF");
        assert_eq!(hex_string(c.color(c.pitch_shift, false)), "#C115C1");
        assert_eq!(hex_string(c.color(c.pitch_shift, true)), "#EF6CEF");
        assert_eq!(hex_string(c.color(c.onyomi_shift, false)), "#C1156B");
        assert_eq!(hex_string(c.color(c.onyomi_shift, true)), "#EF6CAD");
        assert_eq!(hex_string(c.color(c.marker_shift, false)), "#C11515");
        assert_eq!(hex_string(c.color(c.marker_shift, true)), "#EF6C6C");
    }

    #[test]
    fn global_hue_rotates_all_roles_and_clamps_invalid_inputs() {
        let shifted = ColorSettings { hue: 270, ..ColorSettings::default() };
        assert_eq!(shifted.effective_hue(shifted.marker_shift), 30);
        assert_eq!(hex_string(shifted.color(shifted.marker_shift, false)), "#C16B15");
        assert_eq!(shifted.effective_hue(shifted.onyomi_shift), 0);

        let dirty = ColorSettings {
            hue: 394,
            saturation: 120,
            light_lightness: 5,
            dark_lightness: 99,
            grammar_shift: 214,
            accent_shift: 238,
            reading_shift: 355,
            pitch_shift: 301,
            onyomi_shift: 329,
            marker_shift: 360,
        }
        .clamped();
        assert_eq!(dirty.hue, 30);
        assert_eq!(dirty.saturation, 100);
        assert_eq!(dirty.light_lightness, 10);
        assert_eq!(dirty.dark_lightness, 92);
        assert_eq!(dirty.grammar_shift, 210);
        assert_eq!(dirty.accent_shift, 240);
        assert_eq!(dirty.reading_shift, 0);
        assert_eq!(dirty.pitch_shift, 300);
        assert_eq!(dirty.onyomi_shift, 330);
        assert_eq!(dirty.marker_shift, 0);
    }
}
