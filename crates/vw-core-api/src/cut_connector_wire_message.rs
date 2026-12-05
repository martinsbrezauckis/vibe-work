//! The closed request schema for the guarded Vibe Cut adapter.

use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Message {
    pub(super) token: String,
    pub(super) session: String,
    pub(super) attachment: String,
    pub(super) request: Operation,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Operation {
    Attach {},
    Detach {},
    List {
        generation: String,
        cursor: Option<String>,
    },
    Call {
        generation: String,
        name: String,
        arguments: serde_json::Map<String, Value>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn adapter_wire_only_admits_attachment_and_tool_requests() {
        let mut unexpected = Vec::new();
        for (request, allowed) in [
            (json!({"op":"attach"}), true),
            (json!({"op":"detach"}), true),
            (
                json!({"op":"list", "generation":"g", "cursor":"page"}),
                true,
            ),
            (json!({"op":"list", "generation":"g", "cursor":null}), true),
            (
                json!({"op":"call", "generation":"g", "name":"project_state", "arguments":{"field":"value"}}),
                true,
            ),
            (json!({"op":"start"}), false),
            (json!({"op":"attach", "command":"unscoped"}), false),
            (json!({"op":"detach", "command":"unscoped"}), false),
            (
                json!({"op":"list", "generation":"g", "command":"unscoped"}),
                false,
            ),
            (
                json!({"op":"call", "generation":"g", "name":"project_state", "arguments":{}, "command":"unscoped"}),
                false,
            ),
        ] {
            let envelope =
                json!({"session":"chat", "attachment":"a", "token":"b", "request":request});
            let parsed = serde_json::from_slice::<Message>(envelope.to_string().as_bytes());
            if parsed.is_ok() != allowed {
                unexpected.push((request.clone(), parsed.is_ok(), allowed));
            }
            if let (Ok(message), true) = (parsed, allowed) {
                assert_eq!(message.session, "chat");
                assert_eq!(message.attachment, "a");
                assert_eq!(message.token, "b");
                let decoded = match message.request {
                    Operation::Attach {} => json!({"op":"attach"}),
                    Operation::Detach {} => json!({"op":"detach"}),
                    Operation::List { generation, cursor } => {
                        json!({"op":"list", "generation":generation, "cursor":cursor})
                    }
                    Operation::Call {
                        generation,
                        name,
                        arguments,
                    } => {
                        json!({"op":"call", "generation":generation, "name":name, "arguments":arguments})
                    }
                };
                assert_eq!(decoded, request);
            }
        }
        assert!(
            unexpected.is_empty(),
            "(request, parsed, expected): {unexpected:?}"
        );
    }
}
