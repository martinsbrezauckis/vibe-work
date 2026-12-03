//! Which saved-instruction text a chat's loaded copy may have been built with: one number per save, one number per chat.
//! Depends on the parent registry's mutex (`Inner`); called by `channels` (open, hand-off), `instructions` (save),
//! `instructions_refresh` (compare, raise, remove) and `recovery` (idle check).
//!
//! The rule, in four lines:
//! 1. Every save gets the next number, after the file changed.
//! 2. A chat remembers the number that was newest before the app opened it. Opening never makes it newer: if Vibe may
//!    still hold an older copy of the chat (same Vibe process), the older number stays.
//! 3. Only two events make a chat's number newer or remove it: Vibe confirmed that it ended the loaded chat and the
//!    app closed the channel (`remove`), or Vibe reloaded a chat that was never used (`raise`). Both are guarded by the
//!    channel key the caller captured before the request, and both run under the chat's send lock.
//! 4. Every send of new work compares the numbers (`stale`).
//!
//! Nothing here reads a lock file, a timer or a second list of chats. A number can be older than the text a copy really
//! has (an extra refresh), never newer. Closing a channel, losing it, a server restart and time never touch a number.
//! The numbers are not stored: every app start uses a new Vibe process, which cannot hold an older copy.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use vw_platform::{FolderFold, folder_key, folder_key_for};

use super::{ChannelKey, Channels, locked};

fn folder_is_or_under(chat: &str, saved: &str, fold: FolderFold) -> bool {
    let chat = folder_key_for(chat, fold);
    let saved = folder_key_for(saved, fold);
    let separator = if fold == FolderFold::Windows {
        '\\'
    } else {
        '/'
    };
    chat == saved
        || chat.strip_prefix(&saved).is_some_and(|rest| {
            !saved.is_empty() && (saved.ends_with(separator) || rest.starts_with(separator))
        })
}

/// The number a chat's loaded copy may have been built with, and the channel that number was written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    key: ChannelKey,
    at: u64,
}

/// All save numbers and all chat entries. Pure state: the registry's mutex guards it.
#[derive(Debug, Default)]
pub(super) struct State {
    /// The newest number given.
    last: u64,
    /// The number of the newest save of the personal instructions.
    personal: u64,
    /// The number of the newest save in each project folder.
    folders: BTreeMap<String, u64>,
    chats: HashMap<String, Entry>,
}

impl State {
    /// A save happened: the next number, stored for the project `folder` or, with `None`, for the personal file.
    pub(super) fn saved(&mut self, folder: Option<&Path>) -> u64 {
        self.last += 1;
        match folder {
            Some(folder) => {
                self.folders
                    .insert(folder_key(&folder.to_string_lossy()), self.last);
            }
            None => self.personal = self.last,
        }
        self.last
    }

    /// The newest number that applies to a chat working in `folder`: the personal one, and the one of every saved
    /// folder that is the chat's folder or above it. With no known folder, every saved folder applies.
    fn newest(&self, folder: Option<&Path>) -> u64 {
        self.newest_for_fold(folder, FolderFold::current())
    }

    fn newest_for_fold(&self, folder: Option<&Path>, fold: FolderFold) -> u64 {
        self.folders
            .iter()
            .filter(|(saved, _)| {
                folder
                    .is_none_or(|folder| folder_is_or_under(&folder.to_string_lossy(), saved, fold))
            })
            .map(|(_, number)| *number)
            .fold(self.personal, u64::max)
    }

    /// The app opens `id` on channel `key` and `last` was read before the request. A chat that already has an entry
    /// from the same Vibe process keeps its number: Vibe may still hold the older copy. Any other chat gets `last`.
    pub(super) fn open(&mut self, id: &str, key: ChannelKey, last: u64) {
        match self.chats.get_mut(id) {
            Some(entry) if entry.key.0 == key.0 => entry.key = key,
            _ => {
                self.chats.insert(id.to_owned(), Entry { key, at: last });
            }
        }
    }

    /// A reply named another chat id (fork, rewind, clear, import): the new chat is a copy of `from`, so it gets the
    /// older number of its own and its source's when both come from the same Vibe process, else the source's.
    /// The source keeps its entry.
    pub(super) fn inherit(&mut self, from: &str, to: &str) {
        let Some(source) = self.chats.get(from).copied() else {
            return;
        };
        let at = match self.chats.get(to) {
            Some(own) if own.key.0 == source.key.0 => own.at.min(source.at),
            _ => source.at,
        };
        self.chats.insert(
            to.to_owned(),
            Entry {
                key: source.key,
                at,
            },
        );
    }

    /// Vibe reloaded a never-used chat that was on channel `key`: it now follows saves up to `to`.
    pub(super) fn raise(&mut self, id: &str, key: ChannelKey, to: u64) {
        if let Some(entry) = self.chats.get_mut(id).filter(|entry| entry.key == key) {
            entry.at = entry.at.max(to);
        }
    }

    /// Vibe confirmed that it ended the chat that was on channel `key`, and the channel is closed: no copy is left.
    pub(super) fn remove(&mut self, id: &str, key: ChannelKey) -> bool {
        if self.chats.get(id).is_some_and(|entry| entry.key == key) {
            self.chats.remove(id);
            return true;
        }
        false
    }

    /// The chat's loaded copy may hold older instructions than the newest save that applies to it. A chat with a live
    /// channel and no entry also counts as stale, so a mistake in the registry refuses instead of sending old text.
    pub(super) fn stale(&self, id: &str, live: bool, folder: Option<&Path>) -> bool {
        match self.chats.get(id) {
            Some(entry) => entry.at < self.newest(folder),
            None => live,
        }
    }
}

impl Channels {
    /// A save changed the personal file (`None`) or an instruction file of the project `folder`. Called inside the
    /// blocking closure that changed the file, right after the change succeeded, so a cancelled caller cannot skip it.
    pub(crate) fn instruction_saved(&self, folder: Option<&Path>) -> u64 {
        locked(&self.inner).instructions.saved(folder)
    }

    /// The newest save number so far: what a copy opened now will have been built after.
    pub(crate) fn instruction_last(&self) -> u64 {
        locked(&self.inner).instructions.last
    }

    /// The app has a channel for `id` and has not sent the open request yet: written before the request, so a
    /// request that times out still counts. Returns the newest number read for this open.
    pub(super) fn instruction_open(&self, id: &str, key: ChannelKey) -> u64 {
        let mut inner = locked(&self.inner);
        let last = inner.instructions.last;
        inner.instructions.open(id, key, last);
        last
    }

    /// `to` is a copy of `from` (the reply of a fork, rewind, clear or import named it).
    pub(super) fn instruction_inherit(&self, from: &str, to: &str) {
        locked(&self.inner).instructions.inherit(from, to);
    }

    /// True when the chat has any number at all.
    pub(crate) fn instruction_known(&self, id: &str) -> bool {
        locked(&self.inner).instructions.chats.contains_key(id)
    }

    /// See [`State::stale`]. `folder` is the chat's folder, when it is known.
    pub(crate) fn instruction_stale(&self, id: &str, folder: Option<&Path>) -> bool {
        let inner = locked(&self.inner);
        let live = inner.slots.get(id).is_some_and(super::Slot::alive);
        inner.instructions.stale(id, live, folder)
    }

    /// Compare and commit under the same registry lock used to publish saves. An error reports whether
    /// this chat had a recorded number; the callback is never called for a stale or unknown live channel.
    pub(crate) fn instruction_commit(
        &self,
        id: &str,
        expected: Option<ChannelKey>,
        folder: Option<&Path>,
        commit: impl FnOnce(),
    ) -> Result<(), bool> {
        let inner = locked(&self.inner);
        let slot = inner.slots.get(id).filter(|slot| slot.alive());
        if expected.is_none() || slot.is_none_or(|slot| Some(slot.key) != expected) {
            return Err(false);
        }
        if inner.instructions.stale(id, true, folder) {
            return Err(inner.instructions.chats.contains_key(id));
        }
        commit();
        Ok(())
    }

    /// See [`State::raise`].
    pub(crate) fn instruction_raise(&self, id: &str, key: ChannelKey, to: u64) {
        locked(&self.inner).instructions.raise(id, key, to);
    }

    /// See [`State::remove`].
    pub(crate) fn instruction_remove(&self, id: &str, key: ChannelKey) -> bool {
        locked(&self.inner).instructions.remove(id, key)
    }

    /// The chat was deleted: its number goes with it.
    pub(crate) fn instruction_forget(&self, id: &str) {
        locked(&self.inner).instructions.chats.remove(id);
    }
}

#[cfg(test)]
#[path = "channels_instructions_tests.rs"]
mod tests;
