use anyhow::Result;

use super::{Action, FpsBackend, Status, identity};
use crate::studio::native::serializer::FpsControl;

pub(super) struct Backend {
    pid: u32,
    identity: Option<String>,
    control: FpsControl,
}

impl Backend {
    pub(super) fn new(pid: u32) -> Result<Self> {
        Ok(Self {
            pid,
            identity: identity(pid),
            control: FpsControl::open(pid)?,
        })
    }
}

impl FpsBackend for Backend {
    fn is_running(&self) -> bool {
        self.identity.is_some() && identity(self.pid) == self.identity
    }

    fn step(&mut self, action: Action) -> Result<Status> {
        self.control.step(action)
    }
}
