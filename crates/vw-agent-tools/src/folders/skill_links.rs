//! Bounded hard-link identity checks for known skill roots (`$VIBE_HOME/skills`, `~/.agents/skills`, and project `.vibe/skills` / `.agents/skills`).
//! Depends on: `rule_sources` (`identity`, `same_link`), `folders::Layout`. Called by: `folders::skill_write_refusal`.

use std::io;
use std::path::{Path, PathBuf};

use super::rule_sources::{FileIdentity, identity, same_link};
use super::{Layout, effective_skill_roots};

const MAX_SKILL_ENTRIES: usize = 512;
const MAX_SKILL_DEPTH: usize = 8;

/// Whether `real` is multiply-linked (`links > 1`) and shares a file identity with an entry
/// under any known skill root, within [`MAX_SKILL_ENTRIES`] entries and [`MAX_SKILL_DEPTH`] nesting.
pub(super) fn protected(
    layout: &Layout,
    agents_root: Option<&Path>,
    real: &Path,
) -> io::Result<bool> {
    let Some((target, links)) = identity(real)? else {
        return Ok(false);
    };
    if links <= 1 {
        return Ok(false);
    }
    let mut roots = vec![layout.vibe_home.join("skills")];
    if let Some(agents) = agents_root {
        roots.push(agents.to_path_buf());
    }
    roots.extend(effective_skill_roots(
        &layout.vibe_home,
        None,
        Some(&layout.cwd),
    ));
    for root in &layout.rule_roots {
        roots.extend(effective_skill_roots(&layout.vibe_home, None, Some(root)));
    }
    dedup_roots(&mut roots);

    let mut remaining = MAX_SKILL_ENTRIES;
    for root in &roots {
        if scan_dir(target, root, 0, &mut remaining)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn dedup_roots(roots: &mut Vec<PathBuf>) {
    let mut seen = Vec::with_capacity(roots.len());
    roots.retain(|root| {
        if seen.contains(root) {
            false
        } else {
            seen.push(root.clone());
            true
        }
    });
}

fn scan_dir(
    target: FileIdentity,
    dir: &Path,
    depth: usize,
    remaining: &mut usize,
) -> io::Result<bool> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if *remaining == 0 {
            return Err(io::Error::other("too many skill files"));
        }
        *remaining -= 1;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() && !file_type.is_symlink() {
            if depth >= MAX_SKILL_DEPTH {
                return Err(io::Error::other("skill directory tree too deep"));
            }
            if scan_dir(target, &path, depth + 1, remaining)? {
                return Ok(true);
            }
        } else if same_link(target, &path)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folders::Access;

    #[test]
    fn skill_identity_walk_enforces_entry_and_depth_bounds() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("app/vibe-home");
        let project = temp.path().join("project");
        let skills = project.join(".agents/skills");
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(&skills)?;

        let a = project.join("ordinary-a.txt");
        let b = project.join("ordinary-b.txt");
        std::fs::write(&a, "a")?;
        std::fs::hard_link(&a, &b)?;

        for i in 0..=MAX_SKILL_ENTRIES {
            std::fs::write(skills.join(format!("skill-{i}.md")), "s")?;
        }
        let layout = Layout::new(&home, &project)?;
        let permits = |_: &Path, _: bool| Ok(());
        let err = protected(&layout, None, &b).expect_err("expected count bound error");
        assert!(err.to_string().contains("too many skill files"), "{err}");
        let refusal = layout.check(&b, &project, Access::Write, &permits);
        assert!(
            refusal
                .as_deref()
                .is_some_and(|r| r.contains("could not check the skill folders")),
            "{refusal:?}"
        );
        Ok(())
    }

    #[test]
    fn skill_identity_walk_enforces_depth_bound() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("app/vibe-home");
        let project = temp.path().join("project");
        let mut dir = project.join(".vibe/skills");
        for i in 0..=(MAX_SKILL_DEPTH + 1) {
            dir = dir.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(&dir)?;

        let a = project.join("ordinary-a.txt");
        let b = project.join("ordinary-b.txt");
        std::fs::write(&a, "a")?;
        std::fs::hard_link(&a, &b)?;

        let layout = Layout::new(&home, &project)?;
        let err = protected(&layout, None, &b).expect_err("expected depth bound error");
        assert!(err.to_string().contains("too deep"), "{err}");
        Ok(())
    }
}
