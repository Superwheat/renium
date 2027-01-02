//! A place open in Renium Studio, without a window or in one. The program that
//! runs Studio's engine answers here over a local port. In all else the engine
//! is a Studio as any other, with Renium's plugin in it.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
#[cfg(windows)]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail, ensure};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::automation::StudioReopenTarget;
use crate::automation::presence::WaitNote;
use crate::studio::sound::{self, AudioPacket};
use crate::system::LockRecover;
use crate::system::files::{OnDrop, place_file_path};

/// The program, and what it was called before Rodium had its name.
const PROGRAMS: [&str; 2] = if cfg!(windows) {
    ["rodium.exe", "renium-headless.exe"]
} else {
    ["rodium", "renium-headless"]
};

/// The engine's program, in small letters.
pub(crate) const ENGINE: &str = if cfg!(target_os = "macos") {
    "reniumengine"
} else {
    "renium-engine.exe"
};

/// Names the session to every process the program starts: Wine hands it on.
#[cfg(not(target_os = "macos"))]
pub(crate) const SESSION_VARIABLE: &str = "RENIUM_HEADLESS_SESSION";

/// What the number of a process is called that this Renium knows it by.
const PID: &str = if cfg!(target_os = "linux") {
    "unix_pid"
} else {
    "pid"
};

/// What names the daemon in the note of a session's place.
const DAEMON: &str = "daemon";
const CHANGES: &str = "changes";

/// The engine ends this long after the last request.
const IDLE_SECONDS: &str = "1800";
/// What takes longer could outlast that, counted from the last request noted.
const LONG_USE: Duration = Duration::from_secs(1700);
// Its first start on Linux fetches Roblox Studio.
const START_LIMIT: Duration = Duration::from_secs(1200);
const OPEN_LIMIT: Duration = Duration::from_secs(120);
// A processor draws the first picture of a big place in a minute or more.
const CAPTURE_LIMIT: Duration = Duration::from_secs(300);
// A game that runs gets up to 30 s for its last moment.
const CLOSE_LIMIT: Duration = Duration::from_secs(45);
const STATUS_LIMIT: Duration = Duration::from_secs(2);
const FAILURE_KEPT: Duration = Duration::from_secs(24 * 60 * 60);
const KILLED: &str = "something ended its program";

/// The file in which a running program says how to reach it.
#[derive(Clone, PartialEq)]
pub(crate) struct Session(pub(super) PathBuf);

/// The 3D view of a session's process `on`, drawn only when asked for.
#[derive(Clone)]
pub(crate) struct View {
    session: Session,
    on: String,
    /// The size of its pictures where it is not the view's own.
    pub(crate) size: Option<(i32, i32)>,
}

/// The width and height of a picture, and its pixels in RGBA.
type Picture = (u32, u32, Vec<u8>);

fn connect(port: u16, limit: Duration) -> std::io::Result<TcpStream> {
    crate::daemon::transport::connect_here(&(Ipv4Addr::LOCALHOST, port).into(), limit)
}

/// How many seconds the renderer stays after a picture that came `gap` after
/// the one before it. A new one takes 1 to 7 s, and one that stays holds
/// hundreds of MB: so it waits only for pictures that follow each other.
fn stays_after(gap: Option<Duration>) -> u64 {
    let gap = gap.map_or(0, |gap| gap.as_secs());
    if gap < 60 {
        (2 * gap).clamp(10, 60)
    } else {
        10
    }
}

fn read_picture(file: &Path) -> Result<Picture> {
    let (pixels, (width, height)) = crate::system::picture::rgba(&fs::read(file)?)?;
    Ok((width as u32, height as u32, pixels))
}

impl View {
    /// A new file beside the port file, which the engine reaches wherever it
    /// runs.
    fn new_file(&self) -> PathBuf {
        static TAKEN: AtomicU32 = AtomicU32::new(0);
        let own = (std::process::id(), TAKEN.fetch_add(1, Ordering::Relaxed));
        (self.session.0).with_extension(format!("{}-{}.png", own.0, own.1))
    }

    /// What the view shows, in `size` where that is known.
    pub(crate) fn picture(&self, size: Option<(i32, i32)>) -> Result<Picture> {
        let file = self.new_file();
        let _taken = OnDrop::new(|| {
            let _ = fs::remove_file(&file);
        });
        static LAST: Mutex<BTreeMap<PathBuf, Instant>> = Mutex::new(BTreeMap::new());
        let last = (LAST.lock_recover()).insert(self.session.0.clone(), Instant::now());
        let mut parameters = json!({
            "on": self.on,
            "path": engine_path(&file),
            "linger": stays_after(last.map(|last| last.elapsed())),
        });
        if let Some((width, height)) = size {
            parameters["width"] = json!(width);
            parameters["height"] = json!(height);
        }
        self.session.call("capture", parameters, CAPTURE_LIMIT)?;
        read_picture(&file)
    }

    /// Starts to record the view, `seconds` at most, and what it plays.
    pub(crate) fn film(&self, fps: f64, seconds: f64, sound: bool) -> Film {
        // Of a slower film the engine takes now this, now that frame of the
        // game, so it draws more of them and `Frames` takes each in its turn.
        const MOST: f64 = 60.0;
        let drawn = (4.0 * fps).min(MOST).max(fps);
        let file = self.new_file();
        let mut film = json!({
            "on": self.on,
            "path": engine_path(&file),
            // It is ended before that, however long the recording took to begin.
            "frames": ((seconds + 10.0) * drawn).ceil() as u32,
            "fps": drawn,
            "sound": sound,
        });
        if let Some((width, height)) = self.size {
            film["width"] = json!(width);
            film["height"] = json!(height);
        }
        Film {
            drawing: self.begin("capture", film, seconds),
            left: Frames {
                file,
                frame: 0,
                gone: 0,
                apart: if drawn > fps { 1.0 / fps } else { 0.0 },
                early: 0.5 / drawn,
                due: None,
            },
            read: VecDeque::new(),
            begun: None,
        }
    }

    /// Draws every frame, `seconds` at most, once what is on view is loaded.
    pub(crate) fn draw(&self, seconds: f64) -> Result<Drawing> {
        let drawn = |seconds: f64| json!({ "on": self.on, "seconds": seconds });
        self.session.call("draw", drawn(0.0), CAPTURE_LIMIT)?;
        Ok(self.begin("draw", drawn(seconds), seconds))
    }

    /// Loads what is on view, so that a picture is quick that is asked for
    /// within `seconds`.
    pub(crate) fn load(&self, seconds: f64) -> Result<()> {
        let stays = json!({ "on": self.on, "seconds": 0.0, "linger": seconds + 10.0 });
        self.session.call("draw", stays, CAPTURE_LIMIT).map(drop)
    }

    fn begin(&self, method: &'static str, parameters: Value, seconds: f64) -> Drawing {
        let (sender, ended) = mpsc::channel();
        let limit = CAPTURE_LIMIT + Duration::from_secs_f64(seconds);
        let session = self.session.clone();
        thread::spawn(move || sender.send(session.call(method, parameters, limit)));
        Drawing {
            view: self.clone(),
            ended,
            said: None,
        }
    }

    /// Plays what a person does with keys, mouse and gamepad.
    #[cfg(target_os = "macos")]
    pub(crate) fn play(&self, events: &[Value]) -> Result<()> {
        let waits = events.iter().filter_map(|event| event["wait"].as_f64());
        let limit = CAPTURE_LIMIT + Duration::from_secs_f64(waits.sum());
        let input = json!({ "on": self.on, "events": events });
        self.session.call("input", input, limit).map(drop)
    }

    /// Whether a graphics card draws, and not the processor in its stead.
    pub(crate) fn has_graphics_card(&self) -> Result<bool> {
        let adapter = self.session.call("adapter", json!({}), CAPTURE_LIMIT)?;
        Ok(adapter["graphics_card"] == true)
    }
}

/// The engine draws a view every frame until this is dropped.
pub(crate) struct Drawing {
    view: View,
    ended: mpsc::Receiver<Result<Value>>,
    said: Option<Value>,
}

impl Drawing {
    fn is_over(&mut self) -> Result<bool> {
        if let Ok(said) = self.ended.try_recv() {
            self.said = Some(said?);
        }
        Ok(self.said.is_some())
    }

    fn finish(&mut self, limit: Duration) -> Result<&Value> {
        let said = match self.said.take() {
            Some(said) => said,
            None => {
                let drawn = json!({ "on": self.view.on });
                let _ = (self.view.session).call("finish", drawn, STATUS_LIMIT);
                let said = self.ended.recv_timeout(limit).ok();
                said.context("Rodium ended in the middle of it")??
            }
        };
        Ok(self.said.insert(said))
    }
}

impl Drop for Drawing {
    fn drop(&mut self) {
        if !matches!(self.ended.try_recv(), Err(TryRecvError::Disconnected)) {
            let _ = self.finish(STATUS_LIMIT);
        }
    }
}

/// A recording that runs. The engine draws its frames into numbered files,
/// each of which is gone once it is read.
pub(crate) struct Film {
    // Ends before what it left is removed.
    drawing: Drawing,
    left: Frames,
    /// Frames that were read ahead, in order.
    read: VecDeque<(Picture, SystemTime)>,
    begun: Option<(SystemTime, Instant)>,
}

/// The files of a recording from `frame` on.
struct Frames {
    file: PathBuf,
    frame: u32,
    /// The first file that is not removed yet.
    gone: u32,
    /// How many seconds apart the film has them, 0 for all there are, how much
    /// earlier than it is due one may be, and when the next one is.
    apart: f64,
    early: f64,
    due: Option<SystemTime>,
}

impl Frames {
    /// Whether the film has the frame of this moment, or there is one closer to
    /// when it is due.
    fn is_due(&mut self, drawn: SystemTime) -> bool {
        let late = match self.due {
            Some(due) => match drawn.duration_since(due) {
                Ok(late) => late.as_secs_f64(),
                Err(early) => -early.duration().as_secs_f64(),
            },
            None => 0.0,
        };
        if self.apart > 0.0 && late < -self.early {
            return false;
        }
        // It settles on the frames of the game: in the middle between two of
        // them it would take now this, now that one.
        let settles = if late < self.apart { 0.75 } else { 0.0 };
        let next = (self.apart - late * settles).max(0.0);
        self.due = Some(drawn + Duration::from_secs_f64(next));
        true
    }

    fn next(&self) -> PathBuf {
        self.at(self.frame)
    }

    fn at(&self, frame: u32) -> PathBuf {
        let name = self.file.file_stem().unwrap_or_default().to_string_lossy();
        (self.file).with_file_name(format!("{name}-{frame:05}.png"))
    }

    /// Removes what was read, but the last files: Wine looks for one again once
    /// it has its name, and the recording ends where that is gone by then.
    fn remove(&mut self) {
        const LATER: u32 = 8;
        while self.gone + LATER < self.frame {
            let _ = fs::remove_file(self.at(self.gone));
            self.gone += 1;
        }
    }

    /// Leaves out every frame but the last of those that lie there by now.
    fn skip(&mut self) {
        while self.at(self.frame + 1).exists() {
            self.frame += 1;
        }
    }

    /// The frames that lie there by now, several at once where the reading
    /// is behind the drawing.
    fn take(&mut self) -> Result<Vec<(Picture, SystemTime)>> {
        self.remove();
        let mut drawn = Vec::new();
        while drawn.len() < rayon::current_num_threads() && self.next().exists() {
            let file = self.next();
            self.frame += 1;
            let at = fs::metadata(&file)?.modified()?;
            if self.is_due(at) {
                drawn.push((file, at));
            }
        }
        let read = |(file, drawn): (PathBuf, _)| Ok((read_picture(&file)?, drawn));
        drawn.into_par_iter().map(read).collect()
    }

    fn sound(&self) -> PathBuf {
        self.file.with_extension("wav")
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        while fs::remove_file(self.at(self.gone)).is_ok() || self.gone < self.frame {
            self.gone += 1;
        }
        let _ = fs::remove_file(self.sound());
    }
}

impl Film {
    /// The next frame and when it was drawn. Without `wait` it ends the
    /// recording, and `None` comes after its last frame.
    pub(crate) fn next(&mut self, wait: bool) -> Result<Option<(Picture, Instant)>> {
        if !wait {
            self.drawing.finish(CAPTURE_LIMIT)?;
        }
        let (picture, drawn) = loop {
            if let Some(read) = self.read.pop_front() {
                break read;
            }
            let over = self.drawing.is_over()?;
            self.read.extend(self.left.take()?);
            if self.read.is_empty() {
                if !wait {
                    return Ok(None);
                }
                ensure!(!over, "Play ended");
                thread::sleep(Duration::from_millis(2));
            }
        };
        let (first, begun) = *self.begun.get_or_insert_with(|| {
            let ago = SystemTime::now().duration_since(drawn).unwrap_or_default();
            let read = Instant::now();
            (drawn, read.checked_sub(ago).unwrap_or(read))
        });
        let since = drawn.duration_since(first).unwrap_or_default();
        Ok(Some((picture, begun + since)))
    }

    /// The frame drawn last by now, to begin with. A busy engine says late that
    /// it draws, and what it drew is over by then.
    pub(crate) fn newest(&mut self) -> Result<(Picture, Instant)> {
        while !self.left.next().exists() && !self.drawing.is_over()? {
            thread::sleep(Duration::from_millis(2));
        }
        self.left.skip();
        self.next(true)?.context("Studio drew nothing")
    }

    /// Ends the recording and reads what it played. The file is as old as its
    /// first sample.
    pub(crate) fn sound(&mut self) -> Result<Vec<AudioPacket>> {
        if self.drawing.finish(CAPTURE_LIMIT)?["sound"].is_null() {
            return Ok(Vec::new());
        }
        let file = self.left.sound();
        let (drawn, begun) = self.begun.context("Nothing was drawn")?;
        let at = match fs::metadata(&file)?.modified()?.duration_since(drawn) {
            Ok(later) => begun + later,
            Err(earlier) => begun.checked_sub(earlier.duration()).unwrap_or(begun),
        };
        sound::packets(fs::File::open(&file)?, at)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Ready {
    Failed {
        error: String,
        /// Told by a window, in which its user can open another place.
        #[serde(default)]
        place: Value,
        /// Told of a program that was killed: where its Studio left copies.
        #[serde(default)]
        recovery: Option<PathBuf>,
    },
    Listens {
        port: u16,
        token: String,
        pid: u32,
        /// The only folder that its engines may write into.
        #[cfg(target_os = "macos")]
        native_dir: Option<PathBuf>,
    },
}

/// The folders Rodium installs itself into, now and before it had its name.
fn installed() -> Option<[PathBuf; 2]> {
    #[cfg(windows)]
    let (within, names) = (
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Programs"),
        ["Rodium", "Headless Studio"],
    );
    #[cfg(target_os = "linux")]
    let (within, names) = (
        super::renium::data()?.parent()?.to_owned(),
        ["rodium", "headless-studio"],
    );
    #[cfg(target_os = "macos")]
    let (within, names) = (
        PathBuf::from(std::env::var_os("HOME")?),
        [".rodium", ".headless-studio"],
    );
    Some(names.map(|name| within.join(name)))
}

/// The program: the one the setting `studioHeadlessProgram` names, else the one
/// beside this Renium, else the installed one, else that of Renium Studio, else
/// the one on the PATH, where a package manager puts it.
pub(crate) fn program() -> Result<PathBuf> {
    if let Some(program) = crate::project::config::user_headless_program()? {
        ensure!(
            program.is_file(),
            "studioHeadlessProgram names {}, which does not exist",
            program.display()
        );
        return Ok(program);
    }
    let own = crate::system::files::resolved_current_executable()?;
    let folder = own.parent().context("Renium's own folder is unknown")?;
    let which = |program| crate::system::tools::which(program).ok();
    ["", "renium-engine", "renium-engine/bin"]
        .map(|within| folder.join(within))
        .into_iter()
        .chain(installed().into_iter().flatten())
        .flat_map(|folder| PROGRAMS.map(|program| folder.join(program)))
        .find(|program| program.is_file())
        .or_else(|| PROGRAMS.into_iter().find_map(super::renium::installed))
        .or_else(|| PROGRAMS.into_iter().find_map(which))
        .context(
            "Rodium is not installed here. https://github.com/Superwheat/rodium has it; where its program lies elsewhere, name it with `rbx cfg set studioHeadlessProgram PATH`",
        )
}

/// Opens a place, with the `changes` that a copy of it has, and tells the pid of
/// the engine, to `started` as soon as it runs.
pub(crate) fn open(
    program: &Path,
    target: &StudioReopenTarget,
    changes: Option<&Path>,
    started: impl FnMut(u32),
) -> Result<u32> {
    let plugin = crate::app::setup::bundled_plugin()
        .context("The Studio plugin Renium.rbxm is not beside Renium. Install Renium again")?;
    let opened = open_with(program, &plugin, &folder()?, target, changes, started);
    opened.map_err(|error| match changes {
        Some(copy) => error.context(format!(
            "The place was to open with its changes that were not saved. Move their copy {} away to open it without them",
            copy.display()
        )),
        None => error,
    })
}

fn open_with(
    program: &Path,
    plugin: &Path,
    sessions: &Path,
    target: &StudioReopenTarget,
    changes: Option<&Path>,
    mut started: impl FnMut(u32),
) -> Result<u32> {
    let target = StudioReopenTarget {
        file: target.file.as_deref().map(place_file_path),
        ..target.clone()
    };
    let mut place = match &target.file {
        Some(file) => json!({ "path": engine_path(file) }),
        None => json!({ "placeId": target.place_id, "universeId": target.game_id }),
    };
    if let Some(changes) = changes {
        place["changes"] = json!(engine_path(changes));
    }
    if let Some(engine) = left_half_open(sessions, &target) {
        started(engine);
        return Ok(engine);
    }
    let session = Session::start(program, plugin, sessions, &target)?;
    let opening = thread::spawn({
        let session = session.clone();
        move || session.call("open", place, START_LIMIT)
    });
    let mut note = WaitNote::new();
    let engine = loop {
        if let Some(engine) = session.engine() {
            started(engine);
            break Some(engine);
        }
        if opening.is_finished() {
            break None;
        }
        if let Some(preparing) = session.preparing() {
            note.tell(|| preparing);
        }
        thread::sleep(Duration::from_millis(20));
    };
    let opened = opening
        .join()
        .unwrap_or_else(|_| bail!("Opening the place in Rodium failed"))
        .and_then(|status| {
            // Another one than before where Roblox refused that Studio's version.
            let opened = engine_in(&status).context("Rodium names no engine")?;
            if engine != Some(opened) {
                started(opened);
            }
            Ok(opened)
        });
    if opened.is_err() {
        let _ = session.close();
    }
    opened
}

/// The engine in which a command that was ended opened the place, where it ran
/// too late for anybody to find it. A program that has none yet is closed, but
/// not while it makes the copy of Roblox Studio that the next one needs too.
fn left_half_open(sessions: &Path, target: &StudioReopenTarget) -> Option<u32> {
    let opens = |left: &Session| {
        let place = fs::read(left.place_file()).ok();
        let place = place.and_then(|place| serde_json::from_slice(&place).ok());
        place.is_some_and(|place| same_place(&place, target))
    };
    sessions_in(sessions).filter(opens).find_map(|left| {
        let mut note = WaitNote::new();
        loop {
            // One without a place answers with an error.
            let said = left.status().unwrap_or_else(|_| json!({}));
            if said.is_null() {
                return None;
            }
            if let Some(engine) = engine_in(&said) {
                return Some(engine);
            }
            let Some(preparing) = said["preparing"].as_str() else {
                let _ = left.close();
                return None;
            };
            note.tell(|| preparing.to_owned());
            thread::sleep(Duration::from_millis(100));
        }
    })
}

/// Notes that a request goes to the Studio `pid`, whose answer may take `time`:
/// only a session that nobody uses reaches its idle end. Where that is long,
/// the session is in use until the connection that this returns is closed.
pub(crate) fn note_use(pid: u32, time: Duration) -> Option<TcpStream> {
    if time > LONG_USE {
        return of(pid)?.connection();
    }
    static TOLD: Mutex<BTreeMap<u32, Instant>> = Mutex::new(BTreeMap::new());
    let mut told = TOLD.lock_recover();
    told.retain(|_, at| at.elapsed() < Duration::from_secs(60));
    if told.contains_key(&pid) {
        return None;
    }
    told.insert(pid, Instant::now());
    drop(told);
    thread::spawn(move || of(pid).map(|session| session.call("ping", json!({}), STATUS_LIMIT)));
    None
}

/// Keeps the Studio `pid` from its idle end for the next `time`.
pub(crate) fn stays_in_use(pid: u32, time: Duration) {
    if let Some(mut connection) = note_use(pid, time) {
        thread::spawn(move || {
            let _ = connection.set_read_timeout(Some(time));
            let _ = connection.read(&mut [0]);
        });
    }
}

/// The engine whose Edit window this is, if one of Renium Studio runs it.
pub(crate) fn of_edit(bridge: &super::bridge::BridgeServer, runtime: &str) -> Option<Session> {
    let studio = bridge.studio_pid_for_runtime(super::bridge::BridgeTarget::Edit, runtime);
    studio.ok().and_then(of)
}

/// What the engine that had a place before left: why it ended by itself, and
/// copies of what was not saved, the newest first, with the note on each.
#[derive(Default)]
pub(crate) struct Left {
    crash: Option<String>,
    copies: Vec<Kept>,
}

struct Kept {
    at: SystemTime,
    file: PathBuf,
    note: PathBuf,
}

/// Whether the place was open without a window, whichever project opened it, and
/// nobody closed it.
pub(crate) fn had_open(target: &StudioReopenTarget) -> bool {
    let sessions = folder().and_then(|folder| Ok(fs::read_dir(folder)?));
    let sessions = sessions.into_iter().flatten().flatten();
    sessions
        .map(|entry| Session(entry.path()))
        .filter(|session| session.0 == session.place_file())
        .filter_map(|session| session.place())
        .any(|place| same_place(&place, target))
}

pub(crate) fn left_behind(target: &StudioReopenTarget) -> Left {
    let left = folder().map(|sessions| {
        let windows = super::renium::windows();
        left_in(&sessions, windows, target)
    });
    left.unwrap_or_default()
}

fn left_in(
    sessions: &Path,
    windows: impl IntoIterator<Item = Session>,
    target: &StudioReopenTarget,
) -> Left {
    let ended = sessions_in(sessions).filter(|session| {
        let place = session.place_file().exists().then(|| session.place());
        place
            .flatten()
            .is_some_and(|place| same_place(&place, target))
    });
    ended.for_each(|session| session.forget_dead());
    let crash = crash_of(sessions_in(sessions).chain(windows), target);
    let mut copies = unsaved_copies_in(sessions, target);
    copies.sort_unstable_by_key(|copy| std::cmp::Reverse(copy.at));
    Left { crash, copies }
}

impl Left {
    /// The copy with changes that the file of `target` lacks. Only a place in a
    /// file opens with some.
    pub(crate) fn changes(&self, target: &StudioReopenTarget) -> Option<PathBuf> {
        let saved = fs::metadata(target.file.as_ref()?).ok()?.modified().ok()?;
        let last = self.copies.first().filter(|copy| copy.at > saved)?;
        Some(last.file.clone())
    }

    /// Tells it, once. `back` is the engine that opened the place with the
    /// newest copy.
    pub(crate) fn tell(self, back: Option<u32>) -> Option<String> {
        let ended = match self.crash {
            // It may name a copy, as its engine does.
            Some(crash) => (self.copies.iter()).fold(crash, |crash, copy| {
                crash.replace(&engine_path(&copy.file), &copy.file.to_string_lossy())
            }),
            None if self.copies.is_empty() => return None,
            None => "Nobody used this place for a while and it closed.".to_owned(),
        };
        let mut told = vec![ended];
        let mut copies = self.copies.iter();
        if let Some(copy) = back.and_then(|_| copies.next()) {
            told.push(format!(
                "Its changes that were not saved came back as they were at {}; `rbx save` saves them.",
                crate::app::report::utc_stamp(copy.at)
            ));
            if let Some(session) = back.and_then(of) {
                let _ = session.note_changes(&copy.file);
            }
        }
        let rest = copies.map(|copy| copy.file.display().to_string());
        let rest = rest.filter(|copy| !told[0].contains(copy));
        let rest = rest.collect::<Vec<_>>().join(", ");
        if !rest.is_empty() {
            told.push(format!("Changes that were not saved are in {rest}."));
        }
        for copy in &self.copies {
            let _ = fs::remove_file(&copy.note);
        }
        Some(told.join(" "))
    }
}

fn sessions_in(folder: &Path) -> impl Iterator<Item = Session> + use<> {
    let files = fs::read_dir(folder).into_iter().flatten().flatten();
    files
        .map(|entry| entry.path())
        .filter(|file| file.extension() == Some(OsStr::new("json")))
        .map(Session)
}

fn crash_of(
    sessions: impl Iterator<Item = Session>,
    target: &StudioReopenTarget,
) -> Option<String> {
    sessions
        .filter_map(|session| {
            let Ok(Some(Ready::Failed {
                error, recovery, ..
            })) = session.ready()
            else {
                return None;
            };
            let place = session.place()?;
            if !same_place(&place, target) {
                return None;
            }
            let kept = session.keep_recovery(recovery.as_deref(), &place);
            session.forget();
            Some(format!(
                "The Studio that had this place open has ended: {}{}.",
                error.trim_end_matches('.'),
                match recovery {
                    Some(_) if !kept => ", and what was not saved is lost",
                    _ => "",
                }
            ))
        })
        .last()
}

/// Where a program kept Studio's recovery copies of its place, which stay there
/// when it is killed.
#[cfg(not(target_os = "macos"))]
fn recovery_folder(program: &Ready) -> Option<PathBuf> {
    let Ready::Listens { pid, .. } = program else {
        return None;
    };
    #[cfg(windows)]
    let temp = std::env::temp_dir();
    #[cfg(target_os = "linux")]
    let temp = crate::project::workflows::vinegar::renium_temp()?;
    let own = format!("renium-headless-{pid}-");
    let folders = fs::read_dir(temp).ok()?.flatten();
    let folders = folders.filter(|folder| folder.file_name().to_string_lossy().starts_with(&own));
    let last = folders.max_by_key(|folder| folder.metadata().and_then(|it| it.modified()).ok())?;
    Some(last.path().join("AutoSaves"))
}

#[cfg(target_os = "macos")]
fn recovery_folder(program: &Ready) -> Option<PathBuf> {
    let Ready::Listens { native_dir, .. } = program else {
        return None;
    };
    let home = native_dir.as_ref()?.parent()?;
    Some(home.join("Library/Application Support/Roblox/RobloxStudio/AutoSaves"))
}

/// The last whole copy that Studio left in `folder`, and when it was made.
fn last_copy(folder: &Path) -> Option<(SystemTime, PathBuf)> {
    let whole = |file: fs::DirEntry| {
        let (file, about) = (file.path(), file.metadata().ok()?);
        let name = file.file_stem()?.to_string_lossy();
        // On the Mac `Renium` is a finished save that has not reached the place's file.
        let number = name.rsplit_once('_').map_or("", |(_, number)| number);
        let named = name == "Renium" || number.parse::<u32>().is_ok();
        (named && about.len() > 0).then_some((about.modified().ok()?, file))
    };
    let files = fs::read_dir(folder).ok()?.flatten();
    files.filter_map(whole).max()
}

fn unsaved_copies_in(sessions: &Path, target: &StudioReopenTarget) -> Vec<Kept> {
    let copies = fs::read_dir(sessions).into_iter().flatten().flatten();
    copies
        .map(|entry| entry.path())
        .filter(|note| note.extension() == Some(OsStr::new("recovered")))
        .filter_map(|note| {
            let said = serde_json::from_slice::<Value>(&fs::read(&note).ok()?).ok()?;
            if !same_place(&named_place(&said["place"])?, target) {
                return None;
            }
            let file = own_path(said["copy"].as_str()?)?;
            let at = fs::metadata(&file).and_then(|file| file.modified());
            let Ok(at) = at else {
                let _ = fs::remove_file(note);
                return None;
            };
            Some(Kept { at, file, note })
        })
        .collect()
}

/// The session a process belongs to: its engine, or a server or client of its
/// test.
#[cfg(target_os = "linux")]
pub(crate) fn of(pid: u32) -> Option<Session> {
    use std::os::unix::ffi::OsStrExt;

    let environment = fs::read(format!("/proc/{pid}/environ")).ok()?;
    let named = environment
        .split(|byte| *byte == 0)
        .find_map(|variable| variable.strip_prefix(SESSION_VARIABLE.as_bytes()));
    if let Some(file) = named {
        return Some(Session(OsStr::from_bytes(file.strip_prefix(b"=")?).into()));
    }
    static KNOWN: Mutex<BTreeMap<(u32, u64), Session>> = Mutex::new(BTreeMap::new());
    let line = fs::read_to_string(format!("/proc/{pid}/cmdline")).ok()?;
    let process = (pid, crate::project::workflows::vinegar::start_ticks(pid)?);
    if !line.contains(ENGINE) {
        return None;
    }
    if let Some(window) = KNOWN.lock_recover().get(&process) {
        return Some(window.clone());
    }
    let window = super::renium::windows().into_iter().find(|window| {
        let processes = window.processes().unwrap_or_default();
        processes.iter().any(|(_, own)| *own == pid)
    })?;
    KNOWN.lock_recover().insert(process, window.clone());
    Some(window)
}

#[cfg(windows)]
pub(crate) fn of(pid: u32) -> Option<Session> {
    // In Wine, where it takes long to list the processes, this one serves a
    // single engine.
    static SERVED: OnceLock<Session> = OnceLock::new();
    if !crate::studio::native::serializer::host::serves() {
        return find(pid);
    }
    if let Some(session) = SERVED.get() {
        return Some(session.clone());
    }
    let session = match std::env::var_os(SESSION_VARIABLE) {
        Some(file) => Session(file.into()),
        None => find(pid)?,
    };
    Some(SERVED.get_or_init(|| session).clone())
}

#[cfg(not(target_os = "linux"))]
fn find(pid: u32) -> Option<Session> {
    static KNOWN: Mutex<BTreeMap<(u32, String), Session>> = Mutex::new(BTreeMap::new());
    let process = (pid, crate::app::update::process_start_identity(pid)?);
    let known = KNOWN.lock_recover().get(&process).cloned();
    if let Some(known) = known.filter(|session| session.process().is_some()) {
        return Some(known);
    }
    let found = look_for(pid)?;
    let mut known = KNOWN.lock_recover();
    known.retain(|(pid, _), _| crate::daemon::is_process_alive(*pid));
    known.insert(process, found.clone());
    Some(found)
}

/// Reads every session and lists the processes.
#[cfg(not(target_os = "linux"))]
fn look_for(pid: u32) -> Option<Session> {
    let sessions = sessions_in(&folder().ok()?)
        .chain(super::renium::windows())
        .filter_map(|session| Some((session.process()?, session)))
        .collect::<std::collections::HashMap<_, _>>();
    if sessions.is_empty() {
        return None;
    }
    #[cfg(windows)]
    let parents = crate::system::processes::running()
        .ok()?
        .into_iter()
        .map(|entry| (entry.pid, entry.parent))
        .collect::<std::collections::HashMap<_, _>>();
    #[cfg(windows)]
    let parent = |pid: &u32| parents.get(pid).copied();
    #[cfg(target_os = "macos")]
    let parent = |pid: &u32| Some(crate::daemon::process_info(*pid)?.pbi_ppid);
    std::iter::successors(Some(pid), parent)
        .take(8)
        .find_map(|ancestor| sessions.get(&ancestor).cloned())
}

#[cfg(target_os = "macos")]
pub(crate) fn of(pid: u32) -> Option<Session> {
    find(pid)
}

/// The process whose window shows a Studio: Renium Studio's window belongs to
/// another one than the engine.
#[cfg(windows)]
pub(crate) fn shown_by(pid: u32) -> u32 {
    let window = of(pid).filter(|session| !session.is_windowless());
    window.and_then(|window| window.process()).unwrap_or(pid)
}

/// The Studios that the windows of a process show.
#[cfg(windows)]
pub(crate) fn shown_in(pid: u32) -> Vec<u32> {
    let mut windows = super::renium::windows().into_iter();
    let window = windows.find(|window| window.process() == Some(pid));
    let shown = window.map(|window| window.processes().unwrap_or_default());
    shown.map_or(vec![pid], |shown| {
        shown.into_iter().map(|(_, engine)| engine).collect()
    })
}

/// Whether the program of a process is an engine without a window that someone
/// else started: no Renium of this home folder serves it.
pub(crate) fn is_foreign(program: &str, pid: u32) -> bool {
    program.to_ascii_lowercase().contains(ENGINE)
        && of(pid).is_none_or(|session| {
            session.is_windowless() && session.0.parent() != folder().ok().as_deref()
        })
}

pub(super) fn is_older(file: &Path, limit: Duration) -> bool {
    let at = fs::metadata(file).and_then(|file| file.modified());
    at.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > limit))
}

fn folder() -> Result<PathBuf> {
    Ok(crate::app::update::user_data_dir()?.join("headless"))
}

/// A path as the engine names it, which runs in Wine on Linux.
pub(crate) fn engine_path(path: &Path) -> String {
    #[cfg(target_os = "linux")]
    let path = crate::project::workflows::vinegar::wine_path(path.as_os_str());
    #[cfg(not(target_os = "linux"))]
    let path = path.as_os_str();
    path.to_string_lossy().into_owned()
}

/// The file a path that the engine names leads to.
pub(crate) fn own_path(path: &str) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    return crate::project::workflows::vinegar::linux_path(path);
    #[cfg(not(target_os = "linux"))]
    Some(path.into())
}

pub(crate) fn same_place(one: &StudioReopenTarget, other: &StudioReopenTarget) -> bool {
    let real = |place: &StudioReopenTarget| {
        let file = place.file.as_deref().map(fs::canonicalize);
        let file = file.and_then(Result::ok);
        // Studio tells a file's place and universe as 0.
        let place_id = place.place_id.filter(|_| file.is_none());
        (file, place_id)
    };
    real(one) == real(other)
}

/// The place that the program names by its file or its numbers.
fn named_place(place: &Value) -> Option<StudioReopenTarget> {
    let id = |name| place[name].as_i64().filter(|id| *id > 0);
    let target = StudioReopenTarget {
        file: place.as_str().and_then(own_path),
        game_id: id("universeId"),
        place_id: id("placeId"),
    };
    target.names_a_place().then_some(target)
}

/// Starts a program, which outlives this process, and tells how to ask whether
/// it has ended. The processes of a `session` are known by it.
#[cfg(unix)]
pub(super) fn start(
    program: &Path,
    arguments: &[&OsStr],
    session: Option<&Path>,
) -> Result<impl FnMut() -> bool + use<>> {
    use std::process::{Command, Stdio};

    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "linux")]
    if let Some(session) = session {
        command.env(SESSION_VARIABLE, session);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = session;
    crate::daemon::detach(&mut command);
    let mut child = command
        .spawn()
        .with_context(|| format!("Failed to start {}", program.display()))?;
    let (sender, ended) = mpsc::channel();
    thread::spawn(move || sender.send(child.wait()));
    Ok(move || ended.try_recv().is_ok())
}

#[cfg(windows)]
fn start(
    program: &Path,
    arguments: &[&OsStr],
    _session: Option<&Path>,
) -> Result<impl FnMut() -> bool + use<>> {
    let pid = crate::project::workflows::windows_launch::spawn_detached_on_visible_desktop(
        program,
        arguments,
        None,
        &[],
    )
    .with_context(|| format!("Failed to start {}", program.display()))?;
    Ok(move || !crate::daemon::is_process_alive(pid))
}

/// The processes a `status` names: `edit`, and the server and clients of a test.
fn processes_in(status: &Value) -> Vec<(String, u32)> {
    let processes = status["processes"].as_array().into_iter().flatten();
    let named = |process: &Value| {
        let pid = process[PID].as_u64()?.try_into().ok()?;
        Some((process["name"].as_str()?.to_owned(), pid))
    };
    processes.filter_map(named).collect()
}

fn own_daemon() -> String {
    std::env::var("RENIUM_DAEMON_NAME").unwrap_or_default()
}

/// The pid of the engine that holds the place.
fn engine_in(status: &Value) -> Option<u32> {
    let mut processes = processes_in(status).into_iter();
    processes.find_map(|(name, pid)| (name == "edit").then_some(pid))
}

impl Session {
    fn start(
        program: &Path,
        plugin: &Path,
        sessions: &Path,
        place: &StudioReopenTarget,
    ) -> Result<Self> {
        let _profile = crate::app::profile::span("Rodium starts");
        fs::create_dir_all(sessions)?;
        let left = fs::read_dir(sessions)?.flatten().map(|left| left.path());
        let left = left.collect::<Vec<_>>();
        thread::spawn(move || {
            for file in left {
                match file.extension().and_then(OsStr::to_str) {
                    Some("place") => Self(file.with_extension("json")).forget_dead(),
                    // Of a film whose Renium was ended.
                    Some("png" | "wav" | "part") if is_older(&file, FAILURE_KEPT) => {
                        let _ = fs::remove_file(file);
                    }
                    _ => {}
                }
            }
        });
        let now = std::time::UNIX_EPOCH.elapsed()?.as_millis();
        let session = Self(sessions.join(format!("{now}-{}.json", std::process::id())));
        session.note(place)?;
        let [listen, plugin] = [&session.0, plugin].map(engine_path);
        #[cfg(target_os = "macos")]
        let helper = engine_path(&super::native::serializer::current_helper()?);
        let arguments = [
            "--listen",
            &listen,
            "--idle",
            IDLE_SECONDS,
            "--plugin",
            &plugin,
            #[cfg(target_os = "macos")]
            "--native-helper",
            #[cfg(target_os = "macos")]
            &helper,
        ];
        let mut ended = start(program, &arguments.map(OsStr::new), Some(&session.0))?;
        let started = Instant::now();
        let mut note = WaitNote::new();
        loop {
            note.tell(|| {
                "Waiting for Rodium to start. Its first start can fetch Roblox Studio, which takes a few minutes".to_owned()
            });
            let over = ended();
            match session.ready()? {
                Some(Ready::Listens { .. }) => return Ok(session),
                Some(Ready::Failed { error, .. }) => {
                    let _ = fs::remove_file(&session.0);
                    bail!("Rodium did not start: {error}");
                }
                None if over => bail!(
                    "Rodium ended before it was ready. Run `{}` in a terminal to see why",
                    program.display()
                ),
                None if started.elapsed() > START_LIMIT => {
                    bail!("Rodium was not ready within {} s", START_LIMIT.as_secs())
                }
                None => thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    /// Names the place, before the program runs and as long as it does.
    fn place_file(&self) -> PathBuf {
        self.0.with_extension("place")
    }

    /// Writes down the place and which daemon the command that opens it uses.
    fn note(&self, place: &StudioReopenTarget) -> Result<()> {
        let mut note = serde_json::to_value(place)?;
        note[DAEMON] = json!(own_daemon());
        Ok(fs::write(self.place_file(), note.to_string())?)
    }

    fn noted(&self, name: &str) -> Option<String> {
        let note = fs::read(self.place_file()).ok()?;
        let note = serde_json::from_slice::<Value>(&note).ok()?;
        Some(note[name].as_str()?.to_owned())
    }

    /// Notes the copy whose changes it opened with, which stays until it closes:
    /// it may be killed before it has made one of its own.
    fn note_changes(&self, copy: &Path) -> Result<()> {
        let mut note = serde_json::from_slice::<Value>(&fs::read(self.place_file())?)?;
        note[CHANGES] = json!(copy);
        Ok(fs::write(self.place_file(), note.to_string())?)
    }

    /// The copy that it opened with, and from when that is.
    pub(crate) fn opened_with(&self) -> Option<(SystemTime, PathBuf)> {
        let copy = PathBuf::from(self.noted(CHANGES)?);
        Some((fs::metadata(&copy).ok()?.modified().ok()?, copy))
    }

    /// When its place was changed last where it keeps no steps to undo, in Unix
    /// milliseconds, 0 for never. The plugin cannot tell there of attributes,
    /// tags and terrain.
    pub(crate) fn changed_at(&self) -> Option<u64> {
        let status = self.is_windowless().then(|| self.status())?;
        status.ok()?["changed_at"].as_u64()
    }

    /// Whether it ended because nobody used it. It takes away its own file then,
    /// and the note on its place stays.
    pub(crate) fn closed_unused(&self) -> bool {
        self.is_windowless() && !self.0.exists() && self.place_file().exists()
    }

    /// The name of the daemon that the command which started it uses, empty for
    /// the default one.
    pub(crate) fn daemon(&self) -> Option<String> {
        self.noted(DAEMON)
    }

    /// Whether a command that uses the same daemon as this one started it.
    pub(crate) fn is_own(&self) -> bool {
        self.daemon().is_some_and(|name| name == own_daemon())
    }

    /// Removes the files of a program that has ended or failed. One that was
    /// killed left them, and its place tells that where it opens next.
    fn forget_dead(&self) {
        let ended = match self.ready() {
            // One that is busy takes no connection either, and lives.
            Ok(Some(ready @ Ready::Listens { port, .. })) => {
                if connect(port, STATUS_LIMIT * 2)
                    .is_err_and(|error| error.kind() == ErrorKind::ConnectionRefused)
                {
                    let recovery = recovery_folder(&ready).unwrap_or_default();
                    let ended = json!({ "error": KILLED, "recovery": recovery });
                    let _ = fs::write(&self.0, ended.to_string());
                }
                false
            }
            // Its place may still open again, which tells why it ended.
            Ok(Some(Ready::Failed { recovery, .. })) => {
                is_older(&self.0, FAILURE_KEPT)
                    && recovery.and_then(|folder| last_copy(&folder)).is_none()
            }
            // Another Renium may still start it.
            Ok(None) => is_older(&self.place_file(), START_LIMIT),
            Err(_) => false,
        };
        if ended {
            self.forget();
        }
    }

    /// Moves the last whole copy that Studio left in `folder`, or else the one it
    /// opened with, to where the other copies are, with the note that those have.
    /// One from before the last save of the place holds nothing that its file does
    /// not.
    fn keep_recovery(&self, folder: Option<&Path>, place: &StudioReopenTarget) -> bool {
        let mut note = self.0.clone();
        note.as_mut_os_string().push(".recovered");
        if note.exists() {
            return true;
        }
        let saved = |file: &Path| fs::metadata(file).ok()?.modified().ok();
        let last = folder.and_then(last_copy).max(self.opened_with());
        let Some((at, copy)) = last else { return false };
        if place.file.as_deref().and_then(saved) > Some(at) {
            return false;
        }
        let name = place.file.as_deref().and_then(Path::file_stem);
        let name = name.map_or_else(
            || place.place_id.unwrap_or_default().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let session = self.0.file_stem().unwrap_or_default().to_string_lossy();
        let mut kept = self.0.with_file_name(format!("{name} {session}"));
        kept.as_mut_os_string().push(".");
        kept.as_mut_os_string()
            .push(copy.extension().unwrap_or_default());
        let kept = fs::rename(&copy, &kept).map_or(copy, |()| kept);
        let of = match &place.file {
            Some(file) => json!(engine_path(file)),
            None => json!({ "placeId": place.place_id, "universeId": place.game_id }),
        };
        let said = json!({ "place": of, "copy": engine_path(&kept) });
        fs::write(note, said.to_string()).is_ok()
    }

    fn forget(&self) {
        let _ = fs::remove_file(&self.0);
        self.forget_place();
    }

    fn forget_place(&self) {
        if let Some(copy) = self.noted(CHANGES) {
            let _ = fs::remove_file(copy);
        }
        let _ = fs::remove_file(self.place_file());
    }

    /// Why the program, or the engine of a window, could not start.
    pub(crate) fn failure(&self) -> Option<String> {
        match self.ready() {
            Ok(Some(Ready::Failed { error, .. })) => Some(error),
            _ => None,
        }
    }

    /// What the program says of itself, once it has said it.
    fn ready(&self) -> Result<Option<Ready>> {
        match fs::read(&self.0) {
            Ok(ready) => {
                Ok(Some(serde_json::from_slice(&ready).with_context(|| {
                    format!("{} is not of Rodium", self.0.display())
                })?))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn process(&self) -> Option<u32> {
        match self.ready() {
            Ok(Some(Ready::Listens { pid, .. })) => Some(pid),
            _ => None,
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn native_folder(&self) -> Option<PathBuf> {
        match self.ready() {
            Ok(Some(Ready::Listens { native_dir, .. })) => native_dir,
            _ => None,
        }
    }

    /// A connection that asks for nothing.
    fn connection(&self) -> Option<TcpStream> {
        let Ready::Listens { port, token, .. } = self.ready().ok()?? else {
            return None;
        };
        let mut stream = connect(port, STATUS_LIMIT).ok()?;
        writeln!(stream, "{token}").ok()?;
        Some(stream)
    }

    fn call(&self, method: &str, parameters: Value, limit: Duration) -> Result<Value> {
        let Some(Ready::Listens { port, token, .. }) = self.ready()? else {
            bail!("This Rodium has ended");
        };
        let late = || {
            let limit = limit.as_secs();
            format!("Rodium did not answer `{method}` within {limit} s")
        };
        let ended = || format!("Rodium ended during `{method}`");
        let mut stream = connect(port, limit).map_err(|error| match error.kind() {
            ErrorKind::TimedOut => anyhow!(late()),
            _ => anyhow!("This Rodium has ended"),
        })?;
        stream.set_read_timeout(Some(limit))?;
        let request = json!({ "id": 1, "method": method, "params": parameters });
        (stream.write_all(format!("{token}\n{request}\n").as_bytes()))
            .map_err(|_| anyhow!(ended()))?;
        let mut answer = String::new();
        (BufReader::new(stream).read_line(&mut answer)).map_err(|error| match error.kind() {
            ErrorKind::TimedOut | ErrorKind::WouldBlock => anyhow!(late()),
            _ => anyhow!(ended()),
        })?;
        ensure!(!answer.is_empty(), ended());
        let mut answer = serde_json::from_str::<Value>(&answer)?;
        if let Some(error) = answer["error"]["message"].as_str() {
            bail!("{error}");
        }
        Ok(answer["result"].take())
    }

    /// Its answer about the plugins in it.
    pub(crate) fn plugins(&self, method: &str, parameters: Value) -> Result<Value> {
        self.call(method, parameters, CAPTURE_LIMIT)
    }

    /// Whether its engine has no window that shows it.
    pub(crate) fn is_windowless(&self) -> bool {
        let folder = self.0.parent();
        !folder.is_some_and(|folder| folder.ends_with(super::renium::WINDOWS))
    }

    /// What it says of itself. While it is too busy to answer, that is what it
    /// said last, and it gets little time for each answer until the next one,
    /// so that it holds up no other Studio's commands.
    fn status(&self) -> Result<Value> {
        static SAID: Mutex<BTreeMap<PathBuf, (Value, Duration)>> = Mutex::new(BTreeMap::new());
        let said = SAID.lock_recover().get(&self.0).cloned();
        let (said, limit) = said.unwrap_or((Value::Null, STATUS_LIMIT));
        let asked = Instant::now();
        let said = match self.call("status", json!({}), limit) {
            Ok(status) => (status, STATUS_LIMIT),
            Err(_) if asked.elapsed() >= limit => (said, STATUS_LIMIT / 20),
            Err(error) => {
                SAID.lock_recover().remove(&self.0);
                return Err(error);
            }
        };
        let status = said.0.clone();
        SAID.lock_recover().insert(self.0.clone(), said);
        Ok(status)
    }

    /// How far the program is with a copy of Roblox Studio, which it makes
    /// before its first place.
    fn preparing(&self) -> Option<String> {
        Some(self.status().ok()?["preparing"].as_str()?.to_owned())
    }

    fn processes(&self) -> Result<Vec<(String, u32)>> {
        Ok(processes_in(&self.status()?))
    }

    /// The pid of the engine that holds the place.
    pub(super) fn engine(&self) -> Option<u32> {
        engine_in(&self.status().ok()?)
    }

    /// The server and the clients of the test it runs.
    pub(crate) fn tests(&self) -> Vec<u32> {
        let processes = self.processes().unwrap_or_default().into_iter();
        processes
            .filter_map(|(name, pid)| (name != "edit").then_some(pid))
            .collect()
    }

    /// Whether it runs or ends a test. The processes of one outlive its
    /// DataModels, and the place takes no save until then.
    pub(crate) fn in_test(&self) -> Option<bool> {
        Some(self.status().ok()?["play"].as_str()? != "Stopped")
    }

    /// The folder its Studio keeps its logs in, where it names one.
    pub(crate) fn log_folder(&self) -> Option<PathBuf> {
        if !self.is_windowless() {
            return None;
        }
        #[cfg(target_os = "linux")]
        let folder = crate::project::workflows::vinegar::log_file(self.engine()?)?
            .parent()?
            .to_owned();
        #[cfg(not(target_os = "linux"))]
        let folder = PathBuf::from(self.status().ok()?["logs"].as_str()?);
        Some(folder)
    }

    /// The logs of its Studio that were written to since a moment.
    pub(crate) fn logs(&self, since: SystemTime) -> Option<Vec<PathBuf>> {
        let files = fs::read_dir(self.log_folder()?).ok()?;
        let files = files.flatten().map(|file| file.path());
        let is_written = |file: &PathBuf| {
            let at = fs::metadata(file).and_then(|file| file.modified());
            file.extension() == Some(OsStr::new("log")) && at.is_ok_and(|at| at >= since)
        };
        Some(files.filter(is_written).collect())
    }

    /// Why it ended its last test, where it did so for the memory that took.
    pub(crate) fn why_test_ended(&self) -> Option<String> {
        Some(self.status().ok()?["ended"].as_str()?.to_owned())
    }

    /// Whether its window waits for a person to sign in. The place opens then.
    pub(crate) fn is_signed_out(&self) -> bool {
        (self.status()).is_ok_and(|status| status["signed_in"] == false)
    }

    /// The place that is open or opens. The one in a window is asked for, since
    /// its user can open another.
    pub(crate) fn place(&self) -> Option<StudioReopenTarget> {
        if let Ok(place) = fs::read(self.place_file()) {
            return serde_json::from_slice(&place).ok();
        }
        match self.ready() {
            Ok(Some(Ready::Failed { place, .. })) => named_place(&place),
            _ => named_place(&self.status().ok()?["place"]),
        }
    }

    /// The title that Studio's own window would have.
    pub(crate) fn title(&self) -> Option<String> {
        let name = match self.place() {
            Some(place) => match (place.file, place.place_id) {
                (Some(file), _) => file.display().to_string(),
                (None, id) => format!("Place {}", id?),
            },
            None => self.status().ok()?["place"]["name"].as_str()?.to_owned(),
        };
        Some(format!("{name} - Roblox Studio"))
    }

    /// Says that a test in the engine itself comes soon, so that it reads by
    /// then what every test needs.
    pub(crate) fn expect_test(self, runs: bool) {
        let mode = json!({ "mode": if runs { "run" } else { "solo" } });
        thread::spawn(move || self.call("prepare", mode, STATUS_LIMIT));
    }

    /// Says that a test with a server of its own comes at once, so that all its
    /// players load beside that, or that one which runs gets as many. It
    /// refuses more than fit in the memory.
    pub(crate) fn expect_players(&self, players: u32) -> Result<()> {
        let test = json!({ "mode": "server", "clients": players });
        self.call("prepare", test, STATUS_LIMIT).map(drop)
    }

    /// Has the next test leave the copy of the place that it is to open in
    /// `folder`, and open it as it comes back: an ordinary Play in this engine,
    /// or else a test with a server of its own and `players`.
    pub(crate) fn expect_copy(&self, folder: &Path, players: Option<u32>) -> Result<()> {
        let (mut copy, takes) = match players {
            Some(players) => (json!({ "mode": "server", "clients": players }), "testCopy"),
            None => (json!({ "mode": "solo" }), "soloTestCopy"),
        };
        copy["testCopy"] = json!(engine_path(folder));
        let told = self.call("prepare", copy, STATUS_LIMIT)?;
        ensure!(
            told[takes] == true,
            "This Renium Studio is too old to try other scripts in a test. Install the newest one"
        );
        Ok(())
    }

    /// The 3D view of the process `pid`, or of the client that a test of one
    /// player runs in it.
    pub(crate) fn view(self, pid: u32, client: bool) -> Result<View> {
        // What it said last can be from before this one came.
        let now = self.call("status", json!({}), CAPTURE_LIMIT)?;
        let mut processes = processes_in(&now).into_iter();
        let (name, _) = processes
            .find(|(_, own)| *own == pid)
            .with_context(|| format!("Rodium runs no process {pid} now"))?;
        Ok(View {
            on: match client && name == "edit" {
                true => "client".to_owned(),
                false => name,
            },
            session: self,
            size: None,
        })
    }

    pub(crate) fn save(&self) -> Result<()> {
        self.call("save", json!({}), OPEN_LIMIT).map(drop)
    }

    /// Sends the open place to Roblox, to the universe and the place of `to`
    /// or where it was opened from. Players get it with `live`.
    pub(crate) fn publish(
        &self,
        to: Option<(i64, i64)>,
        live: bool,
        limit: Duration,
    ) -> Result<()> {
        let mut request = json!({ "live": live, "timeout": limit.as_secs() });
        if let Some((universe, place)) = to {
            request["universeId"] = json!(universe);
            request["placeId"] = json!(place);
        }
        self.call("publish", request, limit + STATUS_LIMIT)
            .map(drop)
    }

    /// Ends the test as a person's Stop does, and answers once that is over.
    pub(crate) fn stop_test(&self) -> Result<()> {
        self.call("stop", json!({}), CLOSE_LIMIT).map(drop)
    }

    /// Ends the engine with the test it runs. The place is not saved, but the
    /// game gets the time in which it saves, which only a stop gives it.
    pub(crate) fn close(&self) -> Result<()> {
        if self.in_test() == Some(true) {
            let asked = Instant::now();
            let mut note = WaitNote::new();
            let _ = self.stop_test();
            while self.in_test() == Some(true) && asked.elapsed() < CLOSE_LIMIT {
                note.tell(|| {
                    "Waiting for the game to save and end, before Studio closes".to_owned()
                });
                thread::sleep(Duration::from_millis(50));
            }
        }
        self.call("close", json!({}), CLOSE_LIMIT)?;
        // Its process ends a little later, and nobody shall wait for it then.
        self.forget_place();
        Ok(())
    }
}

#[cfg(test)]
mod program_tests {
    use super::*;

    #[test]
    fn rodium_is_found_under_the_name_it_had_before_too() {
        if !crate::tests::support::runs_for_a_new_user(
            "studio::headless::program_tests::rodium_is_found_under_the_name_it_had_before_too",
        ) {
            return;
        }
        let places = installed().unwrap();
        let places = places
            .iter()
            .flat_map(|folder| PROGRAMS.map(|name| folder.join(name)));
        // Whatever comes later in the search is there already.
        for place in places.collect::<Vec<_>>().into_iter().rev() {
            fs::create_dir_all(place.parent().unwrap()).unwrap();
            fs::write(&place, "").unwrap();
            assert_eq!(program().unwrap(), place);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn a_killed_program_left_its_copies_in_a_home_of_its_own() {
    let home = crate::tests::support::temp_dir("headless-killed");
    let door = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = door.local_addr().unwrap().port();
    drop(door);
    let session = Session(home.join("1-1.json"));
    let written = home.join("native");
    let ready = json!({ "port": port, "token": "secret", "pid": 1, "native_dir": written });
    fs::write(&session.0, ready.to_string()).unwrap();
    session.forget_dead();
    let ended: Value = serde_json::from_slice(&fs::read(&session.0).unwrap()).unwrap();
    let copies = home.join("Library/Application Support/Roblox/RobloxStudio/AutoSaves");
    assert_eq!(ended, json!({ "error": KILLED, "recovery": copies }));
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::collections::HashSet;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    use super::*;
    use crate::project::workflows::{
        self,
        vinegar::{self, tests::StandIn},
    };

    /// The drawings that were asked for and ended.
    static DRAWN: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// It draws five in a second, whatever was asked for.
    fn write_frame(file: &Path, frame: u64, pixels: &[u8]) {
        let part = file.with_extension("part");
        crate::studio::input::write_png(&part, 2, 1, pixels, None).unwrap();
        let drawn = SystemTime::UNIX_EPOCH + Duration::from_millis(frame * 200);
        let written = fs::File::options().append(true).open(&part).unwrap();
        written.set_modified(drawn).unwrap();
        fs::rename(part, file).unwrap();
    }

    #[test]
    fn a_slower_film_has_frames_equally_far_apart_in_the_game() {
        let folder = crate::tests::support::temp_dir("headless-frames");
        // How many ms apart which of the frames are that the engine draws
        // `apart` ms from each other, each a little early or late.
        let taken = |apart: u64| {
            let mut frames = Frames {
                file: folder.join("film.png"),
                frame: 0,
                gone: 0,
                apart: 1.0 / 30.0,
                early: 1.0 / 120.0,
                due: None,
            };
            for frame in 0..40 {
                let file = frames.at(frame);
                crate::studio::input::write_png(&file, 2, 1, &[7; 8], None).unwrap();
                let at = 1000 + u64::from(frame) * apart + u64::from(frame * 7 % 9) - 4;
                let written = fs::File::options().append(true).open(&file).unwrap();
                let at = SystemTime::UNIX_EPOCH + Duration::from_millis(at);
                written.set_modified(at).unwrap();
            }
            let all = std::iter::from_fn(|| {
                let some = frames.take().unwrap();
                (!some.is_empty()).then_some(some)
            });
            let times = all.flatten().map(|(_, at)| at).collect::<Vec<_>>();
            assert!(frames.take().unwrap().is_empty());
            let lies = |frame: &u32| frames.at(*frame).exists();
            let left = (0..40).filter(lies).collect::<Vec<_>>();
            assert_eq!(left, [32, 33, 34, 35, 36, 37, 38, 39], "Wine looks again");
            drop(frames);
            assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
            let apart = times.windows(2).map(|two| two[1].duration_since(two[0]));
            let apart = apart.map(|apart| apart.unwrap().as_millis());
            (times.len(), apart.collect::<Vec<_>>())
        };
        let (count, apart) = taken(17);
        assert!((19..=21).contains(&count), "{count}");
        assert!(apart.iter().all(|ms| (25..43).contains(ms)), "{apart:?}");
        assert_eq!(taken(50).0, 40, "a slow engine's are all kept");
    }

    /// Answers as the program does, whose place is `place` and whose engine
    /// has written its number beside it.
    fn answer(listener: TcpListener, place: PathBuf) {
        for stream in listener.incoming().flatten() {
            let place = place.clone();
            thread::spawn(move || answer_one(&stream, &place));
        }
    }

    fn answer_one(mut stream: &std::net::TcpStream, place: &Path) {
        let wait_while = |is_so: &dyn Fn() -> bool| {
            while is_so() {
                thread::sleep(Duration::from_millis(10));
            }
        };
        let mut lines = BufReader::new(stream).lines().map_while(Result::ok);
        assert_eq!(lines.next().as_deref(), Some("secret"));
        let request = serde_json::from_str::<Value>(&lines.next().unwrap()).unwrap();
        let [hangs, refused, finished] =
            ["hangs", "refused", "finished"].map(|name| place.with_file_name(name));
        wait_while(&|| hangs.exists());
        let path = format!("Z:{}", place.to_string_lossy().replace('/', "\\"));
        let engine = fs::read_to_string(place.with_file_name("engine")).unwrap_or_default();
        let engine = engine.trim().parse::<u32>().ok();
        let stopped = place.with_file_name("stopped");
        let answer = match request["method"].as_str().unwrap() {
            "status" if place.with_file_name("busy").exists() => json!({ "result": {} }),
            "status" if fs::remove_file(&refused).is_ok() => {
                json!({ "result": { "processes": [{ "name": "edit", "pid": 1, "unix_pid": 1 }] } })
            }
            method @ ("open" | "status") => {
                if method == "open" {
                    assert_eq!(request["params"]["path"], path);
                    let changes = request["params"]["changes"].as_str().unwrap_or_default();
                    fs::write(place.with_file_name("came"), changes).unwrap();
                    wait_while(&|| refused.exists());
                    thread::sleep(Duration::from_millis(200));
                }
                json!({ "result": {
                    "signed_in": !place.with_file_name("signed-out").exists(),
                    "changed_at": 7,
                    "place": { "placeId": 0, "universeId": 0, "name": "Place1" },
                    "play": if stopped.exists() { "Stopped" } else { "Running(Solo)" },
                    "ended": "it took 9 GB",
                    "processes": [
                        { "name": "edit", "pid": 32, "unix_pid": engine },
                        { "name": "server", "pid": 36, "unix_pid": 7 },
                    ],
                } })
            }
            "capture" => {
                let path = request["params"]["path"].as_str().unwrap();
                let pixels = if request["params"]["on"] == "client" {
                    [9; 8]
                } else {
                    [7; 8]
                };
                let file = vinegar::linux_path(path).unwrap();
                let name = file.file_stem().unwrap().to_string_lossy();
                let frames = (0..request["params"]["frames"].as_u64().unwrap_or(0).min(5))
                    .map(|frame| file.with_file_name(format!("{name}-{frame:05}.png")));
                let files = match frames.collect::<Vec<_>>() {
                    frames if frames.is_empty() => vec![file.clone()],
                    frames => frames,
                };
                let _ = fs::remove_file(&finished);
                for (frame, file) in (0..).zip(files) {
                    // One without sound goes on until it is told to finish.
                    if frame == 4 && request["params"]["sound"] == false {
                        wait_while(&|| !finished.exists());
                    }
                    write_frame(&file, frame, &pixels);
                }
                if request["params"]["sound"] == true {
                    let sound = sound::tests::wav(&[[0.5, -0.5]; 480]);
                    let file = file.with_extension("wav");
                    fs::write(&file, sound).unwrap();
                    let written = fs::File::options().append(true).open(&file).unwrap();
                    written.set_modified(SystemTime::UNIX_EPOCH).unwrap();
                }
                let sound = path.replace(".png", ".wav");
                json!({ "result": { "sound": sound } })
            }
            method @ ("draw" | "finish") => {
                let drawn = format!("{method} {}", request["params"]);
                DRAWN.lock_recover().push(drawn);
                if method == "finish" {
                    fs::write(finished, "").unwrap();
                }
                json!({ "result": {} })
            }
            "adapter" => json!({ "result": { "name": "a card", "graphics_card": true } }),
            // As one whose ordinary Play does not take a copy.
            "prepare" if request["params"]["mode"] == "solo" => json!({ "result": {} }),
            "prepare" => {
                assert_eq!(request["params"]["mode"], "server");
                assert_eq!(request["params"]["clients"], 9);
                json!({ "result": { "testCopy": true } })
            }
            "publish" => {
                let asked = json!({ "live": false, "timeout": 60, "universeId": 5, "placeId": 6 });
                assert_eq!(request["params"], asked);
                json!({ "result": {} })
            }
            "stop" => {
                fs::write(stopped, "").unwrap();
                json!({ "result": {} })
            }
            "close" => {
                assert!(stopped.exists(), "the game had no time to save");
                json!({ "result": {} })
            }
            method => json!({ "error": { "message": format!("no {method} here") } }),
        };
        // One that hung is no longer listened to.
        let _ = writeln!(stream, "{answer}");
    }

    fn a_late_answer_names_a_new_process(session: &Session, home: &Path) {
        let [hangs, engine] = ["hangs", "engine"].map(|name| home.join(name));
        let own = fs::read(&engine).unwrap();
        fs::write(&engine, "5").unwrap();
        let answers = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            fs::remove_file(hangs).unwrap();
        });
        assert!(session.clone().view(5, false).is_ok());
        answers.join().unwrap();
        fs::write(engine, own).unwrap();
    }

    fn one_too_busy_to_answer_is_named_by_its_opening(
        home: &StandIn,
        start: impl Fn(&mut dyn FnMut(u32)) -> u32,
    ) {
        fs::write(home.0.join("busy"), "").unwrap();
        let mut told = None;
        let pid = start(&mut |pid| told = Some(pid));
        assert_eq!(told, Some(pid));
        crate::studio::input::terminate_studio_process(pid).unwrap();
    }

    fn the_engine_that_opened_the_place_is_the_one(
        home: &StandIn,
        start: impl Fn(&mut dyn FnMut(u32)) -> u32,
    ) {
        fs::write(home.0.join("refused"), "").unwrap();
        let mut told = Vec::new();
        let pid = start(&mut |pid| told.push(pid));
        assert_eq!(told, [1, pid]);
        let session = of(pid).unwrap();
        crate::studio::input::terminate_studio_process(pid).unwrap();
        session.forget();
    }

    fn one_that_was_left_half_open_is_not_opened_twice(
        sessions: &Path,
        place: &StudioReopenTarget,
        open: impl Fn() -> u32,
    ) -> u32 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let left = Session(sessions.join("1-9.json"));
        let ready = json!({ "port": port, "token": "secret", "pid": 1 });
        fs::write(&left.0, ready.to_string()).unwrap();
        fs::write(left.place_file(), serde_json::to_vec(place).unwrap()).unwrap();
        let asked = thread::spawn(move || {
            let says = [
                json!({ "result": { "preparing": "fetches" } }),
                json!({ "error": { "message": "no place is open" } }),
                json!({ "error": { "message": "no place is open" } }),
                json!({ "result": {} }),
            ];
            let asked = listener.incoming().flatten().zip(says);
            let asked = asked.map(|(stream, says)| {
                let request = BufReader::new(&stream).lines().nth(1).unwrap().unwrap();
                writeln!(&stream, "{says}").unwrap();
                serde_json::from_str::<Value>(&request).unwrap()["method"].take()
            });
            asked.take(4).collect::<Vec<_>>()
        });
        let engine = open();
        assert_eq!(
            asked.join().unwrap(),
            ["status", "status", "status", "close"]
        );
        assert!(!left.place_file().exists());
        fs::remove_file(&left.0).unwrap();
        assert_eq!(open(), engine, "a second one");
        engine
    }

    fn what_was_not_saved_comes_back_once(home: &StandIn, start: impl Fn(Option<&Path>) -> u32) {
        let sessions = home.0.join("sessions");
        let target = |name: &str| StudioReopenTarget {
            file: Some(home.0.join(name)),
            game_id: None,
            place_id: None,
        };
        let place = target("My Game.rbxl");
        let left = |place| left_in(&sessions, [], place);
        let copies = ["older.rbxl", "copy.rbxl"].map(|name| home.0.join(name));
        let closed = || {
            for (number, copy) in copies.iter().enumerate() {
                fs::write(copy, "").unwrap();
                let note = sessions.join(format!("{number}-1.json.recovered"));
                let place = engine_path(place.file.as_ref().unwrap());
                let said = json!({ "place": place, "copy": engine_path(copy) });
                fs::write(note, said.to_string()).unwrap();
                thread::sleep(Duration::from_millis(20));
            }
        };
        closed();
        let other = target("copy.rbxl");
        assert!(left(&other).tell(None).is_none());
        let told = left(&place).tell(None).unwrap();
        let named = told.find("/copy.rbxl").unwrap()..told.find("/older.rbxl").unwrap();
        assert!(told.starts_with("Nobody") && !named.is_empty(), "{told}");
        assert!(left(&place).tell(None).is_none());

        closed();
        fs::write(place.file.as_ref().unwrap(), "saved since").unwrap();
        assert_eq!(left(&place).changes(&place), None);
        closed();
        let back = left(&place).changes(&place);
        assert_eq!(back.as_ref(), Some(&copies[1]));
        let engine = start(back.as_deref());
        assert_eq!(
            fs::read_to_string(home.0.join("came")).unwrap(),
            engine_path(&copies[1])
        );
        let told = left(&place).tell(Some(engine)).unwrap();
        assert!(told.contains("came back") && !told.contains("/copy.rbxl"));
        let session = of(engine).unwrap();
        assert_eq!(session.opened_with().unwrap().1, copies[1]);
        crate::studio::input::terminate_studio_process(engine).unwrap();
        assert!(!session.closed_unused());
        fs::remove_file(&session.0).unwrap();
        assert!(session.closed_unused());
        fs::write(&session.0, json!({ "error": KILLED }).to_string()).unwrap();
        let killed = left(&place);
        let kept = killed.changes(&place).unwrap();
        assert!(kept.starts_with(&sessions) && kept.exists() && !copies[1].exists());
        assert!(killed.tell(None).unwrap().contains(KILLED));
    }

    fn draws_until_dropped(view: &View) {
        let gaps = [0, 3, 20, 40, 90].map(|gap| stays_after(Some(Duration::from_secs(gap))));
        assert_eq!((stays_after(None), gaps), (10, [10, 10, 40, 60, 10]));
        assert!(view.has_graphics_card().unwrap());
        view.load(5.0).unwrap();
        drop(view.draw(5.0).unwrap());
        let mut drawn = std::mem::take(&mut *DRAWN.lock_recover());
        drawn.sort_unstable();
        assert_eq!(
            drawn,
            [
                r#"draw {"linger":15.0,"on":"client","seconds":0.0}"#,
                r#"draw {"on":"client","seconds":0.0}"#,
                r#"draw {"on":"client","seconds":5.0}"#,
                r#"finish {"on":"client"}"#,
            ]
        );
    }

    fn films_what_it_shows_and_plays(view: &View) {
        let after = |frames| {
            let mut film = view.film(60.0, 1.0, true);
            let mut begun = None;
            for frame in 0..frames {
                let (picture, at) = film.next(true).unwrap().unwrap();
                assert_eq!(picture, (2, 1, vec![7; 8]));
                let drawn = Duration::from_millis(frame * 200);
                assert_eq!(at - *begun.get_or_insert(at), drawn);
            }
            film
        };
        let mut late = view.film(60.0, 1.0, true);
        while !late.left.sound().exists() {
            thread::sleep(Duration::from_millis(2));
        }
        fs::write(late.left.at(2), "one that takes long to read").unwrap();
        let (_, at) = late.newest().unwrap();
        assert_eq!(late.left.frame, 5);
        let heard = sound::qpc_now() - late.sound().unwrap()[0].qpc_ticks;
        let before = heard as f64 / sound::qpc_frequency() as f64 - at.elapsed().as_secs_f64();
        assert!((before - 0.8).abs() < 0.1, "{before}");
        let error = after(5).next(true).unwrap_err().to_string();
        assert!(error.contains("Play ended"), "{error}");
        let mut stopped = view.film(60.0, 1.0, false);
        assert!(stopped.next(true).unwrap().is_some());
        let rest = std::iter::from_fn(|| stopped.next(false).unwrap());
        assert_eq!(rest.count(), 4, "drawn before it was told to finish");
        let heard = after(2).sound().unwrap();
        assert_eq!(heard.iter().map(|packet| packet.frames).sum::<u32>(), 480);
        let sample = f32::from_le_bytes(heard[0].payload[..4].try_into().unwrap());
        assert!((sample - 0.5).abs() < 0.001, "{sample}");
    }

    fn a_server_that_has_ended_tells_how_it_closed(session: &Session, logs: &Path) {
        let log = |name: &str, second: u32, script: &str| {
            let raised = format!(
                "2026-12-28T03:21:{second:02}.977Z,28.977013,7158,6,Warning [FLog::CloseDataModel] onBoundCloseFunctionError - {script}:1: at the end\n"
            );
            fs::write(logs.join(name), raised).unwrap();
        };
        log("0_Studio_B_last.log", 40, "Old");
        let old = logs.join("0_Studio_B_last.log");
        let old = fs::File::options().append(true).open(old).unwrap();
        old.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        log("2_Studio_C_last.log", 47, "Bye");
        let began = SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_428_100);
        let closing = crate::studio::diagnosis::closing(Some(session), &HashSet::new(), began);
        let error =
            json!({ "level": "error", "message": "Bye:1: at the end", "where": "in BindToClose" });
        assert_eq!(closing.errors, [error]);
    }

    #[test]
    fn a_session_too_busy_to_connect_is_not_taken_for_dead() {
        let folder = crate::tests::support::temp_dir("headless-busy");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let session = Session(folder.join("1-1.json"));
        let ready = json!({ "port": port, "token": "secret", "pid": 1 });
        fs::write(&session.0, ready.to_string()).unwrap();
        let place = json!({ "placeId": 1, "universeId": 1 });
        session.note(&named_place(&place).unwrap()).unwrap();
        assert!(session.is_own() && session.place().is_some());
        let others = json!({ DAEMON: "another" }).to_string();
        fs::write(session.place_file(), others).unwrap();
        assert!(!session.is_own() && session.daemon().as_deref() == Some("another"));
        let short = Duration::from_millis(100);
        let ends = thread::spawn(|| listener.accept().map(|_| listener).unwrap());
        let ended = session.call("status", json!({}), START_LIMIT).unwrap_err();
        assert!(ended.to_string().contains("ended during"), "{ended}");
        let listener = ends.join().unwrap();
        let knocks = std::iter::from_fn(|| connect(port, short).ok());
        let knocks = knocks.take(9000).collect::<Vec<_>>();
        session.forget_dead();
        assert!(session.0.exists() && session.place_file().exists());
        let error = session.call("status", json!({}), short).unwrap_err();
        assert!(error.to_string().contains("did not answer"), "{error}");
        drop((knocks, listener));
        session.forget_dead();
        assert_eq!(session.failure().as_deref(), Some(KILLED));
    }

    fn nobody_waits_for_one_that_closes(session: &Session, pid: u32, place: &StudioReopenTarget) {
        static ENGINE: AtomicU32 = AtomicU32::new(0);
        ENGINE.store(pid, Relaxed);
        workflows::TEST_STUDIO_WINDOWS.set(Some(|| {
            vec![(ENGINE.load(Relaxed), PROGRAMS[0].to_owned(), None)]
        }));
        let windows = || {
            workflows::place_windows(
                Some(place),
                Path::new(""),
                "",
                &[],
                &workflows::studio_windows(),
            )
        };
        assert_eq!(windows(), (vec![pid], vec![]));
        assert!(!session.is_signed_out());
        assert_eq!(session.why_test_ended().as_deref(), Some("it took 9 GB"));
        session.expect_players(9).unwrap();
        session.expect_copy(Path::new("/copy"), Some(9)).unwrap();
        assert!(session.expect_copy(Path::new("/copy"), None).is_err());
        let signed_out = session.0.with_file_name("../signed-out");
        fs::write(&signed_out, "").unwrap();
        assert!(session.is_signed_out());
        fs::remove_file(&signed_out).unwrap();
        session.close().unwrap();
        fs::remove_file(&session.0).unwrap();
        assert_eq!(windows(), (vec![], vec![pid]), "it is closing");
        workflows::TEST_STUDIO_WINDOWS.set(None);
    }

    fn a_killed_program_leaves_its_last_copy(sessions: &Path, place: &StudioReopenTarget) {
        let killed = Session(sessions.join("5-5.json"));
        let recovery = sessions.join("AutoSaves");
        fs::create_dir(&recovery).unwrap();
        let ended = json!({ "error": KILLED, "recovery": recovery });
        let told = || {
            fs::write(killed.place_file(), serde_json::to_vec(place).unwrap()).unwrap();
            fs::write(&killed.0, ended.to_string()).unwrap();
            left_in(sessions, [], place)
        };
        for (name, holds) in [
            ("My Game_AutoRecovery_0.rbxl", "older"),
            ("My Game_AutoRecovery_1.rbxl", "last"),
            ("My Game_AutoRecovery_1_AutoRecovery_a12bcd.rbxl", "half"),
            ("My Game_AutoRecovery_2.rbxl", ""),
        ] {
            fs::write(recovery.join(name), holds).unwrap();
            thread::sleep(Duration::from_millis(20));
        }
        let kept = sessions.join("My Game 5-5.rbxl");
        fs::write(&killed.0, ended.to_string()).unwrap();
        let old = fs::File::options().append(true).open(&killed.0).unwrap();
        old.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        killed.forget_dead();
        assert!(killed.0.exists(), "nobody was told of the copy");
        let said = told().tell(None).unwrap();
        assert!(said.ends_with(&format!(
            "its program. Changes that were not saved are in {}.",
            kept.display()
        )));
        assert_eq!(fs::read_to_string(&kept).unwrap(), "last");
        assert!(!killed.0.exists());
        fs::write(place.file.as_ref().unwrap(), "saved since").unwrap();
        let said = told().tell(None).unwrap();
        assert!(said.ends_with(" its program, and what was not saved is lost."));
    }

    #[test]
    fn rodium_is_found_where_it_installs_itself_and_on_the_path() {
        let test =
            "studio::headless::tests::rodium_is_found_where_it_installs_itself_and_on_the_path";
        if !crate::tests::support::runs_in_its_own_process(test) {
            return;
        }
        let home = crate::tests::support::temp_dir("rodium-path");
        let of_user = "HOME USERPROFILE APPDATA LOCALAPPDATA XDG_DATA_HOME XDG_CONFIG_HOME";
        let on_path = home.join("bin");
        let folders = of_user.split(' ').map(|name| (name, &home));
        for (name, folder) in folders.chain([("PATH", &on_path)]) {
            // SAFETY: this process runs this test alone.
            unsafe { std::env::set_var(name, folder) };
        }
        let missing = program().unwrap_err().to_string();
        assert!(missing.contains("not installed here"), "{missing}");
        let [now, before] = installed().unwrap();
        let [name, older] = PROGRAMS;
        for program_file in [
            on_path.join(older),
            on_path.join(name),
            before.join(older),
            now.join(name),
        ] {
            fs::create_dir_all(program_file.parent().unwrap()).unwrap();
            fs::write(&program_file, "").unwrap();
            assert_eq!(program().unwrap(), program_file);
        }
    }

    #[test]
    fn a_place_opens_in_the_engine_and_is_found_by_its_process() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let ready = json!({ "port": port, "token": "secret", "pid": 1 });
        let tell = r#"f=$(printf %s "${2#Z:}" | tr '\\' /); printf %s"#;
        let engine = r#""${0%/*}/renium-engine.exe" -c 'for i in $(seq 300); do sleep 0.2; done' 3> "${0%/*}/Logs/1_Studio_A_last.log" 4> "${0%/*}/a copy.rbxl.lock" & echo $! > "${0%/*}/engine""#;
        let home = StandIn::new(
            "headless",
            PROGRAMS[0],
            &format!(r#"{engine}; {tell} '{ready}' > "$f.new"; mv "$f.new" "$f"; wait"#),
        );
        let place = home.0.join("My Game.rbxl");
        thread::spawn({
            let place = place.clone();
            move || answer(listener, place)
        });
        let target = |home: &StandIn, file: &str| StudioReopenTarget {
            file: Some(home.0.join(file)),
            game_id: None,
            place_id: None,
        };
        let start = |home: &StandIn, file: &str, started: &mut dyn FnMut(u32)| {
            let [program, plugin, sessions] =
                [PROGRAMS[0], "Renium.rbxm", "sessions"].map(|name| home.0.join(name));
            open_with(
                &program,
                &plugin,
                &sessions,
                &target(home, file),
                None,
                started,
            )
        };
        fs::create_dir(home.0.join("sessions")).unwrap();
        fs::create_dir(home.0.join("Logs")).unwrap();
        let of_a_film = fs::File::create(home.0.join("sessions/1-1.2-3-00001.png"));
        (of_a_film.unwrap().set_modified(SystemTime::UNIX_EPOCH)).unwrap();
        let mut told = None;
        let mut starts = |pid| told = Some((pid, vinegar::place_file(pid)));
        let pid = start(&home, "My Game.rbxl", &mut starts).unwrap();
        assert_eq!(told, Some((pid, Some(place))));
        let session = of(pid).unwrap();
        assert_eq!(session.save().unwrap_err().to_string(), "no save here");
        (session.publish(Some((5, 6)), false, Duration::from_secs(60))).unwrap();
        assert!(
            is_foreign("renium-engine.exe", pid),
            "of another home folder"
        );
        assert_eq!(session.tests(), [7]);
        a_server_that_has_ended_tells_how_it_closed(&session, &home.0.join("Logs"));
        assert_eq!(session.in_test(), Some(true));
        assert_eq!(session.changed_at(), Some(7));
        let hangs = home.0.join("hangs");
        fs::write(&hangs, "").unwrap();
        for limit in [STATUS_LIMIT * 2, STATUS_LIMIT / 2] {
            let asked = Instant::now();
            assert_eq!(session.tests(), [7]);
            assert!(asked.elapsed() < limit, "{:?}", asked.elapsed());
        }
        a_late_answer_names_a_new_process(&session, &home.0);
        for (client, tint) in [(false, 7), (true, 9)] {
            let view = session.clone().view(pid, client).unwrap();
            assert_eq!(view.picture(None).unwrap(), (2, 1, vec![tint; 8]));
            let shown = crate::studio::input::windowless(pid, client).unwrap();
            assert!(shown.unwrap().pid().is_err());
        }
        draws_until_dropped(&session.clone().view(pid, true).unwrap());
        films_what_it_shows_and_plays(&session.clone().view(pid, false).unwrap());
        assert!(
            session
                .title()
                .unwrap()
                .ends_with("/My Game.rbxl - Roblox Studio")
        );
        let place = fs::read(session.place_file()).unwrap();
        fs::remove_file(session.place_file()).unwrap();
        assert_eq!(session.title().unwrap(), "Place1 - Roblox Studio");
        fs::write(session.place_file(), place).unwrap();
        let left = fs::read_dir(home.0.join("sessions")).unwrap().flatten();
        let left = left.map(|file| file.file_name().into_string().unwrap());
        assert!(
            !left
                .into_iter()
                .any(|name| name.ends_with(".png") || name.ends_with(".wav"))
        );
        nobody_waits_for_one_that_closes(&session, pid, &target(&home, "My Game.rbxl"));
        crate::studio::input::terminate_studio_process(pid).unwrap();
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        crate::studio::input::terminate_studio_process(gone.id()).unwrap();
        assert!(of(std::process::id()).is_none());

        let engine = one_that_was_left_half_open_is_not_opened_twice(
            &home.0.join("sessions"),
            &target(&home, "My Game.rbxl"),
            || start(&home, "My Game.rbxl", &mut |_| ()).unwrap(),
        );
        let opened = of(engine).unwrap();
        crate::studio::input::terminate_studio_process(engine).unwrap();
        opened.forget();

        the_engine_that_opened_the_place_is_the_one(&home, |told| {
            start(&home, "My Game.rbxl", told).unwrap()
        });
        one_too_busy_to_answer_is_named_by_its_opening(&home, |told| {
            start(&home, "My Game.rbxl", told).unwrap()
        });

        for (script, says) in [
            (
                format!(r#"{tell} '{{"error":"nobody is signed in"}}' > "$f""#),
                "nobody is signed in",
            ),
            ("exit 1".to_owned(), "ended before it was ready"),
        ] {
            let home = StandIn::new("headless-fails", PROGRAMS[0], &script);
            let error = start(&home, "My Game.rbxl", &mut |_| ()).unwrap_err();
            assert!(error.to_string().contains(says), "{error}");
        }

        let sessions = home.0.join("sessions");
        let named = |name: &str| engine_path(&home.0.join(name));
        what_was_not_saved_comes_back_once(&home, |changes| {
            let [program, plugin] = [PROGRAMS[0], "Renium.rbxm"].map(|name| home.0.join(name));
            let place = target(&home, "My Game.rbxl");
            open_with(&program, &plugin, &sessions, &place, changes, |_| ()).unwrap()
        });

        a_killed_program_leaves_its_last_copy(&sessions, &target(&home, "My Game.rbxl"));

        let crashed = Session(sessions.join("1-1.json"));
        let place = serde_json::to_vec(&target(&home, "My Game.rbxl")).unwrap();
        fs::write(crashed.place_file(), place).unwrap();
        fs::write(&crashed.0, r#"{"error":"the engine ended (0xc0000005)"}"#).unwrap();
        crashed.forget_dead();
        let window = Session(sessions.join("77.json"));
        let said = json!({ "error": "stopped working.", "place": named("copy.rbxl") });
        fs::write(&window.0, said.to_string()).unwrap();
        fs::write(home.0.join("copy.rbxl"), "").unwrap();
        let told = |file: &str| crash_of(sessions_in(&sessions), &target(&home, file));
        assert_eq!(told("other.rbxl"), None);
        assert!(told("My Game.rbxl").unwrap().contains("(0xc0000005)"));
        assert!(told("copy.rbxl").unwrap().ends_with(" stopped working."));
        assert!(
            [&crashed.0, &crashed.place_file(), &window.0]
                .iter()
                .all(|file| !file.exists())
        );
    }
}
