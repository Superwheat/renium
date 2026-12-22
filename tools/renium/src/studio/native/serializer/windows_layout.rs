use super::*;
use crate::system::LockRecover;
use serde_json::{Value, json};

const NAMES: [&[u8]; 4] = [
    b"LayoutSettings\0",
    b"window_geometry_ribbon\0",
    b"window_state_beta_ribbon\0",
    b"RBX::Studio::MainWindow\0",
];
static CHECKED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn check_names(executable: &Path) -> Result<()> {
    let mut checked = CHECKED.lock_recover();
    if checked.iter().any(|path| path == executable) {
        return Ok(());
    }
    let mapped = ImageView::open(executable)?;
    let image = PeImage::parse(mapped.bytes())?;
    let data = &image.bytes[image.section(b".rdata")?.raw_offset..];
    for name in NAMES {
        anyhow::ensure!(
            memmem::find(data, name).is_some(),
            "This Studio build no longer uses {} for its layout",
            String::from_utf8_lossy(&name[..name.len() - 1])
        );
    }
    checked.push(executable.to_path_buf());
    Ok(())
}

pub(super) fn probe(pid: u32, studio: &ModuleEntry) -> Result<Value> {
    check_names(&studio.path)?;
    crate::project::workflows::windows_launch::layout_status(pid)?;
    Ok(json!({"contract": "Qt named exports and imports; no engine offsets"}))
}

pub(crate) fn keep_layout(pid: u32) {
    let result = modules(pid).and_then(|loaded| {
        let studio = loaded
            .iter()
            .find(|module| module.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
            .context("Roblox Studio module was not found")?;
        check_names(&studio.path)?;
        crate::project::workflows::windows_launch::keep_layout(pid)?;
        probe(pid, studio)
    });
    super::super::probes::record(pid, NativeOperation::LayoutSaving, &result);
}

#[test]
#[ignore = "set RENIUM_STUDIO_EXES to the executable fixtures to inspect"]
fn installed_studio_names_its_layout_values() -> Result<()> {
    for path in std::env::var("RENIUM_STUDIO_EXES")?.split(';') {
        check_names(Path::new(path))?;
    }
    Ok(())
}
