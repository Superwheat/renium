pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) static GIT_HASH: &str = match option_env!("BUILD_GIT_HASH") {
    Some(value) => value,
    None => "unknown",
};
pub(crate) static TIMESTAMP_UNIX: &str = match option_env!("BUILD_TIMESTAMP_UNIX") {
    Some(value) => value,
    None => "0",
};
