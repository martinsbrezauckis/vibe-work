//! Monotonic revisions for the person-rule sources already read by the cache.
use super::{Path, PathBuf, Stamp, problem, stamp};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Source {
    File(PathBuf),
    Binding(PathBuf),
    ManagedPolicy(PathBuf),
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
    managed: BTreeMap<PathBuf, (Option<blake3::Hash>, u64)>,
}

impl Versions {
    pub(super) fn observe(&mut self, paths: &[PathBuf]) -> Vec<Option<Stamp>> {
        paths
            .iter()
            .map(|path| {
                let now = stamp(path);
                if self.sources.get(path).is_none_or(|(old, _)| *old != now) {
                    let next = self.next_revision();
                    self.sources.insert(path.clone(), (now.clone(), next));
                }
                now
            })
            .collect()
    }

    pub(super) fn observe_bindings(&mut self, bindings: &[(PathBuf, Option<PathBuf>)]) {
        for (name, target) in bindings {
            if self.bindings.get(name).is_none_or(|(old, _)| old != target) {
                let next = self.next_revision();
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
        for path in self.managed.keys().cloned().collect::<Vec<_>>() {
            let (revision, _) = self.observe_managed(&path);
            revisions.push(revision);
        }
        revisions
    }

    /// Vibe also rewrites this envelope when only the fetch time changes.
    pub(super) fn observe_managed(
        &mut self,
        path: &Path,
    ) -> (Revision, Result<Vec<String>, String>) {
        let stamp = self.sources.get(path).and_then(|(stamp, _)| stamp.as_ref());
        let payloads = managed_payloads(path, stamp);
        let identity = payloads.as_ref().ok().map(|payloads| {
            let mut hash = blake3::Hasher::new();
            for (key, text) in payloads {
                if !text.trim().is_empty() {
                    for part in [key, text] {
                        hash.update(&part.len().to_le_bytes());
                        hash.update(part.as_bytes());
                    }
                }
            }
            hash.finalize()
        });
        let number = match self.managed.get(path) {
            Some((old, number)) if *old == identity => *number,
            _ => {
                let next = self.next_revision();
                self.managed.insert(path.to_owned(), (identity, next));
                next
            }
        };
        let revision = Revision {
            source: Source::ManagedPolicy(path.to_owned()),
            number,
        };
        (
            revision,
            payloads.map(|payloads| payloads.into_values().collect()),
        )
    }

    fn next_revision(&mut self) -> u64 {
        let Some(next) = self.next.checked_add(1) else {
            std::process::abort();
        };
        self.next = next;
        next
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

fn managed_payloads(
    path: &Path,
    stamp: Option<&Stamp>,
) -> Result<BTreeMap<String, String>, String> {
    let text = crate::search_read_rules::read(path).map_err(|_| problem(path))?;
    match (text, stamp) {
        (None, None) => Ok(BTreeMap::new()),
        (Some(text), Some(stamp)) if stamp.content == Some(blake3::hash(text.as_bytes())) => {
            let parsed: serde_json::Value =
                serde_json::from_str(&text).map_err(|_| problem(path))?;
            Ok(parsed
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(key, row)| {
                    Some((key.clone(), row.get("payload")?.as_str()?.to_owned()))
                })
                .collect())
        }
        _ => Err(problem(path)),
    }
}
