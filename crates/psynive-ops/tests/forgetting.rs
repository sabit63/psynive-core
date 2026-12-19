use crate::{forgetting::command, tests::create};
use std::path::Path;
use tempfile::tempdir;

fn run(args: &[&str]) -> crate::Result<String> {
    command(args.iter().map(|arg| (*arg).to_owned()))
}

#[test]
fn fresh_persona_reports_zero() {
    let root = tempdir().unwrap();
    create(root.path());
    assert_eq!(
        run(&["--persona", "aoi", "--home", root.path().to_str().unwrap()]).unwrap(),
        "Removed 0 forgotten original texts left by interrupted forgets."
    );
}

#[test]
fn rejects_missing_repeated_and_unknown_arguments() {
    for args in [
        vec![],
        vec![
            "--persona",
            "aoi",
            "--home",
            "/one",
            "--persona",
            "aoi",
            "--home",
            "/two",
        ],
        vec!["--persona", "aoi", "--home", "/one", "--unknown"],
    ] {
        assert_eq!(run(&args).unwrap_err().to_string(), crate::USAGE);
    }
}

#[test]
fn missing_persona_reports_path_without_creating_it() {
    let root = tempdir().unwrap();
    let data = root.path().join("missing");
    let error = run(&["--persona", "aoi", "--home", data.to_str().unwrap()]).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "No persona 'aoi' in {}. Run psynive-ops ls --home {}.",
            data.display(),
            crate::shell_arg(data.to_str().unwrap())
        )
    );
    assert!(!Path::new(&data).exists());
}
