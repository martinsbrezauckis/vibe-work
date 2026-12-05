//! Native shell-end accounting for existing Stop callback receipts.
use crate::{CoreError, core::Shared};
use serde_json::{Value, json};

/// Native proof for work that was running when Stop began.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ShellStopReceipt {
    #[default]
    None,
    Tree,
    Group,
}

impl ShellStopReceipt {
    pub(crate) fn from_result(result: &Value) -> Self {
        if result["vwCommandStopped"] != true {
            Self::None
        } else if result["vwCommandDescendantsUnknown"] == true {
            Self::Group
        } else {
            Self::Tree
        }
    }

    pub(crate) fn stopped(self) -> bool {
        self != Self::None
    }

    pub(crate) fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Group, _) | (_, Self::Group) => Self::Group,
            (Self::Tree, _) | (_, Self::Tree) => Self::Tree,
            _ => Self::None,
        }
    }

    pub(crate) fn write_to(self, result: &mut Value) {
        if self.stopped() {
            result["vwCommandStopped"] = json!(true);
        }
        if self == Self::Group {
            result["vwCommandDescendantsUnknown"] = json!(true);
        }
    }
}

#[derive(Default)]
pub(super) struct CancelledCards {
    pub(super) approval: bool,
    pub(super) shell_stopped: ShellStopReceipt,
    pub(super) shell_unconfirmed: Option<CoreError>,
}

pub(super) fn cards_for_stop(shared: &Shared, ids: &[String]) -> Vec<vw_gate::OpenCallback> {
    shared
        .gate
        .open_callbacks()
        .into_iter()
        .filter(|card| ids.contains(&card.session_id))
        .collect()
}

pub(super) async fn cancel_cards_with_receipt(shared: &Shared, ids: &[String]) -> CancelledCards {
    cancel_captured_cards(shared, cards_for_stop(shared, ids)).await
}

pub(super) async fn cancel_captured_cards(
    shared: &Shared,
    cards: Vec<vw_gate::OpenCallback>,
) -> CancelledCards {
    let mut result = CancelledCards::default();
    for card in cards {
        let output = if card.kind.as_str() == "approval" {
            json!({"type":"approval","decision":{"type":"cancel_turn"}})
        } else if card.kind.as_str() == "user_input" {
            json!({"type":"user_input","result":{"answers":[],"cancelled":true}})
        } else {
            continue;
        };
        let response = shared
            .gate
            .answer_callback(&card.session_id, &card.id, output)
            .await;
        if card.kind.as_str() != "approval" {
            continue;
        }
        match response {
            Ok(reply) => {
                result.approval |= reply["accepted"] != false;
                if reply["accepted"] == true {
                    result.shell_stopped = result
                        .shell_stopped
                        .combine(ShellStopReceipt::from_result(&reply));
                }
            }
            Err(error) => {
                let error = CoreError::from_gate("callback/result", &error);
                if is_shell_unconfirmed(&error) {
                    result.shell_unconfirmed = Some(error);
                }
            }
        }
    }
    result
}

pub(super) fn is_shell_unconfirmed(error: &CoreError) -> bool {
    error.server_code.as_deref() == Some("shell_stop_unconfirmed")
}
