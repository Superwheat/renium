//! `rbx turn`: an agent's place in the line for a Studio that several share,
//! and the place that `-w` gives a single command there.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use super::{DaemonFailure, op, presence};
use crate::app::context;
use crate::app::output::{ReportedFailure, print_json_output};
use crate::cli::TurnArgs;
use crate::daemon::daemon_control_request;
use crate::project::copies::{self, Copy, Update, Works};
use crate::studio::line::KEEPS;
use crate::studio::renium::Kind;
use crate::system::tools::{child_command, which};

const ASKS_EVERY: Duration = Duration::from_millis(500);
/// The first in line asks more often, for Studio stands idle until it does.
const FIRST_ASKS_EVERY: Duration = Duration::from_millis(100);
/// How long a new background process may take to serve who waits in line.
const NEW_DAEMON: Duration = Duration::from_secs(30);
/// How long a Studio beside the others may take to open.
const OPENS: u32 = 300;
/// How many files a push names; for more it looks for the changes itself.
const NAMED: usize = 200;
/// How many files of a kind an answer names.
const LISTED: usize = 20;

fn ask(project: Option<&Path>, parameters: Value) -> Result<Value> {
    daemon_control_request(op::TURN, project, parameters, false)
}

/// Waits in line until it is the turn that `asks` names, for `seconds` at the
/// most.
fn wait_in_line(project: Option<&Path>, mut asks: Value, seconds: Option<f64>) -> Result<Value> {
    let started = Instant::now();
    let mut answered = Instant::now();
    let mut told = Value::Null;
    let mut pause = ASKS_EVERY;
    asks["action"] = json!("ask");
    loop {
        asks["waited"] = json!(started.elapsed().as_secs_f64());
        match ask(project, asks.clone()) {
            Ok(answer) if answer["yours"] == true || !answer["changed"].is_null() => {
                return Ok(answer);
            }
            Ok(answer) => {
                asks["again"] = json!(true);
                answered = Instant::now();
                pause = match answer["before"] == 0 {
                    true => FIRST_ASKS_EVERY,
                    false => ASKS_EVERY,
                };
                let place = json!([answer["before"], answer["for"]]);
                if place != told {
                    eprintln!("{}", answer["told"].as_str().unwrap_or_default());
                    if told.is_null()
                        && !asks["name"]
                            .as_str()
                            .is_none_or(|name| name.starts_with('#'))
                    {
                        eprintln!(
                            "When this command is ended, the same one waits at this place again for 2 hours"
                        );
                    }
                    told = place;
                }
            }
            Err(error)
                if told.is_null()
                    || error.is::<DaemonFailure>()
                    || answered.elapsed() > NEW_DAEMON =>
            {
                return Err(error);
            }
            Err(_) => {}
        }
        if let Some(seconds) = seconds.filter(|limit| started.elapsed().as_secs_f64() >= *limit) {
            bail!("It did not become your turn in Studio within {seconds:.0} s");
        }
        thread::sleep(pause);
    }
}

/// The turn that this command has, given back when it is dropped.
pub(crate) struct Held<'a> {
    project: Option<&'a Path>,
    name: String,
    copy: Option<Copy>,
}

impl Held<'_> {
    /// Ends the Play that was started in the turn, then the turn.
    fn end(&self) -> Result<Value> {
        let name = json!(self.name);
        let line = ask(self.project, json!({ "action": "show" }))?;
        if line["name"] == name && line["playOf"] == name {
            stop_play(self.project)?;
        }
        self.leave_copy();
        ask(self.project, json!({ "action": "end", "name": name }))
    }

    fn leave_copy(&self) {
        if let Some(copy) = &self.copy {
            let _ = copy.clone().set_works(None);
        }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.leave_copy();
        let _ = ask(self.project, json!({ "action": "end", "name": self.name }));
        context::set_turn(None);
    }
}

fn stop_play(project: Option<&Path>) -> Result<()> {
    let stopped = daemon_control_request(op::PLAY_STOP, project, json!({}), false)?;
    ensure!(stopped["ok"] != false, "The Play did not end: {stopped}");
    Ok(())
}

/// Waits for the turn that `asks` names, which this command then belongs to,
/// and ends the Play that a turn before it left.
fn begin(project: Option<&Path>, asks: Value, seconds: Option<f64>) -> Result<Value> {
    let name = asks["name"].as_str().map(str::to_string);
    let answer = wait_in_line(project, asks, seconds)?;
    if answer["yours"] != true {
        return Ok(answer);
    }
    context::set_turn(name);
    if answer["playLeft"] == true {
        stop_play(project)?;
    }
    Ok(answer)
}

/// Gives a command that asked by `-w` its turn in the same line, and Studio
/// for as long as the answer lives. One of a turn has it already.
pub(crate) fn for_this_command(project: Option<&Path>, seconds: f64) -> Result<Option<Held<'_>>> {
    if !context::turn().is_empty() {
        return Ok(None);
    }
    let started = Instant::now();
    let process = std::process::id();
    let name = format!("#{process}");
    let copy = None;
    let held = Held {
        project,
        name,
        copy,
    };
    let asks = json!({
        "name": held.name,
        "minutes": 1,
        "why": crate::daemon::command_line(),
        "process": process,
    });
    begin(project, asks, Some(seconds)).context("This did not run")?;
    let left = seconds - started.elapsed().as_secs_f64();
    presence::wait_for_play_to_end(project, left.max(0.0))?;
    Ok(Some(held))
}

/// Where a request goes that a command makes in a copy.
pub(crate) enum Reached {
    Root(PathBuf),
    Answer(Value),
}

/// Where a request for a Studio goes from the copy that this command works in,
/// None where it stays with the project that it names.
pub(crate) fn studio_of(
    operation: u16,
    parameters: &Value,
    root: Option<&Path>,
) -> Result<Option<Reached>> {
    let Some(copy) = copies::here() else {
        return Ok(None);
    };
    let reads_files = matches!(operation, op::LIVE_STATUS | op::LIVE_STOP);
    let is_other = operation != op::STUDIO_OPEN
        && !super::runtime::automation_requires_runtime(operation, parameters);
    if reads_files || is_other {
        return Ok(None);
    }
    // A command that opens the project's Studio on its way names the project.
    if root.is_some_and(|root| root.starts_with(&copy.project)) {
        return Ok(None);
    }
    let name = &copy.name;
    match copy.works {
        Some(Works::Beside) => Ok(None),
        None => bail!(
            "`{name}` has no turn now, and this is its copy of {}. `rbx turn {name} MINUTES WHY --copy` gets a Studio for it",
            copy.project.display()
        ),
        Some(Works::InProject) => {
            let cwd = std::env::current_dir()?;
            let root = root.map_or(cwd, Path::to_path_buf);
            let edits = super::presence::edits_studio_directly(operation, parameters)
                || matches!(
                    operation,
                    op::PULL
                        | op::PUSH_LOST
                        | op::LIVE_START
                        | op::RETRY_PENDING
                        | op::DISCARD_PENDING
                        | op::MULTI_EDIT
                        | op::STUDIO_OPEN
                        | op::STUDIO_CLOSE
                        | op::STUDIO_SAVE
                        | op::PACKAGE_DESYNC
                        | op::PACKAGE_PUBLISH
                        | op::PACKAGE_UPDATE
                        | op::ASSET_INSERT
                        | op::GENERATE_MODEL
                        | op::STUDIO_TOOL
                        | op::UPDATE_STUDIOS
                        | op::PLACE_PUBLISH
                        | op::GROUND_MOVES
                );
            ensure!(
                !edits,
                "This did not run: `{name}` borrows the Studio of the project, whose Edit is not for the changes of a copy. `rbx turn {name} MINUTES WHY --copy --own` waits for a Studio of its own"
            );
            Ok(Some(match operation {
                op::PUSH => Reached::Answer(json!({
                    "ok": true,
                    "unchanged": true,
                    "note": "Nothing to push: each Play of this turn runs the scripts of the copy, from the next `rbx play -s` or `-r` on",
                })),
                _ => Reached::Root(copy.in_project(&root).unwrap_or(root)),
            }))
        }
    }
}

/// The folder that stands for `cwd` in the copy where the turn `name` works.
pub(crate) fn works_in(name: &str, cwd: &Path) -> Option<PathBuf> {
    let copy = (!name.is_empty()).then(|| Copy::known(name, cwd))??;
    copy.works?;
    copy.in_copy(&crate::system::files::canonical_path(cwd).ok()?)
}

/// The folder where the command of a turn runs in its copy.
pub(crate) fn runs_in(args: &TurnArgs, cwd: &Path) -> Option<PathBuf> {
    let copy = Copy::known(args.name.as_deref()?, cwd).filter(|_| args.copy)?;
    copy.in_copy(&crate::system::files::canonical_path(cwd).ok()?)
}

/// The folder of the copy that a Play in the project's Studio tries.
pub(crate) fn tried_copy() -> Option<Copy> {
    copies::here().filter(|copy| copy.works == Some(Works::InProject))
}

fn told_of(copy: &Copy, update: &Update) -> Value {
    let mut told = json!({ "copy": copy.root });
    for (key, files) in [
        ("fromProject", &update.taken),
        ("conflicts", &update.conflicts),
        ("projectWon", &update.overruled),
    ] {
        if files.len() > LISTED {
            told[key] = json!({ "files": files.len(), "first": files[..LISTED] });
        } else if !files.is_empty() {
            told[key] = json!(files);
        }
    }
    if !update.overruled.is_empty() {
        told["yoursBefore"] = json!(copy.root.join(copies::OVERRULED));
    }
    told
}

fn without_conflicts(copy: &Copy, update: &Update) -> Result<()> {
    ensure!(
        update.conflicts.is_empty(),
        "The project changed the same lines as the copy: choose between the markers in {} below {}, then repeat this. The place in line stays",
        update.conflicts.join(", "),
        copy.root.display()
    );
    Ok(())
}

/// Runs an `rbx` command in `folder` and gives what it answers.
fn rbx(folder: &Path, turn: &str, arguments: &[OsString]) -> Result<Value> {
    let program = std::env::current_exe().context("Cannot locate the Renium executable")?;
    let ran = child_command(program)
        .args(["--output-mode", "json"])
        .args(arguments)
        .current_dir(folder)
        .env("RENIUM_TURN", turn)
        .output()?;
    let said = String::from_utf8_lossy(&ran.stderr);
    ensure!(ran.status.success(), "{}", said.trim());
    Ok(serde_json::from_slice(&ran.stdout).unwrap_or_default())
}

/// Opens a Studio on a place that is built from the copy.
fn open_beside(copy: &Copy, root: &Path, project: &Path, kind: Kind) -> Result<()> {
    let place = copy.place();
    let _ = std::fs::remove_file(&place);
    let mut build: Vec<OsString> = vec!["bep".into(), "-o".into(), (&place).into()];
    let opened = super::studio_target_for_root(project).and_then(|target| target.file);
    let opened = opened.filter(|file| file.is_file());
    if let Some(base) = opened.or_else(|| crate::rbx::model::kept_base(project)) {
        build.extend(["--base".into(), base.into()]);
    }
    rbx(root, &copy.name, &build).context("The copy did not become a place")?;
    let mut open: Vec<OsString> = vec!["ro".into(), (&place).into()];
    open.extend(["--wait-seconds".into(), OPENS.to_string().into()]);
    if kind == Kind::Headless {
        open.push("--headless".into());
    }
    rbx(root, &copy.name, &open).context("The Studio of this turn did not open")?;
    Ok(())
}

/// What a turn in a copy asks of its Studio.
#[derive(Clone, Copy)]
struct Needs {
    own: bool,
    window: bool,
}

/// The kind of Studio that a turn opens beside the one of `project`: one like it,
/// unless the user chose.
fn kind_beside(project: &Path, window: bool) -> Kind {
    if window {
        return Kind::Usual;
    }
    crate::project::config::user_turn_studio().unwrap_or_else(|| {
        let own = super::studio_target_for_root(project);
        own.map_or(Kind::Usual, |own| super::last_studio(project, &own))
    })
}

/// Waits for a turn that works in the copy, and has a Studio ready for it.
fn begin_in_copy(
    project: &Path,
    held: &mut Held,
    mut asks: Value,
    mut needs: Needs,
    seconds: Option<f64>,
) -> Result<Value> {
    let mut copy = held.copy.clone().context("A turn in a copy has one")?;
    if copy.works.is_some() {
        // One that goes on, unless what had it was ended.
        let line = ask(Some(project), json!({ "action": "show" }))?;
        let turns = line["turns"].as_array();
        if turns.is_some_and(|turns| turns.contains(&json!(copy.name))) {
            return begin(Some(project), asks, seconds);
        }
        copy.set_works(None)?;
    }
    let kind = kind_beside(project, needs.window);
    let started = Instant::now();
    loop {
        let (update, tries) = copy.update()?;
        without_conflicts(&copy, &update)?;
        asks["copy"] = json!({
            "root": copy.root,
            "tries": tries && !needs.own,
            "window": kind != Kind::Headless,
        });
        let left = seconds.map(|limit| (limit - started.elapsed().as_secs_f64()).max(0.0));
        let mut answer = begin(Some(project), asks.clone(), left)?;
        if answer["yours"] != true {
            return Ok(answer);
        }
        copies::set_here(Some(copy.clone()));
        let beside = answer["beside"] == true;
        let (update, still_tries) = copy.update()?;
        if !update.conflicts.is_empty() || !beside && !still_tries {
            let waits = json!({ "action": "end", "name": copy.name, "waits": true });
            ask(Some(project), waits)?;
            without_conflicts(&copy, &update)?;
            continue;
        }
        // What the copy leaves as it is runs from the Studio of the project.
        if !beside && let Err(error) = push_project(project, &[]) {
            eprintln!(
                "The Studio of the project does not have what its files have, so this waits for one of its own: {error:#}"
            );
            let waits = json!({ "action": "end", "name": copy.name, "waits": true });
            ask(Some(project), waits)?;
            needs.own = true;
            continue;
        }
        copy.set_works(Some(match beside {
            true => Works::Beside,
            false => Works::InProject,
        }))?;
        copies::set_here(Some(copy.clone()));
        held.copy = Some(copy.clone());
        if beside {
            open_beside(&copy, &folder_in(&copy, project), project, kind)?;
        }
        if let (Some(answer), Value::Object(told)) =
            (answer.as_object_mut(), told_of(&copy, &update))
        {
            answer.extend(told);
        }
        answer["studio"] = json!(match beside {
            true => "One of its own, opened from the copy; it closes with the turn",
            false => "The project's: each Play of the turn runs the scripts of the copy",
        });
        return Ok(answer);
    }
}

/// The folder of the copy that stands for `project`, one of its places maybe.
fn folder_in(copy: &Copy, project: &Path) -> PathBuf {
    copy.in_copy(project).unwrap_or_else(|| copy.root.clone())
}

/// Brings the changes of the copy into the project, and into its Studio where
/// one is open.
fn keep(copy: &Copy, project: &Path, seconds: Option<f64>) -> Result<Value> {
    let started = Instant::now();
    let line = loop {
        let line = ask(Some(project), json!({ "action": "show" }))?;
        if line["inProject"] != true || line["name"] == copy.name {
            break line;
        }
        ensure!(
            seconds.is_some_and(|limit| started.elapsed().as_secs_f64() < limit),
            "Nothing was kept: {}, in the files of the project itself, which may hold what it only tries. `rbx turn {} --keep -w 600` waits until it is done",
            line["now"].as_str().unwrap_or_default(),
            copy.name
        );
        thread::sleep(ASKS_EVERY);
    };
    let (update, mapped, others) = copy.keep()?;
    let mut told = told_of(copy, &update);
    told["kept"] = json!([&mapped[..], &others[..]].concat());
    if !update.left_out.is_empty() {
        let left = &update.left_out[..update.left_out.len().min(LISTED)];
        told["onlyInCopy"] = json!({ "files": update.left_out.len(), "first": left });
    }
    if mapped.is_empty() || line["isOpen"] != true {
        return Ok(told);
    }
    let files = mapped.iter().map(|file| copy.project.join(file).into());
    let files = files.collect::<Vec<_>>();
    let named = if files.len() <= NAMED {
        &files[..]
    } else {
        &[]
    };
    let pushed = push_project(project, named);
    told["inStudio"] = json!(pushed.is_ok());
    if let Err(error) = pushed {
        told["note"] = json!(format!(
            "The files are in the project, but its Studio did not get them: {error:#}"
        ));
    }
    Ok(told)
}

/// Brings `files` of the project into its Studio, or all that changed.
fn push_project(project: &Path, files: &[OsString]) -> Result<()> {
    let push = std::iter::once("ps".into()).chain(files.iter().cloned());
    let pushed = rbx(project, KEEPS, &push.collect::<Vec<_>>())?;
    ensure!(pushed["ok"] != false, "{pushed}");
    Ok(())
}

/// Runs a command whose `rbx` commands belong to the turn, in `folder` where
/// it has one.
pub(crate) fn run(name: &str, folder: Option<&Path>, command: &[OsString]) -> Result<()> {
    let (program, arguments) = command.split_first().context("Name a command after --")?;
    let named = program.to_str().filter(|name| !name.contains(['/', '\\']));
    let path = match named {
        Some(name) => which(name)?,
        None => std::path::absolute(program)?,
    };
    let mut runs = child_command(&path);
    if let Some(folder) = folder {
        runs.current_dir(folder);
    }
    let status = runs
        .args(arguments)
        .env("RENIUM_TURN", name)
        .env(crate::IN_A_SCRIPT, "1")
        .status()
        .with_context(|| format!("Could not run {}", path.display()))?;
    if !status.success() {
        eprintln!("{} ended with {status}", program.display());
        return Err(ReportedFailure.into());
    }
    Ok(())
}

/// Whether a turn with a command says how long that needs.
pub(crate) fn check(args: &TurnArgs) -> Result<()> {
    ensure!(
        args.command.is_empty() || args.minutes.is_some(),
        "Say how many minutes the command needs: rbx turn {} MINUTES WHY {}-- COMMAND",
        args.name.as_deref().unwrap_or("NAME"),
        if args.copy { "--copy " } else { "" }
    );
    Ok(())
}

pub(crate) fn command(args: TurnArgs, project: Option<&Path>) -> Result<()> {
    check(&args)?;
    let name = args.name.unwrap_or_else(context::turn);
    let cwd = std::env::current_dir()?;
    let start = project.map_or(cwd, Path::to_path_buf);
    let here = copies::here();
    // The line is that of the project, also for what is asked in a copy.
    let whole = here.as_ref().and_then(|copy| copy.in_project(&start));
    let start = whole.unwrap_or(start);
    let project = match (project, &here) {
        (None, None) => None,
        _ => Some(start.as_path()),
    };
    if name.is_empty() {
        ensure!(!args.end, "Name the turn to end: rbx turn NAME -x");
        let mut line = ask(project, json!({ "action": "show" }))?;
        if let Some(line) = line.as_object_mut() {
            line.retain(|key, _| !matches!(key.as_str(), "turns" | "inProject" | "isOpen"));
        }
        return print_json_output(&line, false);
    }
    let in_a_name = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
    ensure!(
        name.chars().all(in_a_name),
        "{name:?} is no name for a turn: take letters, digits, -, _ and . only"
    );
    let known = || Copy::known(&name, &start);
    if args.end {
        let copy = known().filter(|copy| copy.works.is_some());
        copies::set_here(copy.clone());
        let held = Held {
            project,
            name,
            copy,
        };
        context::set_turn(Some(held.name.clone()));
        let ended = held.end();
        std::mem::forget(held);
        return print_json_output(&ended?, false);
    }
    if args.keep {
        let copy = known().with_context(|| {
            format!("`{name}` has no copy of this project; `rbx turn {name} --copy` makes one")
        })?;
        let root = project_root(&start)?;
        return print_json_output(&keep(&copy, &root, args.wait)?, false);
    }
    // One that is asked for in its copy works there.
    let in_copy = args.copy || here.is_some_and(|copy| copy.name == name);
    let runs = !args.command.is_empty();
    if args.copy && args.minutes.is_none() {
        let copy = Copy::named(&name, &start)?;
        let (update, _) = copy.update()?;
        return print_json_output(&told_of(&copy, &update), false);
    }
    let asks = json!({
        "name": name,
        "minutes": args.minutes,
        "why": args.why.join(" "),
        "process": runs.then(std::process::id),
    });
    let copy = in_copy.then(|| Copy::named(&name, &start)).transpose()?;
    let mut held = Held {
        project,
        name: name.clone(),
        copy,
    };
    let root = in_copy.then(|| project_root(&start)).transpose()?;
    let needs = Needs {
        own: args.own,
        window: args.window,
    };
    let begun = match &root {
        Some(root) => begin_in_copy(root, &mut held, asks, needs, args.wait),
        None => begin(project, asks, args.wait),
    };
    let mut answer = match begun {
        Ok(answer) => answer,
        Err(error) => {
            // The place in line stays, but not a turn that could not begin.
            let began = held.copy.as_ref().is_some_and(|copy| copy.works.is_some());
            if !began {
                std::mem::forget(held);
            }
            return Err(error);
        }
    };
    if answer["yours"] != true {
        std::mem::forget(held);
        if let Some(answer) = answer.as_object_mut() {
            answer.remove("yours");
        }
        return print_json_output(&answer, false);
    }
    let folder = (held.copy.as_ref().zip(root.as_ref())).map(|(copy, root)| folder_in(copy, root));
    if runs {
        if let (Some(folder), Some(studio)) = (&folder, answer["studio"].as_str()) {
            eprintln!("Runs in {}. Studio: {studio}", folder.display());
        }
        let ran = run(&held.name, folder.as_deref(), &args.command);
        let ended = held.end();
        std::mem::forget(held);
        ran?;
        return ended.map(drop);
    }
    std::mem::forget(held);
    if let Some(answer) = answer.as_object_mut() {
        answer.retain(|key, _| !matches!(key.as_str(), "playLeft" | "beside" | "has"));
        answer.insert("next".into(), json!(format!("rbx turn {name} -x")));
    }
    print_json_output(&answer, false)
}

fn project_root(start: &Path) -> Result<PathBuf> {
    let project = crate::project::config::try_resolve_project_path(None, Some(start))?;
    let project = project.context("No project is here")?;
    Ok(crate::system::files::canonical_path(
        project.parent().unwrap_or(start),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::{OpenStudio, StudioReopenTarget, write_studio_target_for_root};

    #[test]
    fn the_studio_of_a_turn_is_like_the_projects_unless_the_user_chose() {
        let name = "automation::turn::tests::the_studio_of_a_turn_is_like_the_projects_unless_the_user_chose";
        if !crate::tests::support::runs_for_a_new_user(name) {
            return;
        }
        let project = crate::tests::support::temp_dir("turn-studio");
        assert!(kind_beside(&project, false) == Kind::Usual);
        let config = crate::project::config::user_config_path().unwrap();
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        for chosen in [None, Some(Kind::Headless), Some(Kind::Usual)] {
            if let Some(chosen) = chosen {
                let chosen = json!({ "studioHeadlessTurns": chosen == Kind::Headless });
                std::fs::write(&config, chosen.to_string()).unwrap();
            }
            for studio in [Kind::Headless, Kind::Renium, Kind::Usual] {
                let open = OpenStudio {
                    target: StudioReopenTarget {
                        file: None,
                        game_id: Some(10),
                        place_id: Some(5),
                    },
                    studio,
                    pid: None,
                };
                write_studio_target_for_root(&project, &open).unwrap();
                assert!(kind_beside(&project, false) == chosen.unwrap_or(studio));
                assert!(kind_beside(&project, true) == Kind::Usual);
            }
        }
    }
}
