//! What a command answered a script the last time, which a rehearsal of the
//! script gives it again. A command has one of a set number of files, so that
//! there are never more, and a newer command may take the file of an older one.

use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::system::LockRecover;

/// The commands whose answers come from Studio.
const KEPT: [&str; 20] = [
    "l", "lc", "wait", "play", "test", "ui", "sc", "co", "cs", "status", "perf", "goto", "inp",
    "press", "type", "dev", "rec", "fps", "ps", "pl",
];
const FILES: u64 = 512;
const LONGEST: usize = 64 * 1024;

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Answer {
    /// The folder and the words of the command, with what it read from stdin.
    of: Vec<String>,
    pub(crate) text: String,
    /// What it wrote to the file of `--out`.
    pub(crate) file: Option<(PathBuf, String)>,
}

static ANSWER: Mutex<Option<Answer>> = Mutex::new(None);

fn place(of: &[String]) -> Option<PathBuf> {
    let mut hasher = DefaultHasher::new();
    of.hash(&mut hasher);
    let folder = crate::system::files::home_directory()?.join(".renium/answers");
    Some(folder.join(format!("{}.json", hasher.finish() % FILES)))
}

/// Before a command with these words runs or is rehearsed.
pub(crate) fn begin(words: &[String]) {
    let named = super::mcp::step_subcommand(words);
    let folder = std::env::current_dir().ok();
    if let Some(folder) = folder.filter(|_| named.is_some_and(|(_, name)| KEPT.contains(&name))) {
        let mut of = vec![folder.display().to_string()];
        of.extend_from_slice(words);
        *ANSWER.lock_recover() = Some(Answer {
            of,
            ..Default::default()
        });
    }
}

fn add(more: impl FnOnce(&mut Answer)) {
    if let Some(answer) = &mut *ANSWER.lock_recover() {
        more(answer);
    }
}

pub(crate) fn reads(stdin: &str) {
    add(|answer| answer.of.push(stdin.to_owned()));
}

pub(crate) fn says(line: &str) {
    add(|answer| {
        if answer.text.len() <= LONGEST {
            answer.text += line;
            answer.text.push('\n');
        }
    });
}

pub(crate) fn writes(path: &Path, body: &str) {
    add(|answer| {
        if let Ok(path) = std::path::absolute(path) {
            answer.file = Some((path, body.to_owned()));
        }
    });
}

/// Keeps what the command that ended well has answered.
pub(crate) fn keep() {
    let Some(answer) = ANSWER.lock_recover().take() else {
        return;
    };
    let written = (answer.file.as_ref()).map_or(0, |(_, body)| body.len());
    if answer.text.is_empty() || answer.text.len().max(written) > LONGEST {
        return;
    }
    let Some(path) = place(&answer.of) else {
        return;
    };
    // Nobody misses an answer that could not be kept.
    if let Ok(bytes) = serde_json::to_vec(&answer)
        && fs::write(&path, &bytes).is_err()
        && let Some(folder) = path.parent()
        && fs::create_dir_all(folder).is_ok()
    {
        let _ = fs::write(&path, &bytes);
    }
}

/// What the command that began answered the last time.
pub(crate) fn last() -> Option<Answer> {
    let of = ANSWER.lock_recover().take()?.of;
    let kept = fs::read(place(&of)?).ok()?;
    let kept = serde_json::from_slice::<Answer>(&kept).ok()?;
    (kept.of == of).then_some(kept)
}

#[test]
fn a_command_is_answered_as_the_last_time_and_no_other_one_is() {
    let test = "app::answers::a_command_is_answered_as_the_last_time_and_no_other_one_is";
    if !crate::tests::support::runs_in_its_own_process(test) {
        return;
    }
    let home = crate::tests::support::temp_dir("last-answers");
    fs::create_dir_all(&home).unwrap();
    // SAFETY: this process runs this test alone.
    unsafe {
        std::env::set_var("USERPROFILE", &home);
        std::env::set_var("HOME", &home);
    }
    let words = |text: &str| text.split(' ').map(str::to_owned).collect::<Vec<_>>();
    begin(&words("lc - -o list.json"));
    reads("return {1}");
    says("1 line written");
    writes(Path::new("list.json"), "[1]");
    keep();
    for (stdin, known) in [("return {1}", true), ("return {2}", false)] {
        begin(&words("lc - -o list.json"));
        reads(stdin);
        let last = last();
        assert_eq!(last.is_some(), known);
        if let Some(last) = last {
            assert_eq!(last.text, "1 line written\n");
            assert_eq!(last.file.unwrap().1, "[1]");
        }
    }
    begin(&words("oc key"));
    assert!(last().is_none());
    fs::remove_dir_all(home).unwrap();
}
