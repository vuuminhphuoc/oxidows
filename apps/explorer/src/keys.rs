//! Keys for the selected files, and a stall. When the app can't answer for a moment, the clicks and
//! keys of all that time arrive in one frame, and the keys are handled before the clicks. Delete would
//! then take the file selected before the click. So these keys do nothing in a frame that holds any
//! other click or key: it only selects, and the next press is for what the user sees selected.

use eframe::egui::{Event, InputState, Key, Modifiers, PointerButton};

/// What the status bar says about a key that did nothing.
pub const IGNORED: &str = "Nothing was done: clicks and keys came in together. Check the selection, then try again";

#[derive(PartialEq)]
enum Input {
    Click,
    /// With what was held at the press: a typed "d" and Ctrl+D are two different keys.
    Key(Key, Modifiers),
    Copy,
    Cut,
    Paste,
    Text,
}

/// What to remember of the keys from frame to frame.
#[derive(Default)]
pub struct Keyboard {
    /// Ctrl+V was down in the last frame.
    ctrl_v: bool,
    /// Keys that did nothing and are still held: their repeats must do nothing either.
    spent: Vec<Key>,
}

/// The clicks and keys of one frame, a repeated one once.
pub struct Inputs {
    seen: Vec<Input>,
    /// The left button is down: the click it may become hasn't selected anything yet.
    held: bool,
    /// Keys pressed and not let go.
    down: Vec<Key>,
    /// Holds the repeat of a key that did nothing.
    spent: bool,
    /// Ctrl+V went down in this frame and still is.
    pub paste_pressed: bool,
}

impl Keyboard {
    /// To be read once a frame, before any key is taken out of `i`. `ctrl_v`: both are down now, as
    /// the keyboard itself says.
    pub fn read(&mut self, i: &InputState, ctrl_v: bool) -> Inputs {
        let ctrl_v_was_down = std::mem::replace(&mut self.ctrl_v, ctrl_v);
        // egui has V as down only when it was typed, and Ctrl came after it.
        let paste_pressed = ctrl_v && !ctrl_v_was_down && !i.key_down(Key::V);
        let mut inputs =
            Inputs { seen: Vec::new(), held: i.pointer.primary_down(), down: Vec::new(), spent: false, paste_pressed };
        if paste_pressed {
            inputs.seen.push(Input::Paste);
        }
        let (mut ctrl_may_be_down, mut typed_v) = (false, false);
        for ev in &i.events {
            let (input, key) = match ev {
                Event::PointerButton { .. } => (Input::Click, None),
                // These come in place of the key press, or beside it.
                Event::Copy => (Input::Copy, Some(Key::C)),
                Event::Cut => (Input::Cut, Some(Key::X)),
                Event::Paste(_) => (Input::Paste, Some(Key::V)),
                // A shortcut with Ctrl has no text, so this is always something typed, whatever is
                // held by the end of the frame.
                Event::Text(_) => (Input::Text, None),
                Event::Key { key, pressed: true, repeat, modifiers, .. } if !is_modifier(*key) => {
                    if !repeat {
                        self.spent.retain(|k| k != key);
                    }
                    typed_v |= *key == Key::V;
                    let input = match key {
                        Key::C if modifiers.command => Input::Copy,
                        Key::X if modifiers.command => Input::Cut,
                        Key::V if modifiers.command => Input::Paste,
                        _ => Input::Key(*key, *modifiers),
                    };
                    (input, Some(*key))
                }
                Event::Key { key, pressed: false, modifiers, .. } => {
                    // Copy and Cut also come from other keys: Ctrl+Insert, Shift+Delete and keys of their own.
                    let also = match key {
                        Key::Insert | Key::Copy => Key::C,
                        Key::Delete | Key::Cut => Key::X,
                        _ => *key,
                    };
                    self.spent.retain(|k| k != key && *k != also);
                    inputs.down.retain(|k| k != key && *k != also);
                    // With files on the clipboard the press of Ctrl+V has no event, only its release.
                    let pasted = *key == Key::V && !typed_v && !ctrl_v_was_down;
                    if !pasted || !(modifiers.command || ctrl_may_be_down) {
                        continue;
                    }
                    (Input::Paste, None)
                }
                Event::ModifiersChanged(_) => {
                    ctrl_may_be_down = true;
                    continue;
                }
                Event::WindowFocused(false) => {
                    // The release goes to another window.
                    self.spent.clear();
                    inputs.down.clear();
                    continue;
                }
                _ => continue,
            };
            if let Some(key) = key {
                inputs.spent |= self.spent.contains(&key);
                if !inputs.down.contains(&key) {
                    inputs.down.push(key);
                }
            }
            if !inputs.seen.contains(&input) {
                inputs.seen.push(input);
            }
        }
        inputs
    }

    /// The keys of this frame did nothing.
    pub fn ignored(&mut self, inputs: &Inputs) {
        self.spent.clone_from(&inputs.down);
    }

    /// For a frame whose keys are not read: one may be let go in it.
    pub fn skip(&mut self) {
        self.spent.clear();
    }
}

impl Inputs {
    /// Whether a key of this frame is for what the screen shows as selected.
    pub fn one_key(&self) -> bool {
        !self.held && !self.spent && self.seen.len() <= 1
    }

    /// The same for Ctrl+V, which is read from the keyboard itself and may have no event.
    pub fn only_paste(&self) -> bool {
        !self.held && self.seen.iter().all(|s| *s == Input::Paste)
    }

    /// Whether a key was pressed that can act, so what was said about an earlier one is out of date.
    pub fn new_key(&self) -> bool {
        self.one_key()
            && match self.seen.first() {
                None | Some(Input::Click | Input::Text) => false,
                // Its repeats and its release are seen too.
                Some(Input::Paste) => self.paste_pressed,
                Some(Input::Key(..) | Input::Copy | Input::Cut) => true,
            }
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

/// What was held when the click was made. `i.modifiers` is what is held by the end of the frame: the
/// Ctrl of a later Ctrl+D would add the clicked file to the selection instead of choosing it alone.
pub fn click_modifiers(i: &InputState) -> Modifiers {
    let released = |ev: &Event| match ev {
        Event::PointerButton { button: PointerButton::Primary, pressed: false, modifiers, .. } => Some(*modifiers),
        _ => None,
    };
    i.events.iter().rev().find_map(released).unwrap_or(i.modifiers)
}

/// The same for Shift and the keys that move the selection.
pub fn move_shift(i: &InputState) -> bool {
    use Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, End, Home, PageDown, PageUp};
    let moves = [ArrowDown, ArrowLeft, ArrowRight, ArrowUp, End, Home, PageDown, PageUp];
    let pressed = |ev: &Event| match ev {
        Event::Key { key, pressed: true, modifiers, .. } if moves.contains(key) => Some(modifiers.shift),
        _ => None,
    };
    i.events.iter().rev().find_map(pressed).unwrap_or(i.modifiers.shift)
}

fn is_modifier(key: Key) -> bool {
    use Key::{AltLeft, AltRight, ControlLeft, ControlRight, ShiftLeft, ShiftRight, SuperLeft, SuperRight};
    [ShiftLeft, ShiftRight, ControlLeft, ControlRight, AltLeft, AltRight, SuperLeft, SuperRight].contains(&key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Context, RawInput, pos2};

    const CTRL: Modifiers = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };

    fn key(key: Key) -> Event {
        with(Modifiers::NONE, key)
    }

    fn with(modifiers: Modifiers, key: Key) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    fn released(key: Key) -> Event {
        with_release(Modifiers::NONE, key)
    }

    fn with_release(modifiers: Modifiers, key: Key) -> Event {
        Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers }
    }

    /// A letter as typed: the key and its text.
    fn typed(k: Key, text: &str) -> [Event; 2] {
        [key(k), Event::Text(text.into())]
    }

    fn button(pressed: bool) -> Event {
        let pos = pos2(20.0, 20.0);
        Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
    }

    /// Runs the frames and reads the last one.
    fn last(frames: Vec<Vec<Event>>) -> Inputs {
        all(frames.into_iter().map(|events| (events, false)).collect()).pop().expect("a frame")
    }

    /// Runs the frames, each with whether Ctrl+V is down, as the app does: a command that may not run
    /// is ignored.
    fn all(frames: Vec<(Vec<Event>, bool)>) -> Vec<Inputs> {
        let (ctx, mut keyboard) = (Context::default(), Keyboard::default());
        let mut run = |(events, ctrl_v): (Vec<Event>, bool)| {
            ctx.begin_pass(RawInput { events, ..Default::default() });
            let inputs = ctx.input(|i| keyboard.read(i, ctrl_v));
            ctx.end_pass().textures_delta.clear();
            if !inputs.one_key() {
                keyboard.ignored(&inputs);
            }
            inputs
        };
        frames.into_iter().map(&mut run).collect()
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
            vec![Event::Copy, with(CTRL | Modifiers::SHIFT, Key::C)],
            vec![Event::Cut],
            vec![Event::ModifiersChanged(CTRL), with(CTRL, Key::D), Event::ModifiersChanged(Modifiers::NONE)],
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
            vec![vec![with(Modifiers::SHIFT, Key::Delete), key(Key::Delete)]],
            // Ctrl+V with files on the clipboard leaves only the release.
            vec![vec![Event::ModifiersChanged(CTRL), released(Key::V), with(CTRL, Key::Z)]],
        ] {
            let inputs = last(stalled.clone());
            assert!(!inputs.one_key(), "{stalled:?}");
            let mut commands = vec!["all", "nuke", "delete", "open", "rename", "cut", "copy", "undo", "typeahead"];
            assert!(inputs.keep_safe(&mut commands));
            assert_eq!(commands, ["all", "typeahead"]);
        }
    }

    /// A letter typed to go to a file, then a shortcut with the same letter, Ctrl still held.
    #[test]
    fn a_typed_letter_and_its_shortcut_are_two_keys() {
        for (letter, text, shortcut) in [
            (Key::D, "d", with(CTRL, Key::D)),
            (Key::X, "x", Event::Cut),
            (Key::C, "c", Event::Copy),
            (Key::Z, "z", with(CTRL, Key::Z)),
            (Key::N, "n", with(CTRL, Key::D)),
        ] {
            let held = Event::ModifiersChanged(CTRL);
            let [press, text] = typed(letter, text);
            // The text may be missing, and the key may be one the app has no name for.
            for frame in [
                vec![press.clone(), text.clone(), held.clone(), shortcut.clone()],
                vec![press, held.clone(), shortcut.clone()],
                vec![text, held, shortcut],
            ] {
                let mut commands = vec!["typeahead", "delete", "cut", "copy", "undo"];
                assert!(last(vec![frame.clone()]).keep_safe(&mut commands), "{frame:?}");
                assert_eq!(commands, ["typeahead"]);
            }
        }
    }

    #[test]
    fn ctrl_v_still_down_counts_as_a_key() {
        let read = |events: Vec<Event>| all(vec![(events, true)]).pop().expect("a frame");
        assert!(read(vec![]).only_paste() && read(vec![]).one_key());
        assert!(read(vec![Event::Paste("x".into())]).only_paste());
        for other in [with(CTRL, Key::Z), key(Key::Delete), Event::Copy] {
            let inputs = read(vec![other]);
            assert!(!inputs.only_paste() && !inputs.one_key());
        }
        // Once per press. A skipped one says so until another key, not until it is let go.
        let held = all(vec![
            (vec![button(true), button(false)], true),
            (vec![Event::Paste("x".into())], true),
            (vec![released(Key::V)], false),
        ]);
        assert_eq!([true, false, false], [0, 1, 2].map(|n| held[n].paste_pressed));
        assert!(held.iter().all(|i| !i.new_key()));
    }

    /// Typing "v" and then a key, or Ctrl, before V is up again.
    #[test]
    fn a_typed_v_is_not_a_paste() {
        let [press, text] = typed(Key::V, "v");
        assert!(last(vec![vec![press.clone(), text.clone()], vec![released(Key::V), key(Key::Enter)]]).one_key());
        let frames = all(vec![(vec![press, text], false), (vec![Event::ModifiersChanged(CTRL)], true)]);
        assert!(!frames[1].paste_pressed);
        // The release after a paste that was done.
        let frames = all(vec![(vec![], true), (vec![with_release(CTRL, Key::V), with(CTRL, Key::Z)], false)]);
        assert!(frames[0].paste_pressed && frames[1].one_key());
    }

    /// Held down since the stall, an ignored key must not act on its next repeat.
    #[test]
    fn an_ignored_key_waits_for_its_release() {
        for press in [key(Key::Delete), with(CTRL, Key::D), Event::Cut] {
            let k = if let Event::Key { key, .. } = press { key } else { Key::X };
            let stalled = vec![button(true), button(false), press.clone()];
            assert!(!last(vec![stalled.clone(), vec![press.clone()], vec![press.clone()]]).one_key(), "{press:?}");
            assert!(!last(vec![stalled.clone(), vec![press.clone()]]).new_key());
            assert!(last(vec![stalled.clone(), vec![released(k)], vec![press.clone()]]).one_key());
            assert!(last(vec![stalled.clone(), vec![Event::WindowFocused(false)], vec![press.clone()]]).one_key());
            // Ctrl+Insert is a Copy too, and Ctrl+Shift+Delete a Cut.
            for (press, k) in [(Event::Copy, Key::Insert), (Event::Cut, Key::Delete)] {
                assert!(
                    last(vec![vec![button(true), button(false), press.clone()], vec![released(k)], vec![press]])
                        .one_key()
                );
            }
            // Let go within the stall.
            let mut whole = stalled;
            whole.push(released(k));
            assert!(last(vec![whole, vec![press]]).one_key());
        }
    }

    #[test]
    fn a_click_or_an_arrow_has_the_keys_held_at_its_time() {
        let ctx = Context::default();
        let read = |events: Vec<Event>| {
            ctx.begin_pass(RawInput { events, ..Default::default() });
            let found = ctx.input(|i| (click_modifiers(i), move_shift(i), i.modifiers));
            ctx.end_pass().textures_delta.clear();
            found
        };
        let (click, _, end) = read(vec![button(true), button(false), Event::ModifiersChanged(CTRL)]);
        assert_eq!((click, end), (Modifiers::NONE, CTRL));
        let (_, shift, end) = read(vec![key(Key::ArrowDown), Event::ModifiersChanged(Modifiers::SHIFT)]);
        assert!(!shift && end.shift);
        let (_, shift, _) =
            read(vec![with(Modifiers::SHIFT, Key::ArrowDown), Event::ModifiersChanged(Modifiers::NONE)]);
        assert!(shift);
    }

    #[test]
    fn only_a_key_that_can_act_is_news() {
        assert!(last(vec![vec![key(Key::Delete)]]).new_key());
        assert!(!last(vec![vec![]]).new_key());
        assert!(!last(vec![vec![button(false)]]).new_key());
        assert!(!last(vec![vec![button(true), button(false), key(Key::Delete)]]).new_key());
    }

    #[test]
    fn paste_needs_its_folder_on_the_screen() {
        assert!(last(vec![vec![]]).only_paste());
        assert!(last(vec![vec![Event::Paste("x".into())]]).only_paste());
        assert!(!last(vec![vec![button(true), button(false)]]).only_paste());
        assert!(!last(vec![vec![Event::Cut, Event::Paste("x".into())]]).only_paste());
    }
}
