use super::probes::NativeOperation;
#[path = "windows_task_abi.rs"]
mod task_abi;
#[path = "windows_task_context.rs"]
mod task_context;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use task_context::*;
#[path = "windows_capture_roots.rs"]
mod capture_roots;
#[allow(unused_imports)]
pub(crate) use capture_roots::{
    NativeCaptureRoot, NativeCaptureRootResult, capture_live_instances,
};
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
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use memchr::memmem;
#[path = "windows_audio.rs"]
mod audio;
#[path = "windows_fps.rs"]
mod fps;
#[path = "windows_gamepad.rs"]
mod gamepad;
#[path = "windows_image.rs"]
mod image;
#[path = "windows_import.rs"]
mod import;
#[path = "windows_loader.rs"]
mod loader;
use image::ImageView;
#[path = "windows_layout.rs"]
mod layout;
#[path = "windows_observation.rs"]
mod observation;
#[path = "windows_package_notice.rs"]
mod package_notice;
#[path = "windows_properties.rs"]
mod properties;
#[path = "windows_publish_as.rs"]
mod publish_as;
#[path = "windows_saves.rs"]
mod saves;
#[path = "windows_undo_selection.rs"]
mod undo_selection;
pub(crate) use audio::{AudioOutputGate, AudioPacket, AudioSampleFormat, AudioTap};
pub(crate) use fps::{FpsController, helper_loaded as fps_helper_loaded};
pub(crate) use gamepad::{
    GamepadAction, GamepadInitialState, GamepadSessionReady, GamepadStateReport, NativeInput,
    VIRTUAL_DEVICE_ID, connect_gamepad_session, disconnect_gamepad_runtimes,
    execute_gamepad_actions, has_live_gamepad_session, open_native_input, prune_gamepad_sessions,
    release_gamepad_inputs, release_native_inputs, send_native_input, set_gamepad_connected,
    set_gamepad_slot,
};
pub(crate) use import::{CREATED_ROW, read_service_payload};
pub(crate) use layout::keep_layout;
pub(crate) use observation::{AttributeGuard, begin_attribute_guard, begin_attribute_relay};
pub(crate) use package_notice::suppress_package_notices;
pub(crate) use publish_as::prepare_publish_as;
pub(crate) use saves::{restore_saves, separate_saves, separate_saves_port};
pub(crate) use undo_selection::keep_selection_across_undo;
#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
pub(crate) use properties::{
    NativeProperty, NativePropertyBatch, NativePropertyPath, NativeTerrain, observe_terrain,
    prepare_property, prepare_terrain, read_property, register_history, studio_post,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
    TH32CS_SNAPMODULE32,
};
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
const CAPTURE_MAX_BYTES: usize = 512 * 1024 * 1024;
const CAPTURE_MAX_ROWS: usize = 2_000_000;
const CAPTURE_ROW_SIZE: usize = 72;
const MAX_ROOTS: usize = 256;
const REMOTE_TIMEOUT: u32 = 20_000;
const PACKAGE_UNMODIFIED_STATE: i64 = u32::MAX as i64;

static TRACES: OnceLock<Mutex<HashMap<PathBuf, CachedTrace>>> = OnceLock::new();
static LAYOUTS: OnceLock<Mutex<HashMap<PathBuf, CachedLayout>>> = OnceLock::new();
static DATA_MODELS: OnceLock<Mutex<HashMap<u32, CachedDataModel>>> = OnceLock::new();
type HelperExports = std::sync::Arc<HashMap<String, usize>>;
static HELPER_EXPORT_RVAS: OnceLock<Mutex<HashMap<u64, HelperExports>>> = OnceLock::new();
static PACKAGE_LAYOUTS: OnceLock<Mutex<HashMap<PathBuf, CachedPackageLayout>>> = OnceLock::new();
struct CachedTrace {
    len: u64,
    modified: Option<SystemTime>,
    trace: SerializerTrace,
}
struct CachedLayout {
    len: u64,
    modified: Option<SystemTime>,
    data: PeSection,
    trace: SerializerTrace,
    image_stamp: [u32; 3],
}
struct CachedPackageLayout {
    len: u64,
    modified: Option<SystemTime>,
    layout: PackageLayout,
}
#[derive(Clone)]
struct CachedDataModel {
    title: String,
    outer: usize,
    owner: usize,
    layout: InstanceLayout,
}

#[derive(Clone, Copy)]
struct SerializerTrace {
    serializer: usize,
    context_builder: usize,
    context_destroy: usize,
    root_collector: usize,
    deallocator: usize,
}

#[derive(Clone)]
struct PackageLayout {
    data: PeSection,
    rdata: Option<PeSection>,
    text: PeSection,
    submit_task: usize,
    data_model_vtable: Option<usize>,
    image_stamp: [u32; 3],
    function_ranges: std::sync::Arc<[(usize, usize)]>,
}

#[derive(Clone, Copy)]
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

struct ActiveDataModel {
    outer: usize,
    owner: usize,
    roots: Vec<SharedEntry>,
    layout: InstanceLayout,
}

struct ProcessMemory {
    handle: HANDLE,
    pid: u32,
    start_identity: Option<String>,
    verified: Cell<bool>,
    task_abi: Cell<Option<u32>>,
}

const NATIVE_WRITES_DISABLED: &str =
    "Native operation has no successful read-only compatibility probe";

impl ProcessMemory {
    fn open(pid: u32) -> Result<Self> {
        Self::open_with_access(pid, 0)
    }

    fn open_for_windows_audio(pid: u32) -> Result<Self> {
        let memory = Self::open_with_access(pid, 0)?;
        memory.authorize(NativeOperation::AudioGate, "")?;
        Ok(memory)
    }

    fn open_for_windows_fps(pid: u32) -> Result<Self> {
        let memory = Self::open_with_access(pid, 0)?;
        memory.authorize(NativeOperation::FpsUnlock, "")?;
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
        })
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
        let result = probes::check(self, self.pid, title, operation).and_then(|report| {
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
        })
    }

    fn read(&self, address: usize, output: &mut [u8]) -> Result<()> {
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
struct ModuleEntry {
    base: usize,
    size: usize,
    name: String,
    path: PathBuf,
}

#[derive(Clone, Copy)]
struct PeSection {
    name: [u8; 8],
    virtual_size: usize,
    virtual_address: usize,
    raw_size: usize,
    raw_offset: usize,
    characteristics: u32,
}

struct PeImage<'a> {
    bytes: &'a [u8],
    image_base: usize,
    sections: Vec<PeSection>,
    image_stamp: [u32; 3],
}

impl<'a> PeImage<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self> {
        if bytes.len() < 0x40 {
            bail!("Studio executable is too small");
        }
        let pe_offset = read_u32(bytes, 0x3c)? as usize;
        if read_u32(bytes, pe_offset)? != 0x4550 {
            bail!("Studio executable is not PE");
        }
        let section_count = read_u16(bytes, pe_offset + 6)? as usize;
        let optional_size = read_u16(bytes, pe_offset + 20)? as usize;
        let optional_offset = pe_offset + 24;
        if optional_size < 68 {
            bail!("Studio executable optional header is truncated");
        }
        if read_u16(bytes, optional_offset)? != 0x20b {
            bail!("Studio executable is not PE32+");
        }
        let image_base = read_u64(bytes, optional_offset + 24)? as usize;
        let section_offset = optional_offset + optional_size;
        slice(
            bytes,
            section_offset,
            section_count
                .checked_mul(40)
                .context("Studio section table overflowed")?,
        )?;
        let mut sections = Vec::with_capacity(section_count);
        for index in 0..section_count {
            let offset = section_offset + index * 40;
            let mut name = [0; 8];
            name.copy_from_slice(slice(bytes, offset, 8)?);
            sections.push(PeSection {
                name,
                virtual_size: read_u32(bytes, offset + 8)? as usize,
                virtual_address: read_u32(bytes, offset + 12)? as usize,
                raw_size: read_u32(bytes, offset + 16)? as usize,
                raw_offset: read_u32(bytes, offset + 20)? as usize,
                characteristics: read_u32(bytes, offset + 36)?,
            });
        }
        for section in &sections {
            slice(bytes, section.raw_offset, section.raw_size)?;
        }
        Ok(Self {
            bytes,
            image_base,
            sections,
            image_stamp: [
                read_u32(bytes, pe_offset + 8)?,
                read_u32(bytes, optional_offset + 56)?,
                read_u32(bytes, optional_offset + 64)?,
            ],
        })
    }

    fn section(&self, name: &[u8]) -> Result<PeSection> {
        self.sections
            .iter()
            .copied()
            .find(|section| {
                let end = section
                    .name
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(section.name.len());
                &section.name[..end] == name
            })
            .with_context(|| {
                format!(
                    "Studio executable is missing {}",
                    String::from_utf8_lossy(name)
                )
            })
    }

    fn offset_to_rva(&self, offset: usize) -> Result<usize> {
        for section in &self.sections {
            if offset >= section.raw_offset && offset < section.raw_offset + section.raw_size {
                return Ok(section.virtual_address + offset - section.raw_offset);
            }
        }
        bail!("Studio file offset 0x{offset:X} is not mapped")
    }

    fn rva_to_offset(&self, rva: usize) -> Result<usize> {
        for section in &self.sections {
            if rva >= section.virtual_address && rva < section.virtual_address + section.raw_size {
                return Ok(section.raw_offset + rva - section.virtual_address);
            }
        }
        bail!("Studio RVA 0x{rva:X} is not mapped")
    }

    fn call_target(&self, offset: usize) -> Result<usize> {
        if self.bytes.get(offset) != Some(&0xE8) {
            bail!("Expected a direct Studio call at file offset 0x{offset:X}");
        }
        let displacement = read_i32(self.bytes, offset + 1)? as isize;
        let source = self.offset_to_rva(offset + 5)? as isize;
        let target = source
            .checked_add(displacement)
            .context("Studio call target overflowed")?;
        let target = usize::try_from(target).context("Studio call target was negative")?;
        self.require_executable_rva(target)?;
        Ok(target)
    }

    fn require_executable_rva(&self, rva: usize) -> Result<()> {
        if !self.sections.iter().any(|section| {
            section.characteristics & 0x2000_0000 != 0
                && rva
                    .checked_sub(section.virtual_address)
                    .is_some_and(|offset| offset < section.raw_size)
        }) {
            bail!("Studio function target 0x{rva:X} is outside executable code");
        }
        Ok(())
    }

    fn function_end(&self, offset: usize) -> Result<usize> {
        self.function_bounds(offset).map(|(_, end)| end)
    }

    fn function_bounds(&self, offset: usize) -> Result<(usize, usize)> {
        let target = self.offset_to_rva(offset)?;
        let table = self.section(b".pdata")?;
        let (mut low, mut high) = (0, table.raw_size / 12);
        while low < high {
            let middle = low + (high - low) / 2;
            let entry = table.raw_offset + middle * 12;
            let begin = read_u32(self.bytes, entry)? as usize;
            let end = read_u32(self.bytes, entry + 4)? as usize;
            if target < begin {
                high = middle;
            } else if target >= end {
                low = middle + 1;
            } else {
                return Ok((self.rva_to_offset(begin)?, self.rva_to_offset(end - 1)? + 1));
            }
        }
        bail!("Studio call site has no x64 unwind function boundary")
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(slice(bytes, offset, 2)?.try_into()?))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(slice(bytes, offset, 4)?.try_into()?))
}

fn read_i32(bytes: &[u8], offset: usize) -> Result<i32> {
    Ok(i32::from_le_bytes(slice(bytes, offset, 4)?.try_into()?))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(slice(bytes, offset, 8)?.try_into()?))
}

fn slice(bytes: &[u8], offset: usize, size: usize) -> Result<&[u8]> {
    bytes
        .get(offset..offset.saturating_add(size))
        .context("Studio executable structure is truncated")
}

fn pattern_matches<'a>(
    bytes: &'a [u8],
    pattern: &'a [u8],
    start: usize,
    end: usize,
) -> impl Iterator<Item = usize> + 'a {
    let range = if pattern.is_empty() || end < start || end - start < pattern.len() {
        &bytes[0..0]
    } else {
        bytes.get(start..end).unwrap_or(&[])
    };
    let finder = memmem::Finder::new(pattern);
    let mut cursor = 0;
    std::iter::from_fn(move || {
        if pattern.is_empty() {
            return None;
        }
        let offset = cursor + finder.find(range.get(cursor..)?)?;
        cursor = offset + 1;
        Some(start + offset)
    })
}

fn unique_match(matches: impl Iterator<Item = usize>) -> (Option<usize>, usize) {
    matches.take(2).fold((None, 0), |(first, count), offset| {
        (first.or(Some(offset)), count + 1)
    })
}

fn trace_serializer(path: &Path, bytes: &[u8]) -> Result<SerializerTrace> {
    let metadata =
        fs::metadata(path).with_context(|| format!("Could not inspect {}", path.display()))?;
    let modified = metadata.modified().ok();
    let cache = TRACES.get_or_init(|| Mutex::new(HashMap::new()));
    let cached = cache
        .lock_recover()
        .get(path)
        .filter(|cached| cached.len == metadata.len() && cached.modified == modified)
        .map(|cached| cached.trace);
    if let Some(trace) = cached {
        return Ok(trace);
    }

    let image = PeImage::parse(bytes)?;
    let text = image.section(b".text")?;
    let start = text.raw_offset;
    let end = start + text.raw_size;
    // Match the calling convention, not the compiler's register allocation or
    // stack locations. Relationships between operands are checked below.
    let signature = masked(
        "4C 89 ?? ?? 49 8B ?? 48 8D 4D ?? E8 ?? ?? ?? ?? 48 8B D3 48 8D 8D ?? ?? ?? ?? E8 ?? ?? ?? ?? 90 \
         4C 89 ?? 24 38 4C 89 ?? 24 30 48 8D 45 ?? 48 89 44 24 28 44 89 ?? 24 20 \
         4C 8D 8D ?? ?? ?? ?? 4D 8B ?? 48 8D 55 ?? 48 8D 8D ?? ?? ?? ?? E8 ?? ?? ?? ??",
    )?;
    let (mut sequence, mut sequence_count) = unique_match(
        find_masked_where(bytes, &signature, start, end, |sequence| {
            let b = &bytes[*sequence..*sequence + signature.len()];
            serializer_operands_consistent(b)
        })
        .into_iter(),
    );
    if sequence_count != 1 {
        let mut patched_sig = crate::studio::native::patches::installed_patch_for_executable(path)
            .and_then(|entry| entry.windows_x64)
            .and_then(|win| win.locators.serializer_signature);
        if patched_sig.is_none()
            && crate::studio::native::patches::maybe_auto_fetch_for_executable(path)
        {
            patched_sig = crate::studio::native::patches::installed_patch_for_executable(path)
                .and_then(|entry| entry.windows_x64)
                .and_then(|win| win.locators.serializer_signature);
        }
        if let Some(raw_sig) = patched_sig
            && let Ok(override_sig) = masked(&raw_sig)
        {
            let found = unique_match(
                find_masked_where(bytes, &override_sig, start, end, |seq| {
                    let b = &bytes[*seq..*seq + override_sig.len()];
                    b.len() >= 82 && serializer_operands_consistent(b)
                })
                .into_iter(),
            );
            sequence = found.0;
            sequence_count = found.1;
        }
    }
    if sequence_count != 1 {
        bail!(
            "Studio serializer signature matched {} locations",
            sequence_count
        );
    }
    let sequence = sequence.expect("serializer signature count was validated");
    let root_collector = image.call_target(sequence + 11)?;
    let context_builder = image.call_target(sequence + 26)?;
    let wrapper = image.call_target(sequence + 77)?;
    let context_offset = read_i32(bytes, sequence + 22)?;
    let result_offset = read_i32(bytes, sequence + 73)?;
    let mut destroy_pattern = hex("C6850000000000488D8D00000000E8")?;
    destroy_pattern[2..6].copy_from_slice(
        &result_offset
            .checked_add(8)
            .context("Studio result offset overflowed")?
            .to_le_bytes(),
    );
    destroy_pattern[10..14].copy_from_slice(&context_offset.to_le_bytes());
    let (destroy_match, destroy_count) = unique_match(pattern_matches(
        bytes,
        &destroy_pattern,
        sequence,
        image.function_end(sequence)?,
    ));
    if destroy_count != 1 {
        bail!(
            "Studio context cleanup signature matched {} locations",
            destroy_count
        );
    }
    let destroy_match = destroy_match.expect("cleanup signature count was validated");
    let context_destroy = image.call_target(destroy_match + 14)?;
    let mut deallocator_suffix = hex("0F57C0F30F7F4588")?;
    deallocator_suffix[7] = bytes[sequence + 10];
    let (deallocator_call, deallocator_count) = unique_match(
        (destroy_match + destroy_pattern.len()
            ..(destroy_match + destroy_pattern.len() + 0x100).min(bytes.len()))
            .filter(|offset| {
                bytes.get(*offset) == Some(&0xE8)
                    && slice(bytes, offset + 5, deallocator_suffix.len())
                        .is_ok_and(|value| value == deallocator_suffix)
            }),
    );
    if deallocator_count != 1 {
        bail!(
            "Studio deallocator signature matched {} locations",
            deallocator_count
        );
    }
    let deallocator =
        image.call_target(deallocator_call.expect("deallocator signature count was validated"))?;
    let serializer = serializer_implementation(&image, wrapper)?;
    let trace = SerializerTrace {
        serializer,
        context_builder,
        context_destroy,
        root_collector,
        deallocator,
    };
    cache.lock_recover().insert(
        path.to_path_buf(),
        CachedTrace {
            len: metadata.len(),
            modified,
            trace,
        },
    );
    Ok(trace)
}

fn decoded_function(image: &PeImage<'_>, rva: usize) -> Result<Vec<iced_x86::Instruction>> {
    let offset = image.rva_to_offset(rva)?;
    let end = image.function_end(offset)?;
    Ok(iced_x86::Decoder::with_ip(
        64,
        &image.bytes[offset..end],
        rva as u64,
        iced_x86::DecoderOptions::NONE,
    )
    .into_iter()
    .collect())
}

fn direct_calls(image: &PeImage<'_>, rva: usize) -> Result<Vec<usize>> {
    decoded_function(image, rva)?
        .into_iter()
        .filter(|i| {
            i.mnemonic() == iced_x86::Mnemonic::Call
                && i.op0_kind() == iced_x86::OpKind::NearBranch64
        })
        .map(|i| {
            let target = i.near_branch_target() as usize;
            image.require_executable_rva(target)?;
            Ok(target)
        })
        .collect()
}

fn serializer_implementation(image: &PeImage<'_>, wrapper: usize) -> Result<usize> {
    let stream_write = serializer_stream_write(image)?;
    let mut candidates = HashSet::new();
    for callee in direct_calls(image, wrapper)? {
        for callback in serializer_callback_methods(image, callee)? {
            if let Some(target) = serializer_callback_target(image, callback)
                && serializer_stream_contract(image, target, stream_write)?
            {
                candidates.insert(target);
            }
        }
    }
    anyhow::ensure!(
        candidates.len() == 1,
        "Studio serializer wrapper resolved {} implementations",
        candidates.len()
    );
    Ok(*candidates.iter().next().unwrap())
}

fn serializer_callback_methods(image: &PeImage<'_>, wrapper: usize) -> Result<HashSet<usize>> {
    let mut candidates = HashSet::new();
    for instruction in decoded_function(image, wrapper)? {
        if instruction.mnemonic() != iced_x86::Mnemonic::Lea
            || !instruction.is_ip_rel_memory_operand()
        {
            continue;
        }
        let Ok(table) = image.rva_to_offset(instruction.ip_rel_memory_address() as usize) else {
            continue;
        };
        // Follow the referenced callable table, independent of its method slots
        // or the compiler's wrapper prologue. In 0.745 the std::function vtable
        // became a table with both ostream and string-buffer invoke methods.
        for slot in (0..128).step_by(8) {
            let Ok(address) = read_u64(image.bytes, table + slot) else {
                break;
            };
            let Some(rva) = (address as usize).checked_sub(image.image_base) else {
                break;
            };
            if image.require_executable_rva(rva).is_err() {
                break;
            }
            candidates.insert(rva);
        }
    }
    Ok(candidates)
}

fn serializer_callback_target(image: &PeImage<'_>, callback: usize) -> Option<usize> {
    use iced_x86::{Mnemonic, OpKind, Register};
    #[derive(Clone, Copy, Eq, PartialEq)]
    enum Value {
        Capture(u64, usize),
        Zero,
        StackPtr(i64),
    }
    #[derive(Clone, Copy, Eq, PartialEq)]
    enum StackArg {
        Capture(u64, usize),
        Zero,
    }
    // Track the captured fields forwarded to the helper's serializer ABI.
    // Field positions are relative to the first capture: a callable may have a
    // vptr header (0.744), no header (0.745), address outgoing slots via an
    // entry-RSP alias register, or pass a second trailing null argument (0.750).
    let mut registers = HashMap::new();
    let mut stack = HashMap::new();
    let mut frame = None;
    let mut rsp_delta = 0i64;
    for i in decoded_function(image, callback).ok()? {
        match i.mnemonic() {
            Mnemonic::Sub
                if i.op0_register() == Register::RSP
                    && matches!(
                        i.op1_kind(),
                        OpKind::Immediate8to64 | OpKind::Immediate32to64
                    )
                    && frame.is_none() =>
            {
                let size = i.immediate(1);
                rsp_delta = rsp_delta.checked_sub(i64::try_from(size).ok()?)?;
                frame = Some(size);
            }
            Mnemonic::Mov
                if i.op0_kind() == OpKind::Register
                    && i.op1_kind() == OpKind::Register
                    && i.op1_register() == Register::RSP
                    && i.op0_register() != Register::RSP =>
            {
                registers.insert(i.op0_register().full_register(), Value::StackPtr(rsp_delta));
            }
            // An 8- or 16-bit xor leaves the upper bits of the register as they were.
            Mnemonic::Xor
                if i.op0_kind() == OpKind::Register
                    && i.op1_kind() == OpKind::Register
                    && i.op0_register() == i.op1_register()
                    && i.op0_register().size() >= 4 =>
            {
                registers.insert(i.op0_register().full_register(), Value::Zero);
            }
            Mnemonic::Mov
                if i.op0_kind() == OpKind::Register
                    && matches!(
                        i.op1_kind(),
                        OpKind::Immediate32 | OpKind::Immediate32to64 | OpKind::Immediate64
                    )
                    && i.immediate(1) == 0 =>
            {
                registers.insert(i.op0_register().full_register(), Value::Zero);
            }
            Mnemonic::Mov
                if i.op0_kind() == OpKind::Register
                    && i.op1_kind() == OpKind::Memory
                    && i.memory_base() == Register::RCX
                    && i.memory_index() == Register::None
                    && !registers.contains_key(&Register::RCX) =>
            {
                registers.insert(
                    i.op0_register().full_register(),
                    Value::Capture(i.memory_displacement64(), i.memory_size().size()),
                );
            }
            Mnemonic::Mov
                if i.op0_kind() == OpKind::Memory && i.memory_index() == Register::None =>
            {
                let base_delta = if i.memory_base() == Register::RSP {
                    rsp_delta
                } else if let Some(&Value::StackPtr(delta)) =
                    registers.get(&i.memory_base().full_register())
                {
                    delta
                } else {
                    return None;
                };
                let slot = u64::try_from(
                    base_delta
                        .checked_sub(rsp_delta)?
                        .checked_add(i.memory_displacement64() as i64)?,
                )
                .ok()?;
                let value = match i.op1_kind() {
                    OpKind::Register => match *registers.get(&i.op1_register().full_register())? {
                        Value::Capture(offset, size) if size == i.memory_size().size() => {
                            StackArg::Capture(offset, size)
                        }
                        Value::Zero if i.memory_size().size() == 8 => StackArg::Zero,
                        _ => return None,
                    },
                    OpKind::Immediate32to64
                        if i.immediate32to64() == 0 && i.memory_size().size() == 8 =>
                    {
                        StackArg::Zero
                    }
                    _ => return None,
                };
                stack.insert(slot, value);
            }
            Mnemonic::Call if i.op0_kind() == OpKind::NearBranch64 => {
                let Some(&Value::Capture(base, width)) = registers.get(&Register::RCX) else {
                    return None;
                };
                base.checked_add(0x48)?;
                let register_args = [Register::RCX, Register::RDX, Register::R8, Register::R9];
                let valid_registers = register_args.iter().enumerate().all(|(n, reg)| {
                    registers.get(reg) == Some(&Value::Capture(base + n as u64 * 8, 8))
                });
                let valid_stack = (0..6).all(|n| {
                    stack.get(&(0x20 + n * 8))
                        == Some(&StackArg::Capture(
                            base + 0x20 + n * 8,
                            if n == 0 { 4 } else { 8 },
                        ))
                });
                let trailing_zeros = match (stack.len(), stack.get(&0x50), stack.get(&0x58)) {
                    (7, Some(&StackArg::Zero), None) => Some(0x58u64),
                    (8, Some(&StackArg::Zero), Some(&StackArg::Zero)) => Some(0x60u64),
                    _ => None,
                };
                let target = i.near_branch_target() as usize;
                return (width == 8
                    && trailing_zeros.is_some_and(|min_frame| {
                        frame.is_some_and(|size| size >= min_frame && size % 16 == 8)
                    })
                    && valid_registers
                    && valid_stack
                    && image.require_executable_rva(target).is_ok())
                .then_some(target);
            }
            Mnemonic::Nop => {}
            _ => return None,
        }
    }
    None
}

fn serializer_stream_write(image: &PeImage<'_>) -> Result<usize> {
    const WRITE: &str = "?write@?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV12@PEBD_J@Z";
    // The on-disk IAT contains import-by-name RVAs, not loaded function pointers.
    let (rva, size) = probes::directory(image, 12)?;
    let table = image.rva_to_offset(rva)?;
    let mut slots = Vec::new();
    for slot in (0..size).step_by(8) {
        let name = read_u64(image.bytes, table + slot)?;
        if name != 0
            && name < u32::MAX as u64
            && probes::image_string(image, name as usize + 2).ok() == Some(WRITE)
        {
            slots.push(rva + slot);
        }
    }
    anyhow::ensure!(
        slots.len() == 1,
        "Studio ostream write import is not unique"
    );
    Ok(slots[0])
}

fn serializer_stream_contract(
    image: &PeImage<'_>,
    target: usize,
    stream_write: usize,
) -> Result<bool> {
    use iced_x86::{Mnemonic, OpKind};
    let mut header = false;
    let mut writes_stream = false;
    let mut chunks = HashSet::new();
    for i in decoded_function(image, target)? {
        header |= i.mnemonic() == Mnemonic::Mov
            && i.op1_kind() == OpKind::Immediate64
            && i.immediate64() == u64::from_le_bytes(*b"<roblox!");
        writes_stream |= i.mnemonic() == Mnemonic::Call
            && i.is_ip_rel_memory_operand()
            && i.ip_rel_memory_address() as usize == stream_write;
        if i.mnemonic() == Mnemonic::Lea
            && i.is_ip_rel_memory_operand()
            && let Ok(name) = probes::image_string(image, i.ip_rel_memory_address() as usize)
            && matches!(name, "INST" | "PROP" | "PRNT" | "END")
        {
            chunks.insert(name);
        }
    }
    // Both 0.745 invoke methods write binary chunks. Only this one accepts the
    // std::ostream supplied by Renium's helper; the string-buffer ABI is unsafe.
    Ok(header && writes_stream && chunks.len() == 4)
}

fn serializer_operands_consistent(b: &[u8]) -> bool {
    let zero_register = (b[2] >> 3) & 7;
    b[2] & 0xc7 == 0x45
        && [b[34], b[39], b[53]]
            .iter()
            .all(|operand| *operand == (0x44 | (zero_register << 3)))
        && b[6] & 0xf8 == 0x10
        && b[65] == (b[6] & 7)
        && b[3] == b[10].wrapping_add(32)
        && b[45] == b[10]
        && b[22..26] == b[59..63]
        && read_i32(b, 73).ok() == read_i32(b, 22).ok().and_then(|value| value.checked_add(96))
}

fn studio_layout(path: &Path) -> Result<(PeSection, SerializerTrace, [u32; 3])> {
    let metadata =
        fs::metadata(path).with_context(|| format!("Could not inspect {}", path.display()))?;
    let modified = metadata.modified().ok();
    let cache = LAYOUTS.get_or_init(|| Mutex::new(HashMap::new()));
    let cached = cache
        .lock_recover()
        .get(path)
        .filter(|cached| cached.len == metadata.len() && cached.modified == modified)
        .map(|cached| (cached.data, cached.trace, cached.image_stamp));
    if let Some(layout) = cached {
        return Ok(layout);
    }
    let mapped =
        ImageView::open(path).with_context(|| format!("Could not read {}", path.display()))?;
    let executable = mapped.bytes();
    let image = PeImage::parse(executable)?;
    let data = image.section(b".data")?;
    let trace = trace_serializer(path, executable)?;
    cache.lock_recover().insert(
        path.to_path_buf(),
        CachedLayout {
            len: metadata.len(),
            modified,
            data,
            trace,
            image_stamp: image.image_stamp,
        },
    );
    Ok((data, trace, image.image_stamp))
}

fn hex(value: &str) -> Result<Vec<u8>> {
    if !value.len().is_multiple_of(2) {
        bail!("Invalid byte pattern");
    }
    (0..value.len())
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&value[index..index + 2], 16).context("Invalid byte pattern")
        })
        .collect()
}

fn masked(value: &str) -> Result<Vec<Option<u8>>> {
    value
        .split_ascii_whitespace()
        .map(|token| {
            if token == "??" {
                Ok(None)
            } else {
                u8::from_str_radix(token, 16)
                    .map(Some)
                    .context("Invalid masked byte pattern")
            }
        })
        .collect()
}

fn find_masked_where(
    bytes: &[u8],
    pattern: &[Option<u8>],
    start: usize,
    end: usize,
    accept: impl FnMut(&usize) -> bool,
) -> Vec<usize> {
    if pattern.is_empty() || end < start || end > bytes.len() || end - start < pattern.len() {
        return Vec::new();
    }
    // A long literal run is much more selective than the common first opcode.
    let (mut anchor_index, mut anchor_len, mut run_start) = (0, 0, 0);
    for (index, byte) in pattern.iter().enumerate() {
        if byte.is_none() {
            run_start = index + 1;
        } else if index + 1 - run_start > anchor_len {
            anchor_index = run_start;
            anchor_len = index + 1 - run_start;
        }
    }
    if anchor_len == 0 {
        return Vec::new();
    }
    let anchor = pattern[anchor_index..anchor_index + anchor_len]
        .iter()
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    pattern_matches(bytes, &anchor, start + anchor_index, end)
        .filter_map(|matched| {
            matched
                .checked_sub(anchor_index)
                .filter(|offset| *offset + pattern.len() <= end)
        })
        .filter(|offset| {
            pattern.iter().enumerate().all(|(index, expected)| {
                expected.is_none_or(|expected| bytes[offset + index] == expected)
            })
        })
        .filter(accept)
        .take(2) // Two candidates are already an unsupported, ambiguous layout.
        .collect()
}

fn is_submit_task_candidate(image: &PeImage<'_>, rva: usize) -> bool {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic};
    let Ok(offset) = image.rva_to_offset(rva) else {
        return false;
    };
    let Ok((begin, end)) = image.function_bounds(offset) else {
        return false;
    };
    if begin != offset {
        return false;
    }
    let code = &image.bytes[begin..end];
    let Some((field, slot)) = task_abi::submit_fields(code, rva as u64) else {
        return false;
    };
    if field == 0 || field > 512 || field % 8 != 0 || slot >= 512 || slot % 8 != 0 {
        return false;
    }
    Decoder::with_ip(64, code, rva as u64, DecoderOptions::NONE)
        .into_iter()
        .any(|i| i.has_lock_prefix() && matches!(i.mnemonic(), Mnemonic::Inc | Mnemonic::Xadd))
}

fn find_rip_lea_references(
    executable: &[u8],
    image: &PeImage<'_>,
    target_rva: usize,
) -> Vec<usize> {
    let Ok(text) = image.section(b".text") else {
        return Vec::new();
    };
    let start = text.raw_offset;
    let end = start + text.raw_size;
    let mut refs = Vec::new();
    for offset in pattern_matches(executable, &[0x8D], start + 1, end.saturating_sub(5)) {
        let rex = executable[offset - 1];
        let modrm = executable[offset + 1];
        if (rex == 0x48 || rex == 0x4C)
            && (modrm & 0xC7) == 0x05
            && let Ok(disp) = read_i32(executable, offset + 2)
            && let Ok(next_rva) = image.offset_to_rva(offset + 6)
            && next_rva.checked_add_signed(disp as isize) == Some(target_rva)
        {
            refs.push(offset - 1);
        }
    }
    refs
}

fn submit_task_from_anchor_list(
    executable: &[u8],
    image: &PeImage<'_>,
    anchors: &[&[u8]],
) -> Result<Option<usize>> {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind};
    let Ok(rdata) = image.section(b".rdata") else {
        return Ok(None);
    };
    let mut candidates = HashSet::new();
    for anchor in anchors {
        for str_off in pattern_matches(
            executable,
            anchor,
            rdata.raw_offset,
            rdata.raw_offset + rdata.raw_size,
        ) {
            let Ok(str_rva) = image.offset_to_rva(str_off) else {
                continue;
            };
            for xref in find_rip_lea_references(executable, image, str_rva) {
                let Ok((begin, _)) = image.function_bounds(xref) else {
                    continue;
                };
                let Ok(begin_rva) = image.offset_to_rva(begin) else {
                    continue;
                };
                for i in Decoder::with_ip(
                    64,
                    &executable[begin..xref],
                    begin_rva as u64,
                    DecoderOptions::NONE,
                ) {
                    if i.mnemonic() == Mnemonic::Call && i.op0_kind() == OpKind::NearBranch64 {
                        let target = i.near_branch_target() as usize;
                        if is_submit_task_candidate(image, target) {
                            candidates.insert(target);
                        }
                    }
                }
            }
        }
    }
    if candidates.len() > 1 {
        bail!(
            "Studio DataModel task submitter structural search resolved {} candidates",
            candidates.len()
        );
    }
    Ok(candidates.into_iter().next())
}

fn submit_task_from_anchors(executable: &[u8], image: &PeImage<'_>) -> Result<Option<usize>> {
    const ANCHORS: [&[u8]; 2] = [
        b"[DFLog::RealtimeMedia] Failed to submit {} task\0",
        b"[FLog::AdService] AdService::onServiceProvider - failed to submit gameSettingsChanged task, DataModel is shutting down\0",
    ];
    submit_task_from_anchor_list(executable, image, &ANCHORS)
}

fn submit_task_from_patch(
    path: &Path,
    executable: &[u8],
    image: &PeImage<'_>,
) -> Result<Option<usize>> {
    use sha2::{Digest, Sha256};
    let Some(entry) = crate::studio::native::patches::installed_patch_for_executable(path) else {
        return Ok(None);
    };
    let Some(win) = entry.windows_x64 else {
        return Ok(None);
    };
    if let Some(expected_sha) = win.image_sha256.as_deref() {
        let actual_sha = format!("{:x}", Sha256::digest(executable));
        if !actual_sha.eq_ignore_ascii_case(expected_sha.trim()) {
            return Ok(None);
        }
    }
    if let Some(rva_hex) = win.locators.submit_task_rva.as_deref()
        && let Some(rva) = crate::studio::native::patches::parse_hex_rva(rva_hex)
        && is_submit_task_candidate(image, rva)
    {
        return Ok(Some(rva));
    }
    if !win.locators.submit_task_anchors.is_empty() {
        let nul_anchors: Vec<Vec<u8>> = win
            .locators
            .submit_task_anchors
            .iter()
            .map(|s| {
                let mut bytes = s.as_bytes().to_vec();
                if !bytes.ends_with(&[0]) {
                    bytes.push(0);
                }
                bytes
            })
            .collect();
        let refs: Vec<&[u8]> = nul_anchors.iter().map(Vec::as_slice).collect();
        if let Some(rva) = submit_task_from_anchor_list(executable, image, &refs)? {
            return Ok(Some(rva));
        }
    }
    if let Some(raw_sig) = win.locators.submit_task_signature.as_deref() {
        let sig = masked(raw_sig)?;
        let text = image.section(b".text")?;
        let matches = find_masked_where(
            executable,
            &sig,
            text.raw_offset,
            text.raw_offset + text.raw_size,
            |offset| {
                image
                    .offset_to_rva(*offset)
                    .is_ok_and(|rva| is_submit_task_candidate(image, rva))
            },
        );
        if matches.len() == 1 {
            return Ok(Some(image.offset_to_rva(matches[0])?));
        }
    }
    Ok(None)
}

fn renderer_submit_task_rva_for_path(
    path: &Path,
    executable: &[u8],
    image: &PeImage<'_>,
) -> Result<usize> {
    if let Some(rva) = submit_task_from_patch(path, executable, image)? {
        return Ok(rva);
    }
    match renderer_submit_task_rva(executable, image) {
        Ok(rva) => Ok(rva),
        Err(error) => {
            if crate::studio::native::patches::maybe_auto_fetch_for_executable(path)
                && let Some(rva) = submit_task_from_patch(path, executable, image)?
            {
                return Ok(rva);
            }
            Err(error)
        }
    }
}

fn renderer_submit_task_rva(executable: &[u8], image: &PeImage<'_>) -> Result<usize> {
    if let Some(rva) = submit_task_from_anchors(executable, image)? {
        return Ok(rva);
    }

    let signature = masked(
        "48 89 5C 24 ?? 48 89 74 24 ?? 57 48 83 EC ?? 41 8B F8 48 8B F2 48 8B D9 \
         0F 57 C0 F3 0F 7F 44 24 ?? 4C 8B 49 ?? 4D 85 C9",
    )?;
    let text = image.section(b".text")?;
    let matches = find_masked_where(
        executable,
        &signature,
        text.raw_offset,
        text.raw_offset + text.raw_size,
        |offset| {
            image
                .offset_to_rva(*offset)
                .is_ok_and(|rva| is_submit_task_candidate(image, rva))
        },
    );
    if matches.len() != 1 {
        bail!(
            "Studio DataModel task submitter signature resolved {} candidates",
            matches.len()
        );
    }
    image.offset_to_rva(matches[0])
}

fn package_layout(path: &Path) -> Result<PackageLayout> {
    let metadata =
        fs::metadata(path).with_context(|| format!("Could not inspect {}", path.display()))?;
    let modified = metadata.modified().ok();
    let cache = PACKAGE_LAYOUTS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(layout) = cache
        .lock_recover()
        .get(path)
        .filter(|cached| cached.len == metadata.len() && cached.modified == modified)
        .map(|cached| cached.layout.clone())
    {
        return Ok(layout);
    }
    let mapped =
        ImageView::open(path).with_context(|| format!("Could not read {}", path.display()))?;
    let bytes = mapped.bytes();
    let image = PeImage::parse(bytes)?;
    let layout = PackageLayout {
        data: image.section(b".data")?,
        rdata: image.section(b".rdata").ok(),
        text: image.section(b".text")?,
        submit_task: renderer_submit_task_rva_for_path(path, bytes, &image)?,
        data_model_vtable: undo_selection::descriptor_vtable(&image, b".?AVDataModel@RBX@@\0").ok(),
        image_stamp: image.image_stamp,
        function_ranges: {
            let table = image.section(b".pdata")?;
            (table.raw_offset..table.raw_offset + table.raw_size)
                .step_by(12)
                .map(|offset| {
                    Ok((
                        read_u32(bytes, offset)? as usize,
                        read_u32(bytes, offset + 4)? as usize,
                    ))
                })
                .collect::<Result<Vec<_>>>()?
                .into()
        },
    };
    cache.lock_recover().insert(
        path.to_path_buf(),
        CachedPackageLayout {
            len: metadata.len(),
            modified,
            layout: layout.clone(),
        },
    );
    Ok(layout)
}

fn modules(pid: u32) -> Result<Vec<ModuleEntry>> {
    // A process still loading its modules answers ERROR_BAD_LENGTH; the
    // documented remedy is to take the snapshot again.
    const ERROR_BAD_LENGTH: i32 = 24;
    const ERROR_PARTIAL_COPY: i32 = 299;
    let mut attempt = 0;
    let snapshot = loop {
        let snapshot =
            unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) };
        if snapshot != INVALID_HANDLE_VALUE {
            break snapshot;
        }
        let error = std::io::Error::last_os_error();
        attempt += 1;
        if attempt < 40
            && matches!(
                error.raw_os_error(),
                Some(ERROR_BAD_LENGTH | ERROR_PARTIAL_COPY)
            )
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
            continue;
        }
        bail!("Could not inspect Studio process {pid}: {error}");
    };
    let mut entry: MODULEENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<MODULEENTRY32W>() as u32;
    let mut result = Vec::new();
    let mut ok = unsafe { Module32FirstW(snapshot, &mut entry) };
    while ok != 0 {
        result.push(ModuleEntry {
            base: entry.modBaseAddr as usize,
            size: entry.modBaseSize as usize,
            name: wide_array(&entry.szModule),
            path: PathBuf::from(wide_array(&entry.szExePath)),
        });
        entry.dwSize = size_of::<MODULEENTRY32W>() as u32;
        ok = unsafe { Module32NextW(snapshot, &mut entry) };
    }
    unsafe {
        CloseHandle(snapshot);
    }
    if result.is_empty() {
        bail!("Studio process {pid} has no readable modules");
    }
    Ok(result)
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

fn wide_array(value: &[u16]) -> String {
    let end = value
        .iter()
        .position(|character| *character == 0)
        .unwrap_or(value.len());
    String::from_utf16_lossy(&value[..end])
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

/// Match MSVC RTTI for `BoundFuncDesc` / `BoundYieldFuncDesc` across builds
/// where an extra `std::string` template parameter sits between the flags and
/// arity arguments (introduced in Studio 0.750) and may be backreferenced.
pub(super) fn matches_bound_func_rtti(actual: &str, expected: &str) -> bool {
    if actual == expected {
        return true;
    }
    if !(expected.starts_with(".?AV?$BoundFuncDesc@")
        || expected.starts_with(".?AV?$BoundYieldFuncDesc@"))
        || !expected.ends_with("@Reflection@RBX@@")
    {
        return false;
    }
    let Some(arity_pos) = expected.rfind('$') else {
        return false;
    };
    let (prefix, suffix) = expected.split_at(arity_pos);
    if !suffix.starts_with("$0") {
        return false;
    }
    let Some(middle) = actual
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(suffix))
    else {
        return false;
    };
    const STD_STRING_PREFIX: &str = "V?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@";
    if let Some(rest) = middle.strip_prefix(STD_STRING_PREFIX) {
        if rest == "std@@" {
            return true;
        }
        let bytes = rest.as_bytes();
        return bytes.len() == 2 && bytes[0].is_ascii_digit() && bytes[1] == b'@';
    }
    let bytes = middle.as_bytes();
    bytes.len() == 4
        && bytes[0] == b'V'
        && bytes[1].is_ascii_digit()
        && bytes[2].is_ascii_digit()
        && bytes[3] == b'@'
        && prefix.contains(STD_STRING_PREFIX)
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
    read_msvc_string(memory, name)
        .filter(|value| !value.is_empty())
        .or_else(|| read_msvc_string(memory, name.checked_add(8)?))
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

fn has_required_data_model_roots(
    memory: &ProcessMemory,
    roots: &[SharedEntry],
    layout: InstanceLayout,
) -> bool {
    let mut found = 0u8;
    for root in roots {
        found |= match read_instance_class(memory, root.instance, layout).as_deref() {
            Some("Workspace") => 1,
            Some("Players") => 2,
            Some("MaterialService") => 4,
            _ => 0,
        };
        if found == 7 {
            return true;
        }
    }
    false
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

fn find_active_data_model(
    memory: &ProcessMemory,
    module: &ModuleEntry,
    data: PeSection,
    title: &str,
    required_path: Option<&[String]>,
) -> Result<ActiveDataModel> {
    let data_base = module
        .base
        .checked_add(data.virtual_address)
        .context("Studio data section address overflowed")?;
    let bytes = memory
        .read_vec(data_base, data.virtual_size)
        .context("Could not read Studio's data section")?;
    let mut references: HashMap<usize, Vec<usize>> = HashMap::new();
    for offset in (0..=bytes.len().saturating_sub(8)).step_by(8) {
        let value = u64::from_le_bytes(
            bytes[offset..offset + 8]
                .try_into()
                .expect("data-section word is eight bytes"),
        ) as usize;
        if likely_pointer(value) {
            references.entry(value).or_default().push(offset);
        }
    }
    let expected_names = expected_data_model_names(title);
    let mut candidates = Vec::new();
    for (outer, offsets) in references
        .into_iter()
        .filter(|(_, offsets)| required_path.is_some() || offsets.len() >= 2)
    {
        if read_rtti_type(memory, outer, module.base, module.size).as_deref()
            != Some(".?AVDataModel@RBX@@")
        {
            continue;
        }
        let owner = offsets
            .iter()
            .filter_map(|offset| {
                bytes.get(offset + 8..offset + 16).map(|value| {
                    u64::from_le_bytes(
                        value
                            .try_into()
                            .expect("data-section owner word is eight bytes"),
                    ) as usize
                })
            })
            .find(|owner| valid_owner(memory, *owner, module.base, module.size));
        let Some(owner) = owner else {
            continue;
        };
        for (layout, name, roots) in discover_instance_layout(memory, module, outer) {
            let model = ActiveDataModel {
                outer,
                owner,
                roots,
                layout,
            };
            if required_path
                .is_some_and(|path| properties::resolve_path(memory, &model, path, &[]).is_err())
            {
                continue;
            }
            let exact_name = expected_names
                .iter()
                .any(|expected| expected.eq_ignore_ascii_case(&name));
            let score = usize::from(exact_name) * 1000
                + usize::from(!name.eq_ignore_ascii_case("Game")) * 100
                + offsets.len().min(20);
            candidates.push((score, name, model));
        }
    }
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));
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
    Ok(candidates.remove(0).2)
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
    if studio_title_base(&cached.title) != studio_title_base(title)
        || read_rtti_type(memory, cached.outer, module.base, module.size).as_deref()
            != Some(".?AVDataModel@RBX@@")
    {
        return None;
    }
    let instance = cached
        .outer
        .checked_add(cached.layout.data_model_instance)?;
    if memory
        .read_u64(instance + cached.layout.self_pointer)
        .ok()
        .map(|value| value as usize)
        != Some(instance)
        || read_instance_class(memory, instance, cached.layout).as_deref() != Some("DataModel")
        || !valid_owner(memory, cached.owner, module.base, module.size)
    {
        return None;
    }
    let roots = read_children(memory, instance, cached.layout)?;
    if roots.is_empty()
        || roots.len() > MAX_ROOTS
        || roots
            .iter()
            .any(|root| !valid_owner(memory, root.owner, module.base, module.size))
    {
        return None;
    }
    if !has_required_data_model_roots(memory, &roots, cached.layout) {
        return None;
    }
    Some(ActiveDataModel {
        outer: cached.outer,
        owner: cached.owner,
        roots,
        layout: cached.layout,
    })
}

pub(crate) fn prepare_context(pid: u32, title: &str) -> Result<()> {
    // Existing background connection preparation records each independent result.
    for operation in NativeOperation::ALL {
        if matches!(
            operation,
            NativeOperation::FpsUnlock | NativeOperation::Gamepad | NativeOperation::SeparateSaves
        ) {
            continue;
        }
        let _ = super::probes::run(pid, title, operation);
    }
    Ok(())
}

// Select the ordinary transport before staging mutations when this executable
// has no supported reader contract. Invocation still revalidates live code,
// target identities and DataModel ownership under the transaction's guard.
pub(crate) fn prepare_service_reader(pid: u32) -> Result<()> {
    let title = crate::studio::input::studio_window_title(pid)?;
    super::probes::run(pid, &title, NativeOperation::ServiceReader)?;
    let current_modules = modules(pid)?;
    let studio = current_modules
        .iter()
        .find(|module| module.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
        .context("Roblox Studio module was not found")?;
    let memory = ProcessMemory::open_read_only(pid)?;
    loader::verify_loaded(&memory, studio)
        .context("Live Studio service-reader preflight failed")?;
    Ok(())
}

fn active_data_model(
    pid: u32,
    memory: &ProcessMemory,
    module: &ModuleEntry,
    data: PeSection,
    title: &str,
) -> Result<ActiveDataModel> {
    active_data_model_for_path(pid, memory, module, data, title, None)
}

fn active_data_model_for_path(
    pid: u32,
    memory: &ProcessMemory,
    module: &ModuleEntry,
    data: PeSection,
    title: &str,
    required_path: Option<&[String]>,
) -> Result<ActiveDataModel> {
    // Bridge selectors use a file name; native property calls may use the full
    // window caption. Cache the uniquely resolved window, not either spelling.
    let (_, title) = capture_window(pid, title)?;
    let cache = DATA_MODELS.get_or_init(|| Mutex::new(HashMap::new()));
    let cached = cache.lock_recover().get(&pid).cloned();
    if let Some(data_model) = cached
        .as_ref()
        .and_then(|cached| refresh_active_data_model(memory, module, &title, cached))
        .filter(|model| {
            required_path
                .is_none_or(|path| properties::resolve_path(memory, model, path, &[]).is_ok())
        })
    {
        return Ok(data_model);
    }
    let data_model = find_active_data_model(memory, module, data, &title, required_path)?;
    cache.lock_recover().insert(
        pid,
        CachedDataModel {
            title,
            outer: data_model.outer,
            owner: data_model.owner,
            layout: data_model.layout,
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
    Ok(data_model
        .roots
        .iter()
        .copied()
        .filter(|root| {
            let identity = if service {
                read_instance_class(memory, root.instance, data_model.layout)
            } else {
                read_instance_name(memory, root.instance, data_model.layout)
            };
            identity.as_deref() == Some(name)
        })
        .collect())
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

fn helper_path_for(
    studio_path: Option<&Path>,
) -> Result<(PathBuf, std::borrow::Cow<'static, [u8]>)> {
    let bytes = studio_path
        .and_then(|path| {
            crate::studio::native::patches::helper_bytes_for_executable(
                path,
                crate::studio::native::patches::HelperKind::StudioHelper,
            )
        })
        .map(std::borrow::Cow::Owned)
        .unwrap_or(std::borrow::Cow::Borrowed(HELPER_BYTES));
    let hash = fnv1a(&bytes);
    let directory = crate::app::update::user_data_dir()
        .map(|dir| dir.join("native"))
        .unwrap_or_else(|_| std::env::temp_dir().join("renium-native"));
    fs::create_dir_all(&directory)
        .with_context(|| format!("Could not create {}", directory.display()))?;
    let path = directory.join(format!("renium-studio-helper-{hash:016x}.dll"));
    if fs::read(&path).ok().as_deref() != Some(bytes.as_ref()) {
        atomic_write_file(&path, &bytes)
            .with_context(|| format!("Could not install Studio helper {}", path.display()))?;
    }
    Ok((path, bytes))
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
}

fn ensure_helper_loaded(
    pid: u32,
    memory: &ProcessMemory,
    current_modules: &[ModuleEntry],
) -> Result<LoadedHelper> {
    ensure_helper_loaded_with_timeout(pid, memory, current_modules, REMOTE_TIMEOUT)
}

fn ensure_helper_loaded_with_timeout(
    pid: u32,
    memory: &ProcessMemory,
    current_modules: &[ModuleEntry],
    timeout: u32,
) -> Result<LoadedHelper> {
    memory.ensure_writes_verified()?;
    let studio_path = current_modules
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
        .map(|m| m.path.as_path());
    let (path, helper_bytes) = helper_path_for(studio_path)?;
    let base = ensure_library_loaded(pid, memory, current_modules, timeout, &path)?;
    let exports = helper_export_rvas_for(&helper_bytes)?;
    let loaded = LoadedHelper { base, exports };
    let version_addr = loaded.export("ReniumSerializerAbiVersion")?;
    anyhow::ensure!(
        memory.read_u32(version_addr)? == SERIALIZER_VERSION,
        "Incompatible native serializer helper protocol; restart Studio with the matching Renium build"
    );
    if let Some(abi) = memory.task_abi.get() {
        let entry = loaded.export("ReniumTaskContinuations")?;
        let mut input = memory.allocate(4)?;
        memory.write(input.address, &abi.to_le_bytes())?;
        anyhow::ensure!(
            input.run(entry, timeout)? == 0,
            "Native task continuation binding changed"
        );
    }
    Ok(loaded)
}

fn ensure_library_loaded(
    pid: u32,
    memory: &ProcessMemory,
    current_modules: &[ModuleEntry],
    timeout: u32,
    path: &Path,
) -> Result<usize> {
    // A resident DLL is not permission to invoke it on an unverified build.
    memory.ensure_writes_verified()?;
    if let Some(module) = current_modules
        .iter()
        .find(|module| module_path_matches(module, path))
    {
        return Ok(module.base);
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
    let loaded = modules(pid)?
        .into_iter()
        .find(|module| module_path_matches(module, path))
        .with_context(|| format!("Studio did not load {}", path.display()))?;
    Ok(loaded.base)
}

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value
        .as_ref()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn parse_pe_export_rvas(bytes: &[u8]) -> Result<HashMap<String, usize>> {
    let image = PeImage::parse(bytes)?;
    let pe_offset = read_u32(bytes, 0x3c)? as usize;
    let optional_offset = pe_offset + 24;
    let export_rva = read_u32(bytes, optional_offset + 112)? as usize;
    let export_offset = image.rva_to_offset(export_rva)?;
    let function_count = read_u32(bytes, export_offset + 20)? as usize;
    let name_count = read_u32(bytes, export_offset + 24)? as usize;
    let functions = image.rva_to_offset(read_u32(bytes, export_offset + 28)? as usize)?;
    let names = image.rva_to_offset(read_u32(bytes, export_offset + 32)? as usize)?;
    let ordinals = image.rva_to_offset(read_u32(bytes, export_offset + 36)? as usize)?;
    let mut exports = HashMap::with_capacity(name_count);
    for index in 0..name_count {
        let name_rva = read_u32(bytes, names + index * 4)? as usize;
        let name_offset = image.rva_to_offset(name_rva)?;
        let end = bytes[name_offset..]
            .iter()
            .position(|byte| *byte == 0)
            .context("Studio helper export name is unterminated")?;
        let name = std::str::from_utf8(&bytes[name_offset..name_offset + end])?.to_string();
        let ordinal = read_u16(bytes, ordinals + index * 2)? as usize;
        if ordinal >= function_count {
            bail!("Studio helper export ordinal is invalid");
        }
        let rva = read_u32(bytes, functions + ordinal * 4)? as usize;
        exports.insert(name, rva);
    }
    Ok(exports)
}

fn helper_export_rvas_for(bytes: &[u8]) -> Result<HelperExports> {
    let key = fnv1a(bytes);
    let cache = HELPER_EXPORT_RVAS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(exports) = cache.lock_recover().get(&key).cloned() {
        return Ok(exports);
    }
    let exports = std::sync::Arc::new(parse_pe_export_rvas(bytes)?);
    cache
        .lock_recover()
        .insert(key, std::sync::Arc::clone(&exports));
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
    let mut candidates = properties::bindings(memory, studio, descriptor)?
        .into_iter()
        .map(|(_, binding)| binding)
        .collect::<Vec<_>>();
    candidates.sort_unstable();
    candidates.dedup();
    anyhow::ensure!(
        candidates.len() == 1,
        "Property descriptor has {} structurally valid bindings",
        candidates.len()
    );
    Ok(candidates[0])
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
    pid: u32,
    memory: &ProcessMemory,
    modules: &[ModuleEntry],
    parameters: &mut [u8],
    timeout: u32,
) -> Result<()> {
    put_u32(parameters, 40, timeout);
    let helper = ensure_helper_loaded(pid, memory, modules)?;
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
    for (offset, mask) in
        properties::object_pointer_fields(memory, studio, layout, data_model_instance)?
    {
        let Ok(value) = memory.read_u64(data_model_instance + offset) else {
            continue;
        };
        let pointer = value as usize & mask;
        if likely_pointer(pointer)
            && properties::complete_reflection_type(memory, studio, pointer).as_deref()
                == Some(".?AVEngineContext@RBX@@")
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
        .checked_add(layout.submit_task)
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
    let services = data_model
        .roots
        .iter()
        .copied()
        .filter(|entry| {
            read_instance_class(memory, entry.instance, data_model.layout).as_deref()
                == Some("PackageUIService")
        })
        .collect::<Vec<_>>();
    if services.len() != 1 {
        bail!(
            "Active Studio DataModel has {} PackageUIService instances",
            services.len()
        );
    }
    let service = services[0].instance;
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
    let studio = current_modules
        .iter()
        .find(|module| module.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
        .context("Roblox Studio module was not found")?;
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
    let studio = current_modules
        .iter()
        .find(|module| module.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
        .context("Roblox Studio module was not found")?;
    let layout = package_layout(&studio.path).context("Studio package layout")?;
    let memory = ProcessMemory::open(pid)?;
    verify_loaded_image(&memory, studio, layout.image_stamp).context("Studio image check")?;
    let data_model = active_data_model(pid, &memory, studio, layout.data, studio_title)
        .context("Studio DataModel lookup")?;
    let package =
        resolve_package_target(&memory, &data_model, target).context("package root lookup")?;
    let status_layout =
        package_status_layout(&memory, studio, package.link.instance, data_model.layout)
            .context("PackageLink status layout")?;
    let (status, version, _) = package_status(&memory, package.link.instance, status_layout)
        .context("PackageLink status read")?;
    Ok(super::PackageActionResult {
        action: "status",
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
    let current_modules = modules(pid)?;
    let studio = current_modules
        .iter()
        .find(|module| module.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
        .context("Roblox Studio module was not found")?;
    let layout = package_layout(&studio.path).context("Studio package layout")?;
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::PackageActions, studio_title)?;
    verify_loaded_image(&memory, studio, layout.image_stamp).context("Studio image check")?;
    let data_model = active_data_model(pid, &memory, studio, layout.data, studio_title)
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
                put_u64(&mut parameters, 456, layout.submit_task);
                put_u32(&mut parameters, 488, 6);
                invoke_package_helper(
                    pid,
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
            put_u64(&mut parameters, 456, layout.submit_task);
            put_u32(&mut parameters, 488, 7);
            invoke_package_helper(
                pid,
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
                put_u64(&mut parameters, 456, layout.submit_task);
                put_u64(
                    &mut parameters,
                    480,
                    usize::try_from(initial_version)
                        .context("Package version exceeds the native parameter range")?,
                );
                put_u32(&mut parameters, 488, 8);
                invoke_package_helper(
                    pid,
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
        },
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

/// One task's flag-64 RBXL plus exact live identities. No native allocation is
/// transferred to the caller. The decoder must check the serialized UID/parent
/// bijection before using this capture (flag 64 excludes non-Archivable trees).
pub(crate) struct NativeCapture {
    pub attempts: usize,
    pub bytes: Vec<u8>,
    /// Headerless 72-byte rows: native UniqueId[16], NUL/zero-padded debug ID[48],
    /// LE parent row u32, reserved zero u32. Selected roots come first in request
    /// order with parent=u32::MAX; remaining rows are breadth-first, in engine
    /// child order, and every parent precedes its children. These are identities,
    /// not creation/ownership receipts. Includes selected roots themselves, not Game.
    pub identities: Vec<u8>,
    #[allow(dead_code)]
    pub roots: Vec<NativeCaptureRootResult>,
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
    const PARAM_SIZE: usize = 384;
    const NAME_OFFSET: usize = 32;
    const ERROR_OFFSET: usize = 128;
    let name = action.as_bytes();
    anyhow::ensure!(
        !name.is_empty() && name.len() < 96 && name.is_ascii(),
        "Studio action names are short ASCII identifiers"
    );
    let (window, window_title) = capture_window(pid, studio_title)?;
    let current_modules = modules(pid)?;
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::StudioActions, studio_title)?;
    let helper = ensure_helper_loaded(pid, &memory, &current_modules)?;
    let run = helper.export("ReniumTriggerStudioAction")?;
    let mut parameters = vec![0u8; PARAM_SIZE];
    put_u64(&mut parameters, 24, window);
    parameters[NAME_OFFSET..NAME_OFFSET + name.len()].copy_from_slice(name);
    let mut remote = memory.allocate(parameters.len())?;
    memory.write(remote.address, &parameters)?;
    let exit_code = remote.run(run, REMOTE_TIMEOUT)?;
    memory.read(remote.address, &mut parameters)?;
    let status = read_u32(&parameters, 0)?;
    if exit_code != 0 || status != 4 {
        bail!(
            "Studio action {action} failed with status 0x{status:X}, exit 0x{exit_code:X}, exception 0x{:X}: {}",
            read_u32(&parameters, 4)?,
            error_text_at(&parameters, ERROR_OFFSET)
        );
    }
    Ok(super::StudioActionOutcome {
        window_title,
        found: read_u32(&parameters, 12)?,
    })
}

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
    anyhow::ensure!(
        ok != 0,
        "Could not enumerate Studio windows: {}",
        std::io::Error::last_os_error()
    );
    anyhow::ensure!(
        search.matches.len() == 1,
        "Studio process {pid} has {} windows matching title {title:?}",
        search.matches.len()
    );
    Ok(search.matches.remove(0))
}

fn select_capture_roots(
    roots: &[(SharedEntry, String)],
    services: &[String],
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
            let matches = roots
                .iter()
                .filter(|(_, class)| class == service)
                .collect::<Vec<_>>();
            anyhow::ensure!(
                matches.len() == 1,
                "Studio has {} exact service roots for {service}",
                matches.len()
            );
            let entry = matches[0].0;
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
        ((32..=CAPTURE_MAX_BYTES).contains(&bytes)
            || (root_count == 0 && bytes == 0 && identities == 0))
            && identities.is_multiple_of(CAPTURE_ROW_SIZE)
            && (root_count..=CAPTURE_MAX_ROWS).contains(&(identities / CAPTURE_ROW_SIZE))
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
    let (mut captured, attempts) = retry_capture(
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
) -> Result<NativeCapture> {
    let _profile = crate::app::profile::span("native capture host and helper");
    let started = Instant::now();
    let discovery = crate::app::profile::span("native capture structural discovery and bindings");
    capture_remaining_ms(started, timeout)?;
    anyhow::ensure!(
        selected.is_some() || (!services.is_empty() && services.len() <= MAX_ROOTS),
        "Native capture requires 1..={MAX_ROOTS} services"
    );
    memory.authorize(NativeOperation::Capture, studio_title)?;
    let current_modules = modules(pid)?;
    let studio = current_modules
        .first()
        .context("Studio process has no main module")?;
    anyhow::ensure!(
        studio.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"),
        "Native capture target is not Roblox Studio"
    );
    let window = capture_window(pid, studio_title)?;
    let (data, trace, image_stamp) = studio_layout(&studio.path)?;
    verify_loaded_image(memory, studio, image_stamp)?;
    let mut model = active_data_model(pid, memory, studio, data, studio_title)?;
    let layout = package_layout(&studio.path)?;
    for rva in [trace.serializer, trace.deallocator, layout.submit_task] {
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
        let roots = model
            .roots
            .iter()
            .map(|entry| {
                Ok((
                    *entry,
                    read_instance_class(memory, entry.instance, model.layout)
                        .context("Studio service class changed during capture discovery")?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        model.roots = select_capture_roots(&roots, services)?;
    }
    let helper = ensure_helper_loaded_with_timeout(
        pid,
        memory,
        &current_modules,
        capture_remaining_ms(started, timeout)?,
    )?;
    drop(discovery);
    let prepare = crate::app::profile::span("native capture transport and dispatch preparation");
    let entry = helper.export("ReniumCaptureRun")?;

    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce)
        .map_err(|error| anyhow::anyhow!("Cannot create capture nonce: {error}"))?;
    let nonce = u128::from_le_bytes(nonce);
    let directory = std::env::temp_dir().join("renium-native");
    fs::create_dir_all(&directory)?;
    let path = directory.join(format!("capture-{pid}-{nonce:032x}.tmp"));
    // Win32 FILE_FLAG_DELETE_ON_CLOSE and FILE_SHARE_READ|WRITE|DELETE. The
    // host retains this handle until both blobs have been read. The helper uses
    // OPEN_EXISTING: a late task cannot recreate output after host cancellation.
    let mut transport = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0x7)
        .custom_flags(0x04000000)
        .open(&path)
        .context("Could not create native capture transport")?;
    let mut parameters = build_parameters(studio.base, trace, &model, &path, true)?;
    // Match the proven queued capture: preserve Studio's native FP environment.
    // The older file-snapshot path's deliberate 0x9fc0 override is unchanged.
    put_u32(&mut parameters, PARAM_REQUESTED_MXCSR, 0);
    for (offset, value) in [
        (
            PARAM_SUBMIT_TASK,
            studio
                .base
                .checked_add(layout.submit_task)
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
    let task_context = data_model_task_binding(memory, studio, &layout, &model)?;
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
    Ok(NativeCapture {
        attempts: 1,
        bytes,
        identities,
        roots,
    })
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
    memory.authorize(NativeOperation::Snapshot, studio_title)?;
    let current_modules = modules(pid)?;
    let studio = current_modules
        .first()
        .context("Studio process has no main module")?;
    let trace_started = Instant::now();
    let (data, trace, image_stamp) = studio_layout(&studio.path)?;
    let trace_ms = trace_started.elapsed().as_secs_f64() * 1000.0;
    verify_loaded_image(&memory, studio, image_stamp)?;
    let discover_started = Instant::now();
    let mut data_model = active_data_model(pid, &memory, studio, data, studio_title)?;
    let task_layout = package_layout(&studio.path)?;
    let task_context = data_model_task_context(&memory, studio, &task_layout, &data_model)?;
    if let Some(service) = service {
        select_service_root(&memory, &mut data_model, service)?;
    }
    let discover_ms = discover_started.elapsed().as_secs_f64() * 1000.0;
    let helper_started = Instant::now();
    let helper = ensure_helper_loaded(pid, &memory, &current_modules)?;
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
                .checked_add(task_layout.submit_task)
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
        put_u64(&mut params, 24, 216);
        put_u64(&mut params, 16, CAPTURE_MAX_BYTES + 1);
        assert!(capture_lengths(&params, 2, total).is_err());
        assert!(capture_remaining_ms(Instant::now(), Duration::ZERO).is_err());
    }
}
