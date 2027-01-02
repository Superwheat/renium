//! Studio draws every frame of a window that lost focus while an `FpsControl`
//! asks for it.
use super::*;
use crate::studio::fps::{Action, Status};

const FPS_REQUEST: u32 = 9;

pub(crate) struct FpsControl {
    pid: u32,
    limit_told: bool,
    found: Option<([u64; 2], [u8; 16], Vec<u8>)>,
}

impl FpsControl {
    pub(crate) fn open(pid: u32) -> Result<Self> {
        Ok(Self {
            pid,
            limit_told: false,
            found: None,
        })
    }

    /// An unlock lasts for some seconds, so that of a process that died ends.
    pub(crate) fn step(&mut self, action: Action) -> Result<Status> {
        if action.holds() && self.found.is_none() {
            let image = image::Image::open(&process_executable_path(self.pid)?)?;
            let throttle = lookup::throttle(&image)?;
            let numbers = [throttle.slot, throttle.method].map(|at| at - image.base);
            let last = i64::try_from(throttle.last)?;
            let fields = [throttle.counter, throttle.count, last];
            let fields = fields.map(|field| (field as i32).to_le_bytes());
            self.found = Some((numbers, image.uuid, fields.concat()));
        }
        if action.most() > 0 && !self.limit_told {
            // Without it the frames wait in the helper.
            let _ = film::tell_limit(self.pid);
            self.limit_told = true;
        }
        let (numbers, uuid, fields) = match (&self.found, action) {
            (Some((numbers, uuid, fields)), action) if action.holds() => {
                let mut fields = fields.clone();
                if action.most() > 0 {
                    fields.extend(action.most().to_le_bytes());
                }
                (*numbers, *uuid, fields)
            }
            _ => Default::default(),
        };
        let [state, frames] = ask_helper(
            self.pid,
            FPS_REQUEST,
            action.code(),
            numbers,
            &uuid,
            &fields,
        )?;
        anyhow::ensure!(
            action.most() == 0 || state & 8 != 0,
            "This Studio was open before Renium was updated: restart it to hold it at a number"
        );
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
