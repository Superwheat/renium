//! Tells Renium's part in Studio which calls of this Studio it changes: where
//! it loads its own panels, so that a test Renium starts leaves out those that
//! only a person looks at, and where it waits for a mesh or for the settings of
//! the account, so that no test stands still at its end or its start.
use super::*;
use crate::project::workflows::windows_launch;
use std::fmt::Write as _;
use x64::panels::Call;

#[derive(Clone)]
pub(super) struct Layout {
    calls: Arc<[Call]>,
    /// From where to where the function goes that does a test's tasks.
    tasks: Option<(usize, usize)>,
    image_stamp: [u32; 3],
}

static PANELS: PerBuild<Layout> = PerBuild::new();
static MESH_WAIT: PerBuild<Layout> = PerBuild::new();
static SETTINGS_WAIT: PerBuild<Layout> = PerBuild::new();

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

/// Leaves the places where a Studio looks for them as it starts, and has this
/// one look now in case it started before.
pub(crate) fn find_panels(pid: u32) -> Result<()> {
    let modules = modules(pid)?;
    let studio = &studio_module(&modules)?.path;
    let found = [layout(studio), mesh_wait(studio), settings_wait(studio)];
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
    layout: Layout,
) -> Result<serde_json::Value> {
    const CALL: u8 = 0xe8;
    verify_loaded_image(memory, studio, layout.image_stamp)?;
    let mut changed = true;
    for call in layout.calls.iter() {
        let live = memory.read_vec(studio.base + call.at, 5)?;
        let by = i32::from_le_bytes(live[1..].try_into()?);
        let own = (call.at + 5).checked_add_signed(by as isize) == Some(call.function);
        anyhow::ensure!(live[0] == CALL, "Studio's call at 0x{:X} is gone", call.at);
        changed &= own == (call.what == "track");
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
