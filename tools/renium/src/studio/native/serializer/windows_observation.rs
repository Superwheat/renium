//! Guard-owned attribute observation. One engine subscription, no Instance walk.
use super::*;
// Observation retains its v1 response; capture has a v2 context receipt.
const OBSERVATION_HEADER_SIZE: usize = 320;
#[test]
fn attribute_observation_and_its_connections_keep_their_owners() {
    for test in [
        "renium-attribute-observation-test.exe",
        "renium-signal-append-test.exe",
    ] {
        let status = crate::system::tools::hidden_command(Path::new(env!("OUT_DIR")).join(test))
            .status()
            .expect("run the native ownership tests");
        assert!(status.success(), "{test} failed: {status}");
    }
}
#[test]
fn an_observation_that_ended_with_studio_says_so() {
    let answer = crate::tests::support::temp_dir("ended-observation").join("answer");
    let mut header = [0; OBSERVATION_HEADER_SIZE];
    for (at, value) in [(0, CAPTURE_HEADER_MAGIC), (4, 1), (8, 2)] {
        put_u32(&mut header, at, value);
    }
    fs::write(&answer, header).unwrap();
    let ended = std::thread::spawn(|| ());
    let mut guard = AttributeGuard {
        stop: event(true).unwrap(),
        thread: Some(Handle(ended.into_raw_handle())),
        transport: fs::File::open(&answer).unwrap(),
    };
    let error = guard.finish().unwrap_err().to_string();
    assert_eq!(error, ended_text(BridgeTarget::Edit));
}
use std::io::{self, Seek, SeekFrom};
#[cfg(test)]
use std::os::windows::io::IntoRawHandle;
use std::sync::Arc;
use windows_sys::Win32::Foundation::{
    DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle,
};
use windows_sys::Win32::System::Threading::{CreateEventW, GetCurrentProcess, SetEvent};
#[derive(Clone)]
pub(super) struct Prepared {
    trace: signals::ObservationTrace,
    relay: signals::RelayTrace,
    code: Arc<Vec<(usize, Vec<u8>)>>,
}
static SIGNALS: PerBuild<Prepared> = PerBuild::new();

pub(super) fn prepared(path: &Path) -> Result<Prepared> {
    SIGNALS.get(path, |image| {
        let trace = signals::observation(image)?;
        let relay = signals::relay(image)?;
        let code = trace
            .functions
            .iter()
            .chain([&relay.invoker, &relay.fire])
            .map(|&rva| {
                let offset = image.rva_to_offset(rva)?;
                let (_, end) = image.function_bounds(offset)?;
                Ok((rva, image.bytes[offset..end].to_vec()))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Prepared {
            trace,
            relay,
            code: Arc::new(code),
        })
    })
}

pub(super) fn probe(memory: &ProcessMemory, studio: &ModuleEntry) -> Result<serde_json::Value> {
    let binding = prepared(&studio.path)?;
    for (rva, code) in binding.code.iter() {
        anyhow::ensure!(
            memory.read_vec(studio.base + rva, code.len())? == *code,
            "Loaded Studio attribute signal code changed"
        );
    }
    Ok(
        serde_json::json!({"validatedFunctions": binding.code.iter().map(|(rva, _)| *rva).collect::<Vec<_>>(),
            "signalOffset": binding.trace.signal_offset, "appendAbi": binding.trace.append_abi as u32,
            "relay": {"invokerRva": binding.relay.invoker, "slot": binding.relay.slot,
                "memberField": binding.relay.member_field, "fireRva": binding.relay.fire}}),
    )
}

struct Handle(HANDLE);
// Event/thread handles have no thread affinity.
unsafe impl Send for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
fn event(manual_reset: bool) -> Result<Handle> {
    let handle = unsafe { CreateEventW(null(), i32::from(manual_reset), 0, null()) };
    anyhow::ensure!(
        !handle.is_null(),
        "Cannot create attribute observation event: {}",
        io::Error::last_os_error()
    );
    Ok(Handle(handle))
}
struct RemoteHandles<'a> {
    memory: &'a ProcessMemory,
    values: Vec<HANDLE>,
}
impl RemoteHandles<'_> {
    fn duplicate(&mut self, local: &Handle) -> Result<usize> {
        self.memory.ensure_writes_verified()?;
        let mut target = null_mut();
        anyhow::ensure!(
            unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    local.0,
                    self.memory.handle,
                    &mut target,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            } != 0,
            "Cannot share observation event: {}",
            io::Error::last_os_error()
        );
        self.values.push(target);
        Ok(target as usize)
    }
}
impl Drop for RemoteHandles<'_> {
    fn drop(&mut self) {
        for handle in &self.values {
            let mut local = null_mut();
            if unsafe {
                DuplicateHandle(
                    self.memory.handle,
                    *handle,
                    GetCurrentProcess(),
                    &mut local,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE,
                )
            } != 0
            {
                unsafe {
                    CloseHandle(local);
                }
            }
        }
    }
}

pub(crate) struct AttributeGuard {
    stop: Handle,
    thread: Option<Handle>,
    transport: fs::File,
}

impl AttributeGuard {
    fn header(&mut self) -> Result<[u8; OBSERVATION_HEADER_SIZE]> {
        self.transport.seek(SeekFrom::Start(0))?;
        let mut header = [0; OBSERVATION_HEADER_SIZE];
        self.transport.read_exact(&mut header)?;
        anyhow::ensure!(
            read_u32(&header, 0)? == CAPTURE_HEADER_MAGIC && read_u32(&header, 4)? == 1,
            "Invalid attribute observation response"
        );
        Ok(header)
    }
    pub(crate) fn finish(&mut self) -> Result<()> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        unsafe {
            SetEvent(self.stop.0);
        }
        // The cleanup has a 2 s queue bound.
        anyhow::ensure!(
            unsafe { WaitForSingleObject(thread.0, 4500) } == WAIT_OBJECT_0,
            "Studio attribute observation did not finish; export was not accepted"
        );
        let mut exit = 0;
        anyhow::ensure!(
            unsafe { GetExitCodeThread(thread.0, &mut exit) } != 0,
            "Cannot read attribute observation completion"
        );
        let header = self.header()?;
        anyhow::ensure!(
            exit == 0 && read_u32(&header, 8)? == 4 && read_u32(&header, 12)? == 0,
            "{}",
            refusal(&header[64..])
        );
        Ok(())
    }
}
impl Drop for AttributeGuard {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

pub(crate) fn begin_attribute_guard(
    pid: u32,
    title: &str,
    services: &[String],
) -> Result<AttributeGuard> {
    begin_observation(pid, title, services, None)
}

pub(crate) fn begin_attribute_relay(
    pid: u32,
    title: &str,
    services: &[String],
    relay_path: &[String],
) -> Result<AttributeGuard> {
    begin_observation(pid, title, services, Some(relay_path))
}

fn begin_observation(
    pid: u32,
    title: &str,
    services: &[String],
    relay_path: Option<&[String]>,
) -> Result<AttributeGuard> {
    let memory = ProcessMemory::open_with_access(pid, PROCESS_DUP_HANDLE)?;
    let search = memory.search();
    memory.authorize(NativeOperation::AttributeObservation, title)?;
    let modules = memory.modules()?;
    let studio = modules.first().context("No Studio module")?;
    anyhow::ensure!(
        is_studio_program(&studio.name),
        "Attribute observation target is not Studio"
    );
    let window = capture_window(pid, title)?;
    let layout = package_layout(&studio.path)?;
    verify_loaded_image(&memory, studio, layout.image_stamp)?;
    let mut model = active_data_model(pid, &memory, studio, &layout, title)?;
    let prepared = prepared(&studio.path)?;
    for (rva, code) in prepared.code.iter() {
        anyhow::ensure!(
            memory.read_vec(studio.base + rva, code.len())? == *code,
            "Loaded Studio attribute signal code changed"
        );
    }
    let descriptor = find_class_member_descriptor(
        &memory,
        model.outer + model.layout.data_model_instance,
        model.layout,
        "Attributes",
    )?;
    let context = data_model_task_context(&memory, studio, &layout, &model)?;
    properties::verified_code(
        &memory,
        studio,
        &layout,
        studio.base + layout.tasks.submit,
        64,
    )?;
    let parent = properties::parent_offset(&memory, &model)?;
    let roots = model
        .roots
        .iter()
        .map(|entry| {
            Ok((
                *entry,
                read_instance_class(&memory, entry.instance, model.layout)
                    .context("Service class changed")?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let relay = relay_path
        .map(|path| -> Result<_> {
            anyhow::ensure!(
                path.len() == 2
                    && path[0] == "CoreGui"
                    && path[1].starts_with("ReniumAttributeJournal_"),
                "Invalid native attribute relay path"
            );
            let ancestors = properties::resolve_path(&memory, &model, path, &[1, 1])?;
            let target = *ancestors
                .last()
                .context("Native attribute relay is missing")?;
            anyhow::ensure!(
                read_instance_class(&memory, target.instance, model.layout).as_deref()
                    == Some("ObjectValue"),
                "Native attribute relay changed class"
            );
            let changed =
                find_class_member_descriptor(&memory, target.instance, model.layout, "Changed")?;
            anyhow::ensure!(
                read_rtti_type(&memory, changed, studio.base, studio.size)
                    .is_some_and(|kind| kind.starts_with(signals::RELAY)),
                "Native attribute relay signature changed"
            );
            let relay = prepared.relay;
            let vtable = memory.read_u64(changed)? as usize;
            anyhow::ensure!(
                vtable == studio.base + relay.vtable
                    && memory.read_u64(vtable + relay.slot * 8)? as usize
                        == studio.base + relay.invoker,
                "Loaded native attribute relay invoker changed"
            );
            let offset = memory.read_u32(changed + relay.member_field)? as usize;
            anyhow::ensure!(
                (8..0x1000).contains(&offset) && offset.is_multiple_of(8),
                "Native attribute relay member changed"
            );
            Ok((target, offset, studio.base + relay.fire))
        })
        .transpose()?;
    model.roots = select_capture_roots(&roots, services)?;
    let serializer = serializer_trace(&studio.path)?;
    drop(search);
    let helper = ensure_helper_loaded(&memory, &modules)?;
    let entry = helper.export("ReniumObserveAttributesLease")?;
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce)
        .map_err(|error| anyhow::anyhow!("Cannot create observation nonce: {error}"))?;
    let directory = std::env::temp_dir().join("renium-native");
    fs::create_dir_all(&directory)?;
    let path = directory.join(format!(
        "attributes-{pid}-{:032x}.tmp",
        u128::from_le_bytes(nonce)
    ));
    let transport = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(7)
        .custom_flags(0x04000000)
        .open(&path)?;
    let stop = event(true)?;
    let ready = event(true)?;
    let host = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, std::process::id()) };
    anyhow::ensure!(
        !host.is_null(),
        "Cannot observe native host lifetime: {}",
        io::Error::last_os_error()
    );
    let host = Handle(host);
    let mut duplicates = RemoteHandles {
        memory: &memory,
        values: Vec::new(),
    };
    let mut params = build_parameters(studio.base, serializer, &model, &path, true)?;
    params.resize(PARAM_SIZE + 112, 0);
    // The bounded field offset occupies the low word of the original slot;
    // its former zero high word now identifies the structurally proven ABI.
    put_u32(
        &mut params,
        PARAM_SIZE,
        u32::try_from(prepared.trace.signal_offset)?,
    );
    put_u32(
        &mut params,
        PARAM_SIZE + 4,
        prepared.trace.append_abi as u32,
    );
    if let Some((target, offset, fire)) = relay {
        for (field, value) in [
            (PARAM_SIZE + 72, target.instance),
            (PARAM_SIZE + 80, target.owner),
            (PARAM_SIZE + 88, offset),
            (PARAM_SIZE + 96, fire),
        ] {
            put_u64(&mut params, field, value);
        }
    }
    for (offset, value) in [
        (PARAM_TASK_CONTEXT, context),
        (PARAM_SUBMIT_TASK, studio.base + layout.tasks.submit),
        (PARAM_WINDOW, window.0),
        (PARAM_SIZE + 8, studio.base + prepared.trace.ensure),
        (PARAM_SIZE + 16, studio.base + prepared.trace.allocate),
        (PARAM_SIZE + 24, studio.base + prepared.trace.append),
        (PARAM_SIZE + 32, studio.base + prepared.trace.disconnect),
        (PARAM_SIZE + 40, studio.base + prepared.trace.assign),
        (PARAM_SIZE + 48, descriptor),
        (PARAM_SIZE + 56, duplicates.duplicate(&stop)?),
        (PARAM_SIZE + 64, duplicates.duplicate(&ready)?),
        (PARAM_SIZE + 104, duplicates.duplicate(&host)?),
    ] {
        put_u64(&mut params, offset, value);
    }
    put_u32(&mut params, PARAM_PROCESS_ID, pid);
    put_u32(&mut params, PARAM_PARENT_OFFSET, u32::try_from(parent)?);
    let mut remote = memory.allocate(params.len())?;
    memory.write(remote.address, &params)?;
    anyhow::ensure!(
        capture_window(pid, title)? == window,
        "Studio window changed before attribute observation"
    );
    let thread = memory
        .start_thread(entry, remote.address)
        .context("Cannot start attribute observation")?;
    remote.address = 0;
    duplicates.values.clear(); // Worker owns the duplicates and its input.
    let mut guard = AttributeGuard {
        stop,
        thread: Some(Handle(thread)),
        transport,
    };
    anyhow::ensure!(
        unsafe { WaitForSingleObject(ready.0, 2500) } == WAIT_OBJECT_0,
        "Studio did not arm attribute observation before its deadline"
    );
    let header = guard.header()?;
    anyhow::ensure!(read_u32(&header, 8)? == 2, "{}", refusal(&header[64..]));
    Ok(guard)
}
