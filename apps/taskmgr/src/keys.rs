//! Keyboard navigation for tables: Arrow keys, PageUp/PageDown, Home/End, and type-ahead.

use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListNav<'a> {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Prefix(&'a str),
}

/// Pure logic for table keyboard navigation: takes the row count `n`, current `cursor`,
/// navigation command, and name accessor for type-ahead matching.
/// Returns the new selected row index, or None if no movement was made.
pub fn list_keys_pure(
    n: usize,
    cursor: Option<usize>,
    nav: ListNav<'_>,
    names: impl Fn(usize) -> String,
) -> Option<usize> {
    if n == 0 {
        return None;
    }
    match nav {
        ListNav::Up => Some(cursor.map_or(0, |c| c.saturating_sub(1))),
        ListNav::Down => Some(cursor.map_or(0, |c| (c + 1).min(n - 1))),
        ListNav::PageUp => Some(cursor.map_or(0, |c| c.saturating_sub(20))),
        ListNav::PageDown => Some(cursor.map_or(0, |c| (c + 20).min(n - 1))),
        ListNav::Home => Some(0),
        ListNav::End => Some(n - 1),
        ListNav::Prefix(prefix) => {
            if prefix.is_empty() {
                return None;
            }
            let prefix_lower = prefix.to_lowercase();
            // One letter steps to the next match; more letters refine the current one, as Windows lists do.
            let next = prefix.chars().nth(1).is_none();
            let start = cursor.map_or(0, |c| if next { (c + 1) % n } else { c.min(n - 1) });
            for step in 0..n {
                let i = (start + step) % n;
                if names(i).to_lowercase().starts_with(&prefix_lower) {
                    return Some(i);
                }
            }
            None
        }
    }
}

#[derive(Clone, Default)]
struct TypeAhead {
    prefix: String,
    last_typed: Option<Instant>,
}

/// Keyboard navigation for every table, unless a text field or a dialog has the keys.
pub fn list_keys(ui: &egui::Ui, n: usize, cursor: Option<usize>, names: impl Fn(usize) -> String) -> Option<usize> {
    if n == 0 || !crate::dialogs::page_has_keys(ui.ctx()) {
        return None;
    }

    let id = egui::Id::new("taskmgr_list_keys_typeahead");

    if ui.input(|i| i.pointer.any_click()) {
        clear_typeahead(ui, id);
    }

    if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
        clear_typeahead(ui, id);
        return list_keys_pure(n, cursor, ListNav::Up, names);
    }
    if ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
        clear_typeahead(ui, id);
        return list_keys_pure(n, cursor, ListNav::Down, names);
    }
    if ui.input(|i| i.key_pressed(egui::Key::PageUp)) {
        clear_typeahead(ui, id);
        return list_keys_pure(n, cursor, ListNav::PageUp, names);
    }
    if ui.input(|i| i.key_pressed(egui::Key::PageDown)) {
        clear_typeahead(ui, id);
        return list_keys_pure(n, cursor, ListNav::PageDown, names);
    }
    if ui.input(|i| i.key_pressed(egui::Key::Home)) {
        clear_typeahead(ui, id);
        return list_keys_pure(n, cursor, ListNav::Home, names);
    }
    if ui.input(|i| i.key_pressed(egui::Key::End)) {
        clear_typeahead(ui, id);
        return list_keys_pure(n, cursor, ListNav::End, names);
    }

    // Type-ahead: collect typed alphanumeric characters
    let mut typed = String::new();
    ui.input(|i| {
        if !i.modifiers.ctrl && !i.modifiers.alt && !i.modifiers.command {
            for ev in &i.events {
                if let egui::Event::Text(t) = ev {
                    for ch in t.chars() {
                        if ch.is_alphanumeric() {
                            typed.push(ch);
                        }
                    }
                }
            }
        }
    });

    if typed.is_empty() {
        return None;
    }

    let prefix = ui.data_mut(|d| {
        let state = d.get_temp_mut_or_default::<TypeAhead>(id);
        let now = Instant::now();
        if let Some(last) = state.last_typed
            && now.duration_since(last) > Duration::from_millis(900)
        {
            state.prefix.clear();
        }
        state.prefix.push_str(&typed);
        state.last_typed = Some(now);
        state.prefix.clone()
    });

    list_keys_pure(n, cursor, ListNav::Prefix(&prefix), names)
}

/// Whether Delete was pressed for the row that is highlighted on the screen. After a stall, the clicks
/// and keys of all that time arrive in one frame, and then Delete does nothing: the pages see it
/// before they see the click, and would end what was selected before. That frame highlights the new
/// row, and the next Delete is for it.
pub fn delete_pressed(ui: &egui::Ui) -> bool {
    crate::dialogs::page_has_keys(ui.ctx())
        && ui.input(|i| i.key_pressed(egui::Key::Delete) && !i.pointer.any_down() && !i.events.iter().any(may_select))
}

/// Input that can select another row.
fn may_select(ev: &egui::Event) -> bool {
    use egui::{Event, Key};
    match ev {
        Event::PointerButton { .. } => true,
        Event::Key { key, pressed, .. } => {
            let moves = [Key::ArrowUp, Key::ArrowDown, Key::PageUp, Key::PageDown, Key::Home, Key::End];
            *pressed && moves.contains(key)
        }
        Event::Text(t) => t.chars().any(char::is_alphanumeric),
        _ => false,
    }
}

/// Lets go of the selection when its row isn't in the table (`cursor`: where it is): searched away,
/// folded away or gone. The commands and Delete act on the selected row, and must never reach one
/// that isn't in view.
pub fn keep_in_view<T>(ui: &egui::Ui, selected: &mut Option<T>, cursor: Option<usize>) {
    if cursor.is_none() && selected.take().is_some() {
        // The commands are already drawn: once more, without it.
        ui.ctx().request_repaint();
    }
}

fn clear_typeahead(ui: &egui::Ui, id: egui::Id) {
    ui.data_mut(|d| {
        d.remove_temp::<TypeAhead>(id);
    });
}

/// Draws one frame of a page without a screen.
#[cfg(test)]
pub fn test_frame(ctx: &egui::Context, events: Vec<egui::Event>, draw: impl FnMut(&mut egui::Ui)) {
    let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 660.0)));
    ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, draw).drop_without_applying_deltas();
}

/// What a key press sends.
#[cfg(test)]
pub fn test_key(key: egui::Key) -> egui::Event {
    egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }
}

/// Draws a page twice without a screen, as the app does between two clicks; `keys` are pressed in
/// the first frame.
#[cfg(test)]
pub fn test_frames(ctx: &egui::Context, keys: &[egui::Key], mut draw: impl FnMut(&mut egui::Ui)) {
    for keys in [keys, &[]] {
        test_frame(ctx, keys.iter().copied().map(test_key).collect(), &mut draw);
    }
}

/// Selects the row of `first` with a click, right-clicks that of `second`, and presses Delete twice:
/// with the menu open, and after Esc. Returns what was selected and the message on the status line
/// each time. Nothing may be selected yet. Before that, the app stalls while the user clicks `second`
/// and presses Delete: that must end neither.
#[cfg(test)]
pub fn test_right_click_then_delete<P>(
    ctx: &egui::Context,
    page: &mut P,
    (first, second): (u32, u32),
    draw: impl Fn(&mut P, &mut egui::Ui),
    state: impl Fn(&P) -> (Option<u32>, Option<String>),
) -> [(Option<u32>, Option<String>); 2] {
    use egui::{Event, Key, Modifiers, PointerButton, Pos2, pos2};

    let click = |page: &mut P, pos: Pos2, button: PointerButton| {
        let press = |pressed| Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE };
        for events in [vec![Event::PointerMoved(pos)], vec![press(true)], vec![press(false)], vec![]] {
            test_frame(ctx, events, |ui| draw(page, ui));
        }
    };
    // Upwards, so that both rows are found before a click reaches the header.
    let mut at = [None; 2];
    for y in (40..200).rev().step_by(6) {
        let pos = pos2(40.0, y as f32);
        click(page, pos, PointerButton::Primary);
        for (at, pid) in at.iter_mut().zip([first, second]) {
            if at.is_none() && state(page).0 == Some(pid) {
                *at = Some(pos);
            }
        }
        if at.iter().all(Option::is_some) {
            break;
        }
    }
    let [Some(first_at), Some(second_at)] = at else { panic!("rows not found: {at:?}") };
    click(page, first_at, PointerButton::Primary);
    assert_eq!(state(page), (Some(first), None));
    let press = |pressed| Event::PointerButton {
        pos: second_at,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let stalled = vec![Event::PointerMoved(second_at), press(true), press(false), test_key(Key::Delete)];
    test_frame(ctx, stalled, |ui| draw(page, ui));
    test_frame(ctx, vec![], |ui| draw(page, ui));
    assert_eq!(state(page), (Some(second), None), "a click and Delete in one frame");
    click(page, first_at, PointerButton::Primary);
    click(page, second_at, PointerButton::Secondary);
    assert!(egui::Popup::is_any_open(ctx), "the menu is open");
    test_frames(ctx, &[Key::Delete], |ui| draw(page, ui));
    let with_menu = state(page);
    test_frames(ctx, &[Key::Escape], |ui| draw(page, ui));
    assert!(!egui::Popup::is_any_open(ctx), "Esc closes the menu");
    test_frames(ctx, &[Key::Delete], |ui| draw(page, ui));
    [with_menu, state(page)]
}

/// A context with the app's fonts and styles, which the pages need.
#[cfg(test)]
pub fn test_context() -> egui::Context {
    let ctx = egui::Context::default();
    ui_common::theme::setup(&ctx, ui_common::theme::Theme::Light);
    ctx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_waits_for_a_frame_that_selects_nothing() {
        use egui::{Event, Key};
        let (ctx, mut pressed) = (egui::Context::default(), false);
        let mut press = |mut events: Vec<Event>| {
            events.push(test_key(Key::Delete));
            test_frame(&ctx, events, |ui| pressed = delete_pressed(ui));
            test_frame(&ctx, vec![], |_| {});
            pressed
        };
        assert!(press(vec![]));
        assert!(press(vec![Event::PointerMoved(egui::pos2(9.0, 9.0))]));
        assert!(!press(vec![test_key(Key::ArrowDown)]));
        assert!(!press(vec![Event::Text("n".into())]));
    }

    #[test]
    fn pure_empty() {
        assert_eq!(list_keys_pure(0, None, ListNav::Down, |_| String::new()), None);
        assert_eq!(list_keys_pure(0, Some(0), ListNav::Up, |_| String::new()), None);
        assert_eq!(list_keys_pure(0, None, ListNav::Prefix("a"), |_| String::new()), None);
    }

    #[test]
    fn pure_arrows() {
        let names = |_| String::new();
        assert_eq!(list_keys_pure(3, None, ListNav::Down, names), Some(0));
        assert_eq!(list_keys_pure(3, Some(0), ListNav::Down, names), Some(1));
        assert_eq!(list_keys_pure(3, Some(2), ListNav::Down, names), Some(2));
        assert_eq!(list_keys_pure(3, Some(2), ListNav::Up, names), Some(1));
        assert_eq!(list_keys_pure(3, Some(0), ListNav::Up, names), Some(0));
        assert_eq!(list_keys_pure(3, None, ListNav::Up, names), Some(0));
    }

    #[test]
    fn pure_page_keys() {
        let names = |_| String::new();
        assert_eq!(list_keys_pure(50, Some(5), ListNav::PageDown, names), Some(25));
        assert_eq!(list_keys_pure(50, Some(40), ListNav::PageDown, names), Some(49));
        assert_eq!(list_keys_pure(50, Some(25), ListNav::PageUp, names), Some(5));
        assert_eq!(list_keys_pure(50, Some(10), ListNav::PageUp, names), Some(0));
    }

    #[test]
    fn pure_home_end() {
        let names = |_| String::new();
        assert_eq!(list_keys_pure(50, Some(25), ListNav::Home, names), Some(0));
        assert_eq!(list_keys_pure(50, Some(25), ListNav::End, names), Some(49));
    }

    #[test]
    fn pure_type_ahead() {
        let list = ["Calculator", "Chrome", "Command Prompt", "Edge", "Explorer"];
        let names = |i: usize| list[i].to_string();

        // From None, typing "c" jumps to first matching row after start (index 0)
        assert_eq!(list_keys_pure(list.len(), None, ListNav::Prefix("c"), names), Some(0));
        // From row 0 (Calculator), typing "c" wraps to Chrome (1)
        assert_eq!(list_keys_pure(list.len(), Some(0), ListNav::Prefix("c"), names), Some(1));
        // From row 1 (Chrome), typing "c" moves to Command Prompt (2)
        assert_eq!(list_keys_pure(list.len(), Some(1), ListNav::Prefix("c"), names), Some(2));
        // Multi-character prefix "ch" jumps to Chrome
        assert_eq!(list_keys_pure(list.len(), Some(0), ListNav::Prefix("ch"), names), Some(1));
        // Typing on from Chrome keeps it while it still matches
        assert_eq!(list_keys_pure(list.len(), Some(1), ListNav::Prefix("chr"), names), Some(1));
        // Multi-character prefix "ed" jumps to Edge
        assert_eq!(list_keys_pure(list.len(), Some(0), ListNav::Prefix("ed"), names), Some(3));
        // Non-matching prefix returns None
        assert_eq!(list_keys_pure(list.len(), Some(0), ListNav::Prefix("xyz"), names), None);
    }
}
