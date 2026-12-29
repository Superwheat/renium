//! What Renium has already for what a chunk sets out to do by hand, told once
//! to each agent, at the moment it begins.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use regex::Regex;

use super::frames;
use crate::system::LockRecover;

const COSTS: &str = "`rbx perf scene -p 1 --all` tells what every single thing in view costs and how sure each number is (`scene -p 1 PATH...` only those), and `rbx perf -p 1 --variant NAME LUAU` compares states you switch: `rbx docs performance`";
const MEMORY: &str = "`rbx perf assets -p 1` lists the textures, meshes and sounds in memory by size with who uses them, `rbx perf --repeat N LUAU` what every run leaves behind, `rbx perf heap` which script holds it: `rbx docs performance`";
const LISTENERS: &str = "what this chunk connected or scheduled ends 120 s after it; `--detach NAME --lifetime SECONDS` keeps it longer: `rbx docs runtime listeners`";

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("valid pattern")
}

/// What to say of a chunk; `is_kept` when it ran in Play without a name of
/// its own.
fn fitting(code: &str, is_kept: bool) -> Option<&'static str> {
    static COUNTERS: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"\b(?:Render[CG]PUFrameTime|SceneDrawcallCount|SceneTriangleCount)\b")
    });
    static SWITCHES: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r"\.(?:Enabled|Parent|Visible|CastShadow|Transparency|LocalTransparencyModifier|Brightness|GlobalShadows)\s*=[^=]",
        )
    });
    static HELD: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"\b(?:Get(?:Total)?MemoryUsageMb\w*|gcinfo)\b"));
    if SWITCHES.is_match(code) && (COUNTERS.is_match(code) || frames::times_frames(code)) {
        Some(COSTS)
    } else if HELD.is_match(code) {
        Some(MEMORY)
    } else {
        (is_kept && frames::goes_on(code)).then_some(LISTENERS)
    }
}

/// The advice for this chunk, unless the agent that sent it had it before.
pub(super) fn advice(code: &str, is_kept: bool) -> Option<&'static str> {
    static TOLD: LazyLock<Mutex<HashSet<(String, &str)>>> = LazyLock::new(Mutex::default);
    let advice = fitting(code, is_kept)?;
    let agent = crate::daemon::request_caller().unwrap_or_default().agent;
    TOLD.lock_recover()
        .insert((agent, advice))
        .then_some(advice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chunk_that_does_by_hand_what_renium_has_is_told_so_once() {
        for (code, is_kept, told) in [
            (
                "for _, v in list do v.Parent = nil task.wait(1) out[v] = Stats.RenderGPUFrameTime v.Parent = home end",
                true,
                Some(COSTS),
            ),
            (
                "light.Enabled = false local t = os.clock() for i = 1, 60 do RunService.RenderStepped:Wait() end return os.clock() - t",
                true,
                Some(COSTS),
            ),
            (
                "return game:GetService('Stats'):GetTotalMemoryUsageMb()",
                false,
                Some(MEMORY),
            ),
            (
                "_G.n = 0 workspace.Pad.Touched:Connect(function() _G.n += 1 end)",
                true,
                Some(LISTENERS),
            ),
            ("workspace.Pad.Touched:Connect(print)", false, None),
            ("workspace.Lamp.Light.Enabled = false", true, None),
            (
                "return game:GetService('Stats').RenderGPUFrameTime",
                true,
                None,
            ),
        ] {
            assert_eq!(fitting(code, is_kept), told, "{code}");
        }
        let code = "return gcinfo()";
        assert_eq!(
            [advice(code, true), advice(code, true)],
            [Some(MEMORY), None]
        );
    }
}
