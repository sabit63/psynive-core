use serde_json::json;
use std::fs;
use tempfile::tempdir;

fn run(args: &[&str]) -> crate::Result<String> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    crate::execute(
        args.iter().map(|arg| (*arg).to_owned()),
        &mut out,
        &mut err,
        None,
    )?;
    Ok(String::from_utf8(out)?)
}

#[test]
fn add_records_global_and_partner_backgrounds_and_is_idempotent() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let home_arg = home.to_str().unwrap();
    run(&[
        "create",
        "--seed",
        crate::tests::SEED,
        "--persona",
        "aoi",
        "--home",
        home_arg,
    ])
    .unwrap();
    let backgrounds = root.path().join("backgrounds.json");
    fs::write(
        &backgrounds,
        json!([
            {"text":"BGADD783 shared material"},
            {"text":"BGADD783 alice material", "partner_id":"alice"},
            {"text":"BGADD783 shared material"},
            {"text":"BGADD783 alice material", "partner_id":"alice"}
        ])
        .to_string(),
    )
    .unwrap();
    let backgrounds_arg = backgrounds.to_str().unwrap();
    let args = [
        "background",
        "add",
        "--persona",
        "aoi",
        "--home",
        home_arg,
        "--backgrounds",
        backgrounds_arg,
    ];
    assert_eq!(
        run(&args).unwrap().trim_end(),
        "Recorded: 1 global backgrounds, 1 partner backgrounds. Backgrounds already present are not saved twice."
    );
    run(&args).unwrap();

    let output = run(&[
        "inspect",
        "context",
        "--persona",
        "aoi",
        "--home",
        home_arg,
        "--partner",
        "alice",
        "--query",
        "BGADD783",
    ])
    .unwrap();
    assert!(output.contains("global input ID"), "{output}");
    assert!(output.contains("partner alice input ID"), "{output}");
    assert_eq!(
        output.matches("BGADD783 shared material").count(),
        1,
        "{output}"
    );
    assert_eq!(
        output.matches("BGADD783 alice material").count(),
        1,
        "{output}"
    );
}

#[test]
fn add_reports_missing_personas_and_rejects_invalid_arguments() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let backgrounds = root.path().join("backgrounds.json");
    fs::write(&backgrounds, "[]").unwrap();
    let home_arg = home.to_str().unwrap();
    let backgrounds_arg = backgrounds.to_str().unwrap();
    let missing = run(&[
        "background",
        "add",
        "--persona",
        "absent",
        "--home",
        home_arg,
        "--backgrounds",
        backgrounds_arg,
    ])
    .unwrap_err()
    .to_string();
    assert!(missing.contains("psynive-ops ls --home"), "{missing}");

    for args in [
        vec!["background"],
        vec![
            "background",
            "remove",
            "--persona",
            "aoi",
            "--backgrounds",
            backgrounds_arg,
        ],
        vec!["background", "add", "--persona", "aoi"],
        vec!["background", "add", "--backgrounds", backgrounds_arg],
        vec![
            "background",
            "add",
            "--persona",
            "aoi",
            "--persona",
            "aoi",
            "--backgrounds",
            backgrounds_arg,
        ],
        vec![
            "background",
            "add",
            "--persona",
            "aoi",
            "--backgrounds",
            backgrounds_arg,
            "--backgrounds",
            backgrounds_arg,
        ],
        vec![
            "background",
            "add",
            "--persona",
            "aoi",
            "--home",
            home_arg,
            "--home",
            home_arg,
            "--backgrounds",
            backgrounds_arg,
        ],
    ] {
        assert_eq!(run(&args).unwrap_err().to_string(), crate::USAGE);
    }
}
