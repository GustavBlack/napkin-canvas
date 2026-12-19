//! Text for glyphs a font's character map does not cover.
//!
//! A PDF says what each glyph means in a `ToUnicode` table, and Skia fills that table from the
//! font's character map. A glyph that only a substitution reaches is not in the map: the
//! hyphen, colon and plus that Inter swaps in between digits, small capitals, ligatures. Skia
//! writes U+0000 for those (or a private-use code when the font gives them one), so `10-20`
//! copies out of the PDF as `10 20`.
//!
//! Every font that is painted is looked at once here: its substitutions are followed backwards
//! from each such glyph to the characters it stands for. [`crate::pdf_compat`] then fills the
//! gaps in the PDF's tables from [`text_for`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use anyrender::{
    AntiAliasing, BoxShadowKind, Filter, Glyph, GlyphPixelSnap, MaskMode, NonUniformRoundedRect,
    NormalizedCoord, PaintRef, PaintScene, RenderContext,
};
use kurbo::{Affine, Shape, Stroke, Vec2};
use peniko::{BlendMode, Color, Fill, FontData, StyleRef};
use skrifa::raw::tables::gsub::{
    AlternateSubst, LigatureSubst, SingleSubst, SubstitutionSubtables,
};
use skrifa::raw::{FontRef, TableProvider};
use skrifa::string::StringId;
use skrifa::{GlyphId, MetadataProvider};

/// Substitution chains are followed at most this many steps (`a` → `a.sc` → `a.sc.ss01`).
const MAX_PASSES: usize = 6;
/// A glyph standing for more characters than this is left alone.
const MAX_TEXT_CHARS: usize = 24;

/// What the glyphs of one font file that its character map leaves out stand for.
struct FontText {
    /// PostScript names the font may carry in a PDF (name IDs 6 and 25).
    names: Vec<String>,
    glyphs: HashMap<u32, String>,
}

#[derive(Default)]
struct Registry {
    seen: HashSet<(u64, u32)>,
    fonts: Vec<Arc<FontText>>,
}

static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

thread_local! {
    /// Fonts this thread has already handed to the registry, so the lock is taken once per font.
    static NOTED: RefCell<HashSet<(u64, u32)>> = RefCell::new(HashSet::new());
}

fn is_private_use(c: u32) -> bool {
    matches!(c, 0xE000..=0xF8FF | 0xF_0000..=0xF_FFFD | 0x10_0000..=0x10_FFFD)
}

/// Remembers `font` the first time it is painted.
pub(crate) fn note_font(font: &FontData) {
    let key = (font.data.id(), font.index);
    if !NOTED.with(|noted| noted.borrow_mut().insert(key)) {
        return;
    }
    {
        let mut registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
        if !registry
            .get_or_insert_with(Registry::default)
            .seen
            .insert(key)
        {
            return;
        }
    }
    // Read the font outside the lock: a large CJK font takes a few milliseconds.
    let Some(text) = analyse(font.data.data(), font.index) else {
        return;
    };
    let mut registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    let registry = registry.get_or_insert_with(Registry::default);
    // The same file loaded again (a deck reopened) adds nothing.
    let known = registry
        .fonts
        .iter()
        .any(|have| have.names == text.names && have.glyphs == text.glyphs);
    if !known {
        registry.fonts.push(Arc::new(text));
    }
}

/// The characters glyph `glyph` of the font a PDF calls `pdf_font_name` stands for, when the
/// font's character map does not say. `None` when no painted font matches the name, or when
/// two fonts of that name disagree.
pub(crate) fn text_for(pdf_font_name: &str, glyph: u32) -> Option<String> {
    // A subset is tagged `ABCDEF+Name`.
    let name = match pdf_font_name.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.bytes().all(|b| b.is_ascii_uppercase()) => rest,
        _ => pdf_font_name,
    };
    let registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    let registry = registry.as_ref()?;
    // A variable font's instance is named `Base_opsz…_wght…` or `Base-Style`; the longest base
    // name that fits is the font.
    let fit = |font: &FontText| {
        font.names
            .iter()
            .filter(|base| {
                name.strip_prefix(base.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['_', '-']))
            })
            .map(String::len)
            .max()
    };
    let best = registry.fonts.iter().filter_map(|font| fit(font)).max()?;
    let mut found: Option<&String> = None;
    for font in registry.fonts.iter().filter(|font| fit(font) == Some(best)) {
        if let Some(text) = font.glyphs.get(&glyph) {
            match found {
                Some(other) if other != text => return None,
                _ => found = Some(text),
            }
        }
    }
    found.cloned()
}

/// Follows the font's substitutions backwards from every glyph its character map leaves out
/// (or gives only a private-use code) to the characters it stands for.
fn analyse(data: &[u8], index: u32) -> Option<FontText> {
    let font = FontRef::from_index(data, index).ok()?;
    let gsub = font.gsub().ok()?;

    // Glyphs the character map covers, with the lowest character for each.
    let mut mapped: HashMap<u32, u32> = HashMap::new();
    for (ch, glyph) in font.charmap().mappings() {
        if is_private_use(ch) || ch == 0 {
            continue;
        }
        mapped
            .entry(glyph.to_u32())
            .and_modify(|have| *have = (*have).min(ch))
            .or_insert(ch);
    }

    let mut singles: Vec<(u32, u32)> = Vec::new();
    let mut ligatures: Vec<(Vec<u32>, u32)> = Vec::new();
    let lookups = gsub.lookup_list().ok()?;
    for lookup in lookups.lookups().iter().flatten() {
        let Ok(subtables) = lookup.subtables() else {
            continue;
        };
        match subtables {
            SubstitutionSubtables::Single(tables) => {
                for table in tables.iter().flatten() {
                    match table {
                        SingleSubst::Format1(t) => {
                            let Ok(coverage) = t.coverage() else { continue };
                            let delta = i32::from(t.delta_glyph_id());
                            for from in coverage.iter() {
                                let from = from.to_u32();
                                let to = (from as i32 + delta).rem_euclid(65536) as u32;
                                singles.push((from, to));
                            }
                        }
                        SingleSubst::Format2(t) => {
                            let Ok(coverage) = t.coverage() else { continue };
                            for (from, to) in coverage.iter().zip(t.substitute_glyph_ids()) {
                                singles.push((from.to_u32(), GlyphId::from(to.get()).to_u32()));
                            }
                        }
                        _ => {}
                    }
                }
            }
            SubstitutionSubtables::Alternate(tables) => {
                for table in tables.iter().flatten() {
                    let AlternateSubst::Format1(t) = table else {
                        continue;
                    };
                    let Ok(coverage) = t.coverage() else { continue };
                    for (from, set) in coverage.iter().zip(t.alternate_sets().iter()) {
                        let Ok(set) = set else { continue };
                        for to in set.alternate_glyph_ids() {
                            singles.push((from.to_u32(), GlyphId::from(to.get()).to_u32()));
                        }
                    }
                }
            }
            SubstitutionSubtables::Ligature(tables) => {
                for table in tables.iter().flatten() {
                    let LigatureSubst::Format1(t) = table else {
                        continue;
                    };
                    let Ok(coverage) = t.coverage() else { continue };
                    for (first, set) in coverage.iter().zip(t.ligature_sets().iter()) {
                        let Ok(set) = set else { continue };
                        for ligature in set.ligatures().iter().flatten() {
                            let mut parts = vec![first.to_u32()];
                            parts.extend(
                                ligature
                                    .component_glyph_ids()
                                    .iter()
                                    .map(|g| GlyphId::from(g.get()).to_u32()),
                            );
                            let to = GlyphId::from(ligature.ligature_glyph()).to_u32();
                            ligatures.push((parts, to));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let mut derived: HashMap<u32, String> = HashMap::new();
    let text_of = |glyph: u32, derived: &HashMap<u32, String>| -> Option<String> {
        match mapped.get(&glyph) {
            Some(&ch) => char::from_u32(ch).map(String::from),
            None => derived.get(&glyph).cloned(),
        }
    };
    for _ in 0..MAX_PASSES {
        let mut grew = false;
        for &(from, to) in &singles {
            if mapped.contains_key(&to) || derived.contains_key(&to) {
                continue;
            }
            if let Some(text) = text_of(from, &derived) {
                derived.insert(to, text);
                grew = true;
            }
        }
        for (parts, to) in &ligatures {
            if mapped.contains_key(to) || derived.contains_key(to) {
                continue;
            }
            let text: Option<String> = parts.iter().map(|&g| text_of(g, &derived)).collect();
            if let Some(text) = text.filter(|t| t.chars().count() <= MAX_TEXT_CHARS) {
                derived.insert(*to, text);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    if derived.is_empty() {
        return None;
    }

    let mut names: Vec<String> = Vec::new();
    for id in [
        StringId::POSTSCRIPT_NAME,
        StringId::VARIATIONS_POSTSCRIPT_NAME_PREFIX,
    ] {
        for name in font.localized_strings(id) {
            let name: String = name.chars().collect();
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    if names.is_empty() {
        return None;
    }
    Some(FontText {
        names,
        glyphs: derived,
    })
}

/// Passes every drawing command on to `inner`, noting each font on the way.
pub(crate) struct NotingFonts<P>(pub P);

impl<P: PaintScene> RenderContext for NotingFonts<P> {
    fn try_register_custom_resource(
        &mut self,
        resource: Box<dyn std::any::Any>,
    ) -> Result<anyrender::ResourceId, anyrender::RegisterResourceError> {
        self.0.try_register_custom_resource(resource)
    }

    fn unregister_resource(&mut self, resource_id: anyrender::ResourceId) {
        self.0.unregister_resource(resource_id);
    }

    fn renderer_specific_context(&self) -> Option<Box<dyn std::any::Any>> {
        self.0.renderer_specific_context()
    }
}

impl<P: PaintScene> PaintScene for NotingFonts<P> {
    fn reset(&mut self) {
        self.0.reset();
    }

    fn push_layer(
        &mut self,
        fill: Fill,
        blend: impl Into<BlendMode>,
        alpha: f32,
        transform: Affine,
        clip: &impl Shape,
        filter: Option<Arc<Filter>>,
        backdrop_filter: Option<Arc<Filter>>,
    ) {
        self.0
            .push_layer(fill, blend, alpha, transform, clip, filter, backdrop_filter);
    }

    fn push_clip_layer(&mut self, fill: Fill, transform: Affine, clip: &impl Shape) {
        self.0.push_clip_layer(fill, transform, clip);
    }

    fn push_mask_layer(
        &mut self,
        fill: Fill,
        mode: MaskMode,
        transform: Affine,
        clip: &impl Shape,
    ) {
        self.0.push_mask_layer(fill, mode, transform, clip);
    }

    fn pop_layer(&mut self) {
        self.0.pop_layer();
    }

    fn stroke<'a>(
        &mut self,
        style: &Stroke,
        transform: Affine,
        brush: impl Into<PaintRef<'a>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
        anti_aliasing: AntiAliasing,
    ) {
        self.0.stroke(
            style,
            transform,
            brush,
            brush_transform,
            shape,
            anti_aliasing,
        );
    }

    fn fill<'a>(
        &mut self,
        style: Fill,
        transform: Affine,
        brush: impl Into<PaintRef<'a>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
        anti_aliasing: AntiAliasing,
    ) {
        self.0.fill(
            style,
            transform,
            brush,
            brush_transform,
            shape,
            anti_aliasing,
        );
    }

    fn draw_glyphs<'a, 's: 'a>(
        &'s mut self,
        font: &'a FontData,
        font_size: f32,
        pixel_snap: GlyphPixelSnap,
        normalized_coords: &'a [NormalizedCoord],
        embolden: Vec2,
        style: impl Into<StyleRef<'a>>,
        brush: impl Into<PaintRef<'a>>,
        brush_alpha: f32,
        transform: Affine,
        glyph_transform: Option<Affine>,
        glyphs: impl Iterator<Item = Glyph> + Clone,
        anti_aliasing: AntiAliasing,
    ) {
        note_font(font);
        self.0.draw_glyphs(
            font,
            font_size,
            pixel_snap,
            normalized_coords,
            embolden,
            style,
            brush,
            brush_alpha,
            transform,
            glyph_transform,
            glyphs,
            anti_aliasing,
        );
    }

    fn draw_box_shadow(
        &mut self,
        transform: Affine,
        box_shape: &NonUniformRoundedRect,
        offset: Vec2,
        spread: f64,
        std_dev: f64,
        color: Color,
        kind: BoxShadowKind,
    ) {
        self.0
            .draw_box_shadow(transform, box_shape, offset, spread, std_dev, color, kind);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subset_tag_and_a_variable_instance_suffix_still_name_the_font() {
        let font = Arc::new(FontText {
            names: vec!["GlyphTextTest-Regular".into()],
            glyphs: HashMap::from([(7, "-".to_string())]),
        });
        REGISTRY
            .lock()
            .unwrap()
            .get_or_insert_with(Registry::default)
            .fonts
            .push(font);
        assert_eq!(text_for("GlyphTextTest-Regular", 7).as_deref(), Some("-"));
        assert_eq!(
            text_for("AAAAAA+GlyphTextTest-Regular_opsz1FFFD2_wght", 7).as_deref(),
            Some("-")
        );
        assert_eq!(text_for("AAAAAA+GlyphTextTest-Regular", 8), None);
        assert_eq!(text_for("AAAAAA+GlyphTextTest-RegularItalic", 7), None);
        assert_eq!(text_for("AAAAAA+OtherFont", 7), None);
    }
}
