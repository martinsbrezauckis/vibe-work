//! The Linux filename rule for GTK save pickers.

use std::path::{Path, PathBuf};

use super::with_save_extension;

#[test]
fn a_bare_filename_gets_the_formats_extension() {
    for (name, suffix) in [("diagram", "png"), ("chat", "md"), ("page", "html")] {
        let folder = Path::new("/tmp/example.v1");
        assert_eq!(
            with_save_extension(&folder.join(name), suffix),
            Some(folder.join(format!("{name}.{suffix}")))
        );
    }
    assert_eq!(
        with_save_extension(Path::new("/tmp/.diagram"), "png"),
        Some(PathBuf::from("/tmp/.diagram.png"))
    );
}

#[test]
fn a_name_with_an_explicit_extension_keeps_the_pickers_choice() {
    for (suffix, names) in [
        ("png", ["diagram.png", "diagram.PNG", "diagram.other"]),
        ("md", ["chat.md", "chat.MD", "chat.other"]),
        ("html", ["page.html", "page.HTML", "page.other"]),
    ] {
        for name in names {
            assert_eq!(with_save_extension(Path::new(name), suffix), None, "{name}");
        }
    }
}

#[test]
fn an_empty_path_has_no_filename_to_extend() {
    assert_eq!(with_save_extension(Path::new(""), "png"), None);
}
