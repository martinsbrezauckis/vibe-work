//! Checkout identity checks for the ignored-start integration tests.
use super::*;

#[test]
fn replaced_checkout_at_same_path_is_not_a_trusted_review() {
    let f = Fixture::new();
    let baseline = f.baseline();
    let session = baseline.dir().clone();
    drop(baseline);
    std::fs::rename(&f.repo, f.dir.join("original-repo")).unwrap();
    std::fs::create_dir(&f.repo).unwrap();
    f.git(&["init", "-q"]);
    f.git(&["config", "user.name", "Example"]);
    f.git(&["config", "user.email", "example@example.test"]);
    f.write(".gitignore", "secret.log\n");
    f.git(&["add", ".gitignore"]);
    f.git(&["commit", "-qm", "Initial"]);
    let repo = vw_changes::discover(&f.repo).unwrap().unwrap();
    assert!(matches!(
        Baseline::open(repo, session),
        vw_changes::Loaded::Lost(_)
    ));
}

#[cfg(unix)]
#[test]
fn reinitialised_git_directory_is_not_the_original_checkout() {
    let f = Fixture::new();
    let baseline = f.baseline();
    let session = baseline.dir().clone();
    drop(baseline);
    let old_objects = std::fs::File::open(f.repo.join(".git/objects")).unwrap();
    for item in std::fs::read_dir(f.repo.join(".git")).unwrap() {
        let item = item.unwrap();
        if item.file_type().unwrap().is_dir() {
            std::fs::remove_dir_all(item.path()).unwrap();
        } else {
            std::fs::remove_file(item.path()).unwrap();
        }
    }
    f.git(&["init", "-q"]);
    f.git(&["config", "user.name", "Example"]);
    f.git(&["config", "user.email", "example@example.test"]);
    f.git(&["add", ".gitignore"]);
    f.git(&["commit", "-qm", "Initial"]);
    drop(old_objects);
    let repo = vw_changes::discover(&f.repo).unwrap().unwrap();
    assert!(matches!(
        Baseline::open(repo, session),
        vw_changes::Loaded::Lost(_)
    ));
}

#[cfg(unix)]
#[test]
fn replaced_checkout_is_not_written_during_an_open_review() {
    let f = Fixture::new();
    let baseline = f.baseline();
    f.write(".gitignore", "changed\n");
    let diff = vw_changes::refresh(&baseline).unwrap();
    let file = diff.file(".gitignore").unwrap();
    let other = Fixture::new();
    other.write(".gitignore", "changed\n");
    std::fs::rename(&f.repo, f.dir.join("original-repo")).unwrap();
    std::os::unix::fs::symlink(&other.repo, &f.repo).unwrap();
    let result = vw_changes::revert(
        &baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
        &[],
    );
    assert_eq!(
        std::fs::read(other.repo.join(".gitignore")).unwrap(),
        b"changed\n"
    );
    assert_eq!(
        std::fs::read(f.dir.join("original-repo/.gitignore")).unwrap(),
        b"changed\n"
    );
    assert!(
        result.is_err(),
        "a replacement checkout must not be written"
    );
}

#[cfg(unix)]
#[test]
fn replaced_checkout_cannot_be_kept_during_an_open_review() {
    let f = Fixture::new();
    let mut baseline = f.baseline();
    f.write(".gitignore", "changed\n");
    let diff = vw_changes::refresh(&baseline).unwrap();
    let file = diff.file(".gitignore").unwrap();
    let other = Fixture::new();
    other.write(".gitignore", "changed\n");
    std::fs::rename(&f.repo, f.dir.join("original-repo")).unwrap();
    std::os::unix::fs::symlink(&other.repo, &f.repo).unwrap();
    let result = vw_changes::keep(
        &mut baseline,
        &Target::File {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
    );
    assert!(result.is_err(), "a replacement checkout must not be kept");
    assert_eq!(
        std::fs::read(other.repo.join(".gitignore")).unwrap(),
        b"changed\n"
    );
}

#[test]
fn legacy_state_without_checkout_identity_keeps_new_files() {
    let f = Fixture::new();
    let baseline = f.baseline();
    let session = baseline.dir().clone();
    drop(baseline);
    let state_path = session.path().join("state.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    state.as_object_mut().unwrap().remove("checkoutIdentity");
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    f.write("new.txt", "person");
    let repo = vw_changes::discover(&f.repo).unwrap().unwrap();
    let vw_changes::Loaded::Ready(baseline) = Baseline::open(repo, session) else {
        panic!("legacy review should open conservatively")
    };
    let diff = vw_changes::refresh(&baseline).unwrap();
    assert!(diff.file("new.txt").unwrap().kept_on_revert);
    assert!(
        diff.notes
            .iter()
            .any(|note| note.contains("older Vibe Work version"))
    );
}

#[cfg(unix)]
#[test]
fn a_different_repository_with_reused_inode_numbers_is_not_the_original_checkout() {
    use std::os::unix::fs::MetadataExt as _;
    let f = Fixture::new();
    let baseline = f.baseline();
    let session = baseline.dir().clone();
    drop(baseline);
    std::fs::rename(&f.repo, f.dir.join("original-repo")).unwrap();
    std::fs::create_dir(&f.repo).unwrap();
    // A file system that hands a freed inode back is simulated by writing the new checkout's numbers into
    // the stored identity: everything but the creation evidence now matches.
    std::thread::sleep(std::time::Duration::from_millis(50));
    f.git(&["init", "-q"]);
    f.git(&["config", "user.name", "Example"]);
    f.git(&["config", "user.email", "example@example.test"]);
    f.write(".gitignore", "secret.log\n");
    f.git(&["add", ".gitignore"]);
    f.git(&["commit", "-qm", "Initial"]);
    let id = |path: &Path| {
        let meta = std::fs::metadata(path).unwrap();
        serde_json::json!([meta.dev(), meta.ino()])
    };
    let state_path = session.path().join("state.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    let identity = state["checkoutIdentity"].as_object_mut().unwrap();
    identity.insert("rootId".into(), id(&f.repo));
    identity.insert("gitDirId".into(), id(&f.repo.join(".git")));
    identity.insert("objectsId".into(), id(&f.repo.join(".git/objects")));
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    let repo = vw_changes::discover(&f.repo).unwrap().unwrap();
    assert!(matches!(
        Baseline::open(repo, session),
        vw_changes::Loaded::Lost(_)
    ));
}

fn reinit_in_place(f: &Fixture) {
    for item in std::fs::read_dir(f.repo.join(".git")).unwrap_or_else(|e| panic!("fixture: {e}")) {
        let item = item.unwrap_or_else(|e| panic!("fixture: {e}"));
        if item
            .file_type()
            .unwrap_or_else(|e| panic!("fixture: {e}"))
            .is_dir()
        {
            std::fs::remove_dir_all(item.path()).unwrap_or_else(|e| panic!("fixture: {e}"));
        } else {
            std::fs::remove_file(item.path()).unwrap_or_else(|e| panic!("fixture: {e}"));
        }
    }
    f.git(&["init", "-q"]);
    f.git(&["config", "user.name", "Example"]);
    f.git(&["config", "user.email", "example@example.test"]);
    f.git(&["add", ".gitignore"]);
    f.git(&["commit", "-qm", "Initial"]);
}

fn object_exists(f: &Fixture, id: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(&f.repo)
        .args(["cat-file", "-e", id])
        .status()
        .unwrap_or_else(|e| panic!("fixture: {e}"))
        .success()
}

#[test]
fn reinitialised_git_directory_during_an_open_review_refuses_revert_and_writes_nothing() {
    let f = Fixture::new();
    f.write("notes.txt", "v1");
    let baseline = f.baseline();
    f.write("notes.txt", "v2");
    let v1 = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(&f.repo)
            .args(["hash-object", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write as _;
                child.stdin.take().unwrap().write_all(b"v1")?;
                child.wait_with_output()
            })
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();
    reinit_in_place(&f);
    assert!(!object_exists(&f, &v1));
    let refreshed = vw_changes::refresh(&baseline);
    assert!(
        matches!(refreshed, Err(vw_changes::ChangesError::BaselineLost(_))),
        "{refreshed:?}"
    );
    let result = vw_changes::revert(
        &baseline,
        &Target::File {
            path: "notes.txt".into(),
            blob: None,
        },
        &[],
    );
    assert!(
        matches!(result, Err(vw_changes::ChangesError::BaselineLost(_))),
        "{result:?}"
    );
    assert_eq!(
        std::fs::read_to_string(f.repo.join("notes.txt")).unwrap(),
        "v2"
    );
    assert!(
        !object_exists(&f, &v1),
        "an old blob was written into the new repository"
    );
}
