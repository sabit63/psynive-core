use super::command;
use crate::tests::{create, record, reflect};
use psynive_core::ReflectionResult;
use std::path::Path;
use tempfile::tempdir;

const FAILURES: &str = "Failures (reflection skips a partner at 3):";
const REQUIRED: &str =
    "Required input bytes (reflection skips a partner above input_limit_bytes in models.json):";

fn run(dir: &Path, args: &[&str]) -> crate::Result<String> {
    command(
        args.iter()
            .copied()
            .chain(["--persona", "aoi", "--home", crate::tests::home_of(dir)])
            .map(str::to_owned),
    )
}

fn status(pending: usize, failures: &str, required: &str) -> String {
    format!(
        "Unreviewed traces: {pending}\n{FAILURES}\n  {failures}\n{REQUIRED}\n  {required}\nRejected inputs (reflection skips these partners until cleared):\n  none\nActive lease:\n  none"
    )
}

#[test]
fn fresh_persona_has_no_skipped_partners() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    assert_eq!(run(&dir, &["status"]).unwrap(), status(0, "none", "none"));
}

#[test]
fn failures_are_shown_until_cleared() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "alice");
    for _ in 0..3 {
        reflect(&dir, u32::MAX);
    }
    assert_eq!(
        run(&dir, &["status"]).unwrap(),
        status(1, "alice: 3", "none")
    );
    assert_eq!(
        run(&dir, &["clear", "--partner", "alice"]).unwrap(),
        "Cleared the reflection failures, required input bytes and rejected inputs for alice."
    );
    assert_eq!(run(&dir, &["status"]).unwrap(), status(1, "none", "none"));
    assert_eq!(
        run(&dir, &["clear", "--partner", "alice"]).unwrap(),
        "No reflection failures, required input bytes or rejected inputs for alice."
    );
}

#[test]
fn required_input_bytes_are_shown_until_cleared() {
    let root = tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "bob");
    let ReflectionResult::InputTooLarge { required_bytes } = reflect(&dir, 1).result else {
        panic!("expected oversized input")
    };
    assert_eq!(
        run(&dir, &["status"]).unwrap(),
        status(1, "none", &format!("bob: {required_bytes}"))
    );
    assert_eq!(
        run(&dir, &["clear", "--partner", "bob"]).unwrap(),
        "Cleared the reflection failures, required input bytes and rejected inputs for bob."
    );
    assert_eq!(run(&dir, &["status"]).unwrap(), status(1, "none", "none"));
}

#[test]
fn invalid_arguments_return_usage_before_opening_the_folder() {
    let root = tempdir().unwrap();
    let missing = root.path().join("personas/missing");
    for args in [
        vec!["status", "--partner", "alice"],
        vec!["clear"],
        vec!["unknown"],
    ] {
        assert_eq!(run(&missing, &args).unwrap_err().to_string(), crate::USAGE);
    }
    assert_eq!(
        command(["status"].into_iter().map(str::to_owned))
            .unwrap_err()
            .to_string(),
        crate::USAGE
    );
}

#[test]
fn active_lease_shows_the_session_and_utc_expiry() {
    use psynive_core::{AcquireReflection, Cancel, Psynive};
    let root = tempdir().unwrap();
    let dir = create(root.path());
    record(&dir, "alice");
    let AcquireReflection::Acquired(lease) = Psynive::open(&dir)
        .unwrap()
        .acquire_reflection_lease(u32::MAX, std::time::Duration::from_secs(60), &Cancel::new())
        .unwrap()
    else {
        panic!()
    };
    let expiry = chrono::DateTime::from_timestamp_millis(lease.expires_at())
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    assert!(run(&dir, &["status"]).unwrap().ends_with(&format!(
        "Active lease:\n  kind: reflection\n  partner_id: alice\n  session_id: session\n  expires_at: {expiry}"
    )));
}
