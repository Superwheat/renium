//! Keep the Explorer selection unchanged when a waypoint is undone or redone.
//! ChangeHistoryService selects every instance its restore re-parents, so
//! undoing a sync that replaced hundreds of objects selected and expanded all
//! of them. The Selection::set calls inside that restore routine become no-ops
//! for the connected process lifetime; the restore itself is untouched.
use super::*;

const NOP5: [u8; 5] = [0x0f, 0x1f, 0x44, 0x00, 0x00];

#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub(super) struct Layout {
    sites: Vec<(usize, [u8; 5])>,
    image_stamp: [u32; 3],
}

static LAYOUTS: PerBuild<Layout> = PerBuild::new();

fn discover(image: &PeImage<'_>) -> Result<Layout> {
    let sites = history::undo_selection(image)?
        .into_iter()
        .map(|site| {
            let original = slice(image.bytes, image.rva_to_offset(site)?, 5)?;
            anyhow::ensure!(
                original[0] == 0xe8,
                "Studio's undo reaches its selection without a call at 0x{site:X}"
            );
            Ok((site, original.try_into()?))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Layout {
        sites,
        image_stamp: image.image_stamp,
    })
}

pub(super) fn layout(path: &Path) -> Result<Layout> {
    LAYOUTS.get(path, discover)
}

pub(super) fn probe(memory: &ProcessMemory, studio: &ModuleEntry) -> Result<serde_json::Value> {
    let layout = layout(&studio.path)?;
    verify_loaded_image(memory, studio, layout.image_stamp)?;
    for (rva, original) in &layout.sites {
        let current = memory.read_vec(studio.base + rva, 5)?;
        anyhow::ensure!(
            current == original || current == NOP5,
            "Studio undo restore call site changed in memory"
        );
    }
    Ok(
        serde_json::json!({"callSites": layout.sites.iter().map(|(rva, _)| *rva).collect::<Vec<_>>() }),
    )
}

// A process patch like the package notice flag: it survives reconnects and
// daemon restarts until Studio exits, and is idempotent.
pub(crate) fn keep_selection_across_undo(pid: u32) -> Result<()> {
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::UndoSelection, "")?;
    let current_modules = memory.modules()?;
    let studio = studio_module(&current_modules)?;
    let layout = layout(&studio.path)?;
    verify_loaded_image(&memory, studio, layout.image_stamp)?;
    for (rva, original) in &layout.sites {
        let address = studio.base + rva;
        let current = memory.read_vec(address, 5)?;
        if current == NOP5 {
            continue;
        }
        anyhow::ensure!(
            current == original,
            "Studio undo restore call site changed in memory"
        );
        memory.write(address, &NOP5)?;
        anyhow::ensure!(
            memory.read_vec(address, 5)? == NOP5,
            "Studio undo selection patch was not retained"
        );
    }
    Ok(())
}
