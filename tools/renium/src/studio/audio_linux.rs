use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;

use super::{Action, Status};
use crate::studio::native::serializer::AudioControl;

pub(super) struct Backend(AudioControl);

impl Backend {
    pub(super) fn new(pid: u32, _dir: &Path) -> Result<Self> {
        AudioControl::open(pid).map(Self)
    }

    pub(super) fn step(&mut self, action: Action) -> Result<Status> {
        self.0.step(action)
    }

    pub(super) fn wait(&self, settled: bool, asked: impl Fn() -> bool) {
        let ends = Instant::now() + Duration::from_secs(if settled { 2 } else { 0 });
        loop {
            std::thread::sleep(Duration::from_millis(200));
            if asked() || Instant::now() >= ends {
                return;
            }
        }
    }
}
