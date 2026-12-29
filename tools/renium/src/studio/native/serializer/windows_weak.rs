//! A player of a test on a slow line or a slow processor. How it goes stands in
//! `renium_weak.h`.
use super::*;
use crate::studio::native::serializer::Weaken;

const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-weak.dll"));
const LIMIT: u32 = 10_000;
const DONE: u32 = 1;

#[repr(C)]
struct Request {
    size: u32,
    ask: u32,
    port: u32,
    status: u32,
    value: f64,
    answer: [u64; 2],
}

const SIZE: usize = size_of::<Request>();
const _: () = assert!(SIZE == 40);

pub(super) fn contract() -> serde_json::Value {
    serde_json::json!({"contract": "imports of Studio's main image; no engine offsets"})
}

pub(crate) fn weaken(pid: u32, ask: Weaken) -> Result<[u64; 2]> {
    let process = ProcessMemory::open_for(NativeOperation::WeakPlayer, pid)?;
    let path = helper_file("renium-weak", HELPER)?;
    let entry = helper_export_rva(&path, c"ReniumWeak")?;
    let base = ensure_library_loaded(&process, &process.modules()?, LIMIT, &path)?;
    let (ask, port, value) = ask.plain();
    let mut request = Request {
        size: SIZE as u32,
        ask,
        port: port.into(),
        status: 0,
        value,
        answer: [0; 2],
    };
    // SAFETY: `Request` is plain numbers without gaps, of this size.
    let bytes: &mut [u8; SIZE] = unsafe { transmute(&mut request) };
    let mut remote = process.allocate(SIZE)?;
    process.write(remote.address, bytes)?;
    remote.run(base + entry, LIMIT)?;
    process.read(remote.address, bytes)?;
    anyhow::ensure!(
        request.status == DONE,
        "Studio sends its packets in another way ({})",
        request.status
    );
    Ok(request.answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_weak_player_regression_passes() {
        assert!(
            crate::system::tools::hidden_command(
                Path::new(env!("OUT_DIR")).join("renium-weak-test.exe")
            )
            .status()
            .expect("run Windows weak player regression")
            .success()
        );
    }
}
