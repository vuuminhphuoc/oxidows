//! The keyboard cursor and the far end of a Shift selection, kept by name. Positions don't last:
//! opening a file moves it to the top of Recent, a new file shifts every row below it, and a range
//! from an old position would take in rows nobody chose.

use std::collections::HashSet;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Focus {
    cursor: Option<String>,
    anchor: Option<String>,
}

impl Focus {
    /// A click, or a move without Shift: both are on this row.
    pub fn on(name: Option<String>) -> Self {
        Self { cursor: name.clone(), anchor: name }
    }

    /// A move with Shift: the other end stays.
    pub fn move_to(&mut self, name: Option<String>) {
        self.cursor = name;
    }

    /// A move with Shift when no range was open: it starts here.
    pub fn start(&mut self, name: Option<String>) {
        self.anchor = name;
    }

    /// Where the cursor and the anchor are in `rows`. When the cursor's row has gone, the cursor is
    /// on the first selected one, and no range starts from a row that was chosen before.
    pub fn find<'a>(
        &self,
        rows: impl Iterator<Item = &'a str>,
        selected: &HashSet<String>,
    ) -> (Option<usize>, Option<usize>) {
        if self.cursor.is_none() {
            return (None, None);
        }
        let (mut cursor, mut anchor, mut first) = (None, None, None);
        for (pos, name) in rows.enumerate() {
            if self.cursor.as_deref() == Some(name) {
                cursor = Some(pos);
            }
            if self.anchor.as_deref() == Some(name) {
                anchor = Some(pos);
            }
            if first.is_none() && selected.contains(name) {
                first = Some(pos);
            }
        }
        if cursor.is_some() { (cursor, anchor) } else { (first, None) }
    }
}

/// Where a Shift selection to `pos` starts: at the open range's other end, else at the cursor, so
/// that it goes on from the last row used, else at `pos` itself.
pub fn range_start(anchor: Option<usize>, cursor: Option<usize>, pos: usize) -> usize {
    anchor.or(cursor).unwrap_or(pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(names: &[&str]) -> HashSet<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    fn on(name: &str) -> Focus {
        Focus::on(Some(name.to_owned()))
    }

    #[test]
    fn both_ends_follow_their_files() {
        // "c" was opened, so it is now the newest file.
        let f = on("c");
        assert_eq!(f.find(["a", "b", "c", "d"].into_iter(), &set(&["c"])), (Some(2), Some(2)));
        assert_eq!(f.find(["c", "a", "b", "d"].into_iter(), &set(&["c"])), (Some(0), Some(0)));
        // A range from "a" down to "c", with a new file in between.
        let mut f = on("a");
        f.move_to(Some("c".into()));
        assert_eq!(f.find(["a", "new", "b", "c"].into_iter(), &set(&["a", "b", "c"])), (Some(3), Some(0)));
    }

    /// Shift+Down twice, after the row that held the range has gone, and with no cursor at all.
    #[test]
    fn a_range_grows_row_by_row() {
        assert_eq!(range_start(Some(2), Some(5), 6), 2);
        let rows = ["a", "b", "c", "d"];
        let (mut f, selected) = (on("gone"), set(&["b"]));
        let (cursor, anchor) = f.find(rows.into_iter(), &selected);
        assert_eq!(range_start(anchor, cursor, 2), 1);
        f.start(Some("b".into()));
        f.move_to(Some("c".into()));
        let (cursor, anchor) = f.find(rows.into_iter(), &set(&["b", "c"]));
        assert_eq!(range_start(anchor, cursor, 3), 1);
        assert_eq!(range_start(None, None, 0), 0);
    }

    #[test]
    fn a_row_that_is_gone_starts_no_range() {
        assert_eq!(on("c").find(["a", "b"].into_iter(), &set(&["b"])), (Some(1), None));
        assert_eq!(on("c").find(["a", "b"].into_iter(), &set(&[])), (None, None));
        let mut f = on("gone");
        f.move_to(Some("b".into()));
        assert_eq!(f.find(["a", "b"].into_iter(), &set(&["b"])), (Some(1), None));
        // Nothing focused: a selection alone (Ctrl+A) doesn't focus anything.
        assert_eq!(Focus::default().find(["a", "b"].into_iter(), &set(&["a", "b"])), (None, None));
    }
}
