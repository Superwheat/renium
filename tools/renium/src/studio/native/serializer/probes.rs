//! Operation-scoped compatibility evidence. A version is diagnostic metadata,
//! never permission to call into an engine. Only read-only probes grant access.
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(target_os = "linux")]
use super::linux as platform;
#[cfg(target_os = "macos")]
use super::macos as platform;
#[cfg(windows)]
use super::windows as platform;
use crate::system::LockRecover;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum NativeOperation {
    TaskQueue,
    Snapshot,
    Capture,
    ServiceReader,
    DescriptorBinding,
    FunctionCalls,
    History,
    Terrain,
    TerrainObservation,
    AttributeObservation,
    UndoSelection,
    PackageNotices,
    TextureMemory,
    PackageActions,
    StudioActions,
    PublishAs,
    AudioGate,
    FpsUnlock,
    SeparateSaves,
    Input,
    Gamepad,
    ViewportCapture,
    Recording,
    LayoutSaving,
    BackgroundLaunch,
    InstanceLimit,
    SignIn,
    ShaderCache,
    MemoryAreas,
    Pace,
    WeakPlayer,
    TestPanels,
    MeshWait,
    SettingsWait,
    TestCopy,
    PlayerInput,
}

/// What Studio calls the parts of its sign-in, in both of its builds.
#[cfg(not(target_os = "linux"))]
pub(super) const SIGN_IN_NAMES: [&str; 5] = [
    "RobloxStudioAuth",
    "accessToken",
    "expiresAtSecSinceEpoch",
    "oauth2RefreshToken",
    "RefreshingAccessTokenMutex",
];

/// The texts of Studio's functions that fetch content and that do a data
/// model's tasks one by one, in both of its builds.
#[cfg(any(not(target_os = "linux"), test))]
pub(super) const FETCHES_CONTENT: &str = "[FLog::ContentProviderRequests] CacheableContentProvider fetch cached assetId {} of type {} took {} ms";
#[cfg(any(not(target_os = "linux"), test))]
pub(super) const DOES_TASKS: &str = "[FLog::DataModelJobs] Process tasks start";

/// The step of a test that waits for the settings of the account, and a text of
/// every function that a task waits with, in both of its builds.
#[cfg(any(not(target_os = "linux"), test))]
pub(super) const SETTINGS_STEP: &str = "WaitForUserSettingsReady";
#[cfg(any(not(target_os = "linux"), test))]
pub(super) const TASK_WAITS: &str = "Tasks: Future invalidated multiple times";

/// A text of the function that gives an ordinary Play its copy of the place,
/// and those that begin the parts of a place file, in both of its builds.
#[cfg(any(not(target_os = "linux"), test))]
pub(super) const LOADS_COPY: &str = "DataModelLoader::loadPlaySoloServer";
#[cfg(any(not(target_os = "linux"), test))]
pub(super) const CHUNKS: [&str; 4] = ["INST", "PROP", "PRNT", "END"];

/// What a player may play with: what Renium calls it, what it calls the field
/// that keeps it, and the property that tells a game of it.
#[cfg(any(not(target_os = "linux"), test))]
pub(super) const PLAYS_WITH: [(&str, &str, &str); 2] = [
    ("keyboard", "has-keyboard", "KeyboardEnabled"),
    ("mouse", "has-mouse", "MouseEnabled"),
];
#[cfg(any(not(target_os = "linux"), test))]
pub(super) const PLATFORM: &str = "GetPlatform";

impl NativeOperation {
    pub(crate) const ALL: [Self; 36] = [
        Self::TaskQueue,
        Self::Snapshot,
        Self::Capture,
        Self::ServiceReader,
        Self::DescriptorBinding,
        Self::FunctionCalls,
        Self::History,
        Self::Terrain,
        Self::TerrainObservation,
        Self::AttributeObservation,
        Self::UndoSelection,
        Self::PackageNotices,
        Self::TextureMemory,
        Self::PackageActions,
        Self::StudioActions,
        Self::PublishAs,
        Self::AudioGate,
        Self::FpsUnlock,
        Self::SeparateSaves,
        Self::Input,
        Self::Gamepad,
        Self::ViewportCapture,
        Self::Recording,
        Self::LayoutSaving,
        Self::BackgroundLaunch,
        Self::InstanceLimit,
        Self::SignIn,
        Self::ShaderCache,
        Self::MemoryAreas,
        Self::Pace,
        Self::WeakPlayer,
        Self::TestPanels,
        Self::MeshWait,
        Self::SettingsWait,
        Self::TestCopy,
        Self::PlayerInput,
    ];

    fn fallback(self) -> &'static str {
        match self {
            Self::TaskQueue => "plugin operations; native property access is unavailable",
            Self::Snapshot | Self::Capture => {
                "plugin serialization; preserve the saved base for unreadable fields"
            }
            Self::ServiceReader => "plugin binary import",
            Self::DescriptorBinding => {
                "plugin properties where accessible; protected properties report unavailable"
            }
            Self::FunctionCalls => "report unavailable; no call is made",
            Self::History => "explicit transaction rollback",
            Self::Terrain => "plugin voxel API where lossless; otherwise retain pending changes",
            Self::TerrainObservation => "plugin Terrain observation",
            Self::AttributeObservation => "plugin attribute observation",
            Self::UndoSelection => "Studio default undo selection",
            Self::PackageNotices => "targeted dialog watcher",
            Self::TextureMemory => {
                "`rbx perf assets` is unavailable; `rbx perf --seconds N` still gives texture memory as a whole"
            }
            Self::PackageActions => "plugin package actions where supported",
            Self::StudioActions => {
                "bridge commands where supported; `rbx save` works only in a Studio without a window"
            }
            Self::PublishAs => "use Publish to Roblox As in Studio",
            Self::AudioGate => "audible output",
            Self::FpsUnlock => "Studio default frame rate pacing",
            Self::SeparateSaves => "Play refuses to start with separate saves",
            Self::Input => "bridge input",
            Self::Gamepad => {
                "no virtual gamepad, keys Roblox binds itself or hotbar clicks; other keys and clicks work"
            }
            Self::ViewportCapture => "bridge capture",
            Self::Recording => "recordings of what the window shows, at the size it has there",
            Self::LayoutSaving => "Studio saves its layout when a window closes normally",
            Self::BackgroundLaunch => {
                "Studio may take the focus when it starts, and the mouse for a game in the background"
            }
            Self::InstanceLimit => {
                "Studio refuses another window once enough are open, and a test on a busy computer can start without its arguments"
            }
            Self::SignIn => {
                "Studio's own lock; Studios that start together can still sign the user out"
            }
            Self::ShaderCache => "the graphics driver's shader cache stays in Studio's memory",
            Self::MemoryAreas => {
                "where Linux allows a process 65,530 memory areas, Studio can crash after long work on a large place"
            }
            Self::Pace => "commands wait in a test as long as the game takes",
            Self::WeakPlayer => {
                "no player of a test gets a slow line or processor; delay, jitter and loss still work"
            }
            Self::TestPanels => "a test loads all of Studio's own panels before it runs",
            Self::MeshWait => {
                "Studio can stand still for good when a test ends while its game makes a mesh"
            }
            Self::SettingsWait => {
                "a test that begins before Studio knows the settings of the account can stay without its player"
            }
            Self::TestCopy => {
                "a test with `--with` or `--random` has a server of its own, in two more windows"
            }
            Self::PlayerInput => {
                "the game of a simulated phone or console sees a keyboard and a mouse after some seconds"
            }
        }
    }
}

/// Studio's own flags that Renium sets before it starts another window.
#[cfg(not(target_os = "linux"))]
pub(super) fn instance_limit(names: impl Fn(&str) -> bool) -> Result<Value> {
    let flags = crate::studio::native::patches::STUDIO_FLAGS.map(|(name, _)| name);
    for flag in flags {
        anyhow::ensure!(
            names(flag.trim_start_matches("FInt")),
            "This Studio build no longer has the flag {flag}"
        );
    }
    Ok(json!({"flags": flags, "contract": "Studio's local flag file; no engine offsets"}))
}

/// Why an operation has no verdict about this Studio build.
#[derive(Debug)]
pub(crate) enum Unjudged {
    /// The name of what only a running Studio shows.
    RunningOnly(&'static str),
    /// Renium has no such operation on this platform, or not in this Studio as
    /// it runs now.
    Unsupported(&'static str),
}

impl std::fmt::Display for Unjudged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RunningOnly(what) => write!(f, "Only a running Studio shows {what}"),
            Self::Unsupported(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for Unjudged {}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProbeVerdict {
    pub(crate) operation: NativeOperation,
    pub(crate) verdict: &'static str,
    pub(crate) reason: String,
    pub(crate) readings: Value,
    pub(crate) fallback: &'static str,
}

impl ProbeVerdict {
    pub(super) fn from_result(operation: NativeOperation, result: &Result<Value>) -> Self {
        let (verdict, reason, readings) = match result {
            Ok(readings) => (
                "native",
                match readings["runningOnly"].as_str() {
                    Some(rest) => format!(
                        "Read-only structural probe passed; only a running Studio shows {rest}"
                    ),
                    None => "Read-only structural probe passed".into(),
                },
                readings.clone(),
            ),
            Err(error) => (
                match error.downcast_ref() {
                    Some(Unjudged::RunningOnly(_)) => "runningOnly",
                    Some(Unjudged::Unsupported(_)) => "unsupported",
                    None => "degraded",
                },
                format!("{error:#}"),
                Value::Null,
            ),
        };
        Self {
            operation,
            verdict,
            reason,
            readings,
            fallback: operation.fallback(),
        }
    }

    fn unprobed(operation: NativeOperation) -> Self {
        Self {
            operation,
            verdict: "unprobed",
            reason: "Not requested in this process session".into(),
            readings: Value::Null,
            fallback: operation.fallback(),
        }
    }
}

#[derive(Default)]
struct SessionEvidence {
    identity: String,
    verdicts: HashMap<NativeOperation, ProbeVerdict>,
}

static EVIDENCE: OnceLock<Mutex<HashMap<u32, SessionEvidence>>> = OnceLock::new();

pub(crate) fn record(pid: u32, operation: NativeOperation, result: &Result<Value>) {
    let identity = crate::app::update::process_start_identity(pid).unwrap_or_default();
    let mut sessions = EVIDENCE.get_or_init(Default::default).lock_recover();
    let session = sessions.entry(pid).or_default();
    if session.identity != identity {
        *session = SessionEvidence {
            identity,
            ..Default::default()
        };
    }
    session
        .verdicts
        .insert(operation, ProbeVerdict::from_result(operation, result));
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn has_passed(pid: u32, operation: NativeOperation) -> bool {
    let Some(identity) = crate::app::update::process_start_identity(pid) else {
        return false;
    };
    let sessions = EVIDENCE.get_or_init(Default::default).lock_recover();
    sessions
        .get(&pid)
        .filter(|session| session.identity == identity)
        .and_then(|session| session.verdicts.get(&operation))
        .is_some_and(|verdict| verdict.verdict == "native")
}

pub(crate) fn cached(pid: u32) -> Value {
    let identity = crate::app::update::process_start_identity(pid);
    #[cfg(target_os = "linux")]
    if let Some(mut known) = platform::known(pid) {
        known["pid"] = json!(pid);
        known["processIdentity"] = json!(identity);
        return known;
    }
    let sessions = EVIDENCE.get_or_init(Default::default).lock_recover();
    let current = sessions
        .get(&pid)
        .filter(|session| session.identity == identity.as_deref().unwrap_or_default());
    let operations = NativeOperation::ALL
        .into_iter()
        .map(|operation| {
            current
                .and_then(|session| session.verdicts.get(&operation))
                .cloned()
                .unwrap_or_else(|| ProbeVerdict::unprobed(operation))
        })
        .collect::<Vec<_>>();
    json!({ "pid": pid, "processIdentity": identity, "processAlive": identity.is_some(), "readOnly": true, "operations": operations })
}

pub(crate) fn run(pid: u32, title: &str, operation: NativeOperation) -> Result<Value> {
    let result = platform::probe_operation(pid, title, operation);
    record(pid, operation, &result);
    result
}

fn file_report(studio: &Path) -> Result<Value> {
    anyhow::ensure!(
        studio.is_file(),
        "Studio executable does not exist: {}",
        studio.display()
    );
    let operations = NativeOperation::ALL
        .into_iter()
        .map(|operation| {
            ProbeVerdict::from_result(operation, &platform::probe_file(studio, operation))
        })
        .collect::<Vec<_>>();
    Ok(
        json!({ "studio": studio, "build": platform::file_build_number(studio).ok(), "readOnly": true, "operations": operations }),
    )
}

pub(crate) fn command(args: crate::cli::NativeProbeArgs) -> Result<()> {
    let mut report = match &args.studio {
        Some(studio) => file_report(studio)?,
        None => process_report(&args)?,
    };
    report["ok"] = json!(report["operations"].as_array().is_some_and(|rows| {
        rows.iter()
            .all(|row| !matches!(row["verdict"].as_str(), Some("degraded" | "unprobed")))
    }));
    crate::app::output::print_json_output(&report, false)?;
    anyhow::ensure!(
        !args.require_native || report["ok"] == true,
        "Native compatibility probes failed; see the per-operation report"
    );
    Ok(())
}

fn process_report(args: &crate::cli::NativeProbeArgs) -> Result<Value> {
    let pid = if let Some(executable) = &args.launch {
        let file = args
            .file
            .as_ref()
            .expect("clap requires --file with --launch");
        anyhow::ensure!(
            file.is_file(),
            "Scratch place does not exist: {}",
            file.display()
        );
        crate::project::workflows::spawn_studio(executable, &[file.as_os_str()], None)?
    } else {
        args.pid.expect("clap requires --pid or --launch")
    };
    let requested_title = args.title.as_deref().unwrap_or_default();
    if args.launch.is_some() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while std::time::Instant::now() < deadline {
            if super::target_name(pid, requested_title)
                .is_ok_and(|title| run(pid, &title, NativeOperation::DescriptorBinding).is_ok())
            {
                break;
            }
            if !crate::daemon::is_process_alive(pid) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
    let title =
        super::target_name(pid, requested_title).unwrap_or_else(|_| requested_title.to_string());
    for operation in NativeOperation::ALL {
        let _ = run(pid, &title, operation);
    }
    let mut report = cached(pid);
    report["build"] = super::studio_build_number(pid)
        .ok()
        .map_or(Value::Null, |build| json!(build));
    report["target"] = json!(title);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failing_probe_does_not_grant_or_revoke_other_operations() {
        let pid = std::process::id();
        record(
            pid,
            NativeOperation::Capture,
            &Err(anyhow::anyhow!("serializer ABI changed")),
        );
        record(
            pid,
            NativeOperation::PackageNotices,
            &Ok(json!({"flag": 123})),
        );
        let report = cached(pid);
        let rows = report["operations"].as_array().unwrap();
        assert!(rows.iter().any(|row| row["operation"] == "capture"
            && row["verdict"] == "degraded"
            && row["reason"] == "serializer ABI changed"));
        assert!(
            rows.iter()
                .any(|row| row["operation"] == "packageNotices" && row["verdict"] == "native")
        );
        for operation in ["terrain", "publishAs"] {
            assert!(
                rows.iter()
                    .any(|row| row["operation"] == operation && row["verdict"] == "unprobed")
            );
        }
    }

    #[test]
    fn a_reading_no_file_holds_is_not_a_defect_of_that_build() {
        let judge = |result| {
            let row = ProbeVerdict::from_result(NativeOperation::Input, &result);
            (row.verdict, row.reason)
        };
        for (result, verdict, reason) in [
            (
                Err(Unjudged::RunningOnly("its windows").into()),
                "runningOnly",
                "Only a running Studio shows its windows",
            ),
            (
                Err(Unjudged::Unsupported("Windows only").into()),
                "unsupported",
                "Windows only",
            ),
            (
                Err(anyhow::anyhow!("0 candidates")),
                "degraded",
                "0 candidates",
            ),
            (
                Ok(json!({"slot": 8, "runningOnly": "its queue"})),
                "native",
                "Read-only structural probe passed; only a running Studio shows its queue",
            ),
        ] {
            assert_eq!(judge(result), (verdict, reason.to_owned()));
        }
    }
}
