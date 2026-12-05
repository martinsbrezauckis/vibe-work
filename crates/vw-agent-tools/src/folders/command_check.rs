//! The shell-command entry of the folder guard: the raw text is scanned for absolute mentions of the protected
//! roots, then the command is read word by word. Every path found is judged by [`Layout::check`].
//! Depends on the parent folder module (layout, word pass, tokenizer); called by the `pre_tool` hook and tests.

use std::path::{Path, PathBuf};

use super::mentions::raw_mentions;
use super::{
    Access, Layout, Permits, SELECTED_RUNTIME_ENV, check_segments, configured_agents_skills_root,
    expand, folder_part, mentions,
};
use crate::killparse_shell::{Segment, segments};

/// Refuse a shell command using its tool leaf for Windows path semantics; unknown tools keep Git Bash rules.
#[must_use]
pub fn check_command(
    shell_tool: &str,
    layout: &Layout,
    command: &str,
    home: Option<&Path>,
    permits: &Permits<'_>,
) -> Option<String> {
    let native_windows = cfg!(windows)
        && matches!(
            shell_tool,
            "powershell" | "powershell_stdin" | "windows_shell"
        );
    if let Some(refusal) = layout.check(&layout.cwd, &layout.cwd, Access::Context, permits) {
        return Some(refusal);
    }
    let expanded = expand(command, home, &layout.vibe_home);
    // The raw text first: absolute paths under the Vibe home (both its given and resolved spellings).
    let given = std::env::var_os("VIBE_HOME").map(PathBuf::from);
    let mut roots: Vec<String> = vec![layout.vibe_home.to_string_lossy().into_owned()];
    // Its given spelling too: a link in the path (macOS /var) makes it differ from the resolved one.
    roots.push(layout.vibe_home_named.to_string_lossy().into_owned());
    if let Some(given) = given.filter(|g| g.is_absolute()) {
        roots.push(given.to_string_lossy().into_owned());
    }
    let home_roots = mentions::with_windows_spellings(roots.clone());
    if let Some(selected) = &layout.selected_runtime {
        roots.push(selected.to_string_lossy().into_owned());
    }
    // Its given spelling too: a link in the path (macOS /var) makes it differ from the resolved one.
    if let Some(named) = &layout.selected_runtime_named {
        roots.push(named.to_string_lossy().into_owned());
    }
    if let Some(given) = std::env::var_os(SELECTED_RUNTIME_ENV).map(PathBuf::from)
        && given.is_absolute()
    {
        roots.push(given.to_string_lossy().into_owned());
    }
    if let Some(agents) = configured_agents_skills_root().filter(|root| root.is_absolute()) {
        roots.push(agents.to_string_lossy().into_owned());
    }
    for root in &mentions::with_windows_spellings(roots) {
        let display = home_roots
            .contains(root)
            .then(|| mentions::display_mentions(&expanded, root, native_windows));
        for (index, mention) in raw_mentions(&expanded, root).into_iter().enumerate() {
            let folder = mentions::native(folder_part(&mention), native_windows);
            if let Some(refusal) =
                layout.check(Path::new(&*folder), &layout.cwd, Access::Unknown, permits)
            {
                if let Some(display) = display.as_ref().and_then(|items| items.get(index)) {
                    let shown = mentions::native(folder_part(display), native_windows);
                    let original = super::shown::shown(Path::new(&*folder)).to_string();
                    let replacement = super::shown::shown(Path::new(&*shown)).to_string();
                    return Some(refusal.replacen(&original, &replacement, 1));
                }
                return Some(refusal);
            }
        }
    }
    let check = |parsed: &[Segment]| check_segments(layout, parsed, home, permits, native_windows);
    let refusal = check(&segments(command));
    #[cfg(windows)]
    {
        // Both parsers start from the original cwd; Windows also retains literal backslashes.
        refusal.or_else(|| check(&crate::killparse_shell::windows_segments(command)))
    }
    #[cfg(not(windows))]
    refusal
}
