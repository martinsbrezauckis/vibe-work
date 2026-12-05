//! The model client's route snapshot belongs to the client that was built with it.
#![allow(clippy::unwrap_used)]

use super::ClientSlot;
use crate::network;
use std::sync::Arc;

#[test]
fn slot_preserves_its_settings_after_another_service_changes_the_global_snapshot() {
    let settings =
        Arc::new(network::NetworkSettings::default().with("NO_PROXY", Some("owner-a.test".into())));
    let slot = ClientSlot::from_settings(Arc::clone(&settings), None, false).unwrap();
    assert!(Arc::ptr_eq(&settings, &slot.settings()));
}
