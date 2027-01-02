//! Bounded native capture recovery. Only a completed, specifically identified
//! context refusal is retried; timeouts and ownership failures are not replayed.
use std::cell::RefCell;
use std::fmt;
#[cfg(any(windows, test))]
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rbx_dom_weak::types::UniqueId;
use serde::Serialize;

#[cfg(any(windows, test))]
pub(crate) const MAX_CAPTURE_ATTEMPTS: usize = 3;
#[cfg(any(windows, test))]
pub(crate) const CONTEXT_CHANGED: &str = "DataModel task context changed before capture";

#[cfg(any(windows, test))]
#[derive(Debug)]
pub(crate) struct CaptureResponseError {
    pub(crate) status: u32,
    pub(crate) exit: u32,
    pub(crate) message: String,
}

#[cfg(any(windows, test))]
impl fmt::Display for CaptureResponseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Studio native capture failed with status 0x{:X}, exit 0x{:X}: {}",
            self.status, self.exit, self.message
        )
    }
}

#[cfg(any(windows, test))]
impl std::error::Error for CaptureResponseError {}

/// The UniqueId a native identity row begins with: four words in the order
/// they are shown.
pub(super) fn unique_id(row: &[u8]) -> UniqueId {
    let word = |at| u32::from_le_bytes(row[at..at + 4].try_into().unwrap());
    let random = (u64::from(word(0)) << 32) | u64::from(word(4));
    UniqueId::new(word(12), word(8), random as i64)
}

/// The UniqueId and the debug id of each of the native identity rows `rows`,
/// `size` bytes each.
#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn identities(
    rows: &[u8],
    size: usize,
) -> impl Iterator<Item = Result<(UniqueId, String)>> {
    rows.chunks(size).map(move |row| {
        anyhow::ensure!(row.len() == size, "Invalid native identity rows");
        let text = &row[16..64];
        let end =
            (text.iter().position(|byte| *byte == 0)).context("Unterminated native debug ID")?;
        anyhow::ensure!(
            end > 0 && text[end..].iter().all(|byte| *byte == 0),
            "Native identity capture contains an invalid identity"
        );
        let debug_id = std::str::from_utf8(&text[..end])?;
        Ok((unique_id(row), debug_id.to_string()))
    })
}

#[derive(Debug)]
pub(crate) struct AmbiguousCaptureUniqueIds {
    pub(crate) nil: usize,
    pub(crate) duplicates: usize,
}

impl fmt::Display for AmbiguousCaptureUniqueIds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Native identity capture cannot join UniqueId: {} nil instances, {} duplicate instances beyond the first; use plugin identities",
            self.nil, self.duplicates
        )
    }
}

impl std::error::Error for AmbiguousCaptureUniqueIds {}

#[derive(Clone, Debug)]
pub(crate) struct CaptureUnavailable {
    pub(crate) attempts: usize,
    pub(crate) reason: String,
}

impl fmt::Display for CaptureUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Native capture unavailable after {} attempt(s): {}",
            self.attempts, self.reason
        )
    }
}

impl std::error::Error for CaptureUnavailable {}

#[cfg(any(
    not(target_os = "macos"),
    all(target_os = "macos", any(target_arch = "aarch64", test))
))]
pub(crate) fn capture_join_error(pid: u32, attempts: usize, error: anyhow::Error) -> anyhow::Error {
    if !error.is::<AmbiguousCaptureUniqueIds>() {
        return error;
    }
    // Call before any service emits output. All workers and the export guard
    // must finish before export_with_fallback starts a fresh plugin export.
    super::serializer::probes::record(
        pid,
        super::serializer::probes::NativeOperation::Capture,
        &Err(anyhow::anyhow!("{error:#}")),
    );
    CaptureUnavailable {
        attempts,
        reason: format!("{error:#}"),
    }
    .into()
}

#[cfg(any(windows, test))]
fn retry_delay(error: &anyhow::Error, attempt: usize, remaining: Duration) -> Option<Duration> {
    let response = error.downcast_ref::<CaptureResponseError>()?;
    if response.status != 0xE004
        || response.exit != 0xE004
        || response.message != CONTEXT_CHANGED
        || !(1..MAX_CAPTURE_ATTEMPTS).contains(&attempt)
    {
        return None;
    }
    let delay = Duration::from_millis(50 * attempt as u64);
    // Reserve at least one millisecond for discovery/dispatch after the wait.
    (remaining > delay + Duration::from_millis(1)).then_some(delay)
}

#[cfg(any(windows, test))]
pub(crate) fn retry_capture<T>(
    timeout: Duration,
    mut capture: impl FnMut(Duration) -> Result<T>,
    mut observe: impl FnMut(usize, &Result<T>, Option<Duration>),
) -> std::result::Result<(T, usize), CaptureUnavailable> {
    let started = Instant::now();
    let mut attempts = 0;
    loop {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.as_millis() == 0 {
            return Err(CaptureUnavailable {
                attempts,
                reason: "Native capture exceeded its deadline".into(),
            });
        }
        attempts += 1;
        let result = capture(remaining);
        let delay = result.as_ref().err().and_then(|error| {
            retry_delay(error, attempts, timeout.saturating_sub(started.elapsed()))
        });
        observe(attempts, &result, delay);
        match result {
            Ok(value) => return Ok((value, attempts)),
            Err(error) => {
                let Some(delay) = delay else {
                    return Err(CaptureUnavailable {
                        attempts,
                        reason: format!("{error:#}"),
                    });
                };
                // Host-side only, after the completed attempt and its transport
                // have been dropped. Never sleep on the Studio DataModel queue.
                std::thread::sleep(delay);
            }
        }
    }
}

/// The native refusal must occur before any service output is emitted. The
/// caller joins workers and drops the old export guard before returning it.
/// A validated capture with ambiguous UniqueIds is also unavailable: its
/// serialized instances cannot be joined safely. Other decode, identity,
/// overlay, publication and plugin errors are not fallbacks.
pub(crate) fn export_with_fallback<T>(
    mut export: impl FnMut(bool) -> Result<T>,
    on_fallback: impl FnOnce(&CaptureUnavailable),
) -> Result<(T, Option<CaptureUnavailable>)> {
    match export(true) {
        Ok(value) => Ok((value, None)),
        Err(error) => {
            let Some(unavailable) = error.downcast_ref::<CaptureUnavailable>().cloned() else {
                return Err(error);
            };
            on_fallback(&unavailable);
            let value = export(false)
                .with_context(|| format!("Studio export fallback failed after {unavailable}"))?;
            Ok((value, Some(unavailable)))
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CaptureReport {
    pub(crate) attempts: usize,
    pub(crate) verdict: &'static str,
    pub(crate) fallback: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
}

thread_local! {
    // Collected on the export's calling thread after its workers have joined.
    // Scoped to a particular start, never a process/global last-result cache.
    static REPORTS: RefCell<Option<Vec<CaptureReport>>> = const { RefCell::new(None) };
}

pub(crate) fn record_report(report: CaptureReport) {
    REPORTS.with_borrow_mut(|reports| {
        if let Some(reports) = reports {
            reports.push(report);
        }
    });
}

pub(crate) fn collect_reports<T>(run: impl FnOnce() -> T) -> (T, Vec<CaptureReport>) {
    let previous = REPORTS.replace(Some(Vec::new()));
    let _restore = crate::system::files::OnDrop::new(|| REPORTS.set(previous));
    let result = run();
    (result, REPORTS.take().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(status: u32, exit: u32, message: &str) -> anyhow::Error {
        CaptureResponseError {
            status,
            exit,
            message: message.into(),
        }
        .into()
    }

    #[test]
    fn the_reports_of_a_start_are_its_own() {
        let report = |attempts| {
            record_report(CaptureReport {
                attempts,
                verdict: "used",
                fallback: None,
                reason: None,
            });
        };
        let attempts = |reports: Vec<CaptureReport>| {
            let attempts = reports.iter().map(|report| report.attempts);
            attempts.collect::<Vec<_>>()
        };
        report(1);
        let (inner, outer) = collect_reports(|| {
            report(2);
            let (value, inner) = collect_reports(|| {
                report(3);
                "done"
            });
            assert_eq!(value, "done");
            report(4);
            inner
        });
        assert_eq!((attempts(inner), attempts(outer)), (vec![3], vec![2, 4]));
        report(5);
        assert!(collect_reports(|| ()).1.is_empty());
    }

    #[test]
    fn capture_deadlines_and_other_failures_do_not_replay_work() {
        let mut calls = 0;
        let error = retry_capture::<()>(
            Duration::ZERO,
            |_| {
                calls += 1;
                Ok(())
            },
            |_, _, _| {},
        )
        .unwrap_err();
        assert_eq!((calls, error.attempts), (0, 0));
        for message in [
            "Native snapshot exceeded its response deadline",
            "DataModel owner expired",
        ] {
            let error = retry_capture::<()>(
                Duration::from_secs(1),
                |_| {
                    calls += 1;
                    Err(refusal(0xE004, 0xE004, message))
                },
                |_, _, _| {},
            )
            .unwrap_err();
            assert_eq!(error.attempts, 1);
        }
        assert_eq!(calls, 2);
        let error = retry_capture::<()>(
            Duration::from_millis(10),
            |_| Err(refusal(0xE004, 0xE004, CONTEXT_CHANGED)),
            |_, _, delay| assert!(delay.is_none()),
        )
        .unwrap_err();
        assert_eq!(error.attempts, 1);
    }

    #[test]
    fn export_integrity_failures_are_not_fallbacks_and_plugin_failure_is_final() {
        let error = export_with_fallback::<()>(
            |native| {
                assert!(native);
                anyhow::bail!("Native serialized parent disagrees with identity capture")
            },
            |_| panic!("identity failure must not be swallowed"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("identity capture"));
        let mut calls = 0;
        let error = export_with_fallback::<()>(
            |native| {
                calls += 1;
                if native {
                    Err(CaptureUnavailable {
                        attempts: 2,
                        reason: CONTEXT_CHANGED.into(),
                    }
                    .into())
                } else {
                    anyhow::bail!("plugin disconnected")
                }
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(calls, 2);
        let message = format!("{error:#}");
        assert!(message.contains("2 attempt(s)") && message.contains("plugin disconnected"));
    }
}
