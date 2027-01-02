use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};

use rayon_core::Chosen;
use serde_json::json;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance,
};

pub(crate) fn settings_document(instances: Vec<SettingsBytecodeInstance>) -> SettingsBytecode {
    SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances,
    }
}

pub(crate) fn settings_instance(
    settings_id: impl Into<String>,
    name: impl Into<String>,
    class_name: impl Into<String>,
    parent_index: Option<usize>,
) -> SettingsBytecodeInstance {
    SettingsBytecodeInstance::new(
        settings_id.into(),
        name.into(),
        class_name.into(),
        parent_index,
    )
}

/// The folder of this crate: the one cargo names, or the one it was compiled
/// in. A test program built on another system names that one without the drive
/// Windows reads it from.
pub(crate) fn source_dir() -> PathBuf {
    std::path::absolute(named_by("CARGO_MANIFEST_DIR", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// What build.rs made for this crate or its tests, in the folder it made it in,
/// or in `OUT_DIR` where the tests run on another machine.
pub(crate) fn built(name: &str) -> PathBuf {
    named_by("OUT_DIR", env!("OUT_DIR")).join(name)
}

/// A program build.rs made of `native/tests`.
pub(crate) fn native_test(name: &str) -> std::process::Command {
    let program = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    crate::system::tools::hidden_command(built(&program))
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn native_test_passes(name: &str) {
    let output = native_test(name)
        .output()
        .unwrap_or_else(|error| panic!("run {name}: {error}"));
    assert!(
        output.status.success(),
        "{name} failed with {:?}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn named_by(variable: &str, compiled_in: &str) -> PathBuf {
    std::env::var_os(variable).map_or_else(|| compiled_in.into(), PathBuf::from)
}

/// Both ends of a new connection within this computer.
pub(crate) fn tcp_pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let served = accept_from(&listener, &client);
    (client, served)
}

/// The listener's end of the connection of `client`. A client of another
/// program that still tries the port's last owner can come before it.
fn accept_from(listener: &TcpListener, client: &TcpStream) -> TcpStream {
    let own = client.local_addr().unwrap();
    loop {
        let (served, from) = listener.accept().unwrap();
        if from == own {
            return served;
        }
    }
}

#[test]
fn a_stranger_is_not_taken_for_the_test_s_own_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let [mut stranger, mut client] =
        [(); 2].map(|()| TcpStream::connect(listener.local_addr().unwrap()).unwrap());
    stranger.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    client.write_all(b"ours").unwrap();
    let mut received = [0; 4];
    let mut served = accept_from(&listener, &client);
    served.read_exact(&mut received).unwrap();
    assert_eq!(&received, b"ours");
}

/// The folders a test made, which go when its thread ends.
struct Made(RefCell<Vec<PathBuf>>);

/// Folders that are gone, whose projects this process still knows.
static GONE: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

impl Made {
    fn remove(&self) {
        for folder in self.0.take() {
            let known = crate::system::files::canonical_path(&folder);
            let _ = fs::remove_dir_all(&folder);
            let known = known.map(crate::system::files::strip_extended_prefix);
            GONE.lock().unwrap().push(known.unwrap_or(folder));
        }
    }
}

/// Every look for the project of a file goes through all that are known: with
/// those of a thousand tests each took longer than what was tested.
fn forget_gone_projects() {
    let gone = std::mem::take(&mut *GONE.lock().unwrap());
    for folder in gone {
        crate::project::config::remove_cached_script_naming(&folder);
    }
}

impl Drop for Made {
    /// Waits for no other thread: on Windows none can start or end meanwhile.
    fn drop(&mut self) {
        self.remove();
    }
}

thread_local! {
    static MADE: Made = const { Made(RefCell::new(Vec::new())) };
}

pub(crate) fn temp_dir(tag: &str) -> PathBuf {
    new_dir_in(&std::env::temp_dir(), tag)
}

/// `temp_dir` for a program that the test starts: nothing may be started from
/// some temporary folders.
#[cfg(unix)]
pub(crate) fn program_dir(tag: &str) -> PathBuf {
    new_dir_in(std::env::current_exe().unwrap().parent().unwrap(), tag)
}

fn new_dir_in(folder: &Path, tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    forget_gone_projects();
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = folder.join(format!("renium-test-{tag}-{timestamp}-{sequence}"));
    fs::create_dir_all(&path).unwrap();
    MADE.with(|made| made.0.borrow_mut().push(path.clone()));
    crate::system::files::canonical_path(&path)
        .map(crate::system::files::strip_extended_prefix)
        .unwrap_or(path)
}

/// A process that outlives the test unless something stops it.
pub(crate) fn sleeper() -> std::process::Child {
    let mut command = if cfg!(windows) {
        let mut command = crate::system::tools::hidden_command("ping");
        command.args(["-n", "60", "127.0.0.1"]);
        command
    } else {
        let mut command = crate::system::tools::hidden_command("sleep");
        command.arg("60");
        command
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

/// An empty project whose stores already have their place below `instances`.
pub(crate) fn project_dir(tag: &str) -> PathBuf {
    let path = temp_dir(tag);
    let project = path.join("renium.project.jsonc");
    fs::create_dir_all(path.join("instances")).unwrap();
    fs::write(&project, r#"{"schemaVersion":1}"#).unwrap();
    crate::project::config::load_project(Some(&project), None).unwrap();
    path
}

/// The generator the simulations draw from: one seed gives the same run on
/// every machine.
pub(crate) struct SimRng(pub(crate) u64);

impl SimRng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    pub(crate) fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    pub(crate) fn pick<T: Clone>(&mut self, items: &[T]) -> Option<T> {
        (!items.is_empty()).then(|| items[self.below(items.len())].clone())
    }

    pub(crate) fn shuffle<T>(&mut self, items: &mut [T]) {
        for index in (1..items.len()).rev() {
            items.swap(index, self.below(index + 1));
        }
    }
}

/// Runs a simulation once per seed and fails with every seed that did not
/// hold. `RENIUM_SIM_SEEDS=N` runs N seeds instead of `default_seeds`,
/// `RENIUM_SIM_FIRST=S` starts at seed S, and `RENIUM_SIM_SEED=S` replays one
/// seed and prints its steps; `RENIUM_SIM_SEED=S,T` runs those, and prints them
/// with `RENIUM_SIM_DUMP`. `RENIUM_SIM_PART` as `part_of` has it.
/// Gives the number of seeds it ran. One that does not end stops the tests.
pub(crate) fn run_seeds(
    default_seeds: u64,
    run: impl Fn(u64, &mut Vec<String>) -> Result<(), String> + Sync,
) -> u64 {
    run_seeds_and(default_seeds, &[], run)
}

/// `RENIUM_SIM_PART=I-N` leaves a test every Nth of its seeds or cases from the
/// Ith on, so N processes share them.
fn part_of<T>(all: Vec<T>) -> Vec<T> {
    if let Ok(part) = std::env::var("RENIUM_SIM_PART") {
        let (at, of) = part.split_once('-').expect("RENIUM_SIM_PART is I-N");
        return every(at.parse().unwrap(), of.parse().unwrap(), all);
    }
    all
}

fn every<T>(at: usize, of: usize, all: Vec<T>) -> Vec<T> {
    assert!(at < of, "there is no part {at} of {of}");
    all.into_iter().skip(at).step_by(of).collect()
}

/// `RENIUM_SIM_TOLD=FILE` gets a line of each test that ran `count` of `all` seeds
/// or cases, with the seconds they took one after another: whoever shares them
/// out adds them up.
fn tell_part(count: usize, all: usize, took: std::time::Duration) {
    if let Some(file) = std::env::var_os("RENIUM_SIM_TOLD") {
        let test = std::thread::current();
        let (test, took) = (test.name().unwrap_or("main"), took.as_secs_f64());
        let line = format!("{test} {count} of {all} in {took:.1}\n");
        let file = fs::File::options().create(true).append(true).open(file);
        file.unwrap().write_all(line.as_bytes()).unwrap();
    }
}

#[test]
fn the_parts_of_a_test_have_each_of_its_cases_once() {
    for count in 0..20 {
        for of in 1..8 {
            let parts = (0..of).flat_map(|at| every(at, of, (0..count).collect()));
            let mut parts = parts.collect::<Vec<_>>();
            parts.sort_unstable();
            assert_eq!(parts, (0..count).collect::<Vec<_>>(), "{of} parts");
        }
    }
}

/// What a seed that fails says: with `RENIUM_SIM_DUMP` also where the error
/// came from, as `RUST_LIB_BACKTRACE=1` has it.
pub(crate) fn told(error: &anyhow::Error) -> String {
    match std::env::var_os("RENIUM_SIM_DUMP") {
        Some(_) => format!("{error:?}"),
        None => format!("{error:#}"),
    }
}

/// `run_seeds`, by default with the seeds `named`, which failed before and lie
/// behind `default_seeds`.
pub(crate) fn run_seeds_and(
    default_seeds: u64,
    named: &[u64],
    run: impl Fn(u64, &mut Vec<String>) -> Result<(), String> + Sync,
) -> u64 {
    let number = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
    };
    let asked = number("RENIUM_SIM_SEEDS");
    let seeds = match std::env::var("RENIUM_SIM_SEED") {
        Ok(chosen) => chosen
            .split(',')
            .map(|seed| seed.parse().expect("RENIUM_SIM_SEED names seeds"))
            .collect::<Vec<u64>>(),
        Err(_) => {
            let first = number("RENIUM_SIM_FIRST").unwrap_or(0);
            let named = if asked.is_some() { &[] } else { named };
            (first..first + asked.unwrap_or(default_seeds))
                .chain(named.iter().copied())
                .collect()
        }
    };
    let all = seeds.len();
    let seeds = part_of(seeds);
    let steps_asked = std::env::var_os("RENIUM_SIM_SEED").is_some()
        && (seeds.len() == 1 || std::env::var_os("RENIUM_SIM_DUMP").is_some());
    let count = seeds.len();
    // The code under simulation runs its own work on the shared thread pool,
    // so the seeds are spread over plain threads instead of that pool.
    let next = AtomicUsize::new(0);
    let failures = std::sync::Mutex::new(Vec::new());
    let took = std::sync::Mutex::new(std::time::Duration::ZERO);
    let workers = places().min(count);
    let running = std::sync::Mutex::new(HashMap::new());
    let (works, ended) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(|| stop_at_endless(&running, ended));
        for worker in 0..workers {
            let works = works.clone();
            let (next, seeds, failures, running, run) = (&next, &seeds, &failures, &running, &run);
            let took = &took;
            scope.spawn(move || {
                let _works = works;
                while let Some(&seed) = seeds.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let _place = Place::take();
                    let began = std::time::Instant::now();
                    running.lock().unwrap().insert(worker, (seed, began));
                    let mut log = Vec::new();
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run(seed, &mut log)
                    }))
                    .unwrap_or_else(|_| Err("it panicked".to_string()));
                    if let Err(failure) = outcome {
                        if asked.is_some() {
                            // Past the test's capture: a run that is stopped
                            // has told what it found.
                            let _ = writeln!(std::io::stderr(), "seed {seed}: {failure}");
                        }
                        let steps = if steps_asked {
                            format!("{}\n", log.join("\n"))
                        } else {
                            String::new()
                        };
                        failures
                            .lock()
                            .unwrap()
                            .push((seed, format!("{steps}seed {seed}: {failure}")));
                    }
                    running.lock().unwrap().remove(&worker);
                    *took.lock().unwrap() += began.elapsed();
                }
            });
        }
        drop(works);
    });
    tell_part(count, all, took.into_inner().unwrap());
    let mut failures = failures.into_inner().unwrap();
    failures.sort();
    assert!(
        failures.is_empty(),
        "{} of {count} seeds failed (replay one with RENIUM_SIM_SEED):\n{}",
        failures.len(),
        failures
            .iter()
            .take(12)
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    );
    count as u64
}

/// How many seeds and cases run at once in all the tests of this process: each
/// keeps its own workers and a Studio's answers busy beside it.
fn places() -> usize {
    static PLACES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *PLACES.get_or_init(|| {
        let named = std::env::var("RENIUM_SIM_THREADS").ok();
        let named = named.and_then(|threads| threads.parse().ok());
        let half = || std::thread::available_parallelism().map_or(4, |all| all.get() / 2);
        named.unwrap_or_else(|| half().max(4)).max(1)
    })
}

/// One of the `places`. They belong to all tests together, so the last ones
/// that run have the whole machine.
struct Place;

/// How many are taken, and the worker threads of those that were.
static TAKEN: std::sync::Mutex<(usize, Vec<Chosen>)> = std::sync::Mutex::new((0, Vec::new()));
static LEFT: std::sync::Condvar = std::sync::Condvar::new();

thread_local! {
    static WORKERS: RefCell<Chosen> = RefCell::default();
}

impl Place {
    fn take() -> Self {
        static CHOICE: std::sync::Once = std::sync::Once::new();
        CHOICE.call_once(|| rayon_core::choose_pools(|| WORKERS.with_borrow(Chosen::clone)));
        let taken = TAKEN.lock().unwrap();
        let mut taken = LEFT.wait_while(taken, |taken| taken.0 >= places()).unwrap();
        taken.0 += 1;
        let workers = taken.1.pop();
        drop(taken);
        WORKERS.set(workers.unwrap_or_else(own_workers));
        Self
    }
}

/// Workers for one place alone, as a command has them beside others: all places
/// together stood in line for the shared ones.
fn own_workers() -> Chosen {
    let workers = rayon::ThreadPoolBuilder::new().num_threads(2);
    let workers = workers.spawn_handler(crate::start_worker).build();
    Chosen::new(Some(workers.unwrap()))
}

impl Drop for Place {
    fn drop(&mut self) {
        // What its seed or case made goes with it.
        MADE.with(Made::remove);
        let workers = WORKERS.take();
        let mut taken = TAKEN.lock().unwrap();
        taken.0 -= 1;
        taken.1.push(workers);
        drop(taken);
        LEFT.notify_one();
    }
}

type Case<'a> = Box<dyn FnOnce(&mut Vec<String>) -> anyhow::Result<()> + Send + 'a>;

/// The cases of a test, each with a fixture of its own, which run beside each
/// other on threads of their own.
#[derive(Default)]
pub(crate) struct Cases<'a>(Vec<Case<'a>>);

impl<'a> Cases<'a> {
    /// Adds one that puts what it finds wrong into the list it gets.
    pub(crate) fn add(
        &mut self,
        case: impl FnOnce(&mut Vec<String>) -> anyhow::Result<()> + Send + 'a,
    ) {
        self.0.push(Box::new(case));
    }

    /// Fails with what any of them found wrong, in the order they were added.
    pub(crate) fn run(self) -> anyhow::Result<()> {
        assert!(!self.0.is_empty(), "no case was added");
        let all = self.0.len();
        let cases = part_of(self.0.into_iter().enumerate().collect());
        let count = cases.len();
        let next = std::sync::Mutex::new(cases.into_iter());
        let wrong = std::sync::Mutex::new(Vec::new());
        let took = std::sync::Mutex::new(std::time::Duration::ZERO);
        std::thread::scope(|scope| {
            for _ in 0..places().min(count) {
                scope.spawn(|| {
                    loop {
                        let Some((at, case)) = next.lock().unwrap().next() else {
                            return;
                        };
                        let _place = Place::take();
                        let began = std::time::Instant::now();
                        let mut found = Vec::new();
                        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            case(&mut found)
                        }));
                        *took.lock().unwrap() += began.elapsed();
                        match ended {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => found.push(format!("{error:#}")),
                            Err(panic) => found.push(said(&*panic)),
                        }
                        let found = found.into_iter().map(|text| (at, text));
                        wrong.lock().unwrap().extend(found);
                    }
                });
            }
        });
        tell_part(count, all, took.into_inner().unwrap());
        let mut wrong = wrong.into_inner().unwrap();
        wrong.sort_by_key(|(at, _)| *at);
        let told = wrong.iter().map(|(at, text)| format!("case {at}: {text}"));
        let told = told.collect::<Vec<_>>().join("\n");
        assert!(
            wrong.is_empty(),
            "{} in {count} cases:\n{told}",
            wrong.len()
        );
        Ok(())
    }
}

/// What a panic said.
fn said(panic: &(dyn std::any::Any + Send)) -> String {
    let text = panic.downcast_ref::<String>().map(String::as_str);
    let text = text.or_else(|| panic.downcast_ref::<&str>().copied());
    text.unwrap_or("it panicked").into()
}

#[test]
fn every_case_runs_and_each_that_fails_is_told() {
    let ran = AtomicUsize::new(0);
    let mut cases = Cases::default();
    for at in 0..100 {
        let ran = &ran;
        cases.add(move |wrong| {
            ran.fetch_add(1, Ordering::Relaxed);
            match at {
                7 => wrong.extend(["one".into(), "two".into()]),
                30 => anyhow::bail!("an error"),
                61 => panic!("a panic"),
                _ => {}
            }
            Ok(())
        });
    }
    let told = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cases.run()));
    assert_eq!(ran.into_inner(), 100);
    assert_eq!(
        said(&*told.unwrap_err()),
        "4 in 100 cases:\ncase 7: one\ncase 7: two\ncase 30: an error\ncase 61: a panic"
    );
}

/// Ends the process once one of the seeds `running` takes longer than any does.
fn stop_at_endless(
    running: &std::sync::Mutex<HashMap<usize, (u64, std::time::Instant)>>,
    ended: std::sync::mpsc::Receiver<()>,
) {
    use std::sync::mpsc::RecvTimeoutError::Timeout;
    const LONGEST: std::time::Duration = std::time::Duration::from_secs(300);
    while ended.recv_timeout(std::time::Duration::from_secs(1)) == Err(Timeout) {
        let running = running.lock().unwrap();
        if let Some((seed, _)) = running
            .values()
            .find(|(_, began)| began.elapsed() > LONGEST)
        {
            let _ = writeln!(std::io::stderr(), "seed {seed}: it does not end");
            std::process::exit(101);
        }
    }
}

/// Raw saved names, including both a service-name collision and a same-Name
/// root before the service. The Workspace reference selects the second Part.
pub(crate) fn renamed_service_place() -> rbx_dom_weak::WeakDom {
    rbx_xml::from_reader_default(
        br#"<roblox version="4">
          <Item class="Folder" referent="alias"><Properties><string name="Name">Vault</string></Properties></Item>
          <Item class="ServerStorage" referent="service">
            <Properties><string name="Name">Vault</string><int64 name="SourceAssetId">42</int64></Properties>
            <Item class="Folder" referent="parent"><Properties><string name="Name">InService</string></Properties>
              <Item class="Part" referent="first"><Properties><string name="Name">Renamed</string><bool name="Anchored">false</bool></Properties></Item>
              <Item class="Part" referent="target"><Properties><string name="Name">Renamed</string><bool name="Anchored">true</bool></Properties></Item>
            </Item>
          </Item>
          <Item class="Folder" referent="namesake">
            <Properties><string name="Name">ServerStorage</string><int64 name="SourceAssetId">99</int64></Properties>
            <Item class="Folder" referent="decoy-parent"><Properties><string name="Name">InService</string></Properties>
              <Item class="Part" referent="decoy-first"><Properties><string name="Name">Renamed</string><bool name="Anchored">false</bool></Properties></Item>
              <Item class="Part" referent="decoy-second"><Properties><string name="Name">Renamed</string><bool name="Anchored">false</bool></Properties></Item>
            </Item>
          </Item>
          <Item class="Workspace" referent="workspace"><Properties><string name="Name">Workspace</string></Properties>
            <Item class="ObjectValue" referent="reference"><Properties><string name="Name">External</string><Ref name="Value">target</Ref></Properties></Item>
          </Item>
        </roblox>"#
            .as_slice(),
    )
    .expect("raw renamed-service place")
}

/// A project whose ReplicatedStorage.Shared is a packed read-only link, as
/// `rbx lkp` leaves it: the store carries Util's text inline, the package
/// under links/ holds the same subtree, and Util has no source file. Returns
/// the ReplicatedStorage service directory.
pub(crate) fn write_packed_link_project(root: &Path) -> PathBuf {
    let service_dir = root.join("src").join("ReplicatedStorage");
    let _ = fs::remove_dir_all(&service_dir);
    fs::create_dir_all(root.join("instances")).unwrap();
    fs::create_dir_all(&service_dir).unwrap();
    fs::create_dir_all(root.join("links")).unwrap();
    fs::write(root.join("renium.project.jsonc"), br#"{"schemaVersion":1}"#).unwrap();
    let mut util = settings_instance("editor:2", "Util", "ModuleScript", Some(1));
    util.properties
        .insert("Source".to_string(), json!("return { version = 1 }"));
    settings_document(vec![
        settings_instance("editor:0", "ReplicatedStorage", "ReplicatedStorage", None),
        settings_instance("editor:1", "Shared", "Folder", Some(0)),
        util,
    ])
    .write_file(&root.join("instances").join("ReplicatedStorage.renium"))
    .unwrap();
    let mut packed = settings_instance("editor:2", "Util", "ModuleScript", Some(0));
    packed
        .properties
        .insert("Source".to_string(), json!("return { version = 1 }"));
    settings_document(vec![
        settings_instance("editor:1", "Shared", "Folder", None),
        packed,
    ])
    .write_file(&root.join("links").join("shared.renium"))
    .unwrap();
    fs::write(
        root.join("renium-link.json"),
        br#"{"version":1,"links":[{"id":"shared","readOnly":true,"source":{"type":"local","path":"links/shared.renium"},"targets":[{"service":"ReplicatedStorage","path":["ReplicatedStorage","Shared"]}]}],"broken":[]}"#,
    )
    .unwrap();
    service_dir
}

/// Whether Windows is Wine, which tells no process its private memory.
pub(crate) fn is_wine() -> bool {
    #[cfg(windows)]
    // SAFETY: both names end in a zero, and the library is always loaded.
    return unsafe {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        let system = GetModuleHandleW(windows_sys::core::w!("ntdll.dll"));
        GetProcAddress(system, c"wine_get_version".as_ptr().cast()).is_some()
    };
    #[cfg(not(windows))]
    false
}

/// Whether this is the process that runs only `test`, the full name of the
/// calling test. If not, starts it, and the test passed there.
pub(crate) fn runs_in_its_own_process(test: &str) -> bool {
    runs_alone_with(test, &[])
}

/// `runs_in_its_own_process` for somebody who has only now begun with Renium:
/// their folders are empty, `KEY_ENV` holds the key `the-key`, and releases
/// and Studio patches are signed with `signing_key`.
pub(crate) fn runs_for_a_new_user(test: &str) -> bool {
    let home = temp_dir("user");
    let home = home.to_str().unwrap();
    let folders = [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ];
    let state = format!("{home}/state");
    let mut user = folders.map(|folder| (folder, home)).to_vec();
    let signs = base64::encode(signing_key().verifying_key().to_bytes());
    user.extend([
        ("XDG_STATE_HOME", state.as_str()),
        (KEY_ENV, "the-key"),
        ("RENIUM_UPDATE_PUBLIC_KEY", &signs),
    ]);
    runs_alone_with(test, &user)
}

/// What `test` prints in a process of its own with `environment` and the
/// place of `folder` in `TEST_FOLDER_ENV`; None in that process.
pub(crate) fn said_alone(
    test: &str,
    folder: &Path,
    environment: &[(&str, &str)],
) -> Option<(String, String)> {
    let mut environment = environment.to_vec();
    let folder = folder.to_str().unwrap();
    environment.push((TEST_FOLDER_ENV, folder));
    let ran = run_alone(test, &["--nocapture"], &environment)?;
    let said = [ran.stdout, ran.stderr].map(|said| String::from_utf8_lossy(&said).into_owned());
    assert!(
        ran.status.success(),
        "{test} by itself: {}{}",
        said[0],
        said[1]
    );
    Some(said.into())
}

pub(crate) const TEST_FOLDER_ENV: &str = "RENIUM_TEST_FOLDER";
pub(crate) const KEY_ENV: &str = "RENIUM_TEST_KEY";

pub(crate) fn signing_key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[7; 32])
}

fn run_alone(
    test: &str,
    arguments: &[&str],
    environment: &[(&str, &str)],
) -> Option<std::process::Output> {
    const MARK: &str = "RENIUM_TEST_ALONE";
    if std::env::var_os(MARK).is_some() {
        return None;
    }
    let ran = crate::system::tools::hidden_command(std::env::current_exe().unwrap())
        .args(["--exact", test])
        .args(arguments)
        .envs(environment.iter().copied())
        .env(MARK, "1")
        .output();
    Some(ran.unwrap())
}

/// `runs_in_its_own_process` with these variables.
pub(crate) fn runs_alone_with(test: &str, environment: &[(&str, &str)]) -> bool {
    let Some(ran) = run_alone(test, &[], environment) else {
        return true;
    };
    let said = String::from_utf8_lossy(&ran.stdout) + String::from_utf8_lossy(&ran.stderr);
    assert!(said.contains(" 1 passed;"), "{test} by itself: {said}");
    false
}

/// A program by the name of Studio or of its engine that only waits.
#[cfg(target_os = "macos")]
pub(crate) struct NamedProgram(std::process::Child, PathBuf);

#[cfg(target_os = "macos")]
impl NamedProgram {
    const WAITS: &str = "RENIUM_TEST_WAITS";

    pub(crate) fn start(name: &str) -> Self {
        let folder = program_dir("named");
        let program = folder.join(name);
        fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let child = std::process::Command::new(&program)
            .args(["--exact", "tests::support::a_named_program_waits"])
            .env(Self::WAITS, "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn();
        Self(child.unwrap(), folder)
    }

    pub(crate) fn id(&self) -> u32 {
        self.0.id()
    }
}

#[cfg(target_os = "macos")]
impl Drop for NamedProgram {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = fs::remove_dir_all(&self.1);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_named_program_waits() {
    if std::env::var_os(NamedProgram::WAITS).is_some() {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
    }
}

/// A session of the project at `root` with a place.
pub(crate) fn bound_to(root: &Path) -> crate::automation::BoundContext {
    crate::automation::BoundContext {
        id: 1,
        initialized: true,
        project: root.display().to_string(),
        root: root.display().to_string(),
        experience: root.display().to_string(),
        source: root.join("src").display().to_string(),
        resource_lease: None,
        place_id: Some(20),
        game_id: Some(10),
        selector: String::new(),
        runtime_id: Some("staged-review".into()),
        plugin_build: None,
        fingerprint: String::new(),
    }
}
