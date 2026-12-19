//! Compare the published method inventory with the enabled SDK features.
#![cfg(feature = "stdio")]

use agent_client_protocol::v1::schema::{AGENT_METHOD_NAMES, CLIENT_METHOD_NAMES};
use std::collections::BTreeSet;

#[test]
fn matrix_lists_every_enabled_sdk_method_once() {
    let mut sdk = BTreeSet::new();
    for methods in [
        serde_json::to_value(AGENT_METHOD_NAMES).unwrap(),
        serde_json::to_value(CLIENT_METHOD_NAMES).unwrap(),
    ] {
        for method in methods.as_object().unwrap().values() {
            sdk.insert(method.as_str().unwrap().to_owned());
        }
    }
    let mut matrix = BTreeSet::new();
    for row in include_str!("../docs/protocol-matrix.md")
        .lines()
        .filter_map(|l| l.strip_prefix("| `"))
    {
        let (method, details) = row.split_once("` | ").unwrap();
        assert_eq!(
            details.split(" | ").count(),
            4,
            "incomplete row for {method}"
        );
        assert!(
            matrix.insert(method.to_owned()),
            "duplicate method {method}"
        );
    }
    assert_eq!(matrix, sdk);
}
