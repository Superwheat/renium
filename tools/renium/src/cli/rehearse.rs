//! `rbx ck -- COMMAND`: whether a command would run, before anybody has Studio.
//! One of Renium's is read as a start would read it, and its Luau is checked
//! against the project. Any other program runs, with each `rbx` in it only
//! checked this way.
use std::ffi::OsString;
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::queue::{self, StepKind};
use super::{Commands, StartStopPlayArgs};
use crate::app::answers;
use crate::app::mcp::{checks, step_subcommand};
use crate::app::output::{ReportedFailure, print_json_output};
use crate::automation::chunk_names::{self, Chunk, Side};
use crate::automation::luau_types::check_chunks;
use crate::automation::turn;
use crate::project::config::{self, LoadedProject};
use crate::project::unit_tests;
use crate::studio::automation::trial::changed_by;
use crate::studio::automation::{
    condition_client, read_luau_file, returning_luau_body, screen_condition, take_inline_luau,
    validate_luau_syntax, written_line,
};
use crate::system::files::discard_directory;
use crate::system::tools::{child_command, which};

/// Names the folder of a rehearsal to the `rbx` commands in it.
const REHEARSAL: &str = "RENIUM_REHEARSAL";
const COMMANDS: &str = "commands.txt";
const ENDLESS: &str = "endless";
/// The ending of what holds a file as it was before the rehearsal wrote to it.
const BEFORE: &str = "before";
/// So often the same command is no longer a wait that ends.
const REPEATS: usize = 100;
/// What reads the project's files alone, and so really runs in a rehearsal.
const OF_FILES: [&str; 14] = [
    "--version",
    "help",
    "docs",
    "ck",
    "pv",
    "sg",
    "sr",
    "f",
    "tr",
    "in",
    "bg",
    "bb",
    "q",
    "xp",
];

/// How the commands are checked.
#[derive(Clone, Default, Deserialize, Serialize)]
pub(super) struct Manner {
    pub(super) with: Vec<String>,
    /// Where the paths of `with` start.
    pub(super) folder: PathBuf,
    pub(super) types: bool,
    /// The project the check itself was given.
    pub(super) project: Option<PathBuf>,
    /// The words of a command, and what it answers.
    pub(super) say: Vec<(String, String)>,
}

/// `WORDS=ANSWER`.
pub(super) fn answer_argument(given: &str) -> Result<(String, String), String> {
    let (words, answer) = given
        .split_once('=')
        .ok_or("write WORDS=ANSWER, as in 'rbx pl={\"ok\":true}'")?;
    Ok((words.trim().into(), answer.into()))
}

fn of_play(play: &StartStopPlayArgs, chunks: &mut Vec<Chunk>) -> Result<()> {
    let fixture = crate::studio::automation::check_play(play)?;
    let mut add = |of: &str, side, text: Option<&str>| -> Result<()> {
        if let Some(text) = text.filter(|text| !screen_condition(text)) {
            chunks.push(Chunk {
                of: of.into(),
                side,
                text: returning_luau_body(text, of)?,
            });
        }
        Ok(())
    };
    let until = play.until.as_deref();
    let side = match until.and_then(condition_client) {
        Some(_) => Side::Client,
        None => Side::Server,
    };
    add("--until", side, until)?;
    add("--client-until", Side::Client, play.client_until.as_deref())?;
    add("--result", Side::Server, play.result.as_deref())?;
    add(
        "--client-result",
        Side::Client,
        play.client_result.as_deref(),
    )?;
    add("--rejoin", Side::Server, play.rejoin.as_deref())?;
    for (of, text) in fixture.iter().flat_map(|fixture| fixture.chunks()) {
        add(of, Side::Server, Some(text))?;
    }
    Ok(())
}

/// The Luau a command runs in the game. What it takes from stdin stays in it.
pub(super) fn chunks(command: &mut Commands) -> Result<Vec<Chunk>> {
    let mut chunks = Vec::new();
    match command {
        Commands::ExecuteLuau(luau) if luau.read_output.is_none() => {
            take_inline_luau(luau)?;
            let side = match (luau.server, luau.edit) {
                _ if luau.client || luau.player.is_some() && !luau.server => Side::Client,
                (true, _) => Side::Server,
                (_, true) => Side::Edit,
                _ => Side::Open,
            };
            let (of, text) = match (&luau.code, &luau.file) {
                (Some(code), _) => ("line".to_string(), code.clone()),
                (None, Some(file)) => (file.display().to_string(), read_luau_file(file)?),
                _ => return Ok(chunks),
            };
            chunks.push(Chunk { of, side, text });
        }
        Commands::WaitUntil(wait) => {
            let side = match condition_client(&wait.condition) {
                _ if wait.server => Side::Server,
                Some(_) => Side::Client,
                None if wait.client || wait.player.is_some() => Side::Client,
                None => Side::Open,
            };
            let condition = Some(wait.condition.as_str());
            let condition = condition.filter(|text| !screen_condition(text));
            for (of, text) in [("line", condition), ("--result", wait.result.as_deref())] {
                // A time to wait is no Luau.
                if let Some(text) = text.and_then(|text| returning_luau_body(text, of).ok()) {
                    let of = of.into();
                    chunks.push(Chunk { of, side, text });
                }
            }
        }
        Commands::StartStopPlay(play) => of_play(play, &mut chunks)?,
        Commands::Input(input) => {
            if let Some(result) = &input.result {
                chunks.push(Chunk {
                    of: "--result".into(),
                    side: Side::Client,
                    text: returning_luau_body(result, "result expression")?,
                });
            }
        }
        _ => {}
    }
    Ok(chunks)
}

/// A command as it runs: `lc` is `l --client`, `test` a `play`.
pub(super) fn plain(command: Commands) -> Result<Commands> {
    Ok(match command {
        Commands::ExecuteClientLuau(luau) => Commands::ExecuteLuau(luau.into_luau_args()?),
        Commands::Test(test) if test.offline.is_none() => {
            Commands::StartStopPlay(test.into_play_args())
        }
        command => command,
    })
}

type Problems = Vec<(&'static str, Vec<String>)>;

/// What a command itself asks to run in place of the project's scripts.
fn tried(command: &Commands) -> &[String] {
    match command {
        Commands::StartStopPlay(play) => &play.with,
        Commands::Test(test) => &test.with,
        Commands::Do(asked) => &asked.with,
        _ => &[],
    }
}

/// What is wrong with a command of Renium: the error it would end with, or
/// what its Luau names that is not there.
fn problems(words: &[String], manner: &Manner) -> Result<Problems> {
    let words = std::iter::once("rbx").chain(words.iter().map(String::as_str));
    let words = words.map(OsString::from).collect();
    let Some((command, project)) = crate::read_step(words)? else {
        return Ok(Vec::new());
    };
    let mut command = plain(command)?;
    let project = project.as_ref().or(manner.project.as_ref());
    let project = config::try_load_project(project.map(PathBuf::as_path), None)?;
    if let Commands::Do(asked) = &command {
        let root = std::env::current_dir()
            .ok()
            .and_then(|cwd| checks::root(&cwd));
        let names = checks::read_names(&asked.names).map_err(anyhow::Error::msg)?;
        for (name, _) in names {
            checks::find(root.as_deref(), &name).map_err(anyhow::Error::msg)?;
        }
    }
    if let Commands::Test(test) = &command
        && let (Some(asked), Some(loaded)) = (&test.offline, &project)
    {
        unit_tests::check(asked, &test.with, loaded)?;
    }
    let chunks = chunks(&mut command)?;
    let tried = tried(&command).to_vec();
    queue::check(command)?;
    for Chunk { of, text, .. } in &chunks {
        validate_luau_syntax(text).with_context(|| of.clone())?;
    }
    let Some(loaded) = project.filter(|_| !chunks.is_empty() || !tried.is_empty()) else {
        return Ok(Vec::new());
    };
    let (changed, _) = match (tried.is_empty(), manner.with.is_empty()) {
        (false, _) => changed_by(&tried, &loaded, &std::env::current_dir()?)?,
        (true, false) => changed_by(&manner.with, &loaded, &manner.folder)?,
        (true, true) => Default::default(),
    };
    for script in changed.iter().filter(|_| !tried.is_empty()) {
        if let (Some(from), Some(text)) = (&script.from, &script.now) {
            validate_luau_syntax(text).with_context(|| from.display().to_string())?;
        }
    }
    check_chunks(&loaded, &changed, &chunks, manner.types)
}

/// Why the Luau of a step ends as it begins, by the files of its project.
pub(super) fn refused(project: Option<&Path>, chunks: &[Chunk]) -> Option<String> {
    let loaded = config::try_load_project(project, None).ok()??;
    let LoadedProject { root, project, .. } = &loaded;
    chunk_names::refused(&root.join(&project.source_root), chunks)
}

fn is_renium(program: &str) -> bool {
    let name = Path::new(program)
        .file_stem()
        .and_then(|name| name.to_str());
    name.is_some_and(|name| ["rbx", "renium"].contains(&name))
}

/// `rbx ck -- COMMAND`.
pub(super) fn command(words: &[OsString], manner: &Manner) -> Result<()> {
    let texts = words.iter().map(|word| word.to_string_lossy().into_owned());
    let mut texts = texts.collect::<Vec<_>>();
    let named = is_renium(&texts[0]);
    if named {
        texts.remove(0);
    }
    if !named && !queue::names_a_command(&texts) {
        return program(words, manner);
    }
    let found = problems(&texts, manner)?;
    if let Some(turn) = queue::turn_of(&texts).filter(|turn| !turn.command.is_empty()) {
        return program(&turn.command, manner);
    }
    let mut result = json!({ "ok": true });
    for (key, lines) in found {
        result["ok"] = json!(false);
        result[key] = json!(lines);
    }
    print_json_output(&result, false)?;
    match result["ok"] == true {
        true => Ok(()),
        false => Err(ReportedFailure.into()),
    }
}

/// A folder where `rbx` and `renium` are this very program: another version in
/// the PATH would not know of the rehearsal and run in Studio.
fn own_programs(folder: &Path) -> Result<PathBuf> {
    let own = std::env::current_exe()?;
    let bin = folder.join("bin");
    fs::create_dir(&bin)?;
    for name in ["rbx", "renium"] {
        let link = bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        #[cfg(unix)]
        std::os::unix::fs::symlink(&own, link)?;
        #[cfg(windows)]
        if fs::hard_link(&own, &link).is_err() {
            fs::copy(&own, link)?;
        }
    }
    Ok(bin)
}

#[derive(Deserialize, Serialize)]
struct Ran {
    command: String,
    /// The error or the lines that are wrong.
    wrong: Vec<String>,
    /// Whether it was answered as the last time it really ran.
    #[serde(default)]
    again: bool,
}

fn ran_in(folder: &Path) -> Vec<Ran> {
    let ran = fs::read_to_string(folder.join(COMMANDS)).unwrap_or_default();
    ran.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn note(folder: &Path, ran: &Ran) -> Result<()> {
    let line = serde_json::to_string(ran)? + "\n";
    let mut commands = fs::OpenOptions::new();
    let mut commands = commands
        .append(true)
        .create(true)
        .open(folder.join(COMMANDS))?;
    Ok(commands.write_all(line.as_bytes())?)
}

/// Notes a command of a rehearsal that arrived broken.
#[cfg(windows)]
pub(crate) fn refuse(folder: &Path, error: anyhow::Error) -> Result<()> {
    let words = std::env::args().skip(1).collect::<Vec<_>>();
    let ran = Ran {
        command: checks::shown(&words),
        wrong: vec![format!("{error:#}")],
        again: false,
    };
    note(folder, &ran)?;
    Err(error)
}

/// Ends all that a process has started, from the top.
#[cfg(unix)]
fn end_below(process: u32) {
    let listed = child_command("ps")
        .args(["-A", "-o", "pid=,ppid="])
        .output();
    let listed = listed.map(|listed| listed.stdout).unwrap_or_default();
    let listed = String::from_utf8_lossy(&listed);
    let pairs = listed.lines().filter_map(|line| {
        let (process, parent) = line.trim().split_once(' ')?;
        Some((
            process.parse::<u32>().ok()?,
            parent.trim().parse::<u32>().ok()?,
        ))
    });
    let pairs = pairs.collect::<Vec<_>>();
    let mut open = std::collections::VecDeque::from([process]);
    while let Some(above) = open.pop_front() {
        for (below, _) in pairs.iter().filter(|(_, parent)| *parent == above) {
            // SAFETY: kill only takes numbers, and this process started it.
            unsafe { libc::kill(*below as libc::pid_t, libc::SIGKILL) };
            open.push_back(*below);
        }
    }
}

/// Runs a program with every `rbx` in it only checked, and tells what is wrong
/// with those.
fn program(words: &[OsString], manner: &Manner) -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let folder = format!("renium-rehearsal-{}-{now}", std::process::id());
    let folder = std::env::temp_dir().join(folder);
    fs::create_dir(&folder)?;
    let ended = program_in(&folder, words, manner);
    let given = give_back(&folder);
    discard_directory(&folder);
    ended.and(given)
}

fn program_in(folder: &Path, words: &[OsString], manner: &Manner) -> Result<()> {
    fs::write(folder.join("manner.json"), serde_json::to_vec(manner)?)?;
    let bin = own_programs(folder)?;
    let (program, arguments) = words.split_first().context("Name a command after --")?;
    let named = program.to_str().filter(|name| !name.contains(['/', '\\']));
    let path = named.map_or_else(|| Ok(program.into()), which)?;
    let around = std::env::var_os("PATH").unwrap_or_default();
    let around = std::iter::once(bin).chain(std::env::split_paths(&around));
    // Git's bash.exe for Windows only starts the one that runs the script.
    #[cfg(windows)]
    let job = crate::app::mcp::CommandJob::whole()?;
    let mut child = child_command(&path)
        .args(arguments)
        .env("PATH", std::env::join_paths(around)?)
        .env(REHEARSAL, folder)
        // Nothing happens meanwhile that a script could wait for.
        .env("BASH_FUNC_sleep%%", "() { command sleep 0.01; }")
        .spawn()
        .with_context(|| format!("Could not run {}", path.display()))?;
    #[cfg(windows)]
    job.adopt(&child);
    let endless = folder.join(ENDLESS);
    let ended = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if endless.exists() {
            #[cfg(unix)]
            end_below(child.id());
            child.kill()?;
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    #[cfg(windows)]
    drop(job);
    let ran = ran_in(folder);
    let wrong = ran.iter().filter(|ran| !ran.wrong.is_empty());
    let mut wrong = wrong
        .map(|ran| format!("rbx {}: {}", ran.command, ran.wrong.join("; ")))
        .collect::<Vec<_>>();
    if let Ok(command) = fs::read_to_string(&endless) {
        wrong.push(format!(
            "rbx {command}: asked {REPEATS} times. The script waits for an answer that a rehearsal does not know; --say 'WORDS=ANSWER' gives one to the commands with these words"
        ));
    }
    wrong.dedup();
    let ok = wrong.is_empty() && ended.success();
    let mut result = json!({ "ok": ok, "commands": ran.len() });
    let again = ran.iter().filter(|ran| ran.again).count();
    if again > 0 {
        result["answeredAsLastTime"] = json!(again);
    }
    if ran.is_empty() && ended.success() {
        result["note"] = json!("it ran no rbx command");
    }
    if !wrong.is_empty() {
        result["wrong"] = json!(wrong);
    }
    if !ended.success() {
        result["ended"] = json!(ended.to_string());
        if ran.iter().all(|ran| ran.wrong.is_empty()) && !ran.is_empty() && !endless.exists() {
            result["note"] = json!(
                "every rbx command is right. If the script looked for something in an answer, give it: --say 'WORDS=ANSWER'"
            );
        }
    }
    print_json_output(&result, false)?;
    if ok {
        Ok(())
    } else {
        Err(ReportedFailure.into())
    }
}

/// The folder of the rehearsal this command belongs to.
pub(crate) fn folder() -> Option<PathBuf> {
    std::env::var_os(REHEARSAL).map(PathBuf::from)
}

/// Checks a command of a rehearsal in place of running it, but for one that
/// only reads files, and answers for it.
pub(crate) fn answer(folder: &Path, arguments: Vec<OsString>) -> Result<()> {
    let words = arguments[1..].iter();
    let words = words.map(|word| word.to_string_lossy().into_owned());
    let asked = words.collect::<Vec<_>>();
    let words = queue::meant(asked.clone());
    let (command, plain) = (checks::shown(&words), words.join(" "));
    let name = step_subcommand(&words).map(|(_, name)| name);
    let reads = words.iter().any(|word| ["--help", "-h"].contains(&&**word))
        || name
            .or(words.first().map(String::as_str))
            .is_none_or(|name| OF_FILES.contains(&name))
            && queue::step_kind(&words) != StepKind::Edit;
    let manner = fs::read(folder.join("manner.json"))?;
    let manner = serde_json::from_slice::<Manner>(&manner)?;
    let said = manner.say.iter().find(|(words, _)| {
        let asked = words.strip_prefix("rbx ").unwrap_or(words);
        plain.contains(asked) || command.contains(asked)
    });
    let answered = match (said, reads) {
        (None, true) => crate::run_cli_from_args(arguments, None).map(|()| Vec::new()),
        _ => {
            answers::begin(&asked);
            problems(&words, &manner)
        }
    };
    let last = answers::last().filter(|_| said.is_none());
    let wrong = match &answered {
        Ok(found) => found.iter().flat_map(|(_, lines)| lines.clone()).collect(),
        Err(error) if error.is::<ReportedFailure>() => vec!["it failed".to_string()],
        Err(error) => vec![format!("{error:#}")],
    };
    let ran = Ran {
        command,
        wrong,
        again: last.is_some(),
    };
    note(folder, &ran)?;
    let alike = ran_in(folder)
        .iter()
        .filter(|other| other.command == ran.command)
        .count();
    if alike >= REPEATS {
        fs::write(folder.join(ENDLESS), &ran.command)?;
    }
    let found = answered?;
    if !found.is_empty() {
        let mut result = json!({ "ok": false });
        for (key, lines) in found {
            result[key] = json!(lines);
        }
        print_json_output(&result, false)?;
        return Err(ReportedFailure.into());
    }
    if let Some(turn) = queue::turn_of(&words).filter(|turn| !turn.command.is_empty()) {
        let copy = turn::runs_in(&turn, &std::env::current_dir()?);
        return turn::run(
            &turn.name.unwrap_or_default(),
            copy.as_deref(),
            &turn.command,
        );
    }
    match said {
        Some((_, answer)) => match written_to(&words) {
            Some(file) => {
                write(folder, file, &format!("{answer}\n"))?;
                println!("{}", written_line(answer, file));
            }
            None => println!("{answer}"),
        },
        None if reads => {}
        None if let Some(last) = last => {
            if let Some((file, body)) = last.file.filter(|(file, _)| !file.exists()) {
                write(folder, &file, &format!("{body}\n"))?;
            }
            print!("{}", last.text);
        }
        None => print_json_output(&json!({ "ok": true, "rehearsed": true }), false)?,
    }
    Ok(())
}

/// Writes to a file what the script goes on with, until the rehearsal is over.
fn write(folder: &Path, file: &Path, text: &str) -> Result<()> {
    let file = std::path::absolute(file)?;
    let mut hasher = DefaultHasher::new();
    file.hash(&mut hasher);
    let kept = folder.join(format!("{:x}.{BEFORE}", hasher.finish()));
    if let Ok(mut kept) = File::create_new(kept) {
        kept.write_all(&serde_json::to_vec(&(&file, fs::read(&file).ok()))?)?;
    }
    Ok(fs::write(file, text)?)
}

/// Leaves the files that `write` wrote to as they were before.
fn give_back(folder: &Path) -> Result<()> {
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ending| ending == BEFORE) {
            let (file, before): (PathBuf, Option<Vec<u8>>) =
                serde_json::from_slice(&fs::read(path)?)?;
            match before {
                Some(before) => fs::write(file, before)?,
                None if file.exists() => fs::remove_file(file)?,
                None => {}
            }
        }
    }
    Ok(())
}

/// The file that `l` and `lc` write what the code returned to.
fn written_to(words: &[String]) -> Option<&Path> {
    let (at, name) = step_subcommand(words)?;
    let mut rest = words[at + 1..]
        .iter()
        .filter(|_| ["l", "lc"].contains(&name));
    while let Some(word) = rest.next() {
        if ["-o", "--out"].contains(&&**word) {
            return rest.next().map(Path::new);
        }
        if let Some(file) = word.strip_prefix("--out=") {
            return Some(Path::new(file));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_given_answer_goes_to_the_file_the_command_names() {
        for (words, file) in [
            ("lc -f list.luau -o list.json", Some("list.json")),
            ("--place lobby l --out=a.txt 1", Some("a.txt")),
            ("lc 1", None),
            ("mep Workspace.Map -o map.rbxm", None),
        ] {
            let words = words.split(' ').map(str::to_owned).collect::<Vec<_>>();
            assert_eq!(written_to(&words), file.map(Path::new), "{words:?}");
        }
    }

    #[test]
    fn a_rehearsal_writes_the_file_that_the_command_wrote_the_last_time() {
        let test = "cli::rehearse::tests::a_rehearsal_writes_the_file_that_the_command_wrote_the_last_time";
        if !crate::tests::support::runs_for_a_new_user(test) {
            return;
        }
        let folder = crate::tests::support::temp_dir("rehearsed-file");
        let manner = serde_json::to_vec(&Manner::default()).unwrap();
        fs::write(folder.join("manner.json"), manner).unwrap();
        let file = folder.join("list.json");
        let words = ["rbx", "l", "return {1}", "-o", file.to_str().unwrap()].map(str::to_owned);
        answers::begin(&words[1..]);
        answers::says("1 line written");
        answers::writes(&file, "[1]");
        answers::keep();
        let rehearse = || answer(&folder, words.iter().map(OsString::from).collect());

        rehearse().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "[1]\n");
        give_back(&folder).unwrap();
        assert!(!file.exists());

        // One that is there already is what the script goes on with.
        fs::write(&file, "[2]").unwrap();
        rehearse().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "[2]");
    }

    #[cfg(unix)]
    #[test]
    fn an_endless_rehearsal_ends_the_scripts_below_it() {
        let folder = crate::tests::support::temp_dir("endless-rehearsal");
        fs::create_dir_all(&folder).unwrap();
        let below = folder.join("below.sh");
        let endless = format!(
            "echo $$ > {0}/below; echo l > {0}/{ENDLESS}; while :; do sleep 1; done",
            folder.display()
        );
        fs::write(&below, endless).unwrap();
        let script = format!("bash {}; true", below.display());
        let words = ["bash", "-c", &script].map(OsString::from);

        assert!(program_in(&folder, &words, &Manner::default()).is_err());

        let below = fs::read_to_string(folder.join("below")).unwrap();
        let runs = || {
            let mut told = child_command("ps");
            let told = told.args(["-o", "stat=", "-p", below.trim()]).output();
            let told = told.unwrap().stdout;
            !told.is_empty() && !told.starts_with(b"Z")
        };
        let ended = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            !runs()
        });
        assert!(ended, "{below}");

        // One that goes on by itself ends too.
        let endless = format!(
            "echo l > {}/{ENDLESS}; while :; do sleep 0.01; done",
            folder.display()
        );
        let words = ["bash", "-c", &endless].map(OsString::from);
        assert!(program_in(&folder, &words, &Manner::default()).is_err());
        discard_directory(&folder);
    }

    #[test]
    fn the_luau_of_a_command_is_checked_for_the_side_it_runs_on() {
        for (words, expected) in [
            (vec!["l", "Clock.now()"], "line Open Clock.now()"),
            (
                vec!["l", "--server", "Clock.now()"],
                "line Server Clock.now()",
            ),
            (
                vec!["lc", "return Shop.isOpen()", "-p", "1"],
                "line Client return Shop.isOpen()",
            ),
            (vec!["wait", "30s"], ""),
            (vec!["wait", "Shop.Window"], ""),
            (
                vec!["wait", "Round.isOn()", "--server"],
                "line Server return (Round.isOn()\n)",
            ),
            (
                vec![
                    "test",
                    "--until",
                    "Round.isOn()",
                    "--client",
                    "Shop.items()",
                ],
                "--until Server return (Round.isOn()\n)|--client-result Client return (Shop.items()\n)",
            ),
            (
                vec![
                    "test",
                    "--setup",
                    "Round.open()",
                    "--teardown",
                    "Round.close()",
                ],
                "setup Server return (Round.open()\n)|teardown Server return (Round.close()\n)",
            ),
            (
                vec!["wait", "Round.isOn()"],
                "line Open return (Round.isOn()\n)",
            ),
            (
                vec![
                    "play",
                    "-s",
                    "--client-until",
                    "Shop.isOpen()",
                    "--result",
                    "Round.score()",
                ],
                "--client-until Client return (Shop.isOpen()\n)|--result Server return (Round.score()\n)",
            ),
            (
                vec!["test", "--rejoin", "Round.left()"],
                "--rejoin Server return (Round.left()\n)",
            ),
            (vec!["sc", "a.png"], ""),
        ] {
            let args = words
                .iter()
                .map(|word| word.to_string())
                .collect::<Vec<_>>();
            let mut command = plain(queue::read(&args).unwrap()).unwrap();
            let chunks = chunks(&mut command).unwrap().into_iter();
            let chunks =
                chunks.map(|chunk| format!("{} {:?} {}", chunk.of, chunk.side, chunk.text));
            assert_eq!(chunks.collect::<Vec<_>>().join("|"), expected, "{words:?}");
        }
    }
}
