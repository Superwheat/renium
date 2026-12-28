//! How Studio sets up a request, and what it says of a place without saved
//! data, in both of its builds.
use std::collections::BTreeSet;

use anyhow::Result;

const NO_BODY: u64 = 44;
const UPLOAD: u64 = 46;
const POST: u64 = 47;
const HTTP_GET: u64 = 80;
const URL: u64 = 10002;
const POST_FIELDS: u64 = 10015;
const CUSTOM_REQUEST: u64 = 10036;
/// curl's public option numbers, by the names Studio reports them with.
pub(super) const OPTIONS: [(&str, u64); 8] = [
    ("CURLOPT_URL", URL),
    ("CURLOPT_PROXY", 10004),
    ("CURLOPT_POSTFIELDS", POST_FIELDS),
    ("CURLOPT_HTTPHEADER", 10023),
    ("CURLOPT_COOKIEFILE", 10031),
    ("CURLOPT_CUSTOMREQUEST", CUSTOM_REQUEST),
    ("CURLOPT_SOCKOPTFUNCTION", 20148),
    ("CURLOPT_OPENSOCKETFUNCTION", 20163),
];
const METHOD_OPTIONS: [u64; 6] = [NO_BODY, UPLOAD, POST, HTTP_GET, POST_FIELDS, CUSTOM_REQUEST];

pub(super) const REFUSALS: [&str; 2] = [
    "You must publish this place to the web to access DataStore.",
    "You must publish this place to use MemoryStoreService.",
];

/// The function that is handed every option a builder of requests names. `sent`
/// holds the builder's calls, each as the function and its second argument.
pub(super) fn option_setter(sent: &[(u64, u64)], named: &[u64]) -> Result<u64> {
    const FEWEST: usize = 4;
    let takes_all = |target: u64| named.iter().all(|option| sent.contains(&(target, *option)));
    let setters = sent
        .iter()
        .map(|(target, _)| *target)
        .filter(|target| takes_all(*target))
        .collect::<BTreeSet<_>>();
    anyhow::ensure!(
        setters.len() == 1,
        "Studio has {} functions that are handed every named option",
        setters.len()
    );
    anyhow::ensure!(
        named.len() >= FEWEST,
        "Studio names only {} of its request options",
        named.len()
    );
    let mut after_url = sent
        .iter()
        .filter(|(target, _)| setters.contains(target))
        .skip_while(|(_, option)| *option != URL);
    anyhow::ensure!(
        !after_url.any(|(_, option)| METHOD_OPTIONS.contains(option)),
        "Studio sets a request's method after its URL"
    );
    Ok(setters.into_iter().sum())
}
