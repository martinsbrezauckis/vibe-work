//! Monotonic revisions for the person-rule sources already read by the cache.
use super::{PathBuf, Stamp, stamp};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Source {
    File(PathBuf),
    Binding(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Revision {
    pub source: Source,
    pub number: u64,
}

#[derive(Default)]
pub(super) struct Versions {
    next: u64,
    sources: BTreeMap<PathBuf, (Option<Stamp>, u64)>,
    bindings: BTreeMap<PathBuf, (Option<PathBuf>, u64)>,
}

impl Versions {
    pub(super) fn observe(&mut self, paths: &[PathBuf]) -> Vec<Option<Stamp>> {
        paths
            .iter()
            .map(|path| {
                let now = stamp(path);
                if self.sources.get(path).is_none_or(|(old, _)| *old != now) {
                    let Some(next) = self.next.checked_add(1) else {
                        std::process::abort();
                    };
                    self.next = next;
                    self.sources.insert(path.clone(), (now.clone(), self.next));
                }
                now
            })
            .collect()
    }

    pub(super) fn observe_bindings(&mut self, bindings: &[(PathBuf, Option<PathBuf>)]) {
        for (name, target) in bindings {
            if self.bindings.get(name).is_none_or(|(old, _)| old != target) {
                let Some(next) = self.next.checked_add(1) else {
                    std::process::abort()
                };
                self.next = next;
                self.bindings.insert(name.clone(), (target.clone(), next));
            }
        }
    }

    pub(super) fn binding_revisions(
        &self,
        bindings: &[(PathBuf, Option<PathBuf>)],
    ) -> Vec<Revision> {
        bindings
            .iter()
            .filter_map(|(name, _)| {
                self.bindings.get(name).map(|(_, number)| Revision {
                    source: Source::Binding(name.clone()),
                    number: *number,
                })
            })
            .collect()
    }

    pub(super) fn observe_all(&mut self) -> Vec<Revision> {
        let paths: Vec<_> = self.sources.keys().cloned().collect();
        self.observe(&paths);
        let bindings: Vec<_> = self
            .bindings
            .keys()
            .map(|name| (name.clone(), vw_agent_tools::folders::resolve(name).ok()))
            .collect();
        self.observe_bindings(&bindings);
        let mut revisions = self.revisions(&paths);
        revisions.extend(self.binding_revisions(&bindings));
        revisions
    }

    pub(super) fn revisions(&self, paths: &[PathBuf]) -> Vec<Revision> {
        paths
            .iter()
            .filter_map(|path| {
                self.sources.get(path).map(|(_, number)| Revision {
                    source: Source::File(path.clone()),
                    number: *number,
                })
            })
            .collect()
    }
}
