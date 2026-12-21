//! What the board menu shows and does: where the open board is saved, and the other boards
//! this machine has opened ([`canvas_model::boards`]), each one click from a window of its own.

use std::path::Path;
use std::process::{Command, Stdio};

use canvas_model::boards::{self, BoardList, BoardRecord};
use canvas_render::{BoardsMenu, BoardsMenuRow, HUD_BOARDS_ROWS, ThemeMode};

/// The menu as drawn, with the board each of its rows stands for.
#[derive(Debug)]
pub(crate) struct OpenMenu {
    pub menu: BoardsMenu,
    pub others: Vec<BoardRecord>,
}

/// What the window calls its board: the folder's name, and the project when the folder is
/// mirrored onto one that is not the usual `default`.
pub(crate) fn board_name(workspace: &Path, project: &str) -> String {
    let folder = workspace.file_name().map_or_else(
        || workspace.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    if project == "default" {
        folder
    } else {
        format!("{folder} · {project}")
    }
}

/// Reads the list for the menu of the window showing `workspace`. Boards whose folder is
/// gone are left out: there is nothing to open.
pub(crate) fn load(
    workspace: &Path,
    server_url: &str,
    list: Option<&BoardList>,
    now_ms: u64,
) -> OpenMenu {
    let mut others: Vec<BoardRecord> = list
        .map_or_else(Vec::new, BoardList::records)
        .into_iter()
        .filter(|board| board.folder != workspace && board.folder.is_dir())
        .collect();
    let more = others.len().saturating_sub(HUD_BOARDS_ROWS);
    others.truncate(HUD_BOARDS_ROWS);
    let rows = others
        .iter()
        .map(|board| {
            // Only the boards shown are read from disk.
            let summary = boards::summarize(board.clone());
            BoardsMenuRow {
                detail: summary.detail(now_ms),
                name: summary.name,
                folder: boards::display_path(&board.folder),
            }
        })
        .collect();
    OpenMenu {
        menu: BoardsMenu {
            folder: boards::display_path(workspace),
            server: server_url.to_owned(),
            others: rows,
            more,
        },
        others,
    }
}

/// The command that opens `board` in a window of its own, run from the program `exe`.
/// The new window's server takes any free port: this window keeps its own.
pub(crate) fn open_command(exe: &Path, board: &BoardRecord, theme: ThemeMode) -> Command {
    let mut command = Command::new(exe);
    command
        .arg("open")
        .arg(&board.folder)
        .args(["--port", "0", "--project", &board.project]);
    if board.has_custom_data_dir() {
        command.arg("--data-dir").arg(&board.data_dir);
    }
    command.arg(match theme {
        ThemeMode::Light => "--light",
        ThemeMode::Dark => "--dark",
    });
    command
        // A test driver's socket belongs to this window alone.
        .env_remove("NAPKIN_QA_SOCK")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// The command that shows `folder` in the system's file manager.
pub(crate) fn reveal_command(folder: &Path) -> Command {
    let mut command = if cfg!(target_os = "macos") {
        let mut open = Command::new("open");
        open.arg("-R");
        open
    } else {
        Command::new("xdg-open")
    };
    command
        .arg(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::path::PathBuf;

    #[test]
    fn a_board_is_called_after_its_folder() {
        assert_eq!(
            board_name(Path::new("/work/pitch deck"), "default"),
            "pitch deck"
        );
        assert_eq!(
            board_name(Path::new("/work/deck"), "draft-2"),
            "deck · draft-2"
        );
        assert_eq!(board_name(Path::new("/"), "default"), "/");
    }

    #[test]
    fn the_menu_lists_the_other_boards_that_are_still_there() {
        let scratch = std::env::temp_dir().join(format!("napkin-menu-{}", uuid::Uuid::new_v4()));
        let folders: Vec<PathBuf> = (0..HUD_BOARDS_ROWS + 3)
            .map(|i| scratch.join(format!("deck-{i}")))
            .collect();
        let list = BoardList::at(scratch.join("home"));
        for folder in &folders {
            std::fs::create_dir_all(folder).unwrap();
            list.note_opened(folder, &folder.join(".canvas-data"), "default")
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // The last one opened is the window's own; the one before it has since been deleted.
        let here = folders.last().unwrap();
        std::fs::remove_dir_all(&folders[HUD_BOARDS_ROWS + 1]).unwrap();

        let open = load(
            here,
            "http://127.0.0.1:4318",
            Some(&list),
            canvas_model::now_ms(),
        );
        assert_eq!(open.menu.folder, boards::display_path(here));
        assert_eq!(open.menu.server, "http://127.0.0.1:4318");
        let names: Vec<&str> = open
            .menu
            .others
            .iter()
            .map(|row| row.name.as_str())
            .collect();
        assert_eq!(
            names,
            ["deck-6", "deck-5", "deck-4", "deck-3", "deck-2", "deck-1"]
        );
        assert_eq!(open.menu.more, 1);
        assert_eq!(open.menu.others[0].detail, "empty · opened just now");
        assert_eq!(open.others.len(), open.menu.others.len());
        assert_eq!(open.others[0].folder, folders[6]);

        let alone = load(here, "", None, 0);
        assert_eq!((alone.menu.others.len(), alone.menu.more), (0, 0));
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn another_board_opens_in_its_own_window_on_a_free_port() {
        let mut board = BoardRecord {
            folder: PathBuf::from("/work/pitch deck"),
            data_dir: PathBuf::from("/work/pitch deck/.canvas-data"),
            project: "default".into(),
            opened_ms: 0,
            opens: 1,
        };
        let command = open_command(Path::new("/bin/napkin"), &board, ThemeMode::Light);
        assert_eq!(command.get_program(), "/bin/napkin");
        let args: Vec<&OsStr> = command.get_args().collect();
        assert_eq!(
            args,
            [
                "open",
                "/work/pitch deck",
                "--port",
                "0",
                "--project",
                "default",
                "--light"
            ]
        );
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == "NAPKIN_QA_SOCK" && value.is_none())
        );

        board.data_dir = PathBuf::from("/data/pitch");
        board.project = "draft".into();
        let command = open_command(Path::new("/bin/napkin"), &board, ThemeMode::Dark);
        let args: Vec<&OsStr> = command.get_args().collect();
        assert_eq!(
            args,
            [
                "open",
                "/work/pitch deck",
                "--port",
                "0",
                "--project",
                "draft",
                "--data-dir",
                "/data/pitch",
                "--dark"
            ]
        );
    }
}
