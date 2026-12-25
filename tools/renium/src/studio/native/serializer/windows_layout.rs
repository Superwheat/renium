//! What the launch library takes over in a Studio to save its layout, to keep
//! its windows in the background, to leave the user's mouse alone there and to
//! keep the user signed in: functions named in the library's own source, which
//! Studio imports and its Qt libraries export. It also keeps the shader cache
//! of the graphics driver out of Studio's memory and counts what it did.
use super::super::host;
use super::super::probes::SIGN_IN_NAMES;
use super::fps::remote_export_address;
use super::*;
use crate::project::workflows::windows_launch;
use serde_json::{Value, json};

const LAYOUT_SOURCE: &str = include_str!("../../../../native/renium_layout_windows.h");
const LAUNCH_SOURCE: &str = include_str!("../../../../native/renium_launch_windows.cpp");
const NAMES: [&str; 4] = [
    "LayoutSettings",
    "window_geometry_ribbon",
    "window_state_beta_ribbon",
    "RBX::Studio::MainWindow",
];

/// A function the launch library calls to save the layout, or replaces where
/// Studio imports it.
struct Need {
    library: &'static str,
    name: &'static str,
    replaced: bool,
}

fn needs() -> impl Iterator<Item = Need> {
    LAYOUT_SOURCE.lines().filter_map(|line| {
        let mut quoted = line.trim().strip_prefix('{')?.split('"').skip(1).step_by(2);
        let (library, name) = (quoted.next()?, quoted.next()?);
        library.ends_with(".dll").then(|| Need {
            library,
            name,
            replaced: line.contains("reinterpret_cast<void*>"),
        })
    })
}

/// The first quoted text of every line that starts like this.
fn quoted_after(start: &'static str) -> impl Iterator<Item = &'static str> {
    LAUNCH_SOURCE
        .lines()
        .filter_map(move |line| line.trim().strip_prefix(start)?.split('"').nth(1))
}

/// The slots a module imports these functions through, from any library:
/// Windows spreads its functions over several.
pub(super) fn imported(image: &PeImage<'_>, names: &[&str]) -> Result<Vec<(String, usize)>> {
    Ok(image
        .imports()?
        .into_iter()
        .filter(|import| names.contains(&import.name))
        .map(|import| (import.name.to_owned(), import.slot))
        .collect())
}

fn check(executable: &Path) -> Result<()> {
    static CHECKED: PerBuild<()> = PerBuild::new();
    CHECKED.get(executable, |image| {
        for name in NAMES {
            anyhow::ensure!(
                !image.text(name).is_empty(),
                "This Studio build no longer uses {name} for its layout"
            );
        }
        for need in needs().filter(|need| need.replaced) {
            anyhow::ensure!(
                !imported(image, &[need.name])?.is_empty(),
                "This Studio build no longer imports {}",
                need.name
            );
        }
        Ok(())
    })
}

pub(super) fn probe(
    memory: &ProcessMemory,
    loaded: &[ModuleEntry],
    studio: &ModuleEntry,
) -> Result<Value> {
    check(&studio.path)?;
    let mut complete = true;
    for library in [
        "Qt5Core.dll",
        "Qt5Gui.dll",
        "Qt5Widgets.dll",
        "QtitanDocking.dll",
    ] {
        let names = needs()
            .filter(|need| need.library == library)
            .map(|need| need.name)
            .collect::<Vec<_>>();
        complete &= library_exports(memory, loaded, library, &names)?.is_some();
    }
    if memory.file.is_some() {
        return Ok(json!({
            "contract": "Qt named exports and imports; no engine offsets",
            "runningOnly": windows_and_libraries(complete),
        }));
    }
    windows_launch::layout_status(memory.pid)?;
    Ok(json!({"contract": "Qt named exports and imports; no engine offsets"}))
}

pub(super) fn windows_and_libraries(complete: bool) -> &'static str {
    if complete {
        "its windows"
    } else {
        "its windows and the libraries that are not beside this file"
    }
}

/// The name of the module a slot leads to.
pub(super) fn holder(
    memory: &ProcessMemory,
    loaded: &[ModuleEntry],
    slot: usize,
) -> Result<String> {
    let target = memory.read_u64(slot)? as usize;
    Ok(loaded
        .iter()
        .find(|module| (module.base..module.base + module.size).contains(&target))
        .map(|module| module.name.to_ascii_lowercase())
        .unwrap_or_default())
}

/// Studio's only way to read its stored sign-in, where Studios that start
/// together take turns in the launch library.
pub(super) fn probe_sign_in(
    memory: &ProcessMemory,
    loaded: &[ModuleEntry],
    studio: &ModuleEntry,
) -> Result<Value> {
    static SLOTS: PerBuild<usize> = PerBuild::new();
    let slot = SLOTS.get(&studio.path, |image| {
        for name in SIGN_IN_NAMES {
            anyhow::ensure!(
                !image.text(name).is_empty(),
                "This Studio build no longer uses {name} for its sign-in"
            );
        }
        let slots = imported(image, &["CredReadW"])?;
        Ok(slots
            .first()
            .context("This Studio build no longer imports CredReadW")?
            .1)
    })?;
    let mut report = json!({"slotRva": slot, "contract": "Windows credential store and named mutexes; no engine offsets"});
    let headless = find_module(loaded, "webview2loader.dll")
        .and_then(|module| remote_export_address(memory, module, "RENIUM_SIGN_IN_TURN").ok());
    if memory.file.is_some() {
        report["runningOnly"] = json!("whether it waits for another Studio");
    } else if let Some(turn) = headless {
        anyhow::ensure!(
            memory.read_u32(turn)? == 1,
            "This headless Studio read its sign-in without waiting for other Studios"
        );
    } else {
        anyhow::ensure!(
            holder(memory, loaded, studio.base + slot)?.starts_with("renium-launch"),
            "This Studio started without Renium's part for the sign-in; restart it while Renium runs"
        );
    }
    Ok(report)
}

/// What the launch library counted when it last looked at the shader cache the
/// graphics driver maps.
pub(super) fn probe_shader_cache(memory: &ProcessMemory, loaded: &[ModuleEntry]) -> Result<Value> {
    /// `kLarge` in the library: more than this never stays resident after a look.
    const LARGE: u64 = 256 << 20;
    if memory.file.is_some() {
        return Err(Unjudged::RunningOnly("the shader cache its graphics driver maps").into());
    }
    if host::serves() {
        return Err(Unjudged::Unsupported(
            "Studio draws through Vulkan in Wine, where no driver maps a Direct3D shader cache",
        )
        .into());
    }
    let report = loaded
        .iter()
        .filter(|module| module.name.eq_ignore_ascii_case("renium-launch.dll"))
        .find_map(|module| remote_export_address(memory, module, "ReniumShaderCache").ok())
        .context("This Studio started without Renium's part for the shader cache; restart it while Renium runs")?;
    let report = memory.read_vec(report, 56)?;
    let count = |index: usize| read_u64(&report, index * 8);
    let (wait, resident) = (count(0)?, count(3)?);
    if wait == 0 {
        return Err(
            Unjudged::Unsupported("RENIUM_NO_STUDIO_PATCHES=1 is set for this Studio").into(),
        );
    }
    anyhow::ensure!(
        resident < LARGE,
        "{} MB of the shader cache stayed in Studio's memory",
        resident >> 20
    );
    Ok(json!({
        "checks": count(1)?, "secondsToNextCheck": wait / 1000,
        "mappedMB": count(2)? >> 20, "residentMB": resident >> 20,
        "releases": count(4)?, "lastReleasedMB": count(5)? >> 20, "lastReleaseMs": count(6)?,
        "contract": "Windows memory functions and the name of the driver's file; no engine offsets",
    }))
}

/// The calls that could take the user's focus or mouse, in Studio and in the libraries
/// that make them for it: in a running Studio each goes to the launch library.
pub(super) fn probe_launch(
    memory: &ProcessMemory,
    loaded: &[ModuleEntry],
    studio: &ModuleEntry,
) -> Result<Value> {
    let calls = quoted_after("guard(module, ").collect::<Vec<_>>();
    let (mut found, mut complete) = (Vec::new(), true);
    let helpers = quoted_after("OwnCalls<").map(|library| library as &str);
    for library in std::iter::once(studio.name.as_str()).chain(helpers) {
        let Some(module) = find_module(loaded, library) else {
            complete = false;
            continue;
        };
        let slots = read_image(&module.path, |image| {
            verify_loaded_image(memory, module, image.image_stamp)?;
            imported(image, &calls)
        })?;
        for (name, slot) in slots {
            let holder = holder(memory, loaded, module.base + slot)?;
            anyhow::ensure!(
                memory.file.is_some() || holder.starts_with("renium-launch"),
                "{library}'s call of {name} goes to {holder:?}, not to Renium. Open this Studio anew"
            );
            found.push(json!({"module": library, "name": name, "slotRva": slot}));
        }
    }
    let missing = calls
        .iter()
        .filter(|call| !found.iter().any(|row| row["name"] == **call))
        .collect::<Vec<_>>();
    anyhow::ensure!(
        found.iter().any(|row| row["module"] == studio.name) && (missing.is_empty() || !complete),
        "This Studio build no longer imports {missing:?}; it may take the focus or the mouse another way"
    );
    let mut report = json!({"calls": found});
    if host::serves() {
        report["focus"] = json!("the window manager decides which window has it");
    }
    if memory.file.is_some() {
        report["runningOnly"] = json!(windows_and_libraries(complete));
    }
    Ok(report)
}

/// Attaches the launch library to a Studio the user opened, and records what it
/// took over. Renium Studio has none of the windows it is for.
pub(crate) fn keep_layout(pid: u32) -> Result<()> {
    if host::serves() {
        let _ = memory_areas::keep_whole(pid);
    }
    if crate::studio::headless::of(pid).is_none() {
        let _ = windows_launch::keep_layout(pid);
    }
    for operation in [
        NativeOperation::LayoutSaving,
        NativeOperation::BackgroundLaunch,
        NativeOperation::ShaderCache,
        NativeOperation::MemoryAreas,
    ] {
        let _ = super::super::probes::run(pid, "", operation);
    }
    Ok(())
}

/// Renium's own change of a setting is none to save with the layout.
pub(crate) fn note_settings_change(pid: u32) -> Result<()> {
    windows_launch::note_settings_change(pid);
    Ok(())
}

pub(crate) fn lift_instance_limit(pid: u32) -> Result<()> {
    let studio = crate::studio::input::process_executable_path(pid)?;
    crate::studio::native::patches::lift_instance_limit(&studio);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_launch_library_says_what_it_takes_over() {
        let replaced = needs()
            .filter(|need| need.replaced)
            .map(|need| need.library)
            .collect::<Vec<_>>();
        assert_eq!(
            replaced,
            [
                "Qt5Widgets.dll",
                "Qt5Core.dll",
                "QtitanDocking.dll",
                "KERNEL32.dll"
            ]
        );
        assert!(needs().count() > 20);
        assert_eq!(
            quoted_after("guard(module, ").collect::<Vec<_>>(),
            [
                "ShowWindow",
                "SetWindowPlacement",
                "SetWindowPos",
                "SetForegroundWindow",
                "SetFocus",
                "ClipCursor",
                "SetCursorPos",
                "SetCursor"
            ]
        );
        assert_eq!(
            quoted_after("OwnCalls<").collect::<Vec<_>>(),
            ["qwindows.dll", "QtitanBase.dll"]
        );
    }
}
