//! Keeps the steps of a call as a check of the project, and runs it again.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use regex::Regex;
use serde_json::Value;

use super::batch::{Queued, named};
use super::checks::{self, ByChance, Check, Compared, Line, compare, facts};
use super::turns::{Stop, Turn};
use super::{
    Images, OwnedSteps, Server, Step, collect_image_paths_from_json, extract_step_images,
    is_play_start_step, is_play_stop_step, option_value, project_step_output, replies, step_output,
    step_projection, step_subcommand, with_step_place, without_launch_nonce, worker,
};
use crate::cli::queue::{self, StepKind, step_kind};
use crate::cli::{Commands, DoArgs};
use crate::project::config::{distrust, may_change};
use crate::project::experience::resolve_experience_place;
use crate::project::version_control::ensure_renium_local_state_ignored;
use crate::project::workflows::project_scripts;
use crate::studio::headless;
use crate::system::LockRecover;
use crate::system::captures::is_image_file_name;
use crate::system::files::atomic_write_file;

const PLAYERS: [&str; 4] = ["-p", "--players", "-n", "--clients"];

/// The open Play sessions by their place.
pub(super) type Open = HashMap<String, Session>;

#[derive(Clone, Default)]
pub(super) struct Session {
    start: Vec<String>,
    /// Something ran in it, or it went on from an earlier one.
    used: bool,
}

#[derive(Default)]
pub(super) struct Memory {
    open: Mutex<Open>,
    /// What each check answered in a run that differed, for `--accept`.
    seen: Mutex<HashMap<PathBuf, Seen>>,
}

/// The answers of a run and what came with them.
type Seen = (Vec<Line>, Heard);

/// The errors a run raised, and what came with its answers by chance as well.
#[derive(Clone, Default)]
struct Heard {
    errors: Vec<String>,
    also: Vec<String>,
}

/// A step of a call and what it answered.
#[derive(Clone)]
pub(super) struct Ran {
    pub(super) number: usize,
    pub(super) line: Line,
    /// The errors its answer told.
    pub(super) errors: Vec<String>,
    /// What came with it by chance as well.
    pub(super) also: Vec<String>,
}

#[derive(Default)]
pub(super) struct Replayed {
    pub(super) text: String,
    /// The result in a few words.
    verdict: String,
    pub(super) failed: bool,
    pub(super) images: Vec<replies::Image>,
    /// The steps that ran, for a call that keeps them under another name.
    pub(super) lines: Vec<Line>,
}

/// What a step has at hand while its call runs.
pub(super) struct Running<'a> {
    pub(super) worker: &'a mut Option<worker::Worker>,
    pub(super) turn: &'a Turn,
    pub(super) owned: &'a mut OwnedSteps,
    /// Which pictures the call asked for, where it said so.
    pub(super) images: Option<Images>,
}

/// What a start did not say on its line.
#[derive(Default)]
pub(super) struct Started {
    pub(super) taken: Vec<String>,
    /// It went on with a session or with saves of an earlier start.
    pub(super) joined: bool,
}

struct Asked {
    check: Check,
    /// The steps as this run has them, with the answers it is compared with.
    steps: Vec<Line>,
    /// Where the answers are kept, unless they are not the check's own.
    root: Option<PathBuf>,
    cwd: PathBuf,
    /// The scripts it runs instead of the project's, by full paths.
    with: Vec<String>,
}

struct Answer {
    args: Vec<String>,
    text: String,
    facts: Option<String>,
}

#[derive(Default)]
struct Round {
    answers: Vec<Answer>,
    joined: bool,
    restarted: bool,
    failed: Option<usize>,
    /// How many of its changes in Edit could not be undone.
    stay: usize,
}

struct Settled {
    round: Round,
    /// The errors of the runs, also of one before the last, each once.
    errors: Vec<String>,
    /// What came in one of the runs and is up to chance as well.
    chance: ByChance,
    /// What the runs said is wrong with sounds.
    sounds: Vec<String>,
    /// The numbers of the steps whose whole answer is left open, and whether
    /// any other gave something to compare.
    open: Vec<usize>,
    compares: bool,
    differences: Vec<(usize, String)>,
    /// Some of them are not the same in both runs.
    unsteady: bool,
    /// What one run had otherwise and the other as it was kept.
    once: Vec<String>,
    varied: Vec<String>,
    /// What only this version of Renium tells.
    news: Vec<String>,
    /// What an earlier version left open without saying so.
    left_open: Vec<String>,
    /// The kept answers and the new ones, each open where the runs varied.
    kept: Vec<Line>,
    seen: Vec<Line>,
}

type Exec<'a> = dyn FnMut(&[String], Option<&str>, bool) -> Step + 'a;

/// Luau in Edit that adds to the place, so a second run would add again.
pub(crate) fn builds(code: &str) -> bool {
    static BUILDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"Instance\.new|\.Parent\s*=[^=]|\.Source\s*=[^=]|:(?:Destroy|Clone|ClearAllChildren|UpdateSourceAsync|SetAttribute|AddTag|RemoveTag|PivotTo|Fill\w+|WriteVoxels)\(|(?:workspace|game)\b[\w.:()\x22'\[\]]*\.\w+\s*=[^=]",
        )
        .unwrap()
    });
    BUILDS.is_match(code)
}

/// Whether a step changes the place in Edit, which a check undoes when it ends.
fn changes_edit(line: &Line) -> bool {
    let Ok(Commands::ExecuteLuau(luau)) = queue::read(&line.args) else {
        return false;
    };
    let code = luau.inline_code.or(luau.code).filter(|code| code != "-");
    let code = code.or_else(|| line.stdin.clone());
    luau.edit && code.is_none_or(|code| builds(&code))
}

/// The last step that Studio can undo. Two in a row that chunks made differ,
/// and one with changes of Studio itself is named after the one below it.
const LAST_CHANGE: &str = "local _, name = game:GetService('ChangeHistoryService'):GetCanUndo() return `[{string.gsub(tostring(name), ' %(read%)$', '')}]`";

/// Runs before the first change of a check in Edit. While there is something to
/// redo a chunk gets a step only for a change that the plugin sees, so this drops
/// it, as the change itself does.
const NEW_STEPS: &str = "game:GetService('ChangeHistoryService'):SetWaypoint('rbx (read)')";

/// Runs instead in a Studio that keeps no steps to undo: it keeps them until
/// `undo`.
const KEEP_STEPS: &str = "local history = game:GetService('ChangeHistoryService') history:SetEnabled(false) history:SetEnabled(true)";

/// Whether the Studio of a place keeps no steps to undo, which only one without
/// a window says of itself.
fn keeps_no_steps(exec: &mut Exec, place: &str) -> bool {
    let status = ["status", "--json"].map(str::to_owned);
    let status = exec(&with_step_place(&status, Some(place)), None, false);
    let status = step_output(&status.text).unwrap_or_default();
    let clients = status["clients"].as_array().into_iter().flatten();
    let mut pids = clients.filter_map(|client| u32::try_from(client["pid"].as_u64()?).ok());
    pids.any(|pid| headless::of(pid).is_some_and(|engine| engine.changed_at().is_some()))
}

/// Undoes so many steps as long as each is one that a chunk made, with those of
/// Studio on top of them, and gives how many it left. `forget` ends KEEP_STEPS.
fn undo(steps: usize, forget: bool) -> String {
    let forget = match forget {
        true => "history:SetEnabled(false) history:ResetWaypoints()",
        false => "",
    };
    format!(
        "local history, left = game:GetService('ChangeHistoryService'), {steps} while left > 0 do local _, name = history:GetCanUndo() local step, own = string.gsub(name or '', ' %(read%)$', '') if step ~= 'rbx l' and step ~= 'rbx l ' then break end history:Undo() left += own - 1 end {forget} return left"
    )
}

/// Runs a chunk of a check's own in Edit and gives what it returned.
fn in_edit(exec: &mut Exec, code: &str, place: &str, ends: bool) -> String {
    let args = with_step_place(&["l", "--edit", code].map(str::to_owned), Some(place));
    let told = exec(&args, None, ends).text;
    checks::facts(&args, &told)
}

fn without_push(args: &mut Vec<String>) {
    while let Some(at) = args
        .iter()
        .position(|arg| arg == "--push" || arg.starts_with("--push="))
    {
        let paths = args[at + 1..]
            .iter()
            .take_while(|arg| !arg.starts_with('-'));
        let end = at + 1 + paths.count();
        args.drain(at..end);
    }
}

fn without_restart(args: &mut Vec<String>) {
    let Some((at, command)) = step_subcommand(args) else {
        return;
    };
    let start = (command == "play").then(|| "-s".to_string());
    for at in (at + 1..args.len()).rev() {
        if matches!(args[at].as_str(), "-r" | "--restart") {
            args.splice(at..=at, start.clone());
        }
    }
}

/// The first start of a check has the real saves in its copy, not what an
/// earlier test left there.
fn without_earlier_saves(args: &mut [String]) {
    for at in 1..args.len() {
        if args[at] == "--saves=copy" || args[at] == "copy" && args[at - 1] == "--saves" {
            args[at] = args[at].replace("copy", "fresh");
        }
    }
}

/// Captures get a file of their own again, not the one this call named.
fn without_capture_names(args: &mut Vec<String>) {
    let media = |name: &str| is_image_file_name(name) || name.ends_with(".mp4");
    let written = match queue::read(args) {
        Ok(Commands::Shot(shot)) => shot.path,
        Ok(Commands::RecordStart(record)) => record.output,
        _ => None,
    };
    let (mut at, mut shot) = (0, false);
    while at < args.len() {
        let (flag, value) = args[at].split_once('=').unwrap_or((&args[at], ""));
        let takes = matches!(flag, "--shot" | "-o" | "--output");
        let names = written.as_deref() == Some(Path::new(&args[at]));
        let words = if takes && media(value) || names {
            1
        } else if takes && args.get(at + 1).is_some_and(|next| media(next)) {
            2
        } else {
            at += 1;
            continue;
        };
        shot |= flag == "--shot";
        args.drain(at..at + words);
    }
    if shot {
        args.push("--shot".into());
    }
}

/// The step as a check runs it, or nothing for one that changes the place or
/// reads source.
fn repeatable(line: &Line, cwd: &Path, playing: bool) -> Option<Line> {
    let mut args = line.args.clone();
    match queue::read(&args).ok()? {
        Commands::StartStopPlay(_) | Commands::Test(_) => {
            without_push(&mut args);
        }
        Commands::ExecuteLuau(luau) => {
            let in_play = luau.server || luau.client || luau.player.is_some();
            if luau.edit || !playing && !in_play {
                let code = match (luau.inline_code.or(luau.code), luau.file) {
                    (Some(code), _) if code != "-" => code,
                    (_, Some(file)) => std::fs::read_to_string(cwd.join(file)).ok()?,
                    _ => line.stdin.clone()?,
                };
                if builds(&code)
                    && !luau.edit
                    && let Some((at, _)) = step_subcommand(&args)
                {
                    args.insert(at + 1, "--edit".into());
                }
            }
        }
        Commands::Shot(shot)
            if (shot.studio || !playing && !shot.client && shot.player.is_none())
                && shot.run.as_deref().is_some_and(builds) =>
        {
            return None;
        }
        Commands::Do(_)
        | Commands::Help(_)
        | Commands::CheckLuau(_)
        | Commands::ScriptSearch(_)
        | Commands::ScriptGrep(_)
        | Commands::ScriptRead(_)
        | Commands::View(_)
        | Commands::ExplainPath(_)
        | Commands::ProjectValidate(_)
        | Commands::Docs(_)
        | Commands::ListClients(_)
        | Commands::AssetSearch(_)
        | Commands::JobStatus(_)
        | Commands::LiveStatus(_)
        | Commands::StudioStatus(_)
        | Commands::LinkStatus(_) => return None,
        _ if step_kind(&args).writes() => return None,
        _ => {}
    }
    without_capture_names(&mut args);
    Some(Line {
        args,
        ..line.clone()
    })
}

/// Why a step has no business in a check, which can be another person's: it
/// chooses programs, or names files that they read when they start.
fn reaches_out(args: &[String], root: &Path) -> Option<String> {
    let why = distrust(root)?;
    if queue::chooses_programs(args) {
        return Some(format!(
            "It sets which programs Renium runs or which projects it trusts. {why}"
        ));
    }
    let mut files = queue::named_files(args).into_iter();
    let file = files.find(|file| !may_change(root, file))?;
    Some(format!("It names {}. {why}", file.display()))
}

/// Whether the step fails without a Play session.
fn plays(args: &[String]) -> bool {
    match queue::read(args) {
        Ok(
            Commands::ExecuteClientLuau(_)
            | Commands::Input(_)
            | Commands::Press(_)
            | Commands::Type(_)
            | Commands::Goto(_),
        ) => true,
        Ok(Commands::ExecuteLuau(luau)) => luau.server || luau.client || luau.player.is_some(),
        Ok(Commands::WaitUntil(wait)) => wait.server || wait.client || wait.player.is_some(),
        Ok(Commands::Shot(shot)) => shot.client || shot.player.is_some(),
        Ok(Commands::RecordStart(record)) => record.client || record.player.is_some(),
        Ok(Commands::GetConsoleOutput(console)) => {
            console.client || console.server || console.player.is_some()
        }
        Ok(Commands::Ui(ui)) => ui.player.is_some() || ui.target.is_empty(),
        Ok(Commands::StudioPlugins(plugins)) => plugins.player.is_some(),
        _ => false,
    }
}

/// What a `do` step asks for; nothing for another step or its help.
fn names_checks(args: &[String]) -> Option<DoArgs> {
    matches!(step_subcommand(args), Some((_, "do"))).then_some(())?;
    match queue::read(args) {
        Ok(Commands::Do(given)) => Some(given),
        _ => None,
    }
}

fn place_of(args: &[String]) -> String {
    option_value(args, &["--place"])
}

impl Memory {
    pub(super) fn open(&self) -> Open {
        self.open.lock_recover().clone()
    }

    pub(super) fn note_session(&self, args: &[String], step: &Step) -> Started {
        note_session(&mut self.open.lock_recover(), args, &step.text)
    }
}

/// A restart goes on with the saves, players, device and network of the start
/// before it: what the session of a start has and its line does not say.
fn note_session(open: &mut Open, args: &[String], text: &str) -> Started {
    let mut started = Started::default();
    if is_play_stop_step(args) {
        open.remove(&place_of(args));
    } else if is_play_start_step(args) {
        let answer = step_output(text).unwrap_or_default();
        let mut take = |names: &[&str], value: Option<String>| {
            if let Some(value) = value.filter(|_| option_value(args, names).is_empty()) {
                started.taken.extend([names[0].to_owned(), value]);
            }
        };
        let separate = answer["saves"]["separate"] == true;
        take(&["--saves"], separate.then(|| "copy".into()));
        let players = answer["players"].as_u64();
        take(&PLAYERS, players.map(|players| players.to_string()));
        let device = answer["device"]["device"]["name"].as_str();
        take(&["--device"], device.map(str::to_owned));
        take(&["--net"], answer["net"].as_str().map(str::to_owned));
        let times = answer["slower"].as_f64();
        take(&["--pf"], times.map(|times| format!("{times}x")));
        let running = answer["alreadyRunning"] == true;
        started.joined = running || separate && option_value(args, &["--saves"]) != "fresh";
        let session = || Session {
            start: [args, &started.taken].concat(),
            used: started.joined,
        };
        if answer["stopped"] == true {
            open.remove(&place_of(args));
        } else if running {
            open.entry(place_of(args)).or_insert_with(session);
        } else if answer["launchNonce"].is_string() {
            open.insert(place_of(args), session());
        }
    } else if !step_kind(args).reads()
        && let Some(session) = open.get_mut(&place_of(args))
    {
        session.used = true;
    }
    started
}

/// The steps a check can run again, and the numbers of the others.
fn repeatables(ran: &[Ran], mut open: Open, cwd: &Path) -> (Vec<Ran>, Vec<usize>) {
    let (mut kept, mut left) = (Vec::new(), Vec::new());
    let mut begun = HashSet::new();
    for step in ran {
        let place = place_of(&step.line.args);
        match repeatable(&step.line, cwd, open.contains_key(&place)) {
            Some(mut line) => {
                if begun.insert(place.clone()) && is_play_start_step(&line.args) {
                    without_restart(&mut line.args);
                }
                kept.push(Ran {
                    number: step.number,
                    line,
                    errors: Vec::new(),
                    also: Vec::new(),
                });
            }
            None => left.push(step.number),
        }
        if is_play_stop_step(&step.line.args) {
            open.remove(&place);
        } else if is_play_start_step(&step.line.args)
            && (!matches!(step_subcommand(&step.line.args), Some((_, "test")))
                || step.line.args.iter().any(|arg| arg == "--keep-open"))
        {
            open.insert(place, Session::default());
        }
    }
    (kept, left)
}

/// `steps` with the Play start they relied on in front, where they have none.
fn with_start(mut steps: Vec<Line>, open: &Open, cwd: &Path) -> Vec<Line> {
    let mut places = steps.iter().map(|s| place_of(&s.args)).collect::<Vec<_>>();
    places.sort();
    places.dedup();
    for place in places {
        let started = open.get(&place);
        let needs = |line: &Line| {
            plays(&line.args)
                || started.is_some()
                    && !is_play_stop_step(&line.args)
                    && (matches!(step_kind(&line.args), StepKind::Look | StepKind::Session)
                        || matches!(step_subcommand(&line.args), Some((_, "ui" | "co"))))
        };
        let first = steps
            .iter()
            .filter(|line| place_of(&line.args) == place)
            .find(|line| is_play_start_step(&line.args) || needs(line));
        if first.is_some_and(|line| !is_play_start_step(&line.args)) {
            let args = with_step_place(&["play".into(), "-s".into()], Some(&place));
            let start = started.and_then(|session| {
                let line = Line {
                    args: session.start.clone(),
                    ..Line::default()
                };
                repeatable(&line, cwd, true)
            });
            let start = start.unwrap_or(Line {
                args,
                ..Line::default()
            });
            steps.insert(0, start);
        }
    }
    steps
}

/// How a check found its place, and whether it uses the session there as it is.
struct Found {
    running: bool,
    joined: bool,
    /// Its saves are a copy, and stay one.
    separate: bool,
}

/// A start of a session that holds nothing of an earlier one: no state, and
/// neither the players, the device nor the saves a restart goes on with.
fn renew(args: &mut Vec<String>, running: bool) {
    let Some((at, command)) = step_subcommand(args) else {
        return;
    };
    let test = command == "test";
    let given = |names: &[&str]| !option_value(args, names).is_empty();
    let mut flags = Vec::new();
    if !args.iter().any(|arg| arg == "-r" || arg == "--restart") {
        flags.push("-r");
    }
    if !given(&PLAYERS) && !given(&["--mode"]) {
        flags.extend(["--mode", "play"]);
    }
    if !given(&["--saves"]) {
        flags.extend(["--saves", "real"]);
    }
    if running && !given(&["--device"]) {
        flags.extend(["--device", "off"]);
    }
    if running && test {
        flags.push("--keep-open");
    }
    args.splice(at + 1..at + 1, flags.into_iter().map(str::to_owned));
}

/// Whether a session that is already open can stand in for the one the check
/// starts.
fn joinable(steps: &[Line], place: &str) -> bool {
    const OWN_SESSION: [&str; 11] = [
        "--fixture",
        "--setup",
        "--teardown",
        "--players",
        "--clients",
        "-p",
        "--mode",
        "--saves",
        "--device",
        "--net",
        "--at",
    ];
    let mut starts = steps
        .iter()
        .filter(|line| is_play_start_step(&line.args) && place_of(&line.args) == place);
    let first = starts.next();
    let before = |line: &&Line| !is_play_start_step(&line.args);
    starts.next().is_none()
        && !steps.iter().take_while(before).any(changes_edit)
        && first.is_some_and(|line| option_value(&line.args, &OWN_SESSION).is_empty())
}

fn answer(
    exec: &mut Exec,
    owned: &mut OwnedSteps,
    mut args: Vec<String>,
    input: Option<&str>,
) -> Answer {
    let projection = step_projection(&mut args);
    let step = exec(&args, input, false);
    owned.observe(&args, &step.text);
    let facts = (!step.failed).then(|| facts(&args, &step.text));
    let text = match projection {
        None => without_launch_nonce(&args, step.text),
        fields => project_step_output(step.text, fields),
    };
    Answer { args, text, facts }
}

/// Runs the steps up to the first that fails. A session that was running
/// stays open; one that this started ends.
fn play_round(
    steps: &[Line],
    fresh: bool,
    exec: &mut Exec,
    owned: &mut OwnedSteps,
) -> Result<Round, String> {
    let mut round = Round::default();
    let mut mine = OwnedSteps::default();
    let mut found: HashMap<String, Found> = HashMap::new();
    let mut changed: HashMap<String, (usize, bool)> = HashMap::new();
    for (index, step) in steps.iter().enumerate() {
        let mut args = step.args.clone();
        let place = place_of(&args);
        if is_play_start_step(&args) {
            let first = !found.contains_key(&place);
            if first {
                let probe = ["play".into(), "--probe".into()];
                let session = exec(&with_step_place(&probe, Some(&place)), None, false);
                if session.failed {
                    return Err(session.text);
                }
                let session = step_output(&session.text).unwrap_or_default();
                let running = session["running"] == true;
                if running && !session["launchNonce"].is_string() {
                    return Err("A Play session that Renium did not start is running. Only when the user asked you to end it: `rbx play -x --users-play`".into());
                }
                let joined =
                    running && !fresh && session["outdated"] != true && joinable(steps, &place);
                round.joined |= joined;
                round.restarted |= running && !joined;
                let session = Found {
                    running,
                    joined,
                    separate: session["saves"]["separate"] == true,
                };
                found.insert(place.clone(), session);
            }
            let found = &found[&place];
            let test = matches!(step_subcommand(&args), Some((_, "test")));
            if found.joined {
                without_restart(&mut args);
            } else {
                let separate = found.separate || !option_value(&args, &["--seed"]).is_empty();
                if separate && option_value(&args, &["--saves"]).is_empty() {
                    args.extend(["--saves".into(), "copy".into()]);
                }
                if first {
                    without_earlier_saves(&mut args);
                }
                if first || test && found.running {
                    renew(&mut args, found.running);
                }
            }
        } else if is_play_stop_step(&args)
            && found.get(&place).is_some_and(|found| found.running)
            && !steps[index + 1..]
                .iter()
                .any(|later| place_of(&later.args) == place && is_play_start_step(&later.args))
        {
            round.answers.push(Answer {
                args,
                text: String::new(),
                facts: None,
            });
            continue;
        }
        let last_change = |exec: &mut Exec| in_edit(exec, LAST_CHANGE, &place, false);
        let changes = changes_edit(step);
        if changes && !changed.contains_key(&place) {
            let forget = keeps_no_steps(exec, &place);
            let begin = if forget { KEEP_STEPS } else { NEW_STEPS };
            in_edit(exec, begin, &place, false);
            changed.insert(place.clone(), (0, forget));
        }
        let before = changes.then(|| last_change(exec));
        let answered = answer(exec, &mut mine, args, step.stdin.as_deref());
        if let Some(before) = before
            && before != last_change(exec)
            && let Some((steps, _)) = changed.get_mut(&place)
        {
            *steps += 1;
        }
        let failed = answered.facts.is_none();
        let sees = matches!(
            step_kind(&answered.args),
            StepKind::Session | StepKind::Start
        ) || matches!(queue::read(&answered.args), Ok(Commands::WaitUntil(_)));
        let player = option_value(&answered.args, &["-p", "--player"]);
        round.answers.push(answered);
        if failed {
            round.failed = Some(index);
            if sees && found.contains_key(&place) {
                let player = if player.is_empty() || is_play_start_step(&step.args) {
                    "1".into()
                } else {
                    player
                };
                let shot = with_step_place(&["sc".into(), "-p".into(), player], Some(&place));
                let picture = answer(exec, &mut mine, shot, None);
                round
                    .answers
                    .extend(picture.facts.is_some().then_some(picture));
            }
            break;
        }
    }
    for (place, found) in found {
        if found.running
            && let Some(play) = mine.play.remove(&place)
            && owned.play.contains_key(&place)
        {
            owned.play.insert(place, play);
        }
    }
    for end in mine.endings() {
        exec(&end, None, true);
    }
    changed.retain(|_, (steps, forget)| *steps > 0 || *forget);
    for (place, (steps, forget)) in changed {
        let left = in_edit(exec, &undo(steps, forget), &place, true);
        round.stay += left.parse().unwrap_or(steps);
    }
    Ok(round)
}

impl Round {
    fn facts(&self, steps: usize) -> Vec<Option<String>> {
        let facts = self.answers.iter().take(steps);
        facts.map(|answer| answer.facts.clone()).collect()
    }

    fn stays(&self) -> String {
        match self.stay {
            0 => String::new(),
            stay => format!(
                "\nNot undone in Edit, since the place was changed otherwise meanwhile: {}",
                counted(stay, "change")
            ),
        }
    }

    fn errors(&self) -> Vec<String> {
        let answers = self.answers.iter();
        answers
            .flat_map(|answer| checks::errors(&answer.text))
            .collect()
    }

    fn sounds(&self) -> impl Iterator<Item = String> {
        let answers = self.answers.iter();
        answers.flat_map(|answer| checks::sounds(&answer.args, &answer.text))
    }

    fn add_chance(&self, chance: &mut ByChance) {
        for answer in &self.answers {
            let found = checks::came_with(&answer.args, &answer.text);
            chance.is_cut |= found.is_cut;
            found.add_to(&mut chance.names);
        }
    }
}

fn error_keys(errors: &[String]) -> Vec<String> {
    let mut keys = Vec::new();
    for key in errors.iter().filter_map(|error| checks::error_key(error)) {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

fn differs(steps: &[Line], facts: &[Option<String>]) -> bool {
    let pairs = steps.iter().zip(facts);
    pairs
        .filter_map(|(step, facts)| Some((step.answer.as_ref()?, facts.as_ref()?)))
        .any(|(kept, seen)| !compare(kept, seen, seen).differences.is_empty())
}

/// Adds to the kept answers of another version of Renium what only this one
/// tells, and names it.
fn add_news(steps: &mut [Line], facts: &[Option<String>]) -> Vec<String> {
    let mut news = Vec::new();
    for (step, seen) in steps.iter_mut().zip(facts) {
        if let (Some(kept), Some(seen)) = (&step.answer, seen)
            && let Some((kept, named)) = checks::with_news(&step.args, kept, seen)
        {
            step.answer = Some(kept);
            news.extend(named);
        }
    }
    news.sort();
    news.dedup();
    news
}

/// Runs the check and compares. A session that was open may answer
/// otherwise for what went on in it, so what counts are sessions of their
/// own, and where the first differs a second shows what chance does. `renium`
/// is the version that kept the answers.
fn settled(
    steps: &[Line],
    renium: &str,
    fresh: bool,
    exec: &mut Exec,
    owned: &mut OwnedSteps,
) -> Result<Settled, String> {
    let compared = steps.iter().any(|step| step.answer.is_some());
    let mut round = play_round(steps, fresh, exec, owned)?;
    let mut sounds = round.sounds().collect::<Vec<_>>();
    if round.joined
        && compared
        && (round.failed.is_some() || differs(steps, &round.facts(steps.len())))
    {
        round = play_round(steps, true, exec, owned)?;
        sounds.extend(round.sounds());
    }
    let first = round.facts(steps.len());
    let mut steps = steps.to_vec();
    let news = match renium == checks::RENIUM {
        true => Vec::new(),
        false => add_news(&mut steps, &first),
    };
    let mut errors = round.errors();
    let mut chance = ByChance::default();
    round.add_chance(&mut chance);
    let mut last = first.clone();
    if round.failed.is_none() && differs(&steps, &first) {
        round = play_round(&steps, true, exec, owned)?;
        errors.extend(round.errors());
        sounds.extend(round.sounds());
        round.add_chance(&mut chance);
        last = round.facts(steps.len());
    }
    let mut keys = HashSet::new();
    errors.retain(|error| checks::error_key(error).is_some_and(|key| keys.insert(key)));
    let mut settled = Settled {
        round,
        errors,
        chance,
        sounds,
        open: Vec::new(),
        compares: false,
        differences: Vec::new(),
        unsteady: false,
        once: Vec::new(),
        varied: Vec::new(),
        news,
        left_open: Vec::new(),
        kept: steps.clone(),
        seen: steps.clone(),
    };
    for (index, (first, last)) in first.iter().zip(&last).enumerate() {
        let (Some(first), Some(last)) = (first, last) else {
            continue;
        };
        let kept = steps[index].answer.as_ref().unwrap_or(last);
        let found = compare(kept, first, last);
        match checks::is_open(kept, last) {
            true => settled.open.push(index + 1),
            false => settled.compares |= !last.trim().is_empty(),
        }
        if renium.is_empty() {
            let open = checks::left_open(&found.kept, first, last);
            settled.left_open.extend(open);
        }
        settled.note(index, found);
    }
    Ok(settled)
}

impl Settled {
    fn note(&mut self, index: usize, found: Compared) {
        let differences = found.differences.into_iter();
        self.differences
            .extend(differences.map(|text| (index, text)));
        self.unsteady |= found.unsteady;
        self.once.extend(found.once);
        self.varied.extend(found.varied);
        self.kept[index].answer = Some(found.kept);
        self.seen[index].answer = Some(found.seen);
    }

    /// What there is to know beside whether the check passed. `taken_over`,
    /// this version of Renium keeps it from now on.
    fn notes(&self, name: &str, steps: &[Line], taken_over: bool) -> String {
        let mut notes = String::new();
        if !self.once.is_empty() {
            notes += &format!("\nDiffered in one of two runs: {}", some(&self.once));
        }
        if !self.news.is_empty() {
            notes += &format!(
                "\nNew in this version of Renium and kept: {}",
                some(&self.news)
            );
        }
        if taken_over && !self.left_open.is_empty() {
            notes += &format!(
                "\nAn earlier version of Renium left these open, so no change in them is noticed: {}. For one that matters write that value in place of its <varies> in {}/{name}.txt, no run is needed",
                some(&self.left_open),
                checks::FOLDER
            );
        }
        // A check that compares nothing says so each time.
        if !self.open.is_empty() && (taken_over || !self.compares) {
            let open = self.open.iter().map(usize::to_string);
            notes += &format!(
                "\nNo change in the answer of step {} is noticed, all of it is left open. Delete the line `| <varies>` below that step in {}/{name}.txt, and the next run keeps what it answers then",
                open.collect::<Vec<_>>().join(", "),
                checks::FOLDER
            );
        }
        notes + &varying_note(&self.varied, steps)
    }

    /// What came with the kept answers and with none of these.
    fn missing(&self, also: &[String]) -> Vec<String> {
        let names = self.chance.names.iter();
        let came = names
            .map(|name| checks::alike(name))
            .collect::<HashSet<_>>();
        let missing = also
            .iter()
            .filter(|name| !self.chance.is_cut && !came.contains(&checks::alike(name)));
        missing.cloned().collect()
    }
}

/// The results once more, for whoever reads only the end of an answer. Nothing
/// where that is what it ends with.
fn closing(text: &str, verdicts: &[(String, String)]) -> String {
    let last = text.lines().next_back().unwrap_or_default();
    if verdicts.is_empty()
        || text.lines().count() <= verdicts.len()
        || verdicts.len() == 1 && last.starts_with(&format!("{}: ", verdicts[0].0))
    {
        return String::new();
    }
    let mut alike = Vec::<(Vec<&str>, &str)>::new();
    for (name, verdict) in verdicts {
        match alike.iter_mut().find(|(_, known)| known == verdict) {
            Some((names, _)) => names.push(name),
            None => alike.push((vec![name], verdict)),
        }
    }
    let alike = alike.iter();
    let alike = alike.map(|(names, verdict)| format!("{}: {verdict}", names.join(", ")));
    format!("\n{}", alike.collect::<Vec<_>>().join("; "))
}

/// The first of what is told, and how many more there are.
fn some(told: &[String]) -> String {
    const NAMED: usize = 6;
    let more = told.len().saturating_sub(NAMED);
    let told = told[..told.len() - more].join(", ");
    match more {
        0 => told,
        more => format!("{told} and {more} more"),
    }
}

/// What the kept answers were and are from now on.
fn accepted(steps: &[Line], seen: &[Line]) -> String {
    let pairs = steps.iter().zip(seen);
    let pairs = pairs.filter_map(|(step, seen)| step.answer.as_ref().zip(seen.answer.as_ref()));
    let changed = pairs.flat_map(|(kept, seen)| compare(kept, seen, seen).differences);
    let changed = changed.collect::<Vec<_>>();
    match changed.is_empty() {
        true => String::new(),
        false => format!("\n{}", some(&changed)),
    }
}

fn varying_note(varied: &[String], steps: &[Line]) -> String {
    if varied.is_empty() {
        return String::new();
    }
    let saves = steps.iter().any(|line| {
        is_play_start_step(&line.args) && option_value(&line.args, &["--saves"]).is_empty()
    });
    format!(
        "\nThese vary from run to run and are kept so: {}{}",
        some(varied),
        if saves {
            ". If the check changes saved data, start it with play -s --saves fresh"
        } else {
            ""
        }
    )
}

/// What a check is made of: its steps as it runs them, and the numbers of
/// those left out of it.
struct Prepared {
    check: Check,
    root: PathBuf,
    place: String,
    left: Vec<usize>,
}

fn prepared(mut check: Check, ran: &[Ran], open: &Open, cwd: &Path) -> Result<Prepared> {
    let root =
        checks::root(cwd).with_context(|| format!("{} is in no Renium project", cwd.display()))?;
    let (ran, left) = repeatables(ran, open.clone(), cwd);
    anyhow::ensure!(
        !ran.is_empty(),
        "edits, pushes and source reads are left out of a check, and nothing else ran"
    );
    let count = ran.len();
    check.renium = checks::RENIUM.to_owned();
    check.steps = with_start(ran.into_iter().map(|ran| ran.line).collect(), open, cwd);
    let (starts, ran) = check.steps.split_at(check.steps.len() - count);
    let unused = |start: &Line| {
        let session = open.get(&place_of(&start.args));
        session.is_some_and(|session| !session.used)
    };
    if !starts.iter().all(unused) || ran.iter().any(|step| step.answer.is_none()) {
        for step in &mut check.steps {
            step.answer = None;
        }
    }
    let place = portable(&mut check, &root, cwd)?;
    Ok(Prepared {
        check,
        root,
        place,
        left,
    })
}

fn has_answers(steps: &[Line]) -> bool {
    steps.iter().any(|step| step.answer.is_some())
}

/// Keeps the steps of a call that worked, with what they answered where they
/// had a session of their own.
pub(super) fn keep(mut check: Check, mut ran: Vec<Ran>, open: &Open, cwd: &Path) -> Result<String> {
    ran.sort_by_key(|ran| ran.number);
    let errors = ran.iter().flat_map(|ran| ran.errors.iter().cloned());
    check.errors = error_keys(&errors.collect::<Vec<_>>());
    let mut also = ByChance::default();
    also.names = ran.iter().flat_map(|ran| ran.also.clone()).collect();
    also.add_to(&mut check.also);
    let Prepared {
        check, root, left, ..
    } = prepared(check, &ran, open, cwd)?;
    check.save(&root)?;
    note_pass(cwd, &check.steps, &check.name);
    let mut text = format!(
        "{}: kept ({}). Next time: ps, then do {}",
        check.name,
        counted(check.steps.len(), "step"),
        check.name
    );
    if !has_answers(&check.steps) {
        text += ", which keeps its answers: other steps ran before these in the session";
    } else if !check.errors.is_empty() {
        text += &format!(
            "\nIt counts {} as normal, so repair and keep it again if that is wrong: {}",
            counted(check.errors.len(), "error"),
            check.errors.join("; ")
        );
    }
    if check.steps.iter().any(changes_edit) {
        text += "\nIt undoes its changes in Edit after each run; those of this call stay";
    }
    Ok(text + &left_out(&left))
}

fn left_out(left: &[usize]) -> String {
    match left {
        [] => String::new(),
        left => format!("\nLeft out: {}", named(left.iter().copied())),
    }
}

/// The checks a `do` names, each with the values given for it.
fn asked(given: &DoArgs, place: &str, cwd: &Path) -> Result<Vec<Asked>, String> {
    let root = checks::root(cwd);
    let mut asked = Vec::new();
    for (name, values) in checks::read_names(&given.names)? {
        let check = checks::find(root.as_deref(), &name)?;
        let mut own = check.values.clone();
        for (value, given) in values {
            let slot = own.iter_mut().find(|(name, _)| *name == value);
            let Some((_, slot)) = slot else {
                let known = check.values.iter().map(|(name, _)| name.as_str());
                let known = known.collect::<Vec<_>>().join(", ");
                let takes = if known.is_empty() {
                    "no values"
                } else {
                    &known
                };
                return Err(format!("{name} takes {takes}, not {value}"));
            };
            *slot = given;
        }
        let place = if place.is_empty() {
            let (alias, id) = check.place.split_once(' ').unwrap_or((&check.place, ""));
            let known =
                |name: &str| matches!(resolve_experience_place(cwd, Some(name)), Ok(Some(_)));
            if !known(alias) && known(id) {
                id
            } else {
                alias
            }
        } else {
            place
        }
        .to_owned();
        let root = root.clone().unwrap_or_default();
        let one = Asked::of(check, &own, &place, root.clone());
        let reaching = one
            .steps
            .iter()
            .find_map(|step| Some((step.shown(), reaches_out(&step.args, &root)?)));
        if let Some((step, why)) = reaching {
            return Err(format!("{name} was not run, for its step `{step}`. {why}"));
        }
        if !given.with.is_empty() && !one.steps.iter().any(|step| plays_scripts(&step.args)) {
            return Err(format!(
                "{name} starts no Play, so --with changes nothing in it"
            ));
        }
        let with = given.with.iter().map(|with| by_full_path(with, cwd));
        asked.push(Asked {
            with: with.collect(),
            ..one
        });
    }
    Ok(asked)
}

/// Whether a step starts a session that takes `--with`.
fn plays_scripts(args: &[String]) -> bool {
    let with = || [args, &["--with".to_owned(), "x".to_owned()]].concat();
    is_play_start_step(args)
        && !args.iter().any(|arg| arg == "--offline")
        && queue::read(&with()).is_ok()
}

/// What a `--with` names, for steps that run in another folder.
fn by_full_path(with: &str, cwd: &Path) -> String {
    let at = cwd.join(with);
    match with.split_once('=') {
        Some((_, "")) => with.to_owned(),
        Some((script, file)) if !at.exists() => {
            format!("{script}={}", cwd.join(file).display())
        }
        _ => at.display().to_string(),
    }
}

/// What makes a `do` step wrong before it runs.
pub(super) fn asks_wrongly(step: &Queued) -> Option<String> {
    let given = names_checks(&step.args)?;
    asked(&given, &place_of(&step.args), &step.cwd).err()
}

impl Server {
    /// Runs a `do` step, or nothing for any other.
    pub(super) fn replay(&self, step: &Queued, running: &mut Running) -> Option<Replayed> {
        let given = names_checks(&step.args)?;
        let place = place_of(&step.args);
        let mut left = Vec::new();
        let asked = match &given.keep {
            Some(text) => typed(text, step, &place, &mut left).map(|asked| vec![asked]),
            None => asked(&given, &place, &step.cwd),
        };
        let asked = match asked {
            Ok(asked) => asked,
            Err(error) => return Some(refused(error)),
        };
        if asked.is_empty() {
            let kept = checks::root(&step.cwd).map(|root| checks::listing(&root));
            let kept = kept.unwrap_or_default();
            return Some(Replayed {
                text: if kept.is_empty() {
                    "No check is kept here yet".into()
                } else {
                    kept.join("\n")
                },
                ..Replayed::default()
            });
        }
        let mut all = Replayed::default();
        let mut verdicts = Vec::new();
        for asked in asked {
            if running.turn.is_cancelled() || running.turn.is_ended() {
                all.failed = true;
                break;
            }
            let name = asked.check.name.clone();
            let one = self.run_asked(asked, given.accept, running);
            if !one.verdict.is_empty() {
                verdicts.push((name, one.verdict));
            }
            if !all.text.is_empty() {
                all.text.push('\n');
            }
            all.text.push_str(&one.text);
            all.failed |= one.failed;
            all.images.extend(one.images);
            all.lines.extend(one.lines);
        }
        if !all.failed {
            all.text += &left_out(&left);
        }
        all.text += &closing(&all.text, &verdicts);
        Some(all)
    }

    fn settle(
        &self,
        steps: &[Line],
        renium: &str,
        fresh: bool,
        (cwd, with): (&Path, &[String]),
        running: &mut Running,
    ) -> Result<Settled, String> {
        let Running {
            worker,
            turn,
            owned,
            ..
        } = running;
        let mut exec = |args: &[String], input: Option<&str>, ending: bool| {
            let stop = Stop {
                turn,
                cleans_up: ending,
            };
            let mut args = args.to_vec();
            if !with.is_empty() && plays_scripts(&args) {
                let with = with.iter().flat_map(|with| ["--with", with]);
                args.extend(with.map(str::to_owned));
            }
            let step = self.run_step(worker, &args, input, cwd, stop);
            self.memory.note_session(&args, &step);
            step
        };
        settled(steps, renium, fresh, &mut exec, owned)
    }

    /// The scripts written in the last day that Studio holds otherwise: the
    /// session a check starts plays what was pushed.
    fn unpushed(&self, steps: &[Line], cwd: &Path, running: &mut Running) -> String {
        const DAY: Duration = Duration::from_secs(24 * 60 * 60);
        let Some(start) = steps.iter().find(|line| is_play_start_step(&line.args)) else {
            return String::new();
        };
        let place = place_of(&start.args);
        let Some(root) = place_root(steps, cwd) else {
            return String::new();
        };
        let written = |file: &String| {
            let modified = root.join(file).metadata().and_then(|file| file.modified());
            modified.is_ok_and(|at| at.elapsed().is_ok_and(|age| age < DAY))
        };
        let mut args = vec!["ps".to_owned(), "--verify".to_owned()];
        args.extend(project_scripts(&root).into_iter().filter(written));
        if args.len() == 2 {
            return String::new();
        }
        let args = with_step_place(&args, Some(&place));
        let stop = Stop {
            turn: running.turn,
            cleans_up: false,
        };
        let step = self.run_step(running.worker, &args, None, &root, stop);
        let verified = step_output(&step.text).unwrap_or_default();
        let Some(errors) = verified["sourceVerifyErrors"].as_array() else {
            return String::new();
        };
        let shown = errors.iter().filter_map(Value::as_str).take(3);
        format!(
            "\nThis ran without {} that you edited but did not push: {}",
            counted(errors.len(), "script"),
            shown.collect::<Vec<_>>().join("; ")
        )
    }

    fn images(&self, answers: &[Answer], cwd: &Path, running: &Running) -> Vec<replies::Image> {
        let limit = self.replies.image_limit();
        let full = running.images == Some(Images::Full);
        let images =
            |answer: &Answer| extract_step_images(&answer.args, &answer.text, cwd, limit, full);
        answers.iter().flat_map(images).collect()
    }

    fn run_asked(&self, asked: Asked, accept: bool, running: &mut Running) -> Replayed {
        let Asked {
            mut check,
            steps,
            root,
            cwd,
            with,
        } = asked;
        let is_trial = !with.is_empty();
        // A check that passes on a trial says nothing of the project.
        let root = root.filter(|_| !is_trial);
        let name = check.name.clone();
        let path = root.as_ref().map(|root| root.join(&name));
        let expected = check.errors.clone();
        let also = check.also.clone();
        let renium = check.renium.clone();
        // `heard` is what counts as normal from now on.
        let mut keep_answers = |answers: &[Line], heard: Option<Heard>| match &root {
            Some(root) => {
                if heard.is_some() || !renium.is_empty() {
                    check.renium = checks::RENIUM.to_owned();
                }
                if let Some(heard) = heard {
                    (check.errors, check.also) = (heard.errors, heard.also);
                }
                for (step, answered) in check.steps.iter_mut().zip(answers) {
                    step.answer.clone_from(&answered.answer);
                }
                check.save(root)
            }
            None => Ok(()),
        };
        if accept
            && let Some(path) = &path
            && let Some((seen, heard)) = self.memory.seen.lock_recover().remove(path)
            && seen.len() == steps.len()
            && seen
                .iter()
                .zip(&steps)
                .all(|(a, b)| (&a.args, &a.stdin) == (&b.args, &b.stdin))
        {
            note_pass(&cwd, &steps, &name);
            return match keep_answers(&seen, Some(heard)) {
                Ok(()) => Replayed {
                    text: format!(
                        "{name}: its last result is the right one now{}",
                        accepted(&steps, &seen)
                    ),
                    lines: seen,
                    ..Replayed::default()
                },
                Err(error) => refused(format!("{name}: {error:#}")),
            };
        }
        let began = Instant::now();
        let unpushed = self.unpushed(&steps, &cwd, running);
        let known = has_answers(&steps);
        let fresh = root.is_some() && !known;
        let settled = match self.settle(&steps, &renium, fresh, (&cwd, &with), running) {
            Ok(settled) => settled,
            Err(error) => return refused(format!("{name}: {error}")),
        };
        let took = format!(
            "{:.0} s{}",
            began.elapsed().as_secs_f64(),
            if settled.round.restarted {
                ", Play restarted"
            } else {
                ""
            }
        );
        let unpushed = unpushed + &settled.round.stays();
        let answers = &settled.round.answers;
        let new = |error: &&String| {
            let key = checks::error_key(error);
            known && key.is_some_and(|key| !expected.contains(&key))
        };
        let changed = || match is_trial {
            true => String::new(),
            false => changed_since_pass(&cwd, &steps, &name),
        };
        if let Some(index) = settled.round.failed {
            let before = answers[..index].iter();
            let before = before.flat_map(|answer| checks::errors(&answer.text));
            let before = before.map(|error| format!("\n{error}")).collect::<String>();
            let told = answers[index..].iter().map(|answer| answer.text.as_str());
            let alone = if known || root.is_none() {
                ""
            } else {
                "\nIt ran on its own for the first time and may need what an earlier call did: keep it again with those steps in front"
            };
            return Replayed {
                text: format!(
                    "{name}: step {} of {} failed ({took}){before}\n> {}\n{}{alone}{unpushed}{}",
                    index + 1,
                    steps.len(),
                    steps[index].shown(),
                    told.collect::<Vec<_>>().join("\n"),
                    changed(),
                ),
                verdict: format!("step {} of {} failed", index + 1, steps.len()),
                failed: true,
                images: self.images(&answers[index..], &cwd, running),
                lines: Vec::new(),
            };
        }
        let mut replayed = Replayed::default();
        if !known {
            let texts = answers.iter().map(|answer| answer.text.as_str());
            let texts = texts.filter(|text| !text.is_empty()).collect::<Vec<_>>();
            replayed.text = texts.join("\n");
        }
        if !known || running.images.is_some() {
            replayed.images = self.images(answers, &cwd, running);
        }
        let count = counted(steps.len(), "step");
        let errors = settled.errors.iter().filter(new).collect::<Vec<_>>();
        let same = settled.differences.is_empty() && errors.is_empty();
        let missing = match known {
            true => settled.missing(&also),
            false => Vec::new(),
        };
        if !same && !accept {
            replayed.failed = true;
            replayed.verdict = match settled.differences.len() {
                0 => "new errors".into(),
                count => format!("{count} changed"),
            };
            let ran = format!("({count}, {took})");
            replayed.text = told_differences(&name, &steps, &settled, &errors, &ran);
            if !is_trial {
                replayed.text += &accepts(&name, &settled);
            }
            replayed.text += &changed();
            replayed.text += &told_pictures(answers);
        } else if root.is_some() || is_trial && known {
            let verdict = match (is_trial, known && !accept) {
                (true, _) => "same as before with these scripts",
                (_, true) => "same as before",
                _ => "kept as it is now",
            };
            if !replayed.text.is_empty() {
                replayed.text.push('\n');
            }
            replayed.verdict = verdict.into();
            replayed.text += &format!("{name}: {verdict} ({count}, {took})");
            if known && accept {
                replayed.text += &accepted(&steps, &settled.seen);
            }
            if !is_trial {
                note_pass(&cwd, &steps, &name);
            }
        }
        let now = Heard {
            errors: error_keys(&settled.errors),
            also: settled.chance.names.clone(),
        };
        if !accept && !same {
            let seen = path.map(|path| (path, (settled.seen.clone(), now.clone())));
            self.memory.seen.lock_recover().extend(seen);
        }
        let taken_over = known && renium.is_empty() && (same || accept);
        replayed.text += &unpushed;
        if !accept {
            replayed.text += &did_not_come(&missing, same);
        }
        replayed.text += &settled.notes(&name, &steps, taken_over);
        if known {
            let sounds = checks::shortened(&settled.sounds).into_iter();
            replayed.text += &sounds.map(|sound| format!("\n{sound}")).collect::<String>();
        }
        let kept = if accept { &settled.seen } else { &settled.kept };
        let drops = same && !missing.is_empty();
        let heard = match accept || !known {
            true => Some(now),
            false => (taken_over || drops).then(|| Heard {
                errors: expected.clone(),
                also: also
                    .into_iter()
                    .filter(|name| !missing.contains(name))
                    .collect(),
            }),
        };
        if (*kept != steps || heard.is_some())
            && let Err(error) = keep_answers(kept, heard)
        {
            return refused(format!("{}\n{error:#}", replayed.text));
        }
        replayed.lines = settled.seen;
        if settled.round.joined {
            for line in &mut replayed.lines {
                line.answer = None;
            }
        }
        replayed
    }
}

/// What came with an input each time before and now did not, which a check that
/// passes expects no longer.
fn did_not_come(missing: &[String], passes: bool) -> String {
    if missing.is_empty() {
        return String::new();
    }
    let end = if passes { ". No longer expected" } else { "" };
    format!("\nDid not come this time: {}{end}", some(missing))
}

/// The folder of the place that the steps run in.
fn place_root(steps: &[Line], cwd: &Path) -> Option<PathBuf> {
    let place = place_of(&steps.first()?.args);
    match resolve_experience_place(cwd, Some(&place)) {
        Ok(Some(place)) => Some(place.root),
        _ => checks::root(cwd),
    }
}

/// When each check last passed on this machine, by name.
const PASSED: &str = ".renium/checks-passed.json";

fn passes(root: &Path) -> HashMap<String, SystemTime> {
    let kept = std::fs::read(root.join(PASSED)).ok();
    kept.and_then(|kept| serde_json::from_slice(&kept).ok())
        .unwrap_or_default()
}

fn note_pass(cwd: &Path, steps: &[Line], name: &str) {
    let Some(root) = place_root(steps, cwd) else {
        return;
    };
    let mut passes = passes(&root);
    passes.insert(name.to_owned(), SystemTime::now());
    let kept = serde_json::to_vec(&passes).unwrap_or_default();
    let _ = ensure_renium_local_state_ignored(&root)
        .and_then(|()| atomic_write_file(&root.join(PASSED), &kept));
}

/// Names the scripts written since a check that fails now last passed.
fn changed_since_pass(cwd: &Path, steps: &[Line], name: &str) -> String {
    const NAMED: usize = 6;
    let since = place_root(steps, cwd).and_then(|root| {
        let passed = *passes(&root).get(name)?;
        Some((root, passed))
    });
    let Some((root, passed)) = since else {
        return String::new();
    };
    let written = |file: &String| {
        let file = root.join(file).metadata();
        file.and_then(|file| file.modified())
            .is_ok_and(|at| at > passed)
    };
    let mut files = project_scripts(&root).into_iter().collect::<Vec<_>>();
    files.retain(written);
    let minutes = passed.elapsed().unwrap_or_default().as_secs() / 60;
    let ago = match minutes {
        0..120 => format!("{minutes} min"),
        _ => format!("{} h", minutes / 60),
    };
    let more = files.len().saturating_sub(NAMED);
    files.truncate(NAMED);
    let files = match (files.is_empty(), more) {
        (true, _) => "no script".to_owned(),
        (false, 0) => files.join(", "),
        (false, more) => format!("{} and {more} more", files.join(", ")),
    };
    format!("\nChanged since it last passed {ago} ago: {files}")
}

impl Asked {
    fn of(check: Check, values: &checks::Values, place: &str, root: PathBuf) -> Self {
        let own = check.values == *values;
        let steps = check.steps.iter().map(|step| {
            let step = step.filled(values);
            Line {
                args: with_step_place(&step.args, Some(place)),
                answer: step.answer.filter(|_| own),
                ..step
            }
        });
        Self {
            steps: steps.collect(),
            cwd: root.join(&check.folder),
            root: own.then_some(root),
            check,
            with: Vec::new(),
        }
    }
}

/// The check a shell gives on stdin, which is kept once it passed, and the
/// numbers of the commands `left` out of it.
fn typed(text: &str, step: &Queued, place: &str, left: &mut Vec<usize>) -> Result<Asked, String> {
    let check = checks::read_keep(text)?;
    let steps = checks::read_steps(step.stdin.as_deref().unwrap_or_default())?.steps;
    let ran = steps.into_iter().zip(1..).map(|(line, number)| Ran {
        number,
        line: Line {
            args: with_step_place(&line.args, Some(place)),
            ..line
        },
        errors: Vec::new(),
        also: Vec::new(),
    });
    let made = prepared(check, &ran.collect::<Vec<_>>(), &Open::new(), &step.cwd)
        .map_err(|error| format!("{error:#}"))?;
    *left = made.left;
    let values = made.check.values.clone();
    Ok(Asked::of(made.check, &values, &made.place, made.root))
}

fn told_differences(
    name: &str,
    steps: &[Line],
    settled: &Settled,
    errors: &[&String],
    ran: &str,
) -> String {
    let differences = &settled.differences;
    let twice = match settled.unsteady {
        true => "and not every time alike",
        false => "the same in two runs",
    };
    let mut told = match differences.len() {
        0 => format!("{name}: its answers are the same, but the game raised new errors {ran}"),
        count => format!("{name}: {count} changed, {twice} {ran}"),
    };
    for error in errors {
        told += &format!("\n{error}");
    }
    let mut last = None;
    for (index, text) in differences.iter().take(8) {
        if last.replace(index) == Some(index) {
            told += &format!("; {text}");
        } else {
            told += &format!("\n{} {}: {text}", index + 1, steps[*index].shown());
        }
    }
    if differences.len() > 8 {
        told += &format!("\nand {} more", differences.len() - 8);
    }
    told
}

/// The pictures the answers of a run name.
fn told_pictures(answers: &[Answer]) -> String {
    let mut pictures = Vec::new();
    for value in answers
        .iter()
        .filter_map(|answer| step_output(&answer.text))
    {
        collect_image_paths_from_json(&value, &mut pictures);
    }
    match pictures.is_empty() {
        true => String::new(),
        false => format!("\npictures: {}", pictures.join(", ")),
    }
}

/// How what a check answered becomes the right result.
fn accepts(name: &str, settled: &Settled) -> String {
    let open = match settled.unsteady {
        true => {
            ", which gives numbers that differ between the runs a range and leaves other such parts open"
        }
        false => "",
    };
    format!("\nIf that is right now: [\"do\",\"{name}\",\"--accept\"]{open}")
}

fn counted(count: usize, what: &str) -> String {
    format!("{count} {what}{}", if count == 1 { "" } else { "s" })
}

fn refused(text: String) -> Replayed {
    Replayed {
        text,
        failed: true,
        ..Replayed::default()
    }
}

/// Takes the text of a file outside the project into the step, which has to
/// run without that file.
fn carry_file(step: &mut Line, cwd: &Path) -> Result<()> {
    let file = match queue::read(&step.args) {
        Ok(Commands::ExecuteLuau(luau)) => luau.file,
        Ok(Commands::ExecuteClientLuau(luau)) => luau.file,
        _ => None,
    };
    let Some(file) = file.filter(|file| !cwd.join(file).starts_with(cwd)) else {
        return Ok(());
    };
    let named = file.to_string_lossy();
    let at = step.args.iter().position(|arg| arg.ends_with(&*named));
    let at = at.context("The file of a step was not found in its arguments")?;
    let text = std::fs::read_to_string(&file);
    step.stdin = Some(text.with_context(|| format!("Could not read {}", file.display()))?);
    let from = if step.args[at] == named { at - 1 } else { at };
    step.args.drain(from..=at);
    let after = step_subcommand(&step.args).map_or(0, |(command, _)| command + 1);
    step.args.insert(after, "-".into());
    Ok(())
}

/// Takes out of the steps what holds on this machine and in this call only,
/// and returns the place they all ran in.
fn portable(check: &mut Check, root: &Path, cwd: &Path) -> Result<String> {
    let cwd = crate::system::files::canonical_path(cwd)?;
    let folder = cwd.strip_prefix(root).unwrap_or(Path::new(""));
    check.folder = folder.to_string_lossy().replace('\\', "/");
    let steps = &mut check.steps;
    let mut place = place_of(&steps[0].args);
    if steps.iter().any(|step| place_of(&step.args) != place) {
        place.clear();
    }
    if !place.is_empty() {
        if let Ok(Some(known)) = resolve_experience_place(&cwd, Some(&place)) {
            let id = known.place_id.map(|id| format!(" {id}"));
            check.place = known.alias + &id.unwrap_or_default();
        }
        for step in steps.iter_mut() {
            let at = step.args.iter().position(|arg| arg.starts_with("--place"));
            let at = at.context("A step lost its place")?;
            let words = if step.args[at] == "--place" { 2 } else { 1 };
            step.args.drain(at..at + words);
        }
    }
    for step in steps {
        for arg in &mut step.args {
            if let Ok(inside) = Path::new(arg).strip_prefix(&cwd)
                && !inside.as_os_str().is_empty()
            {
                *arg = inside.to_string_lossy().replace('\\', "/");
            }
        }
        carry_file(step, &cwd)?;
    }
    Ok(place)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(command: &str, answer: Option<&str>) -> Line {
        Line {
            args: command.split(' ').map(str::to_owned).collect(),
            stdin: None,
            answer: answer.map(str::to_owned),
        }
    }

    /// A game with 100 coins at the start of each session, in which buying
    /// costs `price`, and a clock that goes on between them.
    #[derive(Default)]
    struct Game {
        price: i64,
        coins: i64,
        clock: i64,
        running: bool,
        by_hand: bool,
        outdated: bool,
        broken: bool,
        separate: bool,
        raises: bool,
        /// It raises from the second session of a run on.
        raises_later: bool,
        /// What the next answer of the game ends with, once.
        once: &'static str,
        /// How many changes in Edit Studio can undo.
        changes: usize,
        log: Vec<String>,
    }

    impl Game {
        fn run(&mut self, args: &[String]) -> Step {
            let command = args.join(" ");
            self.clock += 1;
            let raises = self.raises || self.raises_later && self.starts() > 1;
            let text = match args[0].as_str() {
                "play" if command == "play --probe" => format!(
                    r#"{{"running":{},"launchNonce":{},"outdated":{},"saves":{{"separate":{}}}}}"#,
                    self.running,
                    if self.by_hand { "null" } else { r#""n""# },
                    self.outdated,
                    self.separate
                ),
                "play" if args.contains(&"-x".to_string()) => {
                    self.running = false;
                    let stopped = r#"{"ok":true,"stopped":true}"#;
                    let error = "[error] Main:5: no Price (x2)\n  Script 'Main', Line 5";
                    match raises {
                        true => format!("{stopped}\nserver console:\n{error}"),
                        false => stopped.into(),
                    }
                }
                "play" | "test" if self.running && !args.contains(&"-r".to_string()) => {
                    r#"{"ok":true,"alreadyRunning":true}"#.into()
                }
                "play" | "test" => {
                    self.running = args[0] == "play" || args.contains(&"--keep-open".to_string());
                    (self.coins, self.outdated) = (100, false);
                    format!(r#"{{"ok":true,"launchNonce":"n{}"}}"#, self.clock)
                }
                "inp" if self.broken => "Shop.Buy is not visible".into(),
                "inp" => {
                    self.coins -= self.price;
                    let error = "{}\n[error] server: Main:5: no Price\n  -> Main.luau:5 | x";
                    if raises { error } else { "{}" }.into()
                }
                "sc" => r#"{"path":"a.png"}"#.into(),
                "l" if command.contains("SetAttribute") => {
                    self.changes += 1;
                    "ok".into()
                }
                "l" if command.contains("history:Undo()") => {
                    self.changes = 0;
                    "0\nhint: this chunk has now been sent 3 times".into()
                }
                "l" if command.contains("GetCanUndo") => format!("[{}]", self.changes),
                "l" => {
                    let once = std::mem::take(&mut self.once);
                    let at = 1_800_000_000 + self.clock;
                    format!(r#"{{"Coins":{},"at":{at}}}{once}"#, self.coins)
                }
                _ => String::new(),
            };
            let failed = args[0] == "inp" && self.broken;
            self.log.push(command);
            Step {
                text,
                failed,
                cancelled: false,
            }
        }

        fn settled(&mut self, steps: &[Line], fresh: bool) -> Result<Settled, String> {
            self.log.clear();
            let mut exec = |args: &[String], _: Option<&str>, _: bool| self.run(args);
            settled(
                steps,
                checks::RENIUM,
                fresh,
                &mut exec,
                &mut OwnedSteps::default(),
            )
        }

        fn starts(&self) -> usize {
            self.log.iter().filter(|c| c.starts_with("play -r")).count()
        }
    }

    fn differences(settled: &Settled) -> Vec<&str> {
        settled
            .differences
            .iter()
            .map(|(_, text)| text.as_str())
            .collect()
    }

    #[test]
    fn a_failed_check_names_the_scripts_written_since_it_passed() {
        let root = crate::tests::support::project_dir("check-passed");
        let scripts = root.join("src/ServerScriptService");
        std::fs::create_dir_all(&scripts).unwrap();
        let write = |name: &str, at: SystemTime| {
            let file = scripts.join(name);
            std::fs::write(&file, "return 1").unwrap();
            let file = std::fs::File::options().write(true).open(file).unwrap();
            file.set_modified(at).unwrap();
        };
        let steps = [line("play -s", None)];
        let told = || changed_since_pass(&root, &steps, "buying");
        write(
            "Shop.server.luau",
            SystemTime::now() - Duration::from_secs(60),
        );
        assert_eq!(told(), "", "it never passed here");
        note_pass(&root, &steps, "buying");
        assert_eq!(
            told(),
            "\nChanged since it last passed 0 min ago: no script"
        );
        write(
            "Main.server.luau",
            SystemTime::now() + Duration::from_secs(30),
        );
        assert_eq!(
            told(),
            "\nChanged since it last passed 0 min ago: src/ServerScriptService/Main.server.luau"
        );
        for count in 1..=8 {
            let name = format!("Npc{count}.luau");
            write(&name, SystemTime::now() + Duration::from_secs(30));
        }
        let named = told();
        assert_eq!(named.matches(".luau").count(), 6, "{named}");
        assert!(named.ends_with(" and 3 more"), "{named}");
    }

    #[test]
    fn a_trial_goes_where_a_check_starts_play() {
        for (step, takes) in [
            ("play -s --until true", true),
            ("play -r -p 2", true),
            ("test --until true", true),
            ("play -x", false),
            ("play --leave -p 2", false),
            ("test --offline Shop.luau", false),
            ("l --server coins", false),
        ] {
            assert_eq!(plays_scripts(&line(step, None).args), takes, "{step}");
        }
        let cwd = std::env::temp_dir();
        let file = cwd.join("try/Shop.luau").display().to_string();
        assert_eq!(by_full_path("try/Shop.luau", &cwd), file);
        assert_eq!(
            by_full_path("Shop=try/Shop.luau", &cwd),
            format!("Shop={file}")
        );
        assert_eq!(by_full_path("Shop=", &cwd), "Shop=");
    }

    #[test]
    fn a_check_learns_what_varies_and_tells_what_changed() {
        let mut game = Game {
            price: 60,
            ..Game::default()
        };
        let steps = [
            line("play -s", Some("")),
            line("inp -p 1 click Shop.Buy", Some("")),
            line("l --server coins", Some(r#"{"Coins":999,"at":1800000000}"#)),
            line("play -x", None),
        ];
        let kept = game.settled(&steps, true).unwrap();
        assert_eq!(differences(&kept), ["Coins 999 -> 40"]);
        assert_eq!(kept.varied, ["at 1800000000 -> <varies>"]);
        assert_eq!(
            kept.seen[2].answer.as_deref(),
            Some(r#"{"Coins":40,"at":<varies>}"#)
        );
        assert_eq!((game.starts(), game.running), (2, false));

        let same = game.settled(&kept.seen, false).unwrap();
        assert!(same.differences.is_empty() && same.varied.is_empty());
        assert_eq!(same.kept, kept.seen);
        assert_eq!(game.starts(), 1);

        game.once = "\nlate";
        let once = game.settled(&kept.seen, false).unwrap();
        assert!(once.differences.is_empty(), "{:?}", once.differences);
        assert_eq!(once.once, ["+ late"]);
        assert_eq!(once.kept, kept.seen);

        game.price = 100;
        let changed = game.settled(&kept.seen, false).unwrap();
        assert_eq!(differences(&changed), ["Coins 40 -> 0"]);
        assert_eq!(changed.kept, kept.seen);
        assert_eq!((game.starts(), game.running), (2, false));

        game.raises = true;
        let raised = game.settled(&changed.seen, false).unwrap();
        assert!(raised.differences.is_empty(), "{:?}", raised.differences);
        assert_eq!(raised.errors.len(), 1, "{:?}", raised.errors);

        (game.price, game.raises, game.raises_later) = (60, false, true);
        let later = game.settled(&changed.seen, false).unwrap();
        assert_eq!(game.starts(), 2);
        assert_eq!(later.errors.len(), 1, "{:?}", later.errors);
    }

    #[test]
    fn a_result_stands_at_both_ends_of_an_answer() {
        let verdicts = |all: &[(&str, &str)]| {
            let all = all
                .iter()
                .map(|(name, verdict)| ((*name).into(), (*verdict).into()));
            all.collect::<Vec<(String, String)>>()
        };
        let one = verdicts(&[("shop", "same as before")]);
        let line = "shop: same as before (3 steps, 4 s)";
        assert_eq!(closing(line, &one), "");
        assert_eq!(
            closing(&format!("{line}\n[sound] Horn: cut off"), &one),
            "\nshop: same as before"
        );
        let three = verdicts(&[
            ("shop", "same as before"),
            ("bed", "3 changed"),
            ("far", "same as before"),
        ]);
        assert_eq!(closing("shop: a\nbed: b\nfar: c", &three), "");
        assert_eq!(
            closing("shop: a\nbed: b\nx\nfar: c", &three),
            "\nshop, far: same as before; bed: 3 changed"
        );
        assert_eq!(closing("Shop is taken", &[]), "");
    }

    #[test]
    fn a_check_of_an_earlier_version_is_taken_over_when_it_passes() {
        let mut game = Game {
            price: 60,
            ..Game::default()
        };
        let steps = [
            line("play -s", Some("")),
            line("inp -p 1 click Shop.Buy", Some("<varies>")),
            line(
                "l --server coins",
                Some(r#"{"Coins":<varies>,"at":<varies>}"#),
            ),
        ];
        let mut exec = |args: &[String], _: Option<&str>, _: bool| {
            let mut step = game.run(args);
            if args[0] == "inp" {
                step.text =
                    r#"{"changed":["opened Shop","played Shop.Click1: 0, volume 1"]}"#.into();
            }
            step
        };
        let owned = &mut OwnedSteps::default();
        let passed = settled(&steps, "", true, &mut exec, owned).unwrap();
        assert!(passed.differences.is_empty(), "{:?}", passed.differences);
        assert_eq!(passed.left_open[0], "Coins (now 40)");
        let notes = passed.notes("shop", &steps, true);
        assert!(notes.contains("left these open") && notes.contains("Coins (now 40)"));
        assert!(notes.contains("RENIUM/checks/shop.txt"), "{notes}");
        assert_eq!(passed.notes("shop", &steps, false), "");
        assert!(passed.notes("shop", &steps, true).contains("step 2 is"));
        let mut mended = steps[..2].to_vec();
        let nothing = settled(&mended, "0.8.0", true, &mut exec, owned).unwrap();
        assert!(nothing.notes("shop", &mended, false).contains("step 2 is"));
        mended[1].answer = None;
        let kept = settled(&mended, "0.8.0", true, &mut exec, owned).unwrap();
        let answer = kept.kept[1].answer.as_deref();
        assert_eq!(answer, Some(r#"{"changed":["opened Shop"]}"#));
        assert_eq!(kept.notes("shop", &mended, false), "");
        assert_eq!(passed.kept, steps);
        let also = ["played Shop.Click3", "played Shop.Till"].map(str::to_owned);
        assert_eq!(passed.missing(&also), ["played Shop.Till"]);
    }

    #[test]
    fn what_a_newer_version_tells_besides_is_kept_and_named() {
        let mut game = Game::default();
        let mut run = |args: &[String], _: Option<&str>, _: bool| {
            let mut step = game.run(args);
            match args[0].as_str() {
                "inp" => step.text = r#"{"changed":["opened Shop"],"pressed":"Buy"}"#.into(),
                "ui" => step.text = r#"{"n":1,"drawn":2,"pressed":3}"#.into(),
                _ => {}
            }
            step
        };
        let steps = [
            line("play -s", Some("")),
            line(
                "inp -p 1 click Shop.Buy",
                Some(r#"{"changed":["opened Shop"]}"#),
            ),
            line("ui -p 1", Some(r#"{"n":1}"#)),
        ];
        let owned = &mut OwnedSteps::default();
        let grown = settled(&steps, "0.8.0", true, &mut run, owned).unwrap();
        assert!(grown.differences.is_empty(), "{:?}", grown.differences);
        assert_eq!(grown.news, ["drawn", "pressed"]);
        let kept = grown.kept[2].answer.as_deref();
        assert_eq!(kept, Some(r#"{"drawn":2,"n":1,"pressed":3}"#));
        let notes = grown.notes("shop", &steps, true);
        assert!(notes.contains("kept: drawn"), "{notes}");
        let own = settled(&steps, checks::RENIUM, true, &mut run, owned).unwrap();
        assert!(own.news.is_empty());
        assert_eq!(own.differences.len(), 3, "{:?}", own.differences);
        assert!(!own.unsteady);
    }

    #[test]
    fn a_value_that_is_another_one_in_each_run_is_told_as_unsteady() {
        let mut game = Game::default();
        let mut run = |args: &[String], _: Option<&str>, _: bool| {
            let mut step = game.run(args);
            if args[0] == "l" {
                let coins = ["3", "90"][usize::from(game.clock > 4)];
                step.text = format!(r#"{{"Coins":{coins}}}"#);
            }
            step
        };
        let steps = [
            line("play -s", Some("")),
            line("l --server coins", Some(r#"{"Coins":40}"#)),
        ];
        let owned = &mut OwnedSteps::default();
        let found = settled(&steps, checks::RENIUM, true, &mut run, owned).unwrap();
        assert_eq!(differences(&found), ["Coins 40 -> 3, then 90"]);
        assert!(found.unsteady);
    }

    #[test]
    fn an_open_session_is_used_while_it_answers_the_same_and_stays_open() {
        let mut game = Game {
            price: 60,
            coins: 100,
            running: true,
            ..Game::default()
        };
        let steps = [
            line("play -s", Some("")),
            line("inp -p 1 click Shop.Buy", Some("")),
            line("l --server coins", Some(r#"{"Coins":40,"at":<varies>}"#)),
            line("play -x", Some("")),
        ];
        for (outdated, starts) in [(false, 0), (false, 1), (true, 1)] {
            game.outdated = outdated;
            let settled = game.settled(&steps, false).unwrap();
            assert!(settled.differences.is_empty(), "{:?}", settled.differences);
            assert_eq!(
                (game.starts(), game.running),
                (starts, true),
                "{:?}",
                game.log
            );
        }
        let restart = game.log.iter().find(|c| c.starts_with("play -r")).unwrap();
        assert_eq!(restart, "play -r --mode play --saves real --device off -s");

        game.coins = 100;
        let two = [line("play -s --device iPad", Some("")), steps[2].clone()];
        assert!(differences(&game.settled(&two, false).unwrap()) == ["Coins 40 -> 100"]);
        assert_eq!(game.log.iter().filter(|c| c.contains("iPad")).count(), 2);

        (game.separate, game.outdated) = (true, true);
        let rejoins = ["play -s", "play -x", "play -r", "play -x"].map(|c| line(c, Some("")));
        game.settled(&rejoins, false).unwrap();
        assert_eq!(
            game.log[1..],
            [
                "play -r --mode play --device off -s --saves fresh",
                "play -x",
                "play -r --saves copy",
            ]
        );

        (game.separate, game.outdated) = (false, true);
        let seeded = [line("play -s --seed Main/7=5", Some(""))];
        game.settled(&seeded, false).unwrap();
        assert!(game.log[1].contains("--saves fresh"), "{:?}", game.log);

        game.by_hand = true;
        let refused = game.settled(&steps, false).err().unwrap();
        assert!(refused.contains("did not start"), "{refused}");
        assert!(game.running && game.log == ["play --probe"]);
    }

    #[test]
    fn a_step_that_fails_brings_its_picture_and_ends_the_session() {
        let mut game = Game {
            broken: true,
            ..Game::default()
        };
        let steps = [
            line("play -s", Some("")),
            line("inp -p 2 click Shop.Buy", Some("")),
            line("l --server coins", Some("")),
        ];
        let settled = game.settled(&steps, false).unwrap();
        assert_eq!(settled.round.failed, Some(1));
        let last = settled.round.answers.last().unwrap();
        assert_eq!(last.args.join(" "), "sc -p 2");
        assert!(!game.running);
        assert_eq!(game.log.len(), 5, "{:?}", game.log);
        assert_eq!(game.log[4], format!("play -x --owned-launch n{}", 2));
    }

    #[test]
    fn what_a_check_changes_in_edit_is_in_its_play_and_undone_after_it() {
        let mut game = Game {
            coins: 100,
            running: true,
            ..Game::default()
        };
        let steps = [
            line("l --edit workspace:SetAttribute('Test',1)", Some("ok")),
            line("play -s", Some("")),
            line("l --server coins", Some(r#"{"Coins":100,"at":<varies>}"#)),
            line("play -x", Some("")),
        ];
        let settled = game.settled(&steps, false).unwrap();
        assert!(settled.differences.is_empty(), "{:?}", settled.differences);
        assert_eq!((game.starts(), settled.round.stay), (1, 0));
        assert_eq!(game.changes, 0);
        assert!(game.log.last().unwrap().contains("history:Undo()"));
        let codes = [LAST_CHANGE, NEW_STEPS, KEEP_STEPS];
        for code in codes.into_iter().chain([&*undo(2, false), &undo(2, true)]) {
            crate::studio::automation::validate_luau_syntax(code).unwrap();
        }
    }

    #[test]
    fn a_check_leaves_out_edits_pushes_and_the_names_of_captures() {
        let ran = [
            "se src/A.luau",
            "sr A",
            "l --edit Instance.new('Part',workspace)",
            "l --edit return(#workspace:GetChildren())",
            "l workspace:SetAttribute('Test',1)",
            "sc --frames-ms 0 --run Instance.new('Part',workspace)",
            "sc --frames-ms 0,90 --run workspace.Fire:Emit(9)",
            "test --push A.luau B.luau --until X --shot a.png -t 5",
            "play -r --device iPad --saves copy",
            "lc return(1)",
            "sc -p 1 -o out/a.png",
            "sc -p 1 --like design.png",
            "sc -p 1 --like=design.png out/a.png",
            "sc -p 1 --frames-ms 0 --run Instance.new('Part',workspace)",
            "inp -p 1 --shot=b.png click Shop wait 1",
            "ps",
            "play -x",
        ]
        .iter()
        .enumerate()
        .map(|(index, command)| Ran {
            number: index + 1,
            line: line(command, None),
            errors: Vec::new(),
            also: Vec::new(),
        })
        .collect::<Vec<_>>();
        let (kept, left) = repeatables(&ran, Open::new(), Path::new("."));
        let kept = kept.iter().map(|ran| ran.line.args.join(" "));
        assert_eq!(
            kept.collect::<Vec<_>>(),
            [
                "l --edit Instance.new('Part',workspace)",
                "l --edit return(#workspace:GetChildren())",
                "l --edit workspace:SetAttribute('Test',1)",
                "sc --frames-ms 0,90 --run workspace.Fire:Emit(9)",
                "test --until X -t 5 --shot",
                "play -r --device iPad --saves copy",
                "lc return(1)",
                "sc -p 1",
                "sc -p 1 --like design.png",
                "sc -p 1 --like=design.png",
                "sc -p 1 --frames-ms 0 --run Instance.new('Part',workspace)",
                "inp -p 1 click Shop wait 1 --shot",
                "play -x",
            ]
        );
        assert_eq!(left, [1, 2, 6, 16]);

        let root = crate::tests::support::temp_dir("typed-check");
        std::fs::write(root.join("renium.project.jsonc"), "{\"schemaVersion\": 1}").unwrap();
        let step = Queued {
            number: 1,
            args: Vec::new(),
            stdin: Some("sg Gold\nf Workspace Sign\nps\n".into()),
            cwd: root.clone(),
        };
        let mut left = Vec::new();
        let asked = typed("signs: the sign", &step, "", &mut left).unwrap();
        assert_eq!(asked.steps.len(), 1);
        assert_eq!(left_out(&left), "\nLeft out: steps 1, 3");
    }

    #[test]
    fn a_check_chooses_no_programs() {
        let root = crate::tests::support::temp_dir("check-reach");
        let own = format!("sc -o {}", root.join("a.png").display());
        for step in [
            "test --push --until X",
            "l -o out/a.json return(1)",
            "sc a.png",
            &own,
            "oc datastore set Coins 1 5",
            "publish",
            "se A.luau --new",
            "cfg set studioAudioMode mute",
        ] {
            assert_eq!(reaches_out(&line(step, None).args, &root), None, "{step}");
        }
        let kept = if cfg!(windows) { "C:/Windows" } else { "/etc" };
        let away = format!("l --out={kept}/a return(1)");
        for step in [
            "cfg set studioProgram ./a",
            "plugin install ./a",
            &away,
            "lc -o .git/hooks/a return(1)",
        ] {
            assert!(
                reaches_out(&line(step, None).args, &root).is_some(),
                "{step}"
            );
        }
    }

    #[test]
    fn a_check_starts_the_session_its_steps_relied_on() {
        let starts = |steps: &[&str], open: &Open| {
            let steps = steps.iter().map(|command| line(command, None)).collect();
            with_start(steps, open, Path::new("."))[0].args.join(" ")
        };
        let closed = Open::new();
        assert_eq!(starts(&["lc return(1)"], &closed), "play -s");
        assert_eq!(
            starts(&["--place a lc return(1)"], &closed),
            "--place a play -s"
        );
        assert_eq!(starts(&["l return(1)"], &closed), "l return(1)");
        assert_eq!(starts(&["wait 1ms", "tr Workspace"], &closed), "wait 1ms");
        assert_eq!(starts(&["test --until X", "co"], &closed), "test --until X");
        let mut open = Open::new();
        let start = line("play -r --push -p 2", None).args;
        assert!(!note_session(&mut open, &start, r#"{"launchNonce":"a"}"#).joined);
        let joined = line("play -s", None).args;
        note_session(
            &mut open,
            &joined,
            r#"{"alreadyRunning":true,"launchNonce":"a"}"#,
        );
        assert_eq!(starts(&["l return(1)"], &open), "play -r -p 2");
        let again = line("play -r", None).args;
        let answer = r#"{"launchNonce":"b","players":2,"saves":{"separate":true},"net":"high","device":{"device":{"name":"iPad"}}}"#;
        let started = note_session(&mut open, &again, answer);
        let taken = "--saves copy -p 2 --device iPad --net high";
        assert_eq!(started.taken.join(" "), taken);
        assert!(started.joined);
        assert_eq!(starts(&["l return(1)"], &open), format!("play -r {taken}"));
        note_session(&mut open, &line("play -x", None).args, "");
        assert_eq!(starts(&["l return(1)"], &open), "l return(1)");
    }

    #[test]
    fn a_check_is_compared_with_answers_of_a_session_of_its_own_only() {
        let root = crate::tests::support::temp_dir("kept-answers");
        std::fs::write(root.join("renium.project.jsonc"), "{}").unwrap();
        let mut open = Open::new();
        let start = line("play -s", None).args;
        note_session(&mut open, &start, r#"{"launchNonce":"a"}"#);
        let new = open.clone();
        note_session(&mut open, &line("ui -p 1", None).args, "");
        assert!(!open[""].used);
        note_session(&mut open, &line("lc x()", None).args, "");
        for (name, steps, open, answers) in [
            (
                "own",
                vec![line("play -s", Some("")), line("lc return(1)", Some("1"))],
                &open,
                2,
            ),
            (
                "joined",
                vec![line("play -s", None), line("lc return(1)", Some("1"))],
                &open,
                0,
            ),
            ("late", vec![line("lc return(1)", Some("1"))], &open, 0),
            ("next", vec![line("lc return(1)", Some("1"))], &new, 1),
            (
                "offline",
                vec![line("q a.rbxl x", Some("1"))],
                &Open::new(),
                1,
            ),
        ] {
            let ran = steps.into_iter().enumerate().map(|(number, line)| Ran {
                number,
                line,
                errors: Vec::new(),
                also: Vec::new(),
            });
            let check = checks::read_keep(name).unwrap();
            let told = keep(check, ran.collect(), open, &root).unwrap();
            assert_eq!(told.contains("ran before"), answers == 0, "{told}");
            let kept = checks::find(Some(&checks::root(&root).unwrap()), name).unwrap();
            let answered = kept.steps.iter().filter(|step| step.answer.is_some());
            assert_eq!(answered.count(), answers, "{name}");
            assert_eq!(kept.steps[0].args[0] == "play", name != "offline");
        }
    }
}
