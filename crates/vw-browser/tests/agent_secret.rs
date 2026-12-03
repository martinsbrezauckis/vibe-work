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

// PREDICT (rule before the shared fold): a PIN written next to Chinese, Japanese or Korean text, mixed-case names, a
// joined `cardcvv`, a password-type box under a cc-* autocomplete with a neutral name, and a PIN label after a long test id
// are all capturable, because each caller folded or bounded its text differently.
#[tokio::test]
async fn pins_and_codes_named_in_other_scripts_cases_or_tokens_cannot_be_saved_by_ref() {
    let long = "x".repeat(1000);
    let mut fields: Vec<String> = [
        "<label>PIN码<input value='4471'></label>",
        "<label>PINコード<input value='4471'></label>",
        "<label>PIN번호<input value='4471'></label>",
        "<label>请输入PIN<input value='4471'></label>",
        "<label>CVV码<input type=password value='991'></label>",
        "<input type=password name=CvV value='991'>",
        "<input type=password name=PiN value='4471'>",
        "<input name=cardcvv value='991'>",
        "<input type=password name=cardcvv value='991'>",
        "<input type=password autocomplete=cc-csc name=f9 value='991'>",
        "<input autocomplete=cc-number name=f9 value='4111111111119917'>",
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    fields.push(format!(
        "<label>PIN<input type=password data-testid='{long}' value='4471'></label>"
    ));
    let mut failures = Vec::new();
    for field in &fields {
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
        if rig
            .browser
            .capture_agent_secret(SESSION, reference)
            .await
            .is_ok()
        {
            failures.push(field.chars().take(80).collect::<String>());
        }
    }
    assert!(
        failures.is_empty(),
        "capturable protected fields:\n{}",
        failures.join("\n")
    );
}
