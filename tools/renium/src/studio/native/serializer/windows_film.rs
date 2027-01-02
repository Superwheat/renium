//! Studio hands Renium the pictures it draws, for as long as a `FilmHook` lives.
use super::*;
use crate::studio::film::{Clock, Kind, VERSION};

const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-film.dll"));
/// Studio makes a graphics device for the first recording.
const START_LIMIT: u32 = 10_000;

#[repr(C)]
struct Request {
    size: u32,
    version: u32,
    start: u32,
    host: u32,
    fps: f64,
    limit: u64,
    done: u32,
    kind: u32,
    name: [u16; 128],
    error: [u8; 256],
}

const SIZE: usize = std::mem::size_of::<Request>();
const _: () = assert!(SIZE == 552);

pub(crate) struct FilmHook {
    process: ProcessMemory,
    entry: usize,
    memory: String,
    limit: u64,
}

// SAFETY: it owns its handle of the process, which any thread may use.
unsafe impl Send for FilmHook {}
// SAFETY: a shared one offers nothing to call.
unsafe impl Sync for FilmHook {}

impl FilmHook {
    /// `memory` is the name of what the pictures go to.
    pub(crate) fn start(pid: u32, memory: &str, fps: f64) -> Result<(Self, Clock)> {
        Ok((Self::of(pid, memory, fps, Kind::Film)?, Clock::now()))
    }

    /// One picture with all its colors goes to `memory`, or none while the
    /// window keeps the one it shows.
    pub(crate) fn single(pid: u32, memory: &str, kind: Kind) -> Result<Self> {
        Self::of(pid, memory, 1.0, kind)
    }

    fn of(pid: u32, memory: &str, fps: f64, kind: Kind) -> Result<Self> {
        let process = ProcessMemory::open_for(NativeOperation::Recording, pid)?;
        let path = helper_file("renium-film", HELPER)?;
        let entry = helper_export_rva(&path, c"ReniumFilm")?;
        let loaded = process.modules()?;
        let base = ensure_library_loaded(&process, &loaded, 5_000, &path)?;
        // Without it a film still takes what Studio draws.
        let limit = limit(&process, studio_module(&loaded)?).unwrap_or(0) as u64;
        let hook = Self {
            process,
            entry: base + entry,
            memory: memory.to_string(),
            limit,
        };
        hook.ask(Some((fps, kind)))?;
        Ok(hook)
    }

    fn ask(&self, start: Option<(f64, Kind)>) -> Result<()> {
        let (fps, kind) = start.unwrap_or((0.0, Kind::Film));
        let mut request = Request {
            size: SIZE as u32,
            version: VERSION,
            start: start.is_some().into(),
            host: std::process::id(),
            fps,
            limit: self.limit,
            done: 0,
            kind: kind as u32,
            name: [0; 128],
            error: [0; 256],
        };
        let name = self.memory.encode_utf16().collect::<Vec<_>>();
        anyhow::ensure!(name.len() < 128, "The name of the memory is too long");
        request.name[..name.len()].copy_from_slice(&name);
        // SAFETY: `Request` is plain numbers without gaps, of this size.
        let bytes: &mut [u8; SIZE] = unsafe { transmute(&mut request) };
        let mut remote = self.process.allocate(SIZE)?;
        self.process.write(remote.address, bytes)?;
        let result = remote.run(self.entry, START_LIMIT)?;
        anyhow::ensure!(
            result == 0,
            "Studio refused to hand over pictures ({result})"
        );
        self.process.read(remote.address, bytes)?;
        let error = String::from_utf8_lossy(&request.error);
        anyhow::ensure!(request.done == 1, "{}", error.trim_end_matches('\0'));
        Ok(())
    }
}

impl Drop for FilmHook {
    fn drop(&mut self) {
        let _ = self.ask(None);
    }
}

/// Where Studio keeps how many pictures it draws a second at most.
fn limit(memory: &ProcessMemory, studio: &ModuleEntry) -> Result<usize> {
    static LIMITS: PerBuild<(usize, [u32; 3])> = PerBuild::new();
    let (limit, stamp) = LIMITS.get(&studio.path, |image| {
        let limit = x64::flags::listed(image, crate::studio::film::FRAME_LIMIT)?;
        Ok((limit, image.image_stamp))
    })?;
    verify_loaded_image(memory, studio, stamp)?;
    Ok(studio.base + limit)
}

pub(super) fn probe(
    memory: &ProcessMemory,
    loaded: &[ModuleEntry],
    studio: &ModuleEntry,
) -> Result<serde_json::Value> {
    if memory.file.is_some() {
        let limit = limit(memory, studio)? - studio.base;
        return Ok(serde_json::json!({"limitRva": limit, "runningOnly": "what it draws with"}));
    }
    let draws = |module: &ModuleEntry| module.name.eq_ignore_ascii_case("d3d11.dll");
    anyhow::ensure!(
        loaded.iter().any(draws),
        "This Studio does not draw with Direct3D 11"
    );
    Ok(serde_json::json!({"contract": "swap chains of Direct3D 11; no engine offsets"}))
}

#[cfg(test)]
#[test]
fn a_window_keeps_its_picture_while_others_are_drawn_and_taken() {
    assert!(
        crate::tests::support::native_test("renium-film-test")
            .status()
            .expect("run Windows picture regression")
            .success()
    );
}
