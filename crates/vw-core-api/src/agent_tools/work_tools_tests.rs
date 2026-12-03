//! The agent's Libraries refusal text when the place the user named is neither a switched-on library nor a
//! knowledge base place.
//!
//! PREDICT: before the refusal named the knowledge base and a next step, it said only "No library is switched on for
//! this chat...", so an agent asked to "look at our library" with no such place kept hunting (project files, the
//! app's folder, connectors) instead of asking the user which place they meant.
use super::none_on;
use crate::knowledge_view::{KnowledgeKind, KnowledgePlace};

fn folder(name: &str) -> KnowledgePlace {
    KnowledgePlace {
        id: format!("id-{name}"),
        name: name.to_owned(),
        kind: KnowledgeKind::Folder,
        location: "/tmp/somewhere".to_owned(),
        label: None,
        note: None,
    }
}

#[test]
fn with_no_place_the_refusal_says_so_and_gives_the_next_step() {
    let text = none_on(&[]);
    assert!(text.contains("No library is switched on"), "{text}");
    assert!(
        text.contains("no places"),
        "says the knowledge base is empty: {text}"
    );
    assert!(
        text.contains("ask the user which place they mean if you cannot find it"),
        "next step: look first, ask if not found: {text}"
    );
    assert!(
        text.contains("Settings > Knowledge base"),
        "where to add it: {text}"
    );
}

#[test]
fn with_other_places_the_refusal_names_them_as_data() {
    let text = none_on(&[folder("price \"archive\""), folder("contracts")]);
    assert!(
        text.contains(r#""price \"archive\"", "contracts""#),
        "the names, quoted: {text}"
    );
    assert!(text.contains("look where it is likely to be"), "{text}");
}

/// Knowledge places are a pointer ("look here first"), never a blocker: the next step must not tell the agent to
/// stop, to ask before looking, or to stay off the computer.
#[test]
fn the_next_step_is_look_first_then_ask_if_not_found() {
    for text in [none_on(&[]), none_on(&[folder("contracts")])] {
        assert!(text.contains("look where it is likely to be"), "{text}");
        assert!(
            text.contains("ask the user which place they mean if you cannot find it"),
            "{text}"
        );
        assert!(text.contains("Settings > Knowledge base"), "{text}");
        assert!(!text.contains("Do not search"), "no search ban: {text}");
        assert!(!text.contains("ask first"), "no ask-first gate: {text}");
    }
}

#[test]
fn a_name_that_matches_nothing_gets_the_same_next_step() {
    let text = super::NOT_FOUND_NEXT;
    assert!(text.contains("look where it is likely to be"), "{text}");
    assert!(
        text.contains("ask the user which place they mean if you cannot find it"),
        "{text}"
    );
    assert!(!text.contains("Do not search"), "{text}");
    assert!(!text.contains("ask first"), "{text}");
}

#[cfg(unix)]
#[tokio::test]
async fn selected_external_vibe_environment_can_be_an_image_edit_source() {
    let f = crate::feature_test_core::Fixture::with_selected_vibe().await;
    let source = f.root.join("external/vibe-env/source.png");
    std::fs::write(&source, b"\x89PNG\r\n\x1a\n").unwrap();
    f.load("broad", &f.root, &[], false);
    let error = super::call(
        &f.core.shared,
        "broad",
        vw_agent_tools::wire::tools::IMAGE_GENERATE,
        &serde_json::json!({"prompt":"fixture", "edit":source}),
    )
    .await
    .expect_err("the fixture has no image service");
    // A source image is read; only writes inside the selected Vibe installation are refused.
    assert!(!error.contains("selected Vibe installation"), "{error}");
    f.finish().await;
}

/// `image_generate` saves under `<chat folder>/images`. When that folder is the selected Vibe installation (or
/// leads into it), the chat folder itself is outside the installation and passes the folder check, so the save
/// folder gets the same write check as the other folders the core writes, before any request is sent or counted.
/// The fixture has no key service: a request that got past the check would stop there with a different message.
#[cfg(unix)]
#[tokio::test]
async fn image_generate_refuses_to_save_into_the_selected_vibe_installation() {
    use std::sync::atomic::Ordering;
    let f = crate::feature_test_core::Fixture::with_selected_vibe_at("chat/images").await;
    let chat = f.root.join("chat");
    let runtime = chat.join("images");
    let held = |dir: &std::path::Path| {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = held(&runtime);
    f.load("chat", &chat, &[], false);
    let call = |id: &'static str| {
        let shared = f.core.shared.clone();
        async move {
            super::call(
                &shared,
                id,
                vw_agent_tools::wire::tools::IMAGE_GENERATE,
                &serde_json::json!({"prompt":"fixture"}),
            )
            .await
        }
    };
    let error = call("chat")
        .await
        .expect_err("the images folder is the installation");
    assert!(
        error.contains("the selected Vibe installation is private to Vibe Work"),
        "{error}"
    );
    assert_eq!(
        f.core.shared.work.made.load(Ordering::Relaxed),
        0,
        "no request counted"
    );
    assert_eq!(held(&runtime), before, "nothing saved in the installation");

    // Control: another chat with an ordinary images folder is not refused for this reason; it goes on to the
    // key service, which this fixture does not have.
    let other = f.root.join("other");
    std::fs::create_dir_all(other.join("images")).unwrap();
    f.load("other", &other, &[], false);
    let error = call("other")
        .await
        .expect_err("the fixture has no key service");
    assert!(!error.contains("selected Vibe installation"), "{error}");
    assert!(error.contains("no key service"), "{error}");
    f.finish().await;
}
