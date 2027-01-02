//! `rbx sp`: what the plugins in Studio show, and the use of it. Their buttons,
//! menus and questions belong to the window or to the engine that has none, and
//! their panels to Renium's own plugin. Studio's own windows are in
//! `own_windows.rs`.
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use serde::Deserialize;
use serde_json::{Value, json};

use super::input::panel_commands;
use super::own_windows::{MAIN, Shows, Studio, Window, title_of};
use super::{absolute_from_cwd, compact_input_result, wait_for_player_bridge};
use crate::app::output;
use crate::automation::commands::{daemon_result, input_actions};
use crate::automation::op;
use crate::cli::BridgeConnectionArgs;
use crate::editor::sync::keeps_out_of_undo;
use crate::studio::bridge::{BridgeServer, BridgeTarget};
use crate::studio::headless::{self, Session};
use crate::studio::native::serializer;
use crate::system::LockRecover;

/// The ID of what closes a menu, a question or a file dialog.
const CANCEL: &str = "cancel";
/// Begins the ID of an answer that Studio draws, before its window and its name.
const DRAWN: &str = "drawn:";
/// What the 3D view is called, where the tools of plugins take their clicks.
const VIEW: &str = "view";
/// What is said of a question that takes no answer from here.
pub(crate) const ONLY_A_PERSON: &str = "Only a person can answer it, in Studio";
const POLL: Duration = Duration::from_millis(100);
/// A press is over once nothing has changed for this long.
const QUIET: Duration = Duration::from_millis(300);
const SETTLE_LIMIT: Duration = Duration::from_secs(2);
const FILE_LIMIT: Duration = Duration::from_secs(10);
const PANEL_LIMIT: Duration = Duration::from_secs(30);
const MOST_NAMED: usize = 30;
/// A window of Studio with more changes than that shows something else.
const MOST_CHANGED: usize = 30;
/// How much of a question is told, in characters.
const MOST_ASKED: usize = 1000;

#[derive(Args)]
pub(crate) struct StudioPluginsArgs {
    #[arg(
        help = "Press the button, command, menu item or answer with this text, or open this panel, also of Studio itself; with ACTIONS the panel or window they are for, or `view` for the 3D view. Without it: list all of them",
        value_name = "NAME"
    )]
    name: Option<String>,
    #[arg(
        help = "look, close, or input for the panel as in `rbx inp`: click, text, key, scroll-down, drag, wait-for",
        value_name = "ACTIONS",
        allow_negative_numbers = true
    )]
    actions: Vec<String>,
    #[arg(
        help = "File for the dialog that this opens; repeat it for several",
        long,
        value_name = "PATH"
    )]
    file: Vec<PathBuf>,
    #[arg(
        help = "Picture of the panel afterwards; pass FILE.png only to keep it",
        long,
        value_name = "FILE.png"
    )]
    shot: Option<Option<PathBuf>>,
    #[arg(
        help = "The plugins in this play client: its name, index or runtimeId",
        short,
        long,
        value_name = "NAME|N"
    )]
    pub(crate) player: Option<String>,
    #[arg(
        help = "Also Studio's own windows and commands, and what a panel has scrolled out of view",
        long
    )]
    all: bool,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

pub(crate) fn command(args: StudioPluginsArgs, project: Option<&Path>) -> Result<()> {
    let word = match args.actions.as_slice() {
        [word] => word.as_str(),
        _ => "",
    };
    let mut actions = match word {
        "look" | "close" => Vec::new(),
        _ => input_actions(&args.actions)?,
    };
    for action in actions.iter_mut().filter_map(Value::as_object_mut) {
        action.remove("warning");
    }
    let asked = json!({
        "name": args.name,
        "look": word == "look",
        "close": word == "close",
        "actions": actions,
        "files": args.file.into_iter().map(absolute_from_cwd).collect::<Vec<_>>(),
        "player": args.player,
        "all": args.all,
        "shot": args.shot.clone().map(|file| json!({ "file": file.map(absolute_from_cwd) })),
    });
    let mut result = daemon_result(
        op::STUDIO_PLUGINS,
        project,
        asked,
        false,
        Some(&args.bridge),
    )?;
    let mut text = words(&result);
    if let Some(shot) = result["shot"].as_str() {
        let _ = write!(text, "\n{}", json!({ "shot": shot }));
    } else if let Some(file) = args.shot {
        let panel = (result["opened"].as_array())
            .and_then(|opened| opened.first())
            .unwrap_or(&result)["panel"]
            .as_str()
            .filter(|panel| ![VIEW, MAIN].contains(panel));
        let picture = json!({
            "output": file.map(absolute_from_cwd),
            "player": args.player,
            "studio": args.player.is_none(),
            "preview": panel.map(|panel| format!("PluginGuiService.{panel}")),
            "crop": panel.map(|_| "Panel"),
        });
        let mut shot = daemon_result(op::SHOT, project, picture, false, Some(&args.bridge))
            .context("The rest is done; only the picture failed")?;
        compact_input_result(op::SHOT, &mut shot, None);
        let _ = write!(text, "\n{}", json!({ "shot": shot["path"] }));
        result["shot"] = shot["path"].take();
    }
    output::emit_global_output(&result, &text)
}

/// The answer in words, a line for each thing.
fn words(result: &Value) -> String {
    let mut text = String::new();
    let mut say = |line: String| {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&line);
    };
    if let Some(pressed) = result["pressed"].as_str() {
        say(format!("Pressed {pressed}"));
    }
    if result["gave"].is_array() {
        say(format!("Gave it {}", joined(&result["gave"])));
    }
    if let Some(buttons) = result["buttons"].as_object() {
        say("Buttons:".to_owned());
        for (plugin, buttons) in buttons {
            say(format!("  {plugin}: {}", joined(buttons)));
        }
    }
    if result["panels"].is_array() {
        say(format!("Panels: {}", joined(&result["panels"])));
    }
    if result["windows"].is_array() {
        say(format!("Studio's own: {}", joined(&result["windows"])));
        say(format!(
            "Studio's commands: {}",
            joined(&result["commands"])
        ));
    }
    for line in panel_words(result) {
        say(line);
    }
    if result["hits"].is_array() {
        say(format!("Clicked {}", joined(&result["hits"])));
    }
    for panel in result["others"].as_array().into_iter().flatten() {
        say(words(panel));
    }
    for panel in result["opened"].as_array().into_iter().flatten() {
        say(format!("Opened {}", words(panel)));
    }
    if result["nowClosed"].is_array() {
        say(format!("Closed {}", joined(&result["nowClosed"])));
    }
    if result["now"].is_array() {
        say(format!("Now: {}", joined(&result["now"])));
    }
    if result["menu"].is_array() {
        say(format!("Menu: {}", joined(&result["menu"])));
    }
    if let Some(question) = result["question"].as_str() {
        say(format!("Studio asks: {question}"));
        say(match joined(&result["answers"]) {
            answers if answers.is_empty() => ONLY_A_PERSON.to_owned(),
            answers => format!("Answers: {answers}"),
        });
    }
    if let Some(note) = result["note"].as_str() {
        say(note.to_owned());
    }
    text
}

/// What the panel of an answer shows, or what has changed in it.
fn panel_words(result: &Value) -> Vec<String> {
    let mut said = Vec::new();
    let Some(panel) = result["panel"].as_str() else {
        return said;
    };
    let size = match (&result["width"], &result["height"]) {
        (Value::Null, _) => String::new(),
        (width, height) => format!(" ({width}x{height})"),
    };
    let (lines, what) = match (&result["shows"], &result["changed"]) {
        (Value::Null, Value::Null) => (&Value::Null, ""),
        (Value::Null, changed) if changed == &json!([]) => match does_more(result) {
            true => (changed, ""),
            false => (changed, ": nothing changed"),
        },
        (Value::Null, changed) => (changed, " changed:"),
        (shows, _) if shows == &json!([]) => (shows, ": empty"),
        (shows, _) => (shows, ":"),
    };
    if result["closed"] != true && !(panel == VIEW && what.is_empty()) {
        said.push(format!("{panel}{size}{what}"));
    }
    for line in lines.as_array().into_iter().flatten() {
        said.push(format!("  {}", line.as_str().unwrap_or_default()));
    }
    if let Some(away) = result["away"].as_u64().filter(|away| *away > 0) {
        said.push(format!("  {away} more out of view: scroll, or --all"));
    }
    if result["closed"] == true {
        said.push(format!("Closed {panel}"));
    }
    said
}

/// Whether something opened, closed or was switched.
fn does_more(result: &Value) -> bool {
    let kinds = ["opened", "nowClosed", "now", "question", "menu"];
    kinds.iter().any(|kind| !result[*kind].is_null())
}

fn joined(items: &Value) -> String {
    let items = items.as_array().into_iter().flatten();
    items
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(super) struct Item {
    pub(super) id: String,
    text: String,
    enabled: Option<bool>,
    checked: bool,
    items: Vec<Item>,
}

impl Item {
    fn named(&self) -> &str {
        if self.text.is_empty() {
            &self.id
        } else {
            &self.text
        }
    }

    fn told(&self) -> String {
        let state = match (self.enabled, self.checked) {
            (Some(false), _) => " (disabled)",
            (_, true) => " (on)",
            _ => "",
        };
        let below = match self.items.as_slice() {
            [] => String::new(),
            items => format!(" > ({})", told(items).join(", ")),
        };
        format!("{}{state}{below}", self.named())
    }

    /// Qt marks a letter of a text for the keyboard, and some texts are HTML.
    pub(super) fn make_plain(&mut self) {
        self.text = plain(&self.text);
        self.items.iter_mut().for_each(Self::make_plain);
    }

    /// The items that can be pressed: those with others below only open them.
    fn pressable(&self) -> Vec<&Self> {
        match self.items.as_slice() {
            [] => vec![self],
            items => items.iter().flat_map(Self::pressable).collect(),
        }
    }

    /// The item with this text in here, or this itself.
    fn called(&self, name: &str) -> Option<&Self> {
        let is_it = self.text.eq_ignore_ascii_case(name);
        (is_it.then_some(self)).or_else(|| self.items.iter().find_map(|item| item.called(name)))
    }

    /// The plugin a button of Studio's window is of: its file, or its number
    /// and toolbar. Studio's own buttons have none.
    fn plugin(&self) -> Option<String> {
        if let Some(own) = self.id.strip_prefix("user_") {
            let ends = [".lua_", ".luau_", ".rbxm_", ".rbxmx_"];
            let end = ends
                .iter()
                .filter_map(|end| Some(own.find(end)? + end.len() - 1));
            return Some(own[..end.min().unwrap_or(own.len())].to_owned());
        }
        let mut parts = self.id.strip_prefix("cloud_")?.splitn(3, '_');
        let number = parts.next()?.to_owned();
        Some(match (parts.next(), parts.next()) {
            (Some(toolbar), Some(_)) => format!("{toolbar} ({number})"),
            _ => number,
        })
    }
}

pub(super) fn plain(text: &str) -> String {
    let mut told = String::new();
    let mut in_tag = false;
    let html = text.starts_with('<');
    let mut letters = text.chars().peekable();
    while let Some(letter) = letters.next() {
        match letter {
            '<' if html => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                told.push(' ');
            }
            _ if in_tag => {}
            '&' if !html => match letters.peek() {
                Some(next) if next.is_alphanumeric() => {}
                _ => {
                    letters.next_if_eq(&'&');
                    told.push('&');
                }
            },
            _ => told.push(letter),
        }
    }
    let told = told.split_whitespace().collect::<Vec<_>>().join(" ");
    if !html {
        return told;
    }
    let marks = [
        ("&quot;", "\""),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&nbsp;", " "),
    ];
    let told = marks
        .iter()
        .fold(told, |told, (mark, letter)| told.replace(mark, letter));
    told.replace("&amp;", "&")
}

fn told(items: &[Item]) -> Vec<String> {
    let shown = items.iter().filter(|item| !item.named().is_empty());
    shown.map(Item::told).collect()
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Question {
    /// Of its window.
    id: String,
    /// Whether it is a file dialog.
    file: bool,
    name: String,
    title: String,
    text: String,
    texts: Vec<String>,
    answers: Vec<Item>,
    /// Whether an engine draws the window.
    #[serde(skip)]
    is_drawn: bool,
}

impl Question {
    /// Whether an engine draws the window and nobody has read it from here.
    fn is_unread(&self) -> bool {
        let has_none = |items: &[Item]| items.iter().all(|item| item.id == CANCEL);
        !self.file && !self.name.is_empty() && self.texts.is_empty() && has_none(&self.answers)
    }

    fn read_drawn(&mut self, studio: Studio) {
        let Ok(shows) = studio.read_widget(&self.id) else {
            return;
        };
        let (texts, answers) = shows.asked();
        let answers = answers.into_iter().map(|(text, name)| Item {
            id: format!("{DRAWN}{}:{name}", self.id),
            text,
            ..Item::default()
        });
        self.answers = answers.collect();
        self.texts = texts;
    }

    /// Whether it has more to fill in than answers.
    fn is_form(&self) -> bool {
        !self.file && self.answers.iter().any(|answer| answer.text.is_empty())
    }

    /// Studio still waits for the answer when one of these is only hidden.
    fn is_closed_by_answer_alone(&self) -> bool {
        self.name.contains("DataModel:Standalone")
    }

    /// Whether somebody has to answer it before Studio goes on.
    fn waits(&self) -> bool {
        self.file
            || self.is_unread()
            || (self.answers.iter())
                .any(|answer| answer.enabled != Some(false) && answer.text != "Cancel")
    }

    fn told(&self) -> String {
        if self.file {
            return format!("{}. Give it with --file PATH", self.title);
        }
        let is_drawn = self.is_drawn || self.is_unread();
        let title = match self.title.is_empty() && is_drawn {
            true => title_of(&self.name),
            false => plain(&self.title),
        };
        let mut parts = vec![title, plain(&self.text)];
        parts.extend(self.texts.iter().map(|text| plain(text)));
        parts.retain(|part| !part.is_empty());
        parts.dedup();
        let mut told = parts.join(": ");
        if let Some((end, _)) = told.char_indices().nth(MOST_ASKED) {
            told.truncate(end);
            told.push_str("...");
        }
        told
    }
}

/// What the window or the engine shows of its plugins.
#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Shown {
    buttons: Vec<Item>,
    menu: Vec<Item>,
    question: Option<Question>,
}

impl Shown {
    /// With a way to close what is open, which a question in a `window` always
    /// has.
    fn made_plain(mut self, window: bool) -> Self {
        let items = self.buttons.iter_mut().chain(&mut self.menu);
        items.for_each(Item::make_plain);
        let cancel = || Item {
            id: CANCEL.to_owned(),
            text: "Cancel".to_owned(),
            ..Item::default()
        };
        if !self.menu.is_empty() && self.menu.iter().all(|item| item.text != "Cancel") {
            self.menu.push(cancel());
        }
        if let Some(question) = &mut self.question {
            question.answers.iter_mut().for_each(Item::make_plain);
            if question.file {
                question.answers = vec![cancel()];
            } else if window
                && !question.is_closed_by_answer_alone()
                && question.answers.iter().all(|item| item.text != "Cancel")
            {
                question.answers.push(cancel());
            }
        }
        self
    }
}

/// Where the buttons of the plugins are.
enum Host {
    Window(u32),
    /// And whether a plugin asked for a file that nobody had given: without a
    /// window it hears so at once.
    Engine(Session, AtomicBool),
}

impl Host {
    fn of(bridge: &BridgeServer, target: BridgeTarget, player: Option<&str>) -> Result<Self> {
        let pid = bridge.studio_pid_for_selector(target, player)?;
        Ok(match headless::of(pid) {
            Some(session) => Self::Engine(session, AtomicBool::new(false)),
            None => Self::Window(pid),
        })
    }

    /// Has Studio's window do this request about its plugins.
    fn window(&self, request: &str) -> Result<String> {
        match self {
            Self::Window(pid) => serializer::studio_plugins(*pid, request),
            Self::Engine(..) => Ok(String::new()),
        }
    }

    fn studio(&self) -> Option<Studio> {
        match self {
            Self::Window(pid) => Some(Studio { pid: *pid }),
            Self::Engine(..) => None,
        }
    }

    /// Presses what has this ID in the window or its question.
    fn press(&self, id: &str) -> Result<()> {
        let drawn = id.strip_prefix(DRAWN).and_then(|id| id.split_once(':'));
        if let (Some((window, name)), Some(studio)) = (drawn, self.studio()) {
            return studio.press(window, name);
        }
        self.window(&format!("press\n{id}")).map(drop)
    }

    /// Has the engine do this request.
    fn engine(&self, method: &str, parameters: Value) -> Result<Value> {
        let Self::Engine(session, in_vain) = self else {
            return Ok(Value::Null);
        };
        let answer = session.plugins(method, parameters)?;
        let mut said = answer["output"].as_array().into_iter().flatten();
        if said.any(|line| {
            (line["text"].as_str()).is_some_and(|text| text.contains("asked for a file"))
        }) {
            in_vain.store(true, Ordering::Relaxed);
        }
        Ok(answer)
    }

    fn shown(&self) -> Result<Shown> {
        match self {
            Self::Window(..) => self.window_shown("list", true),
            Self::Engine(..) => {
                let shown = self.engine("plugins", json!({}))?;
                Ok(serde_json::from_value::<Shown>(shown)?.made_plain(false))
            }
        }
    }

    /// What the window shows, with the texts of a question that an engine draws
    /// where it is to be `read` too.
    fn window_shown(&self, request: &str, read: bool) -> Result<Shown> {
        let mut shown: Shown = serde_json::from_str(&self.window(request)?)?;
        if let (Some(studio), Some(question)) = (self.studio(), &mut shown.question) {
            question.is_drawn = question.is_unread();
            if question.is_drawn && read {
                question.read_drawn(studio);
            }
        }
        Ok(shown.made_plain(true))
    }

    /// What it shows at first: an engine that has just opened its place loads the
    /// plugins still, and Renium's own have buttons.
    fn first_shown(&self) -> Result<Shown> {
        let until = Instant::now() + SETTLE_LIMIT;
        loop {
            let shown = self.shown()?;
            if !shown.buttons.is_empty() || Instant::now() >= until {
                return Ok(shown);
            }
            thread::sleep(POLL);
        }
    }

    /// Does `act` and gives `files` to the file dialog that comes of it. In a
    /// window it is Qt's own dialog, which takes them from here.
    fn with_files<T>(&self, files: &[String], act: impl FnOnce() -> Result<T>) -> Result<T> {
        if matches!(self, Self::Engine(..)) {
            if files.is_empty() {
                return act();
            }
            self.engine("run", json!({ "code": "return", "files": files }))?;
            let done = act();
            self.engine("run", json!({ "code": "return" }))?;
            return done;
        }
        self.window("files\nown")?;
        let until = Mutex::new(None);
        let done = thread::scope(|scope| {
            let filling = (!files.is_empty()).then(|| scope.spawn(|| self.fill(files, &until)));
            let done = act();
            let wait = if done.is_ok() {
                FILE_LIMIT
            } else {
                Duration::ZERO
            };
            *until.lock_recover() = Some(Instant::now() + wait);
            let filled = filling.map(|filling| filling.join().expect("the file dialog's thread"));
            let done = done?;
            filled.transpose().map(|_| done)
        });
        self.window("files\nsystem")?;
        done
    }

    fn fill(&self, files: &[String], until: &Mutex<Option<Instant>>) -> Result<()> {
        loop {
            let question = self.shown()?.question;
            if question.as_ref().is_some_and(|question| question.file) {
                let names = match files {
                    [file] => file.clone(),
                    files => format!("\"{}\"", files.join("\" \"")),
                };
                return self.window(&format!("fill\n{names}")).map(drop);
            }
            if until
                .lock_recover()
                .is_some_and(|until| Instant::now() >= until)
            {
                let instead =
                    question.map(|question| format!(". Studio asks: {}", question.told()));
                bail!("Nothing asked for a file{}", instead.unwrap_or_default());
            }
            thread::sleep(POLL);
        }
    }
}

/// Closes the box with which Studio's window has just told something, by the
/// one answer it takes.
pub(crate) fn close_notice(pid: u32) -> Result<()> {
    let host = Host::Window(pid);
    let until = Instant::now() + SETTLE_LIMIT;
    loop {
        if let Some(mut question) = host.shown()?.question {
            question.answers.retain(|answer| answer.id != CANCEL);
            if let [answer] = question.answers.as_slice() {
                return host.press(&answer.id);
            }
        }
        ensure!(Instant::now() < until, "it was not found");
        thread::sleep(POLL);
    }
}

/// What a Studio with a window asks in it and waits for, with its answers.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OpenQuestion {
    pub(crate) text: String,
    pub(crate) answers: Vec<String>,
    /// Whether an engine draws the window.
    pub(crate) is_drawn: bool,
}

/// The question in the window of Studio `pid`, also of one that has opened no
/// place yet. A window that only tells how far something is has nothing to
/// press, or nothing but Cancel.
pub(crate) fn open_question(pid: u32) -> Result<Option<OpenQuestion>> {
    question_of(pid, true)
}

/// Such a question, unless an engine draws it.
pub(crate) fn question_of_qt(pid: u32) -> Result<Option<OpenQuestion>> {
    Ok(question_of(pid, false)?.filter(|question| !question.is_drawn))
}

fn question_of(pid: u32, read: bool) -> Result<Option<OpenQuestion>> {
    let question = asked_by(&Host::Window(pid), read)?;
    let question = question.filter(Question::waits);
    Ok(question.map(|question| OpenQuestion {
        text: match question.file {
            true => format!("{} (a file dialog)", question.title),
            false => question.told(),
        },
        answers: told(&question.answers),
        is_drawn: question.is_drawn,
    }))
}

/// What the window asks, without a list of all buttons.
fn asked_by(host: &Host, read: bool) -> Result<Option<Question>> {
    Ok(host.window_shown("question", read)?.question)
}

/// Whether an `rbx sp` with these parameters lists what is open or gives an
/// answer, and does nothing in a panel.
pub(crate) fn is_an_answer(parameters: &Value) -> bool {
    serde_json::from_value::<Asked>(parameters.clone()).is_ok_and(|asked| {
        let of_a_panel = asked.look || asked.close || !asked.actions.is_empty();
        !of_a_panel && asked.files.is_empty() && asked.player.is_none()
    })
}

/// Serves `rbx sp` while another command keeps Studio, which may stand still
/// until its window has the answer called `name`. Nothing where it asks none.
pub(crate) fn answer_beside(pid: u32, name: Option<&str>) -> Result<Option<Value>> {
    let Some(question) = open_question(pid)? else {
        return Ok(None);
    };
    let Some(name) = name else {
        return Ok(Some(json!({
            "ok": true,
            "question": question.text,
            "answers": question.answers,
            "note": "Another command runs in Studio, so its buttons and panels are not listed",
        })));
    };
    answer_question(pid, name)?;
    Ok(Some(json!({ "ok": true, "pressed": name })))
}

/// Gives the open question the answer called `name`, and says whether that
/// closed it without an answer.
pub(crate) fn answer_question(pid: u32, name: &str) -> Result<bool> {
    let host = Host::Window(pid);
    let question = asked_by(&host, true)?;
    let question = question.context("Studio's window asks nothing now")?;
    let answers = told(&question.answers).join(", ");
    let shown = Shown {
        question: Some(question.clone()),
        ..Shown::default()
    };
    let answer = find(&shown, name)?
        .filter(|answer| answer.enabled != Some(false))
        .with_context(|| format!("Studio takes no answer \"{name}\" now, only: {answers}"))?;
    host.press(&answer.id)?;
    let until = Instant::now() + SETTLE_LIMIT;
    while Instant::now() < until && asked_by(&host, true)?.as_ref() == Some(&question) {
        thread::sleep(POLL);
    }
    Ok(answer.id == CANCEL || answer.text == "Cancel")
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Asked {
    name: Option<String>,
    look: bool,
    close: bool,
    actions: Vec<Value>,
    files: Vec<PathBuf>,
    player: Option<String>,
    all: bool,
    shot: Option<Shot>,
}

/// The picture that is asked for, and the file to keep it in.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Shot {
    file: Option<PathBuf>,
}

/// The plugins of one side of Studio: of the edited place or a play client.
struct Side<'a> {
    bridge: &'a BridgeServer,
    target: BridgeTarget,
    player: Option<&'a str>,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Panel {
    name: String,
    open: bool,
    shows: Vec<String>,
}

#[derive(Clone, PartialEq)]
struct State {
    /// Nothing where the buttons cannot be read.
    shown: Option<Shown>,
    panels: Vec<Panel>,
}

impl State {
    fn open(&self, name: &str) -> Option<&Panel> {
        let mut panels = self.panels.iter();
        panels.find(|panel| panel.open && panel.name == name)
    }
}

/// The lines of a panel that say something else than before, and what is gone.
fn changed_lines(before: &[String], after: &[String]) -> Vec<String> {
    let name = |line: &str| {
        let ends = [" [", " \""].iter().filter_map(|end| line.find(end));
        line[..ends.min().unwrap_or(line.len())].to_owned()
    };
    let there: Vec<_> = after.iter().map(|line| name(line)).collect();
    let new = after.iter().filter(|line| !before.contains(line)).cloned();
    let gone = before.iter().map(|line| name(line));
    let gone = gone.filter(|name| !there.contains(name));
    new.chain(gone.map(|name| format!("{name} is gone")))
        .collect()
}

impl Side<'_> {
    fn call(&self, method: &str, parameters: Value, limit: Duration) -> Result<Value> {
        let result = self.bridge.call_for_selector_with_timeout(
            method,
            parameters,
            self.target,
            self.player,
            Some(limit),
        )?;
        output::ensure_plugin_api_ok(&result)?;
        Ok(result)
    }

    fn panels(&self) -> Result<Vec<Panel>> {
        let mut told = self.call("pluginPanels", json!({}), PANEL_LIMIT)?;
        Ok(serde_json::from_value(told["panels"].take())?)
    }

    /// What `panel` shows, which it opens.
    fn look(&self, panel: &str, all: bool) -> Result<Value> {
        let look = json!({ "panel": panel, "all": all });
        self.call("pluginPanel", look, PANEL_LIMIT)
    }

    fn act(&self, panel: &str, actions: &[Value]) -> Result<Value> {
        let width = || {
            let shown = self.look(panel, false)?;
            shown["width"].as_f64().context("The panel has no width")
        };
        let commands = panel_commands(actions, width)?;
        let waits = commands.iter().filter_map(|command| command["ms"].as_u64());
        let limit = PANEL_LIMIT + Duration::from_millis(waits.sum());
        let act = json!({ "panel": panel, "actions": commands });
        if self.target == BridgeTarget::Edit {
            keeps_out_of_undo(self.bridge);
        }
        self.call("pluginPanel", act, limit)
    }

    fn state(&self, host: &Host) -> Result<State> {
        Ok(State {
            shown: host.shown().ok(),
            panels: self.panels()?,
        })
    }

    /// The state once nothing has changed for a moment.
    fn settled(&self, host: &Host) -> Result<State> {
        let started = Instant::now();
        let mut last = self.state(host)?;
        let mut since = Instant::now();
        while since.elapsed() < QUIET && started.elapsed() < SETTLE_LIMIT {
            thread::sleep(POLL);
            let now = self.state(host)?;
            if now != last {
                last = now;
                since = Instant::now();
            }
        }
        Ok(last)
    }
}

/// What `name` stands for, in the order in which a person sees it: an answer to
/// the question on top, an item of the menu, a button of a plugin, and last one
/// of Studio's own.
fn find<'a>(shown: &'a Shown, name: &str) -> Result<Option<&'a Item>> {
    let answers = shown.question.iter().flat_map(|asked| &asked.answers);
    let menu = shown.menu.iter().flat_map(Item::pressable);
    let (plugins, own): (Vec<_>, Vec<_>) =
        (shown.buttons.iter()).partition(|button| button.plugin().is_some());
    for items in [answers.collect(), menu.collect(), plugins, own] {
        let alike = |same: &dyn Fn(&str) -> bool| {
            let mut found: Vec<&Item> = items.clone();
            found.retain(|item| same(&item.id) || same(&item.text));
            if found.iter().any(|item| item.enabled != Some(false)) {
                found.retain(|item| item.enabled != Some(false));
            }
            found
        };
        let mut found = alike(&|text| text == name);
        if found.is_empty() {
            found = alike(&|text| text.eq_ignore_ascii_case(name));
        }
        match found.as_slice() {
            [] => {}
            [item] => return Ok(Some(item)),
            [first, rest @ ..] if rest.iter().all(|item| item.id == first.id) => {
                return Ok(Some(first));
            }
            found => {
                let ids = found.iter().map(|item| item.id.as_str());
                bail!(
                    "{} are called \"{name}\"; press one by its ID: {}",
                    found.len(),
                    ids.collect::<Vec<_>>().join(", ")
                );
            }
        }
    }
    Ok(None)
}

pub(crate) fn plugins_result(parameters: &Value, bridge: &BridgeServer) -> Result<Value> {
    let asked: Asked = serde_json::from_value(parameters.clone())?;
    let player = asked.player.as_deref();
    if let Some(player) = player {
        wait_for_player_bridge(bridge, player, 8.0)?;
    }
    let side = Side {
        bridge,
        target: match player {
            Some(_) => BridgeTarget::Client,
            None => BridgeTarget::Edit,
        },
        player,
    };
    if let Some(name) = asked.name.as_ref().filter(|_| asked.look || asked.close) {
        let done = if asked.look {
            side.look(name, asked.all)
        } else {
            let close = json!({ "panel": name, "close": true });
            side.call("pluginPanel", close, PANEL_LIMIT)
        };
        return done.or_else(|problem| {
            let host = Host::of(bridge, side.target, player)?;
            let own =
                Own::of(&host, &asked).map(|own| own.look_or_close(name, asked.close, asked.all));
            own.transpose()?.flatten().ok_or(problem)
        });
    }
    let host = Host::of(bridge, side.target, player)?;
    let (shown, problem) = match host.first_shown() {
        Ok(shown) => (Some(shown), None),
        Err(problem) => (None, Some(problem)),
    };
    let mut before = State {
        shown,
        panels: side.panels()?,
    };
    let files: Vec<_> = asked.files.iter().map(|file| file_name(file)).collect();
    let name = match (&asked.name, files.is_empty()) {
        (Some(name), _) => name,
        (None, true) => {
            let mut listed = listing(&before, problem, asked.all);
            if let Some(own) = Own::of(&host, &asked) {
                own.list(&before, asked.all, &mut listed)?;
            }
            return Ok(listed);
        }
        (None, false) => {
            ensure!(
                matches!(host, Host::Window(..)),
                "Nothing asks for a file. Name the button that does: `rbx sp BUTTON --file PATH`"
            );
            host.with_files(&files, || Ok(()))?;
            let done = json!({ "ok": true, "gave": asked.files });
            return told_after(&side, &host, (&before, &side.settled(&host)?), done);
        }
    };
    if asked.actions.is_empty() {
        if let Some(item) = before
            .shown
            .as_ref()
            .map(|shown| find(shown, name))
            .transpose()?
            .flatten()
        {
            return press(&side, &host, &before, item, &files);
        }
        ensure!(
            name != VIEW,
            "Say what to do in the 3D view: `rbx sp view click Workspace.Part`"
        );
        let Err(unknown) = ensure_known(&before, problem, name) else {
            return side.look(name, asked.all);
        };
        let own = Own::of(&host, &asked)
            .map(|own| own.open(&side, &host, &before, name, (asked.all, &files)));
        return own.transpose()?.flatten().ok_or(unknown);
    }
    let of_plugins = |panel: &Panel| panel.name.eq_ignore_ascii_case(name);
    if name != VIEW
        && !before.panels.iter().any(of_plugins)
        && let Some(own) = Own::of(&host, &asked)
        && let Some(window) = own.window(name)?
    {
        let shows = own.studio.read(&window)?;
        return own.act(
            &side,
            &host,
            &before,
            (&window, shows),
            (&asked.actions, &files),
        );
    }
    if name != VIEW && before.open(name).is_none() {
        side.look(name, false)?;
        before.panels = side.panels()?;
    }
    let act = || -> Result<_> { Ok((side.act(name, &asked.actions)?, side.settled(&host)?)) };
    let (done, after) = if problem.is_some() && files.is_empty() {
        act()?
    } else {
        host.with_files(&files, act)?
    };
    let after = if files.is_empty() {
        after
    } else {
        side.settled(&host)?
    };
    told_after(&side, &host, (&before, &after), done)
}

/// Studio's own windows and commands, as `name` can also mean one of these.
struct Own<'a> {
    studio: Studio,
    shot: Option<&'a Shot>,
}

impl<'a> Own<'a> {
    fn of(host: &'a Host, asked: &'a Asked) -> Option<Self> {
        host.studio().map(|studio| Self {
            studio,
            shot: asked.shot.as_ref(),
        })
    }

    /// Takes the picture that is asked for, but none of the whole Studio: there it
    /// is one of the 3D view.
    fn picture(&self, window: &Window, done: &mut Value) -> Result<()> {
        if let Some(shot) = self.shot.filter(|_| !window.is_main()) {
            let file = match &shot.file {
                Some(file) => file.clone(),
                None => crate::system::captures::new_file("shot", "png")?,
            };
            let blank = (self.studio.picture(window, &file))
                .context("The rest is done; only the picture failed")?;
            done["shot"] = json!(file);
            if !blank.is_empty() {
                done["note"] = json!(format!(
                    "Blank in the picture, for Studio does not draw it now: {}",
                    blank.join(", ")
                ));
            }
        }
        Ok(())
    }

    /// Those that are no panel of a plugin.
    fn windows(&self, state: &State) -> Result<Vec<Window>> {
        let mut windows = self.studio.windows()?;
        let plugins = |window: &Window| {
            state
                .panels
                .iter()
                .any(|panel| window.is_called(&panel.name))
        };
        windows.retain(|window| !plugins(window));
        Ok(windows)
    }

    /// The same, and which of Studio's commands are on, with no menu open.
    fn without_menus(&self, state: &State) -> Result<(Vec<Window>, Vec<Item>)> {
        let mut windows = self.windows(state)?;
        if windows.iter().any(Window::is_menu) {
            self.studio.close_menus(windows)?;
            windows = self.windows(state)?;
        }
        Ok((windows, self.studio.commands()?))
    }

    fn list(&self, state: &State, all: bool, listed: &mut Value) -> Result<()> {
        if !all {
            listed["note"] = match listed["note"].take() {
                Value::Null => json!("--all lists Studio's own windows and commands too"),
                note => note,
            };
            return Ok(());
        }
        let windows = self.windows(state)?.into_iter();
        let windows = windows.filter(|window| !window.called().is_empty());
        let windows = windows.map(|window| {
            let behind = if window.shown { "" } else { " (behind)" };
            format!("{}{behind}", window.called())
        });
        listed["windows"] = json!(windows.collect::<Vec<_>>());
        listed["commands"] = json!(told(&self.studio.commands()?));
        Ok(())
    }

    /// The window called `name`, in front of the others there and opened by its
    /// command where it is closed.
    fn window(&self, name: &str) -> Result<Option<Window>> {
        let find = || -> Result<_> {
            let windows = self.studio.windows()?;
            let main = windows.iter().find(|window| window.is_main()).cloned();
            let mut called = windows.into_iter().filter(|window| window.is_called(name));
            let first = called.next();
            Ok((called.find(|window| window.shown).or(first), main))
        };
        let (found, main) = find()?;
        if found.as_ref().is_some_and(|window| window.shown) {
            return Ok(found);
        }
        let _lent = self.studio.lent();
        match (found, main) {
            (Some(window), Some(main)) => self.studio.click(&main, &window.called())?,
            _ => match command_called(name, self.studio.commands()?)? {
                Some(command) if !command.checked => self.studio.trigger(&command)?,
                _ => return Ok(None),
            },
        }
        let until = Instant::now() + SETTLE_LIMIT;
        loop {
            let (found, _) = find()?;
            if found.as_ref().is_some_and(|window| window.shown) {
                return Ok(found);
            }
            ensure!(Instant::now() < until, "Studio did not open \"{name}\"");
            thread::sleep(POLL);
        }
    }

    fn look_or_close(&self, name: &str, close: bool, all: bool) -> Result<Option<Value>> {
        if !close {
            let Some(window) = self.window(name)? else {
                return Ok(None);
            };
            let shows = self.studio.settled(&window)?;
            let mut done = self.studio.told(&window, &shows, all);
            self.picture(&window, &mut done)?;
            return Ok(Some(done));
        }
        let mut windows = self.studio.windows()?.into_iter();
        let Some(window) = windows.find(|window| window.is_called(name)) else {
            return Ok(None);
        };
        self.close(&window).map(Some)
    }

    fn close(&self, window: &Window) -> Result<Value> {
        self.studio.close(window)?;
        Ok(json!({ "ok": true, "panel": window.called(), "closed": true }))
    }

    /// Shows an open window of Studio's own, runs its command, or presses what
    /// has this name in a menu, a dialog or the main window.
    fn open(
        &self,
        side: &Side,
        host: &Host,
        before: &State,
        name: &str,
        (all, files): (bool, &[String]),
    ) -> Result<Option<Value>> {
        let windows = self.windows(before)?;
        if windows.iter().any(|window| window.is_called(name)) {
            return self.look_or_close(name, false, all);
        }
        let command = match command_called(name, self.studio.commands()?)? {
            Some(command) => command,
            None => {
                let (front, others): (Vec<_>, Vec<_>) =
                    windows.iter().partition(|window| window.is_in_front());
                let main = (others.into_iter()).filter(|window| window.is_main());
                for window in front.iter().copied().chain(main) {
                    let shows = self.studio.read(window)?;
                    if shows.takes(name)? {
                        let click = [json!({ "action": "click", "path": name })];
                        let done =
                            self.act(side, host, before, (window, shows), (&click, files))?;
                        return Ok(Some(done));
                    }
                }
                if let Some(window) = front.last().filter(|_| name.eq_ignore_ascii_case(CANCEL)) {
                    return self.close(window).map(Some);
                }
                let menus = self.studio.menus()?;
                match menus.iter().find_map(|menu| menu.called(name)) {
                    None => return Ok(None),
                    Some(item) if item.items.is_empty() => item.clone(),
                    Some(menu) => {
                        return Ok(Some(json!({ "ok": true, "menu": told(&menu.items) })));
                    }
                }
            }
        };
        ensure!(
            command.enabled != Some(false),
            "\"{}\" is disabled right now",
            command.named()
        );
        let done = json!({ "ok": true, "pressed": command.named() });
        let (windows, commands) = self.without_menus(before)?;
        // A panel opens late while Studio starts, and its command would close it.
        if windows.iter().any(|window| window.is_called(name)) {
            return self.look_or_close(name, false, all);
        }
        let _lent = self.studio.lent();
        let after = host.with_files(files, || {
            self.studio.trigger(&command)?;
            side.settled(host)
        })?;
        let done = told_after(side, host, (before, &after), done)?;
        self.told_after(&after, (&windows, &commands), None, done)
            .map(Some)
    }

    fn act(
        &self,
        side: &Side,
        host: &Host,
        before: &State,
        (window, shows): (&Window, Shows),
        (actions, files): (&[Value], &[String]),
    ) -> Result<Value> {
        let mut menus = self.windows(before)?;
        let (windows, commands) = if window.is_menu() {
            (std::mem::take(&mut menus), self.studio.commands()?)
        } else {
            self.without_menus(before)?
        };
        menus.retain(|menu| menu.is_menu() && !windows.iter().any(|other| other.is_same(menu)));
        let was = shows.lines(true).0;
        let _lent = self.studio.lent();
        let after = host.with_files(files, || {
            self.studio.act(window, shows, actions)?;
            side.settled(host)
        })?;
        let mut done = json!({ "ok": true, "panel": window.called() });
        let stays = |other: &Window| other.is_same(window);
        if self.windows(&after)?.iter().any(stays)
            && let Ok(shows) = self.studio.settled(window)
        {
            let changed = changed_lines(&was, &shows.lines(true).0);
            if changed.len() > MOST_CHANGED {
                done = self.studio.told(window, &shows, false);
            } else {
                done["changed"] = json!(changed);
            }
        }
        let done = told_after(side, host, (before, &after), done)?;
        let mut done = self.told_after(&after, (&windows, &commands), Some(window), done)?;
        // A press on what has opened a menu only closes it.
        if done["opened"].is_null() {
            for menu in menus {
                add(&mut done, "nowClosed", json!(menu.called()));
            }
        }
        Ok(done)
    }

    /// Adds which windows opened and closed, and what is switched on or off.
    fn told_after(
        &self,
        after: &State,
        (windows, commands): (&[Window], &[Item]),
        window: Option<&Window>,
        mut done: Value,
    ) -> Result<Value> {
        let now = self.windows(after)?;
        let asked = after.shown.iter().find_map(|shown| shown.question.as_ref());
        let is_new = |window: &&Window| window.shown && !windows.contains(window);
        // What came to the front is what the picture is of.
        let front = now.iter().find(is_new).or(window);
        for window in now.iter().filter(is_new) {
            if let Some(question) = asked.filter(|question| window.is(&question.id)) {
                if !question.is_form() {
                    continue;
                }
                (done["question"], done["answers"]) = (Value::Null, Value::Null);
            }
            // Some are there for a moment only.
            if let Ok(shows) = self.studio.settled(window) {
                add(&mut done, "opened", self.studio.told(window, &shows, false));
            }
        }
        // Whoever works in a dialog knows of it.
        if (asked.zip(window)).is_some_and(|(question, window)| window.is(&question.id)) {
            (done["question"], done["answers"]) = (Value::Null, Value::Null);
        }
        let stays = |window: &&Window| now.iter().any(|other| other.is_same(window));
        for window in windows.iter().filter(|window| !stays(window)) {
            add(&mut done, "nowClosed", json!(window.called()));
        }
        for command in self.studio.commands()? {
            let mut was = commands.iter().filter(|was| was.id == command.id);
            if was.any(|was| was.checked != command.checked) {
                let state = if command.checked { "on" } else { "off" };
                add(
                    &mut done,
                    "now",
                    json!(format!("{} ({state})", command.named())),
                );
            }
        }
        if ["opened", "nowClosed", "now"]
            .iter()
            .any(|key| done[key].is_array())
        {
            done["note"].take();
        }
        if let Some(window) = front {
            self.picture(window, &mut done)?;
        }
        Ok(done)
    }
}

fn command_called(name: &str, commands: Vec<Item>) -> Result<Option<Item>> {
    let shown = Shown {
        buttons: commands,
        ..Shown::default()
    };
    find(&shown, name).map(|item| item.cloned())
}

fn add(done: &mut Value, key: &str, what: Value) {
    match &mut done[key] {
        Value::Array(all) => all.push(what),
        none => *none = json!([what]),
    }
}

fn press(side: &Side, host: &Host, before: &State, item: &Item, files: &[String]) -> Result<Value> {
    ensure!(
        item.enabled != Some(false),
        "\"{}\" is disabled right now",
        item.named()
    );
    let after = match host {
        Host::Engine(..) if item.id == CANCEL => {
            let on = side.player.map_or("edit", |_| "client");
            host.engine("input", json!({ "events": [], "on": on }))?;
            side.settled(host)?
        }
        Host::Engine(..) => {
            let mut press = json!({ "id": item.id });
            if !files.is_empty() {
                press["files"] = json!(files);
            }
            host.engine("press", press)?;
            side.settled(host)?
        }
        Host::Window(..) => {
            let _lent = host.studio().map(Studio::lent);
            let after = host.with_files(files, || {
                host.press(&item.id)?;
                side.settled(host)
            })?;
            if files.is_empty() {
                after
            } else {
                side.settled(host)?
            }
        }
    };
    let done = json!({ "ok": true, "pressed": item.named() });
    told_after(side, host, (before, &after), done)
}

fn ensure_known(state: &State, problem: Option<anyhow::Error>, name: &str) -> Result<()> {
    let mut panels = state.panels.iter();
    if panels.any(|panel| panel.name.eq_ignore_ascii_case(name)) {
        return Ok(());
    }
    ensure!(
        !name.eq_ignore_ascii_case(CANCEL),
        "No menu and no dialog is open"
    );
    if let Some(problem) = problem {
        return Err(problem.context(format!(
            "No plugin has a panel \"{name}\", and the buttons cannot be read"
        )));
    }
    let question = state.shown.iter().find_map(|shown| shown.question.as_ref());
    if let Some(question) = question.filter(|question| question.answers.is_empty()) {
        bail!(
            "Studio asks: {}. {ONLY_A_PERSON}, and nothing else is called \"{name}\"",
            question.told()
        );
    }
    let shown = state.shown.iter().flat_map(|shown| {
        let answers = shown.question.iter().flat_map(|asked| &asked.answers);
        let buttons = shown
            .buttons
            .iter()
            .filter(|button| button.plugin().is_some());
        answers.chain(&shown.menu).chain(buttons)
    });
    let names = shown
        .map(|item| item.named().to_owned())
        .chain(state.panels.iter().map(|panel| panel.name.clone()));
    bail!(
        "No plugin shows a button, menu item or panel \"{name}\". There are: {}",
        names.take(MOST_NAMED).collect::<Vec<_>>().join(", ")
    );
}

/// `done` with what came of it: what the panels show now, the menu and question,
/// and the buttons that look different.
fn told_after(
    side: &Side,
    host: &Host,
    (before, after): (&State, &State),
    mut done: Value,
) -> Result<Value> {
    let (mut others, mut opened) = (Vec::new(), Vec::new());
    for panel in after.panels.iter().filter(|panel| panel.open) {
        let Some(was) = before.open(&panel.name) else {
            opened.push(side.look(&panel.name, false)?);
            continue;
        };
        let changed = changed_lines(&was.shows, &panel.shows);
        if done["panel"] == panel.name.as_str() {
            done["changed"] = json!(changed);
        } else if !changed.is_empty() {
            others.push(json!({ "panel": panel.name, "changed": changed }));
        }
    }
    let closed = before.panels.iter().filter(|panel| panel.open);
    let closed = closed.filter(|panel| after.open(&panel.name).is_none());
    let closed = closed.map(|panel| json!(panel.name)).collect();
    for (key, panels) in [
        ("others", others),
        ("opened", opened),
        ("nowClosed", closed),
    ] {
        if !panels.is_empty() {
            done[key] = json!(panels);
        }
    }
    let empty = Shown::default();
    let was = before.shown.as_ref().unwrap_or(&empty);
    let is = after.shown.as_ref().unwrap_or(&empty);
    let changed = is
        .buttons
        .iter()
        .filter(|button| button.plugin().is_some() && !was.buttons.contains(button));
    let changed: Vec<_> = changed.map(Item::told).collect();
    if !changed.is_empty() {
        done["now"] = json!(changed);
    }
    add_open(&mut done, is);
    if matches!(host, Host::Engine(_, in_vain) if in_vain.load(Ordering::Relaxed)) {
        done["note"] = json!("It asked for a file and got none: do it again with --file PATH");
    } else if !done["pressed"].is_null() && before == after {
        done["note"] = json!("It changed no panel, button, menu or question");
    }
    Ok(done)
}

fn add_open(result: &mut Value, shown: &Shown) {
    if !shown.menu.is_empty() {
        result["menu"] = json!(told(&shown.menu));
    }
    if let Some(question) = &shown.question {
        let mut answers = question.answers.clone();
        answers.retain(|answer| !answer.text.is_empty());
        result["question"] = json!(question.told());
        result["answers"] = json!(told(&answers));
    }
}

fn listing(state: &State, problem: Option<anyhow::Error>, all: bool) -> Value {
    let mut result = json!({ "ok": true, "buttons": {} });
    let shown = state.shown.clone().unwrap_or_default();
    for button in &shown.buttons {
        let plugin = match button.plugin() {
            Some(plugin) => plugin,
            None if all => "Studio".to_owned(),
            None => continue,
        };
        match &mut result["buttons"][plugin] {
            Value::Array(buttons) => buttons.push(json!(button.told())),
            none => *none = json!([button.told()]),
        }
    }
    let panels = state.panels.iter().map(|panel| {
        let open = if panel.open { " (open)" } else { "" };
        format!("{}{open}", panel.name)
    });
    result["panels"] = json!(panels.collect::<Vec<_>>());
    add_open(&mut result, &shown);
    if let Some(problem) = problem {
        result["note"] = json!(format!("The buttons cannot be read: {problem:#}"));
    }
    result
}

/// A file as the dialogs of Studio name it, which runs in Wine on Linux.
fn file_name(file: &Path) -> String {
    headless::engine_path(file).replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_button_that_is_disabled_is_not_pressed() {
        let bridge = crate::studio::bridge::routing_tests::fixture();
        let side = Side {
            bridge: &bridge,
            target: BridgeTarget::Edit,
            player: None,
        };
        let before = State {
            shown: None,
            panels: Vec::new(),
        };
        let item = json!({ "id": "user_Fruit.lua_Tools_open", "text": "Fruit", "enabled": false });
        let item: Item = serde_json::from_value(item).unwrap();
        let told = press(&side, &Host::Window(0), &before, &item, &[]).unwrap_err();
        assert_eq!(told.to_string(), "\"Fruit\" is disabled right now");
    }

    #[test]
    fn a_name_nothing_has_is_answered_with_those_there_are() {
        let told = |shown: Value, name: &str| {
            let panel = Panel {
                name: "Tags".into(),
                ..Panel::default()
            };
            let state = State {
                shown: Some(serde_json::from_value(shown).unwrap()),
                panels: vec![panel],
            };
            ensure_known(&state, None, name).map_err(|error| error.to_string())
        };
        let shown = json!({
            "buttons": [
                { "id": "user_Fruit.lua_Tools_open", "text": "Fruit" },
                { "id": "fileSaveAction", "text": "Save to File" },
            ],
            "menu": [{ "id": "menu:0", "text": "Sort" }],
        });
        assert_eq!(told(shown.clone(), "tags"), Ok(()));
        assert_eq!(
            told(shown.clone(), "Friut").unwrap_err(),
            "No plugin shows a button, menu item or panel \"Friut\". There are: Sort, Fruit, Tags"
        );
        assert_eq!(
            told(shown, CANCEL).unwrap_err(),
            "No menu and no dialog is open"
        );
        let asks = json!({ "question": { "title": "Sign in" } });
        assert_eq!(
            told(asks, "Friut").unwrap_err(),
            format!("Studio asks: Sign in. {ONLY_A_PERSON}, and nothing else is called \"Friut\"")
        );
    }

    #[test]
    fn a_name_of_several_is_the_plugins_and_that_of_what_can_be_pressed() {
        let shown = json!({
            "buttons": [
                { "id": "fileSaveAction", "text": "Save" },
                { "id": "user_Fruit.lua_Tools_s", "text": "Save" },
                { "id": "user_Fruit.lua_Tools_l", "text": "save" },
                { "id": "user_Fruit.lua_Tools_a", "text": "Cut && pack", "enabled": false },
                { "id": "user_Fruit.lua_Tools_b", "text": "Cut && pack", "enabled": true },
            ],
            "menu": [
                { "id": "menu:0", "text": "&Sort", "items": [{ "id": "menu:0:1", "text": "By &name" }] },
            ],
            "question": { "title": "Delete it?", "text": "<p>Delete it?</p>", "answers": [] },
        });
        let shown = serde_json::from_value::<Shown>(shown).unwrap();
        let shown = shown.made_plain(false);
        for (name, id) in [
            ("Save", "user_Fruit.lua_Tools_s"),
            ("Cut & pack", "user_Fruit.lua_Tools_b"),
            ("by name", "menu:0:1"),
        ] {
            let found = find(&shown, name).unwrap().map(|item| item.id.as_str());
            assert_eq!(found, Some(id), "{name}");
        }
        let asked = shown.question.unwrap().told();
        assert_eq!(asked, "Delete it?", "the title says it already");
    }

    #[test]
    fn a_name_is_what_a_person_sees_of_it_first() {
        let shown = json!({
            "buttons": [
                { "id": "user_Fruit.v2.lua_Tools_open", "text": "&Fruit" },
                { "id": "user_Fruit.v2.lua_Tools_off", "text": "Cut & pack", "enabled": false },
                { "id": "user_Fruit.v2.lua_Tools_a", "text": "Twin" },
                { "id": "user_Fruit.v2.lua_Tools_b", "text": "Twin" },
                { "id": "cloud_123_Tags_show", "text": "Tags", "checked": true },
                { "id": "fileSaveAction", "text": "Save to File" },
            ],
            "menu": [
                { "id": "menu:0", "text": "Sort", "items": [{ "id": "menu:0:1", "text": "Fruit" }] },
            ],
            "question": {
                "text": "<p>Delete it?</p><p>It is gone then.</p>",
                "answers": [{ "id": "answer:1", "text": "&Yes" }],
            },
        });
        let mut shown = serde_json::from_value::<Shown>(shown)
            .unwrap()
            .made_plain(false);
        let found = |shown: &Shown, name: &str| {
            let item = find(shown, name).unwrap()?;
            Some(item.id.clone())
        };
        for (name, id) in [
            ("yes", "answer:1"),
            ("Fruit", "menu:0:1"),
            ("Cut & pack", "user_Fruit.v2.lua_Tools_off"),
            ("cloud_123_Tags_show", "cloud_123_Tags_show"),
            ("save to file", "fileSaveAction"),
        ] {
            assert_eq!(found(&shown, name).as_deref(), Some(id), "{name}");
        }
        assert_eq!(found(&shown, "Sort"), None);
        let twins = find(&shown, "Twin").err().unwrap().to_string();
        assert!(twins.ends_with("lua_Tools_a, user_Fruit.v2.lua_Tools_b"));

        let waits = |answers: Value| {
            let shown = json!({ "question": { "text": "Uploading", "answers": answers } });
            let shown = serde_json::from_value::<Shown>(shown)
                .unwrap()
                .made_plain(true);
            let question = shown.question.unwrap();
            (question.waits(), told(&question.answers).join(", "))
        };
        let grant = json!([{ "id": "answer:0", "text": "&Grant" }]);
        assert_eq!(waits(grant), (true, "Grant, Cancel".to_owned()));
        let busy = json!([{ "id": "answer:0", "text": "&Grant", "enabled": false }]);
        assert_eq!(waits(busy), (false, "Grant (disabled), Cancel".to_owned()));
        let cancel = json!([{ "id": "answer:0", "text": "&Cancel", "enabled": true }]);
        assert_eq!(waits(cancel), (false, "Cancel".to_owned()));

        let drawn = |name: &str, title: &str| {
            let shown = json!({ "question": { "name": name, "title": title } });
            let shown = serde_json::from_value::<Shown>(shown).unwrap();
            let question = shown.made_plain(true).question.unwrap();
            assert!(question.waits() && question.is_unread());
            (question.told(), told(&question.answers))
        };
        let refused = "<p>No &quot;a&amp;b.rbxl&quot; &lt;&lt; chunk</p>";
        assert_eq!(plain(refused), "No \"a&b.rbxl\" << chunk");
        let save = "rplg_sabuiltin_Dialog.rbxm_Dialog_DataModel:Standalone,_ItemId:SavePlaceDialog";
        assert_eq!(drawn(save, ""), ("Save Place Dialog".to_owned(), vec![]));
        let publish = drawn("edit_builtin_PublishPlaceAs.rbxm_PublishPlaceAs", "Publish");
        assert_eq!(publish, ("Publish".to_owned(), vec!["Cancel".to_owned()]));

        let state = |shown: &Shown| {
            State {
            shown: Some(shown.clone()),
            panels: serde_json::from_value(
                json!([{ "name": "Tags", "open": true, "shows": [] }, { "name": "Fruit", "open": false }]),
            )
            .unwrap(),
        }
        };
        assert_eq!(
            words(&listing(&state(&shown), None, false)),
            "Buttons:\n  Fruit.v2.lua: Fruit, Cut & pack (disabled), Twin, Twin\n  Tags (123): Tags (on)\nPanels: Tags (open), Fruit\nMenu: Sort > (Fruit), Cancel\nStudio asks: Delete it? It is gone then.\nAnswers: Yes"
        );
        shown.menu.clear();
        let id = found(&shown, "Fruit");
        assert_eq!(id.as_deref(), Some("user_Fruit.v2.lua_Tools_open"));
        shown.question = serde_json::from_value(json!({ "file": true, "title": "Open" })).unwrap();
        shown = shown.made_plain(false);
        assert_eq!(found(&shown, "cancel").as_deref(), Some("cancel"));

        let lines = |lines: &[&str]| {
            lines
                .iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
        };
        let before = lines(&["Kind [box] \"Kiwi\"", "Said \"nothing\"", "Row [button]"]);
        let after = lines(&["Kind [box] \"Kiwi\"", "Said \"grew Kiwi\""]);
        assert_eq!(
            changed_lines(&before, &after),
            ["Said \"grew Kiwi\"", "Row is gone"]
        );
    }
}
