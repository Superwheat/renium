//! Studio draws one frame in four of a window that lost focus. What times
//! frames runs with that hold lifted, and says so where it could not be.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use super::luau_without_strings_and_comments;
use crate::studio::bridge::{BridgeServer, BridgeTarget};
use crate::studio::fps::{self, Lift};
use crate::studio::headless;
use crate::system::cores;

/// Whether a chunk times frames: it names a frame signal, and it reads a
/// clock, counts, or uses the time the signal gives.
pub(super) fn times_frames(code: &str) -> bool {
    static SIGNAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(?:RenderStepped|Heartbeat|Stepped|PreRender|PreAnimation|PreSimulation|PostSimulation|BindToRenderStep)\b")
            .expect("valid signal pattern")
    });
    static TIMING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"\b(?:clock|tick|time|now|GetServerTimeNow)\s*\(\s*\)",
            r"|\+=?\s*1\b",
            r"|\b(?:dt|delta\w*)\b",
            r"|\b(?:Connect\w*|Once)\s*\(\s*function\s*\(\s*\w",
            r"|(?:[=,(]|\breturn\s)\s*(?:[\w.:]|\(\s*\))*:\s*Wait\s*\(",
        ))
        .expect("valid timing pattern")
    });
    if !SIGNAL.is_match(code) {
        return false;
    }
    let code = luau_without_strings_and_comments(code);
    SIGNAL.is_match(&code) && TIMING.is_match(&code)
}

/// Whether what a chunk started goes on timing after the chunk returned.
pub(super) fn goes_on(code: &str) -> bool {
    static STARTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(?:Connect\w*|BindToRenderStep|spawn|defer|delay)\b")
            .expect("valid start pattern")
    });
    STARTS.is_match(code)
        && !["Disconnect", "Unbind"]
            .iter()
            .any(|end| code.contains(end))
}

/// What a Studio has while it is measured: every frame it can draw, and one
/// group of processors.
pub(super) struct Measured {
    _lift: Option<Lift>,
    pub(super) held: Option<cores::Held>,
}

impl Measured {
    pub(super) fn begin(pid: u32) -> Self {
        Self {
            _lift: fps::lift(pid).ok(),
            held: cores::hold(pid),
        }
    }
}

pub(super) fn lift(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
) -> Option<Measured> {
    let pid = bridge.studio_pid_for_selector(target, player).ok()?;
    Some(Measured::begin(pid))
}

/// Puts into words what the plugin counted as `held`: how many frames a
/// second the window drew when Studio held it back all the same.
pub(super) fn say_held(result: &mut Value, player: Option<&str>) {
    let Some(held) = result.get_mut("held") else {
        return;
    };
    let (Some(drawn), Some(fps)) = (held["drawn"].as_u64(), held["fps"].as_u64()) else {
        return;
    };
    let player = player.map(|player| format!(" -p {player}"));
    let way = format!(
        "`rbx fps unlock{}` lifts that or says why it cannot; then measure again",
        player.unwrap_or_default()
    );
    *held = json!(format!(
        "Studio drew {drawn} of {fps} frames a second, as its window is not the active one. What was measured leaves out the drawing of the others and compares only with what was held like this. {way}"
    ));
}

/// Says so where Studio has no window: it draws there only for `perf` and for
/// pictures, not for what times frames itself.
pub(super) fn say_undrawn(
    result: &mut Value,
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
) {
    let pid = bridge.studio_pid_for_selector(target, player).ok();
    if pid
        .and_then(headless::of)
        .is_some_and(|session| session.is_windowless())
    {
        result["held"] = json!(
            "Studio has no window here and drew nothing meanwhile, so these frames do not count the drawing. Where there is a graphics card, `rbx perf -p 1 --seconds 5` does"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chunk_that_times_frames_is_told_from_one_that_waits_for_one() {
        for code in [
            "local t=os.clock() for i=1,240 do game:GetService('RunService').RenderStepped:Wait() end return (os.clock()-t)/240*1000",
            "local n=0 RS.RenderStepped:Connect(function() n+=1 end) task.wait(5) return n/5",
            "_G.l={} game:GetService('RunService').Heartbeat:Connect(function(step) table.insert(_G.l, step) end)",
            "local l={} for i=1,60 do l[i]=RunService.Heartbeat:Wait() end return l",
            "return game:GetService('RunService').PreRender:Wait()",
            "RS:BindToRenderStep('x', 1, function(dt) worst = math.max(worst, dt) end)",
        ] {
            assert!(times_frames(code), "{code}");
        }
        for code in [
            "for i=1,3 do game:GetService('RunService').RenderStepped:Wait() end return me.Position",
            "local t=os.clock() repeat task.wait() until done or os.clock()-t>5",
            "print('Heartbeat', os.clock()) -- RenderStepped",
            "return workspace.Heartbeat",
        ] {
            assert!(!times_frames(code), "{code}");
        }
        assert!(goes_on("RS.Heartbeat:Connect(f)"));
        assert!(!goes_on(
            "local c=RS.Heartbeat:Connect(f) task.wait(3) c:Disconnect()"
        ));

        let mut result = json!({ "held": { "drawn": 15, "fps": 60 } });
        say_held(&mut result, Some("Ann"));
        let said = result["held"].as_str().unwrap();
        assert!(
            said.starts_with("Studio drew 15 of 60 frames a second"),
            "{said}"
        );
        let mut whole = json!({ "fps": 60 });
        say_held(&mut whole, None);
        assert_eq!(whole, json!({ "fps": 60 }));
    }
}
