//! The private page-to-vault path accepts a password but refuses payment and PIN fields.
//! Synthetic values remain in the fixture; the test never prints a captured value.
#![cfg(feature = "e2e-script")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;

use support::{Rig, SESSION};
use vw_browser::{Actor, ReadOptions};

// PREDICT: the base agent_secret script reads every pointed input's value, including card and PIN fields.
#[tokio::test]
async fn card_security_code_expiry_and_pin_cannot_be_saved_by_ref() {
    for field in [
        "<label>Card number<input value='4111111111119917'></label>",
        "<label>Security code<input value='991'></label>",
        "<label>Card expiry<input value='12/30'></label>",
        "<label>PIN<input value='4471'></label>",
    ] {
        let rig = Rig::new().await;
        rig.engine
            .eval(&format!("document.body.innerHTML = {field:?}"))
            .await;
        let (read, _) = rig
            .browser
            .read(SESSION, ReadOptions::default(), false, Actor::Agent)
            .await
            .unwrap();
        let reference = read["untrustedPageContent"]["refs"][0]["ref"]
            .as_str()
            .expect("field ref");
        assert!(
            rig.browser
                .capture_agent_secret(SESSION, reference)
                .await
                .is_err(),
            "a protected payment/PIN field was capturable"
        );
    }
}

#[tokio::test]
async fn password_and_visible_text_key_stay_private_and_capturable() {
    for (field, expected) in [
        (
            "<label>Password<input type='password' value='PWVAL-1'></label>",
            "PWVAL-1",
        ),
        ("<button>VISIBLE-KEY-1</button>", "VISIBLE-KEY-1"),
    ] {
        let rig = Rig::new().await;
        rig.engine
            .eval(&format!("document.body.innerHTML = {field:?}"))
            .await;
        let (read, _) = rig
            .browser
            .read(SESSION, ReadOptions::default(), false, Actor::Agent)
            .await
            .unwrap();
        let reference = read["untrustedPageContent"]["refs"][0]["ref"]
            .as_str()
            .expect("field ref");
        let captured = rig
            .browser
            .capture_agent_secret(SESSION, reference)
            .await
            .expect("private capture");
        assert_eq!(captured.value.as_str(), expected);
        if field.contains("password") {
            assert!(
                !read.to_string().contains(expected),
                "the page read must mask the password"
            );
        }
    }
}
