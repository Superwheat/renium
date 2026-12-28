use super::gamepad::{
    GamepadAction, GamepadInitialState, GamepadSessionReady, GamepadStateReport, HeldControls,
    NativeInput, VIRTUAL_DEVICE_ID,
};
use super::kept::Kept;
use super::probes::{NativeOperation, Unjudged};
use super::types::{CAPTURE_ROW_SIZE, NativeCapture, NativeReadReceipt};
use super::x64;
use super::x64::engine::{self, ContinuationAbi, SerializerTrace, TASK_MANAGER, TaskQueue};
use super::x64::image::{PeImage, PeSection, read_i32, read_u32, read_u64, slice};
use super::x64::{accessors, flow, frames, history, loader, reflection, requests, signals};
#[path = "windows_task_abi.rs"]
mod task_abi;
#[path = "windows_task_context.rs"]
mod task_context;
use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use task_context::*;
#[path = "windows_capture_roots.rs"]
mod capture_roots;
use super::{NativeCaptureRoot, NativeInstances};
use capture_roots::NativeCaptureRootResult;
pub(crate) use capture_roots::capture_live_instances;
#[path = "windows_probes.rs"]
mod probes;
pub(super) use probes::{probe_file, probe_operation};
use std::ffi::{OsStr, c_void};
use std::fs;
use std::io::Read;
use std::mem::{size_of, transmute, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::studio::native::field_batch::NativePropertyPath;
use anyhow::{Context, Result, bail};
#[path = "windows_audio.rs"]
mod audio;
#[path = "windows_file.rs"]
mod file;
#[path = "windows_film.rs"]
mod film;
#[path = "windows_fps.rs"]
mod fps;
#[path = "windows_gamepad.rs"]
mod gamepad;
#[path = "windows_image.rs"]
mod image;
#[path = "windows_import.rs"]
mod import;
use image::{Functions, ImageView, PerBuild, read_image};
#[path = "windows_layout.rs"]
mod layout;
#[path = "windows_memory_areas.rs"]
mod memory_areas;
#[path = "windows_observation.rs"]
mod observation;
#[path = "windows_pace.rs"]
mod pace;
#[path = "windows_package_notice.rs"]
mod package_notice;
#[path = "windows_panels.rs"]
mod panels;
#[path = "windows_properties.rs"]
mod properties;
#[path = "windows_publish_as.rs"]
mod publish_as;
#[path = "windows_saves.rs"]
mod saves;
#[path = "windows_texture_memory.rs"]
mod texture_memory;
#[path = "windows_undo_selection.rs"]
mod undo_selection;
pub(crate) use crate::project::workflows::windows_launch::{Heard, hear};
pub(crate) use audio::{AudioOutputGate, AudioTap};
pub(crate) use film::FilmHook;
pub(crate) use fps::{FpsController, helper_loaded as fps_helper_loaded};
pub(crate) use gamepad::{
    connect_gamepad_session, disconnect_gamepad_runtimes, execute_gamepad_actions, live_gamepad,
    open_native_input, prune_gamepad_sessions, release_gamepad_inputs, release_native_inputs,
    send_native_input, set_gamepad_connected, set_gamepad_slot,
};
pub(crate) use import::read_service_payload;
pub(crate) use layout::{keep_layout, note_settings_change};
pub(crate) use observation::{AttributeGuard, begin_attribute_guard, begin_attribute_relay};
pub(crate) use pace::skip_waits;
pub(crate) use package_notice::suppress_package_notices;
pub(crate) use panels::find_panels;
pub(crate) use publish_as::{PreparedPublishAs, prepare_publish_as};
pub(crate) use saves::{restore_saves, separate_saves, separate_saves_port};
pub(super) use texture_memory::set_permission;
pub(crate) use undo_selection::keep_selection_across_undo;
#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
pub(crate) use properties::{
    NativeProperty, NativePropertyBatch, NativeTerrain, observe_terrain, prepare_property,
    prepare_terrain, register_history, studio_post,
};
use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx, VirtualFreeEx,
};
use windows_sys::Win32::System::Threading::{
    CreateRemoteThread, GetExitCodeThread, OpenProcess, PROCESS_CREATE_THREAD, PROCESS_DUP_HANDLE,
    PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_VM_OPERATION, PROCESS_VM_READ,
    PROCESS_VM_WRITE, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
};

use crate::studio::bridge::{BridgeTarget, ended_text};
use crate::studio::is_studio_program;
use crate::studio::native::snapshot::{
    NativeSnapshot, NativeSnapshotRoots, finalize_native_snapshot, temporary_output_path,
};
use crate::system::LockRecover;
use crate::system::files::{atomic_write_file, fnv1a};

const HELPER_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-studio-helper.dll"));
const PARAM_SIZE: usize = 6032;
const PARAM_STATUS: usize = 68;
const PARAM_OUTPUT_SIZE: usize = 72;
const PARAM_CONTEXT_MICROS: usize = 80;
const PARAM_COLLECT_MICROS: usize = 88;
const PARAM_SERIALIZE_MICROS: usize = 96;
const PARAM_WRITE_MICROS: usize = 104;
const PARAM_REQUESTED_MXCSR: usize = 128;
const PARAM_PLACE_MODE: usize = 136;
const PARAM_DATA_MODEL_INSTANCE_OFFSET: usize = 140;
const PARAM_ROOTS: usize = 144;
const PARAM_OUTPUT_PATH: usize = 4240;
const PARAM_ERROR: usize = 5280;
const PARAM_TASK_CONTEXT: usize = 5792;
const PARAM_SUBMIT_TASK: usize = 5800;
const PARAM_TIMEOUT: usize = 5808;
const PARAM_CHILDREN_OFFSET: usize = 5812;
const PARAM_SELF_OFFSET: usize = 5816;
const PARAM_IDENTITY_BINDING: usize = 5840;
const PARAM_IDENTITY_GETTER: usize = 5848;
const PARAM_DEBUG_ID_GETTER: usize = 5856;
const CAPTURE_HEADER_SIZE: usize = 440;
const CAPTURE_HEADER_MAGIC: u32 = 0x50414352; // RCAP; capture uses version 4.
const PARAM_CAPTURE_MODE: usize = 5880;
const PARAM_PARENT_OFFSET: usize = 5884;
const PARAM_WINDOW: usize = 5888;
const PARAM_PROCESS_ID: usize = 5896;
const MAX_ROOTS: usize = super::ROOTS_PER_CAPTURE;
const REMOTE_TIMEOUT: u32 = 20_000;
const PACKAGE_UNMODIFIED_STATE: i64 = u32::MAX as i64;

static SERIALIZERS: PerBuild<SerializerTrace> = PerBuild::new();
static TASK_QUEUES: PerBuild<TaskQueue> = PerBuild::new();
static LAYOUTS: PerBuild<PackageLayout> = PerBuild::new();
static LOADERS: PerBuild<loader::LoaderTrace> = PerBuild::new();
static HISTORIES: PerBuild<history::HistoryTrace> = PerBuild::new();
static DATA_MODELS: OnceLock<Mutex<HashMap<u32, CachedDataModel>>> = OnceLock::new();
type HelperExports = std::sync::Arc<HashMap<String, usize>>;
static HELPER_EXPORT_RVAS: OnceLock<Mutex<HashMap<u64, HelperExports>>> = OnceLock::new();
#[derive(Clone)]
struct CachedDataModel {
    title: String,
    model: ActiveDataModel,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct PackageLayout {
    data: PeSection,
    text: PeSection,
    tasks: TaskQueue,
    data_model_vtable: Option<usize>,
    image_stamp: [u32; 3],
    function_ranges: std::sync::Arc<[(usize, usize)]>,
}

#[derive(Clone, Copy, PartialEq)]
struct SharedEntry {
    instance: usize,
    owner: usize,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct InstanceLayout {
    data_model_instance: usize,
    self_pointer: usize,
    class_descriptor: usize,
    children: usize,
    name: usize,
}

#[derive(Clone)]
struct ActiveDataModel {
    outer: usize,
    owner: usize,
    roots: Vec<SharedEntry>,
    /// The class each root had when the list of them last changed, by address.
    classes: Arc<HashMap<usize, String>>,
    layout: InstanceLayout,
}

/// What a search has seen: pages by their address, nothing where one cannot be,
/// and the window with a title.
#[derive(Default)]
struct Seen {
    pages: HashMap<usize, Option<Vec<u8>>>,
    window: Option<(String, (usize, String))>,
}
const PAGE: usize = 4096;

/// The library a process loaded last: where its loader keeps it, where it is
/// and how large.
type Newest = (usize, [u8; 24]);

/// The libraries of a process, which started then and had this newest one.
type Loaded = ((Option<String>, Newest), Arc<[ModuleEntry]>);

struct ProcessMemory {
    handle: HANDLE,
    pid: u32,
    start_identity: Option<String>,
    verified: Cell<bool>,
    task_abi: Cell<Option<u32>>,
    seen: RefCell<Option<Seen>>,
    files: RefCell<HashMap<PathBuf, Rc<ImageView>>>,
    /// Set when this is a build that only exists as files.
    file: Option<file::FileMemory>,
}

const NATIVE_WRITES_DISABLED: &str =
    "Native operation has no successful read-only compatibility probe";

impl ProcessMemory {
    fn open(pid: u32) -> Result<Self> {
        Self::open_with_access(pid, 0)
    }

    fn open_for(operation: NativeOperation, pid: u32) -> Result<Self> {
        let memory = Self::open_with_access(pid, 0)?;
        memory.authorize(operation, "")?;
        Ok(memory)
    }

    fn open_read_only(pid: u32) -> Result<Self> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
        anyhow::ensure!(
            !handle.is_null(),
            "Could not open Studio process {pid} for read-only probes: {}",
            std::io::Error::last_os_error()
        );
        Ok(Self {
            handle,
            pid,
            start_identity: crate::app::update::process_start_identity(pid),
            verified: Cell::new(false),
            task_abi: Cell::new(None),
            seen: RefCell::default(),
            files: RefCell::default(),
            file: None,
        })
    }

    fn of_file(file: file::FileMemory) -> Self {
        Self {
            handle: null_mut(),
            pid: 0,
            start_identity: None,
            verified: Cell::new(false),
            task_abi: Cell::new(None),
            seen: RefCell::default(),
            files: RefCell::default(),
            file: Some(file),
        }
    }

    /// The file of Studio's program or of a library, opened once for all that
    /// is compared with it: in Wine every opened file costs a dozen requests.
    fn image(&self, path: &Path) -> Result<Rc<ImageView>> {
        if let Some(view) = self.files.borrow().get(path) {
            return Ok(Rc::clone(view));
        }
        let view = Rc::new(ImageView::open(path)?);
        let mut files = self.files.borrow_mut();
        files.insert(path.to_owned(), Rc::clone(&view));
        Ok(view)
    }

    fn authorize(&self, operation: NativeOperation, title: &str) -> Result<()> {
        self.verified.set(false);
        self.task_abi.set(None);
        if let Some(target) = std::env::var_os("RENIUM_NATIVE_TARGET_PID") {
            let target = target
                .to_str()
                .context("Invalid native canary PID")?
                .parse::<u32>()?;
            anyhow::ensure!(
                target == self.pid,
                "Studio is outside the native canary target"
            );
        }
        let result = probes::check(self, title, operation).and_then(|report| {
            let abi = task_abi::from_report(operation, &report).map_err(|error| {
                anyhow::Error::new(super::NativeOperationUnavailable(format!("{error:#}")))
            })?;
            self.task_abi.set(abi);
            Ok(report)
        });
        super::probes::record(self.pid, operation, &result);
        result.with_context(|| format!("Native {operation:?} unavailable"))?;
        self.verified.set(true);
        Ok(())
    }

    fn open_with_access(pid: u32, additional: u32) -> Result<Self> {
        let access = PROCESS_CREATE_THREAD
            | additional
            | PROCESS_QUERY_INFORMATION
            | PROCESS_SYNCHRONIZE
            | PROCESS_VM_OPERATION
            | PROCESS_VM_READ
            | PROCESS_VM_WRITE;
        let handle = unsafe { OpenProcess(access, 0, pid) };
        if handle.is_null() {
            bail!(
                "Could not open Studio process {pid}: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(Self {
            handle,
            pid,
            start_identity: crate::app::update::process_start_identity(pid),
            verified: Cell::new(false),
            task_abi: Cell::new(None),
            seen: RefCell::default(),
            files: RefCell::default(),
            file: None,
        })
    }

    /// What Studio has loaded, read again only after a library was loaded. All
    /// that a new connection starts asks for it at the same moment.
    fn modules(&self) -> Result<Arc<[ModuleEntry]>> {
        static LOADED: Mutex<BTreeMap<u32, Arc<Mutex<Option<Loaded>>>>> =
            Mutex::new(BTreeMap::new());
        let is_alive = crate::daemon::is_process_alive;
        let mut all = LOADED.lock_recover();
        if !all.contains_key(&self.pid) {
            all.retain(|pid, _| is_alive(*pid));
        }
        let known = Arc::clone(all.entry(self.pid).or_default());
        drop(all);
        let mut known = known.lock_recover();
        // A process has no list yet while it starts, and changes it while it
        // loads a library.
        let mut again = 0..40;
        loop {
            let listed = self.listed(&mut known);
            if listed.is_ok() || again.next().is_none() || !is_alive(self.pid) {
                return listed.with_context(|| format!("Could not inspect process {}", self.pid));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn listed(&self, known: &mut Option<Loaded>) -> Result<Arc<[ModuleEntry]>> {
        let newest = (self.start_identity.clone(), self.newest_module()?);
        if let Some((of, loaded)) = known
            && *of == newest
        {
            return Ok(Arc::clone(loaded));
        }
        // What a search has seen can be from before the library was loaded.
        let seen = self.seen.replace(Some(Seen::default()));
        let loaded = self.list_modules();
        self.seen.replace(seen);
        let loaded: Arc<[ModuleEntry]> = loaded?.into();
        *known = Some((newest, Arc::clone(&loaded)));
        Ok(loaded)
    }

    /// What the loader of the process knows of its libraries.
    fn loader(&self) -> Result<usize> {
        const LOADER: usize = 0x18;
        let mut process = [0usize; 6];
        let status = unsafe {
            NtQueryInformationProcess(
                self.handle,
                ProcessBasicInformation,
                process.as_mut_ptr().cast(),
                size_of_val(&process) as u32,
                null_mut(),
            )
        };
        anyhow::ensure!(status >= 0, "The process tells nothing of itself");
        let loader = self.pointer_now(process[1] + LOADER)?;
        anyhow::ensure!(loader != 0, "The process has loaded nothing yet");
        Ok(loader)
    }

    fn pointer_now(&self, address: usize) -> Result<usize> {
        let mut value = [0; 8];
        self.read_now(address, &mut value)?;
        Ok(usize::from_le_bytes(value))
    }

    fn newest_module(&self) -> Result<Newest> {
        const LAST: usize = 0x28;
        const BASE: usize = 0x20;
        let last = self.pointer_now(self.loader()? + LAST)?;
        let mut module = [0; 24];
        self.read_now(last + BASE, &mut module)?;
        Ok((last, module))
    }

    /// The loader's own list, in the order of loading. Windows has functions for
    /// it too, but for each library Wine then maps the whole list once more.
    fn list_modules(&self) -> Result<Vec<ModuleEntry>> {
        const LIST: usize = 0x10;
        const ENTRY: usize = 0x68;
        const MOST: usize = 4096;
        let list = self.loader()? + LIST;
        let mut modules = Vec::new();
        let mut at = self.read_u64(list)? as usize;
        while at != list {
            anyhow::ensure!(modules.len() < MOST, "The list of libraries has no end");
            let entry = self.read_vec(at, ENTRY)?;
            let text = |offset| -> Result<String> {
                let bytes = u16::from_le_bytes([entry[offset], entry[offset + 1]]);
                let text = self.read_vec(read_u64(&entry, offset + 8)? as usize, bytes.into())?;
                let (units, _) = text.as_chunks();
                Ok(String::from_utf16_lossy(
                    &units
                        .iter()
                        .copied()
                        .map(u16::from_le_bytes)
                        .collect::<Vec<_>>(),
                ))
            };
            modules.push(ModuleEntry {
                base: read_u64(&entry, 0x30)? as usize,
                size: read_u32(&entry, 0x40)? as usize,
                name: text(0x58)?,
                path: PathBuf::from(text(0x48)?),
            });
            at = read_u64(&entry, 0)? as usize;
        }
        anyhow::ensure!(!modules.is_empty(), "The process has loaded nothing yet");
        Ok(modules)
    }

    /// Until its end a search through Studio's objects reads each page once.
    /// Their fields and names lie beside each other, and every single read
    /// takes a fifth of a millisecond in Wine.
    fn search(&self) -> impl Drop {
        let first = self.seen.borrow().is_none();
        if first {
            self.seen.replace(Some(Seen::default()));
        }
        crate::system::files::OnDrop::new(move || {
            if first {
                self.seen.take();
            }
        })
    }

    /// Has a search read again what it read before, which Studio may have been
    /// changing just then.
    fn look_again(&self) {
        if let Some(seen) = self.seen.borrow_mut().as_mut() {
            *seen = Seen::default();
        }
    }

    /// The document window with this title, and its exact title.
    fn window(&self, title: &str) -> Result<(usize, String)> {
        let known = (self.seen.borrow().as_ref()).and_then(|seen| seen.window.clone());
        if let Some((_, window)) = known.filter(|(of, _)| of == title) {
            return Ok(window);
        }
        let window = capture_window(self.pid, title)?;
        if let Some(seen) = self.seen.borrow_mut().as_mut() {
            seen.window = Some((title.to_owned(), window.clone()));
        }
        Ok(window)
    }

    fn read(&self, address: usize, output: &mut [u8]) -> Result<()> {
        if let Some(file) = &self.file {
            return file.read(address, output);
        }
        let start = address % PAGE;
        if let Some(seen) = self.seen.borrow_mut().as_mut()
            && let Some(end) = Some(start + output.len()).filter(|end| *end <= PAGE)
        {
            let page = seen.pages.entry(address - start).or_insert_with(|| {
                let mut page = vec![0; PAGE];
                (self.read_now(address - start, &mut page).ok()).map(|()| page)
            });
            let page = page.as_ref().context("Studio has no memory there")?;
            output.copy_from_slice(&page[start..end]);
            return Ok(());
        }
        self.read_now(address, output)
    }

    fn read_now(&self, address: usize, output: &mut [u8]) -> Result<()> {
        let mut read = 0;
        let ok = unsafe {
            ReadProcessMemory(
                self.handle,
                address as *const c_void,
                output.as_mut_ptr().cast(),
                output.len(),
                &mut read,
            )
        };
        if ok == 0 || read != output.len() {
            bail!(
                "Could not read Studio memory at 0x{address:X}: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(())
    }

    fn read_vec(&self, address: usize, size: usize) -> Result<Vec<u8>> {
        let mut output = vec![0; size];
        self.read(address, &mut output)?;
        Ok(output)
    }

    fn read_u32(&self, address: usize) -> Result<u32> {
        let mut bytes = [0; 4];
        self.read(address, &mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn read_u64(&self, address: usize) -> Result<u64> {
        let mut bytes = [0; 8];
        self.read(address, &mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn ensure_writes_verified(&self) -> Result<()> {
        anyhow::ensure!(self.verified.get(), NATIVE_WRITES_DISABLED);
        Ok(())
    }

    fn write(&self, address: usize, bytes: &[u8]) -> Result<()> {
        self.ensure_writes_verified()?;
        let mut written = 0;
        let ok = unsafe {
            WriteProcessMemory(
                self.handle,
                address as *mut c_void,
                bytes.as_ptr().cast(),
                bytes.len(),
                &mut written,
            )
        };
        if ok == 0 || written != bytes.len() {
            bail!(
                "Could not write Studio memory at 0x{address:X}: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(())
    }

    fn allocate(&self, size: usize) -> Result<RemoteAllocation<'_>> {
        self.ensure_writes_verified()?;
        let address = unsafe {
            VirtualAllocEx(
                self.handle,
                null(),
                size,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        if address.is_null() {
            bail!(
                "Could not allocate Studio memory: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(RemoteAllocation {
            memory: self,
            address: address as usize,
        })
    }

    fn start_thread(&self, address: usize, input: usize) -> Result<HANDLE> {
        self.ensure_writes_verified()?;
        let start = Some(unsafe {
            transmute::<usize, unsafe extern "system" fn(*mut c_void) -> u32>(address)
        });
        let thread = unsafe {
            CreateRemoteThread(
                self.handle,
                null(),
                0,
                start,
                input as *const c_void,
                0,
                null_mut(),
            )
        };
        anyhow::ensure!(
            !thread.is_null(),
            "Could not start the Studio helper: {}",
            std::io::Error::last_os_error()
        );
        Ok(thread)
    }
}

impl RemoteAllocation<'_> {
    fn run(&mut self, address: usize, timeout: u32) -> Result<u32> {
        self.run_with_input_ownership(address, timeout, false)
    }

    // Only helper exports with an input-freeing finally accept ownership. Failure to create the thread
    // leaves this allocation host-owned; once started, its __finally frees it.
    fn run_owned(mut self, address: usize, timeout: u32) -> Result<u32> {
        self.run_with_input_ownership(address, timeout, true)
    }

    fn run_with_input_ownership(
        &mut self,
        address: usize,
        timeout: u32,
        helper_owned: bool,
    ) -> Result<u32> {
        let thread = self.memory.start_thread(address, self.address)?;
        if helper_owned {
            self.address = 0;
        }
        let waited = unsafe { WaitForSingleObject(thread, timeout) };
        if waited != WAIT_OBJECT_0 {
            let error = std::io::Error::last_os_error();
            unsafe {
                CloseHandle(thread);
            }
            // Legacy callers retain their original timeout behavior. Capture
            // has already transferred ownership and needs no host reclaimer.
            self.address = 0;
            if waited == WAIT_TIMEOUT {
                bail!("Studio helper exceeded its {timeout}ms deadline");
            }
            bail!("Could not wait for the Studio helper: {error}");
        }
        let mut exit_code = 0;
        let ok = unsafe { GetExitCodeThread(thread, &mut exit_code) };
        unsafe {
            CloseHandle(thread);
        }
        if ok == 0 {
            bail!(
                "Could not read the Studio helper result: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(exit_code)
    }
}

impl Drop for ProcessMemory {
    fn drop(&mut self) {
        if self.handle.is_null() {
            return;
        }
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

struct RemoteAllocation<'a> {
    memory: &'a ProcessMemory,
    address: usize,
}

impl Drop for RemoteAllocation<'_> {
    fn drop(&mut self) {
        if self.address == 0 {
            return;
        }
        unsafe {
            VirtualFreeEx(
                self.memory.handle,
                self.address as *mut c_void,
                0,
                MEM_RELEASE,
            );
        }
    }
}
#[derive(Clone)]
struct ModuleEntry {
    base: usize,
    size: usize,
    name: String,
    path: PathBuf,
}

fn serializer_trace(path: &Path) -> Result<SerializerTrace> {
    SERIALIZERS.get(path, engine::serializer)
}

/// The search comes first; a signed patch only helps where it finds nothing.
fn task_queue(path: &Path) -> Result<TaskQueue> {
    use crate::studio::native::patches;
    let patched = || {
        let locators = patches::installed_patch_for_executable(path)?
            .windows_x64?
            .locators;
        let submit = patches::parse_hex_rva(locators.submit_task_rva.as_deref()?)?;
        read_image(path, |image| engine::task_queue(image, submit)).ok()
    };
    TASK_QUEUES
        .get(path, |image| {
            engine::task_queue(image, engine::submit_task(image)?)
        })
        .or_else(|error| {
            patched()
                .or_else(|| {
                    patches::maybe_auto_fetch_for_executable(path)
                        .then(patched)
                        .flatten()
                })
                .ok_or(error)
        })
}

fn package_layout(path: &Path) -> Result<PackageLayout> {
    let tasks = task_queue(path)?;
    LAYOUTS.get(path, |image| {
        let table = image.section(b".pdata")?;
        Ok(PackageLayout {
            data: image.section(b".data")?,
            text: image.section(b".text")?,
            tasks,
            data_model_vtable: image.vtable(".?AVDataModel@RBX@@").ok(),
            image_stamp: image.image_stamp,
            function_ranges: slice(image.bytes, table.raw_offset, table.raw_size)?
                .chunks_exact(12)
                .map(|entry| Ok((read_u32(entry, 0)? as usize, read_u32(entry, 4)? as usize)))
                .collect::<Result<Vec<_>>>()?
                .into(),
        })
    })
}

fn modules(pid: u32) -> Result<Arc<[ModuleEntry]>> {
    ProcessMemory::open_read_only(pid)?.modules()
}

fn history_trace(path: &Path) -> Result<history::HistoryTrace> {
    HISTORIES.get(path, history::history)
}

/// Refuses functions the running module does not hold as its file does.
fn verify_functions(
    memory: &ProcessMemory,
    module: &ModuleEntry,
    functions: &[usize],
) -> Result<()> {
    static KNOWN: PerBuild<Functions, Vec<usize>> = PerBuild::new();
    KNOWN
        .keyed(&module.path, functions.to_vec(), |image| {
            Functions::of(image, functions)
        })?
        .verify(memory, module)
}

/// The functions that load a place.
fn verified_loader(memory: &ProcessMemory, studio: &ModuleEntry) -> Result<loader::LoaderTrace> {
    let loader = LOADERS.get(&studio.path, loader::loader)?;
    verify_functions(
        memory,
        studio,
        &[
            loader.loader,
            loader.reader,
            loader.factory.lookup,
            loader.factory.intern_name,
            loader.factory.instance_reader,
        ],
    )?;
    Ok(loader)
}

/// What a DataModel hands its tasks to.
const TASK_CONTEXT: &str = ".?AVEngineContext@RBX@@";

fn find_module<'a>(loaded: &'a [ModuleEntry], name: &str) -> Option<&'a ModuleEntry> {
    loaded
        .iter()
        .find(|module| module.name.eq_ignore_ascii_case(name))
}

fn studio_module(loaded: &[ModuleEntry]) -> Result<&ModuleEntry> {
    (loaded.iter())
        .find(|module| is_studio_program(&module.name))
        .context("Roblox Studio module was not found")
}

/// Where a library that is loaded has these exports, whose code must be as in
/// its file.
fn library_exports(
    memory: &ProcessMemory,
    loaded: &[ModuleEntry],
    library: &str,
    names: &[&str],
) -> Result<Option<Vec<(String, usize)>>> {
    const PREFIX: usize = 32;
    type Export = (String, usize, Option<Vec<u8>>);
    static KNOWN: PerBuild<([u32; 3], Vec<Export>), Vec<String>> = PerBuild::new();
    let Some(module) = find_module(loaded, library) else {
        return Ok(None);
    };
    let wanted = names.iter().map(|name| (*name).to_owned()).collect();
    let (stamp, exports) = KNOWN.keyed(&module.path, wanted, |image| {
        let exports = names.iter().map(|name| {
            let rva = image.export(name)?;
            let code = (image.is_executable(rva))
                .then(|| slice(image.bytes, image.rva_to_offset(rva)?, PREFIX))
                .transpose()?;
            Ok(((*name).to_owned(), rva, code.map(<[u8]>::to_vec)))
        });
        Ok((image.image_stamp, exports.collect::<Result<_>>()?))
    })?;
    verify_loaded_image(memory, module, stamp)?;
    (exports.into_iter())
        .map(|(name, rva, code)| {
            if let Some(code) = code {
                anyhow::ensure!(
                    memory.read_vec(module.base + rva, PREFIX)? == code,
                    "The export {name} of {library} was changed"
                );
            }
            Ok((name, rva))
        })
        .collect::<Result<_>>()
        .map(Some)
}

fn verify_loaded_image(
    memory: &ProcessMemory,
    module: &ModuleEntry,
    expected: [u32; 3],
) -> Result<()> {
    let pe_offset = memory.read_u32(module.base + 0x3c)? as usize;
    if pe_offset
        .checked_add(92)
        .is_none_or(|end| end > module.size)
    {
        bail!("Loaded Studio executable has an invalid PE header");
    }
    let header = memory.read_vec(module.base + pe_offset, 92)?;
    let actual = [
        read_u32(&header, 8)?,
        read_u32(&header, 80)?,
        read_u32(&header, 88)?,
    ];
    if read_u32(&header, 0)? != 0x4550 || actual != expected {
        bail!(
            "Running Studio does not match its traced executable; restart Studio before using native operations"
        );
    }
    Ok(())
}

fn read_msvc_string(memory: &ProcessMemory, address: usize) -> Option<String> {
    let bytes = memory.read_vec(address, 32).ok()?;
    let size = u64::from_le_bytes(bytes[16..24].try_into().ok()?) as usize;
    let capacity = u64::from_le_bytes(bytes[24..32].try_into().ok()?) as usize;
    if size > capacity || size > 1024 * 1024 {
        return None;
    }
    let data = if capacity < 16 {
        bytes[..size].to_vec()
    } else {
        let pointer = u64::from_le_bytes(bytes[..8].try_into().ok()?) as usize;
        memory.read_vec(pointer, size).ok()?
    };
    if data
        .iter()
        .any(|byte| *byte == 0 || *byte < 9 || (*byte > 13 && *byte < 32))
    {
        return None;
    }
    String::from_utf8(data).ok()
}

fn read_c_string(memory: &ProcessMemory, address: usize, limit: usize) -> Option<String> {
    let bytes = memory.read_vec(address, limit).ok()?;
    let end = bytes.iter().position(|byte| *byte == 0)?;
    String::from_utf8(bytes[..end].to_vec()).ok()
}

fn read_rtti_type(
    memory: &ProcessMemory,
    object: usize,
    module_base: usize,
    module_size: usize,
) -> Option<String> {
    let module_end = module_base.checked_add(module_size)?;
    let vtable = memory.read_u64(object).ok()? as usize;
    if vtable < module_base + 8 || vtable >= module_end {
        return None;
    }
    let locator = memory.read_u64(vtable - 8).ok()? as usize;
    if locator < module_base || locator >= module_end {
        return None;
    }
    let signature = memory.read_u32(locator).ok()?;
    let type_rva = memory.read_u32(locator + 12).ok()? as usize;
    if signature != 1 || type_rva >= module_size {
        return None;
    }
    let name = read_c_string(memory, module_base + type_rva + 16, 4096)?;
    name.starts_with(".?A").then_some(name)
}

fn read_instance_class_at(
    memory: &ProcessMemory,
    instance: usize,
    offset: usize,
) -> Option<String> {
    let descriptor = memory.read_u64(instance.checked_add(offset)?).ok()? as usize;
    if !likely_pointer(descriptor) {
        return None;
    }
    let name = memory.read_u64(descriptor.checked_add(8)?).ok()? as usize;
    if !likely_pointer(name) {
        return None;
    }
    read_msvc_string(memory, name)
}

fn read_instance_class(
    memory: &ProcessMemory,
    instance: usize,
    layout: InstanceLayout,
) -> Option<String> {
    read_instance_class_at(memory, instance, layout.class_descriptor)
}

fn read_instance_name_at(memory: &ProcessMemory, instance: usize, offset: usize) -> Option<String> {
    let name = memory.read_u64(instance.checked_add(offset)?).ok()? as usize;
    if !likely_pointer(name) {
        return None;
    }
    let text = read_msvc_string(memory, name);
    if text.as_deref().is_some_and(|text| !text.is_empty()) {
        return text;
    }
    read_msvc_string(memory, name.checked_add(8)?).or(text)
}

fn read_instance_name(
    memory: &ProcessMemory,
    instance: usize,
    layout: InstanceLayout,
) -> Option<String> {
    read_instance_name_at(memory, instance, layout.name)
        .or_else(|| read_instance_class(memory, instance, layout))
}

fn likely_pointer(value: usize) -> bool {
    (0x10000..0x0000_8000_0000_0000).contains(&value)
}

fn read_children_at(
    memory: &ProcessMemory,
    instance: usize,
    offset: usize,
) -> Option<Vec<SharedEntry>> {
    let vector = memory.read_u64(instance.checked_add(offset)?).ok()? as usize;
    if vector == 0 {
        return Some(Vec::new());
    }
    if !likely_pointer(vector) {
        return None;
    }
    let header = memory.read_vec(vector, 24).ok()?;
    let begin = u64::from_le_bytes(header[0..8].try_into().ok()?) as usize;
    let end = u64::from_le_bytes(header[8..16].try_into().ok()?) as usize;
    let capacity = u64::from_le_bytes(header[16..24].try_into().ok()?) as usize;
    if end < begin
        || capacity < end
        || !(end - begin).is_multiple_of(16)
        || end - begin > 16 * 1024 * 1024
    {
        return None;
    }
    let count = (end - begin) / 16;
    if count == 0 {
        return Some(Vec::new());
    }
    let bytes = memory.read_vec(begin, count.checked_mul(16)?).ok()?;
    let mut children = Vec::with_capacity(count);
    for index in 0..count {
        let offset = index * 16;
        let instance = u64::from_le_bytes(bytes[offset..offset + 8].try_into().ok()?) as usize;
        let owner = u64::from_le_bytes(bytes[offset + 8..offset + 16].try_into().ok()?) as usize;
        if likely_pointer(instance) && likely_pointer(owner) {
            children.push(SharedEntry { instance, owner });
        }
    }
    Some(children)
}

fn read_children(
    memory: &ProcessMemory,
    instance: usize,
    layout: InstanceLayout,
) -> Option<Vec<SharedEntry>> {
    read_children_at(memory, instance, layout.children)
}

fn valid_owner(
    memory: &ProcessMemory,
    owner: usize,
    module_base: usize,
    module_size: usize,
) -> bool {
    if !likely_pointer(owner) {
        return false;
    }
    let Ok(vtable) = memory.read_u64(owner).map(|value| value as usize) else {
        return false;
    };
    let Some(uses_address) = owner.checked_add(8) else {
        return false;
    };
    let Ok(uses) = memory.read_u32(uses_address) else {
        return false;
    };
    let Some(weaks_address) = owner.checked_add(12) else {
        return false;
    };
    let Ok(weaks) = memory.read_u32(weaks_address) else {
        return false;
    };
    vtable >= module_base
        && vtable < module_base.saturating_add(module_size)
        && uses > 0
        && uses < 1_000_000
        && weaks > 0
        && weaks < 1_000_000
}

fn expected_data_model_names(title: &str) -> Vec<String> {
    let title = title
        .strip_suffix(" - Roblox Studio")
        .unwrap_or(title)
        .trim();
    let mut values = vec![title.to_string()];
    if let Some(name) = Path::new(title)
        .file_name()
        .and_then(|value| value.to_str())
        && !values.iter().any(|value| value == name)
    {
        values.push(name.to_string());
    }
    values
}

fn root_classes(
    memory: &ProcessMemory,
    roots: &[SharedEntry],
    layout: InstanceLayout,
) -> HashMap<usize, String> {
    (roots.iter())
        .filter_map(|root| {
            let class = read_instance_class(memory, root.instance, layout)?;
            Some((root.instance, class))
        })
        .collect()
}

/// Whether these are the services of a place. Studio's own DataModel, in which
/// its dialogs run, has most of them, but no ServerStorage.
fn has_required_data_model_roots(classes: &HashMap<usize, String>) -> bool {
    [
        "Workspace",
        "Players",
        "MaterialService",
        "Lighting",
        "ServerScriptService",
        "ServerStorage",
    ]
    .iter()
    .all(|required| classes.values().any(|class| class == required))
}

/// How much tells that this is a client of a running test, which has the name
/// of the edited place too. A shared session also has a client in its edited
/// place, but its players have no scripts there.
fn signs_of_a_test(memory: &ProcessMemory, model: &ActiveDataModel) -> usize {
    let below = |parent: SharedEntry| {
        read_children(memory, parent.instance, model.layout).unwrap_or_default()
    };
    let plays = (service_roots(memory, model, "Players").into_iter())
        .flat_map(below)
        .flat_map(below)
        .filter_map(|child| read_instance_class(memory, child.instance, model.layout))
        .any(|class| class == "PlayerScripts");
    let connected = model.classes.values().any(|class| class == "NetworkClient");
    usize::from(connected) + usize::from(plays)
}

fn discover_instance_layout(
    memory: &ProcessMemory,
    module: &ModuleEntry,
    outer: usize,
) -> Vec<(InstanceLayout, String, Vec<SharedEntry>)> {
    let required_classes = ["Workspace", "Players", "MaterialService"];
    let mut layouts = HashSet::new();
    let mut candidates = Vec::new();
    for data_model_instance in (0..=0x800).step_by(8) {
        let Some(instance) = outer.checked_add(data_model_instance) else {
            continue;
        };
        for self_pointer in (0..=0x80).step_by(8).filter(|offset| {
            instance
                .checked_add(*offset)
                .and_then(|address| memory.read_u64(address).ok())
                .map(|value| value as usize)
                == Some(instance)
        }) {
            for class_descriptor in (0..=0x100).step_by(8).filter(|offset| {
                read_instance_class_at(memory, instance, *offset).as_deref() == Some("DataModel")
            }) {
                for children in (0..=0x180).step_by(8) {
                    let Some(roots) = read_children_at(memory, instance, children) else {
                        continue;
                    };
                    if roots.is_empty()
                        || roots.len() > MAX_ROOTS
                        || roots
                            .iter()
                            .any(|root| !valid_owner(memory, root.owner, module.base, module.size))
                    {
                        continue;
                    }
                    let root_classes = roots
                        .iter()
                        .filter_map(|root| {
                            read_instance_class_at(memory, root.instance, class_descriptor)
                                .map(|class| (root.instance, class))
                        })
                        .collect::<Vec<_>>();
                    if !required_classes
                        .iter()
                        .all(|required| root_classes.iter().any(|(_, class)| class == required))
                    {
                        continue;
                    }
                    let direct_name = (0..=0x180).step_by(8).find_map(|name| {
                        let data_model_name = read_instance_name_at(memory, instance, name)?;
                        (!data_model_name.is_empty()
                            && required_classes.iter().all(|required| {
                                root_classes.iter().any(|(root, class)| {
                                    class == required
                                        && read_instance_name_at(memory, *root, name).as_deref()
                                            == Some(*required)
                                })
                            }))
                        .then_some((name, data_model_name))
                    });
                    let (name, data_model_name) =
                        direct_name.unwrap_or_else(|| (0, "DataModel".to_string()));
                    let layout = InstanceLayout {
                        data_model_instance,
                        self_pointer,
                        class_descriptor,
                        children,
                        name,
                    };
                    if layouts.insert(layout) {
                        candidates.push((layout, data_model_name, roots.clone()));
                    }
                }
            }
        }
    }
    candidates
}

/// What Studio's data section points to outside of Studio's program.
struct DataPointers {
    to: Vec<usize>,
    /// The place of each in the section.
    at: Vec<usize>,
    /// The places at which searches before this one found what they looked for.
    /// They are the same in every run of a program, and a look at everything
    /// else reads Studio some thousand times.
    known: BTreeSet<usize>,
    kept: Option<Kept>,
}

impl DataPointers {
    fn read(memory: &ProcessMemory, module: &ModuleEntry, data: PeSection) -> Result<Self> {
        let bytes = memory
            .read_vec(module.base + data.virtual_address, data.virtual_size)
            .context("Could not read Studio's data section")?;
        let (words, _) = bytes.as_chunks();
        let image = module.base..module.base + module.size;
        let (at, to) = (words.iter().enumerate())
            .map(|(at, word)| (at, u64::from_le_bytes(*word) as usize))
            .filter(|(_, word)| likely_pointer(*word) && !image.contains(word))
            .unzip();
        let kept = Kept::new(&module.path, &"open places");
        let known = kept.as_ref().and_then(Kept::read).unwrap_or_default();
        Ok(Self {
            to,
            at,
            known,
            kept,
        })
    }

    fn known(&self) -> impl Iterator<Item = usize> {
        (0..self.at.len()).filter(|index| self.known.contains(&self.at[*index]))
    }

    fn found(&self, outer: usize) {
        let to = self.to.iter().zip(&self.at);
        let at = to.filter(|(to, _)| **to == outer).map(|(_, at)| *at);
        let at = at.collect::<BTreeSet<_>>();
        if let Some(kept) = &self.kept
            && at.is_disjoint(&self.known)
        {
            let _ = kept.write(&(&at | &self.known));
        }
    }
}

fn is_data_model_pointer(
    memory: &ProcessMemory,
    module: &ModuleEntry,
    expected_vtable: Option<usize>,
    outer: usize,
) -> bool {
    if let Some(expected) = expected_vtable
        && memory.read_u64(outer).ok().map(|value| value as usize) != Some(expected)
    {
        return false;
    }
    read_rtti_type(memory, outer, module.base, module.size).as_deref()
        == Some(".?AVDataModel@RBX@@")
}

/// The owner that a DataModel names itself. Studio's data section names it only
/// for some of the open ones.
fn data_model_owner(
    memory: &ProcessMemory,
    module: &ModuleEntry,
    outer: usize,
    layout: InstanceLayout,
) -> Option<usize> {
    let instance = outer.checked_add(layout.data_model_instance)?;
    let owner = memory.read_u64(instance + layout.self_pointer + 8).ok()? as usize;
    valid_owner(memory, owner, module.base, module.size).then_some(owner)
}

fn find_active_data_model(
    memory: &ProcessMemory,
    module: &ModuleEntry,
    layout: &PackageLayout,
    title: &str,
    required_path: Option<&[String]>,
) -> Result<ActiveDataModel> {
    let _profile = crate::app::profile::span("native search for the open place");
    let pointers = DataPointers::read(memory, module, layout.data)?;
    let mut mentions: HashMap<usize, Vec<usize>> = HashMap::new();
    for (at, outer) in pointers.to.iter().enumerate() {
        mentions.entry(*outer).or_default().push(at);
    }
    let expected_vtable = layout.data_model_vtable.map(|rva| module.base + rva);
    let expected_names = expected_data_model_names(title);
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    // While a test runs, Studio points mostly to its client and only once to the
    // edited place.
    let mentioned = |once| {
        let mentioned = (mentions.iter()).filter(move |(_, at)| (at.len() < 2) == once);
        mentioned.map(|(outer, _)| *outer).collect::<Vec<_>>()
    };
    let known = || pointers.known().map(|at| pointers.to[at]).collect();
    let looks: [&dyn Fn() -> Vec<usize>; 3] = [&known, &|| mentioned(false), &|| mentioned(true)];
    for look in looks {
        let mut next = look();
        while let Some(outer) = next.pop() {
            if !seen.insert(outer) || !is_data_model_pointer(memory, module, expected_vtable, outer)
            {
                continue;
            }
            // Studio keeps its open places in a row.
            let beside = (mentions[&outer].iter()).flat_map(|at| [at + 1, at.wrapping_sub(1)]);
            next.extend(beside.filter_map(|at| pointers.to.get(at)));
            for (layout, name, roots) in discover_instance_layout(memory, module, outer) {
                let Some(owner) = data_model_owner(memory, module, outer, layout) else {
                    continue;
                };
                let classes = root_classes(memory, &roots, layout);
                if !has_required_data_model_roots(&classes) {
                    continue;
                }
                let model = ActiveDataModel {
                    outer,
                    owner,
                    roots,
                    classes: classes.into(),
                    layout,
                };
                if required_path.is_some_and(|path| {
                    properties::resolve_path(memory, &model, path, &[]).is_err()
                }) {
                    continue;
                }
                let exact_name = expected_names
                    .iter()
                    .any(|expected| expected.eq_ignore_ascii_case(&name));
                let score = (
                    exact_name,
                    !name.eq_ignore_ascii_case("Game"),
                    Reverse(signs_of_a_test(memory, &model)),
                    mentions[&outer].len(),
                );
                candidates.push((score, name, model));
            }
        }
        let best = candidates.iter().map(|(score, ..)| *score).max();
        if required_path.is_none()
            && best.is_some_and(|(_, named, Reverse(signs), _)| named && signs == 0)
        {
            break;
        }
    }
    candidates.sort_by_key(|candidate| Reverse(candidate.0));
    if required_path.is_some() {
        anyhow::ensure!(
            candidates.len() == 1,
            "Terrain relay must identify exactly one Studio DataModel ({} matches)",
            candidates.len()
        );
        return Ok(candidates.remove(0).2);
    }
    let Some((best_score, best_name, _)) = candidates.first() else {
        bail!("Could not locate the active Studio DataModel");
    };
    if candidates
        .get(1)
        .is_some_and(|candidate| candidate.0 == *best_score)
    {
        bail!(
            "Studio DataModel selection is ambiguous between '{}' and '{}'",
            best_name,
            candidates[1].1
        );
    }
    let model = candidates.remove(0).2;
    pointers.found(model.outer);
    Ok(model)
}

fn studio_title_base(title: &str) -> &str {
    title
        .strip_suffix(" - Roblox Studio")
        .unwrap_or(title)
        .trim_end_matches('*')
}

fn refresh_active_data_model(
    memory: &ProcessMemory,
    module: &ModuleEntry,
    title: &str,
    cached: &CachedDataModel,
) -> Option<ActiveDataModel> {
    let model = &cached.model;
    if studio_title_base(&cached.title) != studio_title_base(title)
        || read_rtti_type(memory, model.outer, module.base, module.size).as_deref()
            != Some(".?AVDataModel@RBX@@")
    {
        return None;
    }
    let instance = model.outer.checked_add(model.layout.data_model_instance)?;
    if memory
        .read_u64(instance + model.layout.self_pointer)
        .ok()
        .map(|value| value as usize)
        != Some(instance)
        || read_instance_class(memory, instance, model.layout).as_deref() != Some("DataModel")
        || !valid_owner(memory, model.owner, module.base, module.size)
    {
        return None;
    }
    let roots = read_children(memory, instance, model.layout)?;
    if roots == model.roots {
        return Some(model.clone());
    }
    if roots.is_empty()
        || roots.len() > MAX_ROOTS
        || roots
            .iter()
            .any(|root| !valid_owner(memory, root.owner, module.base, module.size))
    {
        return None;
    }
    let classes = root_classes(memory, &roots, model.layout);
    has_required_data_model_roots(&classes).then(|| ActiveDataModel {
        roots,
        classes: classes.into(),
        ..model.clone()
    })
}

/// Judges every operation from one look at Studio, in the background of its
/// connection.
pub(crate) fn prepare_context(pid: u32, title: &str) -> Result<()> {
    let memory = ProcessMemory::open_read_only(pid)?;
    let _search = memory.search();
    for operation in NativeOperation::ALL {
        if matches!(
            operation,
            NativeOperation::FpsUnlock | NativeOperation::Gamepad | NativeOperation::SeparateSaves
        ) {
            continue;
        }
        super::probes::record(pid, operation, &probes::check(&memory, title, operation));
    }
    Ok(())
}

/// Searches the program file for what the first commands need of it, while its
/// Studio still starts.
pub(crate) fn search_ahead(pid: u32) -> Result<()> {
    let modules = modules(pid)?;
    let path = &studio_module(&modules)?.path;
    package_layout(path)?;
    undo_selection::layout(path)?;
    let _ = panels::layout(path);
    let _ = panels::mesh_wait(path);
    let _ = panels::settings_wait(path);
    observation::prepared(path)?;
    serializer_trace(path)?;
    LOADERS.get(path, loader::loader)?;
    history_trace(path)?;
    Ok(())
}

// Select the ordinary transport before staging mutations when this executable
// has no supported reader contract. Invocation still revalidates live code,
// target identities and DataModel ownership under the transaction's guard.
pub(crate) fn prepare_service_reader(pid: u32) -> Result<()> {
    let title = crate::studio::input::studio_window_title(pid)?;
    super::probes::run(pid, &title, NativeOperation::ServiceReader).map(drop)
}

fn active_data_model(
    pid: u32,
    memory: &ProcessMemory,
    module: &ModuleEntry,
    layout: &PackageLayout,
    title: &str,
) -> Result<ActiveDataModel> {
    active_data_model_for_path(pid, memory, module, layout, title, None)
}

fn active_data_model_for_path(
    pid: u32,
    memory: &ProcessMemory,
    module: &ModuleEntry,
    layout: &PackageLayout,
    title: &str,
    required_path: Option<&[String]>,
) -> Result<ActiveDataModel> {
    if let Some(file) = &memory.file {
        return Ok(file.data_model());
    }
    let _search = memory.search();
    // Bridge selectors use a file name; native property calls may use the full
    // window caption. Cache the uniquely resolved window, not either spelling.
    let (_, title) = memory.window(title)?;
    let cache = DATA_MODELS.get_or_init(|| Mutex::new(HashMap::new()));
    let known = || {
        let mut cached = cache.lock_recover().get(&pid).cloned()?;
        let model = refresh_active_data_model(memory, module, &title, &cached)?;
        if !Arc::ptr_eq(&model.classes, &cached.model.classes) {
            cached.model = model.clone();
            cache.lock_recover().insert(pid, cached);
        }
        Some(model).filter(|model| {
            required_path
                .is_none_or(|path| properties::resolve_path(memory, model, path, &[]).is_ok())
        })
    };
    if let Some(data_model) = known() {
        return Ok(data_model);
    }
    // Whoever asks meanwhile gets what this search finds.
    static SEARCHES: Mutex<BTreeMap<u32, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());
    let search = Arc::clone(SEARCHES.lock_recover().entry(pid).or_default());
    let _searching = search.lock_recover();
    memory.look_again();
    if let Some(data_model) = known() {
        return Ok(data_model);
    }
    let data_model = find_active_data_model(memory, module, layout, &title, required_path)?;
    let mut known = cache.lock_recover();
    known.retain(|pid, _| crate::daemon::is_process_alive(*pid));
    known.insert(
        pid,
        CachedDataModel {
            title,
            model: data_model.clone(),
        },
    );
    Ok(data_model)
}

/// Service paths name a class, even when Studio displays a different Name.
/// Other root paths name ordinary instances, as descendant paths do.
fn matching_roots(
    memory: &ProcessMemory,
    data_model: &ActiveDataModel,
    name: &str,
) -> Result<Vec<SharedEntry>> {
    let service = rbx_reflection_database::get()?
        .classes
        .get(name)
        .is_some_and(|class| class.tags.contains(&rbx_reflection::ClassTag::Service));
    if service {
        return Ok(service_roots(memory, data_model, name));
    }
    let named = |root: &&SharedEntry| {
        read_instance_name(memory, root.instance, data_model.layout).as_deref() == Some(name)
    };
    Ok((data_model.roots.iter()).filter(named).copied().collect())
}

/// The roots of this class. Those known to be of it are read again; every root
/// is, where none of them is.
fn service_roots(
    memory: &ProcessMemory,
    data_model: &ActiveDataModel,
    class: &str,
) -> Vec<SharedEntry> {
    let holds = |root: &&SharedEntry| {
        read_instance_class(memory, root.instance, data_model.layout).as_deref() == Some(class)
    };
    let known = |root: &&SharedEntry| {
        (data_model.classes.get(&root.instance)).is_some_and(|known| known == class)
    };
    let roots = data_model.roots.iter();
    let found: Vec<_> = roots.clone().filter(known).filter(holds).copied().collect();
    if found.is_empty() {
        return roots.filter(holds).copied().collect();
    }
    found
}

fn service_root(
    memory: &ProcessMemory,
    data_model: &ActiveDataModel,
    class: &str,
) -> Result<SharedEntry> {
    let roots = service_roots(memory, data_model, class);
    anyhow::ensure!(
        roots.len() == 1,
        "Studio DataModel has {} {class} roots (expected 1)",
        roots.len()
    );
    Ok(roots[0])
}

fn select_service_root(
    memory: &ProcessMemory,
    data_model: &mut ActiveDataModel,
    service: &str,
) -> Result<()> {
    let selected = matching_roots(memory, data_model, service)?;
    if selected.len() != 1 {
        bail!(
            "Studio DataModel contains {} roots matching {service}",
            selected.len()
        );
    }
    data_model.roots = selected;
    Ok(())
}

/// The helper for this Studio, and the hash of its bytes.
fn helper_for(studio_path: Option<&Path>) -> (std::borrow::Cow<'static, [u8]>, u64) {
    static BUILT_IN: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| fnv1a(HELPER_BYTES));
    let patched = studio_path.and_then(|path| {
        crate::studio::native::patches::helper_bytes_for_executable(
            path,
            crate::studio::native::patches::HelperKind::StudioHelper,
        )
    });
    match patched {
        Some(bytes) => {
            let hash = fnv1a(&bytes);
            (bytes.into(), hash)
        }
        None => (HELPER_BYTES.into(), *BUILT_IN),
    }
}

/// Where a helper lies for Studio to load, named after what it holds.
fn helper_path(name: &str, hash: u64) -> PathBuf {
    crate::app::update::user_data_dir()
        .map(|dir| dir.join("native"))
        .unwrap_or_else(|_| std::env::temp_dir().join("renium-native"))
        .join(format!("{name}-{hash:016x}.dll"))
}

fn install_helper(path: &Path, bytes: &[u8]) -> Result<()> {
    if fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    (path.parent().context("A helper needs a folder"))
        .and_then(|directory| Ok(fs::create_dir_all(directory)?))
        .and_then(|()| atomic_write_file(path, bytes))
        .with_context(|| format!("Could not install Studio helper {}", path.display()))
}

fn helper_file(name: &str, bytes: &[u8]) -> Result<PathBuf> {
    let path = helper_path(name, fnv1a(bytes));
    install_helper(&path, bytes)?;
    Ok(path)
}

fn helper_export_rva(path: &Path, name: &std::ffi::CStr) -> Result<usize> {
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{DONT_RESOLVE_DLL_REFERENCES, LoadLibraryExW};
    let local = unsafe {
        LoadLibraryExW(
            wide(path.as_os_str()).as_ptr(),
            null_mut(),
            DONT_RESOLVE_DLL_REFERENCES,
        )
    };
    anyhow::ensure!(!local.is_null(), "Could not read {}", path.display());
    let entry = unsafe { GetProcAddress(local, name.as_ptr().cast()) }
        .map(|address| address as usize - local as usize);
    unsafe {
        FreeLibrary(local);
    }
    entry.with_context(|| format!("{} has no entry point {name:?}", path.display()))
}

fn normalized_path(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\")
}

fn module_path_matches(module: &ModuleEntry, path: &Path) -> bool {
    normalized_path(&module.path).eq_ignore_ascii_case(&normalized_path(path))
}

#[derive(Debug)]
struct LoadedHelper {
    base: usize,
    exports: HelperExports,
}

impl LoadedHelper {
    fn export(&self, name: &str) -> Result<usize> {
        let rva = self
            .exports
            .get(name)
            .copied()
            .with_context(|| format!("Studio helper is missing {name}"))?;
        self.base
            .checked_add(rva)
            .with_context(|| format!("Studio helper {name} address overflowed"))
    }

    /// Tells the helper once how this Studio passes its tasks on. It keeps that
    /// as long as Studio runs.
    fn bind_continuations(&self, memory: &ProcessMemory, abi: u32, timeout: u32) -> Result<()> {
        type Bound = (Option<String>, usize, u32);
        static BOUND: Mutex<BTreeMap<u32, Bound>> = Mutex::new(BTreeMap::new());
        let bound = (memory.start_identity.clone(), self.base, abi);
        if bound.0.is_some() && BOUND.lock_recover().get(&memory.pid) == Some(&bound) {
            return Ok(());
        }
        let entry = self.export("ReniumTaskContinuations")?;
        let mut input = memory.allocate(4)?;
        memory.write(input.address, &abi.to_le_bytes())?;
        anyhow::ensure!(
            input.run(entry, timeout)? == 0,
            "Native task continuation binding changed"
        );
        BOUND.lock_recover().insert(memory.pid, bound);
        Ok(())
    }
}

fn ensure_helper_loaded(
    memory: &ProcessMemory,
    current_modules: &[ModuleEntry],
) -> Result<LoadedHelper> {
    ensure_helper_loaded_with_timeout(memory, current_modules, REMOTE_TIMEOUT)
}

fn ensure_helper_loaded_with_timeout(
    memory: &ProcessMemory,
    current_modules: &[ModuleEntry],
    timeout: u32,
) -> Result<LoadedHelper> {
    memory.ensure_writes_verified()?;
    let studio_path = studio_module(current_modules)
        .ok()
        .map(|studio| studio.path.as_path());
    let (bytes, hash) = helper_for(studio_path);
    let path = helper_path("renium-studio-helper", hash);
    if loaded_library(current_modules, &path).is_none() {
        install_helper(&path, &bytes)?;
    }
    let base = ensure_library_loaded(memory, current_modules, timeout, &path)?;
    let exports = helper_export_rvas_for(hash, &bytes)?;
    let loaded = LoadedHelper { base, exports };
    let version_addr = loaded.export("ReniumSerializerAbiVersion")?;
    anyhow::ensure!(
        memory.read_u32(version_addr)? == SERIALIZER_VERSION,
        "Incompatible native serializer helper protocol; restart Studio with the matching Renium build"
    );
    if let Some(abi) = memory.task_abi.get() {
        loaded.bind_continuations(memory, abi, timeout)?;
    }
    Ok(loaded)
}

fn loaded_library(modules: &[ModuleEntry], path: &Path) -> Option<usize> {
    (modules.iter())
        .find(|module| module_path_matches(module, path))
        .map(|module| module.base)
}

fn ensure_library_loaded(
    memory: &ProcessMemory,
    current_modules: &[ModuleEntry],
    timeout: u32,
    path: &Path,
) -> Result<usize> {
    // A resident DLL is not permission to invoke it on an unverified build.
    memory.ensure_writes_verified()?;
    if let Some(base) = loaded_library(current_modules, path) {
        return Ok(base);
    }
    let kernel32 = current_modules
        .iter()
        .find(|module| module.name.eq_ignore_ascii_case("kernel32.dll"))
        .context("Studio process is missing kernel32.dll")?;
    let kernel_name = wide("kernel32.dll");
    let local_kernel = unsafe { GetModuleHandleW(kernel_name.as_ptr()) };
    if local_kernel.is_null() {
        bail!(
            "Could not locate local kernel32.dll: {}",
            std::io::Error::last_os_error()
        );
    }
    let local_load_library =
        unsafe { GetProcAddress(local_kernel, c"LoadLibraryW".as_ptr().cast()) }
            .context("Could not locate LoadLibraryW")? as usize;
    let load_library = kernel32
        .base
        .checked_add(
            local_load_library
                .checked_sub(local_kernel as usize)
                .context("LoadLibraryW is outside kernel32.dll")?,
        )
        .context("Remote LoadLibraryW address overflowed")?;
    let path_bytes = wide(path.as_os_str());
    let mut remote_path = memory.allocate(path_bytes.len() * 2)?;
    let bytes = path_bytes
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect::<Vec<_>>();
    memory.write(remote_path.address, &bytes)?;
    remote_path.run(load_library, timeout)?;
    loaded_library(&memory.modules()?, path)
        .with_context(|| format!("Studio did not load {}", path.display()))
}

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value
        .as_ref()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn helper_export_rvas_for(hash: u64, bytes: &[u8]) -> Result<HelperExports> {
    let cache = HELPER_EXPORT_RVAS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(exports) = cache.lock_recover().get(&hash).cloned() {
        return Ok(exports);
    }
    let exports = PeImage::parse(bytes)?
        .exports()?
        .into_iter()
        .map(|(name, rva)| (name.to_owned(), rva))
        .collect::<HashMap<_, _>>();
    let exports = std::sync::Arc::new(exports);
    cache
        .lock_recover()
        .insert(hash, std::sync::Arc::clone(&exports));
    Ok(exports)
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(bytes: &mut [u8], offset: usize, value: usize) {
    bytes[offset..offset + 8].copy_from_slice(&(value as u64).to_le_bytes());
}

#[derive(Clone)]
struct CachedClassMembers {
    header: Vec<u8>,
    members: HashMap<String, Vec<usize>>,
}

type ClassMemberCache = HashMap<(u32, String, usize), CachedClassMembers>;

static CLASS_MEMBERS: OnceLock<Mutex<ClassMemberCache>> = OnceLock::new();

fn find_class_member_descriptor(
    memory: &ProcessMemory,
    instance: usize,
    layout: InstanceLayout,
    member_name: &str,
) -> Result<usize> {
    if let Some(file) = &memory.file {
        return file.member(instance, member_name);
    }
    let class_descriptor = memory.read_u64(instance + layout.class_descriptor)? as usize;
    let header = memory.read_vec(class_descriptor, 16)?;
    let key = memory
        .start_identity
        .as_ref()
        .map(|identity| (memory.pid, identity.clone(), class_descriptor));
    let cached = key.as_ref().and_then(|key| {
        CLASS_MEMBERS
            .get_or_init(Default::default)
            .lock_recover()
            .get(key)
            .filter(|entry| entry.header == header)
            .and_then(|entry| entry.members.get(member_name))
            .filter(|matches| matches.len() == 1)
            .map(|matches| matches[0])
    });
    if let Some(member) = cached
        && memory
            .read_u64(member + 8)
            .ok()
            .and_then(|name_object| read_msvc_string(memory, name_object as usize))
            .as_deref()
            == Some(member_name)
    {
        return Ok(member);
    }
    let class_bytes = memory.read_vec(class_descriptor, 0x218)?;
    let mut by_name: HashMap<String, HashSet<usize>> = HashMap::new();
    for offset in (0..=0x200usize).step_by(8) {
        let entries = read_u64(&class_bytes, offset)? as usize;
        let count = read_u64(&class_bytes, offset + 8)? as usize;
        let capacity = read_u64(&class_bytes, offset + 16)? as usize;
        if count == 0
            || count > 512
            || capacity < count
            || capacity > 1024
            || !likely_pointer(entries)
        {
            continue;
        }
        let Ok(members) = memory.read_vec(entries, count * 16) else {
            continue;
        };
        for index in 0..count {
            let member = read_u64(&members, index * 16)? as usize;
            if !likely_pointer(member) {
                continue;
            }
            let Ok(name_object) = memory.read_u64(member + 8).map(|value| value as usize) else {
                continue;
            };
            if let Some(name) = read_msvc_string(memory, name_object) {
                by_name.entry(name).or_default().insert(member);
            }
        }
    }
    let members: HashMap<String, Vec<usize>> = by_name
        .into_iter()
        .map(|(name, set)| (name, set.into_iter().collect()))
        .collect();
    let count = members.get(member_name).map_or(0, Vec::len);
    let found = (count == 1).then(|| members[member_name][0]);
    if let Some(key) = key {
        let mut cache = CLASS_MEMBERS.get_or_init(Default::default).lock_recover();
        if cache.len() >= 512 {
            cache.clear();
        }
        cache.insert(key, CachedClassMembers { header, members });
    }
    if count != 1 {
        bail!("Class member '{member_name}' resolved to {count} descriptors");
    }
    found.context("Class member descriptor was not found")
}

/// The descriptor slot that holds a property's GetSetImpl binding moved
/// between Studio builds (0.742 relocated it), so the binding is found by its
/// RTTI name instead of a fixed offset. A GetImpl binding serves read-only
/// properties.
fn property_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    descriptor: usize,
) -> Result<usize> {
    engine::only(
        "accessor of this property",
        properties::bindings(memory, studio, descriptor)?,
    )
}

#[derive(Clone, Copy)]
struct IntegerPropertyLayout {
    offset: usize,
    width: usize,
}

#[derive(Clone, Copy)]
struct PackageStatusLayout {
    modified: IntegerPropertyLayout,
    has_new_version: IntegerPropertyLayout,
    version: IntegerPropertyLayout,
}

fn integer_property_layout(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    instance: usize,
    layout: InstanceLayout,
    property_name: &str,
) -> Result<IntegerPropertyLayout> {
    let descriptor = find_class_member_descriptor(memory, instance, layout, property_name)?;
    let binding = property_binding(memory, studio, descriptor)
        .with_context(|| format!("Property '{property_name}' binding"))?;
    let (offset, width) = properties::integer_field_layout(memory, studio, binding)
        .with_context(|| format!("Property '{property_name}' scalar binding"))?;
    if offset >= 0x1000 {
        bail!("Property '{property_name}' resolved an invalid field offset");
    }
    Ok(IntegerPropertyLayout { offset, width })
}

fn read_integer_property(
    memory: &ProcessMemory,
    instance: usize,
    layout: IntegerPropertyLayout,
) -> Result<i64> {
    match layout.width {
        8 => Ok(memory.read_u64(instance + layout.offset)? as i64),
        4 => Ok(i64::from(memory.read_u32(instance + layout.offset)?)),
        1 => Ok(i64::from(memory.read_vec(instance + layout.offset, 1)?[0])),
        _ => unreachable!(),
    }
}

fn package_status_layout(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    link: usize,
    layout: InstanceLayout,
) -> Result<PackageStatusLayout> {
    Ok(PackageStatusLayout {
        modified: integer_property_layout(memory, studio, link, layout, "ModifiedState")?,
        has_new_version: integer_property_layout(memory, studio, link, layout, "HasNewVersion")?,
        version: integer_property_layout(memory, studio, link, layout, "VersionNumber")?,
    })
}

fn package_status(
    memory: &ProcessMemory,
    link: usize,
    layout: PackageStatusLayout,
) -> Result<(String, i64, i64)> {
    let modified = read_integer_property(memory, link, layout.modified)?;
    let has_new_version = read_integer_property(memory, link, layout.has_new_version)? != 0;
    let version = read_integer_property(memory, link, layout.version)?;
    let status = match (modified != PACKAGE_UNMODIFIED_STATE, has_new_version) {
        (false, false) => "Up To Date",
        (true, false) => "Changed",
        (false, true) => "New Version Available",
        (true, true) => "Changed + New Version Available",
    };
    Ok((status.to_string(), version, modified))
}

struct ResolvedPackage {
    root: SharedEntry,
    link: SharedEntry,
    path: String,
}

fn resolve_package_target(
    memory: &ProcessMemory,
    data_model: &ActiveDataModel,
    target: &super::PackageTarget,
) -> Result<ResolvedPackage> {
    if target.path_segments.len() < 2 {
        bail!("Package target must include a service and package root");
    }
    if !target.path_ordinals.is_empty() && target.path_ordinals.len() != target.path_segments.len()
    {
        bail!("Package path ordinals must match the number of path segments");
    }
    if target
        .path_ordinals
        .first()
        .is_some_and(|ordinal| *ordinal != 1)
    {
        bail!("Package service root ordinal must be 1");
    }
    let _search = memory.search();
    let service = &target.path_segments[0];
    let roots = matching_roots(memory, data_model, service)?;
    if roots.len() != 1 {
        bail!(
            "Studio DataModel contains {} roots matching {service}",
            roots.len()
        );
    }
    let mut current = roots[0];
    for (index, name) in target.path_segments.iter().enumerate().skip(1) {
        let children = read_children(memory, current.instance, data_model.layout)
            .context("Package target children changed while resolving its path")?;
        let matches = children
            .into_iter()
            .filter(|entry| {
                read_instance_name(memory, entry.instance, data_model.layout).as_deref()
                    == Some(name)
            })
            .collect::<Vec<_>>();
        let ordinal = target.path_ordinals.get(index).copied();
        current = match ordinal {
            Some(0) => bail!("Package path ordinals must be positive"),
            Some(ordinal) => matches.get(ordinal - 1).copied().with_context(|| {
                format!(
                    "Package path segment '{name}' has {} matches, not ordinal {ordinal}",
                    matches.len()
                )
            })?,
            None if matches.len() == 1 => matches[0],
            None => bail!(
                "Package path segment '{name}' has {} matches; add --ords to select one",
                matches.len()
            ),
        };
    }
    if read_instance_class(memory, current.instance, data_model.layout).as_deref()
        == Some("PackageLink")
    {
        bail!("Target the package root, not its PackageLink child");
    }
    let links = read_children(memory, current.instance, data_model.layout)
        .context("Package root children changed while locating PackageLink")?
        .into_iter()
        .filter(|entry| {
            read_instance_class(memory, entry.instance, data_model.layout).as_deref()
                == Some("PackageLink")
        })
        .collect::<Vec<_>>();
    if links.len() != 1 {
        bail!(
            "Package root {} has {} direct PackageLink children",
            target.path_segments.join("."),
            links.len()
        );
    }
    Ok(ResolvedPackage {
        root: current,
        link: links[0],
        path: target.path_segments.join("."),
    })
}

fn invoke_package_helper(
    memory: &ProcessMemory,
    modules: &[ModuleEntry],
    parameters: &mut [u8],
    timeout: u32,
) -> Result<()> {
    put_u32(parameters, 40, timeout);
    let helper = ensure_helper_loaded(memory, modules)?;
    let run = helper.export("ReniumPackageAction")?;
    let mut remote = memory.allocate(parameters.len())?;
    memory.write(remote.address, parameters)?;
    let exit_code = remote.run(run, timeout)?;
    memory.read(remote.address, parameters)?;
    let status = read_u32(parameters, 44)?;
    if exit_code != 0 || status != 4 {
        bail!(
            "Studio package action failed with status 0x{status:X}, exit 0x{exit_code:X}, exception 0x{:X}: {}",
            read_u32(parameters, 48)?,
            error_text_at(parameters, 160)
        );
    }
    Ok(())
}

fn error_text_at(parameters: &[u8], offset: usize) -> String {
    let bytes = &parameters[offset..];
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// Why a helper in Studio refused. It says so itself, unless it ended with
/// Studio.
fn refusal(said: &[u8]) -> String {
    match error_text_at(said, 0) {
        said if said.is_empty() => ended_text(BridgeTarget::Edit),
        said => said,
    }
}

fn package_timeout_ms(started: Instant, timeout: Duration) -> Result<u32> {
    let remaining = timeout
        .checked_sub(started.elapsed())
        .context("Package action exceeded its deadline")?;
    u32::try_from(remaining.as_millis().max(1))
        .context("Package action timeout exceeds the Windows limit")
}

fn data_model_task_context(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    data_model: &ActiveDataModel,
) -> Result<usize> {
    let contexts = data_model_context_fields(memory, studio, layout, data_model)?
        .into_iter()
        .map(|field| field.pointer)
        .collect::<HashSet<_>>();
    anyhow::ensure!(
        contexts.len() == 1,
        "DataModel methods reference {} complete EngineContext objects; task context is missing or ambiguous",
        contexts.len()
    );
    Ok(*contexts.iter().next().unwrap())
}

fn data_model_context_fields(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    data_model: &ActiveDataModel,
) -> Result<HashSet<ContextField>> {
    let data_model_instance = data_model
        .outer
        .checked_add(data_model.layout.data_model_instance)
        .context("DataModel instance address overflowed")?;
    let mut contexts = HashSet::new();
    for (offset, mask) in properties::object_pointer_fields(memory, studio, data_model_instance)? {
        let Ok(value) = memory.read_u64(data_model_instance + offset) else {
            continue;
        };
        let pointer = value as usize & mask;
        if likely_pointer(pointer)
            && properties::complete_reflection_type(memory, studio, pointer).as_deref()
                == Some(TASK_CONTEXT)
        {
            contexts.insert(ContextField {
                offset,
                mask,
                pointer,
            });
        }
    }
    let submit = studio
        .base
        .checked_add(layout.tasks.submit)
        .context("Studio DataModel task submitter address overflowed")?;
    properties::verified_code(memory, studio, layout, submit, 64)?;
    Ok(contexts)
}

#[derive(Clone, Copy)]
struct PackageUiBinding {
    service: usize,
    operation_rva: usize,
}

fn package_ui_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    data_model: &ActiveDataModel,
    member_name: &str,
) -> Result<PackageUiBinding> {
    let service = service_root(memory, data_model, "PackageUIService")?.instance;
    let descriptor = find_class_member_descriptor(memory, service, data_model.layout, member_name)?;
    let descriptor_type = read_rtti_type(memory, descriptor, studio.base, studio.size)
        .with_context(|| format!("PackageUIService.{member_name} descriptor has no Studio RTTI"))?;
    if !descriptor_type.contains("BoundYieldFuncDesc")
        || !descriptor_type.contains("PackageUIService")
        || !descriptor_type.contains("shared_ptr")
    {
        bail!("PackageUIService.{member_name} has an unsupported reflection binding");
    }
    let layout = package_layout(&studio.path)?;
    // Follow the reflected member dispatch. A virtual member's engine thunk is
    // itself the callable ABI; retaining it lets Studio perform its own virtual
    // dispatch and avoids reconstructing that dispatch from a byte signature.
    let (_, operation) = properties::member_binding(memory, studio, &layout, descriptor)?;
    Ok(PackageUiBinding {
        service,
        operation_rva: operation - studio.base,
    })
}

/// Roblox Studio's build number (742 for 0.742.x), read from the running
/// module's version resource.
pub(crate) fn studio_build_number(pid: u32) -> Result<u32> {
    let current_modules = modules(pid)?;
    let studio = studio_module(&current_modules)?;
    file_build_number(&studio.path)
}

pub(super) fn file_build_number(path: &Path) -> Result<u32> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    };
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut handle = 0u32;
    let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle) };
    if size == 0 {
        bail!(
            "Studio version resource is unavailable: {}",
            std::io::Error::last_os_error()
        );
    }
    let mut data = vec![0u8; size as usize];
    if unsafe { GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
        bail!(
            "Studio version resource could not be read: {}",
            std::io::Error::last_os_error()
        );
    }
    let root: Vec<u16> = "\\".encode_utf16().chain(std::iter::once(0)).collect();
    let mut info: *mut c_void = std::ptr::null_mut();
    let mut length = 0u32;
    let found =
        unsafe { VerQueryValueW(data.as_ptr().cast(), root.as_ptr(), &mut info, &mut length) };
    if found == 0 || info.is_null() || (length as usize) < size_of::<VS_FIXEDFILEINFO>() {
        bail!("Studio version resource has no fixed file info");
    }
    let fixed = unsafe { std::ptr::read_unaligned(info as *const VS_FIXEDFILEINFO) };
    Ok(fixed.dwFileVersionMS & 0xffff)
}

pub(crate) fn history_diagnostic(pid: u32, title: &str) -> Result<serde_json::Value> {
    properties::history_diagnostic(pid, title)
}

/// Read-only: resolves a package root and reports its PackageLink status.
pub(super) fn platform_package_status(
    pid: u32,
    studio_title: &str,
    target: &super::PackageTarget,
) -> Result<super::PackageActionResult> {
    let current_modules = modules(pid)?;
    let studio = studio_module(&current_modules)?;
    let layout = package_layout(&studio.path).context("Studio package layout")?;
    let memory = ProcessMemory::open(pid)?;
    verify_loaded_image(&memory, studio, layout.image_stamp).context("Studio image check")?;
    let data_model = active_data_model(pid, &memory, studio, &layout, studio_title)
        .context("Studio DataModel lookup")?;
    let package =
        resolve_package_target(&memory, &data_model, target).context("package root lookup")?;
    let status_layout =
        package_status_layout(&memory, studio, package.link.instance, data_model.layout)
            .context("PackageLink status layout")?;
    let (status, version, _) = package_status(&memory, package.link.instance, status_layout)
        .context("PackageLink status read")?;
    Ok(super::PackageActionResult {
        action: "status".into(),
        changed: false,
        path: package.path,
        status,
        version,
    })
}

pub(super) fn platform_package_action(
    pid: u32,
    studio_title: &str,
    target: &super::PackageTarget,
    action: super::PackageAction,
    timeout: Duration,
) -> Result<super::PackageActionResult> {
    let started = Instant::now();
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::PackageActions, studio_title)?;
    let current_modules = memory.modules()?;
    let studio = studio_module(&current_modules)?;
    let layout = package_layout(&studio.path).context("Studio package layout")?;
    verify_loaded_image(&memory, studio, layout.image_stamp).context("Studio image check")?;
    let data_model = active_data_model(pid, &memory, studio, &layout, studio_title)
        .context("Studio DataModel lookup")?;
    let package =
        resolve_package_target(&memory, &data_model, target).context("package root lookup")?;
    let status_layout =
        package_status_layout(&memory, studio, package.link.instance, data_model.layout)
            .context("PackageLink status layout")?;
    let (initial_status, initial_version, initial_modified) =
        package_status(&memory, package.link.instance, status_layout)
            .context("PackageLink status read")?;
    if initial_version != target.expected_version {
        bail!(
            "Package '{}' changed while Renium was preparing the action; expected version {}, found {}",
            package.path,
            target.expected_version,
            initial_version
        );
    }
    let changed = match action {
        super::PackageAction::Desync | super::PackageAction::Restore => {
            let target_state = if action == super::PackageAction::Desync {
                1
            } else {
                PACKAGE_UNMODIFIED_STATE
            };
            let target_state_parameter = usize::try_from(target_state)
                .context("PackageLink.ModifiedState exceeds the native parameter width")?;
            if initial_modified != target_state {
                let descriptor = find_class_member_descriptor(
                    &memory,
                    package.link.instance,
                    data_model.layout,
                    "ModifiedState",
                )
                .context("ModifiedState descriptor")?;
                let binding = property_binding(&memory, studio, descriptor)
                    .context("ModifiedState binding")?;
                let (setter, adjustment) = properties::integer_setter_binding(
                    &memory,
                    studio,
                    binding,
                    status_layout.modified.width,
                )
                .context("ModifiedState scalar setter")?;
                let adjusted_link = package
                    .link
                    .instance
                    .checked_add(adjustment)
                    .context("Adjusted PackageLink address overflowed")?;
                let task_context = data_model_task_context(&memory, studio, &layout, &data_model)?;
                let mut parameters = vec![0; 688];
                put_u64(&mut parameters, 0, task_context);
                put_u64(&mut parameters, 8, adjusted_link);
                put_u64(&mut parameters, 16, package.root.owner);
                put_u64(&mut parameters, 416, data_model.outer);
                put_u64(&mut parameters, 424, data_model.owner);
                put_u64(&mut parameters, 432, studio.base);
                put_u64(&mut parameters, 440, target_state_parameter);
                put_u64(&mut parameters, 448, setter - studio.base);
                put_u64(&mut parameters, 456, layout.tasks.submit);
                put_u32(&mut parameters, 488, 6);
                invoke_package_helper(
                    &memory,
                    &current_modules,
                    &mut parameters,
                    package_timeout_ms(started, timeout)?,
                )?;
                let current =
                    read_integer_property(&memory, package.link.instance, status_layout.modified)?;
                if current != target_state {
                    bail!(
                        "Studio PackageLink.ModifiedState remained {current}, expected {target_state}"
                    );
                }
                true
            } else {
                false
            }
        }
        super::PackageAction::Publish => {
            if initial_modified == PACKAGE_UNMODIFIED_STATE {
                bail!(
                    "Package '{}' is '{initial_status}'; publishing requires the Changed state",
                    package.path
                );
            }
            let binding = package_ui_binding(&memory, studio, &data_model, "PublishPackage")?;
            let task_context = data_model_task_context(&memory, studio, &layout, &data_model)?;
            let mut parameters = vec![0; 688];
            put_u64(&mut parameters, 0, task_context);
            put_u64(&mut parameters, 8, package.root.instance);
            put_u64(&mut parameters, 16, package.root.owner);
            put_u64(&mut parameters, 432, studio.base);
            put_u64(&mut parameters, 440, binding.service);
            put_u64(&mut parameters, 448, binding.operation_rva);
            put_u64(&mut parameters, 456, layout.tasks.submit);
            put_u32(&mut parameters, 488, 7);
            invoke_package_helper(
                &memory,
                &current_modules,
                &mut parameters,
                package_timeout_ms(started, timeout)?,
            )?;
            loop {
                let (_, version, modified) =
                    package_status(&memory, package.link.instance, status_layout)?;
                if modified == PACKAGE_UNMODIFIED_STATE && version >= initial_version {
                    break version > initial_version;
                }
                if started.elapsed() >= timeout {
                    bail!(
                        "Package '{}' did not finish publishing within {:.1}s",
                        package.path,
                        timeout.as_secs_f64()
                    );
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        super::PackageAction::Update => {
            if initial_modified == PACKAGE_UNMODIFIED_STATE
                && !initial_status.contains("New Version")
            {
                false
            } else {
                let binding =
                    package_ui_binding(&memory, studio, &data_model, "SetPackageVersion")?;
                let task_context = data_model_task_context(&memory, studio, &layout, &data_model)?;
                let mut parameters = vec![0; 688];
                put_u64(&mut parameters, 0, task_context);
                put_u64(&mut parameters, 8, package.root.instance);
                put_u64(&mut parameters, 16, package.root.owner);
                put_u64(&mut parameters, 432, studio.base);
                put_u64(&mut parameters, 440, binding.service);
                put_u64(&mut parameters, 448, binding.operation_rva);
                put_u64(&mut parameters, 456, layout.tasks.submit);
                put_u64(
                    &mut parameters,
                    480,
                    usize::try_from(initial_version)
                        .context("Package version exceeds the native parameter range")?,
                );
                put_u32(&mut parameters, 488, 8);
                invoke_package_helper(
                    &memory,
                    &current_modules,
                    &mut parameters,
                    package_timeout_ms(started, timeout)?,
                )?;
                loop {
                    if let Ok(updated) = resolve_package_target(&memory, &data_model, target)
                        && let Ok(updated_layout) = package_status_layout(
                            &memory,
                            studio,
                            updated.link.instance,
                            data_model.layout,
                        )
                        && let Ok((status, version, modified)) =
                            package_status(&memory, updated.link.instance, updated_layout)
                        && modified == PACKAGE_UNMODIFIED_STATE
                        && status == "Up To Date"
                        && version >= initial_version
                    {
                        break true;
                    }
                    if started.elapsed() >= timeout {
                        bail!(
                            "Package '{}' did not finish updating within {:.1}s",
                            package.path,
                            timeout.as_secs_f64()
                        );
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    };
    let current_package = if matches!(action, super::PackageAction::Update) {
        resolve_package_target(&memory, &data_model, target)?
    } else {
        package
    };
    let current_status_layout = if matches!(action, super::PackageAction::Update) {
        package_status_layout(
            &memory,
            studio,
            current_package.link.instance,
            data_model.layout,
        )?
    } else {
        status_layout
    };
    let (status, version, _) = package_status(
        &memory,
        current_package.link.instance,
        current_status_layout,
    )?;
    Ok(super::PackageActionResult {
        action: match action {
            super::PackageAction::Desync => "desync",
            super::PackageAction::Restore => "restore",
            super::PackageAction::Publish => "publish",
            super::PackageAction::Update => "update",
        }
        .into(),
        changed,
        path: current_package.path,
        status,
        version,
    })
}

fn build_parameters(
    module_base: usize,
    trace: SerializerTrace,
    data_model: &ActiveDataModel,
    output: &Path,
    place_mode: bool,
) -> Result<Vec<u8>> {
    anyhow::ensure!(
        !data_model.roots.is_empty() && data_model.roots.len() <= MAX_ROOTS,
        "Native snapshot requires 1..={MAX_ROOTS} roots"
    );
    let mut bytes = vec![0; PARAM_SIZE];
    put_u32(&mut bytes, PARAM_PROTOCOL_VERSION, SERIALIZER_VERSION);
    put_u64(&mut bytes, 0, module_base);
    put_u64(&mut bytes, 8, trace.serializer);
    put_u64(&mut bytes, 16, trace.context_builder);
    put_u64(&mut bytes, 24, trace.context_destroy);
    put_u64(&mut bytes, 32, trace.root_collector);
    put_u64(&mut bytes, 40, trace.deallocator);
    put_u64(&mut bytes, 48, data_model.outer);
    put_u64(&mut bytes, 56, data_model.owner);
    put_u32(
        &mut bytes,
        64,
        u32::try_from(data_model.roots.len()).context("Studio root count overflowed")?,
    );
    put_u32(&mut bytes, PARAM_REQUESTED_MXCSR, 0x9fc0);
    put_u32(&mut bytes, PARAM_PLACE_MODE, u32::from(place_mode));
    put_u32(
        &mut bytes,
        PARAM_DATA_MODEL_INSTANCE_OFFSET,
        u32::try_from(data_model.layout.data_model_instance)
            .context("Studio DataModel instance offset overflowed")?,
    );
    put_u32(&mut bytes, PARAM_TIMEOUT, 15_000);
    put_u32(
        &mut bytes,
        PARAM_CHILDREN_OFFSET,
        u32::try_from(data_model.layout.children).context("Studio children offset overflowed")?,
    );
    put_u32(
        &mut bytes,
        PARAM_SELF_OFFSET,
        u32::try_from(data_model.layout.self_pointer)
            .context("Studio identity offset overflowed")?,
    );
    for (index, root) in data_model.roots.iter().enumerate() {
        let offset = PARAM_ROOTS + index * 16;
        put_u64(&mut bytes, offset, root.instance);
        put_u64(&mut bytes, offset + 8, root.owner);
    }
    let path = wide(output.as_os_str());
    if path.len() > 520 {
        bail!("Native snapshot path is too long: {}", output.display());
    }
    for (index, value) in path.iter().enumerate() {
        bytes[PARAM_OUTPUT_PATH + index * 2..PARAM_OUTPUT_PATH + index * 2 + 2]
            .copy_from_slice(&value.to_le_bytes());
    }
    Ok(bytes)
}

fn error_text(bytes: &[u8]) -> String {
    let value = &bytes[PARAM_ERROR..PARAM_ERROR + 512];
    let end = value
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(value.len());
    String::from_utf8_lossy(&value[..end]).into_owned()
}

fn capture_remaining_ms(started: Instant, timeout: Duration) -> Result<u32> {
    let remaining = timeout.saturating_sub(started.elapsed());
    anyhow::ensure!(
        remaining.as_millis() > 0,
        "Native capture exceeded its deadline"
    );
    Ok(remaining.as_millis().min(u128::from(u32::MAX - 1)) as u32)
}

struct CaptureWindowSearch<'a> {
    pid: u32,
    title: &'a str,
    matches: Vec<(usize, String)>,
}

fn capture_title_matches(title: &str, selector: &str) -> bool {
    if selector.trim().is_empty() || !title.ends_with(" - Roblox Studio") {
        return false;
    }
    // Same full-path/basename normalization used by native DataModel discovery.
    let requested = expected_data_model_names(selector);
    expected_data_model_names(title).iter().any(|actual| {
        requested
            .iter()
            .any(|expected| actual.eq_ignore_ascii_case(expected))
    })
}

unsafe extern "system" fn capture_window_callback(window: HWND, parameter: LPARAM) -> i32 {
    let search = unsafe { &mut *(parameter as *mut CaptureWindowSearch<'_>) };
    let mut pid = 0;
    if unsafe { GetWindowThreadProcessId(window, &mut pid) } == 0 || pid != search.pid {
        return 1;
    }
    let mut class = [0u16; 128];
    let class_length = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
    if class_length < 2 || class[..2] != [u16::from(b'Q'), u16::from(b't')] {
        return 1;
    }
    let title_length = unsafe { GetWindowTextLengthW(window) };
    if !(1..=32767).contains(&title_length) {
        return 1;
    }
    let mut title = vec![0u16; title_length as usize + 1];
    let length = unsafe { GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32) };
    if length != title_length {
        return 1;
    }
    let Ok(title) = String::from_utf16(&title[..length as usize]) else {
        return 1;
    };
    if capture_title_matches(&title, search.title) {
        search.matches.push((window as usize, title));
    }
    1
}

pub(super) fn platform_trigger_studio_action(
    pid: u32,
    studio_title: &str,
    action: &str,
) -> Result<super::StudioActionOutcome> {
    let (window_title, found, _) = named_in_window(pid, studio_title, action, false)?;
    Ok(super::StudioActionOutcome {
        window_title,
        found,
    })
}

pub(super) fn platform_studio_plugins(
    pid: u32,
    studio_title: &str,
    request: &str,
) -> Result<String> {
    const TEXT_OFFSET: usize = 256;
    const CAPACITY: usize = 1 << 20;
    anyhow::ensure!(request.len() <= CAPACITY, "The request is too long");
    let (window, _) = capture_window(pid, studio_title)?;
    anyhow::ensure!(window != NO_WINDOW, NEEDS_WINDOW);
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::StudioActions, studio_title)?;
    let helper = ensure_helper_loaded(&memory, &memory.modules()?)?;
    let run = helper.export("ReniumStudioPlugins")?;
    let mut parameters = vec![0u8; TEXT_OFFSET];
    put_u64(&mut parameters, 8, window);
    put_u32(&mut parameters, 16, request.len() as u32);
    put_u32(&mut parameters, 20, CAPACITY as u32);
    parameters.extend_from_slice(request.as_bytes());
    let mut remote = memory.allocate(TEXT_OFFSET + CAPACITY)?;
    memory.write(remote.address, &parameters)?;
    let exit_code = remote.run(run, REMOTE_TIMEOUT)?;
    parameters.truncate(TEXT_OFFSET);
    memory.read(remote.address, &mut parameters)?;
    if exit_code != 0 || read_u32(&parameters, 0)? != 4 {
        bail!("{}", error_text_at(&parameters, 24));
    }
    let length = read_u32(&parameters, 16)? as usize;
    let answer = memory.read_vec(remote.address + TEXT_OFFSET, length)?;
    String::from_utf8(answer).context("Studio's plugins were listed in another form")
}

/// The window of the 3D view, for Wine, whose UI Automation names no widget.
pub(crate) fn find_view(pid: u32) -> Result<Option<i64>> {
    view_in(pid, &crate::studio::input::studio_window_title(pid)?)
}

/// The window of the 3D view that the window with this `title` shows.
pub(crate) fn view_in(pid: u32, title: &str) -> Result<Option<i64>> {
    let (_, found, window) = named_in_window(pid, title, "QEngineWidget", true)?;
    anyhow::ensure!(found <= 1, "Studio shows {found} 3D views");
    Ok((found == 1).then_some(window as i64))
}

/// Triggers the action of this name in Studio's window, or looks for the
/// `widget` of this name. Tells the title of the window, how many have the
/// name, and the window of the widget.
fn named_in_window(
    pid: u32,
    studio_title: &str,
    name: &str,
    widget: bool,
) -> Result<(String, u32, u64)> {
    const PARAM_SIZE: usize = 384;
    const NAME_OFFSET: usize = 32;
    const ERROR_OFFSET: usize = 128;
    let bytes = name.as_bytes();
    anyhow::ensure!(
        !bytes.is_empty() && bytes.len() < 96 && bytes.is_ascii(),
        "Studio action names are short ASCII identifiers"
    );
    let (window, window_title) = capture_window(pid, studio_title)?;
    anyhow::ensure!(window != NO_WINDOW, NEEDS_WINDOW);
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::StudioActions, studio_title)?;
    let helper = ensure_helper_loaded(&memory, &memory.modules()?)?;
    let run = helper.export("ReniumTriggerStudioAction")?;
    let mut parameters = vec![0u8; PARAM_SIZE];
    parameters[20] = widget.into();
    put_u64(&mut parameters, 24, window);
    parameters[NAME_OFFSET..NAME_OFFSET + bytes.len()].copy_from_slice(bytes);
    let mut remote = memory.allocate(parameters.len())?;
    memory.write(remote.address, &parameters)?;
    let exit_code = remote.run(run, REMOTE_TIMEOUT)?;
    memory.read(remote.address, &mut parameters)?;
    let status = read_u32(&parameters, 0)?;
    if exit_code != 0 || status != 4 {
        bail!(
            "Studio's {name} failed with status 0x{status:X}, exit 0x{exit_code:X}, exception 0x{:X}: {}",
            read_u32(&parameters, 4)?,
            error_text_at(&parameters, ERROR_OFFSET)
        );
    }
    let window = read_u64(&parameters, 24)?;
    Ok((window_title, read_u32(&parameters, 12)?, window))
}

/// The window of a Studio that runs without one.
const NO_WINDOW: usize = 0;
const NEEDS_WINDOW: &str = "Studio runs without a window here, and this is a command of its window";

/// The document window with this title, and its exact title.
fn capture_window(pid: u32, title: &str) -> Result<(usize, String)> {
    anyhow::ensure!(
        !title.is_empty(),
        "Native capture needs an exact Studio title"
    );
    let mut search = CaptureWindowSearch {
        pid,
        title,
        matches: Vec::new(),
    };
    let ok = unsafe {
        EnumWindows(
            Some(capture_window_callback),
            &mut search as *mut _ as LPARAM,
        )
    };
    let failed = (ok == 0).then(std::io::Error::last_os_error);
    // A desktop without any window ends the search as a failure does.
    if search.matches.is_empty()
        && let Some(own) = crate::studio::input::headless_title(pid)
    {
        anyhow::ensure!(
            capture_title_matches(&own, title),
            "Studio process {pid} runs {own:?}, not {title:?}"
        );
        return Ok((NO_WINDOW, own));
    }
    if let Some(error) = failed {
        bail!("Could not enumerate Studio windows: {error}");
    }
    anyhow::ensure!(
        search.matches.len() == 1,
        "Studio process {pid} has {} windows matching title {title:?}",
        search.matches.len()
    );
    Ok(search.matches.remove(0))
}

/// A file for a helper in Studio to leave its answer in, gone once this handle
/// closes. The helper opens it only where it exists, so a late one cannot bring
/// it back. Wine reads a whole folder for every new name in it, so nothing else
/// lies there.
fn transport_file(kind: &str, pid: u32) -> Result<(PathBuf, fs::File)> {
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce)
        .map_err(|error| anyhow::anyhow!("Cannot create a nonce for native {kind}: {error}"))?;
    let directory = std::env::temp_dir().join("renium-native").join("answers");
    fs::create_dir_all(&directory)?;
    let nonce = u128::from_le_bytes(nonce);
    let path = directory.join(format!("{kind}-{pid}-{nonce:032x}.tmp"));
    // Win32 FILE_SHARE_READ|WRITE|DELETE and FILE_FLAG_DELETE_ON_CLOSE.
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0x7)
        .custom_flags(0x04000000)
        .open(&path)
        .with_context(|| format!("Could not create the transport of native {kind}"))?;
    Ok((path, file))
}

fn select_capture_roots(
    services: &[String],
    of_class: impl Fn(&str) -> Vec<SharedEntry>,
) -> Result<Vec<SharedEntry>> {
    anyhow::ensure!(
        !services.is_empty() && services.len() <= MAX_ROOTS,
        "Native capture requires 1..={MAX_ROOTS} services"
    );
    let mut names = HashSet::new();
    let mut instances = HashSet::new();
    services
        .iter()
        .map(|service| {
            anyhow::ensure!(
                !service.is_empty() && names.insert(service),
                "Duplicate or empty capture service"
            );
            // Class identity only. A same-named Folder is never a service fallback.
            let matches = of_class(service);
            anyhow::ensure!(
                matches.len() == 1,
                "Studio has {} exact service roots for {service}",
                matches.len()
            );
            let entry = matches[0];
            anyhow::ensure!(
                entry.instance != 0 && entry.owner != 0 && instances.insert(entry.instance),
                "Native capture service ownership is invalid or duplicated"
            );
            Ok(entry)
        })
        .collect()
}

fn validate_capture_header(header: &[u8]) -> Result<()> {
    anyhow::ensure!(
        header.len() == CAPTURE_HEADER_SIZE
            && read_u32(header, 0)? == CAPTURE_HEADER_MAGIC
            && read_u32(header, 4)? == SERIALIZER_VERSION,
        "Invalid native capture response header or protocol version"
    );
    Ok(())
}

fn validate_capture_status(header: &[u8]) -> Result<()> {
    validate_capture_header(header)?;
    let status = read_u32(header, 8)?;
    let exit = read_u32(header, 12)?;
    if status != 4 || exit != 0 {
        return Err(crate::studio::native::capture::CaptureResponseError {
            status,
            exit,
            message: error_text_at(&header[..320], 64),
        }
        .into());
    }
    Ok(())
}

fn capture_lengths(header: &[u8], root_count: usize, file_size: u64) -> Result<(usize, usize)> {
    validate_capture_status(header)?;
    let bytes = usize::try_from(read_u64(header, 16)?)?;
    let identities = usize::try_from(read_u64(header, 24)?)?;
    anyhow::ensure!(
        (bytes >= 32 || (root_count == 0 && bytes == 0 && identities == 0))
            && identities.is_multiple_of(CAPTURE_ROW_SIZE)
            && identities / CAPTURE_ROW_SIZE >= root_count
            && bytes
                .checked_add(identities)
                .and_then(|size| size.checked_add(CAPTURE_HEADER_SIZE))
                .map(|total| total as u64)
                == Some(file_size),
        "Native capture transport sizes are invalid"
    );
    Ok((bytes, identities))
}

/// Read-only engine operation using the ordinary production DataModel queue.
/// `timeout` covers host discovery, helper loading, native work and transport;
/// the queued engine phase also has the existing 15-second ceiling. A timeout
/// never terminates engine code or unloads the helper. A completed task-context
/// refusal is rediscovered/retried at most twice within that same deadline.
pub(crate) fn capture_live_services(
    pid: u32,
    studio_title: &str,
    services: &[String],
    timeout: Duration,
) -> Result<NativeCapture> {
    use crate::studio::native::capture::{CaptureUnavailable, MAX_CAPTURE_ATTEMPTS, retry_capture};

    let started = Instant::now();
    // Retain one handle across all attempts: a closed Studio must not let a
    // reused PID silently retarget a retry to a different process.
    let memory = ProcessMemory::open(pid).map_err(|error| CaptureUnavailable {
        attempts: 0,
        reason: format!("{error:#}"),
    })?;
    let ((mut captured, _), attempts) = retry_capture(
        timeout.saturating_sub(started.elapsed()),
        |remaining| {
            capture_live_services_once(pid, studio_title, services, remaining, &memory, None)
        },
        |attempt, result, delay| {
            let outcome = match result {
                Ok(_) => "succeeded".to_owned(),
                Err(error) => match delay {
                    Some(delay) => format!(
                        "unavailable; rediscovering in {}ms: {error:#}",
                        delay.as_millis()
                    ),
                    None => format!("unavailable; no further native retry: {error:#}"),
                },
            };
            crate::app::output::log_global(
                3,
                format_args!(
                    "[renium] native capture: pid={pid} title={studio_title:?} attempt={attempt}/{MAX_CAPTURE_ATTEMPTS} {outcome}"
                ),
            );
        },
    )?;
    captured.attempts = attempts;
    Ok(captured)
}

fn capture_live_services_once(
    pid: u32,
    studio_title: &str,
    services: &[String],
    timeout: Duration,
    memory: &ProcessMemory,
    selected: Option<&[NativeCaptureRoot<'_>]>,
) -> Result<(NativeCapture, Vec<NativeCaptureRootResult>)> {
    let _profile = crate::app::profile::span("native capture host and helper");
    let started = Instant::now();
    let discovery = (
        crate::app::profile::span("native capture structural discovery and bindings"),
        memory.search(),
    );
    capture_remaining_ms(started, timeout)?;
    anyhow::ensure!(
        selected.is_some() || (!services.is_empty() && services.len() <= MAX_ROOTS),
        "Native capture requires 1..={MAX_ROOTS} services"
    );
    memory.authorize(NativeOperation::Capture, studio_title)?;
    let current_modules = memory.modules()?;
    let studio = current_modules
        .first()
        .context("Studio process has no main module")?;
    anyhow::ensure!(
        is_studio_program(&studio.name),
        "Native capture target is not Roblox Studio"
    );
    let window = memory.window(studio_title)?;
    let trace = serializer_trace(&studio.path)?;
    let layout = package_layout(&studio.path)?;
    verify_loaded_image(memory, studio, layout.image_stamp)?;
    let mut model = active_data_model(pid, memory, studio, &layout, studio_title)?;
    for rva in [trace.serializer, trace.deallocator, layout.tasks.submit] {
        let address = studio
            .base
            .checked_add(rva)
            .context("Capture entry address overflowed")?;
        properties::verified_code(memory, studio, &layout, address, 64)?;
    }
    let instance = model
        .outer
        .checked_add(model.layout.data_model_instance)
        .context("DataModel instance address overflowed")?;
    let parent_offset = properties::parent_offset(memory, &model)?;
    let (identity_binding, identity_getter) =
        properties::identity_binding(memory, studio, &layout, &model, instance)?;
    let debug_id = properties::debug_id_function(memory, studio, &layout, &model, instance)?;
    let selection = selected
        .map(|roots| {
            capture_roots::encode(memory, &model, roots, started + timeout)
                .context("capture-root-path detector")
        })
        .transpose()?;
    if selected.is_none() {
        model.roots = select_capture_roots(services, |class| service_roots(memory, &model, class))?;
    }
    let helper = ensure_helper_loaded_with_timeout(
        memory,
        &current_modules,
        capture_remaining_ms(started, timeout)?,
    )?;
    drop(discovery);
    let prepare = crate::app::profile::span("native capture transport and dispatch preparation");
    let entry = helper.export("ReniumCaptureRun")?;

    let (path, mut transport) = transport_file("capture", pid)?;
    let mut parameters = build_parameters(studio.base, trace, &model, &path, true)?;
    // Match the proven queued capture: preserve Studio's native FP environment.
    // The older file-snapshot path's deliberate 0x9fc0 override is unchanged.
    put_u32(&mut parameters, PARAM_REQUESTED_MXCSR, 0);
    for (offset, value) in [
        (
            PARAM_SUBMIT_TASK,
            studio
                .base
                .checked_add(layout.tasks.submit)
                .context("Submitter address overflowed")?,
        ),
        (PARAM_IDENTITY_BINDING, identity_binding),
        (PARAM_IDENTITY_GETTER, identity_getter),
        (PARAM_DEBUG_ID_GETTER, debug_id),
        (PARAM_WINDOW, window.0),
    ] {
        put_u64(&mut parameters, offset, value);
    }
    put_u32(&mut parameters, PARAM_CAPTURE_MODE, 1);
    put_u32(
        &mut parameters,
        PARAM_PARENT_OFFSET,
        u32::try_from(parent_offset)?,
    );
    put_u32(&mut parameters, PARAM_PROCESS_ID, pid);
    // Recheck title before queueing and after reading. Never dispatch WM_GETTEXT
    // from inside Studio's locked task. Helper rechecks PID/window, owner, roots,
    // task context and hierarchy inside the same task as serialization.
    anyhow::ensure!(
        capture_window(pid, studio_title)? == window,
        "Studio window changed during capture discovery"
    );
    // Discover last, after bindings, helper loading and transport creation.
    // The helper must still independently reject a changed context under lock.
    let look = memory.search();
    let task_context = data_model_task_binding(memory, studio, &layout, &model)?;
    drop(look);
    task_context.encode(&mut parameters)?;
    let remaining = capture_remaining_ms(started, timeout)?;
    put_u32(&mut parameters, PARAM_TIMEOUT, remaining.min(15_000));
    let remote = memory.allocate(parameters.len() + selection.as_ref().map_or(0, Vec::len))?;
    if let Some(selection) = &selection {
        put_u64(&mut parameters, 6024, remote.address + PARAM_SIZE);
        memory.write(remote.address + PARAM_SIZE, selection)?;
    }
    memory.write(remote.address, &parameters)?;
    drop(prepare);
    let helper_span = crate::app::profile::span("native capture helper round trip");
    let clock = super::super::timing::CounterAnchor::now();
    let exit = remote.run_owned(entry, capture_remaining_ms(started, timeout)?)?;
    let returned = Instant::now();
    drop(helper_span);
    let receive = crate::app::profile::span("native capture receive and validate transport");
    // The helper has freed its input. Response is exclusively file-backed.
    let mut header = [0; CAPTURE_HEADER_SIZE];
    transport
        .read_exact(&mut header)
        .context("Incomplete native capture response header")?;
    capture_remaining_ms(started, timeout)
        .context("Native capture expired after its helper returned")?;
    // Check the actual thread exit even for errors, before classifying a
    // response as safe to retry. An inconsistent transport is never replayed.
    anyhow::ensure!(
        exit == read_u32(&header, 12)?,
        "Native capture response exit disagrees with helper exit"
    );
    task_context.log_helper_reading(pid, &header)?;
    validate_capture_status(&header)?;
    let receipt_size = selected.map_or(0, |roots| roots.len() * capture_roots::RECEIPT_SIZE);
    let payload_size = transport
        .metadata()?
        .len()
        .checked_sub(receipt_size as u64)
        .context("Truncated selected capture receipts")?;
    let (byte_count, identity_count) = capture_lengths(&header, services.len(), payload_size)?;
    let ticks = (0..10)
        .map(|i| read_u64(&header, 360 + i * 8))
        .collect::<Result<Vec<_>>>()?;
    clock.record(
        "native capture helper",
        read_u64(&header, 352)?,
        &ticks,
        &[
            "task allocation and ownership",
            "DataModel queue wait",
            "target validation",
            "engine serialize selected roots",
            "identity and hierarchy walk",
            "open transport",
            "write binary and identities",
            "cleanup",
            "completion handoff",
        ],
    );
    clock.record_transport(
        "native capture helper",
        read_u64(&header, 352)?,
        &ticks,
        returned,
    );
    crate::app::output::log_global(
        4,
        format_args!(
            "[renium] native capture helper: roots={} engine_calls={} bytes={byte_count} instances={} identity_bytes={identity_count} queue_ms={:.3} serialize_ms={:.3} identity_ms={:.3} write_ms={:.3}",
            selected.map_or(services.len(), |roots| roots.len()),
            usize::from(byte_count != 0),
            identity_count / CAPTURE_ROW_SIZE,
            read_u64(&header, 32)? as f64 / 1000.0,
            read_u64(&header, 40)? as f64 / 1000.0,
            read_u64(&header, 48)? as f64 / 1000.0,
            read_u64(&header, 56)? as f64 / 1000.0,
        ),
    );
    let mut bytes = vec![0; byte_count];
    let mut identities = vec![0; identity_count];
    transport
        .read_exact(&mut bytes)
        .context("Incomplete native capture RBXL transport")?;
    capture_remaining_ms(started, timeout)?;
    transport
        .read_exact(&mut identities)
        .context("Incomplete native capture identity transport")?;
    capture_remaining_ms(started, timeout)?;
    anyhow::ensure!(
        capture_window(pid, studio_title)? == window,
        "Studio window changed during native capture"
    );
    let mut receipts = vec![0; receipt_size];
    transport.read_exact(&mut receipts)?;
    let roots = capture_roots::decode(&receipts, identity_count / CAPTURE_ROW_SIZE)?;
    capture_remaining_ms(started, timeout)?;
    drop(receive);
    let captured = NativeCapture {
        attempts: 1,
        bytes,
        identities,
    };
    Ok((captured, roots))
}

fn write_live_snapshot(
    pid: u32,
    studio_title: &str,
    output: &Path,
    service: Option<&str>,
) -> Result<NativeSnapshot> {
    if output.exists() {
        bail!(
            "Refusing to overwrite existing native snapshot {}",
            output.display()
        );
    }
    let started = Instant::now();
    let memory = ProcessMemory::open(pid)?;
    let search = memory.search();
    memory.authorize(NativeOperation::Snapshot, studio_title)?;
    let current_modules = memory.modules()?;
    let studio = current_modules
        .first()
        .context("Studio process has no main module")?;
    let trace_started = Instant::now();
    let trace = serializer_trace(&studio.path)?;
    let task_layout = package_layout(&studio.path)?;
    let trace_ms = trace_started.elapsed().as_secs_f64() * 1000.0;
    verify_loaded_image(&memory, studio, task_layout.image_stamp)?;
    let discover_started = Instant::now();
    let mut data_model = active_data_model(pid, &memory, studio, &task_layout, studio_title)?;
    let task_context = data_model_task_context(&memory, studio, &task_layout, &data_model)?;
    if let Some(service) = service {
        select_service_root(&memory, &mut data_model, service)?;
    }
    let discover_ms = discover_started.elapsed().as_secs_f64() * 1000.0;
    drop(search);
    let helper_started = Instant::now();
    let helper = ensure_helper_loaded(&memory, &current_modules)?;
    let helper_run = helper.export("ReniumRun")?;
    let helper_ms = helper_started.elapsed().as_secs_f64() * 1000.0;
    let temporary = temporary_output_path(output, pid)?;
    let result = (|| -> Result<NativeSnapshot> {
        let mut parameters = build_parameters(
            studio.base,
            trace,
            &data_model,
            &temporary,
            service.is_none(),
        )?;
        put_u64(&mut parameters, PARAM_TASK_CONTEXT, task_context);
        put_u64(
            &mut parameters,
            PARAM_SUBMIT_TASK,
            studio
                .base
                .checked_add(task_layout.tasks.submit)
                .context("Studio snapshot submitter address overflowed")?,
        );
        let mut remote = memory.allocate(parameters.len())?;
        memory.write(remote.address, &parameters)?;
        let invoke_started = Instant::now();
        let exit_code = remote.run(helper_run, REMOTE_TIMEOUT)?;
        let invoke_ms = invoke_started.elapsed().as_secs_f64() * 1000.0;
        memory.read(remote.address, &mut parameters)?;
        let status = read_u32(&parameters, PARAM_STATUS)?;
        if exit_code != 0 || status != 4 {
            let error = error_text(&parameters);
            bail!(
                "Studio native serializer failed with status 0x{status:X}, exit 0x{exit_code:X}: {error}"
            );
        }
        let output_size = read_u64(&parameters, PARAM_OUTPUT_SIZE)?;
        let expected_roots = NativeSnapshotRoots {
            exact_service: service,
            containing_service: None,
        };
        let (instance_count, validate_ms) =
            finalize_native_snapshot(&temporary, output, output_size, expected_roots)?;
        Ok(NativeSnapshot {
            instance_count,
            output_size,
            trace_ms,
            discover_ms,
            helper_ms,
            invoke_ms,
            validate_ms,
            context_ms: read_u64(&parameters, PARAM_CONTEXT_MICROS)? as f64 / 1000.0,
            collect_ms: read_u64(&parameters, PARAM_COLLECT_MICROS)? as f64 / 1000.0,
            serialize_ms: read_u64(&parameters, PARAM_SERIALIZE_MICROS)? as f64 / 1000.0,
            write_ms: read_u64(&parameters, PARAM_WRITE_MICROS)? as f64 / 1000.0,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub fn write_live_place(pid: u32, studio_title: &str, output: &Path) -> Result<NativeSnapshot> {
    write_live_snapshot(pid, studio_title, output, None)
}

pub fn write_live_service(
    pid: u32,
    studio_title: &str,
    service: &str,
    output: &Path,
) -> Result<NativeSnapshot> {
    write_live_snapshot(pid, studio_title, output, Some(service))
}

#[cfg(test)]
mod capture_contract_tests {
    use super::*;

    fn select_capture_roots(
        roots: &[(SharedEntry, String)],
        services: &[String],
    ) -> Result<Vec<SharedEntry>> {
        super::select_capture_roots(services, |service| {
            (roots.iter().filter(|(_, class)| class == service))
                .map(|(root, _)| *root)
                .collect()
        })
    }

    #[test]
    fn capture_selection_preserves_requested_class_order_and_rejects_ambiguity() {
        let roots = vec![
            (
                SharedEntry {
                    instance: 10,
                    owner: 20,
                },
                "Workspace".into(),
            ),
            (
                SharedEntry {
                    instance: 30,
                    owner: 40,
                },
                "Lighting".into(),
            ),
        ];
        let requested = ["Lighting".into(), "Workspace".into()];
        let selected = select_capture_roots(&roots, &requested).unwrap();
        assert_eq!(
            selected.iter().map(|r| r.instance).collect::<Vec<_>>(),
            [30, 10]
        );
        for names in [
            vec![],
            vec!["Missing".into()],
            vec!["Workspace".into(), "Workspace".into()],
        ] {
            assert!(select_capture_roots(&roots, &names).is_err());
        }
        let mut ambiguous = roots.clone();
        ambiguous.push((
            SharedEntry {
                instance: 50,
                owner: 60,
            },
            "Workspace".into(),
        ));
        assert!(select_capture_roots(&ambiguous, &requested).is_err());
        ambiguous[2].1 = "Folder".into();
        assert!(select_capture_roots(&ambiguous, &requested).is_ok());
        ambiguous[1].0.instance = 10;
        assert!(select_capture_roots(&ambiguous, &requested).is_err());
    }

    #[test]
    fn capture_transport_rejects_truncation_oversize_and_partial_identity_rows() {
        let mut params = vec![0; CAPTURE_HEADER_SIZE];
        put_u32(&mut params, 0, CAPTURE_HEADER_MAGIC);
        put_u32(&mut params, 4, SERIALIZER_VERSION);
        put_u32(&mut params, 8, 4);
        put_u64(&mut params, 16, 128);
        put_u64(&mut params, 24, 3 * CAPTURE_ROW_SIZE);
        let total = (CAPTURE_HEADER_SIZE + 128 + 3 * CAPTURE_ROW_SIZE) as u64;
        assert_eq!(capture_lengths(&params, 2, total).unwrap(), (128, 216));
        assert!(capture_lengths(&params, 4, total).is_err());
        assert!(capture_lengths(&params, 2, total - 1).is_err());
        assert!(capture_lengths(&params, 2, total + 1).is_err());
        assert!(capture_lengths(&params[..CAPTURE_HEADER_SIZE - 1], 2, total).is_err());
        put_u32(&mut params, 4, 1);
        assert!(capture_lengths(&params, 2, total).is_err());
        put_u32(&mut params, 4, SERIALIZER_VERSION);
        put_u32(&mut params, 8, 0xE00A);
        params[64..71].copy_from_slice(b"expired");
        assert!(
            capture_lengths(&params, 2, total)
                .unwrap_err()
                .to_string()
                .contains("expired")
        );
        put_u32(&mut params, 8, 4);
        put_u64(&mut params, 24, 215);
        assert!(capture_lengths(&params, 2, total - 1).is_err());
        assert!(capture_remaining_ms(Instant::now(), Duration::ZERO).is_err());
    }
}
