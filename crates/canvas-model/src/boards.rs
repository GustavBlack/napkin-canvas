//! The boards this machine has opened, and where each one is.
//!
//! A board lives where its artboards live: a folder of `.html` files, with the board itself
//! (card positions, notes, media) in `<folder>/.canvas-data`. Nothing kept track of which
//! folders those were, so a board opened last week could only be found again by remembering
//! its path. Every `napkin open` and `napkin serve` now notes the folder in one small file,
//! `~/.napkin/boards.json` (`NAPKIN_HOME` moves it), which `napkin boards` and the app's board
//! menu read back. [`find_boards`] finds the ones made before the list existed.
//!
//! The list only points at folders. Taking a board off it never touches the folder.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::presence::now_ms;
use crate::store::Store;
use crate::types::CardKind;

/// The folder a board keeps its data in, inside the folder of artboards.
pub const DATA_DIR_NAME: &str = ".canvas-data";
/// Boards remembered; the ones opened longest ago are dropped past this.
pub const BOARDS_REMEMBERED: usize = 200;

/// One board on the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardRecord {
    /// The folder of artboards, or the data folder of a server run without one.
    pub folder: PathBuf,
    /// Where the board's data is: `<folder>/.canvas-data` unless it was opened with another.
    pub data_dir: PathBuf,
    /// The project the folder's artboards are mirrored onto.
    pub project: String,
    /// When it was last opened, in Unix milliseconds. For a board found by [`find_boards`]
    /// and never opened since, when it was last changed.
    pub opened_ms: u64,
    /// How many times it has been opened.
    #[serde(default)]
    pub opens: u32,
}

impl BoardRecord {
    /// What to call the board: its folder's name.
    pub fn name(&self) -> String {
        let folder = if self.folder.file_name().is_some_and(|n| n == DATA_DIR_NAME) {
            self.folder.parent().unwrap_or(&self.folder)
        } else {
            &self.folder
        };
        folder.file_name().map_or_else(
            || folder.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        )
    }

    /// Whether the data is somewhere other than `<folder>/.canvas-data`.
    pub fn has_custom_data_dir(&self) -> bool {
        self.data_dir != self.folder.join(DATA_DIR_NAME) && self.data_dir != self.folder
    }
}

#[derive(Default, Serialize, Deserialize)]
struct ListFile {
    #[serde(default)]
    boards: Vec<BoardRecord>,
}

/// The list file. Reading never fails: a missing or damaged file is an empty list.
#[derive(Debug, Clone)]
pub struct BoardList {
    file: PathBuf,
}

impl BoardList {
    /// The list kept in `home` (`<home>/boards.json`).
    pub fn at(home: impl Into<PathBuf>) -> Self {
        Self {
            file: home.into().join("boards.json"),
        }
    }

    /// This user's list: in `NAPKIN_HOME` when that is set, else `~/.napkin`. `None` when
    /// there is no home folder to keep it in.
    pub fn for_user() -> Option<Self> {
        let home = match std::env::var_os("NAPKIN_HOME").filter(|v| !v.is_empty()) {
            Some(home) => PathBuf::from(home),
            None => home_dir()?.join(".napkin"),
        };
        Some(Self::at(home))
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    /// The folder the list is kept in, for other files that go with it.
    pub fn home(&self) -> &Path {
        self.file.parent().unwrap_or(Path::new("."))
    }

    /// Every board on the list, the most recently opened first.
    pub fn records(&self) -> Vec<BoardRecord> {
        let mut boards = self.read().boards;
        boards.sort_by(|a, b| b.opened_ms.cmp(&a.opened_ms));
        boards
    }

    /// Notes that `folder` was opened just now.
    pub fn note_opened(&self, folder: &Path, data_dir: &Path, project: &str) -> io::Result<()> {
        self.change(|boards| {
            let opens = take(boards, folder).map_or(0, |old| old.opens);
            boards.push(BoardRecord {
                folder: folder.to_path_buf(),
                data_dir: data_dir.to_path_buf(),
                project: project.to_owned(),
                opened_ms: now_ms(),
                opens: opens.saturating_add(1),
            });
            true
        })
        .map(|_| ())
    }

    /// Adds a board found on disk, dated by its last change. Returns whether it was new.
    pub fn add_found(&self, folder: &Path) -> io::Result<bool> {
        self.change(|boards| {
            if boards.iter().any(|b| b.folder == folder) {
                return false;
            }
            let data_dir = folder.join(DATA_DIR_NAME);
            let projects = projects_in(&data_dir);
            let project = if projects.iter().any(|p| p == "default") {
                "default".to_owned()
            } else {
                projects
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "default".to_owned())
            };
            let opened_ms = changed_ms(&data_dir, &project).unwrap_or(0);
            boards.push(BoardRecord {
                folder: folder.to_path_buf(),
                data_dir,
                project,
                opened_ms,
                opens: 0,
            });
            true
        })
    }

    /// Takes `folder` off the list. Returns whether it was on it.
    pub fn forget(&self, folder: &Path) -> io::Result<bool> {
        self.change(|boards| take(boards, folder).is_some())
    }

    /// Takes every board whose folder is gone off the list, and returns those folders.
    pub fn forget_missing(&self) -> io::Result<Vec<PathBuf>> {
        let mut gone = Vec::new();
        self.change(|boards| {
            boards.retain(|b| {
                let there = b.folder.is_dir();
                if !there {
                    gone.push(b.folder.clone());
                }
                there
            });
            !gone.is_empty()
        })?;
        Ok(gone)
    }

    fn read(&self) -> ListFile {
        fs::read(&self.file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Reads the list, applies `change` and writes it back when `change` returns true.
    /// Two apps starting at once take turns.
    fn change(&self, change: impl FnOnce(&mut Vec<BoardRecord>) -> bool) -> io::Result<bool> {
        let home = self.home();
        fs::create_dir_all(home)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(home.join("boards.lock"))?;
        lock.lock()?;

        let mut list = self.read();
        if !change(&mut list.boards) {
            return Ok(false);
        }
        list.boards.sort_by(|a, b| b.opened_ms.cmp(&a.opened_ms));
        list.boards.truncate(BOARDS_REMEMBERED);

        let tmp = home.join(format!("boards.json.{}.tmp", uuid::Uuid::new_v4().simple()));
        let written = (|| -> io::Result<()> {
            let mut out = fs::File::create(&tmp)?;
            serde_json::to_writer_pretty(&mut out, &list)?;
            out.write_all(b"\n")?;
            out.sync_all()?;
            fs::rename(&tmp, &self.file)
        })();
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written.map(|()| true)
    }
}

fn take(boards: &mut Vec<BoardRecord>, folder: &Path) -> Option<BoardRecord> {
    let at = boards.iter().position(|b| b.folder == folder)?;
    Some(boards.remove(at))
}

/// A board on the list, with what is in it right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardSummary {
    pub record: BoardRecord,
    pub name: String,
    /// Whether the folder is still there.
    pub exists: bool,
    /// The folder is there but its board file cannot be read, so the counts are unknown.
    pub unreadable: bool,
    pub artboards: usize,
    /// Everything on the board: artboards, notes, images, drawings.
    pub cards: usize,
    /// Every project in the data folder, for a board that has more than its own.
    pub projects: Vec<String>,
    /// When the board was last saved.
    pub changed_ms: Option<u64>,
}

impl BoardSummary {
    /// One line about the board: `58 artboards · opened 2 hours ago`.
    pub fn detail(&self, now_ms: u64) -> String {
        if !self.exists {
            return "folder is gone".to_owned();
        }
        if self.unreadable {
            return "cannot be read".to_owned();
        }
        let count = match (self.artboards, self.cards) {
            (0, 0) => "empty".to_owned(),
            (0, 1) => "1 card".to_owned(),
            (0, cards) => format!("{cards} cards"),
            (1, _) => "1 artboard".to_owned(),
            (artboards, _) => format!("{artboards} artboards"),
        };
        // A board found on disk and never opened since is dated by its last change.
        let verb = if self.record.opens == 0 {
            "changed"
        } else {
            "opened"
        };
        format!("{count} · {verb} {}", ago(self.record.opened_ms, now_ms))
    }
}

/// Looks at what `record` points to. Reads the board file; changes nothing.
pub fn summarize(record: BoardRecord) -> BoardSummary {
    let exists = record.folder.is_dir();
    let read = exists.then(|| Store::new(record.data_dir.clone()).get(&record.project));
    let unreadable = matches!(read, Some(Err(_)));
    let board = read.and_then(Result::ok);
    let (artboards, cards) = board.map_or((0, 0), |board| {
        let artboards = board
            .cards
            .iter()
            .filter(|c| c.kind == CardKind::Artboard)
            .count();
        (artboards, board.cards.len())
    });
    BoardSummary {
        name: record.name(),
        exists,
        unreadable,
        artboards,
        cards,
        projects: projects_in(&record.data_dir),
        changed_ms: changed_ms(&record.data_dir, &record.project),
        record,
    }
}

/// The projects kept in a data folder, by name.
fn projects_in(data_dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(data_dir.join("projects"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().join("board.json").is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

fn changed_ms(data_dir: &Path, project: &str) -> Option<u64> {
    let file = data_dir.join("projects").join(project).join("board.json");
    let modified = fs::metadata(file).ok()?.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    u64::try_from(since.as_millis()).ok()
}

/// Folders skipped by [`find_boards`] wherever they are: nobody keeps a deck in them, and
/// they are where most of a disk's files are.
const NEVER_SEARCHED: &[&str] = &["node_modules", "target", "Library", "Applications"];

/// Every folder under `root`, at most `max_depth` folders down, that holds a board (has a
/// `.canvas-data/projects` folder). Hidden folders and links are not followed.
pub fn find_boards(root: &Path, max_depth: usize) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth_left: usize, found: &mut Vec<PathBuf>) {
        if dir.join(DATA_DIR_NAME).join("projects").is_dir() {
            found.push(dir.to_path_buf());
        }
        if depth_left == 0 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || NEVER_SEARCHED.contains(&name.as_ref()) {
                continue;
            }
            // `file_type` does not follow links, so a link to a folder is not a folder here.
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                walk(&entry.path(), depth_left - 1, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(root, max_depth, &mut found);
    found.sort();
    found
}

/// Where new boards go unless another place is chosen: `~/Napkin`.
pub fn new_boards_dir() -> Option<PathBuf> {
    Some(home_dir()?.join("Napkin"))
}

/// Why a new board cannot be made as the folder `name` in `place`, or `None` when it can.
pub fn new_board_problem(place: &Path, name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return Some("Give the board a name.".to_owned());
    }
    if name.contains(['/', ':', '\0']) {
        return Some("A name cannot contain / or :".to_owned());
    }
    if name.starts_with('.') {
        return Some("A name that starts with a dot would make a hidden folder.".to_owned());
    }
    if name.len() > 200 {
        return Some("That name is too long.".to_owned());
    }
    place
        .join(name)
        .exists()
        .then(|| format!("There is already a folder called {name} here."))
}

/// `name`, or `name 2`, `name 3`, ... : the first that is not taken in `place`.
pub fn free_board_name(place: &Path, name: &str) -> String {
    std::iter::once(name.to_owned())
        .chain((2..).map(|n| format!("{name} {n}")))
        .find(|candidate| !place.join(candidate).exists())
        .unwrap_or_else(|| name.to_owned())
}

/// The user's home folder.
pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// `path` as a person would write it: `~/Documents/deck` for a folder in their home.
pub fn display_path(path: &Path) -> String {
    match home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// How long ago `then_ms` was, seen from `now_ms`: `just now`, `5 min ago`, `yesterday`,
/// `3 weeks ago`.
pub fn ago(then_ms: u64, now_ms: u64) -> String {
    let plural = |n: u64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    let minutes = now_ms.saturating_sub(then_ms) / 60_000;
    let (hours, days) = (minutes / 60, minutes / 1440);
    match () {
        () if minutes < 1 => "just now".to_owned(),
        () if minutes < 60 => format!("{minutes} min ago"),
        () if hours < 24 => plural(hours, "hour"),
        () if days == 1 => "yesterday".to_owned(),
        () if days < 14 => plural(days, "day"),
        () if days < 60 => plural(days / 7, "week"),
        () if days < 730 => plural(days / 30, "month"),
        () => plural(days / 365, "year"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Board, CardAddInput};

    /// A scratch folder removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("napkin-boards-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            // Compare paths as the system reports them (`/private/var/...` on macOS).
            Self(path.canonicalize().unwrap())
        }

        /// A folder with a saved board of `artboards` artboards and one note.
        fn board(&self, rel: &str, artboards: usize) -> PathBuf {
            let folder = self.0.join(rel);
            fs::create_dir_all(&folder).unwrap();
            let mut board = Board::default();
            for kind in std::iter::repeat_n(CardKind::Artboard, artboards).chain([CardKind::Note]) {
                board.add_card(CardAddInput::new(kind), None).unwrap();
            }
            Store::new(folder.join(DATA_DIR_NAME))
                .save("default", &board)
                .unwrap();
            folder
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_board_opened_last_comes_first_and_keeps_count() {
        let scratch = Scratch::new();
        let list = BoardList::at(scratch.0.join("home"));
        assert_eq!(list.records(), Vec::new());

        let (deck, pitch) = (scratch.board("deck", 3), scratch.board("pitch", 1));
        for folder in [&deck, &pitch, &deck] {
            list.note_opened(folder, &folder.join(DATA_DIR_NAME), "default")
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(3));
        }

        let records = list.records();
        assert_eq!(
            records
                .iter()
                .map(|r| (r.name(), r.opens))
                .collect::<Vec<_>>(),
            [("deck".to_owned(), 2), ("pitch".to_owned(), 1)]
        );
        assert!(!records[0].has_custom_data_dir());

        let summary = summarize(records[0].clone());
        assert!(summary.exists);
        assert_eq!((summary.artboards, summary.cards), (3, 4));
        assert_eq!(summary.projects, ["default"]);
        assert!(summary.changed_ms.is_some());
        let now = summary.record.opened_ms + 3 * 3_600_000;
        assert_eq!(summary.detail(now), "3 artboards · opened 3 hours ago");
    }

    #[test]
    fn a_board_whose_folder_is_gone_is_listed_until_it_is_forgotten() {
        let scratch = Scratch::new();
        let list = BoardList::at(scratch.0.join("home"));
        let (kept, gone) = (scratch.board("kept", 1), scratch.board("gone", 1));
        for folder in [&kept, &gone] {
            list.note_opened(folder, &folder.join(DATA_DIR_NAME), "default")
                .unwrap();
        }
        fs::remove_dir_all(&gone).unwrap();

        let missing: Vec<_> = list
            .records()
            .into_iter()
            .map(summarize)
            .filter(|s| !s.exists)
            .collect();
        assert_eq!(missing.len(), 1);
        assert_eq!((missing[0].artboards, missing[0].cards), (0, 0));
        assert_eq!(missing[0].detail(0), "folder is gone");

        assert_eq!(list.forget_missing().unwrap(), [gone.clone()]);
        assert_eq!(list.forget_missing().unwrap(), Vec::<PathBuf>::new());
        assert!(list.forget(&kept).unwrap());
        assert!(!list.forget(&kept).unwrap());
        assert_eq!(list.records(), Vec::new());
        assert!(
            kept.is_dir(),
            "forgetting a board must leave its folder alone"
        );
    }

    #[test]
    fn boards_made_before_the_list_are_found_on_disk() {
        let scratch = Scratch::new();
        let deck = scratch.board("work/client/deck", 2);
        let nested = scratch.board("work/client/deck/appendix", 1);
        scratch.board("work/.hidden/deck", 1);
        scratch.board("work/node_modules/pkg", 1);
        scratch.board("a/b/c/d/too-deep", 1);
        fs::create_dir_all(scratch.0.join("work/not-a-board/.canvas-data")).unwrap();

        assert_eq!(find_boards(&scratch.0, 4), [deck.clone(), nested.clone()]);

        let list = BoardList::at(scratch.0.join("home"));
        assert!(list.add_found(&deck).unwrap());
        assert!(!list.add_found(&deck).unwrap());
        let record = &list.records()[0];
        assert_eq!((record.opens, record.project.as_str()), (0, "default"));
        assert!(record.opened_ms > 0, "dated by the board's last change");
        let found = summarize(record.clone());
        assert_eq!(
            found.detail(record.opened_ms + 86_400_000),
            "2 artboards · changed yesterday"
        );

        // Opening it afterwards counts as the first time.
        list.note_opened(&deck, &deck.join(DATA_DIR_NAME), "default")
            .unwrap();
        assert_eq!(list.records()[0].opens, 1);
    }

    #[test]
    fn a_board_that_cannot_be_read_is_not_called_empty() {
        let scratch = Scratch::new();
        let list = BoardList::at(scratch.0.join("home"));
        let deck = scratch.board("deck", 2);
        list.note_opened(&deck, &deck.join(DATA_DIR_NAME), "default")
            .unwrap();
        fs::write(
            deck.join(DATA_DIR_NAME).join("projects/default/board.json"),
            b"{ not json",
        )
        .unwrap();
        let summary = summarize(list.records().remove(0));
        assert!(summary.exists && summary.unreadable);
        assert_eq!(summary.detail(now_ms()), "cannot be read");
    }

    #[test]
    fn a_new_board_needs_a_name_that_makes_a_new_visible_folder() {
        let scratch = Scratch::new();
        let place = scratch.0.join("Napkin");
        assert_eq!(free_board_name(&place, "Untitled"), "Untitled");
        for taken in ["Untitled", "Untitled 2"] {
            fs::create_dir_all(place.join(taken)).unwrap();
        }
        assert_eq!(free_board_name(&place, "Untitled"), "Untitled 3");
        for good in ["Untitled 3", "Осенний каталог", "v1.2", "  padded  "] {
            assert_eq!(new_board_problem(&place, good), None, "{good}");
        }
        for bad in ["", "   ", "a/b", "..", ".hidden", "a:b", "Untitled"] {
            assert!(new_board_problem(&place, bad).is_some(), "{bad:?}");
        }
    }

    #[test]
    fn a_damaged_list_is_started_again() {
        let scratch = Scratch::new();
        let list = BoardList::at(&scratch.0);
        fs::write(list.file(), b"{ not json").unwrap();
        assert_eq!(list.records(), Vec::new());
        let deck = scratch.board("deck", 1);
        list.note_opened(&deck, &deck.join(DATA_DIR_NAME), "default")
            .unwrap();
        assert_eq!(list.records().len(), 1);
    }

    #[test]
    fn a_server_run_without_a_folder_is_named_after_where_its_data_is() {
        let record = BoardRecord {
            folder: PathBuf::from("/srv/team/.canvas-data"),
            data_dir: PathBuf::from("/srv/team/.canvas-data"),
            project: "default".into(),
            opened_ms: 0,
            opens: 1,
        };
        assert_eq!(record.name(), "team");
        assert!(!record.has_custom_data_dir());
    }

    #[test]
    fn times_read_the_way_people_say_them() {
        const MIN: u64 = 60_000;
        const DAY: u64 = 1440 * MIN;
        let now = 1_000 * DAY;
        for (before, said) in [
            (20_000, "just now"),
            (5 * MIN, "5 min ago"),
            (60 * MIN, "1 hour ago"),
            (23 * 60 * MIN, "23 hours ago"),
            (DAY, "yesterday"),
            (3 * DAY, "3 days ago"),
            (20 * DAY, "2 weeks ago"),
            (90 * DAY, "3 months ago"),
            (800 * DAY, "2 years ago"),
        ] {
            assert_eq!(ago(now - before, now), said);
        }
        assert_eq!(ago(now + DAY, now), "just now", "a clock set back");
    }
}
