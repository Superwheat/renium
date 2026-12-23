//! Where `ChangeHistoryService.FinishRecording` is called through, and whether
//! Renium's own hook is there already.
use super::*;

pub(super) fn binding(memory: &Memory, instance: u64) -> Result<Vec<u8>> {
    let member = memory.reflected(memory.member(instance, "FinishRecording")?)?;
    let finish = memory.build.call("FinishRecording", &member)?;
    let descriptor = memory.loaded(member.descriptor);
    let table = memory.table(&member)?;
    let playback = u32::try_from(memory.build.playback()?)?;
    let mut binding = vec![0; 80];
    if memory.build.image.holds(finish.function) {
        for (at, value) in [
            (0, descriptor),
            (8, table),
            (16, finish.field),
            (24, memory.verified(&[finish.function])?[0]),
        ] {
            put64(&mut binding, at, value);
        }
    } else {
        // Protocol 12 certifies the ownership-safe helper and returns only its
        // immutable installation state, without invoking or registering a hook.
        let installed = memory.request(6, &[0], "")?;
        anyhow::ensure!(
            installed.len() == 88
                && read_u64(&installed, 0) == Some(descriptor)
                && read_u64(&installed, 8) == Some(table)
                && read_u64(&installed, 16) == Some(finish.field)
                && read_u64(&installed, 80) == Some(finish.function),
            "History slot does not belong to the certified helper generation"
        );
        let original = read_u64(&installed, 24).context("Missing original history function")?;
        memory.verified(&[memory.in_file(original)])?;
        anyhow::ensure!(
            read_u32(&installed, 44).is_some_and(|offset| offset == 0 || offset == playback),
            "Installed history playback offset differs from Studio"
        );
        anyhow::ensure!(
            read_u64(&installed, 32) == Some(0),
            "Installed voxel playback hook requires independent validation"
        );
        binding.copy_from_slice(&installed[..80]);
    }
    put32(&mut binding, 44, playback);
    Ok(binding)
}
