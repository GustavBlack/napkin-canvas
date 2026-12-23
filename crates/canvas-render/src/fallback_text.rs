//! Lines of text in the UI font, with the characters it lacks (emoji, Chinese, Arabic) taken
//! from whatever font the system has for them. For the names of boards: they are the names of
//! people's folders, and those can be anything.

use std::cell::RefCell;
use std::collections::HashMap;

use skia_safe::{Canvas, Color4f, Font, FontMgr, Typeface, Unichar};

use crate::hud::ellipsize_start;
use crate::scene::{centered_baseline, ellipsize, fill, text_width};
use crate::theme::typeface_covers;

thread_local! {
    static FACES: RefCell<HashMap<char, Option<Typeface>>> = RefCell::new(HashMap::new());
}

fn face_for(c: char, font: &Font) -> Option<Typeface> {
    FACES.with_borrow_mut(|faces| {
        faces
            .entry(c)
            .or_insert_with(|| {
                let style = font.typeface().font_style();
                FontMgr::new().match_family_style_character("", style, &[], c as Unichar)
            })
            .clone()
    })
}

/// `s` in stretches of one font. Joiners and variation selectors the UI font does not have are
/// left out: they draw nothing by themselves.
fn runs(font: &Font, s: &str) -> Vec<(Font, String)> {
    let own = font.typeface();
    let mut runs: Vec<(Font, String)> = Vec::new();
    for c in s.chars() {
        let covered = own.unichar_to_glyph(c as Unichar) != 0;
        if !covered && matches!(c, '\u{200b}'..='\u{200f}' | '\u{fe00}'..='\u{fe0f}') {
            continue;
        }
        let face = if covered {
            own.clone()
        } else {
            face_for(c, font).unwrap_or_else(|| own.clone())
        };
        match runs.last_mut() {
            Some((last, text)) if last.typeface().unique_id() == face.unique_id() => text.push(c),
            _ => {
                let mut font = font.clone();
                font.set_typeface(face);
                runs.push((font, c.to_string()));
            }
        }
    }
    runs
}

fn plain(font: &Font, s: &str) -> bool {
    typeface_covers(&font.typeface(), s)
}

pub(crate) fn width(font: &Font, s: &str) -> f32 {
    if plain(font, s) {
        return text_width(font, s);
    }
    runs(font, s)
        .iter()
        .map(|(font, text)| text_width(font, text))
        .sum()
}

/// Draws `s` from `x`, centred on `cy`.
pub(crate) fn draw(canvas: &Canvas, font: &Font, s: &str, x: f32, cy: f32, color: Color4f) {
    draw_at(canvas, font, s, (x, centered_baseline(font, cy)), color);
}

/// Draws `s` with its baseline starting at `(x, y)`.
pub(crate) fn draw_at(canvas: &Canvas, font: &Font, s: &str, (x, y): (f32, f32), color: Color4f) {
    if plain(font, s) {
        canvas.draw_str(s, (x, y), font, &fill(color));
        return;
    }
    let mut x = x;
    for (font, text) in runs(font, s) {
        canvas.draw_str(&text, (x, y), &font, &fill(color));
        x += text_width(&font, &text);
    }
}

/// `s`, cut at the end with `…` to fit `max`.
pub(crate) fn cut_end(font: &Font, s: &str, max: f32) -> String {
    if plain(font, s) {
        return ellipsize(font, s, max);
    }
    if width(font, s) <= max {
        return s.to_owned();
    }
    let mut kept = s.to_owned();
    while kept.pop().is_some() {
        let cut = format!("{}…", kept.trim_end());
        if width(font, &cut) <= max {
            return cut;
        }
    }
    String::new()
}

/// `s`, cut at the start with `…` to fit `max`: the end of a path says the most.
pub(crate) fn cut_start(font: &Font, s: &str, max: f32) -> String {
    if plain(font, s) {
        return ellipsize_start(font, s, max);
    }
    if width(font, s) <= max {
        return s.to_owned();
    }
    s.char_indices()
        .skip(1)
        .map(|(at, _)| format!("…{}", &s[at..]))
        .find(|cut| width(font, cut) <= max)
        .unwrap_or_else(|| "…".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Weight, ui_font};

    #[test]
    fn names_in_any_script_are_measured_and_cut_to_fit() {
        let font = ui_font(13.5, Weight::Bold);
        for name in [
            "Pitch deck",
            "Осенний каталог",
            "秋のカタログ 2026",
            "🚀 Launch 👩‍💻 week",
            "عرض تقديمي",
        ] {
            let whole = width(&font, name);
            assert!(whole > 0.0, "{name}");
            assert_eq!(cut_end(&font, name, whole + 1.0), name);
            assert_eq!(cut_start(&font, name, whole + 1.0), name);
            for max in [whole * 0.6, 20.0, 0.0] {
                assert!(
                    width(&font, &cut_end(&font, name, max)) <= max + 0.01,
                    "{name}"
                );
            }
            let end = cut_start(&font, name, whole * 0.6);
            assert!(end.starts_with('…') && width(&font, &end) <= whole * 0.6 + 0.01);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn every_character_finds_a_font_that_has_it() {
        let font = ui_font(13.5, Weight::Medium);
        for (font, text) in runs(&font, "a 秋 🚀 👩\u{200d}💻 ⌘ ع") {
            assert!(typeface_covers(&font.typeface(), &text), "{text}");
        }
    }
}
