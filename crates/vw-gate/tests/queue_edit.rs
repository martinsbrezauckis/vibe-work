//! Queue editing methods are typed forwarded calls, not permission changes.
use vw_gate::{Class, classify};

#[test]
fn queue_edit_methods_are_forwarded() {
    for method in [
        "session/turn/queue/edit/start",
        "session/turn/queue/edit/save",
        "session/turn/queue/edit/cancel",
        "session/turn/queue/edit/abandon",
    ] {
        assert_eq!(classify(method), Some(Class::Forwarded), "{method}");
    }
}
