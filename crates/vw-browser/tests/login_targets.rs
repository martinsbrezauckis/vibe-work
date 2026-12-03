//! Which fields of a page the built-in browser accepts as a saved sign-in target. Card numbers, card security codes
//! and PINs are the person's own values, whatever the input type, however the page names them (attribute, label or
//! nearby text); an ordinary password and a user name stay targets. Uses the shared page engine and real Chromium.
#![cfg(feature = "e2e-script")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;

use support::{Rig, SESSION};
use vw_browser::{Actor, ReadOptions};

/// The sign-in role the browser gives each input of the page, in page order, by the input's name in the read.
async fn roles(rig: &Rig) -> Vec<(String, Option<String>, String)> {
    let (model, _, _) = rig
        .browser
        .observe(SESSION, ReadOptions::default())
        .await
        .unwrap();
    model
        .refs
        .iter()
        .filter(|reference| reference.tag == "input")
        .map(|reference| {
            (
                reference.name.clone(),
                reference.login.clone(),
                reference.id.clone(),
            )
        })
        .collect()
}

/// A page body and the roles its named inputs must have: (name, role) pairs.
type Case<'a> = (&'a str, &'a [(&'a str, Option<&'a str>)]);

/// Checks each case (`*` names the page's first input). A refused input has no role and its fill check fails; an
/// accepted one has the role and passes the fill check. Every mismatch is reported together.
async fn check(cases: &[Case<'_>]) {
    let rig = Rig::new().await;
    let mut failures = Vec::new();
    for (html, expected) in cases {
        rig.engine
            .eval(&format!(
                "document.body.innerHTML = {:?}",
                format!("<form method=post>{html}</form>")
            ))
            .await;
        let seen = roles(&rig).await;
        for (name, role) in *expected {
            let found = if *name == "*" {
                seen.first()
            } else {
                seen.iter().find(|(seen_name, _, _)| seen_name == name)
            };
            let Some((_, got, id)) = found else {
                failures.push(format!("{html}: no input named {name:?} in {seen:?}"));
                continue;
            };
            if got.as_deref() != *role {
                failures.push(format!(
                    "{html}: {name:?} has role {got:?}, wanted {role:?}"
                ));
            }
            let checked = rig.browser.fill_check(SESSION, id, Actor::User).await;
            if checked.is_ok() != role.is_some() {
                failures.push(format!(
                    "{html}: {name:?} fill check was ok={}, wanted {}",
                    checked.is_ok(),
                    role.is_some()
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// PREDICT: a password-type box named by a card word only in its label, or by names such as cvv2, card_cvv or
// pin_code, still gets the saved password because only the attributes are checked, as whole words.
#[tokio::test(flavor = "multi_thread")]
async fn password_typed_security_code_and_pin_boxes_are_not_sign_in_targets() {
    check(&[
        (
            "<label for=s>CVV</label><input id=s name=f3 type=password maxlength=4>",
            &[("CVV", None)],
        ),
        (
            "<label>Security code<input type=password name=f3></label>",
            &[("Security code", None)],
        ),
        (
            "<div>CVV</div><div><input type=password name=f3></div>",
            &[("CVV", None)],
        ),
        (
            "<input type=password name=cvv2 maxlength=4>",
            &[("cvv2", None)],
        ),
        ("<input type=password name=card_cvv>", &[("card_cvv", None)]),
        ("<input type=password name=card_cvc>", &[("card_cvc", None)]),
        ("<input type=password name=cvc2>", &[("cvc2", None)]),
        ("<input type=password name=pin_code>", &[("pin_code", None)]),
        ("<input type=password name=pinCode>", &[("pinCode", None)]),
        ("<input type=password name=cardPin>", &[("cardPin", None)]),
        ("<input type=password name=userPIN>", &[("userPIN", None)]),
        (
            "<label>Geheimzahl<input type=password name=x></label>",
            &[("Geheimzahl", None)],
        ),
        (
            "<label>暗証番号<input type=password name=x></label>",
            &[("暗証番号", None)],
        ),
        (
            "<label>PIN<input type=password name=x></label>",
            &[("PIN", None)],
        ),
        // Joined spellings, mixed letter case and an autocomplete token under a neutral name.
        (
            "<input type=password name=securitycode>",
            &[("securitycode", None)],
        ),
        ("<input type=password name=cardcvv>", &[("cardcvv", None)]),
        ("<input type=password name=pincode>", &[("pincode", None)]),
        ("<input type=password name=cardpin>", &[("cardpin", None)]),
        ("<input type=password name=CvV>", &[("CvV", None)]),
        ("<input type=password name=CvC>", &[("CvC", None)]),
        ("<input type=password name=PiN>", &[("PiN", None)]),
        (
            "<input type=password autocomplete=cc-csc name=f9>",
            &[("f9", None)],
        ),
        // A PIN or card word written directly next to Chinese, Japanese or Korean text.
        (
            "<label>PIN码<input type=password name=x></label>",
            &[("PIN码", None)],
        ),
        (
            "<label>PINコード<input type=password name=x></label>",
            &[("PINコード", None)],
        ),
        (
            "<label>PIN번호<input type=password name=x></label>",
            &[("PIN번호", None)],
        ),
        (
            "<label>请输入PIN<input type=password name=x></label>",
            &[("请输入PIN", None)],
        ),
        (
            "<label>CVV码<input type=password name=x></label>",
            &[("CVV码", None)],
        ),
    ])
    .await;
}

// PREDICT: a one-time code or password asked for in a listed language (or as `Einmalcode`) is not a sign-in target,
// on a password-type or a text input; only the attributes were checked, and only with English words.
#[tokio::test(flavor = "multi_thread")]
async fn one_time_codes_in_listed_languages_are_not_sign_in_targets() {
    check(&[
        (
            "<label>Einmal-Passwort<input type=password name=f1></label>",
            &[("Einmal-Passwort", None)],
        ),
        (
            "<label>Einmalpasswort<input type=password name=f1></label>",
            &[("Einmalpasswort", None)],
        ),
        (
            "<label>Vienreizējā parole<input type=password name=f1></label>",
            &[("Vienreizējā parole", None)],
        ),
        (
            "<label>Mot de passe à usage unique<input type=password name=f1></label>",
            &[("Mot de passe à usage unique", None)],
        ),
        (
            "<label>一次性密码<input type=password name=f1></label>",
            &[("一次性密码", None)],
        ),
        (
            "<label>Einmalcode<input type=password name=f1></label>",
            &[("Einmalcode", None)],
        ),
        (
            "<label>Einmal-Passwort<input autocomplete=username name=f1></label>",
            &[("Einmal-Passwort", None)],
        ),
        (
            "<label>Vienreizējā parole<input autocomplete=username name=f1></label>",
            &[("Vienreizējā parole", None)],
        ),
        (
            "<label>一次性密码<input autocomplete=username name=f1></label>",
            &[("一次性密码", None)],
        ),
        (
            "<label>Einmalcode<input autocomplete=username name=f1></label>",
            &[("Einmalcode", None)],
        ),
        // Joined spellings: of English one-time words and codes, and of a listed phrase written as one word.
        ("<input type=password name=onetimepassword>", &[("onetimepassword", None)]),
        ("<input type=password name=onetimecode>", &[("onetimecode", None)]),
        ("<input type=password name=onetimepin>", &[("onetimepin", None)]),
        ("<input type=password name=otpcode>", &[("otpcode", None)]),
        ("<input type=password name=mfacode>", &[("mfacode", None)]),
        ("<input type=password name=totpcode>", &[("totpcode", None)]),
        (
            "<label>Einmalkennwort<input type=password name=f1></label>",
            &[("Einmalkennwort", None)],
        ),
        (
            "<label>Eenmaligwachtwoord<input type=password name=f1></label>",
            &[("Eenmaligwachtwoord", None)],
        ),
        (
            "<input autocomplete=username name=onetimepassword><input autocomplete=username name=otpcode>\
             <input autocomplete=username name=mfacode>",
            &[("onetimepassword", None), ("otpcode", None), ("mfacode", None)],
        ),
        (
            "<input autocomplete=username name=securitycode><input type=password name=pw>",
            &[("securitycode", None), ("pw", Some("password"))],
        ),
        (
            "<input autocomplete=username name=pincode><input autocomplete=username name=cardcvv>",
            &[("pincode", None), ("cardcvv", None)],
        ),
    ])
    .await;
}

// PREDICT: text longer than the bound of one read (a long test id, a long label) hides the PIN or security code
// that follows it, because the sources were joined and cut to 900 or 300 characters before any word was looked for.
#[tokio::test(flavor = "multi_thread")]
async fn long_text_cannot_hide_a_protected_field() {
    let testid = format!(
        "<label>PIN<input type=password name=x data-testid=\"{}\"></label>",
        "x".repeat(1000)
    );
    let label = format!(
        "<label for=s>{}CVV</label><input id=s type=password name=f3>",
        "x ".repeat(600)
    );
    let text = format!(
        "<label>PIN<input autocomplete=username name=x data-testid=\"{}\"></label>",
        "x".repeat(1000)
    );
    let longer = format!(
        "<label>PIN<input type=password name=x data-testid=\"{}\"></label>",
        "x".repeat(30000)
    );
    check(&[
        (testid.as_str(), &[("PIN", None)]),
        (label.as_str(), &[("*", None)]),
        (text.as_str(), &[("PIN", None)]),
        // Text too long to check at all is refused, whatever words it holds.
        (longer.as_str(), &[("PIN", None)]),
    ])
    .await;
}

// PREDICT: names that only contain a card or PIN word inside another word, and an ordinary password beside card
// fields, keep their roles (the same page the helper's classifier accepts).
#[tokio::test(flavor = "multi_thread")]
async fn ordinary_passwords_and_user_names_stay_sign_in_targets() {
    check(&[
        (
            "<input type=password name=pinterest_password>",
            &[("pinterest_password", Some("password"))],
        ),
        (
            "<input type=password name=shopping_password>",
            &[("shopping_password", Some("password"))],
        ),
        (
            "<label>Password<input type=password name=login_pw></label>",
            &[("Password", Some("password"))],
        ),
        (
            "<label>User<input autocomplete=username name=customer_number></label>\
             <label>Password<input type=password autocomplete=current-password name=pw></label>\
             <label>Card number<input autocomplete=cc-number name=cc></label>\
             <label>Security code<input autocomplete=cc-csc name=csc></label>\
             <label>Name on card<input name=holder></label>",
            &[
                ("User", Some("username")),
                ("Password", Some("password")),
                ("Card number", None),
                ("Security code", None),
            ],
        ),
        (
            "<label>Login<input name=card_holder_login></label>\
             <label>Password<input type=password name=pw></label>",
            &[("Login", Some("username")), ("Password", Some("password"))],
        ),
        // A card number named only by `name` (no label, no autocomplete) never takes a saved user name.
        (
            "<input name=cardnumber><input name=card_number><input type=password name=pw>",
            &[
                ("cardnumber", None),
                ("card_number", None),
                ("pw", Some("password")),
            ],
        ),
    ])
    .await;
}

const FRAME: &str = "new Promise(resolve=>{const f=document.createElement('iframe');f.style='position:fixed;left:4px;top:40px;width:280px;height:200px';f.onload=resolve;f.srcdoc='<form method=post><label>Password <input type=password name=pw></label><input type=password name=cvv2><label>PIN <input type=password name=p></label></form>';document.body.append(f)})";
const SHADOW: &str = "(() => { const host = document.createElement('div'); document.body.append(host); const root = host.attachShadow({mode: 'open'}); root.innerHTML = '<form method=post><label>Password <input type=password name=pw></label><input type=password name=cvv2><label>PIN <input type=password name=p></label></form>'; })()";

// PREDICT: the same rule holds in a same-origin frame and in an open shadow root.
#[tokio::test(flavor = "multi_thread")]
async fn a_same_origin_frame_and_an_open_shadow_root_use_the_same_rule() {
    let mut failures = Vec::new();
    for (place, setup, frame) in [("frame", FRAME, true), ("shadow", SHADOW, false)] {
        let rig = Rig::new().await;
        rig.engine.eval("document.body.innerHTML = ''").await;
        if frame {
            rig.engine.eval_frames(setup).await;
        } else {
            rig.engine.eval(setup).await;
        }
        let seen = roles(&rig).await;
        for (name, role) in [
            ("Password", Some("password")),
            ("cvv2", None),
            ("PIN", None),
        ] {
            match seen.iter().find(|(seen_name, _, _)| seen_name == name) {
                Some((_, got, _)) if got.as_deref() == role => {}
                other => failures.push(format!(
                    "{place}: {name:?} wanted {role:?}, saw {other:?} in {seen:?}"
                )),
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
