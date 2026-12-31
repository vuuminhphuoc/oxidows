//! The columns the user can choose, on the five pages that offer it: how they are saved, and the
//! menu on the column headers.

use egui::Ui;

/// What always shows.
pub enum Fixed<C> {
    /// A column that can't be hidden.
    Column(C),
    /// The page draws it before the chosen ones. `key` leads the saved text, so that hiding every
    /// other column differs from a setting that isn't there.
    Lead { key: &'static str, title: &'static str },
}

pub trait TableColumn: Copy + PartialEq + 'static {
    const ALL: &'static [Self];
    const DEFAULT: &'static [Self];
    const FIXED: Fixed<Self>;
    /// Whether the saved order counts; otherwise the columns follow `ALL`.
    const KEEP_ORDER: bool = true;

    /// Its name in the settings file.
    fn key(self) -> &'static str;
    fn title(self) -> &'static str;
    /// Whether it holds figures, which stand at the right.
    fn right(self) -> bool {
        false
    }

    fn from_key(k: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.key() == k)
    }
}

fn place<C: TableColumn>(c: C) -> Option<usize> {
    C::ALL.iter().position(|a| *a == c)
}

/// The columns in a saved setting; without one, the default ones.
pub fn parse<C: TableColumn>(v: &str) -> Vec<C> {
    if v.trim().is_empty() {
        return C::DEFAULT.to_vec();
    }
    let mut cols: Vec<C> = Vec::new();
    for c in v.split(',').filter_map(|k| C::from_key(k.trim())) {
        if !cols.contains(&c) {
            cols.push(c);
        }
    }
    if !C::KEEP_ORDER {
        cols.sort_by_key(|c| place(*c));
    }
    if let Fixed::Column(c) = C::FIXED
        && !cols.contains(&c)
    {
        cols.insert(0, c);
    }
    cols
}

pub fn to_text<C: TableColumn>(cols: &[C]) -> String {
    let lead = match C::FIXED {
        Fixed::Lead { key, .. } => Some(key),
        Fixed::Column(_) => None,
    };
    lead.into_iter().chain(cols.iter().map(|c| c.key())).collect::<Vec<_>>().join(",")
}

/// Shows or hides `c`. It goes before the first column that follows it in `ALL`, so an order the
/// user made stays.
pub fn set_visible<C: TableColumn>(cols: &mut Vec<C>, c: C, on: bool) {
    if !on {
        cols.retain(|x| *x != c);
    } else if !cols.contains(&c) {
        let at = cols.iter().position(|x| place(*x) > place(c)).unwrap_or(cols.len());
        cols.insert(at, c);
    }
}

/// The right-click menu of a column header: every column, checked if it shows.
pub fn header_menu<C: TableColumn>(ui: &mut Ui, cols: &mut Vec<C>) {
    let (title, fixed) = match C::FIXED {
        Fixed::Column(c) => (c.title(), Some(c)),
        Fixed::Lead { title, .. } => (title, None),
    };
    ui_common::MenuItem::new(title).checked(true).enabled(false).ui(ui);
    for &c in C::ALL.iter().filter(|c| Some(**c) != fixed) {
        let mut on = cols.contains(&c);
        if ui_common::menu_check(ui, None, c.title(), &mut on).clicked() {
            set_visible(cols, c, on);
        }
    }
}

/// Moves a column from index `from` to index `to`, shifting intervening columns.
pub fn move_column<T>(cols: &mut Vec<T>, from: usize, to: usize) {
    if from >= cols.len() || to >= cols.len() || from == to {
        return;
    }
    let item = cols.remove(from);
    cols.insert(to, item);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processes::PCol;
    use crate::{details, history, startup, users};

    /// What is in the settings file must read back the same, also from earlier versions.
    #[test]
    fn saved_text_stays() {
        assert_eq!(to_text(PCol::DEFAULT), "name,status,cpu,memory,disk,network,gpu,power,powertrend");
        assert_eq!(to_text(history::Col::DEFAULT), "name,cpu,network,metered,upload,download");
        assert_eq!(to_text(startup::Col::DEFAULT), "name,publisher,status,impact,cpu,disk,command,location");
        assert_eq!(to_text(users::Col::DEFAULT), "user,id,status,processes,cpu,memory,disk,network,gpu");
        assert_eq!(to_text(details::Col::DEFAULT), "name,pid,status,user,cpu,memory,threads,handles,priority,path");
    }

    fn round_trip<C: TableColumn + std::fmt::Debug>() {
        for &c in C::ALL {
            assert_eq!(C::from_key(c.key()), Some(c));
        }
        assert_eq!(parse::<C>(&to_text(C::DEFAULT)), C::DEFAULT);
        assert_eq!(parse::<C>(&to_text(C::ALL)), C::ALL);
        assert_eq!(parse::<C>(" "), C::DEFAULT);
    }

    #[test]
    fn every_page_round_trips() {
        round_trip::<PCol>();
        round_trip::<history::Col>();
        round_trip::<startup::Col>();
        round_trip::<users::Col>();
        round_trip::<details::Col>();
    }

    #[test]
    fn processes_follow_the_fixed_order() {
        assert_eq!(parse::<PCol>("invalid,junk"), []);
        assert_eq!(parse::<PCol>(&to_text::<PCol>(&[])), []);
        assert_eq!(parse::<PCol>("cpu,type,cpu"), [PCol::Type, PCol::Cpu]);
        // As written by earlier versions.
        assert_eq!(
            parse::<PCol>("gpu_engine,process_name,command_line"),
            [PCol::ProcessName, PCol::CommandLine, PCol::GpuEngine]
        );
    }

    #[test]
    fn the_other_pages_keep_the_order_and_the_fixed_column() {
        use details::Col;
        assert_eq!(parse::<Col>("pid,bogus"), [Col::Name, Col::Pid]);
        assert_eq!(parse::<Col>("path,name,pid,path"), [Col::Path, Col::Name, Col::Pid]);
        assert_eq!(parse::<users::Col>("bogus"), [users::Col::User]);
        assert_eq!(parse::<startup::Col>("cpu,cpu"), [startup::Col::Name, startup::Col::Cpu]);
    }

    #[test]
    fn showing_a_column_keeps_the_order() {
        use details::Col;
        let mut cols = vec![Col::Name, Col::Path, Col::Pid];
        set_visible(&mut cols, Col::Status, true);
        assert_eq!(cols, [Col::Name, Col::Status, Col::Path, Col::Pid]);
        set_visible(&mut cols, Col::Status, true);
        assert_eq!(cols.len(), 4);
        set_visible(&mut cols, Col::Status, false);
        set_visible(&mut cols, Col::PackageName, true);
        assert_eq!(cols, [Col::Name, Col::Path, Col::Pid, Col::PackageName]);
    }

    #[test]
    fn move_column_reorders() {
        let mut cols = vec!["A", "B", "C", "D"];
        move_column(&mut cols, 0, 2);
        assert_eq!(cols, ["B", "C", "A", "D"]);
        move_column(&mut cols, 2, 0);
        assert_eq!(cols, ["A", "B", "C", "D"]);
        move_column(&mut cols, 1, 3);
        assert_eq!(cols, ["A", "C", "D", "B"]);
        // The same place or none at all does nothing.
        for (from, to) in [(1, 1), (10, 1), (1, 10)] {
            move_column(&mut cols, from, to);
            assert_eq!(cols, ["A", "C", "D", "B"]);
        }
    }
}
