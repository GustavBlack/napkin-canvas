//! Light/dark canvas palette, ink and agent colours, and crisp macOS UI fonts for the canvas
//! chrome (card titles, HUD, notes, agent badges).
//!
//! The dark theme is a neutral charcoal; the light theme is a warm off-white. Artboard *content* is never
//! themed: HTML artboards always render exactly as their own CSS says.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use canvas_model::InkColor;
use skia_safe::font_style::{Slant, Weight as SkWeight, Width as SkWidth};
use skia_safe::{Color, Font, FontHinting, FontMgr, FontStyle, Typeface, font::Edging};

/// Which palette the canvas chrome uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

impl ThemeMode {
    pub fn is_dark(self) -> bool {
        self == Self::Dark
    }

    /// The other mode (for the `Cmd+Shift+L` toggle).
    pub fn toggled(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

/// Colour tokens for everything the canvas draws around and between artboards.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub mode: ThemeMode,
    /// Infinite canvas backdrop.
    pub canvas_bg: Color,
    /// Adaptive dot-grid dots.
    pub grid_dot: Color,
    /// Card faces (image cards, artboard title strips, inspector panels).
    pub surface: Color,
    /// Popovers, pills and anything floating above `surface`.
    pub surface_elevated: Color,
    /// Hairline borders on cards and panels.
    pub border: Color,
    pub text: Color,
    pub text_muted: Color,
    /// Brand accent (primary buttons, active tool).
    pub accent: Color,
    /// Selection frames and resize handles.
    pub selection: Color,
    /// Translucent fill inside marquee / selected element boxes.
    pub selection_fill: Color,
    /// Hover highlight outline in artboard edit mode.
    pub hover: Color,
    /// Spacing / distance guides between elements.
    pub guide: Color,
    pub note_bg: Color,
    pub note_border: Color,
    /// Sticky idea cards.
    pub idea_bg: Color,
    pub idea_border: Color,
    /// Area fill (translucent) and dashed outline.
    pub area_bg: Color,
    pub area_border: Color,
    /// Wires and arrows between cards.
    pub wire: Color,
    /// Floating toolbar / minimap / project pill.
    pub hud_bg: Color,
    pub hud_border: Color,
    pub danger: Color,
}

/// `0xRRGGBB` → opaque colour.
const fn rgb(hex: u32) -> Color {
    Color::new(0xff00_0000 | (hex & 0x00ff_ffff))
}

/// `0xRRGGBB` + alpha → colour.
const fn rgba(hex: u32, alpha: u8) -> Color {
    Color::new(((alpha as u32) << 24) | (hex & 0x00ff_ffff))
}

impl Theme {
    pub const DARK: Theme = Theme {
        mode: ThemeMode::Dark,
        canvas_bg: rgb(0x1e1f22),
        grid_dot: rgb(0x2b2d31),
        // Subtly warm charcoal faces so cards lift off the cool canvas.
        surface: rgb(0x27272a),
        surface_elevated: rgb(0x303033),
        border: rgb(0x3a3b40),
        text: rgb(0xffffff),
        text_muted: rgb(0xa1a6b0),
        accent: rgb(0x2563eb),
        selection: rgb(0x3b82f6),
        selection_fill: rgba(0x3b82f6, 0x2e),
        hover: rgb(0x60a5fa),
        guide: rgb(0xf43f5e),
        note_bg: rgb(0x252440),
        note_border: rgb(0x4a4796),
        idea_bg: rgb(0x3b1727),
        idea_border: rgb(0xe0508a),
        area_bg: rgba(0xffffff, 0x08),
        area_border: rgb(0x55575e),
        wire: rgb(0x9a95f5),
        hud_bg: rgba(0x2b2d31, 0xf8),
        hud_border: rgb(0x3f4148),
        danger: rgb(0xef4444),
    };

    pub const LIGHT: Theme = Theme {
        mode: ThemeMode::Light,
        canvas_bg: rgb(0xf5f5f3),
        grid_dot: rgb(0xdeded9),
        surface: rgb(0xffffff),
        surface_elevated: rgb(0xffffff),
        border: rgb(0xe4e4e0),
        text: rgb(0x18191c),
        text_muted: rgb(0x6b6e76),
        accent: rgb(0x2563eb),
        selection: rgb(0x2563eb),
        selection_fill: rgba(0x2563eb, 0x1f),
        hover: rgb(0x3b82f6),
        guide: rgb(0xe5484d),
        note_bg: rgb(0xe9e8fa),
        note_border: rgb(0xcbc8f1),
        idea_bg: rgb(0xfde3ec),
        idea_border: rgb(0xd4306e),
        area_bg: rgba(0x18191c, 0x08),
        area_border: rgb(0xc9c9c3),
        wire: rgb(0x4a44c4),
        hud_bg: rgba(0xffffff, 0xf2),
        hud_border: rgb(0xe4e4e0),
        danger: rgb(0xdc2626),
    };

    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::DARK,
            ThemeMode::Light => Self::LIGHT,
        }
    }

    pub fn is_dark(&self) -> bool {
        self.mode.is_dark()
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::for_mode(ThemeMode::default())
    }
}

/// Colour returned by [`parse_hex_color`] for unparseable input (neutral slate grey).
pub const FALLBACK_COLOR: Color = rgb(0x8a8e96);

/// Parses `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa` (the `#` is optional, surrounding
/// whitespace ignored). Returns `None` for anything else.
pub fn try_parse_hex_color(hex: &str) -> Option<Color> {
    let digits = hex.trim();
    let digits = digits.strip_prefix('#').unwrap_or(digits);
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let nibble = |i: usize| u8::from_str_radix(&digits[i..=i], 16).ok();
    let byte = |i: usize| u8::from_str_radix(&digits[i..i + 2], 16).ok();
    let short = |i: usize| nibble(i).map(|n| n * 17);
    let (r, g, b, a) = match digits.len() {
        3 => (short(0)?, short(1)?, short(2)?, 0xff),
        4 => (short(0)?, short(1)?, short(2)?, short(3)?),
        6 => (byte(0)?, byte(2)?, byte(4)?, 0xff),
        8 => (byte(0)?, byte(2)?, byte(4)?, byte(6)?),
        _ => return None,
    };
    Some(Color::from_argb(a, r, g, b))
}

/// Parses an agent/presence colour such as `#3b82f6` or `#3b82f6cc`; invalid input yields
/// [`FALLBACK_COLOR`] so a malformed badge colour never breaks a frame.
pub fn parse_hex_color(hex: &str) -> Color {
    try_parse_hex_color(hex).unwrap_or(FALLBACK_COLOR)
}

/// `color` with its alpha multiplied by `alpha` (`0.0..=1.0`).
pub fn with_alpha(color: Color, alpha: f32) -> Color {
    let alpha = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        1.0
    };
    color.with_a((f32::from(color.a()) * alpha).round() as u8)
}

/// Pen/marker/shape colour for a board ink swatch. The
/// default `Ink` swatch flips between near-black and near-white with the theme.
pub fn ink_skia_color(color: InkColor, dark: bool) -> Color {
    match color {
        InkColor::Ink if dark => rgb(0xeeece6),
        InkColor::Ink => rgb(0x17150f),
        InkColor::Red => rgb(0xe5484d),
        InkColor::Blue => rgb(0x3b82f6),
        InkColor::Green => rgb(0x2f9e5f),
        InkColor::Yellow => rgb(0xf2c200),
    }
}

// ---------------------------------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------------------------------

/// UI families in preference order. `SF Pro*` only exist when the user installed them; the
/// system UI face itself is registered as `System Font` / `.AppleSystemUIFont`.
const UI_FAMILIES: &[&str] = &[
    "SF Pro Text",
    "SF Pro",
    "System Font",
    ".AppleSystemUIFont",
    "Helvetica Neue",
    "Arial",
    "Helvetica",
];

const MONO_FAMILIES: &[&str] = &["SF Mono", ".SF NS Mono", "Menlo", "Monaco", "Courier New"];

/// Characters every chrome font must map to real glyphs (Latin, Cyrillic, digits, punctuation).
const COVERAGE_PROBE: &str = "AaZzЖжЯяЁёЩщ09@·—";

struct FontSet {
    regular: Option<Typeface>,
    bold: Option<Typeface>,
    mono: Option<Typeface>,
}

static FONTS: OnceLock<FontSet> = OnceLock::new();

fn fonts() -> &'static FontSet {
    FONTS.get_or_init(|| {
        let mgr = FontMgr::new();
        FontSet {
            regular: resolve_typeface(&mgr, UI_FAMILIES, FontStyle::normal()),
            bold: resolve_typeface(&mgr, UI_FAMILIES, FontStyle::bold()),
            mono: resolve_typeface(&mgr, MONO_FAMILIES, FontStyle::normal()),
        }
    })
}

/// Whether `typeface` maps every character of `text` to a real (non-`.notdef`) glyph.
pub fn typeface_covers(typeface: &Typeface, text: &str) -> bool {
    text.chars()
        .all(|c| typeface.unichar_to_glyph(c as skia_safe::Unichar) != 0)
}

fn normalize_family(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// CoreText answers any family request with *some* face, so a match only counts when the
/// returned family is the one asked for (system aliases like `.AppleSystemUIFont` resolve to
/// `System Font` / `.SF NS`, so those are accepted as long as the face is an SF face).
fn family_matches(requested: &str, typeface: &Typeface) -> bool {
    let actual = normalize_family(&typeface.family_name());
    let wanted = normalize_family(requested);
    if actual.is_empty() || wanted.is_empty() {
        return false;
    }
    if actual == wanted || actual.starts_with(&wanted) || wanted.starts_with(&actual) {
        return true;
    }
    let system_alias = requested.starts_with('.') || requested == "System Font";
    system_alias && (actual.starts_with("sf") || actual.contains("system"))
}

fn resolve_typeface(mgr: &FontMgr, families: &[&str], style: FontStyle) -> Option<Typeface> {
    for family in families {
        let Some(typeface) = mgr.match_family_style(family, style) else {
            continue;
        };
        if family_matches(family, &typeface) && typeface_covers(&typeface, COVERAGE_PROBE) {
            tracing::debug!(requested = family, actual = %typeface.family_name(), "chrome font");
            return Some(typeface);
        }
    }
    // Last resort: whatever face the system picks for Cyrillic in this style.
    let fallback = mgr
        .match_family_style_character("", style, &["ru", "en"], 'Ж' as skia_safe::Unichar)
        .or_else(|| mgr.legacy_make_typeface(None, style));
    if fallback.is_none() {
        tracing::warn!(
            ?families,
            "no usable system typeface; chrome text will not render"
        );
    }
    fallback
}

/// The resolved UI typeface (SF Pro / system font, falling back to Helvetica Neue / Arial).
pub fn ui_typeface(bold: bool) -> Option<Typeface> {
    let fonts = fonts();
    if bold {
        fonts.bold.clone().or_else(|| fonts.regular.clone())
    } else {
        fonts.regular.clone()
    }
}

/// The resolved monospace typeface (SF Mono, falling back to Menlo / Monaco).
pub fn mono_typeface() -> Option<Typeface> {
    let fonts = fonts();
    fonts.mono.clone().or_else(|| fonts.regular.clone())
}

fn chrome_font(typeface: Option<Typeface>, size: f32) -> Font {
    let size = if size.is_finite() && size > 0.0 {
        size
    } else {
        12.0
    };
    let mut font = match typeface {
        Some(typeface) => Font::from_typeface(typeface, size),
        None => {
            let mut font = Font::default();
            font.set_size(size);
            font
        }
    };
    // Grayscale AA + subpixel positioning + linear metrics: crisp at every zoom level and text
    // widths scale exactly with the camera, so labels never jitter while zooming.
    font.set_edging(Edging::AntiAlias);
    font.set_subpixel(true);
    font.set_linear_metrics(true);
    font.set_hinting(FontHinting::Slight);
    font.set_baseline_snap(false);
    font
}

/// Canvas chrome UI font (SF Pro / system font) with full Latin + Cyrillic coverage.
pub fn make_ui_font(size: f32, bold: bool) -> Font {
    chrome_font(ui_typeface(bold), size)
}

/// Monospace font for codes, sizes and `file:line` pills (SF Mono / Menlo).
pub fn make_mono_font(size: f32) -> Font {
    chrome_font(mono_typeface(), size)
}

const SERIF_FAMILIES: &[&str] = &["Georgia", "New York", "Times New Roman", "Times"];

fn parse_css_weight(weight: Option<&str>) -> i32 {
    let Some(raw) = weight.map(str::trim) else {
        return 400;
    };
    if let Ok(n) = raw.parse::<f32>()
        && n.is_finite()
    {
        return (n.round() as i32).clamp(100, 900);
    }
    match raw.to_ascii_lowercase().as_str() {
        "normal" => 400,
        "bold" | "bolder" => 700,
        "lighter" => 300,
        _ => 400,
    }
}

/// Resolves a Skia [`Font`] matching an HTML element's computed CSS `font-family`, `font-weight`,
/// and `font-style` (cached per thread so inline-editor rendering never re-queries `FontMgr`).
/// Prefers faces covering both Latin and Cyrillic, falling back to the system UI/serif/mono face.
pub fn make_css_font(family: Option<&str>, weight: Option<&str>, italic: bool, size: f32) -> Font {
    make_element_font(family, weight, italic, size, None)
}

/// [`make_css_font`] for an element whose text is set in the font file `face`. The system is
/// asked first, so its own fonts keep their optical sizes; `face` is used when the first family
/// named is not a system font, which is every `@font-face` file in a workspace.
pub fn make_element_font(
    family: Option<&str>,
    weight: Option<&str>,
    italic: bool,
    size: f32,
    face: Option<&peniko::FontData>,
) -> Font {
    let w = parse_css_weight(weight);
    let key = (family.unwrap_or("").trim().to_string(), w, italic);
    let (typeface, first_choice) = CSS_TYPEFACE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(hit) = cache.get(&key) {
            return hit.clone();
        }
        let mgr = FontMgr::new();
        let style = FontStyle::new(
            SkWeight::from(w),
            SkWidth::NORMAL,
            if italic {
                Slant::Italic
            } else {
                Slant::Upright
            },
        );
        let mut resolved = None;
        // Whether the first family named is the one that resolved.
        let mut first_choice = family.is_none_or(|list| list.trim().is_empty());
        let mut tried = 0;
        if let Some(list) = family {
            for entry in list.split(',') {
                let name = entry.trim().trim_matches(|c| c == '"' || c == '\'').trim();
                if name.is_empty() {
                    continue;
                }
                tried += 1;
                let lower = name.to_ascii_lowercase();
                let candidates: &[&str] = match lower.as_str() {
                    "-apple-system" | "blinkmacsystemfont" | "system-ui" | "ui-sans-serif"
                    | "sans-serif" => UI_FAMILIES,
                    "ui-monospace" | "monospace" => MONO_FAMILIES,
                    "ui-serif" | "serif" => SERIF_FAMILIES,
                    _ => &[],
                };
                if !candidates.is_empty() {
                    resolved = resolve_typeface_exact(&mgr, candidates, style);
                } else if let Some(tf) = mgr.match_family_style(name, style)
                    && family_matches(name, &tf)
                    && typeface_covers(&tf, COVERAGE_PROBE)
                {
                    resolved = Some(tf);
                }
                if resolved.is_some() {
                    first_choice = tried == 1;
                    break;
                }
            }
        }
        let tf = resolved
            .or_else(|| resolve_typeface_exact(&mgr, UI_FAMILIES, style))
            .or_else(|| ui_typeface(w >= 600));
        if cache.len() >= 128 {
            cache.clear();
        }
        cache.insert(key, (tf.clone(), first_choice));
        (tf, first_choice)
    });
    let own = face
        .filter(|_| !first_choice)
        .and_then(|face| face_typeface(face, w));
    chrome_font(own.or(typeface), size)
}

/// The Skia typeface of a font file, at CSS weight `weight` when the file is a variable font.
fn face_typeface(face: &peniko::FontData, weight: i32) -> Option<Typeface> {
    let key = (face.data.id(), face.index, weight);
    FACE_TYPEFACE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(hit) = cache.get(&key) {
            return hit.clone();
        }
        let loaded = FontMgr::new()
            .new_from_data(skia_safe::Data::new_copy(face.data.data()), face.index)
            .map(|typeface| at_weight(typeface, weight));
        if cache.len() >= 32 {
            cache.clear();
        }
        cache.insert(key, loaded.clone());
        loaded
    })
}

fn at_weight(typeface: Typeface, weight: i32) -> Typeface {
    use skia_safe::font_arguments::{VariationPosition, variation_position::Coordinate};
    let wght = skia_safe::FourByteTag::from_chars('w', 'g', 'h', 't');
    let Some(axis) = typeface
        .variation_design_parameters()
        .and_then(|axes| axes.into_iter().find(|axis| axis.tag == wght))
    else {
        return typeface;
    };
    let coordinates = [Coordinate {
        axis: wght,
        value: (weight as f32).clamp(axis.min, axis.max),
    }];
    let arguments =
        skia_safe::FontArguments::new().set_variation_design_position(VariationPosition {
            coordinates: &coordinates,
        });
    typeface
        .clone_with_arguments(&arguments)
        .unwrap_or(typeface)
}

fn resolve_typeface_exact(mgr: &FontMgr, families: &[&str], style: FontStyle) -> Option<Typeface> {
    for family in families {
        let Some(tf) = mgr.match_family_style(family, style) else {
            continue;
        };
        if family_matches(family, &tf) && typeface_covers(&tf, COVERAGE_PROBE) {
            return Some(tf);
        }
    }
    None
}

thread_local! {
    /// Family list, weight, italic -> the typeface, and whether the first family gave it.
    #[allow(clippy::type_complexity)]
    static CSS_TYPEFACE_CACHE: RefCell<HashMap<(String, i32, bool), (Option<Typeface>, bool)>> =
        RefCell::new(HashMap::new());
    /// Font file (blob id, face index), weight -> its typeface.
    static FACE_TYPEFACE_CACHE: RefCell<HashMap<(u64, u32, i32), Option<Typeface>>> =
        RefCell::new(HashMap::new());
}

#[cfg(test)]
mod tests {
    use super::*;
    use skia_safe::{Paint, surfaces};

    #[test]
    fn modes_and_palettes() {
        assert_eq!(ThemeMode::default(), ThemeMode::Dark);
        assert_eq!(ThemeMode::Dark.toggled(), ThemeMode::Light);
        assert_eq!(Theme::default(), Theme::DARK);

        let dark = Theme::for_mode(ThemeMode::Dark);
        assert!(dark.is_dark());
        assert_eq!(dark.canvas_bg, Color::from_rgb(0x1e, 0x1f, 0x22));
        assert_eq!(dark.grid_dot, Color::from_rgb(0x2b, 0x2d, 0x31));
        assert_eq!(dark.selection, Color::from_rgb(0x3b, 0x82, 0xf6));
        assert_eq!(dark.accent, Color::from_rgb(0x25, 0x63, 0xeb));
        assert_eq!(dark.text, Color::WHITE);

        let light = Theme::for_mode(ThemeMode::Light);
        assert!(!light.is_dark());
        assert_eq!(light.canvas_bg, Color::from_rgb(0xf5, 0xf5, 0xf3));
        assert_eq!(light.grid_dot, Color::from_rgb(0xde, 0xde, 0xd9));
        assert_eq!(light.text, Color::from_rgb(0x18, 0x19, 0x1c));
        assert_eq!(light.selection, Color::from_rgb(0x25, 0x63, 0xeb));

        // Text must stay legible against the canvas and the card surfaces in both modes.
        for theme in [dark, light] {
            for bg in [theme.canvas_bg, theme.surface, theme.surface_elevated] {
                assert!(contrast(theme.text, bg) >= 7.0, "{:?}", theme.mode);
                assert!(contrast(theme.text_muted, bg) >= 4.5, "{:?}", theme.mode);
            }
            assert!(
                theme.selection_fill.a() < 0x80,
                "selection fill is translucent"
            );
            assert!(theme.area_bg.a() < 0x20, "area fill is a whisper");
        }
    }

    fn luminance(c: Color) -> f64 {
        let lin = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
    }

    fn contrast(a: Color, b: Color) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn parses_hex_colors() {
        assert_eq!(
            parse_hex_color("#3b82f6"),
            Color::from_rgb(0x3b, 0x82, 0xf6)
        );
        assert_eq!(
            parse_hex_color("  #3B82F6cc "),
            Color::from_argb(0xcc, 0x3b, 0x82, 0xf6)
        );
        assert_eq!(parse_hex_color("fff"), Color::WHITE);
        assert_eq!(
            parse_hex_color("#f008"),
            Color::from_argb(0x88, 0xff, 0x00, 0x00)
        );
        assert_eq!(parse_hex_color("#000000"), Color::BLACK);
        for bad in [
            "",
            "#",
            "#12",
            "#12345",
            "#1234567",
            "#gg0000",
            "red",
            "#３b82f6",
        ] {
            assert_eq!(try_parse_hex_color(bad), None, "{bad:?}");
            assert_eq!(parse_hex_color(bad), FALLBACK_COLOR, "{bad:?}");
        }
        assert_eq!(with_alpha(Color::WHITE, 0.5).a(), 128);
        assert_eq!(with_alpha(Color::WHITE, f32::NAN), Color::WHITE);
    }

    #[test]
    fn ink_colors_follow_theme() {
        assert_eq!(
            ink_skia_color(InkColor::Ink, true),
            Color::from_rgb(0xee, 0xec, 0xe6)
        );
        assert_eq!(
            ink_skia_color(InkColor::Ink, false),
            Color::from_rgb(0x17, 0x15, 0x0f)
        );
        assert_eq!(
            ink_skia_color(InkColor::Blue, true),
            ink_skia_color(InkColor::Blue, false)
        );
        assert_eq!(
            ink_skia_color(InkColor::Red, false),
            Color::from_rgb(0xe5, 0x48, 0x4d)
        );
    }

    #[test]
    fn chrome_fonts_cover_latin_and_cyrillic() {
        let sample = "Холст для агентов — Demo 01/04 · ёЁщЩ @agent";
        for (name, font) in [
            ("ui", make_ui_font(14.0, false)),
            ("ui-bold", make_ui_font(14.0, true)),
            ("mono", make_mono_font(12.0)),
        ] {
            let typeface = font.typeface();
            assert!(
                typeface_covers(&typeface, sample),
                "{name} font {} misses glyphs",
                typeface.family_name()
            );
            let glyphs = font.str_to_glyphs_vec(sample);
            assert!(glyphs.iter().all(|&g| g != 0), "{name}: .notdef glyph");
            let (width, _) = font.measure_str(sample, None);
            assert!(width > 100.0, "{name} width {width}");
            assert_eq!(font.size(), if name == "mono" { 12.0 } else { 14.0 });
        }
        assert!(make_ui_font(14.0, true).typeface().is_bold());
        let mono = make_mono_font(12.0);
        let (narrow, _) = mono.measure_str("iiii", None);
        let (wide, _) = mono.measure_str("WWWW", None);
        assert!((narrow - wide).abs() < 0.01, "mono font is monospaced");
        // Garbage sizes degrade to a sane default instead of an invisible font.
        assert_eq!(make_ui_font(f32::NAN, false).size(), 12.0);
        assert_eq!(make_ui_font(-3.0, false).size(), 12.0);
    }

    #[test]
    fn cyrillic_renders_real_glyphs_not_boxes() {
        // Draw the same word in the chrome font and compare against `.notdef` boxes: real
        // Cyrillic glyphs differ from each other, tofu boxes are all identical.
        let font = make_ui_font(32.0, false);
        let render = |text: &str| {
            let mut surface = surfaces::raster_n32_premul((96, 48)).unwrap();
            let canvas = surface.canvas();
            canvas.clear(Color::WHITE);
            let mut paint = Paint::default();
            paint.set_color(Color::BLACK).set_anti_alias(true);
            canvas.draw_str(text, (4.0, 36.0), &font, &paint);
            let image = surface.image_snapshot();
            let info = image.image_info();
            let mut pixels = vec![0u8; info.compute_min_byte_size()];
            assert!(image.read_pixels(
                &info,
                &mut pixels,
                info.min_row_bytes(),
                (0, 0),
                skia_safe::image::CachingHint::Allow,
            ));
            pixels
        };
        let zhe = render("Ж");
        let ya = render("Я");
        let ink = |px: &[u8]| px.chunks(4).filter(|p| p[0] < 128).count();
        assert!(ink(&zhe) > 20, "Ж drew nothing");
        assert!(ink(&ya) > 20, "Я drew nothing");
        assert_ne!(zhe, ya, "Ж and Я rendered identically (tofu)");
    }
}
