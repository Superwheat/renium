use super::*;
use crate::studio::input::Place;
use crate::studio::native::serializer::PROBED_ACTIONS;

pub(crate) struct NativeMacStudioAction {
    memory: Memory,
    request: Vec<u8>,
}

impl NativeMacStudioAction {
    pub(crate) fn probe(pid: u32) -> Result<serde_json::Value> {
        let (window, window_title) = Self::window(pid)?;
        let memory = Memory::for_process(pid, Duration::from_secs(5))?;
        for action in PROBED_ACTIONS {
            let mut request = vec![0; 112];
            // Version 1 always triggers; never use it in the read-only probe.
            put32(&mut request, 0, 2);
            put32(&mut request, 4, 112);
            put32(&mut request, 8, u32::try_from(window)?);
            request[16..16 + action.len()].copy_from_slice(action.as_bytes());
            let response = memory.request(15, &request, "")?;
            anyhow::ensure!(
                response.len() == 112
                    && read_u32(&response, 0) == Some(2)
                    && read_u32(&response, 8) == u32::try_from(window).ok()
                    && read_u32(&response, 12) == Some(1),
                "Invalid read-only receipt of the Studio action {action}"
            );
        }
        Ok(serde_json::json!({"window":window,"title":window_title,
            "actions":PROBED_ACTIONS,"activated":false}))
    }

    pub(crate) fn trigger_action(
        pid: u32,
        action: &str,
    ) -> Result<crate::studio::native::serializer::StudioActionOutcome> {
        anyhow::ensure!(
            !action.is_empty() && action.len() < 96 && action.is_ascii() && !action.contains('\0'),
            "Studio action names are short ASCII identifiers"
        );
        let (window, window_title) = Self::window(pid)?;
        let memory = Memory::for_process(pid, Duration::from_secs(10))?;
        let mut request = vec![0; 112];
        put32(&mut request, 0, 1);
        put32(&mut request, 4, 112);
        put32(&mut request, 8, u32::try_from(window)?);
        request[16..16 + action.len()].copy_from_slice(action.as_bytes());
        let response = memory.request(15, &request, "")?;
        anyhow::ensure!(
            response.len() == request.len(),
            "Invalid Studio action receipt"
        );
        Ok(crate::studio::native::serializer::StudioActionOutcome {
            window_title,
            found: read_u32(&response, 12).unwrap(),
        })
    }

    /// Where the 3D view stands that a `search` found last, or None while
    /// Studio does not show it.
    pub(in super::super) fn view(pid: u32, search: bool) -> Result<Option<Place>> {
        const SIZE: usize = 48;
        let memory = Memory::for_process(pid, Duration::from_secs(5))?;
        let mut request = vec![0; SIZE];
        put32(&mut request, 0, 1);
        put32(&mut request, 4, SIZE as u32);
        put32(&mut request, 8, search.into());
        let answer = memory.request(12, &request, "")?;
        anyhow::ensure!(answer.len() == SIZE, "Invalid Mac Studio view receipt");
        let number = |at| read_u32(&answer, at).unwrap_or_default();
        let side = |at| number(at) as i32;
        Ok((number(12) != 0).then(|| Place {
            view: read_u64(&answer, 16).unwrap_or_default() as i64,
            window: number(12).into(),
            size: (side(24), side(28)),
            shown: (side(32), side(36), side(40), side(44)),
        }))
    }

    fn request(pid: u32) -> Result<Self> {
        let memory = Memory::for_process(pid, Duration::from_secs(5))?;
        let mut request = vec![0; 2096];
        put32(&mut request, 0, 1);
        put32(&mut request, 4, 2096);
        Ok(Self { memory, request })
    }

    fn invoke(&mut self, action: u32) -> Result<Vec<u8>> {
        self.memory.deadline = Instant::now() + Duration::from_secs(3);
        put32(&mut self.request, 8, action);
        let response = self.memory.request(11, &self.request, "")?;
        anyhow::ensure!(
            response.len() == self.request.len(),
            "Invalid Mac Studio window receipt"
        );
        Ok(response)
    }

    pub(in super::super) fn window_title(pid: u32) -> Result<String> {
        Self::window(pid).map(|(_, title)| title)
    }

    fn window(pid: u32) -> Result<(isize, String)> {
        let mut query = Self::request(pid)?;
        let response = query.invoke(1)?;
        let title = &response[48..1072];
        let length = title
            .iter()
            .position(|b| *b == 0)
            .context("Unterminated Mac Studio title")?;
        Ok((
            read_u32(&response, 12).unwrap() as isize,
            std::str::from_utf8(&title[..length])?.to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an explicitly owned Studio PID; invokes its real Play/Stop control"]
    fn installed_mac_studio_action() -> Result<()> {
        let pid = std::env::var("RENIUM_STUDIO_ACTION_TEST_PID")?.parse()?;
        let action = std::env::var("RENIUM_STUDIO_ACTION_TEST_ACTION")?;
        anyhow::ensure!(
            matches!(
                action.as_str(),
                "simulationPlayAction"
                    | "simulationResetAction"
                    | "startServerAction"
                    | "addClientsAction"
                    | "cleanupServersAndPlayersAction"
            ),
            "Not a playtest control"
        );
        let result = NativeMacStudioAction::trigger_action(pid, &action)?;
        println!(
            "Studio control {action}: {} matching action(s)",
            result.found
        );
        Ok(())
    }
}
