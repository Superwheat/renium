//! The clock of a test that leaves out what Studio only waits, for as long as
//! Renium waits for something in it. How it goes stands in `renium_pace.h`.
use super::*;

const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-pace.dll"));
const LIMIT: u32 = 10_000;
const RUNS: u32 = 1;

#[repr(C)]
struct Request {
    size: u32,
    window: u32,
    status: u32,
    unused: u32,
    coarse: u64,
    test: [u16; 64],
}

const SIZE: usize = size_of::<Request>();
const _: () = assert!(SIZE == 152);

static SWITCHES: PerBuild<Option<usize>> = PerBuild::new();

fn switch(studio: &Path) -> Result<Option<usize>> {
    SWITCHES.get(studio, x64::clock::coarse_switch)
}

pub(super) fn probe(studio: &ModuleEntry) -> Result<serde_json::Value> {
    Ok(serde_json::json!({ "coarseClockSwitchRva": switch(&studio.path)? }))
}

/// `test` is the name all processes of one test share.
pub(crate) fn skip_waits(pid: u32, test: &str) -> Result<()> {
    let process = ProcessMemory::open_for(NativeOperation::Pace, pid)?;
    let loaded = process.modules()?;
    let studio = loaded.first().context("Studio has no loaded image")?;
    let coarse = switch(&studio.path)?.map_or(0, |rva| studio.base + rva);
    let path = helper_file("renium-pace", HELPER)?;
    let entry = helper_export_rva(&path, c"ReniumPace")?;
    let base = ensure_library_loaded(&process, &loaded, LIMIT, &path)?;
    let mut request = Request {
        size: SIZE as u32,
        window: crate::studio::headless::shown_by(pid),
        status: 0,
        unused: 0,
        coarse: coarse as u64,
        test: [0; 64],
    };
    let name = test.encode_utf16().collect::<Vec<_>>();
    anyhow::ensure!(name.len() < 64, "The name of the test is too long");
    request.test[..name.len()].copy_from_slice(&name);
    // SAFETY: `Request` is plain numbers without gaps, of this size.
    let bytes: &mut [u8; SIZE] = unsafe { transmute(&mut request) };
    let mut remote = process.allocate(SIZE)?;
    process.write(remote.address, bytes)?;
    remote.run(base + entry, LIMIT)?;
    process.read(remote.address, bytes)?;
    anyhow::ensure!(
        request.status == RUNS,
        "Studio keeps its own clock ({})",
        request.status
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_test_clock_regression_passes() {
        assert!(
            crate::system::tools::hidden_command(
                Path::new(env!("OUT_DIR")).join("renium-pace-test.exe")
            )
            .status()
            .expect("run Windows test clock regression")
            .success()
        );
    }
}
