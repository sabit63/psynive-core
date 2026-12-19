use super::*;

#[test]
fn home_priority_and_empty_paths() {
    let explicit = Some(Path::new("explicit"));
    let configured = Some(Path::new("configured"));
    let user = Some(Path::new("user"));
    let empty = Some(Path::new(""));
    assert_eq!(
        choose(explicit, configured, user).unwrap(),
        Path::new("explicit")
    );
    assert_eq!(
        choose(None, configured, user).unwrap(),
        Path::new("configured")
    );
    assert_eq!(
        choose(None, None, user).unwrap(),
        Path::new("user/.psynive")
    );
    assert!(choose(empty, configured, user).is_err());
    assert!(choose(None, empty, user).is_err());
    assert!(choose(None, None, empty).is_err());
    assert!(choose(None, None, None).is_err());
    assert_eq!(
        Home::resolve(explicit).unwrap().dir(),
        env::current_dir().unwrap().join("explicit")
    );
}
