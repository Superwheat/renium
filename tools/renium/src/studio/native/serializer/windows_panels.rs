//! Tells Renium's part in Studio where this Studio loads its own panels, so
//! that a test Renium starts leaves out those that only a person looks at.
use super::*;
use crate::project::workflows::windows_launch;
use x64::panels::Call;

#[derive(Clone)]
pub(super) struct Layout {
    calls: Arc<[Call]>,
    image_stamp: [u32; 3],
}

static LAYOUTS: PerBuild<Layout> = PerBuild::new();

pub(super) fn layout(path: &Path) -> Result<Layout> {
    LAYOUTS.get(path, |image| {
        Ok(Layout {
            calls: x64::panels::calls(image)?.into(),
            image_stamp: image.image_stamp,
        })
    })
}

/// Leaves the places where a Studio looks for them as it starts, and has this
/// one look now in case it started before.
pub(crate) fn find_panels(pid: u32) -> Result<()> {
    let modules = modules(pid)?;
    let layout = layout(&studio_module(&modules)?.path)?;
    let [stamp, size, checksum] = layout.image_stamp;
    let path = crate::app::update::user_data_dir()?
        .join(format!("panels-{stamp:08x}{size:08x}{checksum:08x}.txt"));
    let text = layout
        .calls
        .iter()
        .map(|call| format!("{} {:x} {:x}\n", call.what, call.at, call.function))
        .collect::<String>();
    if fs::read(&path).ok().as_deref() != Some(text.as_bytes()) {
        crate::system::files::atomic_write_file(&path, text.as_bytes())?;
    }
    windows_launch::find_panels(pid)
}

pub(super) fn probe(memory: &ProcessMemory, studio: &ModuleEntry) -> Result<serde_json::Value> {
    const CALL: u8 = 0xe8;
    let layout = layout(&studio.path)?;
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
        "This Studio started before Renium knew where it loads its panels; open it anew"
    );
    let calls = layout.calls.iter().map(|call| {
        serde_json::json!({"name": call.what, "callRva": call.at, "functionRva": call.function})
    });
    Ok(serde_json::json!({"calls": calls.collect::<Vec<_>>()}))
}
