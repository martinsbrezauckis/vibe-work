//! The UI's one-use check for a relay-issued error receipt before selecting an app-owned sentence.
//! Depends on vw-keyproxy's in-memory registry; called by the local core command dispatcher.

use crate::command::{CommandResult, Origin};
use crate::error::{CoreError, ErrorCode};

pub(crate) fn consume(
    origin: Origin,
    driven_by_debug_api: bool,
    receipt: &str,
    session_id: &str,
    error_type: &str,
) -> Result<CommandResult, CoreError> {
    if origin != Origin::Ui || driven_by_debug_api {
        return Err(CoreError::new(
            ErrorCode::Denied,
            "only the app window can check relay error receipts",
        ));
    }
    Ok(CommandResult::RelayErrorReceipt {
        valid: vw_keyproxy::consume_receipt(receipt, session_id, error_type),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid(result: &CommandResult) -> bool {
        match result {
            CommandResult::RelayErrorReceipt { valid } => *valid,
            _ => panic!("unexpected receipt result"),
        }
    }

    #[test]
    fn genuine_forged_replayed_and_cross_session_receipts() {
        let kind = "vibe_work_upstream_unreachable";
        let id = vw_keyproxy::issue_receipt(kind, Some("chat-a")).unwrap();
        assert!(!valid(
            &consume(Origin::Ui, false, "definitely-forged", "chat-a", kind).unwrap()
        ));
        assert!(!valid(
            &consume(Origin::Ui, false, &id, "chat-b", kind).unwrap()
        ));
        assert!(!valid(
            &consume(Origin::Ui, false, &id, "chat-a", "vibe_work_proxy_token").unwrap()
        ));
        assert!(valid(
            &consume(Origin::Ui, false, &id, "chat-a", kind).unwrap()
        ));
        assert!(!valid(
            &consume(Origin::Ui, false, &id, "chat-a", kind).unwrap()
        ));
    }

    #[test]
    fn debug_api_cannot_check_and_unbound_receipt_is_one_use() {
        let kind = "vibe_work_proxy_token";
        let id = vw_keyproxy::issue_receipt(kind, Some("chat-c")).unwrap();
        assert!(consume(Origin::DebugApi, false, &id, "chat-c", kind).is_err());
        assert!(consume(Origin::Ui, true, &id, "chat-c", kind).is_err());
        assert!(valid(
            &consume(Origin::Ui, false, &id, "chat-c", kind).unwrap()
        ));
        let unbound = vw_keyproxy::issue_receipt(kind, None).unwrap();
        assert!(valid(
            &consume(Origin::Ui, false, &unbound, "chat-c", kind).unwrap()
        ));
        assert!(!valid(
            &consume(Origin::Ui, false, &unbound, "chat-c", kind).unwrap()
        ));
        assert!(!valid(
            &consume(Origin::Ui, false, &unbound, "chat-d", kind).unwrap()
        ));
    }

    #[tokio::test]
    async fn trusted_core_command_uses_the_same_one_time_registry() {
        let core = crate::offline_core::start("relay-receipt-command").await;
        let kind = "vibe_work_proxy_token";
        let id = vw_keyproxy::issue_receipt(kind, Some("chat-core")).unwrap();
        let command = crate::Command::ConsumeRelayErrorReceipt {
            receipt: id,
            session_id: "chat-core".to_owned(),
            error_type: kind.to_owned(),
        };
        let denied = core
            .execute(Origin::DebugApi, command.clone())
            .await
            .unwrap_err();
        assert_eq!(denied.code, ErrorCode::Denied);
        assert!(valid(
            &core.execute(Origin::Ui, command.clone()).await.unwrap()
        ));
        assert!(!valid(&core.execute(Origin::Ui, command).await.unwrap()));
        core.shutdown().await;
    }
}
