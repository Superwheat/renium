use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};

use super::probes::{NativeOperation, Unjudged};
use crate::app::timing::current_millis;
use crate::studio::native::snapshot::{
    NativeSnapshot, NativeSnapshotRoots, finalize_native_snapshot, temporary_output_path,
};
use crate::system::LockRecover;
use crate::system::files::{atomic_write_file, sha256_hex};

pub(super) fn window_title(pid: u32) -> Result<String> {
    properties::studio_action::NativeMacStudioAction::window_title(pid)
}

pub(super) fn probe_operation(
    pid: u32,
    title: &str,
    operation: NativeOperation,
) -> Result<serde_json::Value> {
    use serde_json::json;
    let resolved_title;
    let title = if title.is_empty()
        && matches!(
            operation,
            NativeOperation::DescriptorBinding
                | NativeOperation::History
                | NativeOperation::VoxelHistory
                | NativeOperation::Terrain
                | NativeOperation::TerrainObservation
                | NativeOperation::Snapshot
                | NativeOperation::Capture
                | NativeOperation::PackageNotices
                | NativeOperation::UndoSelection
        ) {
        resolved_title = super::target_name(pid, title).unwrap_or_default();
        resolved_title.as_str()
    } else {
        title
    };
    match operation {
        NativeOperation::DescriptorBinding
        | NativeOperation::History
        | NativeOperation::VoxelHistory
        | NativeOperation::Terrain
        | NativeOperation::TerrainObservation => {
            properties::probe_operation(pid, title, operation, Duration::from_secs(10))
        }
        NativeOperation::Snapshot | NativeOperation::Capture => {
            let trace = trace_studio(&process_executable_path(pid)?)?;
            let result = properties::probe_image_code(
                pid,
                title,
                &[(trace.factory_rva, 64), (trace.execute_rva, 64)],
            )?;
            if operation == NativeOperation::Capture {
                properties::probe_operation(
                    pid,
                    title,
                    NativeOperation::DescriptorBinding,
                    Duration::from_secs(10),
                )?;
            }
            Ok(result)
        }
        NativeOperation::PackageNotices => {
            let (rva, uuid) = package_notice_flag(&process_executable_path(pid)?)?;
            let value = properties::probe_image_value(pid, title, rva)?;
            anyhow::ensure!(value <= 1, "Package notice flag is not boolean");
            Ok(json!({"flagRva":rva,"imageUuid":uuid,"value":value}))
        }
        NativeOperation::AudioGate => {
            let status = studio_audio(pid, crate::studio::audio::Action::Status)?;
            if let Some(error) = status.error {
                bail!("{error}");
            }
            Ok(json!({"contract":"process-local Core Audio interface","sessions":status.sessions}))
        }
        NativeOperation::ViewportCapture => {
            let executable = process_executable_path(pid)?;
            anyhow::ensure!(
                super::macos_patch::is_studio_engine(&executable),
                "Target is not Roblox Studio"
            );
            let window = crate::studio::input::window_for_pid(pid, None)?;
            crate::studio::input::preflight_capture_access()?;
            Ok(
                json!({"executable":executable,"window":window.label,"contract":"PID-scoped macOS window APIs"}),
            )
        }
        NativeOperation::StudioActions => {
            properties::studio_action::NativeMacStudioAction::probe(pid)
        }
        NativeOperation::UndoSelection => undo_selection::probe(pid, title),
        _ => Err(unsupported(operation).into()),
    }
}

pub(super) fn probe_file(_path: &Path, operation: NativeOperation) -> Result<serde_json::Value> {
    Err(unsupported(operation).into())
}

fn unsupported(operation: NativeOperation) -> Unjudged {
    Unjudged::Unsupported(match operation {
        NativeOperation::FpsUnlock => "Studio FPS unlock is supported on Windows",
        NativeOperation::SeparateSaves => "Play with separate saves is supported on Windows",
        NativeOperation::Input => {
            "Native PID-scoped input is not implemented on macOS; use Studio bridge input"
        }
        NativeOperation::Gamepad => "Virtual gamepad input is only supported on Windows",
        NativeOperation::PublishAs => "Studio native Publish As is only supported on Windows",
        NativeOperation::ServiceReader => {
            "Native service deserialization is not implemented on macOS; use plugin binary import"
        }
        NativeOperation::AttributeObservation => {
            "Native attribute observation is not implemented on macOS; use plugin observation"
        }
        NativeOperation::PackageActions => {
            "Native macOS package actions have no verified structural bindings; use the plugin package path"
        }
        NativeOperation::LayoutSaving => {
            "Saving the window layout as it changes is only supported on Windows"
        }
        _ => "This operation has no macOS probe",
    })
}

#[path = "macos_properties.rs"]
mod properties;
#[path = "macos_undo_selection.rs"]
mod undo_selection;
#[cfg(target_arch = "aarch64")]
pub(crate) use properties::capture_identities;
pub(crate) use properties::{
    NativeProperty, NativeTerrain, observe_terrain, prepare_context, prepare_property,
    prepare_terrain, read_property, register_history,
};
pub(crate) use undo_selection::keep_selection_across_undo;

const HELPER_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-studio-helper.dylib"));
const LAUNCHER_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-studio-launcher"));
const REQUEST_MAGIC: u32 = 0x4d4e4552;
// Fence property-operation additions as well as the outer serializer header.
// An already-open Studio can still have an older helper mapped after an update.
const REQUEST_VERSION: u32 = 12;
const PLAYTEST_REQUEST_VERSION: u32 = 21;

fn native_helper_error(error: &str) -> String {
    if error.contains("invalid serializer request")
        || error.contains("Invalid protected-property request")
        || error.contains("incompatible native helper protocol")
    {
        format!("{error}. Restart this Studio window to load the installed Renium native helper")
    } else {
        error.to_string()
    }
}
const RESPONSE_SIZE: usize = 536;
const MACH_HEADER_64_SIZE: usize = 32;
const SEGMENT_COMMAND_64_SIZE: usize = 72;
const SECTION_64_SIZE: usize = 80;
const LC_SEGMENT_64: u32 = 0x19;
const LC_UUID: u32 = 0x1b;
const LC_FUNCTION_STARTS: u32 = 0x26;
const CPU_TYPE_X86_64: u32 = 0x0100_0007;
const CPU_TYPE_ARM64: u32 = 0x0100_000c;

static TRACES: OnceLock<Mutex<HashMap<PathBuf, CachedTrace>>> = OnceLock::new();
static PACKAGE_ACTION_TRACES: OnceLock<Mutex<HashMap<PathBuf, CachedPackageActionTrace>>> =
    OnceLock::new();

#[derive(Clone, Copy)]
struct SerializerTrace {
    factory_rva: u64,
    execute_rva: u64,
    image_uuid: [u8; 16],
}
struct CachedTrace {
    len: u64,
    modified: Option<SystemTime>,
    trace: SerializerTrace,
}

#[derive(Clone)]
struct PackageActionTrace {
    submit_rva: u64,
    image_uuid: [u8; 16],
    image_base: u64,
    text: MachSection,
    function_starts: std::sync::Arc<[u64]>,
    stubs: Vec<MachSection>,
}

struct CachedPackageActionTrace {
    len: u64,
    modified: Option<SystemTime>,
    trace: PackageActionTrace,
}

#[derive(Clone, Copy)]
struct MachSection {
    address: u64,
    size: u64,
    offset: usize,
    stub_size: usize,
}

struct MachImage<'a> {
    bytes: &'a [u8],
    cpu: u32,
    image_base: u64,
    image_uuid: [u8; 16],
    text: MachSection,
    sections: Vec<MachSection>,
    writable_segments: Vec<(u64, u64)>,
    function_starts: Vec<u64>,
}

const PACKAGE_NOTICE_FLAG: &[u8] = b"RemovePackageModificationPopupDialog\0";
const PACKAGE_NOTICE_REQUEST: u32 = 5;

struct CachedPackageNoticeFlag {
    len: u64,
    modified: Option<SystemTime>,
    rva: u64,
    image_uuid: [u8; 16],
}

static PACKAGE_NOTICE_FLAGS: OnceLock<Mutex<HashMap<PathBuf, CachedPackageNoticeFlag>>> =
    OnceLock::new();

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn read_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    Some(i32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

fn fixed_name(bytes: &[u8]) -> Result<&str> {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).context("Studio Mach-O contains a non-UTF-8 name")
}

impl<'a> MachImage<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self> {
        if read_u32(bytes, 0) != Some(0xfeed_facf) {
            bail!("Studio executable is not a supported 64-bit Mach-O");
        }
        let cpu = read_u32(bytes, 4).context("Studio Mach-O header is truncated")?;
        if !matches!(cpu, CPU_TYPE_ARM64 | CPU_TYPE_X86_64) {
            bail!("Studio executable uses unsupported CPU type 0x{cpu:X}");
        }
        let command_count =
            read_u32(bytes, 16).context("Studio Mach-O load commands are truncated")? as usize;
        let mut cursor = MACH_HEADER_64_SIZE;
        let mut sections = Vec::new();
        let mut writable_segments = Vec::new();
        let mut text = None;
        let mut image_base = None;
        let mut image_uuid = None;
        let mut function_starts_command = None;
        for _ in 0..command_count {
            let command =
                read_u32(bytes, cursor).context("Studio Mach-O load command is truncated")?;
            let command_size = read_u32(bytes, cursor + 4)
                .context("Studio Mach-O load command size is truncated")?
                as usize;
            let command_end = cursor
                .checked_add(command_size)
                .filter(|end| *end <= bytes.len());
            if command_size < 8 || command_end.is_none() {
                bail!("Studio Mach-O contains an invalid load command");
            }
            if command == LC_SEGMENT_64 {
                if command_size < SEGMENT_COMMAND_64_SIZE {
                    bail!("Studio Mach-O contains a truncated segment");
                }
                let segment_name = fixed_name(&bytes[cursor + 8..cursor + 24])?;
                if segment_name == "__TEXT" {
                    image_base = Some(
                        read_u64(bytes, cursor + 24)
                            .context("Studio __TEXT address is truncated")?,
                    );
                }
                let segment_flags = read_u32(bytes, cursor + 68)
                    .context("Studio Mach-O segment flags are truncated")?;
                if read_u32(bytes, cursor + 60)
                    .context("Studio Mach-O segment protection is truncated")?
                    & 2
                    != 0
                    && segment_name != "__DATA_CONST"
                    && segment_flags & 0x10 == 0
                {
                    writable_segments.push((
                        read_u64(bytes, cursor + 24)
                            .context("Studio Mach-O segment address is truncated")?,
                        read_u64(bytes, cursor + 32)
                            .context("Studio Mach-O segment size is truncated")?,
                    ));
                }
                let section_count = read_u32(bytes, cursor + 64)
                    .context("Studio Mach-O segment section count is truncated")?
                    as usize;
                let sections_end = SEGMENT_COMMAND_64_SIZE
                    .checked_add(
                        section_count
                            .checked_mul(SECTION_64_SIZE)
                            .context("Studio Mach-O section count overflowed")?,
                    )
                    .context("Studio Mach-O section count overflowed")?;
                if sections_end > command_size {
                    bail!("Studio Mach-O section table is truncated");
                }
                for index in 0..section_count {
                    let section_offset = cursor + SEGMENT_COMMAND_64_SIZE + index * SECTION_64_SIZE;
                    let section_name = fixed_name(&bytes[section_offset..section_offset + 16])?;
                    let address = read_u64(bytes, section_offset + 32)
                        .context("Studio Mach-O section address is truncated")?;
                    let size = read_u64(bytes, section_offset + 40)
                        .context("Studio Mach-O section size is truncated")?;
                    let offset = read_u32(bytes, section_offset + 48)
                        .context("Studio Mach-O section offset is truncated")?
                        as usize;
                    let section = MachSection {
                        address,
                        size,
                        offset,
                        stub_size: if read_u32(bytes, section_offset + 64).unwrap_or(0) & 0xff == 8
                        {
                            read_u32(bytes, section_offset + 72).unwrap_or(0) as usize
                        } else {
                            0
                        },
                    };
                    if segment_name == "__TEXT" && section_name == "__text" {
                        text = Some(section);
                    }
                    if offset > 0
                        && size > 0
                        && usize::try_from(size)
                            .ok()
                            .and_then(|size| offset.checked_add(size))
                            .is_some_and(|end| end <= bytes.len())
                    {
                        sections.push(section);
                    }
                }
            } else if command == LC_UUID {
                if command_size < 24 {
                    bail!("Studio Mach-O contains a truncated UUID command");
                }
                let uuid: [u8; 16] = bytes[cursor + 8..cursor + 24]
                    .try_into()
                    .expect("UUID command bounds were validated");
                if image_uuid.replace(uuid).is_some() {
                    bail!("Studio Mach-O contains multiple UUID commands");
                }
            } else if command == LC_FUNCTION_STARTS {
                if command_size < 16 || function_starts_command.is_some() {
                    bail!("Studio Mach-O contains an invalid function-starts command");
                }
                function_starts_command = Some((
                    read_u32(bytes, cursor + 8)
                        .context("Studio function starts offset is truncated")?
                        as usize,
                    read_u32(bytes, cursor + 12)
                        .context("Studio function starts size is truncated")?
                        as usize,
                ));
            }
            cursor = command_end.expect("load command bounds were validated");
        }
        let text = text.context("Studio Mach-O is missing __TEXT,__text")?;
        let image_base = image_base.context("Studio Mach-O is missing __TEXT")?;
        let image_uuid = image_uuid.context("Studio Mach-O is missing LC_UUID")?;
        let (function_starts_offset, function_starts_size) =
            function_starts_command.context("Studio Mach-O is missing LC_FUNCTION_STARTS")?;
        let function_starts_end = function_starts_offset
            .checked_add(function_starts_size)
            .filter(|end| *end <= bytes.len())
            .context("Studio function starts are truncated")?;
        let mut function_starts = Vec::new();
        let mut function_address = image_base;
        let mut function_cursor = function_starts_offset;
        while function_cursor < function_starts_end {
            let mut delta = 0u64;
            let mut shift = 0;
            loop {
                let byte = *bytes
                    .get(function_cursor)
                    .context("Studio function start is truncated")?;
                function_cursor += 1;
                delta |= u64::from(byte & 0x7f) << shift;
                if byte & 0x80 == 0 {
                    break;
                }
                shift += 7;
                if shift >= 64 {
                    bail!("Studio function start overflowed");
                }
            }
            if delta == 0 {
                break;
            }
            function_address = function_address
                .checked_add(delta)
                .context("Studio function address overflowed")?;
            function_starts.push(function_address);
        }
        if function_starts.is_empty() {
            bail!("Studio Mach-O contains no function starts");
        }
        Ok(Self {
            bytes,
            cpu,
            image_base,
            image_uuid,
            text,
            sections,
            writable_segments,
            function_starts,
        })
    }

    fn is_writable_address(&self, address: u64) -> bool {
        self.writable_segments
            .iter()
            .any(|(start, size)| address >= *start && address < start.saturating_add(*size))
    }

    fn address_for_offset(&self, offset: usize) -> Option<u64> {
        self.sections.iter().find_map(|section| {
            let relative = offset.checked_sub(section.offset)?;
            (relative < section.size as usize).then_some(section.address + relative as u64)
        })
    }

    fn offset_for_address(&self, address: u64) -> Option<usize> {
        self.sections.iter().find_map(|section| {
            let relative = address.checked_sub(section.address)?;
            (relative < section.size)
                .then(|| section.offset.checked_add(relative as usize))
                .flatten()
        })
    }

    fn text_bytes(&self) -> Result<&[u8]> {
        let end = self
            .text
            .offset
            .checked_add(self.text.size as usize)
            .context("Studio text section size overflowed")?;
        self.bytes
            .get(self.text.offset..end)
            .context("Studio text section is truncated")
    }

    fn text_offset_for_address(&self, address: u64) -> Option<usize> {
        let relative = address.checked_sub(self.text.address)?;
        (relative < self.text.size)
            .then(|| self.text.offset.checked_add(relative as usize))
            .flatten()
    }

    fn text_address_for_offset(&self, offset: usize) -> Option<u64> {
        let relative = offset.checked_sub(self.text.offset)?;
        (relative < self.text.size as usize).then_some(self.text.address + relative as u64)
    }
}

fn find_unique_bytes(haystack: &[u8], needle: &[u8], label: &str) -> Result<usize> {
    let mut matches = memchr::memmem::find_iter(haystack, needle);
    let first = matches
        .next()
        .with_context(|| format!("Studio serializer {label} was not found"))?;
    if matches.next().is_some() {
        bail!("Studio serializer {label} is ambiguous");
    }
    Ok(first)
}

fn arm64_address_xrefs(image: &MachImage<'_>, target_address: u64) -> Result<Vec<u64>> {
    let text = image.text_bytes()?;
    let mut hits = Vec::new();
    for offset in (0..text.len().saturating_sub(28)).step_by(4) {
        let instruction = read_u32(text, offset).expect("ARM64 instruction range was bounded");
        if instruction & 0x9f00_0000 != 0x9000_0000 {
            continue;
        }
        let register = instruction & 31;
        let immediate_low = (instruction >> 29) & 3;
        let immediate_high = (instruction >> 5) & 0x7ffff;
        let mut immediate = ((immediate_high << 2) | immediate_low) as i64;
        if immediate & 0x10_0000 != 0 {
            immediate -= 0x20_0000;
        }
        let address = image.text.address + offset as u64;
        let page = (address & !0xfff).wrapping_add_signed(immediate << 12);
        for next in (offset + 4..=offset + 24).step_by(4) {
            let add = read_u32(text, next).expect("ARM64 lookahead range was bounded");
            if add & 0xff00_0000 != 0x9100_0000 || (add >> 5) & 31 != register {
                continue;
            }
            let shift = if add & (1 << 22) == 0 { 0 } else { 12 };
            let value = page + ((((add >> 10) & 0xfff) as u64) << shift);
            if value == target_address {
                hits.push(address);
            }
        }
    }
    hits.sort_unstable();
    hits.dedup();
    Ok(hits)
}

fn arm64_string_xref(image: &MachImage<'_>, string_address: u64) -> Result<u64> {
    let hits = arm64_address_xrefs(image, string_address)?;
    if hits.len() != 1 {
        bail!(
            "Studio serializer log reference count changed from one to {}",
            hits.len()
        );
    }
    Ok(hits[0])
}

fn x86_string_xref(image: &MachImage<'_>, string_address: u64) -> Result<u64> {
    let text = image.text_bytes()?;
    let mut hits = Vec::new();
    for offset in 0..text.len().saturating_sub(7) {
        let rex = text[offset];
        let opcode = text[offset + 1];
        let modrm = text[offset + 2];
        if rex & 0xf0 != 0x40 || opcode != 0x8d || modrm & 0xc7 != 0x05 {
            continue;
        }
        let displacement =
            read_i32(text, offset + 3).expect("x86 instruction range was bounded") as i64;
        let address = image.text.address + offset as u64;
        if address.wrapping_add(7).wrapping_add_signed(displacement) == string_address {
            hits.push(address);
        }
    }
    if hits.len() != 1 {
        bail!(
            "Studio serializer log reference count changed from one to {}",
            hits.len()
        );
    }
    Ok(hits[0])
}

fn find_pattern_in_address_range(
    image: &MachImage<'_>,
    start: u64,
    end: u64,
    pattern: &[u8],
    label: &str,
) -> Result<u64> {
    let start_offset = image
        .text_offset_for_address(start.max(image.text.address))
        .context("Studio serializer search begins outside __text")?;
    let text_end = image.text.address + image.text.size;
    let end_address = end.min(text_end);
    let end_offset = image
        .text_offset_for_address(end_address.saturating_sub(1))
        .map(|offset| offset + 1)
        .context("Studio serializer search ends outside __text")?;
    let relative = find_unique_bytes(
        image
            .bytes
            .get(start_offset..end_offset)
            .context("Studio serializer search range is invalid")?,
        pattern,
        label,
    )?;
    image
        .text_address_for_offset(start_offset + relative)
        .context("Studio serializer pattern address is invalid")
}

#[path = "macos_serializer.rs"]
mod serializer_trace;

fn trace_x86(image: &MachImage<'_>, log_xref: u64) -> Result<SerializerTrace> {
    let execute_pattern = [
        0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53, 0x49, 0x89, 0xfe, 0x48, 0x8d, 0x9f, 0x78, 0x01,
        0x00, 0x00,
    ];
    let execute = find_pattern_in_address_range(
        image,
        log_xref.saturating_sub(0x3000),
        log_xref,
        &execute_pattern,
        "execution entry",
    )?;
    let factory_pattern = [
        0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x50,
    ];
    let start_offset = image
        .text_offset_for_address(execute + 0x1000)
        .context("Studio serializer factory search begins outside __text")?;
    let end_offset = image
        .text_offset_for_address(execute + 0x4000)
        .context("Studio serializer factory search ends outside __text")?;
    let area = image
        .bytes
        .get(start_offset..end_offset)
        .context("Studio serializer factory search range is invalid")?;
    let mut factories = Vec::new();
    for relative in memchr::memmem::find_iter(area, &factory_pattern) {
        let Some(body) = area.get(relative..relative + 128) else {
            continue;
        };
        if body
            .windows(5)
            .any(|window| window == [0xbf, 0xd8, 0x01, 0x00, 0x00])
            && body.windows(11).any(|window| {
                window
                    == [
                        0x4c, 0x89, 0xf2, 0x48, 0x83, 0xc2, 0x18, 0x48, 0x89, 0x13, 0x4c,
                    ]
            })
        {
            factories.push(
                image
                    .text_address_for_offset(start_offset + relative)
                    .context("Studio serializer factory address is invalid")?,
            );
        }
    }
    if factories.len() != 1 {
        bail!(
            "Studio serializer state factory count changed from one to {}",
            factories.len()
        );
    }
    let factory = factories[0];
    Ok(SerializerTrace {
        factory_rva: factory
            .checked_sub(image.image_base)
            .context("Studio serializer state factory precedes __TEXT")?,
        execute_rva: execute
            .checked_sub(image.image_base)
            .context("Studio serializer execution entry precedes __TEXT")?,
        image_uuid: image.image_uuid,
    })
}

fn trace_studio(path: &Path) -> Result<SerializerTrace> {
    let metadata =
        fs::metadata(path).with_context(|| format!("Could not inspect {}", path.display()))?;
    let modified = metadata.modified().ok();
    let cache = TRACES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(trace) = cache
        .lock_recover()
        .get(path)
        .filter(|cached| cached.len == metadata.len() && cached.modified == modified)
        .map(|cached| cached.trace)
    {
        return Ok(trace);
    }
    let bytes = fs::read(path).with_context(|| format!("Could not read {}", path.display()))?;
    let image = MachImage::parse(&bytes)?;
    let log_offset = memchr::memmem::find(&bytes, b"serializeDataModel() took %.2f s\0")
        .context("Studio local serializer log marker was not found")?;
    if memchr::memmem::find(
        &bytes[log_offset + 1..],
        b"serializeDataModel() took %.2f s\0",
    )
    .is_some()
    {
        bail!("Studio local serializer log marker is ambiguous");
    }
    let log_address = image
        .address_for_offset(log_offset)
        .context("Studio local serializer log marker has no virtual address")?;
    let trace = match image.cpu {
        CPU_TYPE_ARM64 => serializer_trace::trace(&image, arm64_string_xref(&image, log_address)?)?,
        CPU_TYPE_X86_64 => trace_x86(&image, x86_string_xref(&image, log_address)?)?,
        _ => unreachable!(),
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

fn trace_arm64_task_submitter(image: &MachImage<'_>) -> Result<u64> {
    let mut matches = Vec::new();
    for &start in &image.function_starts {
        let Some(offset) = image.text_offset_for_address(start) else {
            continue;
        };
        let Some(words) = image.bytes.get(offset..offset.saturating_add(28 * 4)) else {
            continue;
        };
        let word = |index: usize| read_u32(words, index * 4);
        let branch =
            |index: usize| word(index).is_some_and(|value| value & 0xfc00_0000 == 0x9400_0000);
        if word(0) == Some(0xd101_83ff)
            && word(1) == Some(0xa903_57f6)
            && word(2) == Some(0xa904_4ff4)
            && word(3) == Some(0xa905_7bfd)
            && word(4) == Some(0x9101_43fd)
            && word(5) == Some(0xaa02_03f3)
            && word(6) == Some(0xaa01_03f4)
            && word(7) == Some(0xaa00_03f5)
            && word(8) == Some(0x9100_03e8)
            && branch(9)
            && word(10) == Some(0x9100_43e8)
            && word(11) == Some(0x9100_03e0)
            && branch(12)
            && word(13) == Some(0xf940_07e0)
            && branch(15)
            && word(16) == Some(0x3940_a3e8)
            && word(17) == Some(0x7100_051f)
            && word(18).is_some_and(|value| value & 0xff00_001f == 0x5400_0001)
            && word(19).is_some_and(|value| value & 0xffc0_03ff == 0xf940_02a0)
            && word(20) == Some(0xf100_001f)
            && word(21) == Some(0x1a9f_07f5)
            && word(22).is_some_and(|value| value & 0xff00_001f == 0xb400_0000)
            && word(23) == Some(0xf940_0008)
            && word(24).is_some_and(|value| value & 0xffc0_03ff == 0xf940_0108)
            && word(25) == Some(0xaa14_03e1)
            && word(26) == Some(0xaa13_03e2)
            && word(27) == Some(0xd63f_0100)
        {
            matches.push(start);
        }
    }
    if matches.len() != 1 {
        bail!(
            "Studio DataModel task submitter resolved {} candidates",
            matches.len()
        );
    }
    matches[0]
        .checked_sub(image.image_base)
        .context("Studio DataModel task submitter precedes __TEXT")
}

// Studio registers the popup flag as `adrp/add x0, name; adrp/add x1, storage;
// mov w2, #1; b registrar`. The storage is the only writable address the
// registration materializes next to the name.
fn arm64_adrp_add_target(text: &[u8], text_address: u64, offset: usize) -> Option<(u32, u64)> {
    let adrp = read_u32(text, offset)?;
    let add = read_u32(text, offset + 4)?;
    if adrp & 0x9f00_0000 != 0x9000_0000 {
        return None;
    }
    let register = adrp & 31;
    if add & 0xff00_0000 != 0x9100_0000 || (add >> 5) & 31 != register || add & 31 != register {
        return None;
    }
    let immediate_low = (adrp >> 29) & 3;
    let immediate_high = (adrp >> 5) & 0x7ffff;
    let mut immediate = ((immediate_high << 2) | immediate_low) as i64;
    if immediate & 0x10_0000 != 0 {
        immediate -= 0x20_0000;
    }
    let page = ((text_address + offset as u64) & !0xfff).wrapping_add_signed(immediate << 12);
    let shift = if add & (1 << 22) == 0 { 0 } else { 12 };
    Some((register, page + ((((add >> 10) & 0xfff) as u64) << shift)))
}

// Studio registers each flag as `adrp/add x0, name; adrp/add x1, storage;
// mov w2, default; b registrar`, one registration after another, so only the
// storage materialized right after this flag's name belongs to it.
fn package_notice_flag_rva(image: &MachImage<'_>) -> Result<u64> {
    if image.cpu != CPU_TYPE_ARM64 {
        bail!("Package notice suppression requires Apple Silicon Roblox Studio");
    }
    let positions = memchr::memmem::find_iter(image.bytes, PACKAGE_NOTICE_FLAG).collect::<Vec<_>>();
    anyhow::ensure!(
        positions.len() == 1,
        "Studio package popup flag name is not unique"
    );
    let name_address = image
        .address_for_offset(positions[0])
        .context("Studio package popup flag name is outside every section")?;
    let text = image.text_bytes()?;
    let mut registrations = Vec::new();
    for site in arm64_address_xrefs(image, name_address)? {
        let offset = usize::try_from(site - image.text.address)?;
        let Some((0, name)) = arm64_adrp_add_target(text, image.text.address, offset) else {
            continue;
        };
        let Some((1, storage)) = arm64_adrp_add_target(text, image.text.address, offset + 8) else {
            continue;
        };
        let default = read_u32(text, offset + 16).unwrap_or(0);
        let branch = read_u32(text, offset + 20).unwrap_or(0);
        if name == name_address
            && default & 0xffff_ffe0 == 0x5280_0020
            && branch & 0xfc00_0000 == 0x1400_0000
            && image.is_writable_address(storage)
        {
            registrations.push(storage);
        }
    }
    // Studio 0.750+ registers flags via static data descriptors:
    // `{ name_ptr, name_len, storage_ptr, (value_type << 32) | scope }`.
    let name_len = (PACKAGE_NOTICE_FLAG.len() - 1) as u64;
    for offset in memchr::memmem::find_iter(image.bytes, &name_address.to_le_bytes()) {
        if offset % 8 != 0
            || image
                .address_for_offset(offset)
                .is_none_or(|address| image.text_offset_for_address(address).is_some())
            || read_u64(image.bytes, offset + 8) != Some(name_len)
        {
            continue;
        }
        let Some(storage) = read_u64(image.bytes, offset + 16) else {
            continue;
        };
        let Some(flags) = read_u64(image.bytes, offset + 24) else {
            continue;
        };
        let initial_ok = image
            .offset_for_address(storage)
            .is_none_or(|at| image.bytes.get(at).is_some_and(|&byte| byte <= 1));
        if image.is_writable_address(storage) && flags >> 32 == 0 && initial_ok {
            registrations.push(storage);
        }
    }
    registrations.sort_unstable();
    registrations.dedup();
    anyhow::ensure!(
        registrations.len() == 1,
        "Studio package popup flag storage resolved {} candidates",
        registrations.len()
    );
    registrations[0]
        .checked_sub(image.image_base)
        .context("Studio package popup flag precedes __TEXT")
}

fn package_notice_flag(path: &Path) -> Result<(u64, [u8; 16])> {
    let metadata =
        fs::metadata(path).with_context(|| format!("Could not inspect {}", path.display()))?;
    let modified = metadata.modified().ok();
    let cache = PACKAGE_NOTICE_FLAGS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(cached) = cache
        .lock_recover()
        .get(path)
        .filter(|cached| cached.len == metadata.len() && cached.modified == modified)
    {
        return Ok((cached.rva, cached.image_uuid));
    }
    let bytes = fs::read(path).with_context(|| format!("Could not read {}", path.display()))?;
    let image = MachImage::parse(&bytes)?;
    let rva = package_notice_flag_rva(&image)?;
    cache.lock_recover().insert(
        path.to_path_buf(),
        CachedPackageNoticeFlag {
            len: metadata.len(),
            modified,
            rva,
            image_uuid: image.image_uuid,
        },
    );
    Ok((rva, image.image_uuid))
}

// Disable Studio's package-modification popup for the connected process
// lifetime, like the Windows serializer does. Links and contents are untouched.
pub(crate) fn suppress_package_notices(pid: u32) -> Result<()> {
    super::probes::run(pid, "", NativeOperation::PackageNotices)?;
    let (rva, image_uuid) = package_notice_flag(&process_executable_path(pid)?)?;
    let socket_path = PathBuf::from(format!("/tmp/renium-studio-{pid}.sock"));
    let mut socket = UnixStream::connect(&socket_path).with_context(|| {
        format!(
            "Studio process {pid} was not launched with Renium's native helper; restart Roblox Studio"
        )
    })?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut request = Vec::with_capacity(48);
    request.extend_from_slice(&REQUEST_MAGIC.to_le_bytes());
    request.extend_from_slice(&REQUEST_VERSION.to_le_bytes());
    request.extend_from_slice(&PACKAGE_NOTICE_REQUEST.to_le_bytes());
    request.extend_from_slice(&0u32.to_le_bytes());
    request.extend_from_slice(&0u32.to_le_bytes());
    request.extend_from_slice(&0u32.to_le_bytes());
    request.extend_from_slice(&0u64.to_le_bytes());
    request.extend_from_slice(&rva.to_le_bytes());
    request.extend_from_slice(&image_uuid);
    socket
        .write_all(&request)
        .context("Could not send the package notice request to Studio")?;
    let mut response = [0u8; RESPONSE_SIZE];
    socket
        .read_exact(&mut response)
        .context("Studio native helper closed without a package notice response")?;
    if read_u32(&response, 0) != Some(REQUEST_MAGIC) {
        bail!("Studio native helper returned an invalid package notice response");
    }
    if read_u32(&response, 4).unwrap_or(u32::MAX) != 0 {
        let text_bytes = &response[24..];
        let end = text_bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(text_bytes.len());
        bail!(
            "Studio package notice suppression failed: {}",
            String::from_utf8_lossy(&text_bytes[..end])
        );
    }
    Ok(())
}

fn trace_package_action(path: &Path) -> Result<PackageActionTrace> {
    let metadata =
        fs::metadata(path).with_context(|| format!("Could not inspect {}", path.display()))?;
    let modified = metadata.modified().ok();
    let cache = PACKAGE_ACTION_TRACES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(trace) = cache
        .lock_recover()
        .get(path)
        .filter(|cached| cached.len == metadata.len() && cached.modified == modified)
        .map(|cached| cached.trace.clone())
        .filter(|trace| trace.submit_rva != 0)
    {
        return Ok(trace);
    }
    let bytes = fs::read(path).with_context(|| format!("Could not read {}", path.display()))?;
    let image = MachImage::parse(&bytes)?;
    let mut trace = PackageActionTrace {
        submit_rva: 0,
        image_uuid: image.image_uuid,
        image_base: image.image_base,
        text: image.text,
        function_starts: image.function_starts.clone().into(),
        stubs: image
            .sections
            .iter()
            .copied()
            .filter(|section| section.stub_size > 0)
            .collect(),
    };
    trace.submit_rva = match image.cpu {
        CPU_TYPE_ARM64 => trace_arm64_task_submitter(&image)?,
        CPU_TYPE_X86_64 => bail!("Package actions require Apple Silicon Roblox Studio"),
        _ => unreachable!(),
    };
    let mut traces = cache.lock_recover();
    if let Some(cached) = traces
        .get_mut(path)
        .filter(|cached| cached.len == metadata.len() && cached.modified == modified)
    {
        if trace.submit_rva != 0 {
            cached.trace.submit_rva = trace.submit_rva;
        }
        cached.trace.image_uuid = trace.image_uuid;
        return Ok(cached.trace.clone());
    }
    traces.insert(
        path.to_path_buf(),
        CachedPackageActionTrace {
            len: metadata.len(),
            modified,
            trace: trace.clone(),
        },
    );
    Ok(trace)
}

#[link(name = "proc")]
unsafe extern "C" {
    fn proc_pidpath(pid: i32, buffer: *mut c_void, buffer_size: u32) -> i32;
}

pub(crate) fn process_executable_path(pid: u32) -> Result<PathBuf> {
    let mut bytes = vec![0u8; 4096];
    let length = unsafe { proc_pidpath(pid as i32, bytes.as_mut_ptr().cast(), bytes.len() as u32) };
    if length <= 0 {
        bail!(
            "Could not locate Studio process {pid}: {}",
            std::io::Error::last_os_error()
        );
    }
    bytes.truncate(length as usize);
    Ok(PathBuf::from(
        String::from_utf8(bytes).context("Studio executable path is not valid UTF-8")?,
    ))
}

pub(crate) fn studio_audio(
    pid: u32,
    action: crate::studio::audio::Action,
) -> Result<crate::studio::audio::Status> {
    use crate::studio::audio::{Action, Status};
    if action != Action::Status {
        super::probes::run(pid, "", NativeOperation::AudioGate)?;
    }
    let mut socket = UnixStream::connect(format!("/tmp/renium-studio-{pid}.sock")).context(
        "Audio control needs the current Renium helper; reopen this Studio window with `rbx ro`",
    )?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    socket.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut request = [0u8; 56];
    request[..4].copy_from_slice(&REQUEST_MAGIC.to_le_bytes());
    request[4..8].copy_from_slice(&REQUEST_VERSION.to_le_bytes());
    request[8..12].copy_from_slice(&7u32.to_le_bytes());
    let action: u32 = match action {
        Action::Status => 0,
        Action::Off => 1,
        Action::Mute => 2,
        Action::Unmute => 3,
        Action::Auto => 4,
    };
    request[20..24].copy_from_slice(&action.to_le_bytes());
    socket.write_all(&request)?;
    let mut response = [0u8; RESPONSE_SIZE];
    socket.read_exact(&mut response)?;
    anyhow::ensure!(
        read_u32(&response, 0) == Some(REQUEST_MAGIC),
        "Invalid Studio audio response"
    );
    let error = if read_u32(&response, 4) == Some(0) {
        None
    } else {
        let bytes = &response[24..];
        let length = bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(bytes.len());
        Some(native_helper_error(&String::from_utf8_lossy(
            &bytes[..length],
        )))
    };
    Ok(Status {
        sessions: read_u32(&response, 12).unwrap_or(0) as usize,
        muted_sessions: read_u32(&response, 8).unwrap_or(0) as usize,
        focused: read_u32(&response, 16) == Some(1),
        pending_restores: read_u32(&response, 20).unwrap_or(0) as usize,
        error,
        ..Status::default()
    })
}

/// Protect an existing Edit process before it starts or closes Play children.
pub(crate) fn protect_studio_launch(pid: u32) -> Result<()> {
    let mut socket = UnixStream::connect(format!("/tmp/renium-studio-{pid}.sock")).context(
        "Studio needs the current Renium native helper; update Renium and restart Studio",
    )?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    socket.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut request = [0u8; 56];
    request[..4].copy_from_slice(&REQUEST_MAGIC.to_le_bytes());
    request[4..8].copy_from_slice(&REQUEST_VERSION.to_le_bytes());
    request[8..12].copy_from_slice(&4u32.to_le_bytes());
    socket.write_all(&request)?;
    let mut response = [0u8; RESPONSE_SIZE];
    socket.read_exact(&mut response)?;
    if read_u32(&response, 0) != Some(REQUEST_MAGIC) || read_u32(&response, 4) != Some(0) {
        bail!("Studio could not protect background launching; update Renium and restart Studio");
    }
    Ok(())
}

fn invoke_helper(
    pid: u32,
    trace: SerializerTrace,
    output: &Path,
    studio_title: &str,
) -> Result<(u64, f64)> {
    let path = output
        .to_str()
        .context("Native snapshot path is not valid UTF-8")?;
    if !output.is_absolute() {
        bail!("Native snapshot path must be absolute");
    }
    let path_bytes = path.as_bytes();
    let path_length =
        u32::try_from(path_bytes.len()).context("Native snapshot path is too long")?;
    let title_bytes = studio_title.as_bytes();
    let title_length =
        u32::try_from(title_bytes.len()).context("Roblox Studio title is too long")?;
    let socket_path = PathBuf::from(format!("/tmp/renium-studio-{pid}.sock"));
    let mut socket = UnixStream::connect(&socket_path).with_context(|| {
        format!(
            "Studio process {pid} was not launched with Renium's native helper; restart Roblox Studio"
        )
    })?;
    socket.set_read_timeout(Some(Duration::from_secs(30)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut request = Vec::with_capacity(56 + path_bytes.len() + title_bytes.len());
    request.extend_from_slice(&REQUEST_MAGIC.to_le_bytes());
    request.extend_from_slice(&REQUEST_VERSION.to_le_bytes());
    request.extend_from_slice(&1u32.to_le_bytes());
    request.extend_from_slice(&path_length.to_le_bytes());
    request.extend_from_slice(&title_length.to_le_bytes());
    request.extend_from_slice(&0u32.to_le_bytes());
    request.extend_from_slice(&trace.factory_rva.to_le_bytes());
    request.extend_from_slice(&trace.execute_rva.to_le_bytes());
    request.extend_from_slice(&trace.image_uuid);
    request.extend_from_slice(path_bytes);
    request.extend_from_slice(title_bytes);
    socket
        .write_all(&request)
        .context("Could not send the native snapshot request to Studio")?;
    let mut response = [0u8; RESPONSE_SIZE];
    socket
        .read_exact(&mut response)
        .context("Studio native serializer closed without a complete response")?;
    if read_u32(&response, 0) != Some(REQUEST_MAGIC) {
        bail!("Studio native serializer returned an invalid response");
    }
    let status = read_u32(&response, 4).unwrap_or(u32::MAX);
    let output_size = read_u64(&response, 8).unwrap_or(0);
    let elapsed_ms = read_u64(&response, 16).unwrap_or(0) as f64 / 1000.0;
    if status != 0 {
        let error_bytes = &response[24..];
        let end = error_bytes
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(error_bytes.len());
        let error = String::from_utf8_lossy(&error_bytes[..end]);
        bail!(
            "Studio native serializer failed with status {status}: {}",
            native_helper_error(&error)
        );
    }
    Ok((output_size, elapsed_ms))
}

fn invoke_package_helper(
    pid: u32,
    target: &super::PackageTarget,
    action: super::PackageAction,
    timeout: Duration,
    studio_title: &str,
    action_trace: PackageActionTrace,
) -> Result<(bool, i64, String)> {
    if target.path_segments.len() < 2 || target.path_segments.len() > 64 {
        bail!("Package target must contain 2-64 path segments");
    }
    if !target.path_ordinals.is_empty() && target.path_ordinals.len() != target.path_segments.len()
    {
        bail!("Package path ordinals must match the number of path segments");
    }
    if target.expected_version <= 0 {
        bail!("Package target has an invalid expected version");
    }
    let mut payload = Vec::new();
    payload.extend_from_slice(&9u32.to_le_bytes());
    payload.extend_from_slice(&target.expected_version.to_le_bytes());
    payload.extend_from_slice(
        &u32::try_from(target.path_segments.len())
            .context("Package path contains too many segments")?
            .to_le_bytes(),
    );
    for (index, segment) in target.path_segments.iter().enumerate() {
        if segment.is_empty() {
            bail!("Package target contains an empty path segment");
        }
        payload.extend_from_slice(
            &u32::try_from(segment.len())
                .context("Package path segment is too long")?
                .to_le_bytes(),
        );
        payload.extend_from_slice(
            &u32::try_from(target.path_ordinals.get(index).copied().unwrap_or(0))
                .context("Package path ordinal is out of range")?
                .to_le_bytes(),
        );
        payload.extend_from_slice(segment.as_bytes());
    }
    let payload_length =
        u32::try_from(payload.len()).context("Encoded package target is too long")?;
    let title_bytes = studio_title.as_bytes();
    let title_length =
        u32::try_from(title_bytes.len()).context("Roblox Studio title is too long")?;
    let socket_path = PathBuf::from(format!("/tmp/renium-studio-{pid}.sock"));
    let mut socket = UnixStream::connect(&socket_path).with_context(|| {
        format!(
            "Studio process {pid} was not launched with Renium's native helper; restart Roblox Studio"
        )
    })?;
    socket.set_read_timeout(Some(timeout.saturating_add(Duration::from_secs(1))))?;
    socket.set_write_timeout(Some(timeout.min(Duration::from_secs(5))))?;
    let mut request = Vec::with_capacity(56 + payload.len() + title_bytes.len());
    request.extend_from_slice(&REQUEST_MAGIC.to_le_bytes());
    request.extend_from_slice(&REQUEST_VERSION.to_le_bytes());
    request.extend_from_slice(&2u32.to_le_bytes());
    request.extend_from_slice(&payload_length.to_le_bytes());
    request.extend_from_slice(&title_length.to_le_bytes());
    request.extend_from_slice(
        &(match action {
            super::PackageAction::Desync => 1u32,
            super::PackageAction::Restore => 4u32,
            super::PackageAction::Publish => 2u32,
            super::PackageAction::Update => 3u32,
        })
        .to_le_bytes(),
    );
    request.extend_from_slice(
        &u64::try_from(timeout.as_millis())
            .unwrap_or(u64::MAX)
            .to_le_bytes(),
    );
    request.extend_from_slice(&action_trace.submit_rva.to_le_bytes());
    request.extend_from_slice(&action_trace.image_uuid);
    request.extend_from_slice(&payload);
    request.extend_from_slice(title_bytes);
    socket
        .write_all(&request)
        .context("Could not send the native package request to Studio")?;
    let mut response = [0u8; RESPONSE_SIZE];
    socket
        .read_exact(&mut response)
        .context("Studio native package helper closed without a complete response")?;
    if read_u32(&response, 0) != Some(REQUEST_MAGIC) {
        bail!("Studio native package helper returned an invalid response");
    }
    let status = read_u32(&response, 4).unwrap_or(u32::MAX);
    let version = i64::try_from(read_u64(&response, 8).unwrap_or(0))
        .context("Studio package version exceeds the supported range")?;
    let changed = read_u64(&response, 16).unwrap_or(0) != 0;
    let text_bytes = &response[24..];
    let end = text_bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(text_bytes.len());
    let text = String::from_utf8_lossy(&text_bytes[..end]).into_owned();
    if status != 0 {
        bail!(
            "Studio native package action failed with status {status}: {}",
            native_helper_error(&text)
        );
    }
    Ok((changed, version, text))
}

pub(super) fn platform_trigger_studio_action(
    pid: u32,
    _studio_title: &str,
    action: &str,
) -> Result<super::StudioActionOutcome> {
    properties::studio_action::NativeMacStudioAction::trigger_action(pid, action)
}

/// Roblox Studio's build number (742 for 0.742.x) from the running bundle.
pub(crate) fn studio_build_number(pid: u32) -> Result<u32> {
    file_build_number(&process_executable_path(pid)?)
}

pub(super) fn file_build_number(executable: &Path) -> Result<u32> {
    let bundle = executable
        .ancestors()
        .find(|path| path.extension().is_some_and(|extension| extension == "app"))
        .context("The Studio executable is outside its bundle")?;
    let version = studio_bundle_version(bundle)?;
    u32::try_from(version / 10_000).context("Studio bundle version is out of range")
}

pub(crate) fn history_diagnostic(_pid: u32, _title: &str) -> Result<serde_json::Value> {
    anyhow::bail!("history diagnostics are not available on macOS")
}

pub(super) fn platform_package_status(
    _pid: u32,
    _studio_title: &str,
    _target: &super::PackageTarget,
) -> Result<super::PackageActionResult> {
    anyhow::bail!("package status reads are not available on macOS")
}

pub(super) fn platform_package_action(
    pid: u32,
    studio_title: &str,
    target: &super::PackageTarget,
    action: super::PackageAction,
    timeout: Duration,
) -> Result<super::PackageActionResult> {
    super::probes::run(pid, studio_title, NativeOperation::PackageActions)?;
    let started = Instant::now();
    let action_trace = trace_package_action(&process_executable_path(pid)?)?;
    let remaining = timeout
        .checked_sub(started.elapsed())
        .context("Package action exceeded its deadline while tracing Studio")?;
    let (changed, version, status) =
        invoke_package_helper(pid, target, action, remaining, studio_title, action_trace)?;
    Ok(super::PackageActionResult {
        action: match action {
            super::PackageAction::Desync => "desync",
            super::PackageAction::Restore => "restore",
            super::PackageAction::Publish => "publish",
            super::PackageAction::Update => "update",
        },
        changed,
        path: target.path_segments.join("."),
        status,
        version,
    })
}

fn write_live_snapshot(
    pid: u32,
    studio_title: &str,
    output: &Path,
    service: Option<&str>,
) -> Result<NativeSnapshot> {
    super::probes::run(pid, studio_title, NativeOperation::Snapshot)?;
    if output.exists() {
        bail!(
            "Refusing to overwrite existing native snapshot {}",
            output.display()
        );
    }
    let started = Instant::now();
    let executable = process_executable_path(pid)?;
    let trace_started = Instant::now();
    let trace = trace_studio(&executable)?;
    let trace_ms = trace_started.elapsed().as_secs_f64() * 1000.0;
    let temporary = temporary_output_path(output, pid)?;
    let result = (|| -> Result<NativeSnapshot> {
        let invoke_started = Instant::now();
        let (reported_size, serialize_ms) = invoke_helper(pid, trace, &temporary, studio_title)?;
        let invoke_ms = invoke_started.elapsed().as_secs_f64() * 1000.0;
        let expected_roots = NativeSnapshotRoots {
            exact_service: None,
            containing_service: service,
        };
        let (instance_count, validate_ms) =
            finalize_native_snapshot(&temporary, output, reported_size, expected_roots)?;
        Ok(NativeSnapshot {
            instance_count,
            output_size: reported_size,
            trace_ms,
            discover_ms: 0.0,
            helper_ms: 0.0,
            invoke_ms,
            validate_ms,
            context_ms: 0.0,
            collect_ms: 0.0,
            serialize_ms,
            write_ms: 0.0,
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

fn command_output(command: &mut Command, label: &str) -> Result<Output> {
    command
        .output()
        .with_context(|| format!("Failed to run {label}"))
}

fn run_command(command: &mut Command, label: &str) -> Result<()> {
    let output = command_output(command, label)?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!("{label} failed: {}", error.trim());
    }
    Ok(())
}

fn studio_bundle_version(studio: &Path) -> Result<u64> {
    let info = studio.join("Contents/Info.plist");
    let output = command_output(
        Command::new("plutil")
            .args(["-extract", "CFBundleVersion", "raw", "-o", "-"])
            .arg(&info),
        "Roblox Studio version check",
    )?;
    if !output.status.success() {
        bail!(
            "Could not read the Roblox Studio version from {}: {}",
            info.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u64>()
        .with_context(|| format!("Invalid Roblox Studio version in {}", info.display()))
}

fn installed_studio_paths() -> Result<[PathBuf; 2]> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    Ok([
        PathBuf::from("/Applications/RobloxStudio.app"),
        PathBuf::from(&home)
            .join("Applications")
            .join("RobloxStudio.app"),
    ])
}

fn studio_engine_executable(studio: &Path) -> PathBuf {
    let patched = studio.join("Contents/MacOS/RobloxStudio.bin");
    if patched.is_file() {
        patched
    } else {
        studio.join("Contents/MacOS/RobloxStudio")
    }
}

fn source_studio_path() -> Result<PathBuf> {
    let candidates = installed_studio_paths()?
        .into_iter()
        .filter(|path| {
            let macos = path.join("Contents/MacOS");
            macos.join("RobloxStudio").is_file() || macos.join("RobloxStudio.bin").is_file()
        })
        .map(|path| studio_bundle_version(&path).map(|version| (version, path)))
        .collect::<Result<Vec<_>>>()?;
    candidates
        .into_iter()
        .max_by_key(|(version, _)| *version)
        .map(|(_, path)| path)
        .context("RobloxStudio.app was not found in /Applications or ~/Applications")
}

pub fn source_studio_platform_key() -> Result<String> {
    let executable = studio_engine_executable(&source_studio_path()?);
    let output = Command::new("lipo")
        .arg("-archs")
        .arg(&executable)
        .output()
        .context("Failed to inspect the Roblox Studio architecture")?;
    if !output.status.success() {
        bail!("lipo could not inspect {}", executable.display());
    }
    let architectures = String::from_utf8_lossy(&output.stdout);
    let has_architecture = |wanted| {
        architectures
            .split_whitespace()
            .any(|value| value == wanted)
    };
    let has_arm64 = has_architecture("arm64");
    let has_x86_64 = has_architecture("x86_64");
    let current = std::env::consts::ARCH;
    let architecture = if (current == "aarch64" && has_arm64) || (current == "x86_64" && has_x86_64)
    {
        current
    } else if has_arm64 && !has_x86_64 {
        "aarch64"
    } else if has_x86_64 && !has_arm64 {
        "x86_64"
    } else {
        bail!(
            "{} does not contain the {current} architecture required by this Renium build",
            executable.display()
        );
    };
    Ok(format!("macos-{architecture}"))
}

fn legacy_managed_studio_path() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join("Applications/Renium Studio.app"))
}

pub fn patched_studio_path() -> Result<PathBuf> {
    source_studio_path()
}

const PATCH_FORMAT: u32 = 3;
const PATCH_MARKER_NAME: &str = "ReniumStudioPatch.version";
const PATCH_HELPER_NAME: &str = "ReniumStudioHelper.dylib";

#[derive(Clone, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct StudioPatchState {
    format: u32,
    studio: PathBuf,
    bundle_version: u64,
    original_sha256: String,
    #[serde(default)]
    patched_launcher_sha256: String,
    #[serde(default)]
    patched_engine_sha256: String,
}

fn studio_patch_root() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home)
        .join("Library/Application Support/Renium")
        .join("studio-patch"))
}

fn studio_patch_baseline() -> Result<PathBuf> {
    Ok(studio_patch_root()?.join("baseline"))
}

fn studio_patch_journal() -> Result<PathBuf> {
    Ok(studio_patch_root()?.join("journal.json"))
}

fn studio_patch_state_path() -> Result<PathBuf> {
    Ok(studio_patch_baseline()?.join("state.json"))
}

fn studio_native_root() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home)
        .join("Library/Application Support/Renium")
        .join("native"))
}

fn studio_external_helper() -> Result<PathBuf> {
    Ok(studio_native_root()?.join(PATCH_HELPER_NAME))
}

fn studio_external_helper_state() -> Result<PathBuf> {
    Ok(studio_native_root()?.join("helper.version"))
}

fn studio_original_backup() -> Result<PathBuf> {
    Ok(studio_patch_baseline()?.join("RobloxStudio"))
}

fn studio_signature_backup() -> Result<PathBuf> {
    Ok(studio_patch_baseline()?.join("_CodeSignature"))
}

fn studio_launcher(studio: &Path) -> PathBuf {
    studio.join("Contents/MacOS/RobloxStudio")
}

fn studio_patched_engine(studio: &Path) -> PathBuf {
    studio.join("Contents/MacOS/RobloxStudio.bin")
}

fn studio_legacy_patch_helper(studio: &Path) -> PathBuf {
    studio.join("Contents/Frameworks").join(PATCH_HELPER_NAME)
}

fn studio_patch_marker(studio: &Path) -> PathBuf {
    studio.join("Contents/Resources").join(PATCH_MARKER_NAME)
}

fn sha256_file(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};

    let file = File::open(path).with_context(|| format!("Could not read {}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let length = reader
            .read(&mut buffer)
            .with_context(|| format!("Could not read {}", path.display()))?;
        if length == 0 {
            break;
        }
        hasher.update(&buffer[..length]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn expected_patch_signature(state: &StudioPatchState) -> String {
    format!(
        "{}:{}:{}:{}",
        state.format,
        state.bundle_version,
        state.original_sha256,
        sha256_hex(LAUNCHER_BYTES)
    )
}

fn external_helper_is_current() -> bool {
    let Ok(path) = studio_external_helper() else {
        return false;
    };
    let Ok(state_path) = studio_external_helper_state() else {
        return false;
    };
    let Ok(state) = fs::read_to_string(state_path) else {
        return false;
    };
    let Some((source_hash, installed_hash)) = state.trim().split_once(':') else {
        return false;
    };
    source_hash == sha256_hex(HELPER_BYTES)
        && sha256_file(&path).ok().as_deref() == Some(installed_hash)
}

fn install_external_helper() -> Result<()> {
    if external_helper_is_current() {
        return Ok(());
    }
    let root = studio_native_root()?;
    fs::create_dir_all(&root).with_context(|| format!("Could not create {}", root.display()))?;
    let helper = studio_external_helper()?;
    let next = root.join(format!(
        ".{PATCH_HELPER_NAME}.next-{}-{}",
        std::process::id(),
        current_millis()
    ));
    let result = (|| -> Result<()> {
        atomic_write_file(&next, HELPER_BYTES)?;
        fs::set_permissions(&next, fs::Permissions::from_mode(0o755))?;
        run_command(
            Command::new("codesign")
                .args(["--force", "--sign", "-", "--timestamp=none"])
                .arg(&next),
            "Renium Studio helper signing",
        )?;
        run_command(
            Command::new("codesign")
                .args(["--verify", "--strict"])
                .arg(&next),
            "Renium Studio helper signature verification",
        )?;
        fs::rename(&next, &helper)
            .with_context(|| format!("Could not install {}", helper.display()))?;
        let state = format!("{}:{}\n", sha256_hex(HELPER_BYTES), sha256_file(&helper)?);
        atomic_write_file(&studio_external_helper_state()?, state.as_bytes())
    })();
    if result.is_err() {
        let _ = remove_file_if_present(&next);
    }
    result
}

fn read_patch_state() -> Result<Option<StudioPatchState>> {
    let path = studio_patch_state_path()?;
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(&path).with_context(|| format!("Could not read {}", path.display()))?;
    let state = serde_json::from_slice(&bytes)
        .with_context(|| format!("Invalid Renium Studio patch state at {}", path.display()))?;
    Ok(Some(state))
}

fn write_patch_state(path: &Path, state: &StudioPatchState) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(state)?;
    bytes.push(b'\n');
    atomic_write_file(path, &bytes)
}

fn remove_file_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Could not remove {}", path.display())),
    }
}

fn remove_directory_if_present(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("Could not remove {}", path.display())),
    }
}

fn copy_directory(source: &Path, destination: &Path, label: &str) -> Result<()> {
    run_command(Command::new("ditto").arg(source).arg(destination), label)
}

fn studio_bundle_identifier(studio: &Path) -> Result<String> {
    let info = studio.join("Contents/Info.plist");
    let output = command_output(
        Command::new("plutil")
            .args(["-extract", "CFBundleIdentifier", "raw", "-o", "-"])
            .arg(&info),
        "Roblox Studio identifier check",
    )?;
    if !output.status.success() {
        bail!(
            "Could not read the Roblox Studio identifier from {}: {}",
            info.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn verify_unmodified_studio(studio: &Path) -> Result<()> {
    if studio_bundle_identifier(studio)? != "com.Roblox.RobloxStudio" {
        bail!(
            "{} is not an official Roblox Studio bundle",
            studio.display()
        );
    }
    run_command(
        Command::new("codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(studio),
        "Roblox Studio signature verification",
    )
}

fn patch_artifacts_present(studio: &Path) -> bool {
    studio_patched_engine(studio).exists()
        || studio_legacy_patch_helper(studio).exists()
        || studio_patch_marker(studio).exists()
        || fs::read(studio_launcher(studio))
            .ok()
            .as_deref()
            .is_some_and(|bytes| bytes == LAUNCHER_BYTES)
}

fn patch_is_current(studio: &Path, state: &StudioPatchState) -> bool {
    state.format == PATCH_FORMAT
        && state.studio == studio
        && studio_bundle_version(studio).ok() == Some(state.bundle_version)
        && fs::read(studio_patch_marker(studio))
            .ok()
            .is_some_and(|bytes| bytes == expected_patch_signature(state).as_bytes())
        && !state.patched_launcher_sha256.is_empty()
        && sha256_file(&studio_launcher(studio)).ok().as_deref()
            == Some(state.patched_launcher_sha256.as_str())
        && !state.patched_engine_sha256.is_empty()
        && sha256_file(&studio_patched_engine(studio)).ok().as_deref()
            == Some(state.patched_engine_sha256.as_str())
}

// A different HOME (or a second Studio installation) may not own the rollback
// baseline. That does not make a fully signed Renium bundle a partial patch.
// Never capture such a launcher as an original executable or invent a backup.
fn complete_owned_patch(studio: &Path) -> Result<bool> {
    let Ok(marker) = fs::read_to_string(studio_patch_marker(studio)) else {
        return Ok(false);
    };
    let fields: Vec<_> = marker.split(':').collect();
    if fields.len() != 4
        || fields[0].parse::<u32>().ok() != Some(PATCH_FORMAT)
        || fields[1].parse::<u64>().ok() != Some(studio_bundle_version(studio)?)
        || fields[2].len() != 64
        || !fields[2].bytes().all(|b| b.is_ascii_hexdigit())
        || fields[3] != sha256_hex(LAUNCHER_BYTES)
        || !studio_patched_engine(studio).is_file()
    {
        return Ok(false);
    }
    let expected = super::macos_patch::launcher_payload(LAUNCHER_BYTES)
        .context("The bundled Renium launcher has an invalid Mach-O signature layout")?;
    if super::macos_patch::launcher_payload(&fs::read(studio_launcher(studio))?) != Some(expected) {
        return Ok(false);
    }
    verify_unmodified_studio(studio)?; // verify the complete signed bundle, including .bin
    Ok(true)
}

pub(crate) fn studio_patch_status() -> Result<Vec<serde_json::Value>> {
    let baseline = read_patch_state()?;
    let mut statuses = Vec::new();
    for studio in installed_studio_paths()? {
        if !patch_artifacts_present(&studio) {
            continue;
        }
        let recorded = baseline.as_ref().filter(|state| state.studio == studio);
        let complete = if let Some(state) = recorded {
            patch_is_current(&studio, state)
        } else {
            complete_owned_patch(&studio)?
        };
        let rollback = recorded.is_some_and(|state| {
            studio_original_backup()
                .and_then(|path| sha256_file(&path))
                .ok()
                .as_deref()
                == Some(state.original_sha256.as_str())
        });
        statuses.push(serde_json::json!({
            "studio": studio,
            "state": if complete { "complete" } else { "unrecognized" },
            "rollbackAvailable": rollback,
        }));
    }
    Ok(statuses)
}

fn ensure_studio_closed(studio: &Path) -> Result<()> {
    let output = command_output(
        Command::new("ps").args(["-axo", "command="]),
        "Roblox Studio process check",
    )?;
    if !output.status.success() {
        bail!("Could not inspect running Roblox Studio processes");
    }
    let executables = [
        studio_launcher(studio),
        studio_patched_engine(studio),
        studio.join("Contents/MacOS/ReniumStudio"),
        studio.join("Contents/MacOS/RobloxStudio.app/Contents/MacOS/RobloxStudio"),
        studio
            .join("Contents/MacOS/RobloxStudioInstaller.app/Contents/MacOS/RobloxStudioInstaller"),
    ];
    if String::from_utf8_lossy(&output.stdout).lines().any(|line| {
        let line = line.trim_start();
        executables
            .iter()
            .any(|executable| line.starts_with(executable.to_string_lossy().as_ref()))
    }) {
        bail!("Close Roblox Studio before Renium updates its native helper");
    }
    Ok(())
}

fn capture_studio_baseline(studio: &Path) -> Result<StudioPatchState> {
    verify_unmodified_studio(studio)?;
    if patch_artifacts_present(studio) {
        bail!(
            "{} contains an unrecognized partial Renium patch",
            studio.display()
        );
    }
    let root = studio_patch_root()?;
    fs::create_dir_all(&root).with_context(|| format!("Could not create {}", root.display()))?;
    let next = root.join(format!(
        "baseline.next-{}-{}",
        std::process::id(),
        current_millis()
    ));
    fs::create_dir(&next).with_context(|| format!("Could not create {}", next.display()))?;
    let state = StudioPatchState {
        format: PATCH_FORMAT,
        studio: studio.to_path_buf(),
        bundle_version: studio_bundle_version(studio)?,
        original_sha256: sha256_file(&studio_launcher(studio))?,
        patched_launcher_sha256: String::new(),
        patched_engine_sha256: String::new(),
    };
    let result = (|| -> Result<()> {
        fs::copy(studio_launcher(studio), next.join("RobloxStudio"))
            .with_context(|| "Could not back up the Roblox Studio executable")?;
        copy_directory(
            &studio.join("Contents/_CodeSignature"),
            &next.join("_CodeSignature"),
            "Roblox Studio signature backup",
        )?;
        write_patch_state(&next.join("state.json"), &state)?;
        if sha256_file(&next.join("RobloxStudio"))? != state.original_sha256 {
            bail!("Roblox Studio executable backup verification failed");
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&next);
        return Err(error);
    }
    let baseline = studio_patch_baseline()?;
    let previous = root.join("baseline.previous");
    remove_directory_if_present(&previous)?;
    if baseline.exists() {
        fs::rename(&baseline, &previous).with_context(|| {
            format!(
                "Could not move {} to {}",
                baseline.display(),
                previous.display()
            )
        })?;
    }
    if let Err(error) = fs::rename(&next, &baseline) {
        if previous.exists() {
            let _ = fs::rename(&previous, &baseline);
        }
        return Err(error).with_context(|| format!("Could not publish {}", baseline.display()));
    }
    remove_directory_if_present(&previous)?;
    Ok(state)
}

fn extracted_entitlements(executable: &Path) -> Result<String> {
    let output = command_output(
        Command::new("codesign")
            .args(["-d", "--entitlements", ":-"])
            .arg(executable),
        "codesign entitlement extraction",
    )?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!("codesign entitlement extraction failed: {}", error.trim());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    [stdout.as_ref(), stderr.as_ref()]
        .into_iter()
        .find_map(|text| {
            let start = text.find("<?xml").or_else(|| text.find("<plist"))?;
            let relative_end = text[start..].find("</plist>")?;
            let end = start + relative_end + "</plist>".len();
            Some(text[start..end].to_string())
        })
        .context("codesign did not return a readable entitlement property list")
}

fn add_entitlement(mut plist: String, key: &str) -> Result<String> {
    let marker = format!("<key>{key}</key>");
    if let Some(key_start) = plist.find(&marker) {
        let value_start = key_start + marker.len();
        if let Some(relative) = plist[value_start..].find("<false/>") {
            let start = value_start + relative;
            plist.replace_range(start..start + "<false/>".len(), "<true/>");
        }
        return Ok(plist);
    }
    let insert = plist
        .rfind("</dict>")
        .context("Extracted Studio entitlements are not a property-list dictionary")?;
    plist.insert_str(insert, &format!("<key>{key}</key><true/>\n"));
    Ok(plist)
}

fn restore_unmodified_studio(state: &StudioPatchState) -> Result<()> {
    let studio = &state.studio;
    if !studio.is_dir() {
        bail!(
            "Roblox Studio is no longer installed at {}",
            studio.display()
        );
    }
    if studio_bundle_version(studio)? != state.bundle_version {
        bail!("Refusing to restore an older Roblox Studio executable over a newer installation");
    }
    let original = studio_original_backup()?;
    if sha256_file(&original)? != state.original_sha256 {
        bail!("The Roblox Studio rollback executable no longer matches its recorded hash");
    }
    ensure_studio_closed(studio)?;
    let launcher = studio_launcher(studio);
    let temporary = launcher.with_extension("renium-restore");
    remove_file_if_present(&temporary)?;
    fs::copy(&original, &temporary)
        .with_context(|| format!("Could not restore {}", launcher.display()))?;
    fs::set_permissions(&temporary, fs::metadata(&original)?.permissions())?;
    remove_file_if_present(&launcher)?;
    fs::rename(&temporary, &launcher)
        .with_context(|| format!("Could not restore {}", launcher.display()))?;
    remove_file_if_present(&studio_patched_engine(studio))?;
    remove_file_if_present(&studio_legacy_patch_helper(studio))?;
    remove_file_if_present(&studio_patch_marker(studio))?;
    let signature = studio.join("Contents/_CodeSignature");
    remove_directory_if_present(&signature)?;
    copy_directory(
        &studio_signature_backup()?,
        &signature,
        "Roblox Studio signature restore",
    )?;
    verify_unmodified_studio(studio)
}

fn remove_stale_patch_from_updated_studio(state: &StudioPatchState) -> Result<bool> {
    let studio = &state.studio;
    if !studio.is_dir()
        || studio_bundle_version(studio).ok() == Some(state.bundle_version)
        || fs::read(studio_launcher(studio)).ok().as_deref() == Some(LAUNCHER_BYTES)
    {
        return Ok(false);
    }
    ensure_studio_closed(studio)?;
    remove_file_if_present(&studio_patched_engine(studio))?;
    remove_file_if_present(&studio_legacy_patch_helper(studio))?;
    remove_file_if_present(&studio_patch_marker(studio))?;
    verify_unmodified_studio(studio)?;
    remove_directory_if_present(&studio_patch_baseline()?)?;
    remove_file_if_present(&studio_patch_journal()?)?;
    Ok(true)
}

pub fn recover_studio_patch_install() -> Result<()> {
    let journal = studio_patch_journal()?;
    if !journal.is_file() {
        return Ok(());
    }
    let Some(state) = read_patch_state()? else {
        bail!("Renium Studio patch recovery is missing its rollback baseline");
    };
    if remove_stale_patch_from_updated_studio(&state)? {
        return Ok(());
    }
    if patch_is_current(&state.studio, &state) {
        remove_file_if_present(&journal)?;
        return Ok(());
    }
    restore_unmodified_studio(&state)?;
    remove_file_if_present(&journal)
}

fn install_studio_patch(studio: &Path, state: &StudioPatchState) -> Result<()> {
    ensure_studio_closed(studio)?;
    let root = studio_patch_root()?;
    fs::create_dir_all(&root).with_context(|| format!("Could not create {}", root.display()))?;
    write_patch_state(&studio_patch_journal()?, state)?;
    let entitlements = root.join("entitlements.plist");
    let result = (|| -> Result<()> {
        let mut entitlement_text = extracted_entitlements(&studio_original_backup()?)?;
        for key in [
            "com.apple.security.cs.allow-dyld-environment-variables",
            "com.apple.security.cs.disable-library-validation",
            "com.apple.security.cs.allow-unsigned-executable-memory",
            "com.apple.security.cs.disable-executable-page-protection",
        ] {
            entitlement_text = add_entitlement(entitlement_text, key)?;
        }
        atomic_write_file(&entitlements, entitlement_text.as_bytes())?;
        fs::rename(studio_launcher(studio), studio_patched_engine(studio))
            .with_context(|| format!("Could not prepare {} for Renium", studio.display()))?;
        atomic_write_file(&studio_launcher(studio), LAUNCHER_BYTES)?;
        remove_file_if_present(&studio_legacy_patch_helper(studio))?;
        fs::set_permissions(studio_launcher(studio), fs::Permissions::from_mode(0o755))?;
        atomic_write_file(
            &studio_patch_marker(studio),
            expected_patch_signature(state).as_bytes(),
        )?;
        run_command(
            Command::new("codesign")
                .args(["--force", "--sign", "-"])
                .arg(studio_launcher(studio)),
            "Renium Studio launcher signing",
        )?;
        run_command(
            Command::new("codesign")
                .args([
                    "--force",
                    "--sign",
                    "-",
                    "--options",
                    "runtime",
                    "--entitlements",
                ])
                .arg(&entitlements)
                .arg(studio_patched_engine(studio)),
            "Roblox Studio executable signing",
        )?;
        run_command(
            Command::new("codesign")
                .args([
                    "--force",
                    "--sign",
                    "-",
                    "--options",
                    "runtime",
                    "--entitlements",
                ])
                .arg(&entitlements)
                .arg(studio),
            "Roblox Studio app signing",
        )?;
        run_command(
            Command::new("codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(studio),
            "Patched Roblox Studio signature verification",
        )?;
        let mut installed_state = state.clone();
        installed_state.patched_launcher_sha256 = sha256_file(&studio_launcher(studio))?;
        installed_state.patched_engine_sha256 = sha256_file(&studio_patched_engine(studio))?;
        write_patch_state(&studio_patch_state_path()?, &installed_state)?;
        Ok(())
    })();
    let _ = remove_file_if_present(&entitlements);
    if let Err(error) = result {
        return match restore_unmodified_studio(state) {
            Ok(()) => Err(error).context("The original Roblox Studio app was restored"),
            Err(rollback) => {
                Err(error).context(format!("Roblox Studio patch rollback failed: {rollback:#}"))
            }
        };
    }
    remove_file_if_present(&studio_patch_journal()?)
}

fn remove_legacy_managed_studio() -> Result<()> {
    let legacy = legacy_managed_studio_path()?;
    if legacy.join("Contents/MacOS/ReniumStudio").is_file()
        && legacy
            .join("Contents/Resources/ReniumStudio.version")
            .is_file()
    {
        ensure_studio_closed(&legacy)?;
        remove_directory_if_present(&legacy)?;
    }
    let parent = legacy
        .parent()
        .context("Legacy Renium Studio path has no parent")?;
    if parent.is_dir() {
        for entry in fs::read_dir(parent)? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(".Renium Studio.transaction-"))
            {
                remove_directory_if_present(&entry.path())?;
            }
        }
    }
    Ok(())
}

fn clear_studio_patch_state() -> Result<()> {
    let patch_root = studio_patch_root()?;
    remove_directory_if_present(&patch_root)?;
    if let Some(renium_root) = patch_root.parent() {
        let _ = fs::remove_dir(renium_root);
    }
    Ok(())
}

fn remove_external_helper() -> Result<()> {
    let native_root = studio_native_root()?;
    remove_directory_if_present(&native_root)?;
    if let Some(renium_root) = native_root.parent() {
        let _ = fs::remove_dir(renium_root);
    }
    Ok(())
}

pub struct StudioPatchRemoval {
    active: bool,
}

impl StudioPatchRemoval {
    pub fn rollback(self) -> Result<()> {
        if self.active {
            setup_studio_patch(false)?;
        }
        Ok(())
    }

    pub fn commit(self) -> Result<()> {
        if self.active {
            clear_studio_patch_state()?;
        }
        remove_external_helper()?;
        remove_legacy_managed_studio()
    }
}

pub fn begin_studio_patch_removal() -> Result<StudioPatchRemoval> {
    recover_studio_patch_install()?;
    let state = read_patch_state()?;
    for studio in installed_studio_paths()? {
        if patch_artifacts_present(&studio)
            && state.as_ref().is_none_or(|state| state.studio != studio)
        {
            bail!(
                "Cannot restore {}: its original rollback baseline is missing. Reinstall that Studio app before uninstalling the native helper",
                studio.display()
            );
        }
    }
    if let Some(state) = state.as_ref() {
        if remove_stale_patch_from_updated_studio(state)? {
            return Ok(StudioPatchRemoval { active: false });
        }
        if patch_artifacts_present(&state.studio) {
            write_patch_state(&studio_patch_journal()?, state)?;
            restore_unmodified_studio(state)?;
            remove_file_if_present(&studio_patch_journal()?)?;
        }
    }
    Ok(StudioPatchRemoval {
        active: state.is_some(),
    })
}

pub fn setup_studio_patch(dry_run: bool) -> Result<PathBuf> {
    if HELPER_BYTES.is_empty() || LAUNCHER_BYTES.is_empty() {
        bail!("This Renium build does not contain macOS Studio helper artifacts");
    }
    let studio = source_studio_path()?;
    if dry_run {
        return Ok(studio);
    }
    recover_studio_patch_install()?;
    install_external_helper()?;
    if read_patch_state()?.is_none_or(|state| state.studio != studio)
        && complete_owned_patch(&studio)?
    {
        return Ok(studio);
    }
    if let Some(state) = read_patch_state()? {
        if patch_is_current(&studio, &state) {
            return Ok(studio);
        }
        if state.studio != studio && state.studio.is_dir() && patch_artifacts_present(&state.studio)
        {
            write_patch_state(&studio_patch_journal()?, &state)?;
            restore_unmodified_studio(&state)?;
            clear_studio_patch_state()?;
        } else if remove_stale_patch_from_updated_studio(&state)? {
        } else if state.studio == studio && patch_artifacts_present(&studio) {
            write_patch_state(&studio_patch_journal()?, &state)?;
            restore_unmodified_studio(&state)?;
        }
    }
    let state = capture_studio_baseline(&studio)?;
    install_studio_patch(&studio, &state)?;
    remove_legacy_managed_studio()?;
    Ok(studio)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_notice_flag_resolves_static_descriptor_and_rejects_readonly_or_non_bool() {
        let base = 0x1_0000_0000u64;
        let text = MachSection {
            address: base + 0x1000,
            size: 0x100,
            offset: 0x1000,
            stub_size: 0,
        };
        let cstring = MachSection {
            address: base + 0x2000,
            size: 0x100,
            offset: 0x2000,
            stub_size: 0,
        };
        let data_const = MachSection {
            address: base + 0x3000,
            size: 0x100,
            offset: 0x3000,
            stub_size: 0,
        };
        let data = MachSection {
            address: base + 0x4000,
            size: 0x100,
            offset: 0x4000,
            stub_size: 0,
        };
        let mut bytes = vec![0u8; 0x4100];
        bytes[0x2000..0x2000 + PACKAGE_NOTICE_FLAG.len()].copy_from_slice(PACKAGE_NOTICE_FLAG);
        let name_addr = base + 0x2000;
        let name_len = (PACKAGE_NOTICE_FLAG.len() - 1) as u64;
        let storage_addr = base + 0x4020;
        // Static descriptor in __DATA_CONST pointing to writable __DATA storage.
        bytes[0x3010..0x3018].copy_from_slice(&name_addr.to_le_bytes());
        bytes[0x3018..0x3020].copy_from_slice(&name_len.to_le_bytes());
        bytes[0x3020..0x3028].copy_from_slice(&storage_addr.to_le_bytes());
        bytes[0x3028..0x3030].copy_from_slice(&1u64.to_le_bytes());
        // Flag object itself in __DATA (value byte = 0, followed by name ptr/len).
        bytes[0x4028..0x4030].copy_from_slice(&name_addr.to_le_bytes());
        bytes[0x4030..0x4038].copy_from_slice(&name_len.to_le_bytes());

        let resolve = |buf: &[u8]| {
            package_notice_flag_rva(&MachImage {
                bytes: buf,
                cpu: CPU_TYPE_ARM64,
                image_base: base,
                image_uuid: [0; 16],
                text,
                sections: vec![text, cstring, data_const, data],
                writable_segments: vec![(base + 0x4000, 0x100)],
                function_starts: vec![base + 0x1000],
            })
        };
        assert_eq!(resolve(&bytes).unwrap(), 0x4020);

        // Non-bool value type (high u32 != 0) must be rejected.
        let mut non_bool = bytes.clone();
        non_bool[0x3028..0x3030].copy_from_slice(&0x2_0000_0002u64.to_le_bytes());
        assert!(resolve(&non_bool).is_err());

        // Non-boolean initial byte (> 1) must be rejected.
        let mut bad_init = bytes.clone();
        bad_init[0x4020] = 2;
        assert!(resolve(&bad_init).is_err());

        // Storage pointing into read-only __DATA_CONST must be rejected.
        let mut readonly = bytes;
        readonly[0x3020..0x3028].copy_from_slice(&(base + 0x3040).to_le_bytes());
        assert!(resolve(&readonly).is_err());
    }
}
