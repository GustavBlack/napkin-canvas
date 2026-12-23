//! The pictures on the home screen: a board's first artboards, drawn from their files and kept
//! as one small PNG per board in `<napkin home>/previews`, so the next start shows them at once.
//!
//! They are kept beside the boards list, not in the boards' own folders: looking at the home
//! screen writes nothing into anyone's project, a folder that cannot be written still gets a
//! picture, and a board whose folder is gone keeps the last one it had.
//!
//! Next to each PNG a small JSON file names every file the picture was made from (the artboards
//! and the stylesheets, fonts and images they load) with its size and time of change. The
//! picture is made again when any of them, or the choice of artboards, is different.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use canvas_html::ArtboardDoc;
use canvas_model::{BoardRecord, Store};
use canvas_render::home::HOME_PREVIEW_ASPECT;
use canvas_render::{encode_png, rasterize_region, record_artboard_picture, write_bytes_atomic};
use serde::{Deserialize, Serialize};
use skia_safe::{
    BlurStyle, ClipOp, Color4f, Data, Image, MaskFilter, Paint, PaintStyle, RRect, Rect, surfaces,
};

use crate::AppError;
use crate::edit_mode::{deck_order, resolve_source_path};

/// Artboards shown in one picture.
const SHOWN: usize = 4;
/// Pixel size of a picture: a card is about 340 points wide, on a 2x display.
const SIZE: (i32, i32) = (720, (720.0 / HOME_PREVIEW_ASPECT) as i32);
const PADDING: f32 = 36.0;
const GAP: f32 = 24.0;
/// An artboard taller than this many times its width shows its top.
const TALLEST: f32 = 1.3;
/// Raise it when pictures are drawn differently, to have old ones made again.
const VERSION: u32 = 2;

/// A file a picture was made from, as it was then. No `size` means it was not there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stamp {
    path: PathBuf,
    size: Option<u64>,
    changed_ns: u128,
}

impl Stamp {
    fn of(path: PathBuf) -> Self {
        let meta = fs::metadata(&path).ok();
        let changed = meta.as_ref().and_then(|m| m.modified().ok());
        Self {
            size: meta.map(|m| m.len()),
            changed_ns: changed
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos()),
            path,
        }
    }

    fn holds(&self) -> bool {
        *self == Self::of(self.path.clone())
    }
}

/// An artboard in a picture: its file and the size it is laid out at.
type Source = (PathBuf, [u32; 2]);

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Recipe {
    version: u32,
    artboards: Vec<Source>,
    files: Vec<Stamp>,
}

/// What [`Previews::update`] found.
#[derive(Debug)]
pub(crate) enum Update {
    /// The picture kept is still right.
    Same,
    New(Image),
    /// The board has no artboard to show.
    Blank,
}

/// The folder of pictures.
#[derive(Debug, Clone)]
pub(crate) struct Previews {
    dir: PathBuf,
}

impl Previews {
    pub(crate) fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// File name, without extension, of a board's picture. The same folder opened as another
    /// project, or with its data elsewhere, is another board.
    fn key(record: &BoardRecord) -> String {
        let id = format!(
            "{}\n{}\n{}",
            record.folder.display(),
            record.data_dir.display(),
            record.project
        );
        canvas_watch::sha256_hex(id.as_bytes())[..32].to_owned()
    }

    fn files(&self, record: &BoardRecord) -> (PathBuf, PathBuf) {
        let key = Self::key(record);
        (
            self.dir.join(format!("{key}.png")),
            self.dir.join(format!("{key}.json")),
        )
    }

    /// The picture made last time, whether or not the board has changed since.
    pub(crate) fn cached(&self, record: &BoardRecord) -> Option<Image> {
        let bytes = fs::read(self.files(record).0).ok()?;
        // Decoded here, on the caller's thread, not by the first frame that draws it.
        Image::from_encoded(Data::new_copy(&bytes))?.make_raster_image(None, None)
    }

    /// Draws the board's picture again if what it was made from has changed.
    pub(crate) fn update(&self, record: &BoardRecord) -> Result<Update, AppError> {
        if !record.folder.is_dir() {
            return Ok(Update::Same);
        }
        let artboards = first_artboards(record)?;
        let (png, json) = self.files(record);
        if artboards.is_empty() {
            let _ = fs::remove_file(png);
            let _ = fs::remove_file(json);
            return Ok(Update::Blank);
        }
        let kept: Option<Recipe> = fs::read(&json)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        if png.is_file()
            && kept.is_some_and(|kept| {
                kept.version == VERSION
                    && kept.artboards == artboards
                    && kept.files.iter().all(Stamp::holds)
            })
        {
            return Ok(Update::Same);
        }
        let (image, files) = draw(&artboards)?;
        let recipe = Recipe {
            version: VERSION,
            artboards,
            files,
        };
        // A picture that cannot be kept is still shown; it is made again next time.
        if let Err(error) = self.keep(&png, &json, &image, &recipe) {
            tracing::debug!(%error, file = %png.display(), "board picture not kept");
        }
        Ok(Update::New(image))
    }

    fn keep(
        &self,
        png: &Path,
        json: &Path,
        image: &Image,
        recipe: &Recipe,
    ) -> Result<(), AppError> {
        fs::create_dir_all(&self.dir).map_err(|source| AppError::Io {
            path: self.dir.clone(),
            source,
        })?;
        // The recipe goes last: a picture without a matching one is made again.
        let _ = fs::remove_file(json);
        write_bytes_atomic(png, &encode_png(image)?)?;
        let recipe = serde_json::to_vec(recipe).unwrap_or_default();
        write_bytes_atomic(json, &recipe)?;
        Ok(())
    }

    /// Deletes the pictures of boards that are not among `records`.
    pub(crate) fn tidy(&self, records: &[BoardRecord]) {
        let keys: HashSet<String> = records.iter().map(Self::key).collect();
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let ours = path
                .extension()
                .is_some_and(|ext| ext == "png" || ext == "json");
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let is_key = stem.len() == 32 && stem.bytes().all(|b| b.is_ascii_hexdigit());
            if ours && is_key && !keys.contains(stem) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// The board's first artboards that are there to draw, in deck order.
fn first_artboards(record: &BoardRecord) -> Result<Vec<Source>, AppError> {
    let board = Store::new(record.data_dir.clone()).get(&record.project)?;
    Ok(deck_order(&board)
        .iter()
        .filter_map(|id| board.card(id))
        .filter_map(|card| {
            let path = resolve_source_path(card.html_path.as_deref()?, &record.folder)?;
            path.is_file().then(|| (path, card.viewport_or_default()))
        })
        .take(SHOWN)
        .collect())
}

/// Where artboards of these sizes go: all of one height, in one row or two, whichever shows
/// them larger, as a block in the middle of the picture. On whole pixels.
fn arrange(sizes: &[(f32, f32)]) -> Vec<Rect> {
    let (w, h) = (SIZE.0 as f32, SIZE.1 as f32);
    let (inner_w, inner_h) = (w - PADDING * 2.0, h - PADDING * 2.0);
    let aspects: Vec<f32> = sizes.iter().map(|(w, h)| w / h).collect();
    // The height every artboard gets in rows of `columns`.
    let height = |columns: usize| {
        let rows = aspects.len().div_ceil(columns) as f32;
        aspects
            .chunks(columns)
            .map(|row| (inner_w - GAP * (row.len() as f32 - 1.0)) / row.iter().sum::<f32>())
            .fold((inner_h - GAP * (rows - 1.0)) / rows, f32::min)
    };
    let count = aspects.len();
    let (one_row, two_rows) = (count.max(1), count.div_ceil(2).max(1));
    // Two rows only when that is clearly larger: side by side reads as a sequence.
    let columns = if height(two_rows) > height(one_row) * 1.15 {
        two_rows
    } else {
        one_row
    };
    let each = height(columns).floor().max(1.0);
    let width = |row: &[f32]| {
        row.iter().map(|a| (a * each).floor().max(1.0)).sum::<f32>()
            + GAP * (row.len() as f32 - 1.0)
    };
    let block_w = aspects.chunks(columns).map(width).fold(0.0, f32::max);
    let rows = count.div_ceil(columns) as f32;
    let mut y = ((h - each * rows - GAP * (rows - 1.0)) / 2.0).round();
    let mut places = Vec::with_capacity(count);
    for row in aspects.chunks(columns) {
        let mut x = ((w - block_w) / 2.0).round();
        for aspect in row {
            let place = Rect::from_xywh(x, y, (aspect * each).floor().max(1.0), each);
            x = place.right + GAP;
            places.push(place);
        }
        y += each + GAP;
    }
    places
}

/// Draws the artboards on a transparent ground, so that one picture suits both themes, and
/// returns it with every file that went into it.
fn draw(artboards: &[Source]) -> Result<(Image, Vec<Stamp>), AppError> {
    let failed = || {
        AppError::Render(canvas_render::RenderError::Surface {
            width: SIZE.0,
            height: SIZE.1,
        })
    };
    let mut surface = surfaces::raster_n32_premul(SIZE).ok_or_else(failed)?;
    let canvas = surface.canvas();
    let mut files: Vec<Stamp> = Vec::new();
    let mut note = |path: PathBuf| {
        if !files.iter().any(|stamp| stamp.path == path) {
            files.push(Stamp::of(path));
        }
    };
    let sizes: Vec<(f32, f32)> = artboards
        .iter()
        .map(|(_, [w, h])| {
            let (w, h) = (w.max(&1), h.max(&1));
            (*w as f32, (*h as f32).min(*w as f32 * TALLEST))
        })
        .collect();
    for (((path, viewport), &(w, h)), at) in artboards.iter().zip(&sizes).zip(arrange(&sizes)) {
        // Noted before it is read: a file saved meanwhile then counts as changed.
        note(path.clone());
        let mut doc = match ArtboardDoc::from_file(path, *viewport, 1.0) {
            Ok(doc) => doc,
            Err(error) => {
                tracing::debug!(%error, "artboard left out of the board's picture");
                continue;
            }
        };
        doc.loaded_assets.iter().cloned().for_each(&mut note);
        // One that is not there yet may be written later.
        doc.missing_files().into_iter().for_each(&mut note);
        let picture = record_artboard_picture(&mut doc)?;
        // Drawn at twice the size and halved, which keeps small text and photos smooth.
        let size = (at.width() as i32 * 2, at.height() as i32 * 2);
        let Some(image) = rasterize_region(&picture, Rect::from_wh(w, h), size) else {
            continue;
        };
        let rr = RRect::new_rect_xy(at, 5.0, 5.0);
        let mut shadow = Paint::new(Color4f::new(0.0, 0.0, 0.0, 0.22), None);
        shadow.set_anti_alias(true);
        shadow.set_mask_filter(MaskFilter::blur(BlurStyle::Normal, 6.0, false));
        let mut dropped = rr;
        dropped.offset((0.0, 3.0));
        canvas.draw_rrect(dropped, &shadow);
        canvas.save();
        canvas.clip_rrect(rr, ClipOp::Intersect, true);
        let mut paint = Paint::default();
        paint.set_anti_alias(true);
        canvas.draw_image_rect_with_sampling_options(
            &image,
            None,
            at,
            skia_safe::SamplingOptions::from(skia_safe::FilterMode::Linear),
            &paint,
        );
        canvas.restore();
        let mut edge = Paint::new(Color4f::new(0.5, 0.5, 0.5, 0.35), None);
        edge.set_anti_alias(true);
        edge.set_style(PaintStyle::Stroke);
        edge.set_stroke_width(1.0);
        canvas.draw_rrect(rr, &edge);
    }
    Ok((surface.image_snapshot(), files))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use canvas_model::{Board, CardAddInput, CardKind};

    /// A scratch folder removed on drop.
    pub(crate) struct Scratch(pub PathBuf);

    impl Scratch {
        pub(crate) fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("napkin-home-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(fs::canonicalize(dir).unwrap())
        }

        /// A copy of the first `count` slides of the example deck, saved as a board.
        pub(crate) fn deck(&self, name: &str, count: usize) -> BoardRecord {
            let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo-deck");
            let folder = self.0.join(name);
            fs::create_dir_all(&folder).unwrap();
            fs::copy(source.join("tokens.css"), folder.join("tokens.css")).unwrap();
            let mut board = Board::default();
            for slide in [
                "01-cover.html",
                "02-overview.html",
                "03-agents.html",
                "04-features.html",
            ]
            .into_iter()
            .take(count)
            {
                fs::copy(source.join(slide), folder.join(slide)).unwrap();
                let mut input = CardAddInput::new(CardKind::Artboard);
                input.html_path = Some(slide.to_owned());
                board.add_card(input, None).unwrap();
            }
            let data_dir = folder.join(".canvas-data");
            Store::new(data_dir.clone())
                .save("default", &board)
                .unwrap();
            BoardRecord {
                folder,
                data_dir,
                project: "default".into(),
                opened_ms: 1,
                opens: 1,
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn is_new(update: &Update) -> bool {
        matches!(update, Update::New(_))
    }

    #[test]
    fn a_picture_is_made_once_and_again_only_when_something_in_it_changes() {
        let scratch = Scratch::new();
        let previews = Previews::at(scratch.0.join("previews"));
        let deck = scratch.deck("deck", 3);
        assert!(previews.cached(&deck).is_none());
        let Update::New(image) = previews.update(&deck).unwrap() else {
            panic!("the first look draws the board");
        };
        assert_eq!((image.width(), image.height()), SIZE);
        let kept = previews.cached(&deck).expect("kept on disk");
        assert_eq!((kept.width(), kept.height()), SIZE);
        assert!(matches!(previews.update(&deck).unwrap(), Update::Same));

        // The shared stylesheet counts, though no artboard file was touched.
        let css = deck.folder.join("tokens.css");
        let text = fs::read_to_string(&css).unwrap();
        fs::write(&css, format!("{text}\nbody {{ opacity: .9 }}\n")).unwrap();
        assert!(is_new(&previews.update(&deck).unwrap()));
        assert!(matches!(previews.update(&deck).unwrap(), Update::Same));

        // So does an artboard that is gone.
        fs::remove_file(deck.folder.join("01-cover.html")).unwrap();
        assert!(is_new(&previews.update(&deck).unwrap()));
        assert!(matches!(previews.update(&deck).unwrap(), Update::Same));

        // Nothing was written into the board's own folder.
        let mut inside: Vec<String> = fs::read_dir(&deck.folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        inside.sort();
        assert_eq!(
            inside,
            [
                ".canvas-data",
                "02-overview.html",
                "03-agents.html",
                "tokens.css"
            ]
        );
    }

    #[test]
    fn a_stylesheet_written_after_the_artboard_changes_the_picture() {
        let scratch = Scratch::new();
        let previews = Previews::at(scratch.0.join("previews"));
        let deck = scratch.deck("Осенний каталог 2", 1);
        let css = deck.folder.join("tokens.css");
        let text = fs::read_to_string(&css).unwrap();
        fs::remove_file(&css).unwrap();
        assert!(is_new(&previews.update(&deck).unwrap()));
        assert!(matches!(previews.update(&deck).unwrap(), Update::Same));
        fs::write(&css, text).unwrap();
        assert!(is_new(&previews.update(&deck).unwrap()));
    }

    #[test]
    fn a_board_whose_folder_is_gone_keeps_its_last_picture() {
        let scratch = Scratch::new();
        let previews = Previews::at(scratch.0.join("previews"));
        let deck = scratch.deck("deck", 1);
        previews.update(&deck).unwrap();
        fs::remove_dir_all(&deck.folder).unwrap();
        assert!(matches!(previews.update(&deck).unwrap(), Update::Same));
        assert!(previews.cached(&deck).is_some());
    }

    #[test]
    fn a_board_without_artboards_has_no_picture() {
        let scratch = Scratch::new();
        let previews = Previews::at(scratch.0.join("previews"));
        let deck = scratch.deck("deck", 0);
        assert!(matches!(previews.update(&deck).unwrap(), Update::Blank));
        assert!(previews.cached(&deck).is_none());
    }

    #[test]
    fn each_board_has_a_picture_of_its_own_until_it_leaves_the_list() {
        let scratch = Scratch::new();
        let previews = Previews::at(scratch.0.join("previews"));
        let (one, two) = (scratch.deck("one", 1), scratch.deck("two", 1));
        let mut other_project = one.clone();
        other_project.project = "draft".into();
        assert_ne!(Previews::key(&one), Previews::key(&two));
        assert_ne!(Previews::key(&one), Previews::key(&other_project));

        previews.update(&one).unwrap();
        previews.update(&two).unwrap();
        fs::write(previews.dir.join("notes.png"), b"not ours").unwrap();
        previews.tidy(std::slice::from_ref(&two));
        assert!(previews.cached(&one).is_none());
        assert!(previews.cached(&two).is_some());
        assert!(previews.dir.join("notes.png").is_file());
    }

    #[test]
    fn artboards_stay_apart_and_inside_the_picture_at_their_proportions() {
        let (slide, phone, page) = ((1920.0, 1080.0), (390.0, 507.0), (1440.0, 1872.0));
        for sizes in [
            vec![slide],
            vec![page],
            vec![slide; 2],
            vec![slide; 3],
            vec![slide; 4],
            vec![phone; 3],
            vec![phone; 4],
            vec![slide, phone, page, (3000.0, 200.0)],
        ] {
            let places = arrange(&sizes);
            assert_eq!(places.len(), sizes.len());
            for (i, (place, (w, h))) in places.iter().zip(&sizes).enumerate() {
                assert!(place.left() >= PADDING - 1.0 && place.top() >= PADDING - 1.0);
                assert!(place.right() <= SIZE.0 as f32 - PADDING + 1.0, "{sizes:?}");
                assert!(place.bottom() <= SIZE.1 as f32 - PADDING + 1.0, "{sizes:?}");
                assert!((place.width() - place.height() * w / h).abs() <= 1.0);
                for other in &places[..i] {
                    assert!(!Rect::intersects(place, *other));
                }
            }
        }
        // Four slides make two rows; phones stand in one.
        let rows = |sizes: &[(f32, f32)]| {
            let mut tops: Vec<i32> = arrange(sizes).iter().map(|r| r.top() as i32).collect();
            tops.dedup();
            tops.len()
        };
        assert_eq!((rows(&[slide; 4]), rows(&[slide; 2])), (2, 1));
        assert_eq!((rows(&[phone; 4]), rows(&[phone; 3])), (1, 1));
    }
}
