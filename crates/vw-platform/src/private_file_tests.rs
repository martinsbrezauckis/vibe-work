//! A private folder must be a plain directory: a link, and on Windows a junction (a reparse point that is no symbolic
//! link), is refused instead of being followed to wherever it points.
//! Uses throwaway folders.

use super::ensure_private_dir;

/// A link at `link` to the folder `target` (a junction on Windows when symbolic links are not allowed).
fn link_dir(target: &std::path::Path, link: &std::path::Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    if std::os::windows::fs::symlink_dir(target, link).is_err() {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[test]
fn a_link_or_junction_is_not_a_private_folder_and_a_plain_directory_is() {
    let base = std::env::temp_dir().join(format!("vw-private-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let outside = base.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let link = base.join("link");
    link_dir(&outside, &link);
    assert!(
        ensure_private_dir(&link).is_err(),
        "a link was accepted as a private folder"
    );
    assert!(ensure_private_dir(&base.join("plain")).is_ok());
    std::fs::remove_dir_all(&base).unwrap_or(());
}
