//! Regression coverage using only the host-facing API.
use psynive_core::{BeliefScope, Cancel, SearchBackgroundsInput, SharedPersona};
use std::sync::Arc;

#[test]
fn forgotten_background_disappears_from_search_and_export() {
    let dir = tempfile::tempdir().unwrap();
    let core = memnive_core::Core::open(dir.path().join("host.db")).unwrap();
    let sdk = SharedPersona::open(dir.path(), Arc::new(core)).unwrap();
    sdk.import_seed(
        &serde_json::from_str(r#"{"name":"Aoi","profile":"I listen.","beliefs":[]}"#).unwrap(),
    )
    .unwrap();
    let c = &Cancel::new();
    let scope = BeliefScope::Global;
    let id = sdk
        .record_background(&scope, "Beacon manual", None, None, c)
        .unwrap();
    let search = || {
        sdk.search_backgrounds(
            &SearchBackgroundsInput {
                partner_id: "alice",
                query: "Beacon",
                ..Default::default()
            },
            None,
            c,
        )
        .unwrap()
        .items
    };
    assert_eq!(search().len(), 1);
    assert_eq!(sdk.export_backgrounds("alice", c).unwrap()[0].input_id, id);
    assert_eq!(sdk.forget_background(&scope, &[id], c).unwrap(), [id]);
    assert!(search().is_empty());
    assert!(sdk.export_backgrounds("alice", c).unwrap().is_empty());
}
