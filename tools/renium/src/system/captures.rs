use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};

use crate::app::timing::current_millis;

const HOUR: Duration = Duration::from_secs(60 * 60);
const KEEP_BYTES: u64 = 1 << 30;
/// The start of 2026, for short names.
const NAMES_SINCE: u64 = 1_767_225_600_000;

pub(crate) fn new_file(kind: &str, extension: &str) -> Result<PathBuf> {
    file(&format!("{kind}-{}.{extension}", new_name()))
}

/// The milliseconds of its making in base 36, one later where two are made at
/// once.
fn new_name() -> String {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = (current_millis() as u64).saturating_sub(NAMES_SINCE);
    let after = |last: u64| now.max(last + 1);
    let last = LAST
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
            Some(after(last))
        })
        .unwrap_or_default();
    let mut left = after(last);
    let mut name = Vec::new();
    while left > 0 {
        name.push(char::from_digit((left % 36) as u32, 36).unwrap_or_default());
        left /= 36;
    }
    name.iter().rev().collect()
}

fn directory() -> Result<PathBuf> {
    Ok(if cfg!(test) {
        std::env::temp_dir().join("renium-test-captures")
    } else {
        crate::app::update::user_data_dir()?.join("captures")
    })
}

/// Whether Renium named this file itself.
pub(crate) fn is_own(file: &Path) -> bool {
    directory().is_ok_and(|directory| file.parent() == Some(&directory))
}

pub(crate) fn file(name: &str) -> Result<PathBuf> {
    let directory = directory()?;
    fs::create_dir_all(&directory)
        .with_context(|| format!("Failed to create {}", directory.display()))?;
    remove_old(&directory, KEEP_BYTES);
    Ok(directory.join(name))
}

fn remove_old(directory: &Path, keep_bytes: u64) {
    let mut files = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            Some((metadata.modified().ok()?, metadata.len(), entry.path()))
        })
        .collect::<Vec<_>>();
    files.sort_by_key(|(modified, ..)| std::cmp::Reverse(*modified));
    let mut newer_bytes = 0;
    for (modified, bytes, path) in files {
        let age = modified.elapsed().unwrap_or_default();
        if age > HOUR * 24 * 7 || age > HOUR && newer_bytes >= keep_bytes {
            let _ = fs::remove_file(path);
        }
        newer_bytes += bytes;
    }
}

pub(crate) fn is_image_file_name(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".png") || lower.ends_with(".jpg") || lower.ends_with(".jpeg")
}

#[test]
fn captures_do_not_pile_up_and_recent_ones_stay() {
    let root = crate::tests::support::temp_dir("captures");
    let now = std::time::SystemTime::now();
    for (name, bytes, age_hours) in [
        ("1-first-client.mp4", 100, 0),
        ("2-second-client.mp4", 100, 0),
        ("3-yesterday.png", 1, 24),
        ("4-last-week.png", 1, 8 * 24),
    ] {
        let file = fs::File::create(root.join(name)).unwrap();
        file.set_len(bytes).unwrap();
        file.set_modified(now - HOUR * age_hours).unwrap();
    }
    let kept = || {
        let mut names = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    remove_old(&root, 1000);
    assert_eq!(
        kept(),
        [
            "1-first-client.mp4",
            "2-second-client.mp4",
            "3-yesterday.png"
        ]
    );
    remove_old(&root, 100);
    assert_eq!(kept(), ["1-first-client.mp4", "2-second-client.mp4"]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_capture_has_a_short_name_of_its_own() {
    let names = std::iter::repeat_with(new_name)
        .take(500)
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(names.len(), 500);
    assert!(names.iter().all(|name| name.len() <= 8), "{names:?}");
}
