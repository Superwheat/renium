//! macOS reflection discovery lives in the Rust host. The in-process helper
//! performs bounded memory copies and owns only the engine's C++ ABI calls.
use super::super::functions::FunctionInput;
use super::super::macos_deadline;
use super::super::{NativeOperationUnavailable, TaskContextUnavailable};
use super::image::Member;
use super::lookup::{Bound, Build};
use super::*;
use crate::studio::native::field_batch::{self, NativeFieldValue, NativePropertyPath};
use crate::system::LockRecover;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, hash_map::Entry};
use std::sync::{Arc, Mutex, OnceLock};

#[path = "macos_studio_action.rs"]
pub(super) mod studio_action;

#[cfg(test)]
#[path = "macos_world.rs"]
mod world;

#[path = "macos_history.rs"]
mod history;

#[path = "macos_drawn.rs"]
mod drawn;
pub(in super::super) use drawn::platform_studio_drawn;
#[path = "macos_property_batch.rs"]
mod batch;
pub(crate) use batch::NativePropertyBatch;

#[path = "macos_input.rs"]
pub(super) mod input;
#[path = "macos_packages.rs"]
mod packages;
pub(in super::super) use packages::platform_package_action;

#[path = "macos_texture_memory.rs"]
mod texture_memory;
pub(crate) use texture_memory::set_permission;

#[path = "macos_terrain.rs"]
mod terrain;
pub(crate) use terrain::{NativeTerrain, prepare_terrain};
#[path = "macos_terrain_observation.rs"]
mod terrain_observation;
pub(crate) use terrain_observation::observe_terrain;
#[path = "macos_observation.rs"]
mod observation;
pub(crate) use observation::{AttributeGuard, begin_attribute_relay};

fn probe_descriptor(pid: u32, title: &str, timeout: Duration) -> Result<serde_json::Value> {
    let operation = NativeOperation::DescriptorBinding;
    let result = probe_operation(pid, title, operation, timeout);
    super::super::probes::record(pid, operation, &result);
    result
}

/// The lookups of an operation, on the members a running Studio holds, and
/// whether that Studio still has the code they found.
pub(super) fn probe_operation(
    pid: u32,
    title: &str,
    operation: NativeOperation,
    timeout: Duration,
) -> Result<serde_json::Value> {
    let path: &[&str] = match operation {
        NativeOperation::TaskQueue
        | NativeOperation::Capture
        | NativeOperation::DescriptorBinding => &["Workspace"],
        NativeOperation::FunctionCalls => &["HttpRbxApiService"],
        NativeOperation::PublishAs => &["StudioPublishService"],
        NativeOperation::PackageActions => &["PackageUIService"],
        NativeOperation::History | NativeOperation::AttributeObservation => {
            &["ChangeHistoryService"]
        }
        NativeOperation::Terrain | NativeOperation::TerrainObservation => &["Workspace", "Terrain"],
        _ => &[],
    };
    let mut memory = Memory::for_process(pid, timeout)?;
    if !path.is_empty() {
        // Found once in a build, outside of the time the preparation gets.
        let _ = memory.build.queue();
        // Validate the retained context without scheduling an empty engine task;
        // each actual operation revalidates it before submitting its own callback.
        macos_deadline::prepare_context(pid, timeout, |budget| {
            prepare_task_context(pid, title, budget)
        })?;
    }
    memory.place = memory.selected_place(title)?;
    let mut target = None;
    let mut resolve = || match target {
        Some(target) => Ok(target),
        None => {
            let path = path.iter().map(|name| name.to_string()).collect::<Vec<_>>();
            let found = resolve_path(&memory, &path, &[])?[0].0;
            anyhow::Ok(*target.insert(found))
        }
    };
    if operation == NativeOperation::History {
        let bytes = history::binding(&memory, resolve()?)?;
        return Ok(serde_json::json!({
            "finish": read_u64(&bytes, 24).map(|finish| finish - memory.place.base),
            "playbackOffset": read_u32(&bytes, 44),
        }));
    }
    let (mut readings, functions) =
        memory
            .build
            .examine(operation, &mut |class, name| match class {
                // A place need not hold one.
                "RBX::ObjectValue" | "RBX::VirtualInputManager" => memory.build.member(class, name),
                _ => memory.reflected(memory.member(resolve()?, name)?),
            })?;
    memory.verified(&functions)?;
    match operation {
        NativeOperation::DescriptorBinding => {
            parent_offset(&memory)?;
        }
        NativeOperation::TerrainObservation => {
            terrain_observation::binding(&memory, resolve()?)?;
        }
        NativeOperation::AttributeObservation => {
            observation::signal(&memory, resolve()?)?;
        }
        NativeOperation::UndoSelection => memory.undo_selection_intact()?,
        NativeOperation::TextureMemory => {
            let (address, needed) = memory.texture_permission()?;
            readings["permission"] = (address - memory.build.image.base).into();
            readings["needed"] = needed.into();
        }
        NativeOperation::PackageNotices => {
            let flag = memory.read(memory.loaded(memory.build.package_flag()?), 1)?[0];
            anyhow::ensure!(flag <= 1, "Package notice flag is not boolean");
            readings["value"] = flag.into();
        }
        _ => {}
    }
    readings["imageBase"] = memory.place.base.into();
    Ok(readings)
}

pub(crate) fn register_history(pid: u32, title: &str, token: &str) -> Result<()> {
    super::super::probes::run(pid, title, NativeOperation::History)?;
    anyhow::ensure!(
        !token.is_empty() && token.len() <= 256,
        "Invalid Studio recording token"
    );
    let mut prepared = prepare_property(
        pid,
        title,
        &["ChangeHistoryService".into()],
        &[],
        "Name",
        field_batch::NATIVE_LIMIT,
    )?;
    let mut binding = if super::super::history_token_registered(pid, "__ReniumInit") {
        prepared.invoke(6)?[16..].to_vec()
    } else {
        vec![0; 80]
    };
    if binding.iter().all(|byte| *byte == 0) {
        let instance = read_u64(&prepared.parameters, 8).unwrap();
        binding = history::binding(&prepared.memory, instance).map_err(|error| {
            crate::studio::native::serializer::HistoryHookUnavailable(format!("{error:#}"))
        })?;
    }
    binding.extend_from_slice(token.as_bytes());
    put32(&mut prepared.parameters, 136, binding.len() as u32);
    prepared.parameters[680..680 + binding.len()].copy_from_slice(&binding);
    prepared.invoke(6)?;
    Ok(())
}

#[cfg(target_arch = "aarch64")]
#[path = "macos_identity.rs"]
mod identity;
#[cfg(target_arch = "aarch64")]
pub(crate) use identity::capture_identities;
#[path = "macos_instances.rs"]
mod instances;
pub(crate) use instances::capture_live_instances;

/// Where a running Studio has its image, the selected place, and in every
/// instance the parts that place showed.
#[derive(Clone, Copy, Default)]
struct Place {
    base: u64,
    root: u64,
    children: u64,
    name: u64,
    class: u64,
    shared: u64,
    model: u64,
}

impl Place {
    fn parse(bytes: &[u8]) -> Result<Self> {
        anyhow::ensure!(
            bytes.len() == 64,
            "Unsupported reflection context; install the matching helper"
        );
        let word = |index: usize| read_u64(bytes, index * 8).unwrap();
        anyhow::ensure!(word(5) != 0, "Studio's instances do not show their class");
        Ok(Self {
            base: word(0),
            root: word(1),
            children: word(3),
            name: word(4),
            class: word(5),
            shared: word(6),
            model: word(7),
        })
    }
}

#[derive(Clone)]
struct Memory {
    pid: u32,
    build: Arc<Build>,
    deadline: Instant,
    place: Place,
}

#[derive(Clone)]
struct MemberEntry {
    header: Arc<[u8]>,
    descriptor: u64,
}
type MemberKey = (u32, u64, String);
static MEMBERS: OnceLock<Mutex<HashMap<MemberKey, MemberEntry>>> = OnceLock::new();

enum StringSource {
    Inline(Vec<u8>),
    Indirect(u64, usize),
}

fn string_source(bytes: &[u8]) -> Option<StringSource> {
    let tag = *bytes.get(23)?;
    if tag & 0x80 == 0 {
        return (tag < 24).then(|| StringSource::Inline(bytes[..usize::from(tag)].to_vec()));
    }
    let length = read_u64(bytes, 8).filter(|size| *size <= 4096)? as usize;
    if length == 0 {
        return Some(StringSource::Inline(Vec::new()));
    }
    let address = read_u64(bytes, 0).filter(|address| *address >= 0x10000)?;
    Some(StringSource::Indirect(address, length))
}

fn name_text(bytes: Vec<u8>) -> Result<String> {
    let text = String::from_utf8(bytes)?;
    anyhow::ensure!(
        !text.bytes().any(|b| b == 0 || b < 9 || (b > 13 && b < 32)),
        "Invalid reflection name text"
    );
    Ok(text)
}

fn member_descriptors(
    class: &[u8],
    mut read: impl FnMut(&[(u64, usize)]) -> Result<Vec<Option<Vec<u8>>>>,
) -> Result<HashMap<String, HashSet<u64>>> {
    anyhow::ensure!(class.len() == 0x218, "Invalid reflection class header");
    let vectors = (0..=0x200)
        .step_by(8)
        .filter_map(|offset| {
            let entries = read_u64(class, offset)?;
            let count = read_u64(class, offset + 8)?;
            let capacity = read_u64(class, offset + 16)?;
            (entries >= 0x10000
                && count > 0
                && count <= 512
                && capacity >= count
                && capacity <= 1024
                && entries.checked_add(count * 16).is_some())
            .then(|| (entries, count as usize * 16))
        })
        .collect::<Vec<_>>();
    let mut descriptors = HashSet::new();
    for bytes in read(&vectors)?.into_iter().flatten() {
        descriptors.extend(bytes.as_chunks::<16>().0.iter().filter_map(|row| {
            read_u64(row, 0).filter(|p| *p >= 0x10000 && p.checked_add(16).is_some())
        }));
    }
    let descriptors = descriptors.into_iter().collect::<Vec<_>>();
    let pointers = read(&descriptors.iter().map(|p| (p + 8, 8)).collect::<Vec<_>>())?;
    let named = descriptors
        .into_iter()
        .zip(pointers)
        .filter_map(|(descriptor, bytes)| {
            let pointer = read_u64(bytes.as_deref()?, 0)?;
            (pointer >= 0x10000 && pointer.checked_add(32).is_some())
                .then_some((descriptor, pointer))
        })
        .collect::<Vec<_>>();
    // Name objects occur at offsets 0 or 8. Read each string header separately:
    // a valid first header must survive an unreadable alternate layout.
    let headers = read(
        &named
            .iter()
            .flat_map(|(_, p)| [(*p, 24), (p + 8, 24)])
            .collect::<Vec<_>>(),
    )?;
    let mut pending = Vec::new();
    let candidates = headers
        .as_chunks::<2>()
        .0
        .iter()
        .map(|headers| {
            headers
                .iter()
                .filter_map(|bytes| string_source(bytes.as_deref()?))
                .filter_map(|source| match source {
                    StringSource::Inline(bytes) => Some(Ok(bytes)),
                    StringSource::Indirect(address, size)
                        if address.checked_add(size as u64).is_some() =>
                    {
                        pending.push((address, size));
                        Some(Err(pending.len() - 1))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let bodies = read(&pending)?;
    let mut members: HashMap<String, HashSet<u64>> = HashMap::new();
    for ((descriptor, _), choices) in named.into_iter().zip(candidates) {
        let name = choices.into_iter().find_map(|choice| {
            let bytes = match choice {
                Ok(bytes) => bytes,
                Err(index) => bodies[index].clone()?,
            };
            name_text(bytes).ok().filter(|name| !name.is_empty())
        });
        if let Some(name) = name {
            members.entry(name).or_default().insert(descriptor);
        }
    }
    Ok(members)
}

impl Memory {
    fn for_process(pid: u32, timeout: Duration) -> Result<Self> {
        let build = Build::of(&process_executable_path(pid)?)?;
        Ok(Self {
            pid,
            build,
            deadline: Instant::now() + timeout,
            place: Place::default(),
        })
    }

    fn selected_place(&self, title: &str) -> Result<Place> {
        Place::parse(&self.request(0, &[0], title)?)
    }

    /// Where this Studio has what its executable has at an address.
    fn loaded(&self, address: u64) -> u64 {
        let image = &self.build.image;
        if image.holds(address) {
            address - image.base + self.place.base
        } else {
            address
        }
    }

    fn in_file(&self, address: u64) -> u64 {
        let image = &self.build.image;
        address
            .checked_sub(self.place.base)
            .and_then(|offset| offset.checked_add(image.base))
            .filter(|address| image.holds(*address))
            .unwrap_or(address)
    }

    /// Where these functions are, whose code has to be the executable's own.
    fn verified(&self, functions: &[u64]) -> Result<Vec<u64>> {
        let code = functions
            .iter()
            .map(|function| {
                self.build
                    .image
                    .running(*function)
                    .context("Studio's function is outside its executable; refusing the call")
            })
            .collect::<Result<Vec<_>>>()?;
        let loaded = functions
            .iter()
            .map(|function| self.loaded(*function))
            .collect::<Vec<_>>();
        let sizes = code.iter().map(|code| code.len());
        let live = self.read_many(&loaded.iter().copied().zip(sizes).collect::<Vec<_>>())?;
        anyhow::ensure!(
            live.iter()
                .zip(&code)
                .all(|(live, code)| live.as_deref() == Some(&**code)),
            "Studio's code differs from its executable; refusing the call"
        );
        Ok(loaded)
    }

    fn undo_selection_intact(&self) -> Result<()> {
        for site in self.build.undo_selection()? {
            let expected = self.build.image.read(site, 4);
            let bytes = self.read(self.loaded(site), 4)?;
            anyhow::ensure!(
                expected.as_deref() == Some(&*bytes)
                    || read_u32(&bytes, 0) == Some(undo_selection::PATCHED),
                "Studio's undo selection differs from its executable"
            );
        }
        Ok(())
    }

    /// A descriptor as this Studio holds it, with the method tables of what it
    /// points to, at the addresses the executable has for them.
    fn reflected(&self, descriptor: u64) -> Result<Arc<Member>> {
        let parts = (0..0x400)
            .step_by(64)
            .map(|offset| (descriptor + offset, 64))
            .collect::<Vec<_>>();
        let mut words = BTreeMap::new();
        for ((at, _), bytes) in parts.iter().zip(self.read_many(&parts)?) {
            let bytes = bytes.unwrap_or_default();
            for (index, word) in bytes.as_chunks::<8>().0.iter().enumerate() {
                words.insert(
                    self.in_file(at + index as u64 * 8),
                    self.in_file(u64::from_le_bytes(*word)),
                );
            }
        }
        let image = &self.build.image;
        let held = words
            .values()
            .copied()
            .filter(|at| {
                (0x10000..1 << 47).contains(at)
                    && at.is_multiple_of(8)
                    && (image.writable(*at) || !image.holds(*at))
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|at| (self.loaded(at), 8))
            .collect::<Vec<_>>();
        for ((at, _), table) in held.iter().zip(self.read_many(&held)?) {
            if let Some(table) = table.and_then(|bytes| read_u64(&bytes, 0)) {
                words
                    .entry(self.in_file(*at))
                    .or_insert(self.in_file(table));
            }
        }
        Ok(Arc::new(Member {
            descriptor: self.in_file(descriptor),
            words,
        }))
    }

    fn table(&self, member: &Member) -> Result<u64> {
        let table = member.word(&self.build.image, member.descriptor);
        Ok(self.loaded(table.context("A reflected member has no method table")?))
    }

    /// What the helper needs to find and use this place's own queue.
    fn queue(&self) -> Result<(u64, Vec<u8>)> {
        let queue = self.build.queue().map_err(|error| {
            anyhow::Error::new(TaskContextUnavailable).context(format!("{error:#}"))
        })?;
        let method = self.verified(&[queue.submit, queue.method])?[1];
        let binding = [queue.manager, method, queue.slot, queue.model];
        Ok((
            queue.submit,
            binding.into_iter().flat_map(u64::to_le_bytes).collect(),
        ))
    }

    fn request(&self, operation: u32, payload: &[u8], title: &str) -> Result<Vec<u8>> {
        self.exchange(operation, payload, title)
            .map(|(answer, _)| answer)
    }

    /// The helper's answer and the connection it came through.
    fn exchange(
        &self,
        operation: u32,
        payload: &[u8],
        title: &str,
    ) -> Result<(Vec<u8>, UnixStream)> {
        let started = Instant::now();
        // Older helpers want a function in every request.
        let (submit, queue) = match operation {
            2 | 4 => self.queue()?,
            _ => (self.build.image.functions[0], Vec::new()),
        };
        let remaining = macos_deadline::remaining(self.deadline, started)
            .context("Protected property discovery exceeded its deadline")?;
        let mut stream = connect_helper(self.pid).context(
            "Studio needs the matching Renium helper; restart the selected Studio window",
        )?;
        // Establish the timeout while connected, before the helper can answer
        // and close. Later refreshes may fail while response bytes remain.
        stream.set_read_timeout(Some(remaining))?;
        stream.set_write_timeout(Some(remaining))?;
        let mut request = Vec::with_capacity(56 + queue.len() + payload.len() + title.len());
        for value in [
            REQUEST_MAGIC,
            match operation {
                2 | 4 => PLAYTEST_REQUEST_VERSION,
                7.. => WINDOW_REQUEST_VERSION,
                _ => REQUEST_VERSION,
            },
            3,
            (queue.len() + payload.len()) as u32,
            title.len() as u32,
            operation,
        ] {
            request.extend_from_slice(&value.to_le_bytes());
        }
        // The helper's command-3 factory field carries the budget, not an RVA.
        // Old helpers ignore the opt-in high bit; untraced calls pay no
        // per-candidate timing cost during cold discovery.
        let phase_timing = if crate::app::output::global_log_enabled(5) {
            1_u64 << 63
        } else {
            0
        };
        request.extend_from_slice(&((remaining.as_millis() as u64) | phase_timing).to_le_bytes());
        request.extend_from_slice(&(submit - self.build.image.base).to_le_bytes());
        request.extend_from_slice(&self.build.image.uuid);
        request.extend_from_slice(&queue);
        request.extend_from_slice(payload);
        request.extend_from_slice(title.as_bytes());
        // The helper of another Renium refuses before it has read a whole
        // request; its answer says so.
        if let Err(error) = stream.write_all(&request)
            && error.kind() != std::io::ErrorKind::BrokenPipe
        {
            return Err(macos_deadline::io_error_until(
                error,
                self.deadline,
                Instant::now(),
            ));
        }
        let stage = match (operation, read_u32(payload, 132)) {
            (4, _) => "context preparation",
            (2, Some(4 | 10)) => "capture task",
            (2, Some(12)) => "property batch task",
            (2, _) => "property task",
            _ => "discovery",
        };
        let mut response = [0; RESPONSE_SIZE];
        self.read_response(&mut stream, &mut response).with_context(|| {
            let recovery = if operation == 2 && matches!(read_u32(payload, 132), Some(2 | 5 | 12)) {
                "; a requested write may still finish, so read the property before retrying"
            } else {
                ""
            };
            format!(
                "Studio reflection operation {operation} ({stage}, PID {}, {} ms elapsed, {} ms remaining) did not return a response before the connection ended or timed out{recovery}",
                self.pid,
                started.elapsed().as_millis(),
                self.deadline.saturating_duration_since(Instant::now()).as_millis(),
            )
        })?;
        if matches!(operation, 0 | 2 | 4) {
            let details = &response[24..];
            let end = details
                .iter()
                .position(|b| *b == 0)
                .unwrap_or(details.len());
            crate::app::output::log_global(
                5,
                format_args!(
                    "[renium] native property transport: pid={} op={operation} title={title:?} wall_us={} helper_us={} status={:?} details={:?}",
                    self.pid,
                    started.elapsed().as_micros(),
                    read_u64(&response, 16).unwrap_or(0),
                    read_u32(&response, 4),
                    String::from_utf8_lossy(&details[..end]),
                ),
            );
        }
        anyhow::ensure!(
            read_u32(&response, 0) == Some(REQUEST_MAGIC),
            "Invalid reflection response magic"
        );
        if read_u32(&response, 4) != Some(0) {
            let error = &response[24..];
            let end = error.iter().position(|b| *b == 0).unwrap_or(error.len());
            if matches!(operation, 2 | 4)
                && error[..end].starts_with(
                    b"macOS DataModel queue context has no verified structural locator;",
                )
            {
                return Err(TaskContextUnavailable.into());
            }
            let error = String::from_utf8_lossy(&error[..end]);
            if is_of_another_helper(&error) {
                return Err(NativeOperationUnavailable(OTHER_HELPER.into()).into());
            }
            return Err(macos_deadline::task_error(
                read_u32(&response, 4).unwrap(),
                format!("Studio reflection transport: {error}"),
            ));
        }
        let limit = if operation == 2 && matches!(read_u32(payload, 132), Some(4 | 10 | 12)) {
            64 * 1024 * 1024
        } else {
            1024 * 1024
        };
        let length = read_u64(&response, 8)
            .filter(|length| *length <= limit)
            .context("Invalid reflection response length")? as usize;
        let mut data = vec![0; length];
        self.read_response(&mut stream, &mut data)
            .context("Studio reflection response was interrupted")?;
        Ok((data, stream))
    }

    fn read_response(&self, stream: &mut UnixStream, buffer: &mut [u8]) -> Result<()> {
        macos_deadline::read_exact_until(buffer, self.deadline, Instant::now, |buffer, timeout| {
            macos_deadline::read_after_timeout_refresh(
                stream.set_read_timeout(Some(timeout)),
                || stream.read(buffer),
            )
        })
    }

    fn read(&self, address: u64, size: usize) -> Result<Vec<u8>> {
        if address < 0x10000 || size == 0 || size > 1024 * 1024 {
            bail!("Invalid bounded reflection address/length");
        }
        let mut payload = address.to_le_bytes().to_vec();
        payload.extend_from_slice(&(size as u32).to_le_bytes());
        let bytes = self.request(1, &payload, "")?;
        anyhow::ensure!(bytes.len() == size, "Incomplete reflection read");
        Ok(bytes)
    }

    fn read_many(&self, requests: &[(u64, usize)]) -> Result<Vec<Option<Vec<u8>>>> {
        let mut results = Vec::with_capacity(requests.len());
        let mut index = 0;
        while index < requests.len() {
            let begin = index;
            let mut size = 0;
            let mut payload = Vec::new();
            for (address, length) in &requests[begin..] {
                anyhow::ensure!(
                    *length > 0 && *length < 1024 * 1024,
                    "Invalid reflection batch length"
                );
                if index - begin == 4096 || size + length + 1 > 1024 * 1024 {
                    break;
                }
                payload.extend_from_slice(&address.to_le_bytes());
                payload.extend_from_slice(&(*length as u32).to_le_bytes());
                size += length + 1;
                index += 1;
            }
            let bytes = self.request(3, &payload, "")?;
            anyhow::ensure!(bytes.len() == size, "Incomplete reflection batch");
            let mut cursor = 0;
            for (_, length) in &requests[begin..index] {
                results.push(
                    (bytes[cursor] == 1).then(|| bytes[cursor + 1..cursor + 1 + length].to_vec()),
                );
                cursor += length + 1;
            }
        }
        Ok(results)
    }

    fn read_each(&self, requests: &[(u64, usize)]) -> Result<Vec<Vec<u8>>> {
        let bytes = self.read_many(requests)?.into_iter();
        bytes
            .map(|bytes| bytes.context("Studio hierarchy changed during lookup"))
            .collect()
    }

    fn pointer(&self, address: u64) -> Result<u64> {
        read_u64(&self.read(address, 8)?, 0).context("Invalid reflection pointer")
    }

    fn string(&self, address: u64) -> Result<String> {
        let bytes = self.read(address, 24)?;
        let text = match string_source(&bytes).context("Invalid reflection string layout")? {
            StringSource::Inline(bytes) => bytes,
            StringSource::Indirect(address, size) => self.read(address, size)?,
        };
        name_text(text)
    }

    fn name(&self, address: u64) -> Result<String> {
        for offset in [0, 8] {
            if let Ok(name) = self.string(address + offset)
                && !name.is_empty()
            {
                return Ok(name);
            }
        }
        bail!("Reflection name is unavailable")
    }

    fn instance_classes(&self, instances: &[(u64, u64)]) -> Result<Vec<String>> {
        let descriptors = self.read_many(
            &instances
                .iter()
                .map(|(p, _)| (p + self.place.class, 8))
                .collect::<Vec<_>>(),
        )?;
        let descriptors = descriptors
            .into_iter()
            .map(|bytes| {
                let bytes = bytes.context("Studio hierarchy changed while reading classes")?;
                Ok((read_u64(&bytes, 0).unwrap(), 0))
            })
            .collect::<Result<Vec<_>>>()?;
        self.instance_names(&descriptors, 8)
    }

    fn instance_names(&self, instances: &[(u64, u64)], offset: u64) -> Result<Vec<String>> {
        let pointers = self.read_many(
            &instances
                .iter()
                .map(|(p, _)| (p + offset, 8))
                .collect::<Vec<_>>(),
        )?;
        let heads = pointers
            .into_iter()
            .map(|bytes| {
                let bytes = bytes.context("Studio hierarchy changed while reading names")?;
                Ok((read_u64(&bytes, 0).unwrap(), 32))
            })
            .collect::<Result<Vec<_>>>()?;
        let headers = self.read_many(&heads)?;
        let mut pending = Vec::new();
        let mut candidates = Vec::with_capacity(headers.len());
        for bytes in headers {
            let bytes = bytes.context("Studio hierarchy changed while reading names")?;
            let mut choices = Vec::new();
            for offset in [0, 8] {
                if let Some(source) = string_source(&bytes[offset..]) {
                    let choice = match source {
                        StringSource::Inline(bytes) => Ok(bytes),
                        StringSource::Indirect(address, size) => {
                            pending.push((address, size));
                            Err(pending.len() - 1)
                        }
                    };
                    choices.push(choice);
                }
            }
            candidates.push(choices);
        }
        let bodies = self.read_many(&pending)?;
        candidates
            .into_iter()
            .map(|choices| {
                let mut empty = false;
                for choice in choices {
                    let bytes = match choice {
                        Ok(bytes) => Some(bytes),
                        Err(index) => bodies[index].clone(),
                    };
                    if let Some(text) = bytes.and_then(|bytes| String::from_utf8(bytes).ok()) {
                        if !text.is_empty() {
                            return Ok(text);
                        }
                        empty = true;
                    }
                }
                if empty {
                    return Ok(String::new());
                }
                bail!("Studio instance names changed or use an unsupported layout; retry the query")
            })
            .collect()
    }

    fn children(&self, parents: &[(u64, u64)]) -> Result<Vec<Vec<(u64, u64)>>> {
        const PIECE: usize = 512 * 1024;
        let held = parents.iter().map(|(at, _)| (at + self.place.children, 8));
        let held = self.read_each(&held.collect::<Vec<_>>())?;
        // An instance that never had a child has no vector.
        let present = held.iter().map(|at| read_u64(at, 0).filter(|at| *at != 0));
        let vectors = present.clone().flatten().map(|at| (at, 24));
        let mut vectors = self.read_each(&vectors.collect::<Vec<_>>())?.into_iter();
        let mut spans = Vec::with_capacity(parents.len());
        for present in present {
            let Some(vector) = present.and_then(|_| vectors.next()) else {
                spans.push((0, 0));
                continue;
            };
            let [begin, end, capacity] = [0, 8, 16].map(|at| read_u64(&vector, at).unwrap());
            let size = end
                .checked_sub(begin)
                .filter(|size| size.is_multiple_of(16) && end <= capacity)
                .context("Invalid reflection children vector")? as usize;
            spans.push((begin, size));
        }
        let mut pieces = (spans.iter())
            .flat_map(|&(begin, size)| {
                (0..size)
                    .step_by(PIECE)
                    .map(move |at| (begin + at as u64, (size - at).min(PIECE)))
            })
            .peekable();
        let mut children = Vec::new();
        // A vector caught while it changes can seem terabytes long, so nothing
        // is listed or read beyond the first piece without children.
        while pieces.peek().is_some() {
            let mut bytes = 0;
            let batch = std::iter::from_fn(|| {
                pieces.next_if(|(_, length)| {
                    bytes += length + 1;
                    bytes <= 2 * PIECE
                })
            });
            for piece in self.read_each(&batch.collect::<Vec<_>>())? {
                for child in piece.as_chunks::<16>().0 {
                    let child = [0, 8].map(|at| read_u64(child, at).unwrap());
                    anyhow::ensure!(
                        !child.contains(&0),
                        "Studio hierarchy changed during lookup"
                    );
                    children.push((child[0], child[1]));
                }
            }
        }
        let mut children = children.into_iter();
        Ok(spans
            .into_iter()
            .map(|(_, size)| children.by_ref().take(size / 16).collect())
            .collect())
    }

    fn member(&self, instance: u64, wanted: &str) -> Result<u64> {
        let class_descriptor = self.pointer(instance + self.place.class)?;
        let class = self.read(class_descriptor, 0x218)?;
        let key = (self.pid, class_descriptor, wanted.to_owned());
        let cached = MEMBERS
            .get()
            .and_then(|cache| cache.lock_recover().get(&key).cloned());
        if let Some(entry) = cached
            && entry.header.as_ref() == class
            && self
                .pointer(entry.descriptor + 8)
                .and_then(|p| self.name(p))
                .as_deref()
                .ok()
                == Some(wanted)
        {
            return Ok(entry.descriptor);
        }
        let members = member_descriptors(&class, |requests| self.read_many(requests))?;
        let matches = members.get(wanted);
        anyhow::ensure!(
            matches.is_some_and(|values| values.len() == 1),
            "Reflection member {wanted} resolved {} candidates",
            matches.map_or(0, HashSet::len)
        );
        let descriptor = *matches.unwrap().iter().next().unwrap();
        let mut cache = MEMBERS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock_recover();
        if cache.len() + members.len() > 1024 {
            cache.clear();
        }
        let header: Arc<[u8]> = Arc::from(class);
        // The scan already resolved every name. Share its class header across
        // unique members instead of rescanning it for the next property/ID.
        for (name, matches) in members.into_iter().take(1024 - cache.len()) {
            if matches.len() == 1 {
                cache.insert(
                    (self.pid, class_descriptor, name),
                    MemberEntry {
                        header: header.clone(),
                        descriptor: *matches.iter().next().unwrap(),
                    },
                );
            }
        }
        Ok(descriptor)
    }
}

pub(crate) struct NativeProperty {
    pub(crate) class_name: String,
    pub(crate) instance_id: String,
    property: String,
    title: String,
    memory: Memory,
    parameters: Vec<u8>,
    writable: bool,
}

impl NativeProperty {
    pub(crate) fn prepare_function(
        &mut self,
        _pid: u32,
        _title: &str,
        name: &str,
        arguments: &[serde_json::Value],
    ) -> Result<()> {
        let input = super::super::functions::input(&self.class_name, name, arguments)?;
        let member = self.function(name)?;
        let call = self.memory.build.call(name, &member)?;
        self.put_call(input, &member, call)
    }

    /// A reflected function of the target.
    fn function(&self, name: &str) -> Result<Arc<Member>> {
        let target = read_u64(&self.parameters, 8).context("Missing function target")?;
        self.memory.reflected(self.memory.member(target, name)?)
    }

    fn put_call(&mut self, mut input: FunctionInput, member: &Member, call: Bound) -> Result<()> {
        let memory = &self.memory;
        let function = memory.verified(&[call.function])?[0];
        let table = memory.table(member)?;
        input.bytes[..8].copy_from_slice(&memory.loaded(member.descriptor).to_le_bytes());
        input.bytes[8..16].copy_from_slice(&table.to_le_bytes());
        input.bytes[16..20].copy_from_slice(&(call.field as u32).to_le_bytes());
        input.bytes[24..32].copy_from_slice(&function.to_le_bytes());
        self.put_input(&input.bytes);
        Ok(())
    }

    pub(crate) fn call_function_answer(&mut self, timeout: Duration) -> Result<serde_json::Value> {
        self.memory.deadline = Instant::now() + timeout;
        let answer = self.invoke(9)?;
        let (refused, text) = answer[16..]
            .split_first()
            .context("Studio's function returned nothing")?;
        let text = std::str::from_utf8(text).context("Function response is not UTF-8")?;
        Ok(serde_json::json!({ "httpError": *refused != 0, "text": text }))
    }

    pub(crate) fn ensure_writable(&self) -> Result<()> {
        anyhow::ensure!(
            self.writable,
            "{}.{} has no supported native setter",
            self.class_name,
            self.property
        );
        Ok(())
    }
    pub(crate) fn remaining(&self) -> Result<Duration> {
        macos_deadline::remaining(self.memory.deadline, Instant::now())
            .context("Protected property operation exceeded its deadline")
    }
    /// Writes what an operation gets besides the property.
    fn put_input(&mut self, input: &[u8]) {
        put32(&mut self.parameters, 136, input.len() as u32);
        self.parameters[680..680 + input.len()].copy_from_slice(input);
    }
    fn invoke(&mut self, operation: u32) -> Result<Vec<u8>> {
        self.begin(operation).map(|(answer, _)| answer)
    }
    /// The answer to an operation and the connection it came through.
    fn begin(&mut self, operation: u32) -> Result<(Vec<u8>, UnixStream)> {
        let started = Instant::now();
        crate::app::output::log_global(
            5,
            format_args!(
                "[renium] native property invoke: pid={} operation={operation} {}.{} title={:?}",
                self.memory.pid, self.class_name, self.property, self.title,
            ),
        );
        let timeout = macos_deadline::task_timeout_ms(self.remaining()?);
        put32(&mut self.parameters, 132, operation);
        put32(&mut self.parameters, 140, timeout);
        let (output, connection) = self
            .memory
            .exchange(2, &self.parameters, &self.title)
            .with_context(|| {
                if operation == 9 {
                    return format!("Could not call {} in {}", self.class_name, self.title);
                }
                let action = match operation {
                    0 => "identify",
                    1 | 3 | 4 | 10 | 11 => "read",
                    12 => "read or write fields such as",
                    _ => "write",
                };
                format!(
                    "Could not {action} {}.{} in {}",
                    self.class_name, self.property, self.title
                )
            })?;
        crate::app::output::log_global(
            5,
            format_args!(
                "[renium] native property invoke completed: {}.{} operation={operation} {:.1}ms",
                self.class_name,
                self.property,
                started.elapsed().as_secs_f64() * 1000.0,
            ),
        );
        anyhow::ensure!(output.len() >= 16, "Incomplete property identity response");
        Ok((output, connection))
    }
    /// Reads or sets as many of the first fields it was prepared for as fit in
    /// one engine task, and gives what each of these held.
    fn run_fields(&mut self) -> Result<Vec<Result<NativeFieldValue>>> {
        field_batch::answers(&self.invoke(12)?[16..])
    }
    pub(crate) fn read(&mut self) -> Result<String> {
        String::from_utf8(self.invoke(1)?[16..].to_vec())
            .context("Property needs a binary value codec; it is not UTF-8 text")
    }
    pub(crate) fn write(&mut self, text: &str) -> Result<String> {
        self.ensure_writable()?;
        anyhow::ensure!(text.len() <= 65536, "Property value exceeds 64 KiB");
        self.put_input(text.as_bytes());
        self.invoke(2)?;
        let deadline = self.memory.deadline;
        let class = self.class_name.clone();
        let property = self.property.clone();
        let result = super::super::macos_write::verify_readback(
            &class,
            &property,
            text,
            || self.read(),
            |pause| {
                if macos_deadline::remaining(deadline, Instant::now())? <= pause {
                    return Err(macos_deadline::DeadlineExceeded.into());
                }
                if !pause.is_zero() {
                    std::thread::sleep(pause);
                }
                Ok(())
            },
        );
        if let Err(error) = &result {
            super::super::probes::record(
                self.memory.pid,
                NativeOperation::DescriptorBinding,
                &Err(anyhow::anyhow!("{error:#}")),
            );
        }
        result
    }
}

fn put32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn put64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

/// The instance at the end of a path, and those above it, nearest first.
fn resolve_path(
    memory: &Memory,
    segments: &[String],
    ordinals: &[usize],
) -> Result<Vec<(u64, u64)>> {
    let path = NativePropertyPath { segments, ordinals };
    batch::resolve_paths(memory, &[path])?.lineage(0)
}

/// The place that holds a relay the plugin made: the one Studio was found to
/// have by `title` before, or another of that title, which takes a search of
/// its whole memory.
fn place_with_relay(memory: &mut Memory, title: &str, relay: &[String]) -> Result<Place> {
    if let Ok(place) = memory.selected_place(title) {
        memory.place = place;
        if resolve_path(memory, relay, &[]).is_ok() {
            return Ok(place);
        }
    }
    place_that_holds(memory, title, relay)
}

/// The one of all places open in this Studio that holds an instance. `title`
/// is what one of them is called, which shows where names are kept.
fn place_that_holds(memory: &mut Memory, title: &str, path: &[String]) -> Result<Place> {
    let mut matches = Vec::new();
    for context in memory.request(5, &[0], title)?.chunks(64) {
        memory.place = Place::parse(context)?;
        if resolve_path(memory, path, &[]).is_ok() {
            matches.push(memory.place);
        }
    }
    anyhow::ensure!(
        matches.len() == 1,
        "{} of the places open in this Studio hold {}",
        matches.len(),
        path.join(".")
    );
    Ok(matches[0])
}

fn parent_offset(memory: &Memory) -> Result<u64> {
    let model = memory.place.root;
    let samples = memory
        .children(&[(model, 0)])?
        .remove(0)
        .into_iter()
        .take(3)
        .map(|(p, _)| memory.read(p, 0x208))
        .collect::<Result<Vec<_>>>()?;
    let offsets = (0..=0x200)
        .step_by(8)
        .filter(|offset| {
            samples.len() == 3 && samples.iter().all(|b| read_u64(b, *offset) == Some(model))
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(
        offsets.len() == 1,
        "Studio parent layout is not uniquely validated; Renium's detector needs updating for this layout"
    );
    Ok(offsets[0] as u64)
}

/// The object that reads an instance's identity, its reading function and the
/// place of that in the object's method table.
fn identity_function(memory: &Memory, instance: u64) -> Result<(u64, u64, u64)> {
    let member = memory.reflected(memory.member(instance, "UniqueId")?)?;
    let (binding, getter) = memory.build.identity(&member)?;
    Ok((
        memory.loaded(binding),
        memory.verified(&[getter.function])?[0],
        getter.slot,
    ))
}

pub(crate) fn prepare_context(pid: u32, title: &str) -> Result<()> {
    probe_descriptor(pid, title, Duration::from_secs(10)).map(|_| ())
}

fn prepare_task_context(pid: u32, title: &str, timeout: Duration) -> Result<()> {
    let mut memory = Memory::for_process(pid, timeout)?;
    memory.place = memory.selected_place(title)?;
    let mut request = Vec::with_capacity(20);
    request.extend_from_slice(&memory.place.model.to_le_bytes());
    request.extend_from_slice(&memory.place.root.to_le_bytes());
    let remaining = macos_deadline::remaining(memory.deadline, Instant::now())?;
    request.extend_from_slice(&macos_deadline::task_timeout_ms(remaining).to_le_bytes());
    let response = memory.request(4, &request, title)?;
    anyhow::ensure!(
        response.is_empty(),
        "Unexpected Studio preparation response"
    );
    Ok(())
}

/// Posts `body` to a Roblox address under the login of Studio and returns the
/// answer with whether it is an HTTP error. `declared` are the HTTP enum items
/// the engine names.
pub(crate) fn studio_post(
    pid: u32,
    title: &str,
    (url, content_type): (&str, &str),
    body: &[u8],
    declared: &serde_json::Value,
) -> Result<serde_json::Value> {
    let prepare = || {
        let mut input = super::super::functions::post_input(url, content_type)?;
        input.validate_enums(declared)?;
        let service = ["HttpRbxApiService".to_string()];
        let timeout = Duration::from_secs(3);
        let mut native = prepare_property(pid, title, &service, &[], "Name", timeout)?;
        let post = native.memory.build.post()?;
        let functions = native.memory.verified(&post.functions)?;
        for word in functions.into_iter().chain([post.response]) {
            input.bytes.extend_from_slice(&word.to_le_bytes());
        }
        native.put_input(&input.bytes);
        native.parameters.extend_from_slice(body);
        Ok(native)
    };
    let mut prepared = prepare().map_err(super::super::functions::not_sent)?;
    prepared.call_function_answer(Duration::from_secs(30))
}

pub(crate) struct PreparedPublishAs {
    pub(crate) window_title: String,
    native: NativeProperty,
}

impl PreparedPublishAs {
    pub(crate) fn publish(mut self) -> Result<String> {
        self.native.call_function_answer(Duration::from_secs(15))?;
        Ok(self.window_title)
    }
}

pub(crate) fn prepare_publish_as(
    pid: u32,
    title: &str,
    universe_id: i64,
    place_id: i64,
    is_publish: bool,
) -> Result<PreparedPublishAs> {
    super::super::probes::run(pid, title, NativeOperation::PublishAs)?;
    let service = ["StudioPublishService".to_string()];
    let timeout = Duration::from_secs(3);
    let mut native = prepare_property(pid, title, &service, &[], "Name", timeout)?;
    let member = native.function("PublishAs")?;
    let (call, none) = native.memory.build.publish_as(&member)?;
    let none = native.memory.read(none, 16)?;
    let kind = read_u64(&none, 0).filter(|_| read_u64(&none, 8) == Some(0));
    let kind = kind.context("Studio's PublishAs has another optional value")?;
    let input = super::super::functions::publish_as_input(
        universe_id,
        place_id,
        0,
        is_publish,
        false,
        false,
        kind,
    )?;
    native.put_call(input, &member, call)?;
    Ok(PreparedPublishAs {
        window_title: title.to_owned(),
        native,
    })
}

pub(crate) fn prepare_property(
    pid: u32,
    title: &str,
    segments: &[String],
    ordinals: &[usize],
    property: &str,
    timeout: Duration,
) -> Result<NativeProperty> {
    prepare(pid, title, segments, ordinals, property, timeout, None)
}

fn prepare(
    pid: u32,
    title: &str,
    segments: &[String],
    ordinals: &[usize],
    property: &str,
    timeout: Duration,
    place: Option<Place>,
) -> Result<NativeProperty> {
    let deadline = Instant::now() + timeout;
    probe_descriptor(pid, title, timeout)?;
    let mut prepared = discover_property(
        pid,
        title,
        segments,
        ordinals,
        property,
        macos_deadline::remaining(deadline, Instant::now())?,
        None,
        place,
    )?;
    let response = prepared.invoke(0)?;
    let identity = response
        .get(..16)
        .context("Studio returned no instance identity")?;
    anyhow::ensure!(identity != [0; 16], "Studio target has no stable identity");
    prepared.instance_id = identity.iter().map(|b| format!("{b:02x}")).collect();
    prepared.parameters[664..680].copy_from_slice(identity);
    Ok(prepared)
}

/// The descriptor of a property, its table, what reads the property as text and
/// what sets it (0 where nothing does), and the places of these two there.
type Accessor = [u64; 6];

fn accessor(memory: &Memory, instance: u64, property: &str) -> Result<Accessor> {
    let descriptor = memory.member(instance, property)?;
    let reflected = memory.reflected(descriptor)?;
    let (get, set) = memory.build.text(&reflected)?;
    let functions = [Some(get), set].into_iter().flatten();
    let functions = functions.map(|method| method.function).collect::<Vec<_>>();
    let functions = memory.verified(&functions)?;
    Ok([
        descriptor,
        memory.table(&reflected)?,
        functions[0],
        functions.get(1).copied().unwrap_or(0),
        get.slot,
        set.map_or(0, |set| set.slot),
    ])
}

/// What the helper is told of a property of the first instance of `lineage`,
/// which goes up from there.
fn task_parameters(
    memory: &Memory,
    lineage: &[(u64, u64)],
    class: u64,
    accessor: &Accessor,
) -> Result<Vec<u8>> {
    let (instance, owner) = lineage[0];
    let (identity_binding, identity_getter, identity_slot) = identity_function(memory, instance)?;
    let [descriptor, table, getter, setter, getter_slot, setter_slot] = *accessor;
    let mut parameters = vec![0; 66216];
    for (offset, value) in [
        (0, memory.place.model),
        (8, instance),
        (16, owner),
        (24, descriptor),
        (32, table),
        (40, class),
        (48, getter),
        (56, setter),
        (64, identity_binding),
        (72, identity_getter),
        (80, memory.place.class),
        (88, memory.place.shared),
        (96, parent_offset(memory)?),
        (104, getter_slot),
        (112, setter_slot),
        (120, identity_slot),
    ] {
        put64(&mut parameters, offset, value);
    }
    put32(&mut parameters, 128, lineage.len() as u32 + 1);
    let above = lineage.iter().map(|(at, _)| *at);
    for (index, at) in above.chain([memory.place.root]).enumerate() {
        put64(&mut parameters, 144 + index * 8, at);
    }
    Ok(parameters)
}

#[allow(clippy::too_many_arguments)]
fn discover_property(
    pid: u32,
    title: &str,
    segments: &[String],
    ordinals: &[usize],
    property: &str,
    timeout: Duration,
    read_class: Option<&str>,
    place: Option<Place>,
) -> Result<NativeProperty> {
    crate::app::output::log_global(
        5,
        format_args!(
            "[renium] native property prepare: pid={pid} path={segments:?} property={property} title={title:?}",
        ),
    );
    let started = Instant::now();
    let mut memory = Memory::for_process(pid, timeout)?;
    let traced = Instant::now();
    memory.place = match place {
        Some(place) => place,
        None => memory.selected_place(title)?,
    };
    let located = Instant::now();
    let lineage = resolve_path(&memory, segments, ordinals)?;
    let instance = lineage[0].0;
    let class_descriptor = memory.pointer(instance + memory.place.class)?;
    let class_name = memory.name(memory.pointer(class_descriptor + 8)?)?;
    anyhow::ensure!(
        read_class.is_none_or(|expected| class_name == expected),
        "Native snapshot target changed class"
    );
    let resolved = Instant::now();
    let accessor = accessor(&memory, instance, property)?;
    let codecs = Instant::now();
    let parameters = task_parameters(&memory, &lineage, class_descriptor, &accessor)?;
    let prepared = NativeProperty {
        class_name,
        instance_id: String::new(),
        property: property.into(),
        title: title.into(),
        memory,
        parameters,
        writable: accessor[3] != 0,
    };
    crate::app::output::log_global(
        5,
        format_args!(
            "[renium] native property discovery phases: {}.{} trace_ms={:.3} context_ms={:.3} path_ms={:.3} codec_ms={:.3} params_ms={:.3}",
            prepared.class_name,
            property,
            traced.duration_since(started).as_secs_f64() * 1000.0,
            located.duration_since(traced).as_secs_f64() * 1000.0,
            resolved.duration_since(located).as_secs_f64() * 1000.0,
            codecs.duration_since(resolved).as_secs_f64() * 1000.0,
            codecs.elapsed().as_secs_f64() * 1000.0,
        ),
    );
    Ok(prepared)
}

#[test]
fn batched_members_preserve_name_layouts_unreadable_entries_and_ambiguity() {
    for vector_offset in [0x40, 0x120, 0x200] {
        let mut class = vec![0; 0x218];
        put64(&mut class, 0x10, 0x90000);
        put64(&mut class, 0x18, u64::MAX);
        put64(&mut class, 0x20, u64::MAX);
        let mut memory: HashMap<(u64, usize), Vec<u8>> = HashMap::new();
        let mut entries = Vec::new();
        for index in 0..200_u64 {
            let descriptor = 0x20000 + index * 0x100;
            let pointer = 0x40000 + index * 0x100;
            entries.extend_from_slice(&descriptor.to_le_bytes());
            entries.extend_from_slice(&0_u64.to_le_bytes());
            if index == 198 {
                continue;
            } // Removed/unreadable descriptor.
            let pointer = if index == 199 { u64::MAX } else { pointer };
            memory.insert((descriptor + 8, 8), pointer.to_le_bytes().to_vec());
            if index == 199 {
                continue;
            } // Invalid address cannot poison the batch.
            let name = if index < 2 {
                "Ambiguous".to_owned()
            } else if index == 197 {
                "Invalid\0Name".to_owned()
            } else {
                format!("Property{index}")
            };
            let mut header = vec![0; 24];
            if index.is_multiple_of(3) {
                let body = 0x80000 + index * 0x100;
                header[..8].copy_from_slice(&body.to_le_bytes());
                header[8..16].copy_from_slice(&(name.len() as u64).to_le_bytes());
                header[23] = 0x80;
                memory.insert((body, name.len()), name.into_bytes());
            } else {
                header[..name.len()].copy_from_slice(name.as_bytes());
                header[23] = name.len() as u8;
            }
            if index.is_multiple_of(2) {
                // A valid 24-byte first layout with no readable second layout.
                memory.insert((pointer, 24), header);
            } else {
                memory.insert((pointer, 24), vec![0xff; 24]);
                memory.insert((pointer + 8, 24), header);
            }
        }
        // Duplicate occurrences of the same descriptor are not ambiguity.
        entries.extend_from_slice(&0x20200_u64.to_le_bytes());
        entries.extend_from_slice(&0_u64.to_le_bytes());
        put64(&mut class, vector_offset, 0x10000);
        put64(&mut class, vector_offset + 8, 201);
        put64(&mut class, vector_offset + 16, 201);
        memory.insert((0x10000, entries.len()), entries);
        let mut batches = 0;
        let members = member_descriptors(&class, |requests| {
            batches += 1;
            assert!(
                requests
                    .iter()
                    .all(|(p, len)| *p >= 0x10000 && p.checked_add(*len as u64).is_some())
            );
            Ok(requests
                .iter()
                .map(|request| memory.get(request).cloned())
                .collect())
        })
        .unwrap();
        assert_eq!(
            batches, 4,
            "Discovery must batch by stage, not by property count"
        );
        assert_eq!(members.len(), 196);
        assert_eq!(members["Ambiguous"].len(), 2);
        assert_eq!(members["Property2"], HashSet::from([0x20200]));
        assert!(!members.contains_key("Property198"));
        assert!(!members.contains_key("Invalid\0Name"));
    }
}

#[cfg(test)]
mod calls {
    use super::super::super::arm64_flow::assembly::RET;
    use super::super::image::sample::Sample;
    use super::super::lookup::Queue;
    use super::*;

    /// Answers for the helper in a Studio that has `build`: with its code, but
    /// for what `changed` holds, with the text it keeps and with what it was
    /// told to call.
    fn helper(build: Arc<Build>, changed: Arc<Mutex<Option<[u8; 4]>>>) {
        let socket = format!("/tmp/renium-studio-{}.sock", std::process::id());
        let _ = std::fs::remove_file(&socket);
        let server = std::os::unix::net::UnixListener::bind(socket).unwrap();
        std::thread::spawn(move || {
            let mut kept = b"before".to_vec();
            for client in server.incoming() {
                let mut client = client.unwrap();
                let mut header = [0; 56];
                client.read_exact(&mut header).unwrap();
                let field = |at| read_u32(&header, at).unwrap();
                let mut asked = vec![0; (field(12) + field(16)) as usize];
                client.read_exact(&mut asked).unwrap();
                let code = |row: &[u8]| {
                    let (at, size) = (read_u64(row, 0).unwrap(), read_u32(row, 8).unwrap());
                    build.image.read(at, size as usize).unwrap().into_owned()
                };
                let mut refused = "";
                let answer = match field(20) {
                    1 => changed
                        .lock_recover()
                        .map_or_else(|| code(&asked), Vec::from),
                    3 => (asked.chunks_exact(12))
                        .flat_map(|row| [vec![1], code(row)].concat())
                        .collect(),
                    2 => {
                        let parameters = &asked[32..];
                        let given = read_u32(parameters, 136).unwrap() as usize;
                        let given = &parameters[680..680 + given];
                        let told = match read_u32(parameters, 132).unwrap() {
                            1 => kept.clone(),
                            2 => {
                                kept = given.to_vec();
                                Vec::new()
                            }
                            9 if given.is_empty() => {
                                refused = "Studio has no such function";
                                Vec::new()
                            }
                            9 => [&[1], given].concat(),
                            other => panic!("{other} was not expected"),
                        };
                        [vec![0; 16], told].concat()
                    }
                    other => panic!("{other} was not expected"),
                };
                let mut response = vec![0; RESPONSE_SIZE];
                put32(&mut response, 0, REQUEST_MAGIC);
                put32(&mut response, 4, u32::from(!refused.is_empty()));
                put32(&mut response, 8, answer.len() as u32);
                response[24..24 + refused.len()].copy_from_slice(refused.as_bytes());
                client.write_all(&[response, answer].concat()).unwrap();
            }
        });
    }

    #[test]
    fn a_mac_studio_is_written_to_asked_and_saved_through_its_helper() {
        if !crate::tests::support::runs_in_its_own_process(
            "studio::native::serializer::macos::properties::calls::a_mac_studio_is_written_to_asked_and_saved_through_its_helper",
        ) {
            return;
        }
        let mut sample = Sample::new();
        let [submit, method, select] = [(); 3].map(|()| sample.function(|_| vec![RET, RET]));
        let queue = Queue {
            submit,
            manager: 8,
            method,
            slot: 16,
            model: 24,
        };
        let build = Build::knowing(sample.image(), queue, vec![select]);
        let changed = Arc::new(Mutex::new(None));
        helper(Arc::clone(&build), Arc::clone(&changed));
        let memory = || Memory {
            pid: std::process::id(),
            deadline: Instant::now() + Duration::from_secs(20),
            place: Place {
                base: build.image.base,
                ..Place::default()
            },
            build: Arc::clone(&build),
        };
        let property = |writable| NativeProperty {
            class_name: "Part".into(),
            instance_id: String::new(),
            property: "Name".into(),
            title: "Place".into(),
            memory: memory(),
            parameters: vec![0; 70_000],
            writable,
        };
        let mut name = property(true);
        assert_eq!(name.read().unwrap(), "before");
        assert_eq!(name.write("after").unwrap(), "after");
        assert_eq!(name.read().unwrap(), "after");
        let told = property(false).write("later").unwrap_err().to_string();
        assert!(told.contains("no supported native setter"), "{told}");
        assert_eq!(name.read().unwrap(), "after");

        let save = |given: &[u8]| {
            let mut native = property(true);
            native.put_input(given);
            let window_title = "Place - Roblox Studio".to_owned();
            PreparedPublishAs {
                window_title,
                native,
            }
            .publish()
        };
        assert_eq!(save(b"this place").unwrap(), "Place - Roblox Studio");
        let told = format!("{:#}", save(b"").unwrap_err());
        assert!(told.contains("Studio has no such function"), "{told}");

        let memory = memory();
        memory.undo_selection_intact().unwrap();
        *changed.lock_recover() = Some(undo_selection::PATCHED.to_le_bytes());
        memory.undo_selection_intact().unwrap();
        *changed.lock_recover() = Some([7; 4]);
        let told = memory.undo_selection_intact().unwrap_err().to_string();
        assert!(told.contains("differs from its executable"), "{told}");
    }
}
