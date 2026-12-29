//! A player of a test on a slow line or a slow processor. How it goes stands in
//! `renium_weak.h`.
use super::*;
use crate::studio::native::serializer::Weaken;

const WEAK_REQUEST: u32 = 13;

pub(super) fn probe(pid: u32) -> Result<serde_json::Value> {
    weaken(pid, Weaken::Told { port: 0 })?;
    Ok(serde_json::json!({"contract": "imports of Studio's main image; no engine offsets"}))
}

pub(crate) fn weaken(pid: u32, ask: Weaken) -> Result<[u64; 2]> {
    let (ask, port, value) = ask.plain();
    let numbers = [value.to_bits(), port.into()];
    ask_helper(pid, WEAK_REQUEST, ask, numbers, &[0; 16], &[])
}

#[cfg(test)]
mod tests {
    #[test]
    fn native_weak_player_regression_passes() {
        assert!(
            std::process::Command::new(concat!(env!("OUT_DIR"), "/renium-weak-test"))
                .status()
                .expect("run macOS weak player regression")
                .success()
        );
    }
}
