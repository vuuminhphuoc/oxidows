//! Keys for the selected files, and a stall. When the app can't answer for a moment, the clicks and
//! keys of all that time arrive in one frame, and the keys are handled before the clicks. Delete would
//! then take the file selected before the click. So these keys do nothing in a frame that holds any
//! other click or key: it only selects, and the next press is for what the user sees selected.

use eframe::egui::{Event, InputState, Key};

/// What the status bar says about a key that did nothing.
pub const IGNORED: &str = "Nothing was done: clicks and keys came in together. Check the selection, then try again";

#[derive(PartialEq)]
enum Input {
    Click,
    Key(Key),
    Text,
}

/// The clicks and keys of one frame, a repeated one once.
pub struct Inputs {
    seen: Vec<Input>,
    /// The left button is down: the click it may become hasn't selected anything yet.
    held: bool,
}

impl Inputs {
    /// To be read before any key is taken out of `i`.
    pub fn of(i: &InputState) -> Self {
        let mut seen = Vec::new();
        for ev in &i.events {
            let input = match ev {
                Event::PointerButton { .. } => Input::Click,
                Event::Key { key, pressed: true, .. } if !is_modifier(*key) => Input::Key(*key),
                // These come in place of the key press, or beside it.
                Event::Copy => Input::Key(Key::C),
                Event::Cut => Input::Key(Key::X),
                Event::Paste(_) => Input::Key(Key::V),
                // Some keyboards type a letter with AltGr; the shortcuts with Ctrl+Alt are not text.
                Event::Text(_) if !i.modifiers.command && !i.modifiers.alt => Input::Text,
                _ => continue,
            };
            if !seen.contains(&input) {
                seen.push(input);
            }
        }
        Self { seen, held: i.pointer.primary_down() }
    }

    /// Whether a key of this frame is for what the screen shows as selected.
    pub fn one_key(&self) -> bool {
        !self.held && self.seen.len() <= 1
    }

    /// The same for Ctrl+V, which is read from the keyboard itself and may have no event.
    pub fn only_paste(&self) -> bool {
        !self.held && self.seen.iter().all(|s| *s == Input::Key(Key::V))
    }

    /// Takes out the commands that act on files, unless one key is all there was. `true` when some
    /// were taken out. What only selects or goes elsewhere stays.
    pub fn keep_safe(&self, commands: &mut Vec<&'static str>) -> bool {
        if self.one_key() {
            return false;
        }
        let before = commands.len();
        commands.retain(|c| matches!(*c, "all" | "none" | "back" | "newwin" | "switch" | "typeahead"));
        commands.len() < before
    }
}

fn is_modifier(key: Key) -> bool {
    use Key::{AltLeft, AltRight, ControlLeft, ControlRight, ShiftLeft, ShiftRight, SuperLeft, SuperRight};
    [ShiftLeft, ShiftRight, ControlLeft, ControlRight, AltLeft, AltRight, SuperLeft, SuperRight].contains(&key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Context, Modifiers, PointerButton, RawInput, pos2};

    fn key(key: Key) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }
    }

    fn button(pressed: bool) -> Event {
        let pos = pos2(20.0, 20.0);
        Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
    }

    /// Runs the frames and reads the last one.
    fn last(frames: Vec<Vec<Event>>) -> Inputs {
        let ctx = Context::default();
        let mut inputs = None;
        for events in frames {
            ctx.begin_pass(RawInput { events, ..Default::default() });
            inputs = Some(ctx.input(Inputs::of));
            ctx.end_pass().textures_delta.clear();
        }
        inputs.expect("a frame")
    }

    #[test]
    fn a_key_alone_acts() {
        for alone in [
            vec![key(Key::Delete)],
            // Held down, and with its modifier.
            vec![key(Key::Delete), key(Key::Delete)],
            vec![key(Key::ShiftLeft), key(Key::Delete)],
            vec![Event::PointerMoved(pos2(5.0, 5.0)), key(Key::Delete)],
            // Ctrl+Shift+C may come as both.
            vec![Event::Copy, key(Key::C)],
            vec![Event::Cut],
        ] {
            assert!(last(vec![alone.clone()]).one_key(), "{alone:?}");
        }
        // The click was in an earlier frame, so it has selected its file.
        let inputs = last(vec![vec![button(true)], vec![button(false)], vec![key(Key::Delete)]]);
        assert!(inputs.one_key());
        let mut commands = vec!["delete"];
        assert!(!inputs.keep_safe(&mut commands));
        assert_eq!(commands, ["delete"]);
    }

    #[test]
    fn a_key_with_a_click_or_another_key_only_selects() {
        for stalled in [
            vec![vec![button(true), button(false), key(Key::Delete)]],
            vec![vec![key(Key::Delete), button(true), button(false)]],
            vec![vec![button(true)], vec![button(false), key(Key::Delete)]],
            vec![vec![button(true)], vec![key(Key::Delete)]],
            vec![vec![key(Key::ArrowDown), key(Key::Delete)]],
            vec![vec![Event::Text("n".into()), key(Key::Delete)]],
            vec![vec![key(Key::F2), key(Key::Delete)]],
            vec![vec![button(true), button(false), Event::Cut]],
        ] {
            let inputs = last(stalled.clone());
            assert!(!inputs.one_key(), "{stalled:?}");
            let mut commands = vec!["all", "nuke", "delete", "open", "rename", "cut", "copy", "undo", "typeahead"];
            assert!(inputs.keep_safe(&mut commands));
            assert_eq!(commands, ["all", "typeahead"]);
        }
    }

    #[test]
    fn paste_needs_its_folder_on_the_screen() {
        assert!(last(vec![vec![]]).only_paste());
        assert!(last(vec![vec![Event::Paste("x".into())]]).only_paste());
        assert!(!last(vec![vec![button(true), button(false)]]).only_paste());
        assert!(!last(vec![vec![Event::Cut, Event::Paste("x".into())]]).only_paste());
    }
}
