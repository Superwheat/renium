//! Studio draws every frame of a window that lost focus while an `FpsControl`
//! asks for it.
use super::*;
use crate::studio::fps::{Action, Status};

const FPS_REQUEST: u32 = 9;

pub(crate) struct FpsControl {
    pid: u32,
    found: Option<([u64; 2], [u8; 16], Vec<u8>)>,
}

impl FpsControl {
    pub(crate) fn open(pid: u32) -> Result<Self> {
        Ok(Self { pid, found: None })
    }

    /// An unlock lasts for some seconds, so that of a process that died ends.
    pub(crate) fn step(&mut self, action: Action) -> Result<Status> {
        if action == Action::Unlock && self.found.is_none() {
            let image = image::Image::open(&process_executable_path(self.pid)?)?;
            let throttle = lookup::throttle(&image)?;
            let numbers = [throttle.slot, throttle.method].map(|at| at - image.base);
            let last = i64::try_from(throttle.last)?;
            let fields = [throttle.counter, throttle.count, last];
            let fields = fields.map(|field| (field as i32).to_le_bytes());
            self.found = Some((numbers, image.uuid, fields.concat()));
        }
        let (numbers, uuid, fields) = match (&self.found, action) {
            (Some((numbers, uuid, fields)), Action::Unlock) => (*numbers, *uuid, &fields[..]),
            _ => Default::default(),
        };
        let action = match action {
            Action::Status => 0,
            Action::Default => 1,
            Action::Unlock => 2,
        };
        let [state, frames] = ask_helper(self.pid, FPS_REQUEST, action, numbers, &uuid, fields)?;
        Ok(Status {
            unlocked: state & 1 != 0,
            hook_installed: state & 2 != 0,
            focused: state & 4 != 0,
            throttle_count: (state >> 32) as i32,
            unthrottled_frames: frames,
            ..Status::default()
        })
    }
}
