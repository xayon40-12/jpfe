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

/// Perceptual OKHSL (default) or standard sRGB HSL.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorSpace {
    #[default]
    Okhsl,
    Hsl,
}

/// How light and dark text lightness values relate: a symmetric contrast split around the background
/// midpoint (`Mid - d` / `Mid + d`) or two independent lightness sliders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LightnessMode {
    #[default]
    Symmetric,
    Separate,
}

/// Customizable OKHSL/HSL dictionary color scheme: color space, global 30-degree hue, shared saturation,
/// symmetric or separate light/dark lightness, light/dark backgrounds, and 30-degree role shifts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorSettings {
    pub space: ColorSpace,
    pub light_mode: LightnessMode,
    pub hue: u16,
    pub saturation: u8,
    pub contrast_split: u8,
    pub graphics_contrast_split: i8,
    pub light_lightness: u8,
    pub dark_lightness: u8,
    pub graphics_light_lightness: u8,
    pub graphics_dark_lightness: u8,
    pub bg_light: u8,
    pub bg_dark: u8,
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
            space: ColorSpace::Okhsl,
            light_mode: LightnessMode::Symmetric,
            hue: 270,
            saturation: 85,
            contrast_split: 9,
            graphics_contrast_split: 0,
            light_lightness: 49,
            dark_lightness: 67,
            graphics_light_lightness: 58,
            graphics_dark_lightness: 58,
            bg_light: 100,
            bg_dark: 16,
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
            space: self.space,
            light_mode: self.light_mode,
            hue: snap_shift(self.hue),
            saturation: self.saturation.min(100),
            contrast_split: self.contrast_split.min(35),
            graphics_contrast_split: self.graphics_contrast_split.clamp(-35, 35),
            light_lightness: self.light_lightness.clamp(10, 75),
            dark_lightness: self.dark_lightness.clamp(35, 92),
            graphics_light_lightness: self.graphics_light_lightness.clamp(10, 92),
            graphics_dark_lightness: self.graphics_dark_lightness.clamp(10, 92),
            bg_light: self.bg_light.clamp(70, 100),
            bg_dark: self.bg_dark.min(45),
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

    pub fn set_space(&mut self, space: ColorSpace) {
        if self.space == space {
            return;
        }
        match (self.space, space) {
            (ColorSpace::Okhsl, ColorSpace::Hsl) => self.hue = (self.hue + 330) % 360,
            (ColorSpace::Hsl, ColorSpace::Okhsl) => self.hue = (self.hue + 30) % 360,
            _ => {}
        }
        self.space = space;
    }

    pub fn mid_lightness(self) -> u8 {
        let clamped = self.clamped();
        ((u16::from(clamped.bg_light) + u16::from(clamped.bg_dark) + 1) / 2) as u8
    }

    pub fn effective_lightness(self, dark: bool) -> u8 {
        let c = self.clamped();
        match c.light_mode {
            LightnessMode::Symmetric => {
                let mid = c.mid_lightness();
                if dark {
                    mid.saturating_add(c.contrast_split).min(100)
                } else {
                    mid.saturating_sub(c.contrast_split)
                }
            }
            LightnessMode::Separate => {
                if dark { c.dark_lightness } else { c.light_lightness }
            }
        }
    }

    pub fn effective_graphics_lightness(self, dark: bool) -> u8 {
        let c = self.clamped();
        match c.light_mode {
            LightnessMode::Symmetric => {
                let mid = i16::from(c.mid_lightness());
                let split = i16::from(c.graphics_contrast_split);
                (if dark { mid + split } else { mid - split }).clamp(0, 100) as u8
            }
            LightnessMode::Separate => {
                if dark { c.graphics_dark_lightness } else { c.graphics_light_lightness }
            }
        }
    }

    pub fn neutral(self, l_pct: i16) -> Color32 {
        color_to_color32(0, 0, l_pct.clamp(0, 100) as u8, self.space)
    }

    pub fn color(self, shift: u16, dark: bool) -> Color32 {
        let c = self.clamped();
        color_to_color32(c.effective_hue(shift), c.saturation, c.effective_lightness(dark), c.space)
    }

    pub fn swatch_color(self, hue: u16, dark: bool) -> Color32 {
        let c = self.clamped();
        color_to_color32(hue % 360, c.saturation, c.effective_lightness(dark), c.space)
    }

    /// Semantic color at `okhsl_hue` on the 30-degree OKHSL grid, adapting to the active color space,
    /// saturation, and light/dark perceptual graphics lightness.
    pub fn semantic_color(self, okhsl_hue: u16, dark: bool) -> Color32 {
        let c = self.clamped();
        let hue = match c.space {
            ColorSpace::Okhsl => okhsl_hue % 360,
            ColorSpace::Hsl => (okhsl_hue + 330) % 360,
        };
        color_to_color32(hue, c.saturation, c.effective_graphics_lightness(dark), c.space)
    }

    /// Filled button color at `okhsl_hue` on the 30-degree OKHSL grid, following `effective_lightness`
    /// (`Mid - d` in light mode, `Mid + d` in dark mode) so buttons match the theme's light/dark inversion.
    pub fn button_color(self, okhsl_hue: u16, dark: bool) -> Color32 {
        let c = self.clamped();
        let hue = match c.space {
            ColorSpace::Okhsl => okhsl_hue % 360,
            ColorSpace::Hsl => (okhsl_hue + 330) % 360,
        };
        color_to_color32(hue, c.saturation, c.effective_lightness(dark), c.space)
    }
}

pub fn color_to_color32(h: u16, s: u8, l: u8, space: ColorSpace) -> Color32 {
    match space {
        ColorSpace::Okhsl => okhsl_to_color32(h, s, l),
        ColorSpace::Hsl => hsl_to_color32(h, s, l),
    }
}

fn toe_inv(x: f64) -> f64 {
    const K1: f64 = 0.206;
    const K2: f64 = 0.03;
    const K3: f64 = (1.0 + K1) / (1.0 + K2);
    (x * x + K1 * x) / (K3 * (x + K2))
}

fn oklab_to_linear_srgb(l_lab: f64, a: f64, b: f64) -> [f64; 3] {
    let l_ = l_lab + 0.3963377774 * a + 0.2158037573 * b;
    let m_ = l_lab - 0.1055613458 * a - 0.0638541728 * b;
    let s_ = l_lab - 0.0894841775 * a - 1.2914855480 * b;
    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;
    [
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    ]
}

fn linear_to_srgb_channel(c: f64) -> f64 {
    let clamped = c.clamp(0.0, 1.0);
    if clamped <= 0.0031308 {
        12.92 * clamped
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    }
}

fn compute_max_saturation(a: f64, b: f64) -> f64 {
    let (k0, k1, k2, k3, k4, wl, wm, ws) = if -1.88170328 * a - 0.80936493 * b > 1.0 {
        (1.19086277, 1.76576728, 0.59662641, 0.75515197, 0.56771245, 4.0767416621, -3.3077115913, 0.2309699292)
    } else if 1.81444104 * a - 1.19445276 * b > 1.0 {
        (0.73956515, -0.45954404, 0.08285427, 0.12541070, 0.14503204, -1.2684380046, 2.6097574011, -0.3413193965)
    } else {
        (1.35733652, -0.00915799, -1.15130210, -0.50559606, 0.00692167, -0.0041960863, -0.7034186147, 1.7076147010)
    };
    let sat = k0 + k1 * a + k2 * b + k3 * a * a + k4 * a * b;
    let k_l = 0.3963377774 * a + 0.2158037573 * b;
    let k_m = -0.1055613458 * a - 0.0638541728 * b;
    let k_s = -0.0894841775 * a - 1.2914855480 * b;
    let l_ = 1.0 + sat * k_l;
    let m_ = 1.0 + sat * k_m;
    let s_ = 1.0 + sat * k_s;
    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;
    let l_ds = 3.0 * k_l * l_ * l_;
    let m_ds = 3.0 * k_m * m_ * m_;
    let s_ds = 3.0 * k_s * s_ * s_;
    let l_ds2 = 6.0 * k_l * k_l * l_;
    let m_ds2 = 6.0 * k_m * k_m * m_;
    let s_ds2 = 6.0 * k_s * k_s * s_;
    let f = wl * l + wm * m + ws * s;
    let f1 = wl * l_ds + wm * m_ds + ws * s_ds;
    let f2 = wl * l_ds2 + wm * m_ds2 + ws * s_ds2;
    sat - f * f1 / (f1 * f1 - 0.5 * f * f2)
}

fn find_cusp(a: f64, b: f64) -> (f64, f64) {
    let s_cusp = compute_max_saturation(a, b);
    let [r, g, b_rgb] = oklab_to_linear_srgb(1.0, s_cusp * a, s_cusp * b);
    let l_cusp = (1.0 / r.max(g).max(b_rgb)).cbrt();
    (l_cusp, l_cusp * s_cusp)
}

fn find_gamut_intersection(a: f64, b: f64, l1: f64, c1: f64, l0: f64, cusp: (f64, f64)) -> f64 {
    let (cusp_l, cusp_c) = cusp;
    if ((l1 - l0) * cusp_c - (cusp_l - l0) * c1) <= 0.0 {
        cusp_c * l0 / (c1 * cusp_l + cusp_c * (l0 - l1))
    } else {
        let mut t = cusp_c * (l0 - 1.0) / (c1 * (cusp_l - 1.0) + cusp_c * (l0 - l1));
        let dl = l1 - l0;
        let dc = c1;
        let k_l = 0.3963377774 * a + 0.2158037573 * b;
        let k_m = -0.1055613458 * a - 0.0638541728 * b;
        let k_s = -0.0894841775 * a - 1.2914855480 * b;
        let l_dt = dl + dc * k_l;
        let m_dt = dl + dc * k_m;
        let s_dt = dl + dc * k_s;
        let l_cur = l0 * (1.0 - t) + t * l1;
        let c_cur = t * c1;
        let l_ = l_cur + c_cur * k_l;
        let m_ = l_cur + c_cur * k_m;
        let s_ = l_cur + c_cur * k_s;
        let l = l_ * l_ * l_;
        let m = m_ * m_ * m_;
        let s = s_ * s_ * s_;
        let ldt = 3.0 * l_dt * l_ * l_;
        let mdt = 3.0 * m_dt * m_ * m_;
        let sdt = 3.0 * s_dt * s_ * s_;
        let ldt2 = 6.0 * l_dt * l_dt * l_;
        let mdt2 = 6.0 * m_dt * m_dt * m_;
        let sdt2 = 6.0 * s_dt * s_dt * s_;
        let step = |f: f64, f1: f64, f2: f64| -> f64 {
            let u = f1 / (f1 * f1 - 0.5 * f * f2);
            if u >= 0.0 { -f * u } else { 1e5 }
        };
        let t_r = step(
            4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s - 1.0,
            4.0767416621 * ldt - 3.3077115913 * mdt + 0.2309699292 * sdt,
            4.0767416621 * ldt2 - 3.3077115913 * mdt2 + 0.2309699292 * sdt2,
        );
        let t_g = step(
            -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s - 1.0,
            -1.2684380046 * ldt + 2.6097574011 * mdt - 0.3413193965 * sdt,
            -1.2684380046 * ldt2 + 2.6097574011 * mdt2 - 0.3413193965 * sdt2,
        );
        let t_b = step(
            -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s - 1.0,
            -0.0041960863 * ldt - 0.7034186147 * mdt + 1.7076147010 * sdt,
            -0.0041960863 * ldt2 - 0.7034186147 * mdt2 + 1.7076147010 * sdt2,
        );
        t += t_r.min(t_g).min(t_b);
        t
    }
}

fn get_st_mid(a: f64, b: f64) -> (f64, f64) {
    let s = 0.11516993
        + 1.0
            / (7.44778970
                + 4.15901240 * b
                + a * (-2.19557347
                    + 1.75198401 * b
                    + a * (-2.13704948 - 10.02301043 * b + a * (-4.24894561 + 5.38770819 * b + 4.69891013 * a))));
    let t = 0.11239642
        + 1.0
            / (1.61320320
                - 0.68124379 * b
                + a * (0.40370612
                    + 0.90148123 * b
                    + a * (-0.27087943 + 0.61223990 * b + a * (0.00299215 - 0.45399568 * b - 0.14661872 * a))));
    (s, t)
}

fn get_cs(l_lab: f64, a_: f64, b_: f64) -> (f64, f64, f64) {
    let cusp = find_cusp(a_, b_);
    let c_max = find_gamut_intersection(a_, b_, l_lab, 1.0, l_lab, cusp);
    let st_max = (cusp.1 / cusp.0, cusp.1 / (1.0 - cusp.0));
    let st_mid = get_st_mid(a_, b_);
    let c_a = l_lab * st_mid.0;
    let c_b = (1.0 - l_lab) * st_mid.1;
    let k = c_max / (l_lab * st_max.0).min((1.0 - l_lab) * st_max.1);
    let c_mid = 0.9 * k * (1.0 / (1.0 / c_a.powi(4) + 1.0 / c_b.powi(4))).sqrt().sqrt();
    let c0_a = l_lab * 0.4;
    let c0_b = (1.0 - l_lab) * 0.8;
    let c_0 = (1.0 / (1.0 / (c0_a * c0_a) + 1.0 / (c0_b * c0_b))).sqrt();
    (c_0, c_mid, c_max)
}

pub fn okhsl_to_color32(h: u16, s: u8, l: u8) -> Color32 {
    let lig = (f64::from(l) / 100.0).clamp(0.0, 1.0);
    let sat = (f64::from(s) / 100.0).clamp(0.0, 1.0);
    if lig >= 1.0 {
        return Color32::WHITE;
    }
    if lig <= 0.0 {
        return Color32::BLACK;
    }
    let h_rad = f64::from(h % 360).to_radians();
    let (b_, a_) = h_rad.sin_cos();
    let l_lab = toe_inv(lig);
    let (c_0, c_mid, c_max) = get_cs(l_lab, a_, b_);
    let mid = 0.8;
    let mid_inv = 1.25;
    let c = if sat < mid {
        let t = mid_inv * sat;
        let k1 = mid * c_0;
        let k2 = 1.0 - k1 / c_mid;
        t * k1 / (1.0 - k2 * t)
    } else {
        let t = (sat - mid) / (1.0 - mid);
        let k0 = c_mid;
        let k1 = (1.0 - mid) * c_mid * c_mid * mid_inv * mid_inv / c_0;
        let k2 = 1.0 - k1 / (c_max - c_mid);
        k0 + t * k1 / (1.0 - k2 * t)
    };
    let [lr, lg, lb] = oklab_to_linear_srgb(l_lab, c * a_, c * b_);
    Color32::from_rgb(
        (linear_to_srgb_channel(lr) * 255.0).round() as u8,
        (linear_to_srgb_channel(lg) * 255.0).round() as u8,
        (linear_to_srgb_channel(lb) * 255.0).round() as u8,
    )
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
    if relative_luminance(bg) > 0.25 { Color32::from_rgb(0x1D, 0x1D, 0x1F) } else { Color32::WHITE }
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
    pub button_blue: Color32,
    pub button_green: Color32,
    pub button_red: Color32,
    pub red: Color32,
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
    button_blue: Color32::from_rgb(0x4C, 0x67, 0xE0),
    button_green: Color32::from_rgb(0x36, 0x88, 0x4D),
    button_red: Color32::from_rgb(0xCA, 0x27, 0x70),
    red: Color32::from_rgb(0xE9, 0x40, 0x86),
    orange: Color32::from_rgb(0xC7, 0x74, 0x20),
    blue: Color32::from_rgb(0x65, 0x82, 0xF0),
    teal: Color32::from_rgb(0x23, 0x9C, 0xAE),
    purple: Color32::from_rgb(0xA1, 0x66, 0xF2),
    green: Color32::from_rgb(0x41, 0xA2, 0x5D),
    reading: Color32::from_rgb(0x8C, 0x44, 0xE1),
    pitch: Color32::from_rgb(0xB8, 0x29, 0xB2),
    grammar: Color32::from_rgb(0x1C, 0x7C, 0xB3),
    onyomi: Color32::from_rgb(0xCA, 0x27, 0x70),
    marker: Color32::from_rgb(0xC5, 0x40, 0x31),
    link: Color32::from_rgb(0x4C, 0x67, 0xE0),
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
    sidebar: Color32::from_rgb(0x20, 0x20, 0x20),
    content: Color32::from_rgb(0x1B, 0x1B, 0x1B),
    card: Color32::from_rgb(0x25, 0x25, 0x25),
    separator: Color32::from_rgb(0x35, 0x35, 0x35),
    secondary_text: Color32::from_rgb(0x98, 0x98, 0x9D),
    accent: Color32::from_rgb(0x0A, 0x84, 0xFF),
    button_blue: Color32::from_rgb(0x83, 0x9E, 0xF6),
    button_green: Color32::from_rgb(0x4D, 0xBE, 0x6D),
    button_red: Color32::from_rgb(0xF6, 0x6E, 0x9F),
    red: Color32::from_rgb(0xE9, 0x40, 0x86),
    orange: Color32::from_rgb(0xC7, 0x74, 0x20),
    blue: Color32::from_rgb(0x65, 0x82, 0xF0),
    teal: Color32::from_rgb(0x23, 0x9C, 0xAE),
    purple: Color32::from_rgb(0xA1, 0x66, 0xF2),
    green: Color32::from_rgb(0x41, 0xA2, 0x5D),
    reading: Color32::from_rgb(0xB4, 0x89, 0xF8),
    pitch: Color32::from_rgb(0xE5, 0x6E, 0xDD),
    grammar: Color32::from_rgb(0x47, 0xAD, 0xED),
    onyomi: Color32::from_rgb(0xF6, 0x6E, 0x9F),
    marker: Color32::from_rgb(0xF3, 0x7B, 0x69),
    link: Color32::from_rgb(0x83, 0x9E, 0xF6),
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
        if dark {
            let bg = i16::from(c.bg_dark);
            palette.card = c.neutral(bg);
            palette.content = c.neutral(bg - 4);
            palette.sidebar = c.neutral(bg - 2);
            palette.separator = c.neutral(bg + 7);
        } else {
            let bg = i16::from(c.bg_light);
            palette.card = c.neutral(bg);
            palette.content = c.neutral(bg);
            palette.sidebar = c.neutral(bg - 5);
            palette.separator = c.neutral(bg - 12);
        }
        palette.button_blue = c.button_color(270, dark);
        palette.button_green = c.button_color(150, dark);
        palette.button_red = c.button_color(0, dark);
        palette.red = c.semantic_color(0, dark);
        palette.orange = c.semantic_color(60, dark);
        palette.green = c.semantic_color(150, dark);
        palette.teal = c.semantic_color(210, dark);
        palette.blue = c.semantic_color(270, dark);
        palette.purple = c.semantic_color(300, dark);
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
    apply_visuals(ctx, ColorSettings::default());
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

pub fn apply_visuals(ctx: &egui::Context, colors: ColorSettings) {
    let clamped = colors.clamped();
    ctx.set_visuals_of(Theme::Light, visuals(false, clamped));
    ctx.set_visuals_of(Theme::Dark, visuals(true, clamped));
}

fn visuals(dark: bool, colors: ColorSettings) -> Visuals {
    let p = if dark { DARK } else { LIGHT };
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    let text = if dark { Color32::from_rgb(0xF5, 0xF5, 0xF7) } else { Color32::from_rgb(0x1D, 0x1D, 0x1F) };
    let (card, content, sidebar, separator, control, control_hover, control_pressed, border) = if dark {
        let bg = i16::from(colors.bg_dark);
        (
            colors.neutral(bg),
            colors.neutral(bg - 4),
            colors.neutral(bg - 2),
            colors.neutral(bg + 7),
            colors.neutral(bg + 6),
            colors.neutral(bg + 10),
            colors.neutral(bg + 15),
            colors.neutral(bg + 13),
        )
    } else {
        let bg = i16::from(colors.bg_light);
        (
            colors.neutral(bg),
            colors.neutral(bg),
            colors.neutral(bg - 5),
            colors.neutral(bg - 12),
            colors.neutral(bg),
            colors.neutral(bg - 4),
            colors.neutral(bg - 10),
            colors.neutral(bg - 20),
        )
    };
    let radius = CornerRadius::same(6);

    v.override_text_color = Some(text);
    v.panel_fill = content;
    v.window_fill = card;
    v.extreme_bg_color = card;
    v.faint_bg_color = sidebar;
    v.window_stroke = Stroke::new(1.0, separator);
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
    w.noninteractive.bg_fill = content;
    w.noninteractive.weak_bg_fill = content;
    w.noninteractive.bg_stroke = Stroke::new(1.0, separator);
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
    let fill = palette.button_blue;
    egui::Button::new(egui::RichText::new(text.to_string()).color(contrast_text(fill)))
        .fill(fill)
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
        assert_eq!(c.space, ColorSpace::Okhsl);
        assert_eq!(c.light_mode, LightnessMode::Symmetric);
        assert_eq!(c.mid_lightness(), 58);
        assert_eq!((c.effective_lightness(false), c.effective_lightness(true)), (49, 67));
        assert_eq!(c.graphics_contrast_split, 0);
        assert_eq!((c.effective_graphics_lightness(false), c.effective_graphics_lightness(true)), (58, 58));
        assert_eq!(hex_string(c.neutral(i16::from(c.bg_light))), "#FFFFFF");
        assert_eq!(hex_string(c.neutral(i16::from(c.bg_dark))), "#252525");
        assert_eq!(hex_string(c.color(c.grammar_shift, false)), "#1C7CB3");
        assert_eq!(hex_string(c.color(c.grammar_shift, true)), "#47ADED");
        assert_eq!(hex_string(c.color(c.accent_shift, false)), "#4C67E0");
        assert_eq!(hex_string(c.color(c.accent_shift, true)), "#839EF6");
        assert_eq!(hex_string(c.color(c.reading_shift, false)), "#8C44E1");
        assert_eq!(hex_string(c.color(c.reading_shift, true)), "#B489F8");
        assert_eq!(hex_string(c.color(c.pitch_shift, false)), "#B829B2");
        assert_eq!(hex_string(c.color(c.pitch_shift, true)), "#E56EDD");
        assert_eq!(hex_string(c.color(c.onyomi_shift, false)), "#CA2770");
        assert_eq!(hex_string(c.color(c.onyomi_shift, true)), "#F66E9F");
        assert_eq!(hex_string(c.color(c.marker_shift, false)), "#C54031");
        assert_eq!(hex_string(c.color(c.marker_shift, true)), "#F37B69");
    }

    #[test]
    fn hsl_fallback_separate_mode_and_clamping_work() {
        let hsl = ColorSettings {
            space: ColorSpace::Hsl,
            light_mode: LightnessMode::Separate,
            hue: 270,
            saturation: 80,
            light_lightness: 42,
            dark_lightness: 68,
            ..ColorSettings::default()
        };
        assert_eq!(hex_string(hsl.color(hsl.marker_shift, false)), "#C16B15");
        assert_eq!(hex_string(hsl.color(hsl.marker_shift, true)), "#EFAD6C");

        let dirty = ColorSettings {
            space: ColorSpace::Okhsl,
            light_mode: LightnessMode::Symmetric,
            hue: 394,
            saturation: 120,
            contrast_split: 90,
            graphics_contrast_split: -90,
            light_lightness: 5,
            dark_lightness: 99,
            graphics_light_lightness: 5,
            graphics_dark_lightness: 99,
            bg_light: 40,
            bg_dark: 90,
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
        assert_eq!(dirty.contrast_split, 35);
        assert_eq!(dirty.graphics_contrast_split, -35);
        assert_eq!(dirty.light_lightness, 10);
        assert_eq!(dirty.dark_lightness, 92);
        assert_eq!(dirty.graphics_light_lightness, 10);
        assert_eq!(dirty.graphics_dark_lightness, 92);
        assert_eq!(dirty.bg_light, 70);
        assert_eq!(dirty.bg_dark, 45);
        assert_eq!(dirty.grammar_shift, 210);
        assert_eq!(dirty.accent_shift, 240);
        assert_eq!(dirty.reading_shift, 0);
        assert_eq!(dirty.pitch_shift, 300);
        assert_eq!(dirty.onyomi_shift, 330);
        assert_eq!(dirty.marker_shift, 0);

        let pos_dirty = ColorSettings { graphics_contrast_split: 90, ..ColorSettings::default() }.clamped();
        assert_eq!(pos_dirty.graphics_contrast_split, 35);

        let neg_split = ColorSettings { graphics_contrast_split: -10, ..ColorSettings::default() };
        assert_eq!((neg_split.effective_graphics_lightness(false), neg_split.effective_graphics_lightness(true)), (68, 48));
        let pos_split = ColorSettings { graphics_contrast_split: 10, ..ColorSettings::default() };
        assert_eq!((pos_split.effective_graphics_lightness(false), pos_split.effective_graphics_lightness(true)), (48, 68));
    }

    #[test]
    fn switching_color_space_shifts_hue_by_30_degrees() {
        let mut settings = ColorSettings::default();
        assert_eq!(settings.space, ColorSpace::Okhsl);
        assert_eq!(settings.hue, 270);

        settings.set_space(ColorSpace::Hsl);
        assert_eq!(settings.space, ColorSpace::Hsl);
        assert_eq!(settings.hue, 240);

        // Selecting the already-active color space does not rotate again.
        settings.set_space(ColorSpace::Hsl);
        assert_eq!(settings.hue, 240);

        settings.set_space(ColorSpace::Okhsl);
        assert_eq!(settings.space, ColorSpace::Okhsl);
        assert_eq!(settings.hue, 270);

        settings.hue = 0;
        settings.set_space(ColorSpace::Hsl);
        assert_eq!(settings.hue, 330);
    }

    #[test]
    fn chart_palette_uses_30_degree_okhsl_wheel() {
        let light = Palette::for_theme(&Visuals::light(), ColorSettings::default());
        assert_eq!(hex_string(light.accent), "#007AFF");
        assert_eq!(hex_string(light.red), "#E94086");
        assert_eq!(hex_string(light.orange), "#C77420");
        assert_eq!(hex_string(light.green), "#41A25D");
        assert_eq!(hex_string(light.teal), "#239CAE");
        assert_eq!(hex_string(light.blue), "#6582F0");
        assert_eq!(hex_string(light.purple), "#A166F2");

        let dark = Palette::for_theme(&Visuals::dark(), ColorSettings::default());
        assert_eq!(hex_string(dark.accent), "#0A84FF");
        assert_eq!(hex_string(dark.red), "#E94086");
        assert_eq!(hex_string(dark.orange), "#C77420");
        assert_eq!(hex_string(dark.green), "#41A25D");
        assert_eq!(hex_string(dark.teal), "#239CAE");
        assert_eq!(hex_string(dark.blue), "#6582F0");
        assert_eq!(hex_string(dark.purple), "#A166F2");

        let neg = ColorSettings { graphics_contrast_split: -10, ..ColorSettings::default() };
        let light_bright = Palette::for_theme(&Visuals::light(), neg);
        let dark_dim = Palette::for_theme(&Visuals::dark(), neg);
        let lum = |c: Color32| u16::from(c.r()) + u16::from(c.g()) + u16::from(c.b());
        assert!(lum(light_bright.blue) > lum(light.blue));
        assert!(lum(dark_dim.blue) < lum(dark.blue));
        assert_eq!(light_bright.reading, light.reading);
        assert_eq!(light_bright.grammar, light.grammar);
        assert_eq!(dark_dim.reading, dark.reading);
    }

    #[test]
    fn button_colors_follow_text_lightness_and_contrast_text() {
        let def = ColorSettings::default();
        assert_eq!((def.effective_lightness(false), def.effective_lightness(true)), (49, 67));

        let light = Palette::for_theme(&Visuals::light(), def);
        assert_eq!(hex_string(light.button_blue), "#4C67E0");
        assert_eq!(hex_string(light.button_green), "#36884D");
        assert_eq!(hex_string(light.button_red), "#CA2770");
        assert_eq!(contrast_text(light.button_blue), Color32::WHITE);
        assert_eq!(contrast_text(light.button_green), Color32::WHITE);
        assert_eq!(contrast_text(light.button_red), Color32::WHITE);

        let dark = Palette::for_theme(&Visuals::dark(), def);
        assert_eq!(hex_string(dark.button_blue), "#839EF6");
        assert_eq!(hex_string(dark.button_green), "#4DBE6D");
        assert_eq!(hex_string(dark.button_red), "#F66E9F");
        let dark_fg = Color32::from_rgb(0x1D, 0x1D, 0x1F);
        assert_eq!(contrast_text(dark.button_blue), dark_fg);
        assert_eq!(contrast_text(dark.button_green), dark_fg);
        assert_eq!(contrast_text(dark.button_red), dark_fg);

        let lum = |c: Color32| u16::from(c.r()) + u16::from(c.g()) + u16::from(c.b());
        assert!(lum(dark.button_blue) > lum(light.button_blue));
        assert!(lum(dark.button_green) > lum(light.button_green));
        assert!(lum(dark.button_red) > lum(light.button_red));

        // Darker bg_dark lowers Mid (and therefore dark button lightness); higher contrast_split widens Light/Dark split.
        let darker_bg = Palette::for_theme(&Visuals::dark(), ColorSettings { bg_dark: 8, ..def });
        assert!(lum(darker_bg.button_blue) < lum(dark.button_blue));

        let higher_split = Palette::for_theme(&Visuals::dark(), ColorSettings { contrast_split: 15, ..def });
        assert!(lum(higher_split.button_blue) > lum(dark.button_blue));

        let sep = ColorSettings {
            light_mode: LightnessMode::Separate,
            light_lightness: 42,
            dark_lightness: 74,
            ..def
        };
        assert_eq!(sep.button_color(270, false), color_to_color32(270, sep.saturation, 42, sep.space));
        assert_eq!(sep.button_color(270, true), color_to_color32(270, sep.saturation, 74, sep.space));

        // HSL mode rotates hue by -30 degrees consistently with semantic_color.
        let hsl = ColorSettings { space: ColorSpace::Hsl, ..def };
        let hsl_dark = Palette::for_theme(&Visuals::dark(), hsl);
        assert_eq!(hsl_dark.button_blue, hsl.button_color(270, true));
        assert_ne!(hsl_dark.button_blue, dark.button_blue);
    }
}
