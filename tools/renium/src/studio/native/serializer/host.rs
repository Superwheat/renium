//! The Windows Renium that Renium on Linux keeps in a Studio's Wine: it does
//! what `linux` passes on, and ends with that Studio or with who started it.
use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::os::windows::io::FromRawHandle;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_VM_READ, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetDesktopWindow;

use super::probes::NativeOperation;
use super::windows::{
    AttributeGuard, AudioTap, FilmHook, Heard, NativeProperty, NativePropertyBatch, NativeTerrain,
    PreparedPublishAs,
};
use super::wire::{self, GREETING, Parts, Problem};
use super::{
    GamepadAction, GamepadInitialState, GamepadSessionReady, GamepadStateReport, NativeCaptureRoot,
    NativeInput, PackageAction, PackageActionResult, PackageTarget, StudioActionOutcome,
};
use crate::app::profile;
use crate::daemon::memory;
use crate::editor::types::{EditorNativeBatch, EditorNativePlan, EditorNativeReplacement};
use crate::project::workflows::windows_launch;
use crate::studio::input::{Frame, Place};
use crate::studio::native::field_batch::{NativeField, NativePropertyPath};
use crate::studio::native::test_copy::Swap;
use crate::studio::{audio, film, fps, hang_box, sound};
use crate::system::LockRecover;

/// Where Wine keeps the address of its system calls in every process.
const SYSTEM_CALLS: usize = 0x7ffe_1000;
/// As much as the main thread has, where these calls run on Windows.
const STACK: usize = 8 * 1024 * 1024;

/// What a call answers: its value, packed, and the bytes that go beside it.
type Answer = Result<(Vec<u8>, Parts)>;

/// Whether this program runs in a Studio's Wine, for Renium on Linux.
pub(crate) fn serves() -> bool {
    std::env::args().nth(1).as_deref() == Some(wire::COMMAND)
}

/// Serves if this program was started for that.
pub(crate) fn asked() -> Option<Result<()>> {
    serves().then(|| serve(&std::env::args().nth(2).unwrap_or_default()))
}

/// Serves the Studio whose Wine library lies in `library` until its Studio
/// ends or nobody asks any more.
fn serve(library: &str) -> Result<()> {
    if std::env::args().nth(3).as_deref() == Some(wire::LOGS) {
        crate::app::output::log_everything();
    }
    // SAFETY: the two handles are this process's own, and what it prints by
    // itself goes to its log from here on.
    let (input, output) = unsafe {
        let streams = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE].map(|stream| GetStdHandle(stream));
        SetStdHandle(STD_OUTPUT_HANDLE, GetStdHandle(STD_ERROR_HANDLE));
        let [input, output] = streams.map(|stream| File::from_raw_handle(stream));
        (input, Mutex::new(output))
    };
    let classes = set_up_window_classes();
    let studio = studio_with(library).and_then(|pid| end_with(pid).map(|()| pid));
    let greeting = studio.as_ref().map(|_| ()).map_err(Problem::from);
    wire::send(
        &mut *output.lock_recover(),
        GREETING,
        &[&wire::encode(&greeting)?],
    )?;
    let Ok(pid) = studio else { return Ok(()) };
    start_other_threads(classes);
    let mut input = BufReader::with_capacity(1 << 16, input);
    let output = Arc::new(output);
    let mut lines = HashMap::<u32, mpsc::Sender<Parts>>::new();
    while let Some((line, parts)) = wire::receive(&mut input)? {
        if parts.is_empty() {
            lines.remove(&line);
            continue;
        }
        let requests = lines.entry(line).or_insert_with(|| {
            let (sender, requests) = mpsc::channel();
            let output = Arc::clone(&output);
            thread::Builder::new()
                .stack_size(STACK)
                .spawn(move || Desk::new(pid).answer_all(requests, line, &output))
                .expect("a thread starts");
            sender
        });
        let _ = requests.send(parts);
    }
    Ok(())
}

/// Wine sets up its window classes at a process's first window call and loads
/// a library for it. When that call comes from one thread while another loads
/// the launch guard, whose own libraries ask for the classes, the two wait for
/// each other for ever: so it comes before all others.
fn set_up_window_classes() -> thread::JoinHandle<usize> {
    thread::spawn(|| unsafe { GetDesktopWindow() } as usize)
}

fn start_other_threads(classes: thread::JoinHandle<usize>) {
    let _ = classes.join();
    crate::studio::input::watch_studio_windows();
    crate::daemon::release_freed_memory_when_idle();
    crate::start_worker_threads();
}

fn studio_with(library: &str) -> Result<u32> {
    let range = library.split_once('-').and_then(|(start, end)| {
        let address = |text| u64::from_str_radix(text, 16).ok();
        Some(address(start)?..address(end)?)
    });
    let range = range.context("The helper was started without its Studio")?;
    let started = Instant::now();
    loop {
        let found = crate::system::processes::running()?
            .into_iter()
            .filter(|process| process.is_studio())
            .find(|entry| system_calls(entry.pid).is_some_and(|address| range.contains(&address)));
        if let Some(studio) = found {
            return Ok(studio.pid);
        }
        anyhow::ensure!(
            started.elapsed() < Duration::from_secs(3),
            "Studio was not found among the programs of its Wine"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

fn system_calls(pid: u32) -> Option<u64> {
    let mut address = [0; 8];
    // SAFETY: the read stays within `address`, and the handle is closed.
    let read = unsafe {
        let process = OpenProcess(PROCESS_VM_READ, 0, pid);
        let read = ReadProcessMemory(
            process,
            SYSTEM_CALLS as _,
            address.as_mut_ptr().cast(),
            address.len(),
            std::ptr::null_mut(),
        );
        CloseHandle(process);
        read
    };
    (read != 0).then(|| u64::from_le_bytes(address))
}

/// Ends this process with Studio: whatever a call still waits for is gone.
/// While Studio runs, memory that is no longer used goes back to the system.
fn end_with(pid: u32) -> Result<()> {
    // SAFETY: the handle stays open for as long as the thread waits on it.
    let studio = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    anyhow::ensure!(!studio.is_null(), "Studio has ended");
    let studio = studio as usize;
    let process = crate::studio::ending::Process::of(pid);
    thread::spawn(move || {
        while unsafe { WaitForSingleObject(studio as _, 1000) } == WAIT_TIMEOUT {
            memory::release_when_idle();
        }
        if let Some(code) = process.code() {
            eprintln!("{}{code}", wire::ENDED);
        }
        hang_box::close_left(pid);
        std::process::exit(0);
    });
    Ok(())
}

fn watch_auto_recovery_dialog(pid: u32) -> Result<()> {
    crate::studio::input::answer_start_of(pid);
    Ok(())
}

fn hang_box(pid: u32, stop: bool) -> Result<bool> {
    Ok(hang_box::stands(pid, stop))
}

fn probe_studio_file(_: u32, studio: &Path, operation: NativeOperation) -> Result<Value> {
    super::windows::probe_file(studio, operation)
}

fn studio_file_build(_: u32, studio: &Path) -> Result<u32> {
    super::windows::file_build_number(studio)
}

fn evidence(pid: u32) -> Result<Value> {
    Ok(super::probes::cached(pid))
}

/// What was played, with its time in nanoseconds from now.
fn drain(tap: &mut AudioTap) -> Answer {
    let mut packets = Vec::new();
    tap.drain(&mut packets);
    let (now, second) = (sound::qpc_now(), sound::qpc_frequency() as f64);
    for packet in &mut packets {
        packet.qpc_ticks = ((packet.qpc_ticks - now) as f64 * 1e9 / second) as i64;
    }
    said(&(tap.state(), packets))
}

type Played = std::result::Result<GamepadStateReport, (usize, Problem)>;

fn register_history(pid: u32, title: &str, token: &str) -> Result<()> {
    super::windows::register_history(pid, title, token)?;
    super::finish_register_history(pid, token, false, Ok(())).map(drop)
}

fn play_gamepad(pid: u32, runtime: &str, actions: &[(usize, GamepadAction)]) -> Result<Played> {
    let played = super::execute_gamepad_actions(pid, runtime, actions);
    Ok(played.map_err(|(step, error)| (step, Problem::from(&error))))
}

fn prune_gamepads(_: u32, active: &[String]) -> Result<()> {
    super::prune_gamepad_sessions(active);
    Ok(())
}

fn disconnect_gamepads(_: u32, runtimes: &[String]) -> Result<()> {
    super::disconnect_gamepad_runtimes(runtimes);
    Ok(())
}

fn release_inputs(_: u32, runtime: &str) -> Result<()> {
    super::release_native_inputs(runtime);
    Ok(())
}

fn said(value: &impl Serialize) -> Answer {
    beside(value, Vec::new())
}

fn beside(value: &impl Serialize, blobs: Parts) -> Answer {
    Ok((wire::encode(&Ok::<_, Problem>(value))?, blobs))
}

/// What a call takes, and what the helper holds it in while it runs.
trait Passed<'a>: Serialize {
    type Held: DeserializeOwned;
    fn lend(held: &'a Self::Held) -> Self;
}

macro_rules! passed_by_value {
    ($($kind:ty),*) => {$(
        impl Passed<'_> for $kind {
            type Held = Self;
            fn lend(held: &Self) -> Self {
                *held
            }
        }
    )*};
}
passed_by_value!(
    bool,
    [f64; 2],
    u8,
    u16,
    i32,
    i64,
    Option<u32>,
    Option<i64>,
    Duration,
    NativeOperation,
    PackageAction,
    super::Weaken
);

macro_rules! passed_by_reference {
    ($($kind:ty => $held:ty),*) => {$(
        impl<'a> Passed<'a> for &'a $kind {
            type Held = $held;
            fn lend(held: &'a $held) -> Self {
                held
            }
        }
    )*};
}
passed_by_reference!(
    str => String,
    [Swap] => Vec<Swap>,
    Path => PathBuf,
    [String] => Vec<String>,
    NativeInput => NativeInput,
    [usize] => Vec<usize>,
    [(usize, GamepadAction)] => Vec<(usize, GamepadAction)>,
    GamepadInitialState => GamepadInitialState,
    Value => Value,
    PackageTarget => PackageTarget
);

macro_rules! answered_plainly {
    ($($name:ident($($argument:ident: $kind:ty),*) -> $answer:ty = $($windows:ident)::+;)*) => {
        fn plainly(pid: u32, name: &str, arguments: &[u8]) -> Answer {
            match name {
                $(stringify!($name) => {
                    let ($($argument,)*): ($(<$kind as Passed<'_>>::Held,)*) =
                        wire::decode(arguments)?;
                    let answer: $answer =
                        $($windows)::+(pid, $(<$kind as Passed<'_>>::lend(&$argument)),*)?;
                    said(&answer)
                })*
                _ => anyhow::bail!("The Renium in Studio's Wine does not know `{name}`"),
            }
        }
    };
}
wire::calls!(answered_plainly);

/// What was prepared on a line and stays until it is dropped there.
enum Kept {
    Property(Box<NativeProperty>),
    Terrain(Box<NativeTerrain>),
    Batch(Box<NativePropertyBatch>),
    Guard(Box<AttributeGuard>),
    Publish(Box<PreparedPublishAs>),
    Fps(Box<fps::platform::Backend>),
    Audio(Box<audio::platform::Backend>),
    Tap(Box<AudioTap>),
    Heard(#[allow(dead_code)] Heard),
    Mouse(#[allow(dead_code)] crate::studio::game_mouse::Held),
    Film(#[allow(dead_code)] Box<(FilmHook, film::Opened)>),
}

struct Desk {
    pid: u32,
    kept: HashMap<u32, Kept>,
}

macro_rules! held {
    ($($name:ident -> $kind:ident, $type:ty;)*) => {$(
        fn $name(&mut self, id: u32) -> Result<&mut $type> {
            match self.kept.get_mut(&id) {
                Some(Kept::$kind(kept)) => Ok(kept),
                _ => anyhow::bail!("Nothing was prepared for this call"),
            }
        }
    )*};
}

impl Desk {
    fn new(pid: u32) -> Self {
        Self {
            pid,
            kept: HashMap::new(),
        }
    }

    held! {
        property -> Property, NativeProperty;
        terrain -> Terrain, NativeTerrain;
        batch -> Batch, NativePropertyBatch;
        guard -> Guard, AttributeGuard;
        fps -> Fps, fps::platform::Backend;
        audio -> Audio, audio::platform::Backend;
        tap -> Tap, AudioTap;
    }

    fn answer_all(mut self, requests: mpsc::Receiver<Parts>, line: u32, output: &Mutex<File>) {
        for parts in requests {
            let started = Instant::now();
            let request = profile::request(started);
            if self.answer_one(parts, line, output).is_err() {
                return;
            }
            if let Some(profile) = profile::report("helper", started) {
                for step in profile.lines() {
                    eprintln!("[renium] {step}");
                }
            }
            drop(request);
            if started.elapsed() >= memory::HEAVY_REQUEST {
                memory::after_background_work();
            }
        }
    }

    fn answer_one(&mut self, mut parts: Parts, line: u32, output: &Mutex<File>) -> Result<()> {
        let blobs = parts.split_off(2.min(parts.len()));
        let [name, arguments] = [0, 1].map(|part| parts.get(part).map_or(&[][..], Vec::as_slice));
        let name = String::from_utf8_lossy(name);
        if name == "drop" {
            if let Ok(id) = wire::decode(arguments) {
                self.kept.remove(&id);
            }
            return Ok(());
        }
        let answer = catch_unwind(AssertUnwindSafe(|| self.answer(&name, arguments, blobs)));
        let answer = answer.unwrap_or_else(|_| {
            Err(anyhow::anyhow!(
                "Renium failed in Studio's Wine at `{name}`"
            ))
        });
        let (said, blobs) = answer.unwrap_or_else(|error| {
            let problem = Err::<(), _>(Problem::from(&error));
            (wire::encode(&problem).unwrap_or_default(), Vec::new())
        });
        let mut answer = vec![said.as_slice()];
        answer.extend(blobs.iter().map(Vec::as_slice));
        wire::send(&mut *output.lock_recover(), line, &answer)?;
        Ok(())
    }

    fn answer(&mut self, name: &str, arguments: &[u8], blobs: Parts) -> Answer {
        match name.split_once('.').map_or(name, |(kind, _)| kind) {
            "property" => self.answer_property(name, arguments),
            "terrain" => self.answer_terrain(name, arguments, &blobs),
            "batch" => self.answer_batch(name, arguments),
            "guard" | "publish" => self.answer_studio(name, arguments),
            "fps" | "audio" | "tap" | "heard" => self.answer_control(name, arguments),
            "mouse" => {
                let (id, starts) = wire::decode(arguments)?;
                let held = windows_launch::hold_mouse(self.pid, starts)?;
                let answer = said(&held.told);
                self.kept.insert(id, Kept::Mouse(held));
                answer
            }
            "film" => self.answer_film(arguments),
            _ => answer_bytes(self.pid, name, arguments, &blobs)
                .unwrap_or_else(|| plainly(self.pid, name, arguments)),
        }
    }

    fn keep_property(&mut self, id: u32, property: NativeProperty) -> Answer {
        let answer = said(&(&property.class_name, &property.instance_id));
        self.kept.insert(id, Kept::Property(property.into()));
        answer
    }

    fn keep_terrain(&mut self, id: u32, terrain: NativeTerrain) -> Answer {
        let answer = said(&terrain.fingerprint());
        self.kept.insert(id, Kept::Terrain(terrain.into()));
        answer
    }

    fn answer_property(&mut self, name: &str, arguments: &[u8]) -> Answer {
        let pid = self.pid;
        match name {
            "property" => {
                type Asked = (String, Vec<String>, Vec<usize>, String, Duration);
                let (id, (title, segments, ordinals, property, timeout)) =
                    wire::decode::<(u32, Asked)>(arguments)?;
                let property =
                    super::prepare_property(pid, &title, &segments, &ordinals, &property, timeout)?;
                self.keep_property(id, property)
            }
            "property.function" => {
                let (id, (title, name, arguments)) =
                    wire::decode::<(u32, (String, String, Vec<Value>))>(arguments)?;
                said(&(self.property(id)?).prepare_function(pid, &title, &name, &arguments)?)
            }
            "property.call" => {
                let (id, timeout) = wire::decode(arguments)?;
                said(&self.property(id)?.call_function_answer(timeout)?)
            }
            "property.write" => {
                let (id, text) = wire::decode::<(u32, String)>(arguments)?;
                said(&self.property(id)?.write(&text)?)
            }
            _ => {
                let (id, ()) = wire::decode(arguments)?;
                let property = self.property(id)?;
                match name {
                    "property.writable" => said(&property.ensure_writable()?),
                    "property.remaining" => said(&property.remaining()?),
                    _ => said(&property.read()?),
                }
            }
        }
    }

    fn answer_terrain(&mut self, name: &str, arguments: &[u8], blobs: &[Vec<u8>]) -> Answer {
        let text = |arguments| wire::decode::<(u32, String)>(arguments);
        let id = match name {
            "terrain" => {
                type Asked = (String, Vec<String>, Vec<usize>, Duration);
                let (id, (title, path, ordinals, timeout)) =
                    wire::decode::<(u32, Asked)>(arguments)?;
                let terrain = super::prepare_terrain(self.pid, &title, &path, &ordinals, timeout)?;
                return self.keep_terrain(id, terrain);
            }
            "terrain.expect" => {
                let (id, encoded) = text(arguments)?;
                self.terrain(id)?.expect(&encoded)?;
                id
            }
            "terrain.lock" => {
                let (id, token) = text(arguments)?;
                self.terrain(id)?.lock_baseline(&token)?;
                id
            }
            _ => {
                let (id, (token, has_smooth, has_physics, cleared)) =
                    wire::decode::<(u32, (String, bool, bool, bool))>(arguments)?;
                let mut grids = blobs.iter().map(Vec::as_slice);
                let mut grid = |has: bool| has.then(|| grids.next()).flatten();
                let (smooth, physics) = (grid(has_smooth), grid(has_physics));
                let terrain = self.terrain(id)?;
                let written = if cleared {
                    terrain.write_after_clear(&token, smooth, physics)?
                } else {
                    terrain.write(&token, smooth, physics)?
                };
                return said(&(written, terrain.fingerprint()));
            }
        };
        said(&self.terrain(id)?.fingerprint())
    }

    fn answer_batch(&mut self, name: &str, arguments: &[u8]) -> Answer {
        match name {
            "batch" => {
                type Asked = (String, Vec<(Vec<String>, Vec<usize>)>, Duration);
                let (id, (title, paths, timeout)) = wire::decode::<(u32, Asked)>(arguments)?;
                let paths = paths
                    .iter()
                    .map(|(segments, ordinals)| NativePropertyPath { segments, ordinals });
                let paths = paths.collect::<Vec<_>>();
                let batch = NativePropertyBatch::new(self.pid, &title, &paths, timeout)?;
                self.kept.insert(id, Kept::Batch(batch.into()));
                said(&())
            }
            "batch.terrain" => {
                let (id, (batch, index, title, timeout)) =
                    wire::decode::<(u32, (u32, usize, String, Duration))>(arguments)?;
                let terrain = self.batch(batch)?.prepare_terrain(index, &title, timeout)?;
                self.keep_terrain(id, terrain)
            }
            "batch.history" => {
                let (id, (title, token, terrain)) =
                    wire::decode::<(u32, (String, String, bool))>(arguments)?;
                let pid = self.pid;
                said(&(self.batch(id)?).register_history_token(pid, &title, &token, terrain)?)
            }
            _ => {
                let (id, (fields, recording, timeout)) =
                    wire::decode::<(u32, (Vec<NativeField>, Option<&str>, Duration))>(arguments)?;
                let values = (self.batch(id)?)
                    .run_fields(&fields, recording, timeout)?
                    .into_iter();
                let values = values.map(|value| value.map_err(|error| Problem::from(&error)));
                said(&values.collect::<Vec<_>>())
            }
        }
    }

    fn answer_control(&mut self, name: &str, arguments: &[u8]) -> Answer {
        use fps::FpsBackend;
        match name {
            "fps.step" => {
                let (id, action) = wire::decode(arguments)?;
                return said(&self.fps(id)?.step(action)?);
            }
            "audio.step" => {
                let (id, action) = wire::decode(arguments)?;
                return said(&self.audio(id)?.step(action)?);
            }
            _ => {}
        }
        let (id, ()) = wire::decode(arguments)?;
        let kept = match name {
            "tap.drain" => return drain(self.tap(id)?),
            "tap.stop" => {
                self.tap(id)?.stop();
                return said(&());
            }
            "tap" => {
                let tap = AudioTap::start(self.pid)?;
                let answer = said(&tap.state());
                self.kept.insert(id, Kept::Tap(Box::new(tap)));
                return answer;
            }
            "heard" => Kept::Heard(super::hear(self.pid)?),
            "fps" => Kept::Fps(fps::platform::Backend::new(self.pid)?.into()),
            _ => {
                let folder = crate::app::update::user_data_dir()?.join("studio-audio");
                std::fs::create_dir_all(&folder)?;
                Kept::Audio(audio::platform::Backend::new(self.pid, &folder)?.into())
            }
        };
        self.kept.insert(id, kept);
        said(&())
    }

    fn answer_film(&mut self, arguments: &[u8]) -> Answer {
        let (id, (name, kind, fps)) = wire::decode::<(u32, (String, film::Kind, f64))>(arguments)?;
        let memory = film::Opened::new(&name)?;
        let (hook, answer) = match kind {
            film::Kind::Film => {
                let (hook, clock) = FilmHook::start(self.pid, &memory.name, fps)?;
                (hook, said(&(clock.ticks, clock.a_second)))
            }
            _ => (FilmHook::single(self.pid, &memory.name, kind)?, said(&())),
        };
        self.kept.insert(id, Kept::Film(Box::new((hook, memory))));
        answer
    }

    fn answer_studio(&mut self, name: &str, arguments: &[u8]) -> Answer {
        match name {
            "guard" => {
                type Asked = (String, Vec<String>, Option<Vec<String>>);
                let (id, (title, services, relay)) = wire::decode::<(u32, Asked)>(arguments)?;
                let guard = match relay {
                    None => super::begin_attribute_guard(self.pid, &title, &services),
                    Some(path) => super::begin_attribute_relay(self.pid, &title, &services, &path),
                };
                self.kept.insert(id, Kept::Guard(guard?.into()));
                said(&())
            }
            "guard.finish" => {
                let (id, ()) = wire::decode(arguments)?;
                said(&self.guard(id)?.finish()?)
            }
            "publish" => {
                let (id, (title, universe, place, is_publish)) =
                    wire::decode::<(u32, (String, i64, i64, bool))>(arguments)?;
                let prepared =
                    super::prepare_publish_as(self.pid, &title, universe, place, is_publish)?;
                let answer = said(&prepared.window_title);
                self.kept.insert(id, Kept::Publish(prepared.into()));
                answer
            }
            _ => {
                let (id, ()) = wire::decode(arguments)?;
                let Some(Kept::Publish(prepared)) = self.kept.remove(&id) else {
                    anyhow::bail!("No publish was prepared")
                };
                said(&prepared.publish()?)
            }
        }
    }
}

fn decoded<T: DeserializeOwned>(arguments: &[u8]) -> Result<T> {
    wire::decode(arguments)
}

/// The calls that take or give bytes of their own.
fn answer_bytes(pid: u32, name: &str, arguments: &[u8], blobs: &[Vec<u8>]) -> Option<Answer> {
    let body = blobs.first().map_or(&[][..], Vec::as_slice);
    Some(match name {
        "studio_post" => {
            decoded(arguments).and_then(|(url, content_type, declared): (String, String, Value)| {
                said(&super::studio_post(
                    pid,
                    "",
                    (&url, &content_type),
                    body,
                    &declared,
                )?)
            })
        }
        "write_snapshot" => write_snapshot(pid, arguments),
        "capture_live_services" => capture_services(pid, arguments),
        "capture_live_instances" => capture_instances(pid, arguments),
        "read_service_payload" => read_service_payload(pid, arguments, body),
        _ => return None,
    })
}

fn write_snapshot(pid: u32, arguments: &[u8]) -> Answer {
    let (title, service, file) = decoded::<(String, Option<String>, String)>(arguments)?;
    let output = std::env::current_exe()?.with_file_name(file);
    said(&match service {
        None => super::write_live_place(pid, &title, &output)?,
        Some(service) => super::write_live_service(pid, &title, &service, &output)?,
    })
}

fn capture_services(pid: u32, arguments: &[u8]) -> Answer {
    let (title, services, timeout) = decoded::<(String, Vec<String>, Duration)>(arguments)?;
    let capture = super::capture_live_services(pid, &title, &services, timeout)?;
    beside(&capture.attempts, vec![capture.bytes, capture.identities])
}

fn capture_instances(pid: u32, arguments: &[u8]) -> Answer {
    type Root = (Vec<String>, Vec<usize>, String);
    let (title, roots, timeout) = decoded::<(String, Vec<Root>, Duration)>(arguments)?;
    let roots = roots.iter().map(
        |(segments, ordinals, expected_debug_id)| NativeCaptureRoot {
            segments,
            ordinals,
            expected_debug_id,
        },
    );
    let roots = roots.collect::<Vec<_>>();
    let capture = super::capture_live_instances(pid, &title, &roots, timeout)?;
    beside(&capture.identities, vec![capture.bytes])
}

fn read_service_payload(pid: u32, arguments: &[u8], payload: &[u8]) -> Answer {
    type Asked = (
        String,
        EditorNativePlan,
        Vec<std::ops::Range<usize>>,
        Value,
        Duration,
    );
    let (title, plan, batches, held, timeout) = decoded::<Asked>(arguments)?;
    let batches = batches.into_iter().map(|bytes| EditorNativeBatch { bytes });
    let replacement = EditorNativeReplacement {
        plan,
        batches: batches.collect(),
    };
    let mut invoked = false;
    let receipt = super::read_service_payload(
        pid,
        &title,
        payload,
        &replacement,
        &held,
        timeout,
        &mut invoked,
    );
    let mut created = Vec::new();
    let receipt = receipt
        .map_err(|error| Problem::from(&error))
        .map(|mut receipt| {
            created = std::mem::take(&mut receipt.created);
            receipt
        });
    beside(&(invoked, receipt), vec![created])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::{is_wine, runs_in_its_own_process};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

    /// The Studio has ended, so each call fails once what came with it is read.
    #[test]
    fn what_renium_on_linux_asks_is_read() {
        if !runs_in_its_own_process(
            "studio::native::serializer::host::tests::what_renium_on_linux_asks_is_read",
        ) {
            return;
        }
        let mut desk = Desk::new(4_000_000_012);
        for (name, arguments, bytes) in wire::ASKED {
            // The first is for a whole line, the second makes a folder of the user's.
            if ["drop", "audio"].contains(name) {
                continue;
            }
            let arguments = serde_json::from_str::<Value>(arguments).unwrap();
            let arguments = wire::encode(&arguments).unwrap();
            let Err(error) = desk.answer(name, &arguments, vec![Vec::new(); *bytes]) else {
                continue;
            };
            let error = format!("{error:#}");
            for unread in ["Could not read a native request", "does not know"] {
                assert!(!error.contains(unread), "{name}: {error}");
            }
        }
    }

    /// Without `set_up_window_classes` many of these starts stand still.
    #[test]
    fn the_helper_loads_the_launch_guard_while_its_threads_ask_for_windows() {
        let is_this_one = || {
            runs_in_its_own_process(
                "studio::native::serializer::host::tests::the_helper_loads_the_launch_guard_while_its_threads_ask_for_windows",
            )
        };
        if !is_wine() {
            return;
        }
        if !is_this_one() {
            return thread::scope(|starts| {
                for _ in 0..6 {
                    starts.spawn(|| (0..4).for_each(|_| assert!(!is_this_one())));
                }
            });
        }
        thread::spawn(|| {
            thread::sleep(Duration::from_secs(30));
            // SAFETY: this process's own. An ordinary end waits for the same lock.
            unsafe { TerminateProcess(GetCurrentProcess(), 1) }
        });
        let guard = windows_launch::launch_module_path_for(None).unwrap();
        start_other_threads(set_up_window_classes());
        let window = thread::spawn(|| unsafe { GetDesktopWindow() } as usize);
        for _ in 0..6 {
            drop(windows_launch::LaunchModule::at(&guard).unwrap());
        }
        window.join().unwrap();
    }
}
