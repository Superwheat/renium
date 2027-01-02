//! What Renium on Linux and the Windows Renium it keeps in Studio's Wine say
//! to each other. A message names a line, on which one thread of the helper
//! answers in turn and keeps what it prepared, and carries its parts as they
//! are, so that a capture is not packed or copied on its way.
use std::io::{self, Read, Write};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::probes::Unjudged;
use super::{FunctionFailure, HistoryHookUnavailable, NativeOperationUnavailable};
use crate::studio::native::capture::{AmbiguousCaptureUniqueIds, CaptureUnavailable};

/// The command the helper is started with.
pub(crate) const COMMAND: &str = "native-host";
/// What stands behind that where it logs every step.
pub(super) const LOGS: &str = "logs";
/// What the helper logs last, before the code that its Studio ended with.
pub(super) const ENDED: &str = "[renium] Studio's exit code: ";
/// The line the helper says on which Studio it serves.
pub(super) const GREETING: u32 = 0;

pub(super) type Parts = Vec<Vec<u8>>;

pub(super) fn send(out: &mut impl Write, line: u32, parts: &[&[u8]]) -> io::Result<()> {
    let mut head = Vec::with_capacity(8 + parts.len() * 8);
    head.extend_from_slice(&line.to_le_bytes());
    head.extend_from_slice(&(parts.len() as u32).to_le_bytes());
    for part in parts {
        head.extend_from_slice(&(part.len() as u64).to_le_bytes());
    }
    for part in parts {
        if head.len() + part.len() > 4096 {
            out.write_all(&head)?;
            head.clear();
        }
        if part.len() > 4096 {
            out.write_all(part)?;
        } else {
            head.extend_from_slice(part);
        }
    }
    out.write_all(&head)?;
    out.flush()
}

/// The next message, or nothing once the other side has ended.
pub(super) fn receive(input: &mut impl Read) -> io::Result<Option<(u32, Parts)>> {
    let mut head = [0; 8];
    match input.read_exact(&mut head) {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        read => read?,
    }
    let (line, count) = head.split_at(4);
    let number = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().expect("four bytes"));
    let mut sizes = vec![[0; 8]; number(count) as usize];
    for size in &mut sizes {
        input.read_exact(size)?;
    }
    let parts = sizes.into_iter().map(|size| {
        let size = u64::from_le_bytes(size);
        let mut part = Vec::with_capacity(size as usize);
        if input.by_ref().take(size).read_to_end(&mut part)? as u64 != size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(part)
    });
    Ok(Some((number(line), parts.collect::<io::Result<_>>()?)))
}

pub(super) fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    rmp_serde::to_vec_named(value).context("Could not pack a native request")
}

pub(super) fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T> {
    rmp_serde::from_slice(bytes).context("Could not read a native request")
}

#[derive(Clone, Copy, Deserialize, Serialize)]
enum Kind {
    Other,
    Unavailable,
    History,
    Capture { attempts: usize },
    Ambiguous { nil: usize, duplicates: usize },
    Function { code: u32, sent: Option<bool> },
    RunningOnly,
    Unsupported,
}

/// An error on its way, of the kind its receiver tells apart.
#[derive(Deserialize, Serialize)]
pub(crate) struct Problem {
    kind: Kind,
    text: String,
    /// What was said around it, the innermost first.
    context: Vec<String>,
}

impl From<&anyhow::Error> for Problem {
    fn from(error: &anyhow::Error) -> Self {
        let known = None
            .or_else(|| {
                let error = error.downcast_ref::<NativeOperationUnavailable>()?;
                Some((Kind::Unavailable, error.0.clone(), error.to_string()))
            })
            .or_else(|| {
                let error = error.downcast_ref::<HistoryHookUnavailable>()?;
                Some((Kind::History, error.0.clone(), error.to_string()))
            })
            .or_else(|| {
                let error = error.downcast_ref::<CaptureUnavailable>()?;
                let kind = Kind::Capture {
                    attempts: error.attempts,
                };
                Some((kind, error.reason.clone(), error.to_string()))
            })
            .or_else(|| {
                let error = error.downcast_ref::<AmbiguousCaptureUniqueIds>()?;
                let kind = Kind::Ambiguous {
                    nil: error.nil,
                    duplicates: error.duplicates,
                };
                Some((kind, String::new(), error.to_string()))
            })
            .or_else(|| {
                let error = error.downcast_ref::<FunctionFailure>()?;
                let kind = Kind::Function {
                    code: error.code,
                    sent: error.sent,
                };
                Some((kind, error.message.clone(), error.to_string()))
            })
            .or_else(|| {
                let error = error.downcast_ref::<Unjudged>()?;
                let (kind, text) = match error {
                    Unjudged::RunningOnly(text) => (Kind::RunningOnly, text),
                    Unjudged::Unsupported(text) => (Kind::Unsupported, text),
                };
                Some((kind, (*text).to_owned(), error.to_string()))
            });
        let mut chain = error.chain().map(ToString::to_string).collect::<Vec<_>>();
        let (kind, text) = match known {
            Some((kind, text, shown)) => {
                chain.truncate(chain.iter().position(|said| *said == shown).unwrap_or(0));
                (kind, text)
            }
            None => (Kind::Other, chain.pop().unwrap_or_default()),
        };
        chain.reverse();
        Self {
            kind,
            text,
            context: chain,
        }
    }
}

impl From<Problem> for anyhow::Error {
    fn from(problem: Problem) -> Self {
        let text = problem.text;
        let error = match problem.kind {
            Kind::Other => anyhow::Error::msg(text),
            Kind::Unavailable => NativeOperationUnavailable(text).into(),
            Kind::History => HistoryHookUnavailable(text).into(),
            Kind::Capture { attempts } => CaptureUnavailable {
                attempts,
                reason: text,
            }
            .into(),
            Kind::Ambiguous { nil, duplicates } => {
                AmbiguousCaptureUniqueIds { nil, duplicates }.into()
            }
            Kind::Function { code, sent } => FunctionFailure {
                code,
                sent,
                message: text,
            }
            .into(),
            // The few reasons a probe has are texts of the program.
            Kind::RunningOnly => Unjudged::RunningOnly(text.leak()).into(),
            Kind::Unsupported => Unjudged::Unsupported(text.leak()).into(),
        };
        problem.context.into_iter().fold(error, Self::context)
    }
}

/// Every call that takes and gives plain values, with the function of the
/// Windows Renium that does it. The others are in `linux` and `host`.
macro_rules! calls {
    ($with:ident) => {
        $with! {
            studio_window_title() -> String = crate::studio::input::studio_window_title;
            enlarge_small_view(view: [f64; 2]) -> () = crate::studio::input::enlarge_small_view;
            find_view() -> Option<i64> = super::windows::find_view;
            view_place(view: i64) -> Option<(Place, Frame)> = crate::studio::input::view_place;
            restore_minimized() -> () = crate::studio::input::restore_minimized;
            studio_build_number() -> u32 = super::studio_build_number;
            probe_operation(title: &str, operation: NativeOperation) -> Value = super::probes::run;
            probe_studio_file(studio: &Path, operation: NativeOperation) -> Value = probe_studio_file;
            studio_file_build(studio: &Path) -> u32 = studio_file_build;
            prepare_context(title: &str) -> () = super::prepare_context;
            search_ahead() -> () = super::search_ahead;
            prepare_service_reader() -> () = super::prepare_service_reader;
            keep_layout() -> () = super::keep_layout;
            find_panels() -> () = super::find_panels;
            protect_process() -> () = windows_launch::protect_process;
            protect_started() -> () = windows_launch::protect_started;
            protect_children(starts: bool, early_players: bool) -> () = windows_launch::protect_children;
            hold_panels(starts: bool) -> () = windows_launch::hold_panels;
            note_settings_change() -> () = super::note_settings_change;
            watch_auto_recovery_dialog() -> () = watch_auto_recovery_dialog;
            suppress_package_notices() -> () = super::suppress_package_notices;
            keep_selection_across_undo() -> () = super::keep_selection_across_undo;
            set_permission(from: u8, to: u8) -> () = super::windows::set_permission;
            separate_saves_port() -> Option<u16> = super::separate_saves_port;
            separate_saves(test: Option<u32>, port: u16, token: &str, closed: Option<i64>) -> () = super::separate_saves;
            restore_saves() -> () = super::restore_saves;
            try_scripts(swaps: &[crate::studio::native::test_copy::Swap]) -> () = super::try_scripts;
            scripts_tried() -> () = super::scripts_tried;
            skip_waits(test: &str) -> () = super::skip_waits;
            weaken(ask: super::Weaken) -> [u64; 2] = super::weaken;
            register_history(title: &str, token: &str) -> () = register_history;
            observe_terrain(title: &str, relay_path: &[String], catch_up: bool) -> () = super::observe_terrain;
            platform_package_action(title: &str, target: &PackageTarget, action: PackageAction, timeout: Duration) -> PackageActionResult = super::platform_package_action;
            evidence() -> Value = evidence;
            hang_box(stop: bool) -> bool = hang_box;
            live_gamepad(runtime: &str) -> Option<String> = super::live_gamepad;
            connect_gamepad_session(runtime: &str, init: &GamepadInitialState) -> GamepadSessionReady = super::connect_gamepad_session;
            set_gamepad_slot(runtime: &str, slot: &str) -> () = super::set_gamepad_slot;
            set_gamepad_connected(runtime: &str, connected: bool) -> () = super::set_gamepad_connected;
            play_gamepad(runtime: &str, actions: &[(usize, GamepadAction)]) -> Played = play_gamepad;
            release_gamepad_inputs(runtime: &str) -> bool = super::release_gamepad_inputs;
            prune_gamepads(active: &[String]) -> () = prune_gamepads;
            disconnect_gamepads(runtimes: &[String]) -> () = disconnect_gamepads;
            open_native_input(runtime: &str, init: &GamepadInitialState) -> () = super::open_native_input;
            send_native_input(runtime: &str, input: &NativeInput, down: bool) -> bool = super::send_native_input;
            release_inputs(runtime: &str) -> () = release_inputs;
            platform_trigger_studio_action(title: &str, action: &str) -> StudioActionOutcome = super::platform_trigger_studio_action;
            platform_studio_plugins(request: &str) -> String = super::platform_studio_plugins;
            platform_studio_drawn(widgets: &[String]) -> Vec<super::DrawnPanel> = super::platform_studio_drawn;
        }
    };
}
pub(super) use calls;

/// What Renium on Linux asks for beside the plain calls: the name, what goes
/// with it, and how many parts of bytes. The test of `linux` asks for all of
/// it in this order, and the one of `host` reads each of them.
#[cfg(test)]
pub(super) const ASKED: &[(&str, &str, usize)] = &[
    (
        "property",
        r#"[0,["Place",["Workspace","Part"],[1,2],"Size",{"secs":1,"nanos":0}]]"#,
        0,
    ),
    ("property.writable", "[0,null]", 0),
    ("property.remaining", "[0,null]", 0),
    ("property.read", "[0,null]", 0),
    ("property.write", r#"[0,"1, 1, 1"]"#, 0),
    ("property.function", r#"[0,["Place","GetMass",[1]]]"#, 0),
    ("property.call", r#"[0,{"secs":1,"nanos":0}]"#, 0),
    ("drop", "0", 0),
    (
        "terrain",
        r#"[0,["Place",["Workspace","Part"],[1,2],{"secs":1,"nanos":0}]]"#,
        0,
    ),
    ("terrain.expect", r#"[0,"voxels"]"#, 0),
    ("terrain.lock", r#"[0,"token"]"#, 0),
    ("terrain.write", r#"[0,["token",true,false,false]]"#, 1),
    ("terrain.write", r#"[0,["token",true,true,true]]"#, 2),
    ("drop", "0", 0),
    (
        "batch",
        r#"[0,["Place",[[["Workspace","Part"],[1,2]]],{"secs":1,"nanos":0}]]"#,
        0,
    ),
    (
        "batch.terrain",
        r#"[1,[0,0,"Place",{"secs":1,"nanos":0}]]"#,
        0,
    ),
    ("drop", "1", 0),
    ("batch.history", r#"[0,["Place","token",true]]"#, 0),
    (
        "batch.fields",
        r#"[0,[[{"target":0,"class":"Part","property":"Size","text":"1, 1, 1"},{"target":0,"class":"Part","property":"Sise","text":null}],"token",{"secs":1,"nanos":0}]]"#,
        0,
    ),
    ("drop", "0", 0),
    ("guard", r#"[0,["Place",["Workspace"],null]]"#, 0),
    ("guard.finish", "[0,null]", 0),
    ("drop", "0", 0),
    (
        "guard",
        r#"[0,["Place",["Workspace"],["Workspace","Part"]]]"#,
        0,
    ),
    ("guard.finish", "[0,null]", 0),
    ("drop", "0", 0),
    ("publish", r#"[0,["Place",11,12,true]]"#, 0),
    ("publish.run", "[0,null]", 0),
    ("drop", "0", 0),
    ("fps", "[0,null]", 0),
    ("fps.step", r#"[0,{"cap":60}]"#, 0),
    ("drop", "0", 0),
    ("audio", "[0,null]", 0),
    ("audio.step", r#"[0,"mute"]"#, 0),
    ("drop", "0", 0),
    ("heard", "[0,null]", 0),
    ("drop", "0", 0),
    ("mouse", "[0,true]", 0),
    ("drop", "0", 0),
    ("film", r#"[0,["memory","Film",60.0]]"#, 0),
    ("drop", "0", 0),
    ("film", r#"[0,["memory","Whole",0.0]]"#, 0),
    ("drop", "0", 0),
    (
        "studio_post",
        r#"["address","text/plain",{"declared":1}]"#,
        1,
    ),
    ("write_snapshot", r#"["Place",null,"snapshot.rbxl"]"#, 0),
    (
        "write_snapshot",
        r#"["Place","Lighting","snapshot.rbxl"]"#,
        0,
    ),
    (
        "probe_studio_file",
        r#"["Z:\\studio\\RobloxStudioBeta.exe","snapshot"]"#,
        0,
    ),
    (
        "studio_file_build",
        r#"["Z:\\studio\\RobloxStudioBeta.exe"]"#,
        0,
    ),
    (
        "play_gamepad",
        r#"["client",[[4,{"Button":{"name":"ButtonA","key_code":1000,"pressed":true}}]]]"#,
        0,
    ),
    ("play_gamepad", r#"["client",[[5,{"Wait":{"ms":5}}]]]"#, 0),
    ("prune_gamepads", r#"[["client"]]"#, 0),
    ("disconnect_gamepads", r#"[["client"]]"#, 0),
    ("release_inputs", r#"["client"]"#, 0),
    ("hang_box", "[true]", 0),
    ("evidence", "null", 0),
    (
        "platform_package_action",
        r#"["Place",{"path_segments":["Workspace","Part"],"path_ordinals":[1,2],"expected_version":3},"Desync",{"secs":1,"nanos":0}]"#,
        0,
    ),
    ("platform_studio_drawn", r#"[["Toolbox"]]"#, 0),
    ("tap", "[0,null]", 0),
    ("tap.drain", "[0,null]", 0),
    ("tap.stop", "[0,null]", 0),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_and_what_an_error_tells_apart_arrive_as_they_were_sent() {
        let known: [anyhow::Error; 6] = [
            NativeOperationUnavailable("0 implementations".into()).into(),
            HistoryHookUnavailable("no hook".into()).into(),
            CaptureUnavailable {
                attempts: 3,
                reason: "the DataModel changed".into(),
            }
            .into(),
            AmbiguousCaptureUniqueIds {
                nil: 1,
                duplicates: 2,
            }
            .into(),
            Unjudged::RunningOnly("its windows").into(),
            anyhow::anyhow!("timed out"),
        ];
        let large = vec![7; 100_000];
        for error in known.map(|error| error.context("inner").context("outer")) {
            let said = encode(&Problem::from(&error)).unwrap();
            let mut pipe = Vec::new();
            send(&mut pipe, 9, &[&said, &[], &large]).unwrap();
            send(&mut pipe, 10, &[]).unwrap();
            let mut pipe = pipe.as_slice();
            let (line, parts) = receive(&mut pipe).unwrap().unwrap();
            assert_eq!((line, &parts[1..]), (9, &[Vec::new(), large.clone()][..]));
            assert_eq!(receive(&mut pipe).unwrap(), Some((10, Vec::new())));
            assert_eq!(receive(&mut pipe).unwrap(), None);
            let arrived = anyhow::Error::from(decode::<Problem>(&parts[0]).unwrap());
            assert_eq!(format!("{arrived:#}"), format!("{error:#}"));
            let kinds = |error: &anyhow::Error| {
                [
                    error.is::<NativeOperationUnavailable>(),
                    error.is::<HistoryHookUnavailable>(),
                    error.is::<CaptureUnavailable>(),
                    error.is::<AmbiguousCaptureUniqueIds>(),
                    error.is::<Unjudged>(),
                ]
            };
            assert_eq!(kinds(&arrived), kinds(&error));
        }
    }
}
