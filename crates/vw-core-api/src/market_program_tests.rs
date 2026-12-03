//! Tests of the program finder (`market_program.rs`) with a fake computer: every system's rules run on any machine,
//! and the fake records everything the finder asks, so the tests also prove what it never looks at.

use std::cell::RefCell;
use std::collections::BTreeMap;

use serde_json::json;
use vw_market::ProgramSpec;
use vw_platform::command_resolve::EntryKind;

use super::{Site, view};
use crate::market_view::{ProgramFind, ProgramView};

/// A fake computer: environment variables and files, and a record of every question.
#[derive(Default)]
struct Fake {
    vars: BTreeMap<&'static str, String>,
    /// path -> (what it is, may be run)
    files: BTreeMap<String, (EntryKind, bool)>,
    asked: RefCell<Vec<String>>,
}

impl Fake {
    fn with_var(mut self, name: &'static str, value: &str) -> Self {
        self.vars.insert(name, value.to_owned());
        self
    }

    fn file(mut self, path: &str, runnable: bool) -> Self {
        self.files
            .insert(path.to_owned(), (EntryKind::File, runnable));
        self
    }

    fn folder(mut self, path: &str) -> Self {
        self.files.insert(path.to_owned(), (EntryKind::Dir, true));
        self
    }
}

impl Site for Fake {
    fn var(&self, name: &str) -> Option<String> {
        self.asked.borrow_mut().push(format!("var {name}"));
        self.vars.get(name).cloned()
    }

    fn kind(&self, path: &str) -> Option<EntryKind> {
        self.asked.borrow_mut().push(format!("kind {path}"));
        self.files.get(path).map(|(kind, _)| *kind)
    }

    fn is_executable(&self, path: &str) -> bool {
        self.asked.borrow_mut().push(format!("run-bit {path}"));
        self.files.get(path).is_some_and(|(_, runnable)| *runnable)
    }
}

/// An entry that lists two places per system, the first the usual one.
fn spec() -> ProgramSpec {
    serde_json::from_value(json!({
        "serverName": "other-app",
        "programNames": ["appd", "appd.exe"],
        "args": ["mcp"],
        "targets": ["win-x64", "darwin-arm64", "linux-x64"],
        "places": {
            "win-x64": [
                {"base": "localAppData", "path": "Other App/appd.exe"},
                {"base": "programFiles", "path": "Other App/appd.exe"}
            ],
            "darwin-arm64": [
                {"base": "absolute", "path": "/Applications/Other App.app/Contents/MacOS/appd"},
                {"base": "absolute", "path": "/opt/other/appd"}
            ],
            "linux-x64": [
                {"base": "absolute", "path": "/usr/bin/appd"},
                {"base": "absolute", "path": "/opt/other/appd"}
            ]
        }
    }))
    .unwrap()
}

fn found(path: &str) -> ProgramView {
    ProgramView {
        supported: true,
        find: ProgramFind::Found,
        path: Some(path.to_owned()),
    }
}

fn missing() -> ProgramView {
    ProgramView {
        supported: true,
        find: ProgramFind::Missing,
        path: None,
    }
}

const WIN_LOCAL: &str = "C:\\Users\\Ana\\AppData\\Local";
const WIN_FILES: &str = "C:\\Program Files";

#[test]
fn windows_finds_the_first_place_then_the_second() {
    let first = Fake::default()
        .with_var("LOCALAPPDATA", WIN_LOCAL)
        .with_var("PROGRAMFILES", WIN_FILES)
        .file("C:\\Users\\Ana\\AppData\\Local\\Other App\\appd.exe", true)
        .file("C:\\Program Files\\Other App\\appd.exe", true);
    assert_eq!(
        view(&spec(), Some("win-x64"), &first),
        found("C:\\Users\\Ana\\AppData\\Local\\Other App\\appd.exe")
    );
    let second = Fake::default()
        .with_var("LOCALAPPDATA", WIN_LOCAL)
        .with_var("PROGRAMFILES", WIN_FILES)
        .file("C:\\Program Files\\Other App\\appd.exe", true);
    assert_eq!(
        view(&spec(), Some("win-x64"), &second),
        found("C:\\Program Files\\Other App\\appd.exe")
    );
    // Windows has no execute bit: a file is a program.
    let plain = Fake::default()
        .with_var("LOCALAPPDATA", WIN_LOCAL)
        .file("C:\\Users\\Ana\\AppData\\Local\\Other App\\appd.exe", false);
    assert_eq!(
        view(&spec(), Some("win-x64"), &plain).find,
        ProgramFind::Found
    );
}

#[test]
fn macos_and_linux_find_the_first_place_then_the_second() {
    let mac = Fake::default()
        .file("/Applications/Other App.app/Contents/MacOS/appd", true)
        .file("/opt/other/appd", true);
    assert_eq!(
        view(&spec(), Some("darwin-arm64"), &mac),
        found("/Applications/Other App.app/Contents/MacOS/appd")
    );
    let mac_second = Fake::default().file("/opt/other/appd", true);
    assert_eq!(
        view(&spec(), Some("darwin-arm64"), &mac_second),
        found("/opt/other/appd")
    );
    let linux = Fake::default().file("/usr/bin/appd", true);
    assert_eq!(
        view(&spec(), Some("linux-x64"), &linux),
        found("/usr/bin/appd")
    );
    let linux_second = Fake::default().file("/opt/other/appd", true);
    assert_eq!(
        view(&spec(), Some("linux-x64"), &linux_second),
        found("/opt/other/appd")
    );
}

#[test]
fn a_missing_file_a_folder_or_a_file_that_may_not_run_is_not_found() {
    let nothing = Fake::default()
        .with_var("LOCALAPPDATA", WIN_LOCAL)
        .with_var("PROGRAMFILES", WIN_FILES);
    for target in ["win-x64", "darwin-arm64", "linux-x64"] {
        assert_eq!(view(&spec(), Some(target), &nothing), missing(), "{target}");
    }
    // A folder of that name is not a program; the next place is still tried.
    let folder = Fake::default()
        .with_var("LOCALAPPDATA", WIN_LOCAL)
        .with_var("PROGRAMFILES", WIN_FILES)
        .folder("C:\\Users\\Ana\\AppData\\Local\\Other App\\appd.exe")
        .file("C:\\Program Files\\Other App\\appd.exe", true);
    assert_eq!(
        view(&spec(), Some("win-x64"), &folder).path.as_deref(),
        Some("C:\\Program Files\\Other App\\appd.exe")
    );
    let folders = Fake::default()
        .folder("/usr/bin/appd")
        .folder("/opt/other/appd");
    assert_eq!(view(&spec(), Some("linux-x64"), &folders), missing());
    // A file without the execute bit (macOS and Linux) is skipped; a later place that may run is taken.
    let not_runnable = Fake::default()
        .file("/usr/bin/appd", false)
        .file("/opt/other/appd", true);
    assert_eq!(
        view(&spec(), Some("linux-x64"), &not_runnable)
            .path
            .as_deref(),
        Some("/opt/other/appd")
    );
    let only_not_runnable =
        Fake::default().file("/Applications/Other App.app/Contents/MacOS/appd", false);
    assert_eq!(
        view(&spec(), Some("darwin-arm64"), &only_not_runnable),
        missing()
    );
}

#[test]
fn a_missing_or_relative_base_folder_is_not_found_and_never_looked_up_elsewhere() {
    let file = "C:\\Users\\Ana\\AppData\\Local\\Other App\\appd.exe";
    let unset = Fake::default().file(file, true);
    assert_eq!(view(&spec(), Some("win-x64"), &unset), missing());
    for base in [
        "AppData\\Local",
        "\\\\server\\share",
        "",
        "   ",
        "C:",
        ".",
        "C:\\Users\\Ana\\AppData\\Local\u{7}",
    ] {
        let site = Fake::default()
            .with_var("LOCALAPPDATA", base)
            .with_var("PROGRAMFILES", base)
            .file(file, true)
            .file("Other App\\appd.exe", true)
            .file("AppData\\Local\\Other App\\appd.exe", true);
        assert_eq!(view(&spec(), Some("win-x64"), &site), missing(), "{base:?}");
        assert!(
            site.asked.borrow().iter().all(|q| !q.starts_with("kind ")),
            "{base:?}: a file was asked about: {:?}",
            site.asked
        );
    }
}

#[test]
fn names_with_spaces_and_latvian_letters_are_joined_as_they_are() {
    let base = "C:\\Users\\Tests Ūnikods ņ\\AppData\\Local\\";
    let path = "C:\\Users\\Tests Ūnikods ņ\\AppData\\Local\\Other App\\appd.exe";
    let site = Fake::default()
        .with_var("LOCALAPPDATA", base)
        .file(path, true);
    assert_eq!(view(&spec(), Some("win-x64"), &site), found(path));
    let spec: ProgramSpec = serde_json::from_value(json!({
        "serverName": "other-app", "programNames": ["appd"], "args": ["mcp"],
        "targets": ["darwin-arm64"],
        "places": {"darwin-arm64": [{"base": "absolute", "path": "/Applications/Rīgas Skaņa.app/Contents/MacOS/appd"}]}
    }))
    .unwrap();
    let mac = Fake::default().file("/Applications/Rīgas Skaņa.app/Contents/MacOS/appd", true);
    assert_eq!(
        view(&spec, Some("darwin-arm64"), &mac).path.as_deref(),
        Some("/Applications/Rīgas Skaņa.app/Contents/MacOS/appd")
    );
}

#[test]
fn an_unsupported_system_or_a_system_without_places_is_not_looked_at() {
    let busy = Fake::default()
        .with_var("LOCALAPPDATA", WIN_LOCAL)
        .file("/usr/bin/appd", true)
        .file("C:\\Users\\Ana\\AppData\\Local\\Other App\\appd.exe", true);
    let unsupported = ProgramView {
        supported: false,
        find: ProgramFind::Off,
        path: None,
    };
    for target in [
        Some("darwin-x64"),
        Some("linux-arm64"),
        Some("win-arm64"),
        None,
    ] {
        assert_eq!(view(&spec(), target, &busy), unsupported, "{target:?}");
    }
    // Supported, but the catalog lists no place for it: the app did not look.
    let mut no_places = spec();
    no_places.places.clear();
    for target in ["win-x64", "darwin-arm64", "linux-x64"] {
        assert_eq!(
            view(&no_places, Some(target), &busy),
            ProgramView {
                supported: true,
                find: ProgramFind::Off,
                path: None
            },
            "{target}"
        );
    }
    assert!(busy.asked.borrow().is_empty(), "{:?}", busy.asked);
}

#[test]
fn only_the_listed_base_folder_and_the_listed_files_are_asked_about() {
    let site = Fake::default().with_var("LOCALAPPDATA", WIN_LOCAL);
    let _ = view(&spec(), Some("win-x64"), &site);
    let asked = site.asked.borrow().clone();
    // Never PATH, never HOME, never a search: the base folders named in the entry and its files, in order.
    assert_eq!(
        asked,
        [
            "var LOCALAPPDATA",
            "kind C:\\Users\\Ana\\AppData\\Local\\Other App\\appd.exe",
            "var PROGRAMFILES",
        ]
    );
    let linux = Fake::default();
    let _ = view(&spec(), Some("linux-x64"), &linux);
    assert_eq!(
        *linux.asked.borrow(),
        ["kind /usr/bin/appd", "kind /opt/other/appd"]
    );
}
