//! The content Changes compares is the content of the file the walk found, also when a project folder is
//! renamed, replaced or swapped for a link between the walk and the hash.
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::Repo;
use crate::git::InputSegment;
use crate::objects::{BlobInput, Entries, Entry, blob_id, import_blobs};
use crate::statcache::StatCache;
use crate::worktree::{AFTER_GIT_HASH, BEFORE_HASH, Compare, IgnoreEvidence, Scan, scan};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn temp(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "vw-walkhash-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    assert!(std::fs::create_dir_all(&path).is_ok());
    path
}

fn project(name: &str) -> (PathBuf, Repo) {
    let root = temp(name);
    let work = root.join("repo");
    assert!(std::fs::create_dir_all(work.join("sub")).is_ok());
    assert!(
        vw_platform::process_command::hidden("git")
            .arg("-C")
            .arg(&work)
            .args(["init", "-q"])
            .status()
            .is_ok_and(|s| s.success())
    );
    assert!(crate::prepare_root(&root.join("data")).is_ok());
    let repo = Repo {
        root: work.clone(),
        git_dir: work.join(".git"),
        git_dir_id: crate::origin::probe(&work.join(".git"))
            .expect("git dir")
            .id,
        destination: crate::repo::ObjectDestination::resolve(&work.join(".git"))
            .expect("object destination"),
        scope: String::new(),
        object_format: "sha1".into(),
        tracked_only: false,
    };
    (root, repo)
}

fn run_scan(repo: &Repo, cache: &mut StatCache) -> Result<Scan, crate::ChangesError> {
    scan(
        repo,
        &Entries::new(),
        &repo.git_dir.join("index"),
        cache,
        false,
        IgnoreEvidence {
            rules: None,
            ignored_at_start: None,
        },
        Compare::Bytes,
    )
}

fn id_of(bytes: &[u8]) -> String {
    blob_id("sha1", bytes)
}

fn import_held_bytes(
    repo: &Repo,
    index: &std::path::Path,
    bytes: &[u8],
) -> Result<Vec<String>, crate::ChangesError> {
    import_blobs(
        repo,
        index,
        vec![BlobInput {
            len: bytes.len() as u64,
            id: id_of(bytes),
            body: InputSegment::Bytes(bytes.to_vec()),
        }],
    )
}

#[test]
fn replaced_objects_directory_never_redirects_walked_blob() {
    let (root, repo) = project("objects-directory-swap");
    let other = root.join("other");
    assert!(std::fs::create_dir(&other).is_ok());
    assert!(
        vw_platform::process_command::hidden("git")
            .arg("-C")
            .arg(&other)
            .args(["init", "-q"])
            .status()
            .is_ok_and(|s| s.success())
    );
    let objects = repo.git_dir.join("objects");
    let saved = repo.git_dir.join("objects-held");
    assert!(std::fs::rename(&objects, &saved).is_ok());
    #[cfg(unix)]
    assert!(std::os::unix::fs::symlink(other.join(".git/objects"), &objects).is_ok());
    #[cfg(windows)]
    assert!(
        vw_platform::process_command::hidden("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&objects)
            .arg(other.join(".git").join("objects"))
            .status()
            .is_ok_and(|s| s.success())
    );
    let bytes = b"held-object-directory-swap\n";
    let result = import_held_bytes(&repo, &root.join("index"), bytes);
    let other_has_blob = vw_platform::process_command::hidden("git")
        .arg("-C")
        .arg(&other)
        .args(["cat-file", "-e", &id_of(bytes)])
        .status()
        .is_ok_and(|s| s.success());
    #[cfg(unix)]
    assert!(std::fs::remove_file(&objects).is_ok());
    #[cfg(windows)]
    assert!(std::fs::remove_dir(&objects).is_ok());
    assert!(std::fs::rename(&saved, &objects).is_ok());
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(
        !other_has_blob,
        "walked bytes reached the other object store"
    );
    assert!(
        matches!(result, Err(crate::ChangesError::Stale { .. })),
        "{result:?}"
    );
}

#[test]
fn changed_linked_worktree_commondir_never_redirects_walked_blob() {
    let root = temp("linked-commondir-swap");
    let main = root.join("main");
    let other = root.join("other");
    let linked = root.join("linked");
    assert!(std::fs::create_dir(&main).is_ok());
    assert!(std::fs::create_dir(&other).is_ok());
    let git = |at: &std::path::Path, args: &[&str]| {
        vw_platform::process_command::hidden("git")
            .arg("-C")
            .arg(at)
            .args(args)
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(git(&main, &["init", "-q"]));
    assert!(git(
        &main,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "initial"
        ]
    ));
    assert!(git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked-test",
            linked.to_str().expect("test path")
        ]
    ));
    assert!(git(&other, &["init", "-q"]));
    assert!(crate::prepare_root(&root.join("data")).is_ok());
    let repo = crate::repo::discover(&linked).unwrap().unwrap();
    let commondir = repo.git_dir.join("commondir");
    let saved = std::fs::read(&commondir).expect("original commondir");
    assert!(std::fs::write(&commondir, format!("{}\n", other.join(".git").display())).is_ok());
    let bytes = b"held-commondir-swap\n";
    let result = import_held_bytes(&repo, &root.join("index"), bytes);
    let other_has_blob = git(&other, &["cat-file", "-e", &id_of(bytes)]);
    assert!(std::fs::write(&commondir, saved).is_ok());
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(
        !other_has_blob,
        "walked bytes reached the other object store"
    );
    assert!(
        matches!(result, Err(crate::ChangesError::Stale { .. })),
        "{result:?}"
    );
}

#[test]
fn linked_worktree_git_file_swap_never_redirects_walked_blob() {
    let root = temp("linked-git-dir-swap");
    let main = root.join("main");
    let other = root.join("other");
    let linked = root.join("linked");
    assert!(std::fs::create_dir(&main).is_ok());
    assert!(std::fs::create_dir(&other).is_ok());
    let git = |at: &std::path::Path, args: &[&str]| {
        vw_platform::process_command::hidden("git")
            .arg("-C")
            .arg(at)
            .args(args)
            .status()
            .is_ok_and(|status| status.success())
    };
    assert!(git(&main, &["init", "-q"]));
    assert!(git(
        &main,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "initial",
        ]
    ));
    assert!(git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked-test",
            linked.to_str().expect("test path")
        ]
    ));
    assert!(git(&other, &["init", "-q"]));
    assert!(crate::prepare_root(&root.join("data")).is_ok());
    let repo = crate::repo::discover(&linked).unwrap().unwrap();
    let payload = b"walked-file-unrelated-to-other-store\n";
    assert!(std::fs::write(linked.join("walked.txt"), payload).is_ok());
    let original_git = std::fs::read(linked.join(".git")).unwrap();
    let other_git = other.join(".git");
    swap_hook(move || {
        assert!(
            std::fs::write(
                linked.join(".git"),
                format!("gitdir: {}\n", other_git.display())
            )
            .is_ok()
        );
    });
    let mut cache = StatCache::default();
    let result = run_scan(&repo, &mut cache);
    assert!(
        matches!(result, Err(crate::ChangesError::Stale { .. })),
        "{result:?}"
    );
    let other_has_blob = vw_platform::process_command::hidden("git")
        .arg("-C")
        .arg(&other)
        .args(["cat-file", "-e", &id_of(payload)])
        .status()
        .is_ok_and(|status| status.success());
    assert!(
        !other_has_blob,
        "walked bytes reached the other object store"
    );
    assert!(std::fs::write(repo.root.join(".git"), original_git).is_ok());
    assert!(std::fs::remove_dir_all(&root).is_ok());
}

fn swap_hook(run: impl Fn() + 'static) {
    BEFORE_HASH.with(|hook| *hook.borrow_mut() = Some(Box::new(run)));
}

fn entry_id(scan: &Scan, rel: &[u8]) -> Option<String> {
    scan.entries.get(rel).map(|e| e.id.clone())
}

#[test]
fn folder_replaced_between_walk_and_hash_compares_the_file_now_there() {
    let (root, repo) = project("rename");
    let sub = repo.root.join("sub");
    assert!(std::fs::write(sub.join("f.txt"), b"walked\n").is_ok());
    let (moved, again) = (repo.root.join("sub-old"), sub.clone());
    swap_hook(move || {
        assert!(std::fs::rename(&again, &moved).is_ok());
        assert!(std::fs::create_dir(&again).is_ok());
        assert!(std::fs::write(again.join("f.txt"), b"replacement\n").is_ok());
    });
    let mut cache = StatCache::default();
    let result = run_scan(&repo, &mut cache);
    let scan = result.expect("scan");
    // The entry and the cache must agree on one file: the cached stat is the stat of the file that was hashed.
    let id = entry_id(&scan, b"sub/f.txt");
    let consistent = id.as_deref() == Some(id_of(b"replacement\n").as_str());
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(consistent, "entry {id:?} differs from the replacement file");
}

#[cfg(unix)]
#[test]
fn folder_swapped_for_a_link_between_walk_and_hash_never_reads_outside() {
    let (root, repo) = project("link");
    let sub = repo.root.join("sub");
    assert!(std::fs::write(sub.join("f.txt"), b"walked\n").is_ok());
    let outside = root.join("outside");
    assert!(std::fs::create_dir_all(&outside).is_ok());
    assert!(std::fs::write(outside.join("f.txt"), b"secret outside\n").is_ok());
    let (moved, again, target) = (repo.root.join("sub-old"), sub.clone(), outside.clone());
    swap_hook(move || {
        assert!(std::fs::rename(&again, &moved).is_ok());
        assert!(std::os::unix::fs::symlink(&target, &again).is_ok());
    });
    let mut cache = StatCache::default();
    let scan = run_scan(&repo, &mut cache).expect("scan");
    let stored = vw_platform::process_command::hidden("git")
        .arg("-C")
        .arg(&repo.root)
        .args(["cat-file", "-e", &id_of(b"secret outside\n")])
        .status()
        .is_ok_and(|status| status.success());
    let leaked = scan
        .entries
        .values()
        .any(|e| e.id == id_of(b"secret outside\n"));
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(!leaked, "the scan listed the file behind the swapped link");
    assert!(!stored, "the scan stored the outside bytes as a Git object");
}

#[cfg(windows)]
#[test]
fn folder_swapped_for_a_junction_never_stores_outside() {
    let (root, repo) = project("junction");
    let sub = repo.root.join("sub");
    assert!(std::fs::write(sub.join("f.txt"), b"walked\n").is_ok());
    let outside = root.join("outside");
    assert!(std::fs::create_dir_all(&outside).is_ok());
    assert!(std::fs::write(outside.join("f.txt"), b"secret outside\n").is_ok());
    let (moved, again, target) = (repo.root.join("sub-old"), sub.clone(), outside.clone());
    swap_hook(move || {
        assert!(std::fs::rename(&again, &moved).is_ok());
        assert!(
            vw_platform::process_command::hidden("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&again)
                .arg(&target)
                .status()
                .is_ok_and(|s| s.success())
        );
    });
    let mut cache = StatCache::default();
    let scan = run_scan(&repo, &mut cache).expect("scan");
    let stored = vw_platform::process_command::hidden("git")
        .arg("-C")
        .arg(&repo.root)
        .args(["cat-file", "-e", &id_of(b"secret outside\n")])
        .status()
        .is_ok_and(|status| status.success());
    assert!(!scan.entries.contains_key(b"sub/f.txt".as_slice()));
    assert!(!stored, "the scan stored the outside bytes as a Git object");
    assert!(std::fs::remove_dir(&sub).is_ok());
    assert!(std::fs::remove_dir_all(&root).is_ok());
}

#[test]
fn in_place_edit_cannot_pair_digests_from_two_reads() {
    let (root, repo) = project("edit");
    let path = repo.root.join("sub/f.txt");
    assert!(std::fs::write(&path, b"before\n").is_ok());
    AFTER_GIT_HASH.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            assert!(std::fs::write(&path, b"after!\n").is_ok());
        }));
    });
    let mut cache = StatCache::default();
    let result = run_scan(&repo, &mut cache);
    let paired = result.ok().and_then(|scan| {
        let id = scan.entries.get(b"sub/f.txt".as_slice())?.id.as_str();
        let digest = scan.digests.get(b"sub/f.txt".as_slice())?.as_str();
        Some((id.to_owned(), digest.to_owned()))
    });
    let expected_before = crate::files::sha256_bytes(b"before\n");
    let expected_after = crate::files::sha256_bytes(b"after!\n");
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert_ne!(paired, Some((id_of(b"before\n"), expected_after)));
    assert!(
        paired.is_none()
            || paired == Some((id_of(b"before\n"), expected_before))
            || paired == Some((id_of(b"after!\n"), crate::files::sha256_bytes(b"after!\n")))
    );
}

#[test]
fn unchanged_folders_scan_as_before() {
    let (root, repo) = project("plain");
    assert!(std::fs::write(repo.root.join("sub/f.txt"), b"same\n").is_ok());
    let mut cache = StatCache::default();
    let scan = run_scan(&repo, &mut cache).expect("scan");
    let ok = entry_id(&scan, b"sub/f.txt").as_deref() == Some(id_of(b"same\n").as_str());
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(ok);
}

#[test]
fn empty_then_missing_file_stays_consistent() {
    let (root, repo) = project("empty");
    let path = repo.root.join("sub/empty.txt");
    assert!(std::fs::write(&path, b"").is_ok());
    let mut cache = StatCache::default();
    let first = run_scan(&repo, &mut cache).expect("first scan");
    assert_eq!(entry_id(&first, b"sub/empty.txt"), Some(id_of(b"")));
    assert_eq!(
        first.digests.get(b"sub/empty.txt".as_slice()),
        Some(&crate::files::sha256_bytes(b""))
    );
    assert!(std::fs::remove_file(&path).is_ok());
    let second = run_scan(&repo, &mut cache).expect("second scan");
    assert!(!second.entries.contains_key(b"sub/empty.txt".as_slice()));
    assert!(std::fs::remove_dir_all(&root).is_ok());
}

#[test]
fn one_import_process_stores_many_walked_files() {
    let (root, repo) = project("batch");
    for n in 0..8 {
        assert!(
            std::fs::write(
                repo.root.join(format!("sub/f{n}.txt")),
                format!("body {n}\n")
            )
            .is_ok()
        );
    }
    let before = crate::objects::TEST_IMPORT_CALLS.with(std::cell::Cell::get);
    let mut cache = StatCache::default();
    let scan = run_scan(&repo, &mut cache).expect("scan");
    let after = crate::objects::TEST_IMPORT_CALLS.with(std::cell::Cell::get);
    assert_eq!(scan.entries.len(), 8);
    assert_eq!(after - before, 1, "one Git import for the batch");
    assert!(std::fs::remove_dir_all(&root).is_ok());
}

#[test]
fn sha256_repository_stores_the_walked_blob() {
    let root = temp("sha256");
    let work = root.join("repo");
    assert!(std::fs::create_dir_all(&work).is_ok());
    assert!(
        vw_platform::process_command::hidden("git")
            .arg("-C")
            .arg(&work)
            .args(["init", "-q", "--object-format=sha256"])
            .status()
            .is_ok_and(|s| s.success())
    );
    assert!(crate::prepare_root(&root.join("data")).is_ok());
    assert!(std::fs::write(work.join("f.txt"), b"sha256 content\n").is_ok());
    let repo = Repo {
        root: work.clone(),
        git_dir: work.join(".git"),
        git_dir_id: crate::origin::probe(&work.join(".git"))
            .expect("git dir")
            .id,
        destination: crate::repo::ObjectDestination::resolve(&work.join(".git"))
            .expect("object destination"),
        scope: String::new(),
        object_format: "sha256".into(),
        tracked_only: false,
    };
    let mut cache = StatCache::default();
    let scan = run_scan(&repo, &mut cache).expect("scan");
    let id = blob_id("sha256", b"sha256 content\n");
    assert_eq!(
        scan.entries.get(b"f.txt".as_slice()).map(|e| e.id.as_str()),
        Some(id.as_str())
    );
    assert!(
        vw_platform::process_command::hidden("git")
            .arg("-C")
            .arg(&work)
            .args(["cat-file", "-e", &id])
            .status()
            .is_ok_and(|s| s.success())
    );
    assert!(std::fs::remove_dir_all(&root).is_ok());
}

#[cfg(target_os = "linux")]
const SPARSE_CHILD_ENV: &str = "VW_WALKHASH_SPARSE_CHILD";

/// The peak is process-wide (`VmHWM`), so the bound is measured in a child run of this test binary
/// that executes only this test: other tests of the parallel run can never add to it. A child that
/// ran no test or printed no growth line fails the test instead of passing silently.
#[test]
fn large_sparse_tracked_file_keeps_scan_memory_bounded() {
    #[cfg(target_os = "linux")]
    if std::env::var_os(SPARSE_CHILD_ENV).is_none() {
        let name = module_path!().split_once("::").map_or("", |(_, rest)| rest);
        let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([&format!(
                "{name}::large_sparse_tracked_file_keeps_scan_memory_bounded"
            )])
            .args(["--exact", "--test-threads=1", "--nocapture"])
            .env(SPARSE_CHILD_ENV, "1")
            .output()
            .expect("run the isolated child");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "isolated sparse scan failed:\n{text}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            text.contains("SPARSE_MEMORY_KIB growth="),
            "child measured nothing:\n{text}"
        );
        return;
    }
    sparse_tracked_file_scan();
}

fn sparse_tracked_file_scan() {
    let (root, repo) = project("large-sparse-tracked");
    let path = repo.root.join("large.bin");
    let file = std::fs::File::create(&path).expect("create sparse file");
    let size = 128_u64 << 20;
    assert!(
        vw_platform::process_command::hidden("git")
            .arg("-C")
            .arg(&repo.root)
            .args(["add", "--", "large.bin"])
            .status()
            .is_ok_and(|status| status.success())
    );
    assert!(file.set_len(size).is_ok());
    drop(file);
    let mut base = Entries::new();
    base.insert(
        b"large.bin".to_vec(),
        Entry {
            mode: "100644".into(),
            id: blob_id("sha1", b""),
        },
    );
    #[cfg(target_os = "linux")]
    let before_kib = peak_memory_kib();
    let mut cache = StatCache::default();
    let scan = scan(
        &repo,
        &base,
        &repo.git_dir.join("index"),
        &mut cache,
        false,
        IgnoreEvidence {
            rules: None,
            ignored_at_start: None,
        },
        Compare::Bytes,
    )
    .expect("scan tracked sparse file");
    #[cfg(target_os = "linux")]
    {
        let growth_kib = peak_memory_kib().saturating_sub(before_kib);
        println!("SPARSE_MEMORY_KIB growth={growth_kib}");
        assert!(growth_kib < 96 * 1024, "peak memory grew {growth_kib} KiB");
    }
    let id = &scan.entries.get(b"large.bin".as_slice()).expect("entry").id;
    assert_eq!(scan.large.len(), 0, "large tracked file was not stored");
    let out = vw_platform::process_command::hidden("git")
        .arg("-C")
        .arg(&repo.root)
        .args(["cat-file", "-s", id])
        .output()
        .expect("object size");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        size.to_string()
    );
    assert!(std::fs::remove_dir_all(&root).is_ok());
}

#[cfg(target_os = "linux")]
fn peak_memory_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .expect("process status")
        .lines()
        .find_map(|line| {
            line.strip_prefix("VmHWM:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .expect("VmHWM")
}
