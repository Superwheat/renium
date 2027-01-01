pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) static GIT_HASH: &str = match option_env!("BUILD_GIT_HASH") {
    Some(value) => value,
    None => "unknown",
};
pub(crate) static TIMESTAMP_UNIX: &str = match option_env!("BUILD_TIMESTAMP_UNIX") {
    Some(value) => value,
    None => "0",
};

/// A commit changes no file that is compiled, and a program built after it
/// would go on naming the one before.
#[test]
fn a_build_names_the_commit_it_is_from() {
    let head = crate::system::tools::hidden_command("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output();
    let head = head.ok().filter(|head| head.status.success());
    if let Some(head) = head.filter(|_| GIT_HASH != "unknown") {
        let head = String::from_utf8_lossy(&head.stdout).into_owned();
        assert!(head.starts_with(GIT_HASH), "{GIT_HASH} is not {head}");
    }
}
