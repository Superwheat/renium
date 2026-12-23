//! Keep the Explorer selection unchanged when a waypoint is undone or redone.
//! ChangeHistoryService selects every instance its restore re-parents, so
//! undoing a sync that replaced hundreds of objects selected and expanded all
//! of them. The helper turns the two Selection::set branches inside that
//! restore routine into no-ops for the connected process lifetime.
use super::*;

const KEEP_SELECTION_REQUEST: u32 = 6;
/// The helper writes a `nop` over each branch.
pub(super) const PATCHED: u32 = 0xd503_201f;

// A process patch like the package notice flag: it survives reconnects and
// daemon restarts until Studio exits, and is idempotent.
pub(crate) fn keep_selection_across_undo(pid: u32) -> Result<()> {
    super::super::probes::run(pid, "", super::NativeOperation::UndoSelection)?;
    let build = lookup::Build::of(&process_executable_path(pid)?)?;
    let socket_path = PathBuf::from(format!("/tmp/renium-studio-{pid}.sock"));
    // The helper answers one request per connection.
    for site in build.undo_selection()? {
        let original = build.image.read(site, 4);
        let original = original.as_deref().and_then(|code| read_u32(code, 0));
        let original = original.context("Studio's undo selection is outside its executable")?;
        let mut socket = UnixStream::connect(&socket_path).with_context(|| {
            format!(
                "Studio process {pid} was not launched with Renium's native helper; restart Roblox Studio"
            )
        })?;
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        socket.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut request = Vec::with_capacity(48);
        request.extend_from_slice(&REQUEST_MAGIC.to_le_bytes());
        request.extend_from_slice(&REQUEST_VERSION.to_le_bytes());
        request.extend_from_slice(&KEEP_SELECTION_REQUEST.to_le_bytes());
        request.extend_from_slice(&0u32.to_le_bytes());
        request.extend_from_slice(&0u32.to_le_bytes());
        request.extend_from_slice(&0u32.to_le_bytes());
        request.extend_from_slice(&u64::from(original).to_le_bytes());
        request.extend_from_slice(&(site - build.image.base).to_le_bytes());
        request.extend_from_slice(&build.image.uuid);
        socket
            .write_all(&request)
            .context("Could not send the undo selection patch to Studio")?;
        let mut response = [0u8; RESPONSE_SIZE];
        socket
            .read_exact(&mut response)
            .context("Studio native helper closed without an undo selection response")?;
        if read_u32(&response, 0) != Some(REQUEST_MAGIC) {
            bail!("Studio native helper returned an invalid undo selection response");
        }
        if read_u32(&response, 4).unwrap_or(u32::MAX) != 0 {
            let text_bytes = &response[24..];
            let end = text_bytes
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(text_bytes.len());
            bail!(
                "Studio undo selection patch failed: {}",
                String::from_utf8_lossy(&text_bytes[..end])
            );
        }
    }
    Ok(())
}
