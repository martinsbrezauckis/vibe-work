//! The saved-instruction numbers as pure state: who sets a number, who may make it newer, who removes it.
use std::path::Path;

use super::{ChannelKey, State};

const fn key(generation: u64, channel: u64) -> ChannelKey {
    (generation, channel)
}

fn open(state: &mut State, id: &str, key: ChannelKey) {
    let last = state.last;
    state.open(id, key, last);
}

#[test]
fn a_chat_that_was_never_opened_has_no_number_and_is_not_stale() {
    let mut state = State::default();
    state.saved(None);
    assert!(
        !state.stale("chat", false, None),
        "only viewed: it opens with the new text"
    );
}

#[test]
fn a_live_channel_without_a_number_is_stale_so_a_mistake_refuses_instead_of_sending_old_text() {
    let state = State::default();
    assert!(state.stale("chat", true, None));
}

#[test]
fn a_chat_opened_after_the_newest_save_is_current_until_the_next_save() {
    let mut state = State::default();
    state.saved(None);
    open(&mut state, "chat", key(1, 1));
    assert!(!state.stale("chat", true, None));
    state.saved(None);
    assert!(state.stale("chat", true, None));
}

#[test]
fn opening_again_in_the_same_process_never_makes_the_number_newer() {
    let mut state = State::default();
    open(&mut state, "chat", key(1, 1));
    state.saved(None);
    // Closed, lost, resumed again, resumed after a timeout: each is an open of the same Vibe process.
    for channel in 2..6 {
        open(&mut state, "chat", key(1, channel));
        assert!(
            state.stale("chat", true, None),
            "open {channel} must keep the older number"
        );
    }
}

#[test]
fn a_chat_opened_by_a_new_vibe_process_starts_from_the_newest_number() {
    let mut state = State::default();
    open(&mut state, "chat", key(1, 1));
    state.saved(None);
    assert!(state.stale("chat", false, None));
    open(&mut state, "chat", key(2, 1));
    assert!(
        !state.stale("chat", true, None),
        "an older process cannot hold a copy any more"
    );
}

#[test]
fn a_new_chat_id_gets_the_older_number_of_itself_and_its_source() {
    let mut state = State::default();
    open(&mut state, "source", key(1, 1));
    state.saved(None);
    open(&mut state, "other", key(1, 2));
    // The source (older) was copied: the copy is as old as the source.
    state.inherit("source", "copy");
    assert!(state.stale("copy", true, None));
    // A copy that already has a newer number of the same process takes the older one.
    state.inherit("source", "other");
    assert!(state.stale("other", true, None));
    // The source keeps its own entry.
    assert!(state.stale("source", true, None));
    // A source with no number gives nothing.
    state.inherit("unknown", "nothing");
    assert!(!state.stale("nothing", false, None));
}

#[test]
fn a_copy_of_a_chat_from_a_dead_process_takes_the_source_number_not_its_own_stale_one() {
    let mut state = State::default();
    open(&mut state, "copy", key(1, 1));
    open(&mut state, "source", key(2, 1));
    state.saved(None);
    state.inherit("source", "copy");
    assert!(state.stale("copy", true, None));
    open(&mut state, "fresh-source", key(2, 2));
    state.inherit("fresh-source", "copy");
    assert!(
        state.stale("copy", true, None),
        "the older of the two stays"
    );
}

#[test]
fn only_a_save_that_applies_to_the_chats_folder_makes_it_stale() {
    let mut state = State::default();
    let project = Path::new("/work/project");
    let nested = Path::new("/work/project/app/src");
    let other = Path::new("/work/other");
    for id in ["exact", "nested", "other"] {
        open(&mut state, id, key(1, 1));
    }
    state.saved(Some(project));
    assert!(state.stale("exact", true, Some(project)));
    assert!(
        state.stale("nested", true, Some(nested)),
        "folders above the chat's folder apply"
    );
    assert!(!state.stale("other", true, Some(other)));
    assert!(
        !state.stale("parent", false, Some(Path::new("/work"))),
        "a chat that was never opened"
    );
    // A chat whose folder is unknown counts as affected by every saved folder.
    assert!(state.stale("exact", true, None));
    assert!(!state.stale("none", false, None));
    // The personal file applies to every chat.
    state.saved(None);
    assert!(state.stale("other", true, Some(other)));
}

#[test]
fn two_saves_in_different_folders_are_both_remembered() {
    let mut state = State::default();
    let (a, b) = (Path::new("/a"), Path::new("/b"));
    open(&mut state, "in-a", key(1, 1));
    open(&mut state, "in-b", key(1, 2));
    state.saved(Some(a));
    state.saved(Some(b));
    assert!(state.stale("in-a", true, Some(a)));
    assert!(state.stale("in-b", true, Some(b)));
    // A chat reopened after both is current for both folders.
    open(&mut state, "in-a", key(2, 1));
    assert!(!state.stale("in-a", true, Some(a)));
    state.saved(Some(a));
    assert!(state.stale("in-a", true, Some(a)));
    assert!(
        !state.stale("in-a", true, Some(b)),
        "the save in folder a does not apply to a chat in b"
    );
}

#[test]
fn only_the_reload_of_a_never_used_chat_raises_a_number_and_only_for_its_channel() {
    let mut state = State::default();
    open(&mut state, "chat", key(1, 1));
    let before = state.saved(None);
    state.saved(None);
    // A reload that read the files after the first save only reaches the first save.
    state.raise("chat", key(1, 1), before);
    assert!(
        state.stale("chat", true, None),
        "the second save is still newer"
    );
    state.raise("chat", key(1, 1), 2);
    assert!(!state.stale("chat", true, None));
    // A reply for another channel changes nothing, and a number never goes back.
    open(&mut state, "chat", key(1, 2));
    state.saved(None);
    state.raise("chat", key(1, 1), 99);
    assert!(state.stale("chat", true, None));
    state.raise("chat", key(1, 2), 1);
    assert!(state.stale("chat", true, None));
}

#[test]
fn a_confirmed_end_removes_the_number_only_for_the_channel_it_was_asked_on() {
    let mut state = State::default();
    open(&mut state, "chat", key(1, 1));
    state.saved(None);
    // A late reply of an older channel finds the number of a newer one and removes nothing.
    open(&mut state, "chat", key(1, 2));
    assert!(!state.remove("chat", key(1, 1)));
    assert!(state.stale("chat", true, None));
    assert!(state.remove("chat", key(1, 2)));
    assert!(!state.stale("chat", false, None), "no copy is left");
    // The next open reads the newest number.
    state.saved(None);
    open(&mut state, "chat", key(1, 3));
    assert!(!state.stale("chat", true, None));
}

#[test]
fn saves_never_change_during_a_run_except_by_getting_newer() {
    let mut state = State::default();
    let numbers: Vec<u64> = (0..4).map(|_| state.saved(None)).collect();
    assert_eq!(numbers, [1, 2, 3, 4]);
    let folder = Path::new("/p");
    assert_eq!(state.saved(Some(folder)), 5);
    assert_eq!(state.last, 5);
}

fn peer(core: &crate::Core, id: &str, channel: ChannelKey) -> tokio::io::DuplexStream {
    let (client, server) = tokio::io::duplex(1024);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared.channels.bind_test_peer(id, conn, channel);
    server
}

#[tokio::test]
async fn a_chat_attached_on_the_new_server_before_the_pumps_reset_is_still_stale_after_it() {
    let core = crate::offline_core::start("number-reset").await;
    let channels = &core.shared.channels;
    // The new server is visible and a command already opened the chat on it; the pump calls `reset` afterwards.
    let _new_peer = peer(&core, "attached", key(2, 1));
    let _old_peer = peer(&core, "old-server", key(1, 1));
    channels.instruction_saved(None);
    assert!(channels.instruction_stale("attached", None));
    let gone = channels.reset(2);
    assert_eq!(
        gone,
        ["old-server"],
        "only the chat of the older server is dropped"
    );
    assert!(channels.has_channel("attached"));
    assert!(
        channels.instruction_stale("attached", None),
        "reset never clears a number"
    );
    // The chat of the dead server keeps its entry, but no copy of it can be attached any more: opening it on the
    // new server starts from the newest number.
    assert!(channels.instruction_stale("old-server", None));
    assert!(!channels.has_channel("old-server"));
    core.shutdown().await;
}

#[tokio::test]
async fn a_chat_whose_channel_could_not_be_opened_has_no_number() {
    // No server is ready, so the open fails before the step that records the number: nothing is recorded. A check
    // between the open and that step (a refusal that closes the channel) stays on the same side of it.
    let core = crate::offline_core::start_with("number-open-refused", |config, _| {
        config.connection_wait = std::time::Duration::from_millis(20);
    })
    .await;
    let channels = &core.shared.channels;
    channels.instruction_saved(None);
    let refused = channels
        .request_routed(
            "session/resume",
            serde_json::json!({"sessionId":"never-opened"}),
        )
        .await;
    assert!(refused.is_err());
    assert!(!channels.instruction_known("never-opened"));
    assert!(!channels.instruction_stale("never-opened", None));
    core.shutdown().await;
}

#[tokio::test]
async fn closing_and_reattaching_a_channel_never_change_the_number() {
    let core = crate::offline_core::start("number-close-lost").await;
    let channels = &core.shared.channels;
    let _first = peer(&core, "parked", key(1, 1));
    channels.instruction_saved(None);
    assert!(channels.instruction_stale("parked", None));
    // The app closes the channel (idle close, restart of the chat, a stop that was not confirmed).
    assert!(channels.close("parked").await);
    assert!(
        channels.instruction_stale("parked", None),
        "close keeps the number"
    );
    // The chat is opened again by the same Vibe process: still the older number.
    let _second = peer(&core, "parked", key(1, 2));
    assert!(
        channels.instruction_stale("parked", None),
        "reattaching keeps the number"
    );
    // Only the confirmed end of the chat that is on this very channel removes it.
    assert!(!channels.instruction_remove("parked", key(1, 1)));
    assert!(channels.instruction_remove("parked", key(1, 2)));
    assert!(!channels.instruction_known("parked"));
    core.shutdown().await;
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn case_variant_project_saves_make_the_chat_stale() {
    let mut state = State::default();
    let saved = Path::new("/Users/me/app");
    let variant = Path::new("/Users/me/App/src");
    open(&mut state, "chat", key(1, 1));
    state.saved(Some(saved));
    assert!(state.stale("chat", true, Some(variant)));
    open(&mut state, "chat", key(2, 1));
    state.saved(Some(Path::new("/Users/me/APP")));
    assert!(state.stale("chat", true, Some(variant)));
}

#[cfg(windows)]
#[test]
fn unc_project_saves_make_only_chats_in_that_folder_stale() {
    let mut state = State::default();
    open(&mut state, "in-project", key(1, 1));
    open(&mut state, "neighbor", key(1, 2));

    state.saved(Some(Path::new(r"\\?\unc\Server\Share\Project")));

    for folder in [
        r"\\server\share\project",
        r"\\?\UNC\SERVER\SHARE\PROJECT\nested",
        r"\\?\uNc\Server\Share\Project\nested",
    ] {
        assert!(
            state.stale("in-project", true, Some(Path::new(folder))),
            "{folder}"
        );
    }
    assert!(!state.stale(
        "neighbor",
        true,
        Some(Path::new(r"\\server\share\project-other")),
    ));
}

#[test]
fn folder_containment_obeys_each_platform_fold() {
    use super::folder_is_or_under;
    use vw_platform::FolderFold::{Exact, Mac, Windows};
    assert!(folder_is_or_under(
        "/Users/me/App/src",
        "/Users/me/app",
        Mac
    ));
    for chat in [r"c:\dev\app\x", "C:/Dev/app", r"\\?\C:\Dev\app"] {
        assert!(folder_is_or_under(chat, r"C:\Dev\app", Windows), "{chat}");
    }
    assert!(!folder_is_or_under("/a/App", "/a/app", Exact));
    for fold in [Exact, Mac, Windows] {
        assert!(!folder_is_or_under("/a/app2", "/a/app", fold));
        assert!(folder_is_or_under("/a", "/", fold));
    }
    assert!(folder_is_or_under(r"C:\a", "C:\\", Windows));
}

#[test]
fn case_variant_save_is_newest_for_the_chat_with_an_explicit_fold() {
    let (saved, chat, second, fold) = if cfg!(windows) {
        (
            r"C:\Users\me\app",
            r"C:\Users\me\App\src",
            r"C:\Users\me\APP",
            vw_platform::FolderFold::Windows,
        )
    } else {
        (
            "/Users/me/app",
            "/Users/me/App/src",
            "/Users/me/APP",
            vw_platform::FolderFold::Mac,
        )
    };
    let mut state = State::default();
    open(&mut state, "chat", key(1, 1));
    state.saved(Some(Path::new(saved)));
    let chat = Path::new(chat);
    assert!(state.chats["chat"].at < state.newest_for_fold(Some(chat), fold));
    state.saved(Some(Path::new(second)));
    assert_eq!(state.newest_for_fold(Some(chat), fold), 2);
}
