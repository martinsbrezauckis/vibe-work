//! Refused names, bounded in one place: the part of the hand-over inbox that keeps what was refused to the window.
//! Depends on: `hand_over` (`cut`, the name length). Called by: `hand_over` (the inbox).
//! Invariant: at most [`MAX_SHOWN_REFUSED`] specific names (the oldest) and ONE count of everything else; a name is
//! never dropped without being counted.

use crate::hand_over::{MAX_NAME_CHARS, cut};

/// Most refused names shown (and remembered) at once; more are counted.
pub(crate) const MAX_SHOWN_REFUSED: usize = 20;

/// Refused names, bounded in ONE place: at most [`MAX_SHOWN_REFUSED`] specific names (the oldest are kept) and one
/// count of everything else, so nothing is ever dropped without being counted.
#[derive(Debug, Default, Clone)]
pub(crate) struct RefusedSet {
    pub(crate) names: Vec<String>,
    pub(crate) more: usize,
}

impl RefusedSet {
    pub(crate) fn add(&mut self, name: &str) {
        let name = cut(name, MAX_NAME_CHARS);
        if self.names.contains(&name) {
            return;
        }
        if self.names.len() < MAX_SHOWN_REFUSED {
            self.names.push(name);
        } else {
            self.more += 1;
        }
    }

    /// Adds what a list written by [`Self::entries`] holds: names, and an "and <n> more" item as a count.
    pub(crate) fn add_entry(&mut self, entry: &str) {
        match entry
            .strip_prefix("and ")
            .and_then(|rest| rest.strip_suffix(" more"))
            .and_then(|n| n.parse::<usize>().ok())
        {
            Some(n) => self.more += n,
            None => self.add(entry),
        }
    }

    /// `self` then `later`, bounded again: the oldest names stay, the newest are counted.
    pub(crate) fn merged(&self, later: &Self) -> Self {
        let mut all = self.clone();
        for name in &later.names {
            all.add(name);
        }
        all.more += later.more;
        all
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.names.is_empty() && self.more == 0
    }

    /// The names and, when anything was counted, ONE "and <n> more" item.
    pub(crate) fn entries(&self) -> Vec<String> {
        let mut entries = self.names.clone();
        if self.more > 0 {
            entries.push(format!("and {} more", self.more));
        }
        entries
    }
}
