//! What can be selected on the Home page. Its Recent files come from folders all over the PC, so a
//! file that isn't on the screen must never be selected along: Delete would take it too.

use std::ops::Range;

/// The rows of Recent that were on the screen when the page was last drawn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// The listing they belong to (`App::version`): positions in an older one mean other files.
    version: u64,
    rows: Range<usize>,
}

impl Seen {
    /// Nothing drawn yet.
    pub fn none_of(version: u64) -> Self {
        Self { version, rows: 0..0 }
    }

    /// The row at `pos` is on the screen. Rows come from top to bottom.
    pub fn add(&mut self, pos: usize) {
        if self.rows.is_empty() {
            self.rows = pos..pos + 1;
        } else {
            self.rows.end = pos + 1;
        }
    }

    pub fn has(&self, version: u64, pos: usize) -> bool {
        self.version == version && self.rows.contains(&pos)
    }
}

/// The rows of the page the keyboard can go to: all of Recent, in the order it is drawn, or none
/// while it is collapsed or turned off.
pub fn view(recent: usize, shown: bool) -> Vec<usize> {
    (0..if shown { recent } else { 0 }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_rows_on_the_screen() {
        let mut s = Seen::none_of(7);
        assert!((0..60).all(|p| !s.has(7, p)));
        for p in 4..9 {
            s.add(p);
        }
        let seen: Vec<usize> = (0..60).filter(|&p| s.has(7, p)).collect();
        assert_eq!(seen, [4, 5, 6, 7, 8]);
        // The files have changed since: the same places may hold others.
        assert!((0..60).all(|p| !s.has(8, p)));
    }

    #[test]
    fn a_hidden_section_has_no_rows() {
        assert_eq!(view(3, true), [0, 1, 2]);
        assert!(view(3, false).is_empty());
    }
}
