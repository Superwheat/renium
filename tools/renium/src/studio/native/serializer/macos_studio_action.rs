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
        let response = memory.request(15, &request, "").inspect_err(|error| {
            // The helper of Renium 0.7.6 and before answers after the action and
            // gives up on a save of 3 s, which Studio goes on with. The error is
            // the last word only when Studio can answer again.
            let until = Instant::now() + crate::studio::native::serializer::STUDIO_SAVE_TIMEOUT;
            let mut busy = ui_was_busy(error);
            while busy && Instant::now() < until {
                busy = Self::window(pid).is_err_and(|error| ui_was_busy(&error));
            }
        })?;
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
            scale: number(8).into(),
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

pub(in super::super) fn studio_plugins(pid: u32, request: &str) -> Result<String> {
    let memory = Memory::for_process(pid, Duration::from_secs(10))?;
    let answer = memory.request(16, request.as_bytes(), "")?;
    String::from_utf8(answer).context("Studio's plugins were listed in another form")
}

/// Whether Studio's window was at work for as long as a request waits for it.
fn ui_was_busy(error: &anyhow::Error) -> bool {
    error.is::<macos_deadline::DeadlineExceeded>()
        || error.to_string().contains("UI thread did not respond")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stands in for a helper in this process that takes requests of `accepts`
    /// alone, answers no action in time and leaves the next `busy` requests
    /// for Studio's window waiting. Gives back what it was asked.
    fn helper(accepts: u32, busy: usize) -> std::thread::JoinHandle<Vec<u32>> {
        let socket = PathBuf::from(format!("/tmp/renium-studio-{}.sock", std::process::id()));
        let _ = fs::remove_file(&socket);
        let server = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            let (mut asked, mut waiting) = (Vec::new(), None);
            loop {
                let (mut client, _) = server.accept().unwrap();
                let mut header = [0; 56];
                client.read_exact(&mut header).unwrap();
                let field = |at| read_u32(&header, at).unwrap();
                let mut payload = vec![0; (field(12) + field(16)) as usize];
                client.read_exact(&mut payload).unwrap();
                asked.push(field(20));
                let error = if field(4) != accepts {
                    "incompatible native helper protocol; restart Studio"
                } else if field(20) == 15 {
                    waiting = Some(busy);
                    "Studio UI thread did not respond in time"
                } else if let Some(left @ 1..) = waiting {
                    waiting = Some(left - 1);
                    "Studio UI thread did not respond in time"
                } else {
                    ""
                };
                let mut answer = vec![0; RESPONSE_SIZE];
                put32(&mut answer, 0, REQUEST_MAGIC);
                put32(&mut answer, 4, if error.is_empty() { 0 } else { 20 });
                answer[24..24 + error.len()].copy_from_slice(error.as_bytes());
                if error.is_empty() {
                    put32(&mut answer, 8, payload.len() as u32);
                    answer.extend(payload);
                }
                client.write_all(&answer).unwrap();
                if field(4) != accepts || error.is_empty() && waiting.is_some() {
                    fs::remove_file(socket).unwrap();
                    return asked;
                }
            }
        })
    }

    #[test]
    fn a_studio_with_the_helper_of_an_older_renium_still_saves() {
        let save = |helper: std::thread::JoinHandle<_>| {
            let result = NativeMacStudioAction::trigger_action(
                std::process::id(),
                crate::studio::native::serializer::STUDIO_SAVE_ACTION,
            );
            (result.err().unwrap(), helper.join().unwrap())
        };
        for busy in [0, 2] {
            let (error, asked) = save(helper(21, busy));
            assert!(error.to_string().contains("did not respond"), "{error:#}");
            let until_it_answers = [vec![11, 15], vec![11; busy + 1]].concat();
            assert_eq!(asked, until_it_answers);
        }
        let (error, asked) = save(helper(20, 0));
        assert!(error.is::<NativeOperationUnavailable>(), "{error:#}");
        assert_eq!(asked, [11]);
    }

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
