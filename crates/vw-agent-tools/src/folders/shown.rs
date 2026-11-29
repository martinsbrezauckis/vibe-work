//! Paths in folder guard refusals as people write them: the reason leads a refusal and the path follows in brackets,
//! without Windows' `\\?\` prefix (the bell shows the start of the line). Called by `folders::Layout::check`.

use std::path::Path;

/// `path` without the `\\?\` prefix Windows adds to canonical paths (unchanged elsewhere).
pub(super) fn shown(path: &Path) -> std::path::Display<'_> {
    dunce::simplified(path).display()
}

pub(super) fn own_home_refusal(path: &Path, own: &str) -> String {
    format!(
        "Not run: Vibe Work's own configuration and chat data, the Vibe home ({}); this tool cannot read or \
         change it. {own} Read skills with the skill tool or read_file. To change files there, propose the change with propose_protected_change; the user reviews it.",
        shown(path)
    )
}
