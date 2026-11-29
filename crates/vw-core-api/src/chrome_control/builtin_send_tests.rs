//! The built-in browser follows the chat mode for form sends and retains upload cards.
use super::builtin::approval_tier;
use serde_json::json;
use vw_ask::chrome::Tier;

#[test]
fn send_free_form_actions_have_no_extra_card_in_both_active_modes() {
    for mode in ["accept-edits", "auto-approve"] {
        for args in [
            json!({"action":"click","ref":"e1"}),
            json!({"action":"type","ref":"e1","text":"hello","submit":true}),
            json!({"action":"page.dialog.accept","dialogId":"d1"}),
            json!({"action":"page.dialog.prompt","dialogId":"d1","text":"yes"}),
        ] {
            assert_eq!(approval_tier(Some(mode), &args), None, "{mode}: {args}");
        }
    }
}

#[test]
fn upload_still_has_its_card_in_accept_edits() {
    assert_eq!(
        approval_tier(
            Some("accept-edits"),
            &json!({"action":"upload","ref":"file","paths":["proof.txt"]}),
        ),
        Some(Tier::AcceptEdits)
    );
}
