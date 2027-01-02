use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::app::output::log_global;
use crate::settings::bytecode::blocks::bulk_diff;
use crate::system::LockRecover;

/// Commands come in runs: a store edit, a push, a pull. What the last one
/// freed goes back to the system once nothing has run for this long. On a
/// place of 200,000 instances a pull peaks near 9 GB; five seconds after it
/// the daemon is back under 300 MB.
const IDLE_BEFORE_RELEASE: Duration = Duration::from_secs(5);
pub(crate) const HEAVY_REQUEST: Duration = Duration::from_millis(50);
const PAYLOAD_CACHE_IDLE_LIMIT: Duration = Duration::from_secs(5 * 60);

struct ActiveRequest {
    id: u64,
    thread: std::thread::ThreadId,
    operation: &'static str,
    started: Instant,
    project: Option<String>,
    phase: &'static str,
    progress: Instant,
}
static ACTIVE_REQUESTS: Mutex<Vec<ActiveRequest>> = Mutex::new(Vec::new());

pub(crate) fn request_phase(phase: &'static str, project: Option<String>) {
    let tid = std::thread::current().id();
    if let Some(active) = ACTIVE_REQUESTS
        .lock_recover()
        .iter_mut()
        .rev()
        .find(|r| r.thread == tid)
    {
        if project.is_some() {
            active.project = project;
        }
        active.phase = phase;
        active.progress = Instant::now();
    }
}

pub(crate) fn request_status(exclude: &str) -> serde_json::Value {
    ACTIVE_REQUESTS.lock_recover().iter().filter(|r|r.operation!=exclude).map(|r|serde_json::json!({
        "op":r.operation,"seconds":r.started.elapsed().as_secs(),"project":r.project,"phase":r.phase,"phaseMs":r.progress.elapsed().as_millis(),
    })).collect()
}

#[test]
fn queued_operations_retain_their_project_and_leave_on_drop() {
    let guard = begin_request("test-project-query");
    request_phase("queued for Studio", Some("test-project".to_owned()));
    request_phase("queued for project", None);
    let status = request_status("cap");
    let row = status
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["op"] == "test-project-query")
        .unwrap();
    assert_eq!(row["project"], "test-project");
    assert_eq!(row["phase"], "queued for project");
    drop(guard);
    assert!(
        !request_status("cap")
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["op"] == "test-project-query")
    );
}

#[test]
fn a_daemon_ends_after_its_work_and_begins_none() {
    let test = "daemon::memory::a_daemon_ends_after_its_work_and_begins_none";
    if !crate::tests::support::runs_in_its_own_process(test) {
        return;
    }
    let works = |operation: &str| operation != "bind";
    let _waits = begin_request("bind");
    let work = begin_request("luau");
    assert!(!stop_serving(Duration::ZERO, works) && !ends());
    drop(work);
    assert!(stop_serving(Duration::ZERO, works) && ends());
}

#[test]
fn what_makes_the_next_sync_fast_goes_after_five_minutes_without_one() {
    let test = "daemon::memory::what_makes_the_next_sync_fast_goes_after_five_minutes_without_one";
    if !crate::tests::support::runs_in_its_own_process(test) {
        return;
    }
    use crate::snapshot::export::{bridge_text_payload_insert, bridge_text_payload_known};
    let held = || bridge_text_payload_known("slot").is_some();
    bridge_text_payload_insert("slot", "hash".into(), "what Studio sent last");
    note_work_finished();
    *LAST_FINISHED.lock_recover() = Instant::now().checked_sub(IDLE_BEFORE_RELEASE);
    release_when_idle();
    assert!(!RELEASE_PENDING.load(Ordering::Relaxed));
    release_after(Duration::from_secs(5 * 60 - 1));
    assert!(held());
    release_after(Duration::from_secs(5 * 60));
    assert!(!held());
}

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(0);
static RELEASE_PENDING: AtomicBool = AtomicBool::new(false);
static PAYLOAD_CACHES_HELD: AtomicBool = AtomicBool::new(false);
static LAST_FINISHED: Mutex<Option<Instant>> = Mutex::new(None);
static LAST_REQUEST: Mutex<Option<Instant>> = Mutex::new(None);

pub(crate) struct RequestGuard {
    id: u64,
    started: Instant,
}

pub(crate) fn begin_request(operation: &'static str) -> RequestGuard {
    let guard = RequestGuard {
        id: NEXT_REQUEST.fetch_add(1, Ordering::Relaxed),
        started: Instant::now(),
    };
    ACTIVE_REQUESTS.lock_recover().push(ActiveRequest {
        id: guard.id,
        thread: std::thread::current().id(),
        operation,
        started: guard.started,
        project: None,
        phase: "binding",
        progress: guard.started,
    });
    guard
}

/// A request waiting for its turn, listed with the ones being served until
/// it is dropped.
pub(crate) struct QueuedRequest(u64);

pub(crate) fn queue_request(operation: &'static str, project: Option<String>) -> QueuedRequest {
    let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    let now = Instant::now();
    ACTIVE_REQUESTS.lock_recover().push(ActiveRequest {
        id,
        thread: std::thread::current().id(),
        operation,
        started: now,
        project,
        phase: "queued for Studio",
        progress: now,
    });
    QueuedRequest(id)
}

impl Drop for QueuedRequest {
    fn drop(&mut self) {
        ACTIVE_REQUESTS.lock_recover().retain(|r| r.id != self.0);
    }
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        ACTIVE_REQUESTS.lock_recover().retain(|r| r.id != self.id);
        *LAST_REQUEST.lock_recover() = Some(Instant::now());
        if self.started.elapsed() >= HEAVY_REQUEST {
            note_work_finished();
        }
    }
}

/// The operations the daemon is serving, longest-running first.
pub(crate) fn active_requests() -> Vec<(&'static str, Duration)> {
    let requests = ACTIVE_REQUESTS.lock_recover();
    let now = Instant::now();
    let mut active = requests
        .iter()
        .map(|r| (r.operation, now.saturating_duration_since(r.started)))
        .collect::<Vec<_>>();
    drop(requests);
    active.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    active
}

/// How long the daemon has served no request, or None while it serves one.
pub(crate) fn quiet_for() -> Option<Duration> {
    if !ACTIVE_REQUESTS.lock_recover().is_empty() {
        return None;
    }
    let last = *LAST_REQUEST.lock_recover();
    Some(last.map_or_else(uptime, |last| last.elapsed()))
}

/// Whether this daemon is about to end: it begins no request any more.
static ENDS: AtomicBool = AtomicBool::new(false);

/// Has no request begin from here on, if none that `counts` is served and
/// `quiet` has passed since the last one.
pub(crate) fn stop_serving(quiet: Duration, counts: impl Fn(&str) -> bool) -> bool {
    let active = ACTIVE_REQUESTS.lock_recover();
    let passed = LAST_REQUEST.lock_recover().map(|last| last.elapsed());
    let ends =
        !active.iter().any(|r| counts(r.operation)) && passed.is_none_or(|passed| passed >= quiet);
    ENDS.store(ends, Ordering::Relaxed);
    ends
}

pub(crate) fn serve_on() {
    ENDS.store(false, Ordering::Relaxed);
}

/// Asked with the guard of a request, which `stop_serving` would have seen.
pub(crate) fn ends() -> bool {
    ENDS.load(Ordering::Relaxed)
}

pub(crate) fn after_background_work() {
    collect_thread_heap();
    note_work_finished();
}

fn note_work_finished() {
    *LAST_FINISHED.lock_recover() = Some(Instant::now());
    RELEASE_PENDING.store(true, Ordering::Relaxed);
    PAYLOAD_CACHES_HELD.store(true, Ordering::Relaxed);
}

pub(crate) fn release_when_idle() {
    crate::system::pools::let_go();
    if !ACTIVE_REQUESTS.lock_recover().is_empty() {
        return;
    }
    let Some(idle_for) = LAST_FINISHED
        .lock_recover()
        .map(|finished| finished.elapsed())
    else {
        return;
    };
    release_after(idle_for);
}

fn release_after(idle_for: Duration) {
    let idle_before_release = std::env::var("RENIUM_IDLE_RELEASE_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .map_or(IDLE_BEFORE_RELEASE, Duration::from_millis);
    if RELEASE_PENDING.load(Ordering::Relaxed) && idle_for >= idle_before_release {
        RELEASE_PENDING.store(false, Ordering::Relaxed);
        bulk_diff::rest_held_trees();
        release_now();
    }
    if PAYLOAD_CACHES_HELD.load(Ordering::Relaxed) && idle_for >= PAYLOAD_CACHE_IDLE_LIMIT {
        PAYLOAD_CACHES_HELD.store(false, Ordering::Relaxed);
        let (payload_bytes, projections) = drop_payload_caches();
        release_now();
        log_global(
            3,
            format_args!(
                "[renium] dropped idle caches after {} minutes: payloads {:.1} MB, {projections} projections",
                PAYLOAD_CACHE_IDLE_LIMIT.as_secs() / 60,
                payload_bytes as f64 / (1024.0 * 1024.0)
            ),
        );
    }
}

/// Decoded stores stay (their own entry, instance and byte limits bound them);
/// projections are keyed by project and have no limit of their own.
fn drop_payload_caches() -> (usize, usize) {
    let payload_bytes = crate::snapshot::export::drop_bridge_text_payload_cache()
        + crate::studio::native::editor::drop_native_payload_cache();
    crate::snapshot::export::rest_sent_stages();
    (
        payload_bytes,
        crate::project::config::drop_projection_cache(),
    )
}

/// Leaves only what a daemon at rest keeps, all freed memory given back.
pub(crate) fn drop_caches() {
    drop_payload_caches();
    bulk_diff::rest_held_trees();
    release_between_phases();
    release_libraries();
}

/// The bytes that go back to the system when this process ends, in memory or
/// moved out of it; 0 where the system does not say.
#[cfg(target_os = "linux")]
pub(crate) fn held() -> u64 {
    let areas = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    let own = ["Private_Clean:", "Private_Dirty:", "Swap:"];
    let sizes = areas.lines().filter_map(|line| {
        let (kind, size) = line.split_once(char::is_whitespace)?;
        let size = size.trim().strip_suffix(" kB")?.parse::<u64>().ok()?;
        own.contains(&kind).then_some(size << 10)
    });
    sizes.sum()
}

#[cfg(windows)]
pub(crate) fn held() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: the structure is plain numbers and tells its own size.
    unsafe {
        let mut counters: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        counters.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let filled =
            GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), counters.cb);
        match filled {
            0 => 0,
            _ => counters.PrivateUsage as u64,
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn held() -> u64 {
    crate::system::held::footprint(std::process::id()).unwrap_or(0)
}

#[test]
fn what_the_process_holds_counts_memory_in_use() {
    if crate::tests::support::is_wine() {
        return;
    }
    let test = "daemon::memory::what_the_process_holds_counts_memory_in_use";
    if !crate::tests::support::runs_in_its_own_process(test) {
        return;
    }
    let before = held();
    let taken = std::hint::black_box(vec![1u8; 256 << 20]);
    let grown = held().saturating_sub(before) >> 20;
    drop(taken);
    assert!(before > 0 && grown > 150, "{grown} MB of 256 were seen");
}

static STARTED: OnceLock<Instant> = OnceLock::new();

/// Records the daemon's start; `uptime` measures from it.
pub(crate) fn mark_started() {
    let _ = STARTED.set(Instant::now());
}

/// Time since `mark_started`; a daemon that has not marked its start yet
/// counts as just started.
pub(crate) fn uptime() -> Duration {
    STARTED.get().map_or(Duration::ZERO, Instant::elapsed)
}

fn release_now() {
    serde_json::let_go_of_dropped();
    rayon::spawn_broadcast(|_| collect_thread_heap());
    collect_thread_heap();
    release_libraries();
}

/// Gives back what the libraries of the system and of a graphics card freed.
/// They do not use Renium's allocator but glibc's, which keeps what is free in
/// an area of its own for every few threads: 30 MB more with a recording that
/// ran on another thread than those before it.
pub(crate) fn release_libraries() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: it may run beside any use of that allocator.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Returns the memory a finished phase of a command freed to the system
/// before its next phase allocates as much again: the allocator keeps freed
/// pages for reuse, and what one phase freed across many threads is not
/// where the next one allocates. Runs synchronously across all Rayon worker
/// threads so pages are actually returned before the next phase begins.
pub(crate) fn release_between_phases() {
    serde_json::let_go_of_dropped();
    rayon::broadcast(|_| collect_thread_heap());
    collect_thread_heap();
}

pub(crate) fn collect_thread_heap() {
    unsafe { libmimalloc_sys::mi_collect(true) };
}
