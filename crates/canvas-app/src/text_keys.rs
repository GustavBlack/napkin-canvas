//! The keys that move through and delete text, the same in every text editor of the app:
//! artboard text, notes, and the home screen's fields.

use canvas_html::InlineTextEditor;
use winit::keyboard::NamedKey;

/// Whether [`edit`] does something with `key`.
pub(crate) fn is_edit_key(key: NamedKey) -> bool {
    matches!(
        key,
        NamedKey::Backspace
            | NamedKey::Delete
            | NamedKey::ArrowLeft
            | NamedKey::ArrowRight
            | NamedKey::ArrowUp
            | NamedKey::ArrowDown
            | NamedKey::Home
            | NamedKey::End
    )
}

/// Applies `key` with the macOS modifiers: Cmd goes to the end of the line, Alt by words,
/// Shift extends the selection.
pub(crate) fn edit(e: &mut InlineTextEditor, key: NamedKey, primary: bool, shift: bool, alt: bool) {
    match key {
        NamedKey::Backspace => {
            if e.selected_range().is_none() {
                if primary {
                    e.move_home(true);
                } else if alt {
                    e.move_word_left(true);
                }
            }
            if e.selected_range().is_some() {
                e.delete_selection();
            } else {
                e.backspace();
            }
        }
        NamedKey::Delete => {
            if e.selected_range().is_none() {
                if primary {
                    e.move_end(true);
                } else if alt {
                    e.move_word_right(true);
                }
            }
            if e.selected_range().is_some() {
                e.delete_selection();
            } else {
                e.delete_forward();
            }
        }
        NamedKey::ArrowLeft if primary => e.move_home(shift),
        NamedKey::ArrowLeft if alt => e.move_word_left(shift),
        NamedKey::ArrowLeft => e.move_left(shift),
        NamedKey::ArrowRight if primary => e.move_end(shift),
        NamedKey::ArrowRight if alt => e.move_word_right(shift),
        NamedKey::ArrowRight => e.move_right(shift),
        NamedKey::ArrowUp | NamedKey::Home => e.move_home(shift),
        NamedKey::ArrowDown | NamedKey::End => e.move_end(shift),
        _ => {}
    }
}
