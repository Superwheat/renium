//! Tells Renium's part in Studio which calls of this Studio it changes: where
//! it loads its own panels, so that a test Renium starts leaves out those that
//! only a person looks at, where it waits for a mesh or for the settings of the
//! account, so that no test stands still at its end or its start, and where it
//! writes the copy of the place for an ordinary Play, which can try scripts.
use super::*;
use crate::project::workflows::windows_launch;
use iced_x86::{Decoder, DecoderOptions};
use std::fmt::Write as _;
use x64::panels::Call;

#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub(super) struct Layout {
    calls: Arc<[Call]>,
    /// From where to where the function goes that does a test's tasks.
    tasks: Option<(usize, usize)>,
    image_stamp: [u32; 3],
}

static PANELS: PerBuild<Layout> = PerBuild::new();
static MESH_WAIT: PerBuild<Layout> = PerBuild::new();
static SETTINGS_WAIT: PerBuild<Layout> = PerBuild::new();
static TEST_COPY: PerBuild<Layout> = PerBuild::new();

pub(super) fn layout(path: &Path) -> Result<Layout> {
    PANELS.get(path, |image| {
        Ok(Layout {
            calls: x64::panels::calls(image)?.into(),
            tasks: None,
            image_stamp: image.image_stamp,
        })
    })
}

pub(super) fn mesh_wait(path: &Path) -> Result<Layout> {
    MESH_WAIT.get(path, |image| {
        let (fetch, tasks) = x64::mesh_wait::mesh_wait(image)?;
        Ok(Layout {
            calls: [fetch].into(),
            tasks: Some(tasks),
            image_stamp: image.image_stamp,
        })
    })
}

pub(super) fn settings_wait(path: &Path) -> Result<Layout> {
    SETTINGS_WAIT.get(path, |image| {
        Ok(Layout {
            calls: [x64::settings_wait::settings_wait(image)?].into(),
            tasks: None,
            image_stamp: image.image_stamp,
        })
    })
}

pub(super) fn test_copy(path: &Path) -> Result<Layout> {
    TEST_COPY.get(path, |image| {
        Ok(Layout {
            calls: [x64::test_copy::test_copy(image)?].into(),
            tasks: None,
            image_stamp: image.image_stamp,
        })
    })
}

/// Leaves the places where a Studio looks for them as it starts, and has this
/// one look now in case it started before.
pub(crate) fn find_panels(pid: u32) -> Result<()> {
    let modules = modules(pid)?;
    let studio = &studio_module(&modules)?.path;
    let found = [
        layout(studio),
        mesh_wait(studio),
        settings_wait(studio),
        test_copy(studio),
    ];
    let known = found.iter().flatten().collect::<Vec<_>>();
    if let Some([stamp, size, checksum]) = known.first().map(|layout| layout.image_stamp) {
        let path = crate::app::update::user_data_dir()?
            .join(format!("panels-{stamp:08x}{size:08x}{checksum:08x}.txt"));
        let mut text = String::new();
        for layout in known {
            for call in layout.calls.iter() {
                writeln!(text, "{} {:x} {:x}", call.what, call.at, call.function)?;
            }
            if let Some((start, end)) = layout.tasks {
                writeln!(text, "tasks {start:x} {end:x}")?;
            }
        }
        if fs::read(&path).ok().as_deref() != Some(text.as_bytes()) {
            crate::system::files::atomic_write_file(&path, text.as_bytes())?;
        }
        windows_launch::find_panels(pid)?;
    }
    found.into_iter().collect::<Result<Vec<_>>>().map(drop)
}

pub(super) fn probe(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    operation: NativeOperation,
) -> Result<serde_json::Value> {
    let path = &studio.path;
    let layout = match operation {
        NativeOperation::TestPanels => layout(path),
        NativeOperation::MeshWait => mesh_wait(path),
        NativeOperation::SettingsWait => settings_wait(path),
        _ => test_copy(path),
    }?;
    verify_loaded_image(memory, studio, layout.image_stamp)?;
    let mut changed = true;
    for call in layout.calls.iter() {
        let live = memory.read_vec(studio.base + call.at, 6)?;
        let live = Decoder::with_ip(64, &live, call.at as u64, DecoderOptions::NONE).decode();
        let own = live.near_branch_target() == call.function as u64;
        let (known, now) = if call.what == "settings" {
            let leads = live.is_jmp_short_or_near() && own;
            (leads || live.is_jcc_short_or_near(), leads)
        } else {
            (live.is_call_near(), own == (call.what == "track"))
        };
        anyhow::ensure!(known, "Studio's code at 0x{:X} is another", call.at);
        changed &= now;
    }
    anyhow::ensure!(
        memory.file.is_some() || changed,
        "This Studio started before Renium knew its calls; open it anew"
    );
    let calls = layout.calls.iter().map(|call| {
        serde_json::json!({"name": call.what, "callRva": call.at, "functionRva": call.function})
    });
    Ok(serde_json::json!({"calls": calls.collect::<Vec<_>>()}))
}
