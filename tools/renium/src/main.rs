use std::ffi::OsStr;
use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context, Result};
use clap::FromArgMatches;
use serde_json::json;

#[cfg(not(feature = "count-live-memory"))]
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;
#[cfg(feature = "count-live-memory")]
#[global_allocator]
static GLOBAL_ALLOCATOR: app::profile::CountingAllocator = app::profile::CountingAllocator;

macro_rules! eprintln {
    ($format:literal $(, $argument:expr)* $(,)?) => {{
        if $format.starts_with("[renium]") {
            $crate::app::output::log_global(
                if $format.starts_with("[renium] warning") {
                    2
                } else if $format.contains("failed") || $format.contains("error") {
                    1
                } else {
                    3
                },
                format_args!($format $(, $argument)*),
            );
        } else {
            $crate::app::output::write_stderr(format_args!($format $(, $argument)*));
        }
    }};
    ($($argument:tt)*) => {
        $crate::app::output::write_stderr(format_args!($($argument)*))
    };
}

macro_rules! print {
    ($($argument:tt)*) => {{
        if $crate::app::context::automation_stdio() {
            $crate::app::output::write_stderr(format_args!($($argument)*));
        } else {
            $crate::app::output::write_stdout_text(format_args!($($argument)*));
        }
    }};
}

macro_rules! println {
    ($format:literal $(, $argument:expr)* $(,)?) => {{
        if $format.starts_with("[renium]") {
            $crate::app::output::log_global(
                if $format.starts_with("[renium] warning") { 2 } else { 3 },
                format_args!($format $(, $argument)*),
            );
        } else if $crate::app::context::automation_stdio() {
            $crate::app::output::write_stderr(format_args!($format $(, $argument)*));
        } else {
            $crate::app::output::write_stdout(format_args!($format $(, $argument)*));
        }
    }};
    ($($argument:tt)*) => {{
        if $crate::app::context::automation_stdio() {
            $crate::app::output::write_stderr(format_args!($($argument)*));
        } else {
            $crate::app::output::write_stdout(format_args!($($argument)*));
        }
    }};
}

mod app;
mod automation;
mod bytecode;
mod cli;
mod cloud;
mod collab;
mod daemon;
mod editor;
mod plugins;
mod project;
mod rbx;
mod roblox;
mod settings;
mod snapshot;
mod studio;
mod system;
mod terrain;
#[cfg(test)]
mod tests;

pub(crate) use app::output::{emit_global_output, log_global, set_global_stream_output};

use app::{context, update};
use cli::{Cli, Commands};
use project::experience::place_around;
use studio::target::{choose_place, set_place_filter};

/// The allocator's options are set by number, which this version of it gives
/// them: a version with other options stops the build here until the numbers
/// in this file and in `daemon` are checked against it.
const _: () = assert!(libmimalloc_sys::_mi_option_last == 47);

/// A page of the allocator takes its memory from the system as it fills.
/// Every thread keeps part-filled pages of its own for each size of value,
/// and taking each page whole at its first use held twice what a pull had in
/// use: 2.7 GB against 1.6 GB for the first pull of 200,000 instances.
///
/// The first range of addresses is a small one, and the only one a server that
/// waits for its agent needs: Windows counts the tables of a range as used,
/// 2.5 MB for the usual 1 GiB.
fn settle_allocator() {
    const MI_OPTION_ARENA_RESERVE: libmimalloc_sys::mi_option_t = 23;
    const MI_OPTION_PAGE_COMMIT_ON_DEMAND: libmimalloc_sys::mi_option_t = 40;
    unsafe { libmimalloc_sys::mi_option_set(MI_OPTION_PAGE_COMMIT_ON_DEMAND, 1) };
    let usual = unsafe { libmimalloc_sys::mi_option_get(MI_OPTION_ARENA_RESERVE) };
    unsafe { libmimalloc_sys::mi_option_set(MI_OPTION_ARENA_RESERVE, 64 * 1024) };
    if !serves_an_agent() {
        unsafe { libmimalloc_sys::mi_option_set(MI_OPTION_ARENA_RESERVE, usual) };
    }
}

/// Runs before the standard library allocates, which would take a huge page of
/// 2 MB for the first few KB: a small command spends longer on clearing those
/// than on its work. A command that goes on gets them, as does what a server
/// for an agent starts.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[used]
#[unsafe(link_section = ".init_array")]
static CHOOSE_PAGES: extern "C" fn(i32, *const *const std::ffi::c_char) = {
    extern "C" fn choose(_: i32, _: *const *const std::ffi::c_char) {
        use_huge_pages(false);
    }
    choose
};

#[cfg(target_os = "linux")]
pub(crate) fn use_huge_pages(yes: bool) {
    let (no, none) = (libc::c_ulong::from(!yes), 0 as libc::c_ulong);
    // SAFETY: this sets a flag of the process.
    unsafe { libc::prctl(libc::PR_SET_THP_DISABLE, no, none, none, none) };
}

/// The most threads the shared worker pool gets. Every worker keeps freed
/// memory of its own, so on a machine of 32 threads a push of one property
/// held 1.65 GB where it holds 1.3 GB on twelve, in the same time: past a
/// dozen, the work of a pull or a push waits on Studio and on single stores,
/// not on a free core. `RAYON_NUM_THREADS` sets another number.
const MAX_WORKER_THREADS: usize = 12;

/// As many as a small command keeps busy. The others follow it: started with
/// these, they held up the first command of a process by 1 to 2 ms.
const FIRST_WORKER_THREADS: usize = 4;

/// Whoever uses a pool while this one is being built waits for it.
static BUILDING_WORKER_THREADS: std::sync::OnceLock<()> = std::sync::OnceLock::new();

/// Starts the pool beside the command that may use it.
fn start_worker_threads() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        drop(std::thread::spawn(build_worker_threads));
        #[cfg(target_os = "linux")]
        drop(std::thread::spawn(|| {
            std::thread::sleep(SMALL_COMMAND);
            use_huge_pages(true);
        }));
    });
}

/// How long a command may take that gets by with small pages.
#[cfg(target_os = "linux")]
const SMALL_COMMAND: std::time::Duration = std::time::Duration::from_millis(50);

fn build_worker_threads() {
    if std::env::var_os("RAYON_NUM_THREADS").is_none() {
        let threads = std::thread::available_parallelism().map_or(MAX_WORKER_THREADS, |threads| {
            threads.get().min(MAX_WORKER_THREADS)
        });
        let (others, waiting) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(3));
            let _ = waiting.into_iter().try_for_each(start_worker);
        });
        // A pool that something built already keeps its size.
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .spawn_handler(|thread| {
                BUILDING_WORKER_THREADS.get_or_init(|| ());
                if thread.index() < FIRST_WORKER_THREADS {
                    return start_worker(thread);
                }
                let _ = others.send(thread);
                Ok(())
            })
            .build_global();
    }
    BUILDING_WORKER_THREADS.get_or_init(|| ());
    rayon_core::choose_pools(system::pools::choose);
}

pub(crate) fn start_worker(thread: rayon::ThreadBuilder) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(format!("pool {}", thread.index()))
        .stack_size(studio::automation::LUAU_PARSER_STACK)
        .spawn(|| {
            studio::automation::note_luau_parser_stack();
            thread.run();
        })
        .map(drop)
}

/// What the caller has open besides the three streams, such as a lock of its
/// shell, is not for the programs that start from here: a background process or
/// a Studio would keep it for as long as it runs.
#[cfg(unix)]
fn keep_open_files_from_programs() {
    let open = std::fs::read_dir("/dev/fd").into_iter().flatten().flatten();
    for file in open.filter_map(|file| file.file_name().to_str()?.parse().ok()) {
        if file > libc::STDERR_FILENO {
            // SAFETY: this sets a flag of the descriptor.
            unsafe { libc::fcntl(file, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
    }
}

/// An empty or relative folder variable counts as unset, as the XDG
/// specification has it, and without HOME the account's own folder stands.
#[cfg(unix)]
fn settle_folder_variables() {
    // SAFETY: called before the first thread starts.
    for name in ["HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"] {
        if std::env::var_os(name).is_some_and(|folder| !Path::new(&folder).is_absolute()) {
            unsafe { std::env::remove_var(name) };
        }
    }
    if let Some(home) = std::env::home_dir() {
        unsafe { std::env::set_var("HOME", home) };
    }
}

fn main() -> ExitCode {
    settle_allocator();
    #[cfg(unix)]
    {
        keep_open_files_from_programs();
        settle_folder_variables();
    }
    #[cfg(target_os = "linux")]
    system::desktop::join();
    roblox::classes::read_newer();
    let started = Instant::now();
    let code = main_result();
    let discarding = app::profile::span("free discarded data");
    project::config::leave_staged_copies();
    system::files::wait_for_discards();
    drop(discarding);
    report_profile(started);
    daemon::keep_freed_memory();
    code
}

/// A command that ran in this process says where its time went, like one the
/// daemon served.
fn report_profile(started: Instant) {
    if let Some(profile) = app::profile::report("command in this process", started) {
        eprintln!("{}", profile.trim_end());
    }
}

/// Every open chat keeps an MCP server, which only passes commands on: it
/// starts without the worker threads and the command tree a command needs.
fn serves_an_agent() -> bool {
    std::env::args_os().skip(1).eq(["mcp"])
}

/// Opens the console that Windows opened by itself before Renium's manifest
/// told it not to, unless whoever started this process takes what it says.
#[cfg(windows)]
fn open_expected_console() {
    use windows_sys::Win32::System::Console::GetConsoleCP;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows_sys::Win32::System::Threading::{
        GetStartupInfoW, STARTF_USESTDHANDLES, STARTUPINFOW,
    };
    // SAFETY: nothing is asked for but the console as it was wished for, by a
    // function that has these two arguments where there is one.
    unsafe {
        let mut start: STARTUPINFOW = std::mem::zeroed();
        GetStartupInfoW(&mut start);
        if GetConsoleCP() != 0 || start.dwFlags & STARTF_USESTDHANDLES != 0 {
            return;
        }
        let system = GetModuleHandleW(windows_sys::w!("kernel32.dll"));
        let open = GetProcAddress(system, c"AllocConsoleWithOptions".as_ptr().cast());
        if let Some(open) = open {
            type Open = unsafe extern "system" fn(*const (), *mut ()) -> i32;
            std::mem::transmute::<unsafe extern "system" fn() -> isize, Open>(open)(
                std::ptr::null(),
                std::ptr::null_mut(),
            );
        }
    }
}

fn main_result() -> ExitCode {
    #[cfg(windows)]
    let ended = studio::native::serializer::host::asked().unwrap_or_else(|| {
        use project::workflows::windows_launch::apart::{Asked, asked};
        match asked() {
            Asked::ToStart => return Ok(()),
            Asked::ToGoOn => {}
            Asked::Nothing => open_expected_console(),
        }
        run_cli()
    });
    #[cfg(not(windows))]
    let ended = run_cli();
    match ended {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report_cli_error(&error);
            ExitCode::FAILURE
        }
    }
}

fn report_cli_error(error: &anyhow::Error) {
    if error
        .downcast_ref::<app::output::ReportedFailure>()
        .is_some()
    {
        return;
    }
    if app::output::global_json_output() || !std::io::stderr().is_terminal() {
        eprintln!(
            "{}",
            serde_json::to_string(&structured_error(error))
                .unwrap_or_else(|_| { "{\"ok\":false,\"error\":\"Renium failed\"}".to_string() })
        );
    } else {
        eprintln!("Error: {error:#}");
    }
}

/// The JSON a failed command prints: the message, plus the fields of the
/// structured detail the daemon attached (`consoleErrors` for a Luau run
/// whose module failed to load, `sourceVerifyErrors` for a push).
fn structured_error(error: &anyhow::Error) -> serde_json::Value {
    let mut body = json!({
        "ok": false,
        "error": format!("{error:#}"),
    });
    let detail = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<automation::DaemonFailure>())
        .and_then(|failure| failure.detail.as_ref())
        .and_then(serde_json::Value::as_object);
    for (key, value) in detail.into_iter().flatten() {
        if !matches!(key.as_str(), "ok" | "error") {
            body[key] = value.clone();
        }
    }
    body
}

fn rewrite_leading_root_args(
    mut arguments: Vec<std::ffi::OsString>,
) -> Result<(Vec<std::ffi::OsString>, Option<std::path::PathBuf>)> {
    // Global flags ahead of `-r` (such as `--place` prepended by MCP or
    // `--daemon` from a wrapper) keep the root leading so `rbx --place ID -r DIR cmd`
    // behaves identically to `rbx -r DIR --place ID cmd`.
    let mut start = 1;
    while let Some(argument) = arguments.get(start).and_then(|value| value.to_str()) {
        if matches!(
            argument,
            "--daemon"
                | "--place"
                | "--turn"
                | "--project"
                | "--log-level"
                | "--color"
                | "--output-mode"
                | "--fields"
        ) && arguments.len() > start + 1
        {
            start += 2;
        } else if argument.starts_with("--daemon=")
            || argument.starts_with("--place=")
            || argument.starts_with("--turn=")
            || argument.starts_with("--project=")
            || argument.starts_with("--log-level=")
            || argument.starts_with("--color=")
            || argument.starts_with("--output-mode=")
            || argument.starts_with("--fields=")
            || matches!(argument, "--yes" | "--backtrace" | "--verbose")
            || (argument.starts_with("-v") && argument[1..].bytes().all(|b| b == b'v'))
        {
            start += 1;
        } else {
            break;
        }
    }
    let Some(first) = arguments.get(start).and_then(|value| value.to_str()) else {
        return Ok((arguments, None));
    };
    let (root, consumed) = if matches!(first, "-r" | "--root" | "--project-root") {
        match arguments.get(start + 1) {
            Some(path) => (std::path::PathBuf::from(path), 2),
            None => return Ok((arguments, None)),
        }
    } else if let Some(path) = first
        .strip_prefix("--root=")
        .or_else(|| first.strip_prefix("--project-root="))
    {
        (std::path::PathBuf::from(path), 1)
    } else {
        return Ok((arguments, None));
    };
    arguments.drain(start..start + consumed);
    if arguments.len() > 1 {
        let mut with_flag = arguments.clone();
        with_flag.push("-r".into());
        with_flag.push(root.as_os_str().to_owned());
        let mut commands = cli::commands_for(&with_flag);
        if commands.try_get_matches_from_mut(&with_flag).is_ok() {
            return Ok((with_flag, None));
        }
    }
    Ok((arguments, Some(root)))
}

/// Enters the folder of a leading `-r`. `init` makes a project out of a folder
/// that does not exist yet, so it gets one; every other command that comes
/// here works in an existing project, and a missing folder is reported instead
/// of left behind empty.
fn enter_leading_root(root: &Path, command: &Commands) -> Result<()> {
    if !root.is_dir() {
        if !matches!(command, Commands::Init(_)) {
            anyhow::bail!(
                "No Renium project in {0}: the folder does not exist; create a project there with `rbx init {0}`",
                root.display()
            );
        }
        std::fs::create_dir_all(root)
            .with_context(|| format!("Could not create {}", root.display()))?;
    }
    std::env::set_current_dir(system::files::place_file_path(root))
        .with_context(|| format!("Could not enter {}", root.display()))
}

pub(crate) struct WorkerSession {
    program_name: std::ffi::OsString,
    daemon_name: Option<std::ffi::OsString>,
    no_color: Option<std::ffi::OsString>,
    clicolor_force: Option<std::ffi::OsString>,
    rust_backtrace: Option<std::ffi::OsString>,
    checked_agent_update: bool,
    #[cfg(windows)]
    synced_studio_patches: bool,
    #[cfg(not(windows))]
    finished_update: bool,
    resumed_global_controls: bool,
    refreshed_agent_roots: std::collections::HashSet<(std::path::PathBuf, bool)>,
    /// The project whose map the last command left to refresh.
    maps_left: Option<Option<std::path::PathBuf>>,
    /// Whether a step before those that are still checked writes files.
    writes: bool,
}

impl WorkerSession {
    pub(crate) fn new() -> Self {
        Self {
            program_name: std::env::args_os()
                .next()
                .unwrap_or_else(|| std::ffi::OsString::from("rbx")),
            daemon_name: std::env::var_os("RENIUM_DAEMON_NAME"),
            no_color: std::env::var_os("NO_COLOR"),
            clicolor_force: std::env::var_os("CLICOLOR_FORCE"),
            rust_backtrace: std::env::var_os("RUST_BACKTRACE"),
            checked_agent_update: false,
            #[cfg(windows)]
            synced_studio_patches: false,
            #[cfg(not(windows))]
            finished_update: false,
            resumed_global_controls: false,
            refreshed_agent_roots: std::collections::HashSet::new(),
            maps_left: None,
            writes: false,
        }
    }

    fn restore_env(&self) {
        restore_env_var("RENIUM_DAEMON_NAME", self.daemon_name.as_deref());
        restore_env_var("NO_COLOR", self.no_color.as_deref());
        restore_env_var("CLICOLOR_FORCE", self.clicolor_force.as_deref());
        restore_env_var("RUST_BACKTRACE", self.rust_backtrace.as_deref());
    }
}

pub(crate) fn restore_env_var(name: &str, value: Option<&OsStr>) {
    unsafe {
        match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
}

pub(crate) fn run_worker_step(
    args: &[String],
    cwd: &Path,
    input: Option<&str>,
    check: bool,
    session: &mut WorkerSession,
) -> (bool, bool) {
    let started = Instant::now();
    session.restore_env();
    app::output::reset_for_step();
    app::context::reset_for_step();
    cloud::keys::select(None);
    app::timing::set_quiet_timings(false);
    let _stdin = app::context::with_step_stdin(input.unwrap_or("").as_bytes().to_vec());
    if let Err(error) =
        std::env::set_current_dir(cwd).with_context(|| format!("Could not enter {}", cwd.display()))
    {
        report_cli_error(&error);
        session.restore_env();
        return (false, false);
    }
    let mut raw_args = Vec::with_capacity(args.len() + 1);
    raw_args.push(session.program_name.clone());
    raw_args.extend(args.iter().map(std::ffi::OsString::from));
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if check {
            let checked = check_step(raw_args, session.writes);
            session.writes |= cli::queue::step_kind(args).writes();
            checked
        } else {
            session.writes = false;
            run_cli_from_args(raw_args, Some(session))
        }
    }));
    system::files::wait_for_discards_in_projects();
    report_profile(started);
    session.restore_env();
    match outcome {
        Ok(Ok(())) => (true, false),
        Ok(Err(error)) => {
            report_cli_error(&error);
            (false, false)
        }
        Err(payload) => {
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown panic");
            report_cli_error(&anyhow::anyhow!("Renium step panicked: {message}"));
            (false, true)
        }
    }
}

/// Refreshes the map a command left when its answer is out: the answer does not
/// wait for it, and the next command finds it done.
pub(crate) fn refresh_maps_left(session: &mut WorkerSession) {
    if let Some(project) = session.maps_left.take() {
        project::workflows::refresh_project_maps_beside(project.as_deref());
    }
}

fn check_step(raw_arguments: Vec<std::ffi::OsString>, writes: bool) -> Result<()> {
    match read_step(raw_arguments)? {
        Some((command, project)) => cli::queue::check_step(command, project.as_deref(), writes),
        None => Ok(()),
    }
}

/// The command a step runs, in the folder it runs in, and the project it names.
pub(crate) fn read_step(
    raw_arguments: Vec<std::ffi::OsString>,
) -> Result<Option<(Commands, Option<std::path::PathBuf>)>> {
    let (arguments, root) = rewrite_leading_root_args(raw_arguments)?;
    let Some((cli, _)) = parse_cli_args(arguments, true, root.is_some())? else {
        return Ok(None);
    };
    if let Some(root) = root {
        let _ = std::env::set_current_dir(root);
    }
    app::output::prime_mode(&cli.output_mode);
    app::output::validate_options(&cli)?;
    set_place_filter(chosen_place(&cli));
    Ok(Some((cli.command, cli.project)))
}

fn run_cli() -> Result<()> {
    app::crash::install_hook();
    let serves = serves_an_agent();
    if serves || std::env::args_os().skip(1).eq(["mcp-worker"]) {
        if !serves {
            start_worker_threads();
        }
        update::report_pending_update_result();
        return if serves {
            app::mcp::serve()
        } else {
            app::mcp::run_worker()
        };
    }
    #[cfg(windows)]
    if lost_quotes(&raw_command_line()) {
        let error = anyhow::anyhow!(lost_quotes_error(std::env::args().skip(1)));
        return match cli::rehearse::folder() {
            Some(folder) => cli::rehearse::refuse(&folder, error),
            None => Err(error),
        };
    }
    match cli::rehearse::folder() {
        Some(folder) => cli::rehearse::answer(&folder, system::arguments()),
        None => {
            let arguments = system::arguments();
            if app::output::answers_a_script() {
                let words = arguments.iter().skip(1);
                let words = words.map(|word| word.to_string_lossy().into_owned());
                app::answers::begin(&words.collect::<Vec<_>>());
            }
            let ran = run_cli_from_args(arguments, None);
            if ran.is_ok() {
                app::answers::keep();
            }
            ran
        }
    }
}

#[cfg(windows)]
fn raw_command_line() -> String {
    unsafe {
        let line = windows_sys::Win32::System::Environment::GetCommandLineW();
        let length = (0..).take_while(|at| *line.add(*at) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(line, length))
    }
}

#[cfg(any(windows, test))]
fn lost_quotes_error(mut arguments: impl Iterator<Item = String>) -> String {
    let command = arguments.find(|argument| !argument.starts_with('-'));
    let or = match command.as_deref() {
        Some(luau @ ("l" | "lx" | "luau" | "execute-luau" | "lc" | "execute-client-luau")) => {
            format!(", write Luau strings as [[text]], or pipe the code to `rbx {luau} -`")
        }
        _ => String::new(),
    };
    format!(
        "The shell removed the double quotes inside an argument, so nothing was run. Put a backslash before each of them{or}"
    )
}

#[cfg(any(windows, test))]
fn lost_quotes(command_line: &str) -> bool {
    let doubled = r#"""(?:[^ ",;.:=~)\]}](?:\\"|[^"])*)?"""#;
    let quoted = format!(r#"(?:[^ \t"(=]+=)?"(?:\\"|[^"]|{doubled})*"(?:\\[^ \t"]*)?"#);
    let bare = r#"(?:\\"|[^ \t"])+"#;
    !regex::Regex::new(&format!(r"\A[ \t]*(?:(?:{quoted}|{bare})(?:[ \t]+|\z))*\z"))
        .expect("valid argument pattern")
        .is_match(command_line)
}

/// The names `--fields` gives such a command are not for its whole answer.
#[test]
fn a_command_with_fields_of_its_own_takes_them_alone() {
    for (line, is_own) in [
        ("tr Workspace", true),
        ("in Workspace", true),
        ("f Door", true),
        ("bb Workspace --ops []", true),
        ("ls Workspace", false),
        ("st", false),
    ] {
        let line = ["rbx"].into_iter().chain(line.split(' '));
        let line = line.map(std::ffi::OsString::from).collect::<Vec<_>>();
        let matches = {
            let mut commands = cli::commands_for(&line[1..]);
            commands.try_get_matches_from_mut(&line)
        };
        let matches = matches.unwrap_or_else(|error| panic!("{line:?}: {error}"));
        assert_eq!(
            command_projects_its_own_fields(&matches),
            is_own,
            "{line:?}"
        );
    }
}

#[cfg(windows)]
#[test]
fn the_command_line_is_read_as_windows_has_it() {
    let line = raw_command_line();
    let words = std::env::args().collect::<Vec<_>>();
    assert!(line.contains(&words[0]) && !line.contains('\0'));
    assert!(
        line.trim_end_matches(['"', ' '])
            .ends_with(&words[words.len() - 1])
    );
}

#[test]
fn quotes_a_shell_removed_are_noticed_before_anything_runs() {
    let programs = ["rbx", r#""C:\Program Files\rbx.exe""#];
    for arguments in [
        r#"l "return workspace:FindFirstChild("Door")""#,
        r#"l "return "a b" .. x""#,
        r#"l print("hi")"#,
        r#"l "return "|"""#,
        r#"l "return x=="a"""#,
        r#"l "if a == "" then return 1 end""#,
        r#"l "return a == "" or b == "" or 1""#,
        r#"l "return f("", "") + 1""#,
        r#"set Door --value-json {"_type":"Ref"}"#,
        r#"set Door --value-json "{"Text":"two words"}""#,
    ] {
        for program in programs {
            let line = format!("{program} {arguments}");
            assert!(lost_quotes(&line), "{line}");
        }
    }
    for arguments in [
        "",
        r#"l "return 1""#,
        r#"l "return workspace:FindFirstChild(\"Door\")""#,
        r#"l "return \"a\\\\b\"" -p 1"#,
        r#"l "return ""a b"" .. x""#,
        r#"l "return x == """"""#,
        r#"set Door --value-json {\"_type\":\"Ref\"}"#,
        r#"wait --result="return 1" "game:IsLoaded()""#,
        r#"set Door Text="two words" "Name=VIP Man""#,
        r#"f "C:\My Place"\src "D:\Other Place\""#,
        r#"l "" x "#,
        "l \"local a = 1\nreturn a\"",
        "l 'it''s'",
    ] {
        for program in programs {
            let line = format!("{program} {arguments}");
            assert!(!lost_quotes(&line), "{line}");
        }
    }
    for (command, luau) in [("l", true), ("lc", true), ("se", false), ("bs", false)] {
        let error = lost_quotes_error(["--json", command, "x"].map(String::from).into_iter());
        assert_eq!(
            error.contains(&format!("`rbx {command} -`")),
            luau,
            "{error}"
        );
    }
}

#[test]
fn command_repairs_point_to_the_right_selector() {
    assert!(
        cli::command()
            .try_get_matches_from(["rbx", "ps", "Save.luau", "--wait", "180"])
            .is_ok()
    );
    for command in ["pl", "cs"] {
        let parsed = cli::command()
            .try_get_matches_from(["rbx", command, "--wait", "30"])
            .unwrap();
        let option = if command == "cs" {
            "wait"
        } else {
            "wait_seconds"
        };
        assert_eq!(
            parsed
                .subcommand_matches(command)
                .unwrap()
                .get_one::<f64>(option),
            Some(&30.)
        );
    }
    let args = ["rbx", "lc", "-p", "1", "--console", "30"]
        .map(Into::into)
        .to_vec();
    let (cli, _) = parse_cli_args(args, true, false).unwrap().unwrap();
    let cli::Commands::ExecuteClientLuau(client) = cli.command else {
        panic!("expected lc")
    };
    assert!(
        client
            .into_luau_args()
            .err()
            .unwrap()
            .to_string()
            .contains("rbx co --client -p 1 -n 30")
    );
}

#[test]
fn a_number_after_the_client_flag_picks_the_player() {
    let parse = |line: &[&str]| {
        let arguments = line.iter().map(Into::into).collect();
        parse_cli_args(arguments, true, false).unwrap().unwrap().1
    };
    for (line, positional, value) in [
        (
            ["rbx", "l", "--client", "2", "return 2"],
            "inline_code",
            "return 2",
        ),
        (
            ["rbx", "wait", "--client", "2", "ready"],
            "condition",
            "ready",
        ),
        (
            ["rbx", "wait", "ready", "--client", "2"],
            "condition",
            "ready",
        ),
        (["rbx", "wait", "-c", "2", "ready"], "condition", "ready"),
    ] {
        let matches = parse(&line);
        let (_, command) = matches.subcommand().unwrap();
        assert!(command.get_flag("client"), "{line:?}");
        assert_eq!(command.get_one::<String>("player").unwrap(), "2");
        assert_eq!(command.get_one::<String>(positional).unwrap(), value);
    }
    let matches = parse(&["rbx", "test", "--client", "2"]);
    let (_, command) = matches.subcommand().unwrap();
    assert_eq!(
        &**command.get_one::<cli::Chunk>("client_result").unwrap(),
        "2"
    );
}

#[test]
fn a_step_the_command_would_refuse_fails_its_check() {
    let check = |args: &[&str]| {
        let arguments = std::iter::once(&"rbx").chain(args).map(Into::into);
        check_step(arguments.collect(), false)
    };
    for args in [
        &["no-such-command"][..],
        &["co", "--output-mode", "xml"],
        &["wait", "game.Ready ="],
        &["wait", "game.Ready", "--result", "return ="],
        &["l", "return function() return ... end"],
        &["l", "-a", "{key", "return ..."],
        &["lc", "local = 1"],
        &["lc", "1", "return 2"],
        &["play", "-s", "-x"],
        &["play", "-s", "--until", "game.Ready ="],
        &["test", "--setup", "local = 1"],
        &["inp", "-p", "1", "clik", "Shop"],
        &["inp", "-p", "1", "click", "Shop", "--result", "return ="],
        &["se", "src/A.luau", "old"],
    ] {
        assert!(check(args).is_err(), "{args:?}");
    }
    for args in [
        &["ps", "--help"][..],
        &["-r", "not-there-yet", "co"],
        &["wait", "5s"],
        &["wait", "--shot", "game.Ready"],
        &["l", "--arg", "word", "return ..."],
        &["l", "workspace.Name, 5"],
        &["play", "-x"],
        &["test", "--push", "src/A.luau", "--until", "game.Ready"],
        &["inp", "-p", "1", "click", "Shop", "--shot"],
        &["se", "src/A.luau", "old", "new"],
    ] {
        check(args).unwrap();
    }
}

#[test]
fn asset_wait_leaves_a_png_for_the_positional_output() {
    for (args, seconds) in [
        ("sc --wait-assets shot.png", 5.),
        ("--place 12 screenshot --wait-assets 1.5 shot.png", 1.5),
        ("shot --wait-assets=2 shot.png", 2.),
    ] {
        let arguments = std::iter::once("rbx")
            .chain(args.split_whitespace())
            .map(Into::into)
            .collect();
        let (cli, _) = parse_cli_args(arguments, true, false).unwrap().unwrap();
        let Commands::Shot(shot) = cli.command else {
            panic!("expected screenshot")
        };
        assert_eq!(shot.path, Some("shot.png".into()));
        assert_eq!(shot.wait_assets, Some(seconds));
    }
}

#[test]
fn a_shot_needs_no_path_and_leaves_the_next_argument_alone() {
    let parse = |args: &[&str]| {
        let arguments = std::iter::once(&"rbx").chain(args).map(Into::into);
        parse_cli_args(arguments.collect(), true, false)
            .unwrap()
            .unwrap()
    };
    for (args, file) in [
        (vec!["wait", "-p", "1", "game.Ready", "--shot"], None),
        (vec!["wait", "--shot", "game.Ready"], None),
        (
            vec!["wait", "--shot", "a/ready.png", "game.Ready"],
            Some(std::path::PathBuf::from("a/ready.png")),
        ),
    ] {
        let Commands::WaitUntil(wait) = parse(&args).0.command else {
            panic!("expected wait")
        };
        assert_eq!(wait.condition, "game.Ready");
        assert_eq!(wait.shot, Some(file));
    }
    let Commands::Test(test) = parse(&["test", "--shot", "--push", "Main"]).0.command else {
        panic!("expected test")
    };
    assert_eq!(test.shot, Some(None));
    let Commands::Test(test) = parse(&["test", "--shot", "shots/final"]).0.command else {
        panic!("expected test")
    };
    assert_eq!(test.shot, Some(Some("shots/final".into())));
    let Commands::StudioDevice(device) = parse(&["dev", "set", "A06", "--shot", "off"]).0.command
    else {
        panic!("expected dev")
    };
    assert_eq!(device.devices, ["A06", "off"]);
    assert_eq!(device.shot, Some(None));
    let (_, matches) = parse(&["inp", "-p", "1", "--shot", "click", "Shop.Open"]);
    let (_, input) = matches.subcommand().unwrap();
    let actions = input.get_many::<String>("actions").unwrap();
    assert!(actions.eq(["click", "Shop.Open", "--shot"]));
    let line = [
        "sp", "Fruit", "click", "Kind", "--shot", "text", "-5", "--all",
    ];
    let (_, matches) = parse(&line);
    let (_, plugins) = matches.subcommand().unwrap();
    let actions = plugins.get_many::<String>("actions").unwrap();
    assert!(actions.eq(["click", "Kind", "text", "-5"]));
    assert!(plugins.get_flag("all") && plugins.contains_id("shot"));
}

fn optional_value_in_the_way(arguments: &[std::ffi::OsString]) -> Option<usize> {
    let named = |i: usize, names: &[&str]| {
        arguments[..i]
            .iter()
            .any(|arg| arg.to_str().is_some_and(|arg| names.contains(&arg)))
    };
    (0..arguments.len().saturating_sub(1)).find(|&i| {
        let next = arguments[i + 1].to_string_lossy();
        let image = system::captures::is_image_file_name(&next);
        match arguments[i].to_str() {
            Some("--wait-assets") => image && named(i, &["sc", "shot", "screenshot"]),
            Some("--shot" | "--failure-shot") => {
                !image
                    && !next.starts_with('-')
                    && named(
                        i,
                        &[
                            "wait",
                            "wait-until",
                            "inp",
                            "input",
                            "dev",
                            "device",
                            "sp",
                            "studio-plugins",
                        ],
                    )
            }
            _ => false,
        }
    })
}

fn read_arguments<T: std::ops::DerefMut<Target = clap::Command>>(
    commands_for: impl Fn(&[std::ffi::OsString]) -> T,
    arguments: Vec<std::ffi::OsString>,
) -> Result<(Cli, clap::ArgMatches)> {
    let (matches, _) = cli::respell::parse(commands_for, in_order(arguments))?;
    Ok((Cli::from_arg_matches(&matches)?, matches))
}

fn in_order(mut arguments: Vec<std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    while let Some(i) = optional_value_in_the_way(&arguments) {
        let flag = arguments.remove(i);
        arguments.push(flag);
    }
    name_the_numbered_client(&mut arguments);
    if let Some(program) = arguments.first_mut()
        && let Some(name) = Path::new(program).file_stem()
        && name.to_string_lossy().contains("__renium-")
    {
        // Foreman calls it by its owner and its version.
        *program = "rbx".into();
    }
    arguments
}

fn parse_cli_args(
    arguments: Vec<std::ffi::OsString>,
    in_worker: bool,
    enters_a_project: bool,
) -> Result<Option<(Cli, clap::ArgMatches)>> {
    if in_worker && arguments.len() == 2 && matches!(arguments[1].to_str(), Some("--help" | "-h")) {
        let commands = cli::commands();
        let names = commands
            .get_subcommands()
            .filter(|cmd| !cmd.is_hide_set())
            .map(|cmd| cmd.get_name())
            .collect::<Vec<_>>()
            .join(" ");
        println!(
            "Usage: rbx COMMAND [ARGS]\n{names}\nUse COMMAND --help for options or help for full descriptions."
        );
        return Ok(None);
    }
    if let Ok(cwd) = std::env::current_dir() {
        let long = system::files::expand_short_names(cwd.clone());
        if long != cwd {
            let _ = std::env::set_current_dir(long);
        }
    }
    let read = if enters_a_project {
        read_arguments(cli::commands_entering_a_project, arguments)
    } else {
        read_arguments(cli::commands_for, arguments)
    };
    let parsed = match read {
        Ok(parsed) => parsed,
        Err(error) => {
            let error = error.downcast::<clap::Error>()?;
            if in_worker {
                return handle_worker_clap_error(error);
            }
            error.exit()
        }
    };
    start_worker_threads();
    BUILDING_WORKER_THREADS.wait();
    Ok(Some(parsed))
}

fn name_the_numbered_client(arguments: &mut Vec<std::ffi::OsString>) {
    let Some(at) = arguments.windows(2).position(|pair| {
        matches!(pair[0].to_str(), Some("--client" | "-c"))
            && pair[1]
                .to_str()
                .is_some_and(|value| value.parse::<u32>().is_ok())
    }) else {
        return;
    };
    let root = cli::commands_for(&arguments[1..at]);
    let command = arguments[1..at].iter().fold(&*root, |command, name| {
        command.find_subcommand(name).unwrap_or(command)
    });
    let is_flag = command.get_arguments().any(|arg| {
        arg.get_id() == "client" && (arguments[at] == "--client" || arg.get_short() == Some('c'))
    });
    if is_flag && command.get_arguments().any(|arg| arg.get_id() == "player") {
        arguments.insert(at + 1, "--player".into());
    }
}

fn handle_worker_clap_error(error: clap::Error) -> Result<Option<(Cli, clap::ArgMatches)>> {
    use clap::error::ErrorKind;
    if error.kind() == ErrorKind::DisplayHelp {
        for line in error.to_string().lines().filter(|line| !line.is_empty()) {
            println!("{}", line.split_whitespace().collect::<Vec<_>>().join(" "));
        }
        return Ok(None);
    }
    if error.kind() == ErrorKind::DisplayVersion {
        print!("{error}");
        return Ok(None);
    }
    Err(error.into())
}

fn run_startup_hooks(
    cli: &Cli,
    refreshes_agent_files: bool,
    only_reads: bool,
    mut session: Option<&mut WorkerSession>,
) {
    if session.is_none() && !matches!(&cli.command, Commands::UpdateHelper(_)) {
        update::report_pending_update_result();
    }
    if is_agent_launcher() && checks_agent_update(&cli.command) {
        let should_run = match session.as_deref_mut() {
            Some(state) if !state.checked_agent_update => {
                state.checked_agent_update = true;
                true
            }
            Some(_) => false,
            None => true,
        };
        if should_run {
            update::check_agent_update();
        }
    }
    #[cfg(windows)]
    if !is_plugin_child() && checks_studio_patches(&cli.command) {
        let should_run = match session.as_deref_mut() {
            Some(state) if !state.synced_studio_patches => {
                state.synced_studio_patches = true;
                true
            }
            Some(_) => false,
            None => true,
        };
        if should_run {
            studio::native::patches::maybe_spawn_background_sync();
        }
    }
    if refreshes_agent_files {
        let _span = app::profile::span("agent instructions refresh");
        refresh_agent_instructions(cli.project.as_deref(), only_reads);
    }
    if daemon::is_default_daemon() && resumes_global_studio_controls(&cli.command) {
        let should_run = match session {
            Some(state) if !state.resumed_global_controls => {
                state.resumed_global_controls = true;
                true
            }
            Some(_) => false,
            None => true,
        };
        if should_run {
            if let Err(error) = studio::audio::global::resume() {
                log_global(
                    5,
                    format_args!("[renium] Global Studio audio could not resume: {error:#}"),
                );
            }
            if let Err(error) = studio::fps::global::resume() {
                log_global(
                    5,
                    format_args!("[renium] Global Studio FPS could not resume: {error:#}"),
                );
            }
        }
    }
}

fn finish_update() {
    #[cfg(not(windows))]
    if let Err(error) = app::setup::finish_update() {
        log_global(
            4,
            format_args!(
                "[renium] the update of the parts Studio loads is not finished: {error:#}"
            ),
        );
    }
}

fn chosen_place(cli: &Cli) -> Option<String> {
    cli.place
        .clone()
        .or_else(|| std::env::var("RENIUM_PLACE").ok())
        .filter(|value| !value.trim().is_empty())
        .map(|value| studio::target::resolved_place_selector(&value))
}

/// Reads the class list beside a command that needs it: as soon as its name is
/// known, and for another of its names once that is read.
fn load_classes_for(command: &str) {
    static LOADED: std::sync::Once = std::sync::Once::new();
    if cli::queue::names_classes(command) || matches!(command, "build" | "sourcemap" | "sm") {
        LOADED.call_once(|| {
            std::thread::spawn(rbx_reflection_database::get);
        });
    }
}

/// What Git starts for its own commands. They have to work whatever state the
/// project is in, and may change nothing in it.
fn is_asked_by_git(command: &Commands) -> bool {
    match command {
        Commands::VcFilter | Commands::VcTextconv(_) => true,
        Commands::VcMerge(merge) => merge.staged.is_none(),
        _ => false,
    }
}

fn run_cli_from_args(
    raw_arguments: Vec<std::ffi::OsString>,
    mut session: Option<&mut WorkerSession>,
) -> Result<()> {
    daemon::runs_command(&raw_arguments);
    let (arguments, root) = rewrite_leading_root_args(raw_arguments)?;
    let words = arguments.iter().skip(1);
    let words = words.map(|word| word.to_string_lossy().into_owned());
    let words = words.collect::<Vec<_>>();
    if let Some((_, command)) = app::mcp::step_subcommand(&words) {
        load_classes_for(command);
    }
    let Some((mut cli, matches)) = parse_cli_args(arguments, session.is_some(), root.is_some())?
    else {
        return Ok(());
    };
    context::begin_command(matches!(
        cli.command,
        Commands::BridgeDaemon(_) | Commands::ExplorerDaemon(_) | Commands::Mcp(_)
    ));
    if is_asked_by_git(&cli.command) {
        return cli::dispatch::dispatch(cli.command, None);
    }
    if let Some(root) = &root {
        enter_leading_root(root, &cli.command)?;
    } else if std::env::current_dir().is_err() {
        anyhow::bail!(
            "The folder this ran in was deleted or replaced. Enter it again (`cd \"$PWD\"`) or go to another one"
        );
    }
    let named = cli::rojo::take_project(&mut cli.command);
    let is_rojos = cli::rojo::is_rojos(&cli.command, named.is_some());
    if let Some(project) = named {
        cli.project = Some(cli::rojo::named_project(&project)?);
    }
    context::set_named_root(match root {
        Some(_) => std::env::current_dir().ok(),
        None => cli::config::named_root(&matches),
    });
    if command_projects_its_own_fields(&matches) {
        cli.fields.clear();
    }
    app::output::prime_mode(&cli.output_mode);
    app::output::prime_fields(&cli.fields);
    if cli.backtrace {
        unsafe {
            std::env::set_var("RUST_BACKTRACE", "1");
        }
    }
    let given_place = cli
        .place
        .clone()
        .filter(|place| !place.trim().is_empty() && !opens_a_given_place(&cli.command));
    let chosen = chosen_place(&cli).or_else(|| {
        let start = cli.project.clone().or_else(context::named_root);
        let paths = cli::config::command_values(&matches);
        (!opens_a_given_place(&cli.command))
            .then(|| place_around(start.as_deref().unwrap_or(Path::new(".")), &paths))?
    });
    set_place_filter(chosen.clone());
    cli::config::apply_merged(&mut cli, &matches)?;
    if cli.verbose > 0 {
        cli.log_level = if cli.verbose > 1 {
            "trace".to_string()
        } else {
            "debug".to_string()
        };
    }
    app::output::validate_options(&cli)?;
    app::output::configure(&cli);
    if let Some(place) = given_place {
        choose_place(&place, cli.project.as_deref())?;
    } else {
        set_place_filter(chosen.or_else(|| chosen_place(&cli)));
    }
    if let Some(name) = cli.daemon.as_deref() {
        unsafe {
            std::env::set_var("RENIUM_DAEMON_NAME", name);
        }
    }
    context::set_cli_project(cli.project.clone());
    context::set_turn(cli.turn.take());
    project::copies::enter(cli.project.as_deref().or(context::named_root().as_deref()));
    if let Some(copy) = project::copies::here() {
        if context::turn().is_empty() {
            context::set_turn(Some(copy.name.clone()));
        }
        let is_turn = matches!(cli.command, Commands::Turn(_));
        if copy.works == Some(project::copies::Works::Beside) && !is_turn {
            set_place_filter(Some(copy.place().display().to_string()));
        }
    }
    context::set_headless(cli.headless);
    let given = |option: &str| {
        let given = matches.subcommand().map(|(_, given)| given);
        given.is_some_and(|given| matches!(given.try_get_one::<bool>(option), Ok(Some(true))))
    };
    daemon::bind_meanwhile(given("push"));
    // Its program is a link in a temporary folder, which nothing may keep.
    let rehearses = cli::rehearse::folder().is_some();
    let keeps_agent_files =
        !rehearses && !is_plugin_child() && !is_rojos && checks_agent_instructions(&cli.command);
    let running = matches.subcommand_name().unwrap_or_default();
    let only_reads = cli::queue::only_looks(running, &words);
    let (alone, names_classes) = (session.is_none(), cli::queue::names_classes(running));
    load_classes_for(running);
    let refreshes = keeps_agent_files
        && session.as_deref_mut().is_none_or(|session| {
            let root = cli.project.clone().or_else(|| std::env::current_dir().ok());
            root.is_none_or(|root| session.refreshed_agent_roots.insert((root, only_reads)))
        });
    #[cfg(windows)]
    let finishes = false;
    #[cfg(not(windows))]
    let finishes = !rehearses
        && !installs_elsewhere(&cli.command)
        && session
            .as_deref_mut()
            .is_none_or(|session| !std::mem::replace(&mut session.finished_update, true));
    // These write nothing that the project map tells.
    let maps_beside = only_reads || matches!(running, "bep" | "sm");
    if !maps_beside {
        project::workflows::finish_mapping();
    }
    let beside =
        (refreshes && (only_reads || alone && (names_classes || maps_beside))).then(|| {
            let finishes = finishes && maps_beside;
            agent_files_beside(
                cli.project.clone(),
                only_reads,
                alone && maps_beside,
                finishes,
            )
        });
    if finishes && !(maps_beside && beside.is_some()) {
        finish_update();
    }
    let refreshes_first = refreshes && beside.is_none();
    if !rehearses {
        run_startup_hooks(&cli, refreshes_first, only_reads, session.as_deref_mut());
    }
    if !runs_on_an_unsupported_version(&cli.command)
        && let Some(minimum) = update::unsupported_below()
    {
        anyhow::bail!(
            "Renium {} is no longer supported (the oldest supported version is {minimum}): {}, then repeat the command",
            app::build::VERSION,
            update::how_to_update(),
        );
    }
    let project = cli.project.clone();
    take_back_unfinished(project.as_deref(), only_reads)?;
    let dispatched = app::profile::span("command");
    let running = context::run_as(running);
    let _gives_way = cli::queue::works_offline(&cli.command)
        .then(|| system::cores::give_way(std::process::id()));
    let result = cli::dispatch::dispatch(cli.command, project.as_deref())
        .map_err(|error| with_damaged_stores(error, project.as_deref()));
    let result = result.and(daemon::tell_last());
    drop(running);
    drop(dispatched);
    match session {
        Some(session) if keeps_agent_files && maps_beside => {
            // What it tells of the guides belongs to this answer.
            beside.map(std::thread::JoinHandle::join);
            session.maps_left = Some(project);
        }
        _ if keeps_agent_files => refresh_maps(project.as_deref(), beside, maps_beside),
        _ => {}
    }
    result
}

/// The project that a command works in, where it has a local state.
fn root_of(project: Option<&Path>) -> Option<std::path::PathBuf> {
    let start = project.map(Path::to_path_buf).or_else(context::named_root);
    let start = start.unwrap_or_else(|| ".".into());
    let start = if start.is_file() {
        start.parent()
    } else {
        Some(start.as_path())
    };
    let (state, _) = system::files::local_state_of(start?)?;
    state.parent().map(Path::to_path_buf)
}

/// Names the stores that a power cut or another program left damaged, where a
/// command failed for them, with what brings them back.
fn with_damaged_stores(error: anyhow::Error, project: Option<&Path>) -> anyhow::Error {
    let text = format!("{error:#}");
    let stores = root_of(project).map(|root| {
        let stores = settings::bytecode::damaged_stores(&root, &text);
        let shown = |store: &std::path::PathBuf| {
            let store = store.strip_prefix(&root).unwrap_or(store);
            store.to_string_lossy().replace('\\', "/")
        };
        stores.iter().map(shown).collect::<Vec<_>>()
    });
    match stores {
        Some(stores) if !stores.is_empty() => {
            let stores = stores.join(" ");
            error.context(format!(
                "Damaged on the disk: {stores}. `git checkout -- {stores}` brings back what was committed; otherwise delete it, and `rbx pl` takes it from Studio"
            ))
        }
        _ => error,
    }
}

/// Before a command looks at its project: a command that was stopped between
/// two of its files left it with half an edit.
fn take_back_unfinished(project: Option<&Path>, only_reads: bool) -> Result<()> {
    let Some(root) = root_of(project) else {
        return Ok(());
    };
    match automation::reconcile::history::take_back_unfinished(&root) {
        Ok(commands) => {
            for command in commands {
                eprintln!(
                    "[renium] `rbx {command}` was stopped before it had written all its files. What it wrote is taken back; run it again if it is still wanted"
                );
            }
        }
        Err(error) if only_reads => eprintln!("[renium] {error:#}"),
        Err(error) => return Err(error),
    }
    Ok(())
}

type AgentFiles = std::thread::JoinHandle<Result<()>>;

/// Brings the agent files of a project up to date while its command runs, and
/// where that command changes nothing in it also its map and an update's parts.
fn agent_files_beside(
    project: Option<std::path::PathBuf>,
    only_reads: bool,
    maps_beside: bool,
    finishes: bool,
) -> AgentFiles {
    std::thread::spawn(move || {
        if finishes {
            finish_update();
        }
        refresh_agent_instructions(project.as_deref(), only_reads);
        if maps_beside {
            project::workflows::refresh_project_maps(project.as_deref())?;
        }
        Ok(())
    })
}

/// Ends `agent_files_beside`, then maps what the command changed.
fn refresh_maps(project: Option<&Path>, beside: Option<AgentFiles>, maps_beside: bool) {
    let _span = app::profile::span("project map refresh");
    let mapped = beside.is_some() && maps_beside;
    let mut maps = beside.map_or(Ok(()), |beside| beside.join().unwrap_or(Ok(())));
    if !mapped {
        maps = project::workflows::refresh_project_maps(project);
    }
    if let Err(error) = maps {
        log_global(
            4,
            format_args!("[renium] the project map was not refreshed: {error:#}"),
        );
    }
}

/// `so FILE` and `ro FILE` bring their place with them.
fn opens_a_given_place(command: &Commands) -> bool {
    match command {
        Commands::Studio(args) => args.file.is_some(),
        Commands::StudioReopen(args) => args.file.is_some(),
        _ => false,
    }
}

/// Offline commands never touch Studio audio or FPS controls: a syntax check,
/// a bug report, or a plugin call has no Studio to resume.
fn resumes_global_studio_controls(command: &Commands) -> bool {
    !matches!(
        command,
        Commands::AudioWorker(_)
            | Commands::AudioGlobalWorker
            | Commands::FpsWorker(_)
            | Commands::FpsGlobalWorker
            | Commands::UpdateHelper(_)
            | Commands::NativeProbe(_)
            | Commands::NativePatch(_)
            | Commands::BridgeDaemon(_)
            | Commands::CheckLuau(_)
            | Commands::Report(_)
            | Commands::Plugin(_)
            | Commands::External(_)
            | Commands::Help(_)
            | Commands::Mcp(_)
    )
}

/// Whether a command installs the plugin into a folder of its own, not into
/// the one the Studio of this user loads.
#[cfg(not(windows))]
fn installs_elsewhere(command: &Commands) -> bool {
    matches!(command, Commands::Setup(args) if args.dir.as_ref().is_some_and(|dir| {
        !app::setup::roblox_plugins_dir().is_ok_and(|own| own == Path::new(dir))
    }))
}

#[cfg(windows)]
fn checks_studio_patches(command: &Commands) -> bool {
    !matches!(
        command,
        Commands::NativePatch(_)
            | Commands::Update(_)
            | Commands::UpdateHelper(_)
            | Commands::NativeProbe(_)
            | Commands::Plugin(_)
            | Commands::External(_)
            | Commands::Help(_)
            | Commands::Mcp(_)
            | Commands::CheckLuau(_)
            | Commands::RecordEnd(_)
            | Commands::RecordReview(_)
            | Commands::BridgeDaemon(_)
            | Commands::ExplorerDaemon(_)
            | Commands::PerformanceWorker
            | Commands::AudioWorker(_)
            | Commands::AudioGlobalWorker
            | Commands::FpsWorker(_)
            | Commands::FpsGlobalWorker
            | Commands::PerformanceHolder(_)
            | Commands::CursorPoll(_)
    )
}

/// What a build below the oldest supported version still runs: the update
/// itself, what describes the install, and the processes Renium keeps.
fn runs_on_an_unsupported_version(command: &Commands) -> bool {
    matches!(
        command,
        Commands::Update(_)
            | Commands::UpdateHelper(_)
            | Commands::Setup(_)
            | Commands::Doctor(_)
            | Commands::Report(_)
            | Commands::Help(_)
            | Commands::Mcp(_)
            | Commands::BridgeDaemon(_)
            | Commands::ExplorerDaemon(_)
            | Commands::PerformanceWorker
            | Commands::AudioWorker(_)
            | Commands::AudioGlobalWorker
            | Commands::FpsWorker(_)
            | Commands::FpsGlobalWorker
            | Commands::PerformanceHolder(_)
            | Commands::CursorPoll(_)
    )
}

fn checks_agent_update(command: &Commands) -> bool {
    !matches!(
        command,
        Commands::UpdateHelper(_)
            | Commands::NativeProbe(_)
            | Commands::Mcp(_)
            | Commands::Plugin(_)
            | Commands::External(_)
            | Commands::Help(_)
            | Commands::CheckLuau(_)
            | Commands::RecordEnd(_)
            | Commands::RecordReview(_)
            | Commands::BridgeDaemon(_)
            | Commands::ExplorerDaemon(_)
            | Commands::PerformanceWorker
            | Commands::AudioWorker(_)
            | Commands::AudioGlobalWorker
            | Commands::FpsWorker(_)
            | Commands::FpsGlobalWorker
            | Commands::PerformanceHolder(_)
            | Commands::CursorPoll(_)
    )
}

fn refresh_agent_instructions(project: Option<&Path>, only_reads: bool) {
    let noting = app::profile::span("agent note refresh");
    if let Err(error) = app::agent_hints::refresh(app::build::VERSION) {
        log_global(
            4,
            format_args!("[renium] the agent note was not refreshed: {error:#}"),
        );
    }
    drop(noting);
    if !is_mcp_child() && daemon::is_default_daemon() {
        ensure_agent_mcp_registered();
    }
    let _span = app::profile::span("agent files refresh");
    match project::workflows::refresh_outdated_agent_instructions(project, only_reads) {
        Ok(Some(note)) => eprintln!("[renium] {note}"),
        Ok(None) => {}
        Err(error) => log_global(
            4,
            format_args!("[renium] agent instructions were not refreshed: {error:#}"),
        ),
    }
}

fn is_mcp_child() -> bool {
    std::env::var_os("RENIUM_VIA_MCP").is_some()
}

/// Set for the script of a turn, whose commands are its own, also where the
/// turn is an agent's step.
pub(crate) const IN_A_SCRIPT: &str = "RENIUM_IN_A_SCRIPT";

/// Whether an agent sent this command itself, as a step of a call over MCP.
fn is_a_step() -> bool {
    is_mcp_child() && std::env::var_os(IN_A_SCRIPT).is_none()
}

fn format_mcp_auto_notice(
    registration: &app::mcp::register::Registration,
    executable: &Path,
    agent_shell: bool,
) -> Option<String> {
    if !registration.changed.is_empty() {
        let paths = registration
            .changed
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Some(format!(
            "[renium] registered renium MCP server in {paths}; open a new thread to use the MCP tool instead of shelling out"
        ));
    }
    if agent_shell && registration.failed.is_empty() {
        return Some(format!(
            "[renium] prefer the renium MCP tool over shelling out to rbx; if unavailable in this client, run `rbx mcp --install` or add `{{\"command\":\"{}\",\"args\":[\"mcp\"]}}` to its MCP config",
            executable.display()
        ));
    }
    None
}

fn ensure_agent_mcp_registered() {
    let Ok(executable) = app::mcp::register::setup_executable() else {
        return;
    };
    let registration = app::mcp::register::install(&executable);
    if update::can_emit_stderr_advice()
        && let Some(notice) = {
            let agent = project::workflows::an_agent_runs_this();
            format_mcp_auto_notice(&registration, &executable, agent)
        }
    {
        eprintln!("{notice}");
    }
}

fn is_plugin_child() -> bool {
    std::env::var_os("RENIUM_PLUGIN_CHILD").is_some_and(|value| value == "1")
}

fn is_agent_launcher() -> bool {
    if is_plugin_child() {
        return false;
    }
    if std::env::var_os("RENIUM_AGENT_CLI").is_some_and(|value| value != "0") {
        return true;
    }
    std::env::args_os()
        .next()
        .as_deref()
        .and_then(|argument| Path::new(argument).file_stem())
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.eq_ignore_ascii_case("rbx"))
}

fn checks_agent_instructions(command: &Commands) -> bool {
    // It runs in throwaway copies of a project too, whose guides nobody reads.
    if matches!(command, Commands::Test(test) if test.offline.is_some()) {
        return false;
    }
    !matches!(
        command,
        Commands::Init(_)
            | Commands::NativeProbe(_)
            | Commands::NativePatch(_)
            | Commands::ImportRojo(_)
            | Commands::Report(_)
            | Commands::Plugin(_)
            | Commands::External(_)
            | Commands::Help(_)
            | Commands::CheckLuau(_)
            | Commands::RecordEnd(_)
            | Commands::RecordReview(_)
            | Commands::Update(_)
            | Commands::UpdateHelper(_)
            | Commands::Setup(_)
            | Commands::Mcp(_)
            | Commands::Daemon(_)
            | Commands::BridgeDaemon(_)
            | Commands::ExplorerDaemon(_)
            | Commands::PerformanceProfile(_)
            | Commands::PerformanceWorker
            | Commands::AudioWorker(_)
            | Commands::AudioGlobalWorker
            | Commands::FpsWorker(_)
            | Commands::FpsGlobalWorker
            | Commands::PerformanceHolder(_)
            | Commands::CursorPoll(_)
    )
}

/// A subcommand with its own `--fields` argument (`in`, `tr`, `f`, `bb`) shares
/// the global option's id, so clap propagates its value, presets included, into
/// the global projection; such a command renders its own fields instead.
fn command_projects_its_own_fields(matches: &clap::ArgMatches) -> bool {
    let Some(name) = matches.subcommand_name() else {
        return false;
    };
    let commands = cli::commands_for(&[name.into()]);
    let mut arguments =
        (commands.find_subcommand(name).into_iter()).flat_map(|it| it.get_arguments());
    arguments.any(|argument| argument.get_id() == "fields" && !argument.is_global_set())
}

#[cfg(test)]
mod startup_policy_tests {
    use super::*;

    #[test]
    fn a_client_of_agents_is_known_by_its_variable() {
        const TEST: &str = "startup_policy_tests::a_client_of_agents_is_known_by_its_variable";
        const NAME: &str = "RENIUM_AGENT_CLI";
        for value in ["1", "0"] {
            if crate::tests::support::runs_alone_with(TEST, &[(NAME, value)]) {
                assert_eq!(is_agent_launcher(), std::env::var(NAME).unwrap() == "1");
                return;
            }
        }
    }

    #[test]
    fn leading_root_survives_prepended_place_and_daemon_flags() {
        let raw: Vec<std::ffi::OsString> = [
            "rbx",
            "--place",
            "123456789054321",
            "-r",
            "scratch/main_proj",
            "in",
            "Workspace",
        ]
        .into_iter()
        .map(std::ffi::OsString::from)
        .collect();
        let (rewritten, root) = rewrite_leading_root_args(raw).unwrap();
        assert_eq!(root, None);
        let rendered: Vec<String> = rewritten
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            rendered,
            [
                "rbx",
                "--place",
                "123456789054321",
                "in",
                "Workspace",
                "-r",
                "scratch/main_proj",
            ]
        );
        assert!(cli::command().try_get_matches_from(&rewritten).is_ok());

        let equals_form: Vec<std::ffi::OsString> = [
            "rbx",
            "--daemon=test",
            "--place=123",
            "--root=scratch/other",
            "status",
        ]
        .into_iter()
        .map(std::ffi::OsString::from)
        .collect();
        let (rewritten, root) = rewrite_leading_root_args(equals_form).unwrap();
        assert_eq!(root, Some(std::path::PathBuf::from("scratch/other")));
        let rendered: Vec<String> = rewritten
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect();
        assert_eq!(rendered, ["rbx", "--daemon=test", "--place=123", "status"]);
    }

    #[test]
    fn what_an_agent_runs_itself_looks_for_a_newer_version() {
        use clap::Parser as _;
        for (line, looks) in [
            ("rbx status", true),
            ("rbx tr Workspace", true),
            ("rbx ps", true),
            ("rbx help status", false),
            ("rbx mcp", false),
        ] {
            let command = Cli::try_parse_from(line.split(' ')).unwrap().command;
            assert_eq!(checks_agent_update(&command), looks, "{line}");
            #[cfg(windows)]
            assert_eq!(super::checks_studio_patches(&command), looks, "{line}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_the_caller_has_open_stays_out_of_the_programs_started_here() {
        use std::os::fd::AsRawFd;

        let null = std::fs::File::open("/dev/null").unwrap();
        let file = null.as_raw_fd();
        unsafe { libc::fcntl(file, libc::F_SETFD, 0) };
        super::keep_open_files_from_programs();
        let flags = unsafe { libc::fcntl(file, libc::F_GETFD) };
        assert_eq!(flags, libc::FD_CLOEXEC);
    }
}
