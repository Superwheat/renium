//! Runtime structural discovery and in-process control for Studio focus-loss
//! render throttling.
//!
//! Zero addresses, offsets, vtable indices, or executable hashes are hardcoded:
//! every field, function, and vtable slot comes from what the render scheduler
//! does in the Studio PE image and is verified against live memory before any
//! change is made. Studio's own frame rate cap changes only while Renium holds it at
//! a number.
use super::*;
use crate::studio::fps::Action;
use frames::RenderThrottleLayout;

const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-fps.dll"));
const PARAM_SIZE: usize = 336;

static LAYOUTS: PerBuild<RenderThrottleLayout> = PerBuild::new();

pub(crate) struct FpsState {
    pub(crate) unlocked: bool,
    pub(crate) hook_installed: bool,
    pub(crate) last_throttle_count: i32,
    pub(crate) render_checks: u64,
    pub(crate) unthrottled_frames: u64,
}

pub(crate) struct FpsController {
    pid: u32,
    process: ProcessMemory,
    active_entry: usize,
    active_is_current: bool,
    owns_unlock: bool,
    pending_thread: Option<(HANDLE, usize)>,
    studio_base: usize,
    layout: RenderThrottleLayout,
    /// Where Studio's program has its own limit of frames a second, 0 for nowhere.
    limit: Option<u32>,
}

pub(crate) fn helper_loaded(pid: u32) -> Result<bool> {
    Ok(modules(pid)?
        .iter()
        .any(|module| is_fps_helper_module(&module.name)))
}

fn is_fps_helper_module(name: &str) -> bool {
    name.to_ascii_lowercase().starts_with("renium-fps-")
}

fn current_helper_name() -> String {
    format!("renium-fps-{:016x}.dll", fnv1a(HELPER))
}

fn helper_owning_slot(loaded: &[ModuleEntry], slot_value: usize) -> Option<&ModuleEntry> {
    loaded.iter().find(|module| {
        is_fps_helper_module(&module.name)
            && slot_value >= module.base
            && slot_value < module.base.saturating_add(module.size)
    })
}

pub(super) fn remote_export_address(
    process: &ProcessMemory,
    module: &ModuleEntry,
    export_name: &str,
) -> Result<usize> {
    let pe_offset = process.read_u32(module.base + 0x3c)? as usize;
    anyhow::ensure!(
        pe_offset
            .checked_add(0x108)
            .is_some_and(|end| end <= module.size),
        "Helper module {} has an invalid PE header",
        module.name
    );
    let header = process.read_vec(module.base + pe_offset, 0x108)?;
    anyhow::ensure!(
        read_u32(&header, 0)? == 0x4550 && u16::from_le_bytes([header[24], header[25]]) == 0x20b,
        "Helper module {} is not a valid 64-bit PE image",
        module.name
    );
    let exp_rva = read_u32(&header, 24 + 0x70)? as usize;
    let exp_size = read_u32(&header, 24 + 0x74)? as usize;
    anyhow::ensure!(
        exp_rva != 0 && exp_size >= 40 && exp_rva.saturating_add(exp_size) <= module.size,
        "Helper module {} has no export directory",
        module.name
    );
    let dir = process.read_vec(module.base + exp_rva, 40)?;
    let num_names = read_u32(&dir, 24)? as usize;
    let funcs_rva = read_u32(&dir, 28)? as usize;
    let names_rva = read_u32(&dir, 32)? as usize;
    let ords_rva = read_u32(&dir, 36)? as usize;
    anyhow::ensure!(
        num_names <= 4096,
        "Helper module {} has an unexpected export count ({num_names})",
        module.name
    );
    for idx in 0..num_names {
        let name_rva = process.read_u32(module.base + names_rva + idx * 4)? as usize;
        if read_c_string(process, module.base + name_rva, 128).as_deref() == Some(export_name) {
            let mut ord_bytes = [0u8; 2];
            process.read(module.base + ords_rva + idx * 2, &mut ord_bytes)?;
            let ord = u16::from_le_bytes(ord_bytes) as usize;
            let fn_rva = process.read_u32(module.base + funcs_rva + ord * 4)? as usize;
            anyhow::ensure!(
                fn_rva < exp_rva || fn_rva >= exp_rva.saturating_add(exp_size),
                "Helper export {export_name} in {} is unexpectedly forwarded",
                module.name
            );
            return Ok(module.base + fn_rva);
        }
    }
    bail!(
        "Helper module {} does not export {export_name}",
        module.name
    )
}

fn load_current_helper(process: &ProcessMemory, loaded: &[ModuleEntry]) -> Result<usize> {
    let studio_path = loaded
        .iter()
        .find(|module| is_studio_program(&module.name))
        .map(|module| module.path.as_path());
    let bytes = studio_path
        .and_then(|path| {
            crate::studio::native::patches::helper_bytes_for_executable(
                path,
                crate::studio::native::patches::HelperKind::Fps,
            )
        })
        .map(std::borrow::Cow::Owned)
        .unwrap_or(std::borrow::Cow::Borrowed(HELPER));
    let path = helper_file("renium-fps", &bytes)?;
    let entry = helper_export_rva(&path, c"ReniumFpsStep")?;
    let base = ensure_library_loaded(process, loaded, 5_000, &path)?;
    Ok(base + entry)
}

impl FpsController {
    pub(crate) fn open(pid: u32, allow_load_new: bool) -> Result<Self> {
        let loaded = modules(pid)?;
        let studio = loaded
            .iter()
            .find(|module| is_studio_program(&module.name))
            .context("Studio executable module was not found for FPS control")?;
        let layout = layout(&studio.path)?;
        let process = ProcessMemory::open_for(NativeOperation::FpsUnlock, pid)?;
        verify_loaded_image(&process, studio, layout.image_stamp)?;

        let current_name = current_helper_name();
        let slot_value = process.read_u64(studio.base + layout.vtable_slot_rva)? as usize;
        let expected = studio.base + layout.should_skip_rva;
        let slot_owner = (slot_value != expected)
            .then(|| helper_owning_slot(&loaded, slot_value))
            .flatten();

        let (active_entry, active_is_current) = if let Some(owner) = slot_owner {
            let is_current = owner.name.eq_ignore_ascii_case(&current_name);
            let entry = remote_export_address(&process, owner, "ReniumFpsStep")?;
            (entry, is_current)
        } else if !allow_load_new {
            let existing = loaded
                .iter()
                .find(|m| m.name.eq_ignore_ascii_case(&current_name))
                .or_else(|| loaded.iter().find(|m| is_fps_helper_module(&m.name)))
                .context("No Studio FPS helper is loaded in this process")?;
            let is_current = existing.name.eq_ignore_ascii_case(&current_name);
            let entry = remote_export_address(&process, existing, "ReniumFpsStep")?;
            (entry, is_current)
        } else {
            let entry = load_current_helper(&process, &loaded)?;
            (entry, true)
        };

        let mut controller = Self {
            pid,
            process,
            active_entry,
            active_is_current,
            owns_unlock: false,
            pending_thread: None,
            studio_base: studio.base,
            layout,
            limit: None,
        };
        if allow_load_new && !controller.active_is_current {
            controller.upgrade_active_helper()?;
        }
        Ok(controller)
    }

    fn upgrade_active_helper(&mut self) -> Result<()> {
        if self.active_is_current {
            return Ok(());
        }
        let _ = self.run_step_on(self.active_entry, Action::Default)?;
        let slot_value =
            self.process
                .read_u64(self.studio_base + self.layout.vtable_slot_rva)? as usize;
        let expected = self.studio_base + self.layout.should_skip_rva;
        anyhow::ensure!(
            slot_value == expected,
            "Previous Studio FPS helper did not restore RenderSchedulerState vtable slot"
        );
        let loaded = modules(self.pid)?;
        let entry = load_current_helper(&self.process, &loaded)?;
        self.active_entry = entry;
        self.active_is_current = true;
        Ok(())
    }

    fn reap_pending_thread(&mut self) -> Result<()> {
        let Some((thread, addr)) = self.pending_thread else {
            return Ok(());
        };
        let waited = unsafe { WaitForSingleObject(thread, 0) };
        if waited != WAIT_OBJECT_0 {
            bail!("Studio process is not responding (suspended or busy)");
        }
        self.pending_thread = None;
        unsafe {
            CloseHandle(thread);
            if addr != 0 {
                VirtualFreeEx(self.process.handle, addr as *mut c_void, 0, MEM_RELEASE);
            }
        }
        Ok(())
    }

    fn limit(&mut self) -> u32 {
        *self.limit.get_or_insert_with(|| {
            let found = modules(self.pid).and_then(|loaded| {
                let studio = studio_module(&loaded)?;
                Ok(film::limit(&self.process, studio)? - studio.base)
            });
            // Without it the frames wait in the helper.
            found.map_or(0, |at| at as u32)
        })
    }

    fn run_step_on(&mut self, entry: usize, action: Action) -> Result<FpsState> {
        self.reap_pending_thread()?;
        let mut bytes = [0u8; PARAM_SIZE];
        put_u32(&mut bytes, 0, PARAM_SIZE as u32);
        put_u32(&mut bytes, 4, 1);
        put_u32(&mut bytes, 8, action.code());
        put_u32(&mut bytes, 12, self.layout.frame_counter_offset);
        put_u32(&mut bytes, 16, self.layout.throttle_count_offset);
        put_u32(&mut bytes, 20, self.layout.reset_counter_value as u32);
        put_u64(
            &mut bytes,
            24,
            self.studio_base + self.layout.vtable_slot_rva,
        );
        put_u64(
            &mut bytes,
            32,
            self.studio_base + self.layout.should_skip_rva,
        );
        put_u32(&mut bytes, 48, action.most());
        if action.most() > 0 {
            put_u32(&mut bytes, 60, self.limit());
        }

        let mut remote = self.process.allocate(PARAM_SIZE)?;
        self.process.write(remote.address, &bytes)?;
        let thread = self.process.start_thread(entry, remote.address)?;
        let waited = unsafe { WaitForSingleObject(thread, 3_000) };
        if waited != WAIT_OBJECT_0 {
            if waited == WAIT_TIMEOUT {
                let addr = remote.address;
                remote.address = 0;
                self.pending_thread = Some((thread, addr));
                bail!("Studio FPS helper exceeded its 3000ms deadline (process may be suspended)");
            }
            let error = std::io::Error::last_os_error();
            unsafe {
                CloseHandle(thread);
            }
            remote.address = 0;
            bail!("Could not wait for the Studio FPS helper: {error}");
        }
        let mut exit_code = 0;
        let ok = unsafe { GetExitCodeThread(thread, &mut exit_code) };
        unsafe {
            CloseHandle(thread);
        }
        anyhow::ensure!(
            ok != 0,
            "Could not read the Studio FPS helper result: {}",
            std::io::Error::last_os_error()
        );
        anyhow::ensure!(
            exit_code == 0,
            "Studio FPS helper rejected its request ({exit_code})"
        );
        self.process.read(remote.address, &mut bytes)?;
        anyhow::ensure!(read_u32(&bytes, 40)? == 1, "{}", refusal(&bytes[80..]));
        Ok(FpsState {
            unlocked: read_u32(&bytes, 44)? != 0,
            hook_installed: read_u32(&bytes, 52)? != 0,
            last_throttle_count: read_i32(&bytes, 56)?,
            render_checks: read_u64(&bytes, 64)?,
            unthrottled_frames: read_u64(&bytes, 72)?,
        })
    }

    pub(crate) fn step(&mut self, action: Action) -> Result<FpsState> {
        if action.holds() && !self.active_is_current {
            self.upgrade_active_helper()?;
        }
        let state = self.run_step_on(self.active_entry, action)?;
        match action {
            Action::Default => self.owns_unlock = false,
            _ if state.unlocked && action.holds() => self.owns_unlock = true,
            _ => {}
        }
        Ok(state)
    }
}

impl Drop for FpsController {
    fn drop(&mut self) {
        if self.owns_unlock && self.pending_thread.is_none() {
            let _ = self.step(Action::Default);
        }
        if let Some((thread, addr)) = self.pending_thread.take() {
            unsafe {
                if WaitForSingleObject(thread, 0) == WAIT_OBJECT_0 && addr != 0 {
                    VirtualFreeEx(self.process.handle, addr as *mut c_void, 0, MEM_RELEASE);
                }
                CloseHandle(thread);
            }
        }
    }
}

pub(super) fn probe(memory: &ProcessMemory, studio: &ModuleEntry) -> Result<serde_json::Value> {
    let layout = layout(&studio.path)?;
    verify_loaded_image(memory, studio, layout.image_stamp)?;

    let slot_value = memory.read_u64(studio.base + layout.vtable_slot_rva)? as usize;
    let expected = studio.base + layout.should_skip_rva;
    if slot_value != expected {
        let loaded = modules(memory.pid)?;
        let owner = helper_owning_slot(&loaded, slot_value).with_context(|| {
            format!(
                "Live RenderSchedulerState vtable slot 0x{slot_value:X} does not match expected 0x{expected:X}"
            )
        })?;
        remote_export_address(memory, owner, "ReniumFpsStep")?;
    }

    Ok(serde_json::json!({
        "pushRenderStateRva": layout.push_rva,
        "popRenderStateRva": layout.pop_rva,
        "vtableSlotRva": layout.vtable_slot_rva,
        "shouldSkipRenderRva": layout.should_skip_rva,
        "frameCounterOffset": layout.frame_counter_offset,
        "throttleCountOffset": layout.throttle_count_offset,
        "resetCounterValue": layout.reset_counter_value,
    }))
}

fn layout(path: &Path) -> Result<RenderThrottleLayout> {
    LAYOUTS.get(path, frames::render_throttle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C)]
    struct FakeState {
        vtable: *mut *mut c_void,
        pad: [u8; 0x60],
        frame_counter: i32,
        throttle_count: i32,
    }

    unsafe extern "system" fn fake_should_skip(
        _self: *mut c_void,
        _a2: *mut c_void,
        _a3: *mut c_void,
        _a4: *mut c_void,
    ) -> bool {
        false
    }

    #[test]
    fn the_helper_of_another_renium_hands_over_before_this_one_works() -> Result<()> {
        use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
        let other = "renium-fps-0000000000000003.dll";
        let file = crate::tests::support::temp_dir("fps-other-helper").join(other);
        fs::write(&file, HELPER)?;
        anyhow::ensure!(!unsafe { LoadLibraryW(wide(file.as_os_str()).as_ptr()) }.is_null());
        let pid = std::process::id();
        let loaded = modules(pid)?;
        let other = loaded.iter().find(|module| module.name == other);
        let process = ProcessMemory::open(pid)?;
        process.verified.set(true);
        let entry = remote_export_address(&process, other.context("not loaded")?, "ReniumFpsStep")?;

        let mut vtable = Box::new([fake_should_skip as *const () as usize; 2]);
        let [_, skips] = *vtable;
        let slot = &raw mut vtable[1];
        let owner = || -> Result<Option<String>> {
            let value = unsafe { slot.read_volatile() };
            Ok(helper_owning_slot(&modules(pid)?, value).map(|module| module.name.clone()))
        };
        let mut controller = FpsController {
            pid,
            process,
            active_entry: entry,
            active_is_current: false,
            owns_unlock: false,
            pending_thread: None,
            studio_base: 0,
            layout: RenderThrottleLayout {
                push_rva: 0,
                pop_rva: 0,
                vtable_slot_rva: slot as usize,
                should_skip_rva: skips,
                frame_counter_offset: std::mem::offset_of!(FakeState, frame_counter) as u32,
                throttle_count_offset: std::mem::offset_of!(FakeState, throttle_count) as u32,
                reset_counter_value: 3,
                image_stamp: [0; 3],
            },
            limit: None,
        };
        assert!(controller.run_step_on(entry, Action::Unlock)?.unlocked);
        assert_eq!(owner()?.as_deref(), Some("renium-fps-0000000000000003.dll"));
        assert!(controller.step(Action::Status)?.unlocked);
        assert!(
            !controller.active_is_current,
            "a question changed the helper"
        );
        assert!(controller.step(Action::Unlock)?.unlocked);
        assert_eq!(owner()?, Some(current_helper_name()));
        assert!(controller.active_is_current && controller.owns_unlock);
        assert!(!controller.step(Action::Default)?.unlocked);
        assert_eq!(unsafe { slot.read_volatile() }, skips);
        Ok(())
    }

    #[test]
    fn native_fps_helper_regression_passes() {
        crate::tests::support::native_test_passes("renium-fps-test");
    }

    #[test]
    fn cross_version_helper_export_resolves_and_hands_off_cleanly() -> Result<()> {
        use windows_sys::Win32::Foundation::FreeLibrary;
        use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;

        let temp = crate::tests::support::temp_dir("fps-cross-version");
        let old_path = temp.join("renium-fps-0000000000000001.dll");
        let new_path = temp.join("renium-fps-0000000000000002.dll");
        fs::write(&old_path, HELPER)?;
        fs::write(&new_path, HELPER)?;

        let old_mod = unsafe { LoadLibraryW(wide(old_path.as_os_str()).as_ptr()) };
        let new_mod = unsafe { LoadLibraryW(wide(new_path.as_os_str()).as_ptr()) };
        anyhow::ensure!(!old_mod.is_null() && !new_mod.is_null());

        let result = (|| -> Result<()> {
            let pid = std::process::id();
            let loaded = modules(pid)?;
            let old_entry_mod = loaded
                .iter()
                .find(|m| {
                    m.name
                        .eq_ignore_ascii_case("renium-fps-0000000000000001.dll")
                })
                .context("old helper module not found")?;
            let new_entry_mod = loaded
                .iter()
                .find(|m| {
                    m.name
                        .eq_ignore_ascii_case("renium-fps-0000000000000002.dll")
                })
                .context("new helper module not found")?;

            let memory = ProcessMemory::open_read_only(pid)?;
            let old_step = remote_export_address(&memory, old_entry_mod, "ReniumFpsStep")?;
            let new_step = remote_export_address(&memory, new_entry_mod, "ReniumFpsStep")?;
            assert_ne!(old_step, new_step);

            let mut vtable: [*mut c_void; 2] = [null_mut(), fake_should_skip as *mut c_void];
            let expected = vtable[1] as usize;
            let slot_addr = std::ptr::addr_of_mut!(vtable[1]) as usize;

            type StepFn = unsafe extern "system" fn(*mut c_void) -> u32;
            let call_step = |entry: usize, action: u32| -> Result<(u32, u32, u32)> {
                let mut buf = [0u8; PARAM_SIZE];
                put_u32(&mut buf, 0, PARAM_SIZE as u32);
                put_u32(&mut buf, 4, 1);
                put_u32(&mut buf, 8, action);
                put_u32(
                    &mut buf,
                    12,
                    std::mem::offset_of!(FakeState, frame_counter) as u32,
                );
                put_u32(
                    &mut buf,
                    16,
                    std::mem::offset_of!(FakeState, throttle_count) as u32,
                );
                put_u32(&mut buf, 20, 3);
                put_u64(&mut buf, 24, slot_addr);
                put_u64(&mut buf, 32, expected);
                let func: StepFn = unsafe { transmute(entry) };
                let rc = unsafe { func(buf.as_mut_ptr().cast()) };
                assert_eq!(rc, 0);
                Ok((
                    read_u32(&buf, 40)?,
                    read_u32(&buf, 44)?,
                    read_u32(&buf, 52)?,
                ))
            };

            assert_eq!(call_step(old_step, 2)?, (1, 1, 1));
            let hooked_slot = vtable[1] as usize;
            assert_ne!(hooked_slot, expected);
            assert_eq!(
                helper_owning_slot(&loaded, hooked_slot).map(|m| m.base),
                Some(old_entry_mod.base)
            );
            assert_eq!(call_step(new_step, 0)?.0, 0);
            let owner = helper_owning_slot(&loaded, hooked_slot).unwrap();
            let owner_step = remote_export_address(&memory, owner, "ReniumFpsStep")?;
            assert_eq!(call_step(owner_step, 0)?, (1, 1, 1));
            assert_eq!(call_step(owner_step, 1)?, (1, 0, 0));
            assert_eq!(vtable[1] as usize, expected);
            assert_eq!(call_step(new_step, 2)?, (1, 1, 1));
            assert_eq!(
                helper_owning_slot(&loaded, vtable[1] as usize).map(|m| m.base),
                Some(new_entry_mod.base)
            );
            assert_eq!(call_step(new_step, 1)?, (1, 0, 0));
            assert_eq!(vtable[1] as usize, expected);
            Ok(())
        })();

        unsafe {
            FreeLibrary(new_mod);
            FreeLibrary(old_mod);
        }
        let _ = fs::remove_dir_all(&temp);
        result
    }
}
