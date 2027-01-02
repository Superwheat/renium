use super::*;
use crate::automation::reconcile::{observe_terrain, observe_terrain_beside};
use crate::studio::bridge::WaitingStep;

fn edit_runtime(context: &BoundContext) -> Result<&str> {
    (context.runtime_id.as_deref()).context("Live Sync has no Studio runtime")
}

#[derive(Default)]
pub(super) struct Observer {
    relay: Vec<String>,
    attached: bool,
    paused: bool,
    catch_up: bool,
    retry_at: Option<Instant>,
    retry_delay: Duration,
    pub(super) error: Option<String>,
}

impl Observer {
    /// The observer of a session that starts, for which Studio is asked where
    /// it has not `begun` with the answer to that. The plugin hears of the
    /// observer with the start's next request, as long as the step lives.
    pub(super) fn start(
        context: &BoundContext,
        bridge: &BridgeServer,
        begun: Option<Value>,
    ) -> (Self, Option<WaitingStep>) {
        let mut observer = Self::default();
        let mut step = None;
        let state = begun.map_or_else(
            || {
                let state = bridge.call_for_runtime_with_timeout(
                    "getStudioChangeState",
                    json!({"start": false, "nativeTerrainRelay": true}),
                    BridgeTarget::Edit,
                    edit_runtime(context)?,
                    Some(Duration::from_secs(3)),
                )?;
                ensure_plugin_api_ok(&state)?;
                Ok(state)
            },
            Ok,
        );
        match state {
            Ok(state) => observer.follow(context, &state, |runtime, path, catch_up| {
                step = Some(observe_terrain_beside(bridge, runtime, path, catch_up)?);
                Ok(())
            }),
            Err(error) => observer.failed(error, Instant::now()),
        }
        observer.catch_up = true;
        (observer, step)
    }

    pub(super) fn wait_seconds(&self) -> f64 {
        if self.paused {
            return 1.0;
        }
        self.retry_at.map_or(25.0, |deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .as_secs_f64()
                .clamp(0.1, 25.0)
        })
    }

    pub(super) fn refresh(&mut self, context: &BoundContext, bridge: &BridgeServer, state: &Value) {
        self.follow(context, state, |runtime, path, catch_up| {
            observe_terrain(bridge, runtime, path, catch_up)
        });
    }

    fn follow(
        &mut self,
        context: &BoundContext,
        state: &Value,
        observe: impl FnOnce(&str, &[String], bool) -> Result<()>,
    ) {
        if state["tracking"].as_bool() == Some(false)
            || state["twoWaySyncEnabled"].as_bool() == Some(false)
        {
            *self = Self {
                catch_up: true,
                ..Self::default()
            };
            return;
        }
        if state["nativeTerrainPaused"].as_bool() == Some(true) {
            self.pause();
            return;
        }
        let catch_up = self.catch_up;
        let path = serde_json::from_value(state["nativeTerrainRelay"].clone())
            .context("Studio has no Terrain relay; update the plugin if tracking is running");
        self.update(path, Instant::now(), |path| {
            let runtime = edit_runtime(context)?;
            anyhow::ensure!(
                state["runtimeId"].as_str() == Some(runtime),
                "Terrain relay runtime changed"
            );
            observe(runtime, path, catch_up)
        });
        self.catch_up = true;
    }

    fn failed(&mut self, error: anyhow::Error, now: Instant) {
        let message = format!(
            "unavailable, Studio Terrain edits will not sync live; retrying automatically: {error:#}"
        );
        if self.error.as_ref() != Some(&message) {
            log_global(5, format_args!("[renium] Terrain observation {message}"));
        }
        self.error = Some(message);
        self.attached = false;
        self.retry_delay = next_retry_delay(self.retry_delay);
        self.retry_at = Some(now + self.retry_delay);
    }

    fn pause(&mut self) {
        self.paused = true;
        self.catch_up = true;
        self.attached = false;
        self.retry_at = None;
        self.retry_delay = Duration::ZERO;
        self.error = Some("waiting for Edit mode".into());
    }

    fn update(
        &mut self,
        path: Result<Vec<String>>,
        now: Instant,
        attach: impl FnOnce(&[String]) -> Result<()>,
    ) {
        self.paused = false;
        let path = match path {
            Ok(path) => path,
            Err(error) => {
                self.relay.clear();
                if self.retry_at.is_none_or(|deadline| now >= deadline) {
                    self.failed(error, now);
                }
                self.attached = false;
                return;
            }
        };
        if path != self.relay {
            self.relay = path;
            self.attached = false;
            self.retry_at = None;
            self.retry_delay = Duration::ZERO;
        }
        if self.attached || self.retry_at.is_some_and(|deadline| now < deadline) {
            return;
        }
        match attach(&self.relay) {
            Ok(()) => {
                self.attached = true;
                self.error = None;
                self.retry_at = None;
                self.retry_delay = Duration::ZERO;
            }
            Err(error) => self.failed(error, now),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terrain_observation_recovers_and_follows_replaced_relays() {
        let mut observer = Observer::default();
        let now = Instant::now();
        let path = vec!["CoreGui".into(), "ReniumTerrainChanges_edit".into()];
        observer.update(Ok(path.clone()), now, |_| {
            anyhow::bail!("model transitioning")
        });
        assert!(observer.error.is_some());
        observer.update(Ok(path.clone()), now, |_| panic!("retry must back off"));
        observer.update(Ok(path.clone()), now + Duration::from_secs(1), |_| Ok(()));
        assert!(observer.attached && observer.error.is_none());
        observer.update(Ok(path.clone()), now, |_| {
            panic!("healthy relays need no rediscovery")
        });
        observer.update(
            Err(anyhow::anyhow!("tracking stopped")),
            now,
            |_| unreachable!(),
        );
        assert!(!observer.attached);
        let replaced = vec!["CoreGui".into(), "ReniumTerrainChanges_replaced".into()];
        observer.update(Ok(replaced.clone()), now, |actual| {
            assert_eq!(actual, replaced);
            Ok(())
        });
        assert!(observer.attached && observer.error.is_none());
        observer.pause();
        assert!(!observer.attached && observer.wait_seconds() == 1.0);
        observer.update(Ok(replaced.clone()), now, |_| Ok(()));
        assert!(observer.attached && observer.error.is_none());
        let mut restarted = Observer::default();
        restarted.update(Ok(replaced), now, |_| Ok(()));
        assert!(restarted.attached);
    }

    #[test]
    fn an_attachment_waits_longer_after_each_failure_and_not_for_a_new_relay() {
        let start = Instant::now();
        let after = |millis| start + Duration::from_millis(millis);
        let [edit, other] = ["edit", "other"].map(|id| vec![format!("ReniumTerrainChanges_{id}")]);
        let fails = |observer: &mut Observer, relay: &[String], at| {
            let mut tried = false;
            observer.update(Ok(relay.to_vec()), at, |_| {
                tried = true;
                anyhow::bail!("model transitioning")
            });
            tried
        };
        let mut observer = Observer::default();
        assert!(fails(&mut observer, &edit, start));
        assert!(!fails(&mut observer, &edit, after(249)));
        assert!(fails(&mut observer, &edit, after(250)));
        assert_eq!(observer.retry_at, Some(after(750)));

        // Another relay is tried at once, and its failures count anew.
        assert!(fails(&mut observer, &other, after(300)));
        assert_eq!(observer.retry_at, Some(after(550)));
        let lost = || Err(anyhow::anyhow!("tracking stopped"));
        observer.update(lost(), after(400), |_| unreachable!());
        assert_eq!(observer.retry_at, Some(after(550)));
        observer.update(lost(), after(550), |_| unreachable!());
        assert_eq!(observer.retry_at, Some(after(1050)));
        assert!(
            fails(&mut observer, &other, after(600)),
            "the same one is back"
        );

        // One that is attached leaves nothing of the failures before.
        observer.update(Ok(edit.clone()), after(700), |_| Ok(()));
        assert!(observer.attached && observer.error.is_none());
        assert_eq!(observer.wait_seconds(), 25.0);
        assert!(
            fails(&mut observer, &other, after(800)),
            "another took over"
        );
        observer.update(Ok(other.clone()), after(1050), |_| Ok(()));
        observer.update(lost(), after(1100), |_| unreachable!());
        assert!(!observer.attached);
        assert_eq!(observer.retry_at, Some(after(1350)));

        // Play pauses it. Edit mode gets it back at once, with what it missed.
        assert!(fails(&mut observer, &other, after(1101)));
        observer.pause();
        assert!(observer.catch_up && observer.retry_at.is_none());
        assert_eq!(observer.error.as_deref(), Some("waiting for Edit mode"));
        assert!(fails(&mut observer, &other, after(1102)));
        assert_eq!(observer.retry_at, Some(after(1352)));
        observer.update(Ok(other), after(1352), |_| Ok(()));
        assert_eq!(observer.wait_seconds(), 25.0);
    }
}
