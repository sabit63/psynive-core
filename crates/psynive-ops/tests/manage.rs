use super::*;
use psynive_core::{AcquireReflection, BeliefScope};
use std::time::Duration;

fn run(
    dir: &Path,
    action: &str,
    flags: &[&str],
    input: Option<&str>,
) -> (String, crate::Result<()>) {
    let mut out = Vec::new();
    let args = [action, "--home", home_of(dir), "--persona", "aoi"]
        .into_iter()
        .chain(flags.iter().copied())
        .map(str::to_owned);
    let result = crate::execute_with_io(
        args,
        &mut out,
        &mut std::io::sink(),
        None,
        &Cancel::new(),
        &mut input.unwrap_or_default().as_bytes(),
        input.is_some(),
    );
    (String::from_utf8(out).unwrap(), result)
}

#[test]
fn interactive_confirmation_reads_one_exact_line_and_previews_first() {
    for action in ["delete", "reset"] {
        let root = tempfile::tempdir().unwrap();
        let dir = create(root.path());
        record(&dir, "alice");
        let prompt = format!("Type aoi to {action} persona 'aoi': ");
        for line in ["", "other\naoi\n", "aoi \n"] {
            let (out, result) = run(&dir, action, &[], Some(line));
            assert_eq!(result.unwrap_err().to_string(), "Cancelled.");
            assert!(out.ends_with(&prompt), "{out}");
            assert!(out.contains("Seed: ") && out.contains("Symlink: false"));
            assert!(out.contains(dir.to_str().unwrap()));
            assert_eq!(
                Psynive::open(&dir)
                    .unwrap()
                    .list_traces("alice")
                    .unwrap()
                    .len(),
                1
            );
        }
        let (out, result) = run(&dir, action, &[], Some("aoi\r\nwrong\n"));
        result.unwrap();
        assert!(out.contains(&prompt));
        if action == "reset" {
            assert!(
                Psynive::open(&dir)
                    .unwrap()
                    .list_traces("alice")
                    .unwrap()
                    .is_empty()
            );
        } else {
            assert!(!dir.exists());
        }
    }
}

#[test]
fn force_requires_confirmation_and_dry_run_shows_lease_and_policy() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    let c = Cancel::new();
    for action in ["reset", "delete"] {
        record(&dir, "alice");
        let sdk = Psynive::open(&dir).unwrap();
        sdk.record_background(&BeliefScope::Global, "keep?", None, None, &c)
            .unwrap();
        assert!(matches!(
            sdk.acquire_reflection_lease(u32::MAX, Duration::from_secs(60), &c)
                .unwrap(),
            AcquireReflection::Acquired(_)
        ));
        drop(sdk);
        let (out, result) = run(&dir, action, &["--dry-run"], Some(""));
        result.unwrap();
        assert!(out.contains("Active lease: reflection") && !out.contains("Type aoi"));
        if action == "reset" {
            assert!(out.contains("Backgrounds: keep"));
            let (out, result) = run(&dir, action, &["--dry-run", "--drop-backgrounds"], None);
            result.unwrap();
            assert!(out.contains("Backgrounds: drop"));
        }
        let args = [
            action,
            "--home",
            home_of(&dir),
            "--persona",
            "aoi",
            "--force",
        ];
        assert_eq!(
            execute(args.into_iter().map(str::to_owned))
                .unwrap_err()
                .to_string(),
            "Confirmation required. Run it in a terminal or pass --confirm <persona_id>."
        );
        let (_, result) = run(&dir, action, &["--confirm", "aoi"], None);
        assert!(result.unwrap_err().to_string().contains("learning lease"));
        let mut flags = vec!["--confirm", "aoi", "--force"];
        if action == "reset" {
            flags.push("--drop-backgrounds");
        }
        let (out, result) = run(&dir, action, &flags, Some(""));
        result.unwrap();
        assert!(!out.contains("Type aoi"));
        if action == "reset" {
            assert!(out.contains("0 global"));
            let sdk = Psynive::open(&dir).unwrap();
            assert!(
                sdk.find_memories(
                    &psynive_core::FindMemoriesInput {
                        partner_id: "alice".into(),
                        ..Default::default()
                    },
                    &c
                )
                .unwrap()
                .items
                .is_empty()
            );
        }
    }
    assert!(!dir.exists());
}

#[test]
fn reject_invalid_flags_before_touching_the_target() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    for action in ["delete", "reset"] {
        for flags in [
            &["--persona", "aoi"][..],
            &["--home", "other"],
            &["--confirm", "aoi", "--confirm", "aoi"],
            &["--dry-run", "--dry-run"],
            &["--force", "--force"],
            &["--unknown"],
            &["--confirm"],
            &["--confirm", "--force"],
            &["--drop-backgrounds", "--drop-backgrounds"],
        ] {
            assert_eq!(
                run(&dir, action, flags, None).1.unwrap_err().to_string(),
                crate::USAGE
            );
        }
        assert_eq!(
            execute([action, "--force"].into_iter().map(str::to_owned))
                .unwrap_err()
                .to_string(),
            crate::USAGE
        );
    }
    assert_eq!(
        run(&dir, "delete", &["--drop-backgrounds"], None)
            .1
            .unwrap_err()
            .to_string(),
        crate::USAGE
    );
    assert!(dir.exists());
}

#[test]
fn interactive_reset_validates_required_files_before_confirmation() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    let check = |flags: &[&str], error: psynive_core::Error| {
        let (out, result) = run(&dir, "reset", flags, Some(""));
        assert_eq!(result.unwrap_err().to_string(), error.to_string());
        assert!(out.is_empty(), "{out}");
    };
    std::fs::remove_file(dir.join("memory.db")).unwrap();
    check(&[], psynive_core::Error::MemoryMissing);
    let (out, result) = run(&dir, "reset", &["--drop-backgrounds"], Some("aoi\n"));
    result.unwrap();
    assert!(out.contains("Type aoi to reset"));
    assert!(dir.join("memory.db").is_file());

    std::fs::remove_file(dir.join("persona.db")).unwrap();
    check(&["--drop-backgrounds"], psynive_core::Error::SeedMissing);
    let (out, result) = run(&dir, "reset", &["--dry-run"], Some(""));
    result.unwrap();
    assert!(out.contains("missing persona.db") && !out.contains("Type aoi"));
    drop(Psynive::open(&dir).unwrap());
    check(&["--force"], psynive_core::Error::SeedMissing);
}

#[cfg(unix)]
#[test]
fn interactive_reset_rejects_links_without_prompting() {
    let root = tempfile::tempdir().unwrap();
    let dir = create(root.path());
    let real = root.path().join("real");
    std::fs::rename(&dir, &real).unwrap();
    std::os::unix::fs::symlink(&real, &dir).unwrap();
    let (out, result) = run(&dir, "reset", &["--force"], Some(""));
    assert_eq!(
        result.unwrap_err().to_string(),
        psynive_core::Error::PersonaSymlink.to_string()
    );
    assert!(out.is_empty());
    let (out, result) = run(&dir, "reset", &["--dry-run"], Some(""));
    result.unwrap();
    assert!(out.contains("Cannot reset a symlinked persona") && !out.contains("Type aoi"));
    assert!(dir.is_symlink());
}

#[test]
fn missing_personas_include_the_same_listing_hint_for_preview_and_execution() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("with space/personas/aoi");
    let home = home_of(&dir);
    let expected = format!("No persona 'aoi' in {home}. Run psynive-ops ls --home '{home}'.");
    for action in ["delete", "reset"] {
        for flags in [&["--dry-run"][..], &["--confirm", "aoi"], &[]] {
            let (out, result) = run(&dir, action, flags, Some(""));
            assert!(out.is_empty());
            assert_eq!(result.unwrap_err().to_string(), expected);
        }
    }
    assert!(!dir.exists());
}
