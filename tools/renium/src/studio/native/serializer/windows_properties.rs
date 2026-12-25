//! Protected reflection calls. Discovery and authorization stay in Rust; the
//! helper only owns C++ objects and calls engine methods on the DataModel queue.
use super::*;
use crate::studio::native::field_batch::{self, NativeFieldValue};
pub(super) use crate::studio::native::field_batch::{exact_ordinal_index, validate_property_path};
use accessors::TextCodec;
use std::io::{Read, Seek, SeekFrom};

#[path = "windows_history.rs"]
mod history;

#[path = "windows_functions.rs"]
mod functions;
use crate::studio::native::serializer::functions::{PostPlan, YieldContract};
pub(super) use functions::binding as function_binding;
pub(super) use functions::dispatch_code;

#[path = "windows_terrain.rs"]
mod terrain;
pub(super) use terrain::probe as probe_terrain;
pub(crate) use terrain::{NativeTerrain, prepare_terrain};
#[path = "windows_terrain_observation.rs"]
mod terrain_observation;
pub(crate) use terrain_observation::observe_terrain;

pub(super) fn probe_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
) -> Result<serde_json::Value> {
    let instance = model.outer + model.layout.data_model_instance;
    let descriptor = find_class_member_descriptor(memory, instance, model.layout, "Name")?;
    let (getter, setter) = reflection_functions(memory, studio, layout, descriptor)?;
    let (identity, identity_getter) = identity_binding(memory, studio, layout, model, instance)?;
    let parent = probed_parent(memory, model)?;
    Ok(serde_json::json!({
        "descriptor": descriptor, "getter": getter, "setter": setter,
        "identityBinding": identity, "identityGetter": identity_getter,
        "parentOffset": parent,
    }))
}

pub(super) fn probe_history(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
) -> Result<Vec<u8>> {
    history::probe_binding(memory, studio, layout, model)
}

pub(super) fn probe_terrain_observation(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    model: &ActiveDataModel,
) -> Result<Vec<u8>> {
    terrain_observation::probe_binding(memory, studio, model)
}

pub(super) fn member_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    descriptor: usize,
) -> Result<(usize, usize)> {
    complete_reflection_type(memory, studio, descriptor)
        .context("Member descriptor is not a complete reflection object")?;
    functions::binding(
        memory,
        studio,
        layout,
        descriptor,
        memory.read_u64(descriptor)? as usize,
    )
}

pub(crate) fn register_history(pid: u32, title: &str, token: &str) -> Result<()> {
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
        Duration::from_secs(3),
    )
    .map_err(
        |error| match error.is::<super::super::NativeOperationUnavailable>() {
            true => crate::studio::native::serializer::HistoryHookUnavailable(format!("{error:#}"))
                .into(),
            false => error,
        },
    )?;
    register_history_prepared(&mut prepared, pid, title, token)
}

pub(super) fn register_history_prepared(
    prepared: &mut NativeProperty,
    pid: u32,
    title: &str,
    token: &str,
) -> Result<()> {
    anyhow::ensure!(
        !token.is_empty() && token.len() <= 256,
        "Invalid Studio recording token"
    );
    prepared
        .memory
        .authorize(NativeOperation::History, title)
        .map_err(|error| {
            crate::studio::native::serializer::HistoryHookUnavailable(format!("{error:#}"))
        })?;
    let mut binding = if super::super::history_token_registered(pid, "__ReniumInit") {
        prepared.invoke(6)?;
        prepared.parameters[96..176].to_vec()
    } else {
        vec![0; 80]
    };
    if binding.iter().all(|byte| *byte == 0) || read_u32(&binding, 44)? == 0 {
        binding = history::binding(prepared, pid, title).map_err(|error| {
            crate::studio::native::serializer::HistoryHookUnavailable(format!("{error:#}"))
        })?;
    }
    binding.extend_from_slice(token.as_bytes());
    put_u32(&mut prepared.parameters, 65916, binding.len() as u32);
    prepared.parameters[INPUT..INPUT + binding.len()].copy_from_slice(&binding);
    prepared.invoke(6)?;
    Ok(())
}

pub(super) const SIZE: usize = 132048;
pub(super) const IDENTITY: usize = 65920;
pub(super) const EXPECTED_IDENTITY: usize = 65936;
pub(super) const INPUT: usize = 65952;
const LIMIT: usize = 65536;
const STATUS: usize = 84;
pub(super) const EXCEPTION_CODE: usize = 92;
const ERROR_TEXT: usize = 65632;
const ERROR_END: usize = ERROR_TEXT + 256;

static CODECS: PerBuild<(TextCodec, Functions), usize> = PerBuild::new();
static OUTPUT_READERS: PerBuild<((usize, usize, usize), Functions), usize> = PerBuild::new();
static STRING_INVOKERS: PerBuild<(usize, usize), usize> = PerBuild::new();
static POINTER_FIELDS: PerBuild<BTreeSet<(usize, usize)>, usize> = PerBuild::new();

// Structured native failures preserve the existing public error messages.
#[derive(Debug)]
pub(super) enum NativeError {
    Task(u32, u32, String),
    Unsupported(String),
}
impl std::fmt::Display for NativeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Task(exit, status, message) => write!(
                f,
                "Studio protected property call failed (0x{exit:X}/0x{status:X}): {message}"
            ),
            Self::Unsupported(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for NativeError {}

// ValidPropertyRead allows longer deadlines only for function calls and for
// the fields of many instances.
pub(super) const fn task_timeout_limit_ms(operation: u32) -> u32 {
    match operation {
        9 => 30_000,
        11 => 4_500,
        _ => 3_000,
    }
}

pub(super) fn set_task(parameters: &mut [u8], operation: u32, timeout_ms: u32) {
    put_u32(parameters, 80, timeout_ms);
    put_u32(parameters, STATUS, 0);
    put_u32(parameters, EXCEPTION_CODE, 0);
    put_u32(parameters, 65912, operation);
}

pub(super) fn task_result(exit: u32, parameters: &[u8]) -> Result<()> {
    let status = read_u32(parameters, STATUS)?;
    if exit != 0 || status != 4 {
        let exception = read_u32(parameters, EXCEPTION_CODE)?;
        let mut message = error_text_at(&parameters[..ERROR_END], ERROR_TEXT);
        if message.trim().is_empty() {
            let operation = read_u32(parameters, 65912)?;
            let timeout = read_u32(parameters, 80)?;
            message = match exit {
                0xE401 => format!(
                    "helper rejected operation {operation} before submission (timeout {timeout} ms, limit {} ms)",
                    task_timeout_limit_ms(operation)
                ),
                0xE402 => "Studio DataModel expired before submission".into(),
                0xE406 => "could not create the property task completion event".into(),
                0xE407 => "Studio refused the property task".into(),
                0xE408 | 0xE409 => "property helper threw an exception".into(),
                0xE40F => format!("property task timed out after {timeout} ms"),
                _ => format!("helper returned no detail for operation {operation}"),
            };
        }
        if (0xE412..=0xE417).contains(&status) && read_u32(parameters, 65912).ok() == Some(9) {
            return Err(super::super::functions::FunctionFailure {
                code: status,
                sent: match exception {
                    0 => Some(false),
                    1 => Some(true),
                    _ => None,
                },
                message,
            }
            .into());
        }
        if exception != 0 {
            let description = match exception {
                0xE06D7363 => "C++ exception",
                0xC0000005 => "access violation (invalid memory access)",
                0xC0000006 => "in-page error (memory could not be loaded)",
                0xC000001D => "illegal instruction",
                0xC0000094 => "integer division by zero",
                0xC000008E => "floating-point division by zero",
                0xC00000FD => "stack overflow",
                0x80000002 => "misaligned memory access",
                0x80000003 => "breakpoint",
                _ => "Windows exception",
            };
            message = format!("{description} (0x{exception:08X}): {message}");
        }
        return Err(NativeError::Task(exit, status, message).into());
    }
    Ok(())
}

pub(crate) struct NativeProperty {
    pub(crate) class_name: String,
    pub(crate) instance_id: String,
    property: String,
    memory: std::rc::Rc<ProcessMemory>,
    parameters: Vec<u8>,
    entrypoint: usize,
    deadline: Instant,
}

/// A reflected function and everything a call to it relies on.
struct ReflectedFunction {
    table: usize,
    field: usize,
    function: usize,
    yielded: Option<YieldContract>,
    /// The direct post behind DataModel.HttpPostAsync.
    post: Option<Result<PostPlan>>,
}

fn reflected_function(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    descriptor: usize,
    name: &str,
    mode: u32,
    receiver_offset: usize,
) -> Result<ReflectedFunction> {
    const SERVICE: &str = "VHttpRbxApiService@RBX@@$$A6A";
    const MODEL: &str = "VDataModel@RBX@@$$A6A";
    const STRING: &str = "V?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@std@@";
    let of_model = matches!(mode, 4 | 5 | 10);
    let expected = match mode {
        1 => format!(
            "Yield|{SERVICE}?A{STRING}V34@W4ThrottlingPriority@2@W4HttpRequestType@2@@Z$0A@"
        ),
        2 => format!(
            "Yield|{SERVICE}?A{STRING}V34@0W4ThrottlingPriority@2@W4HttpContentType@HttpContentTypeEnum@Enums@2@W4HttpRequestType@2@@Z$0A@"
        ),
        4 => format!("|{MODEL}_N{STRING}@Z$0A@"),
        5 | 10 => format!("Yield|{MODEL}?A{STRING}V34@00W4HttpRequestType@2@@Z$00"),
        _ => format!("|{SERVICE}?A{STRING}V34@@Z$0A@"),
    };
    let (kind, function_type) = expected.split_once('|').unwrap();
    let signature = complete_reflection_type(memory, studio, descriptor)
        .context("function-descriptor detector: not a complete reflection object")?;
    anyhow::ensure!(
        signature.starts_with(&format!(".?AV?$Bound{kind}FuncDesc@{function_type}")),
        NativeError::Unsupported(format!(
            "function-signature detector: unsupported native function signature: {signature}"
        ))
    );
    let table = memory.read_u64(descriptor)? as usize;
    let member = (descriptor, table);
    let (field, function) = match mode {
        5 | 10 => functions::unadjusted_binding(memory, studio, layout, member, receiver_offset)
            .context("function-entrypoint detector")?,
        4 => functions::binding_for_receiver(
            memory,
            studio,
            layout,
            descriptor,
            table,
            receiver_offset,
        )?,
        _ => functions::binding(memory, studio, layout, descriptor, table)
            .context("function-entrypoint detector")?,
    };
    let yielded = matches!(mode, 1 | 2 | 5 | 10)
        .then(|| {
            let member = functions::Member::of(
                if mode == 10 { 5 } else { mode },
                of_model.then_some(receiver_offset),
            );
            functions::qualify_yield(memory, studio, layout, table, (field, function), member)
                .with_context(|| {
                    format!(
                        "yield-call-contract: {name} candidate={}+0x{:X}",
                        studio.name,
                        function - studio.base
                    )
                })
                .map_err(|error| super::super::functions::FunctionFailure {
                    code: 0xE413,
                    sent: Some(false),
                    message: format!("{error:#}"),
                })
        })
        .transpose()?;
    let post = yielded
        .as_ref()
        .filter(|_| mode == 10)
        .map(|contract| functions::post_plan(memory, studio, function, contract.layout));
    Ok(ReflectedFunction {
        table,
        field,
        function,
        yielded,
        post,
    })
}

/// Every reflected function Renium calls, with what each call relies on.
pub(super) fn probe_functions(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
) -> Result<serde_json::Value> {
    let service = |class: &str| {
        let path = resolve_path(memory, model, &[class.into()], &[])?;
        Ok::<_, anyhow::Error>(path.last().context("Missing service")?.instance)
    };
    let http = service("HttpRbxApiService")?;
    let offset = model.layout.data_model_instance;
    let mut found = serde_json::Map::new();
    let mut failed = Vec::new();
    for (instance, receiver, name, mode) in [
        (http, 0, "GetAsync", 1),
        (http, 0, "GetAsyncFullUrl", 1),
        (http, 0, "PostAsync", 2),
        (http, 0, "PostAsyncFullUrl", 2),
        (model.outer + offset, offset, "GetFastFlag", 4),
        (model.outer + offset, offset, "HttpPostAsync", 10),
    ] {
        let result = find_class_member_descriptor(memory, instance, model.layout, name)
            .and_then(|descriptor| {
                reflected_function(memory, studio, layout, descriptor, name, mode, receiver)
            })
            .and_then(|function| {
                let post = function.post.transpose()?;
                Ok(serde_json::json!({
                    "functionRva": function.function - studio.base,
                    "descriptorField": function.field,
                    "continuationSites": function.yielded.map(|contract| contract.sites.len()),
                    "post": post.map(|plan| serde_json::json!({
                        "constructorRva": plan.http_ctor as usize - studio.base,
                        "postRva": plan.http_post as usize - studio.base,
                        "destructorRva": plan.http_dtor as usize - studio.base,
                        "statusErrorVtable": plan.status_error_vtable != 0,
                        "bodyOffset": plan.body_offset,
                        "slots": [plan.size_slot, plan.data_slot, plan.what_slot],
                    })),
                }))
            });
        match result {
            Ok(function) => {
                found.insert(name.into(), function);
            }
            Err(error) => failed.push(format!("{name}: {error:#}")),
        }
    }
    anyhow::ensure!(
        failed.is_empty(),
        "{}; {} of {} native functions found",
        failed.join("; "),
        found.len(),
        found.len() + failed.len()
    );
    Ok(found.into())
}

impl NativeProperty {
    pub(crate) fn prepare_function(
        &mut self,
        pid: u32,
        title: &str,
        name: &str,
        arguments: &[serde_json::Value],
    ) -> Result<()> {
        let input = super::super::functions::input(&self.class_name, name, arguments)?;
        self.prepare_reflected_function(pid, title, name, input)
    }

    fn prepare_reflected_function(
        &mut self,
        pid: u32,
        title: &str,
        name: &str,
        mut input: super::super::functions::FunctionInput,
    ) -> Result<()> {
        let current = modules(pid)?;
        let studio = studio_module(&current)?;
        let layout = package_layout(&studio.path)?;
        let model = active_data_model(pid, &self.memory, studio, layout.data, title)?;
        anyhow::ensure!(
            read_u64(&self.parameters, 32)? == model.owner as u64,
            "Function DataModel was replaced"
        );
        let target = read_u64(&self.parameters, 16)? as usize;
        // The package flag getter and a post are members of the DataModel.
        let of_model = matches!(input.mode, 4 | 5 | 10);
        let receiver_offset = if of_model {
            anyhow::ensure!(
                model.outer.checked_add(model.layout.data_model_instance) == Some(target),
                "Function target is not the selected DataModel"
            );
            let receiver = if input.mode == 4 { 52 } else { 40 };
            input.bytes[receiver..receiver + 4]
                .copy_from_slice(&u32::try_from(model.layout.data_model_instance)?.to_le_bytes());
            // Reuse the live shared DataModel reference used by discovery; the
            // engine task checks it again immediately before any flag access.
            let data = self.memory.read_vec(
                studio.base + layout.data.virtual_address,
                layout.data.virtual_size,
            )?;
            let reference = data
                .chunks_exact(8)
                .enumerate()
                .find_map(|(i, word)| {
                    (word == model.outer.to_le_bytes()
                        && data.get(i * 8 + 8..i * 8 + 16) == Some(&model.owner.to_le_bytes()))
                    .then_some(studio.base + layout.data.virtual_address + i * 8)
                })
                .context("Live DataModel reference is unavailable")?;
            input.bytes[32..40].copy_from_slice(&reference.to_le_bytes());
            model.layout.data_model_instance
        } else {
            0
        };
        let descriptor = find_class_member_descriptor(&self.memory, target, model.layout, name)?;
        let found = reflected_function(
            &self.memory,
            studio,
            &layout,
            descriptor,
            name,
            input.mode,
            receiver_offset,
        )?;
        match (found.post, found.yielded) {
            (Some(Ok(plan)), _) => input.attach_post_plan(&plan)?,
            (Some(Err(error)), Some(contract)) => {
                crate::app::output::log_global(
                    3,
                    format_args!(
                        "[renium] direct uncompressed Http::post unavailable; falling back to DataModel.HttpPostAsync: {error:#}"
                    ),
                );
                input.downgrade_post_to_yield(contract)?;
            }
            (None, Some(contract)) => input.qualify_yield(|| Ok(contract))?,
            _ => {}
        }
        let (table, field, function) = (found.table, found.field, found.function);
        input.bytes[..8].copy_from_slice(&(descriptor as u64).to_le_bytes());
        input.bytes[8..16].copy_from_slice(&(table as u64).to_le_bytes());
        input.bytes[16..20].copy_from_slice(&(field as u32).to_le_bytes());
        input.bytes[24..32].copy_from_slice(&(function as u64).to_le_bytes());
        put_u32(&mut self.parameters, 65916, input.bytes.len() as u32);
        self.parameters[INPUT..INPUT + input.bytes.len()].copy_from_slice(&input.bytes);
        Ok(())
    }

    pub(crate) fn call_function(&mut self, timeout: Duration) -> Result<String> {
        self.deadline = Instant::now() + timeout.min(Duration::from_secs(30));
        self.invoke(9)?;
        function_value(&self.parameters)
    }

    /// Sends the prepared post with `body` and returns the answer as a
    /// yielding call does.
    pub(super) fn post(&mut self, body: &[u8], timeout: Duration) -> Result<serde_json::Value> {
        anyhow::ensure!(
            matches!(read_u32(&self.parameters, INPUT + 20)?, 5 | 10) && !body.is_empty(),
            NativeError::Unsupported("A post was not prepared".into())
        );
        self.parameters.truncate(SIZE);
        self.parameters.extend_from_slice(body);
        let answer = self.call_function_answer(timeout);
        self.parameters.truncate(SIZE);
        answer
    }

    pub(crate) fn call_function_answer(&mut self, timeout: Duration) -> Result<serde_json::Value> {
        let text = self.call_function(timeout)?;
        Ok(
            if matches!(read_u32(&self.parameters, INPUT + 20)?, 1 | 2 | 5 | 10) {
                serde_json::json!({"httpError":read_u32(&self.parameters, EXCEPTION_CODE)? == 1,"text":text})
            } else {
                serde_json::Value::String(text)
            },
        )
    }

    pub(super) fn package_flag(&mut self, candidate: Option<usize>) -> Result<bool> {
        anyhow::ensure!(
            read_u32(&self.parameters, INPUT + 20)? == 4,
            NativeError::Unsupported("Package flag getter was not prepared".into())
        );
        let size = 56 + read_u32(&self.parameters, INPUT + 44)? as usize;
        let length = usize::from(candidate.is_some()) * size_of::<usize>();
        if let Some(value) = candidate {
            put_u64(&mut self.parameters, INPUT + size, value);
        }
        put_u32(&mut self.parameters, INPUT + 48, length as u32);
        put_u32(&mut self.parameters, 65916, (size + length) as u32);
        match self.call_function(Duration::from_secs(30))?.as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(NativeError::Unsupported(
                "GetFastFlag returned a non-boolean response; use the dialog watcher".into(),
            )
            .into()),
        }
    }

    pub(crate) fn ensure_writable(&self) -> Result<()> {
        anyhow::ensure!(
            read_u64(&self.parameters, 65904)? != 0,
            "This engine property has no supported setter"
        );
        Ok(())
    }

    /// Discovery, fencing and history registration spend the budget set at
    /// preparation; the engine calls that follow get their own.
    pub(crate) fn restart_deadline(&mut self, timeout: Duration) {
        self.deadline = Instant::now() + timeout.min(Duration::from_secs(30));
    }

    pub(crate) fn remaining(&self) -> Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .context("Protected property operation exceeded its deadline")
    }

    fn invoke(&mut self, operation: u32) -> Result<()> {
        let started = Instant::now();
        let remaining = self.remaining()?;
        let timeout = remaining
            .as_millis()
            .clamp(1, task_timeout_limit_ms(operation).into()) as u32;
        set_task(&mut self.parameters, operation, timeout);
        let mut remote = self.memory.allocate(self.parameters.len())?;
        if matches!(operation, 7 | 11) || (operation == 9 && self.parameters.len() > SIZE) {
            put_u64(&mut self.parameters, 132032, remote.address + SIZE);
            let length = self.parameters.len() - SIZE;
            put_u64(&mut self.parameters, 132040, length);
        }
        self.memory.write(remote.address, &self.parameters)?;
        let exit = remote.run(self.entrypoint, timeout + 500)?;
        self.memory
            .read(remote.address, &mut self.parameters[..SIZE])?;
        crate::app::output::log_global(
            5,
            format_args!(
                "[renium] native property task: property={} operation={operation} total_ms={:.3} queue_ms={:.3}",
                self.property,
                started.elapsed().as_secs_f64() * 1000.0,
                read_u32(&self.parameters, 131500)? as f64 / 1000.0,
            ),
        );
        task_result(exit, &self.parameters)
    }

    /// Reads or sets as many of the first fields it was prepared for as fit in
    /// one engine task, and gives what each of these held.
    pub(crate) fn run_fields(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<Result<NativeFieldValue>>> {
        self.restart_deadline(timeout);
        self.invoke(11)?;
        // The helper leaves the answers in Studio's memory; this frees them.
        let output = RemoteAllocation {
            memory: &self.memory,
            address: read_u64(&self.parameters, 132032)? as usize,
        };
        let size = read_u64(&self.parameters, 132040)? as usize;
        field_batch::answers(&self.memory.read_vec(output.address, size)?)
    }

    pub(crate) fn read(&mut self) -> Result<String> {
        self.invoke(1)?;
        self.value()
    }

    pub(crate) fn write(&mut self, text: &str) -> Result<String> {
        self.ensure_writable()?;
        if text.len() > LIMIT {
            bail!("Protected property input exceeds 64 KiB");
        }
        put_u32(&mut self.parameters, 65916, text.len() as u32);
        self.parameters[INPUT..INPUT + text.len()].copy_from_slice(text.as_bytes());
        self.invoke(2)?;
        let mut actual = self.value()?;
        let mut pause_ms = 0;
        // Some engine setters (mesh collision cooking, for example) finish on
        // another task. Never repeat the mutation or block Studio's queue while
        // waiting for it. A setter acknowledgement alone is not success.
        while !crate::automation::property_access::property_text_matches(
            &self.class_name,
            &self.property,
            text,
            &actual,
        ) {
            if Instant::now() + Duration::from_millis(pause_ms) >= self.deadline {
                bail!(
                    "Studio accepted the write but its value was not verified before the deadline; it may still finish. Read the property before retrying"
                );
            }
            if pause_ms != 0 {
                std::thread::sleep(Duration::from_millis(pause_ms));
            }
            actual = self.read()?;
            pause_ms = (pause_ms * 2).clamp(1, 8);
        }
        Ok(actual)
    }

    fn value(&self) -> Result<String> {
        property_value(&self.parameters)
    }
}

fn property_value(parameters: &[u8]) -> Result<String> {
    let len = read_u32(parameters, 88)? as usize;
    if len > LIMIT {
        bail!("Studio returned an invalid property length");
    }
    String::from_utf8(parameters[96..96 + len].to_vec())
        .context("Property is not UTF-8 text; it requires a binary value codec")
}

fn function_value(parameters: &[u8]) -> Result<String> {
    property_value(parameters).map_err(|error| {
        if read_u32(parameters, INPUT + 20).is_ok_and(|mode| matches!(mode, 1 | 2 | 5 | 10)) {
            super::super::functions::FunctionFailure {
                code: 0xE415,
                sent: Some(true),
                message: format!("yield-response-text detector: {error:#}"),
            }
            .into()
        } else {
            error
        }
    })
}

// Read only the relevant executable bytes, not the whole Studio image on every
// lookup. The loaded image and the actual code both have to match the file.
pub(super) fn verified_code(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    address: usize,
    len: usize,
) -> Result<Vec<u8>> {
    let offset = address
        .checked_sub(studio.base + layout.text.virtual_address)
        .filter(|offset| {
            offset
                .checked_add(len)
                .is_some_and(|end| end <= layout.text.raw_size)
        })
        .context("Property function is outside Studio's executable section")?;
    let mut file = fs::File::open(&studio.path)?;
    file.seek(SeekFrom::Start((layout.text.raw_offset + offset) as u64))?;
    let mut expected = vec![0; len];
    file.read_exact(&mut expected)?;
    if memory.read_vec(address, len)? != expected {
        bail!("Studio property function differs from its executable; refusing an unverified call");
    }
    Ok(expected)
}

/// Where the function table of an engine object is in Studio's image.
fn table_rva(memory: &ProcessMemory, studio: &ModuleEntry, object: usize) -> Result<usize> {
    (memory.read_u64(object)? as usize)
        .checked_sub(studio.base)
        .filter(|table| *table < studio.size)
        .context("A reflection object's table is outside Studio")
}

pub(super) fn code_rva(studio: &ModuleEntry, address: usize) -> Result<usize> {
    address
        .checked_sub(studio.base)
        .context("A reflected function is outside Studio")
}

pub(super) fn integer_setter_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    binding: usize,
    width: usize,
) -> Result<(usize, usize)> {
    let table = table_rva(memory, studio, binding)?;
    let (field, adjustment) = read_image(&studio.path, |image| {
        accessors::number_setter(image, table, width)
    })?;
    let setter = memory.read_u64(binding + field)? as usize;
    verify_functions(memory, studio, &[code_rva(studio, setter)?])?;
    Ok((setter, adjustment))
}

pub(super) fn integer_field_layout(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    binding: usize,
) -> Result<(usize, usize)> {
    let table = table_rva(memory, studio, binding)?;
    read_image(&studio.path, |image| {
        let mut found = BTreeMap::new();
        for (field, adjustment) in accessors::member_functions(image, table) {
            let getter = code_rva(studio, memory.read_u64(binding + field)? as usize);
            if let Ok(getter) = getter
                && image.is_executable(getter)
                && let Some((offset, width)) = accessors::number_field(image, getter)
            {
                found.insert((offset + adjustment, width), getter);
            }
        }
        let layout = engine::only("field that holds this number", found.keys().copied())?;
        Functions::of(image, &[found[&layout]])?.verify(memory, studio)?;
        Ok(layout)
    })
}

/// Every pointer the methods of an engine object use in it, as (field, bits).
pub(super) fn object_pointer_fields(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    object: usize,
) -> Result<BTreeSet<(usize, usize)>> {
    let table = table_rva(memory, studio, object)?;
    POINTER_FIELDS.keyed(&studio.path, table, |image| {
        Ok(accessors::pointer_fields(image, table))
    })
}

pub(super) fn vtable_methods(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    table: usize,
) -> Result<Vec<usize>> {
    let mut result = Vec::new();
    for slot in 0..256 {
        let method = memory.read_u64(table + slot * 8)? as usize;
        if method
            .checked_sub(studio.base + layout.text.virtual_address)
            .is_none_or(|offset| offset >= layout.text.raw_size)
        {
            return Ok(result);
        }
        result.push(method);
    }
    bail!("Reflection vtable exceeds its structural discovery budget")
}

/// The objects through which a descriptor's methods reach its property.
pub(super) fn bindings(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    descriptor: usize,
) -> Result<BTreeSet<usize>> {
    Ok(object_pointer_fields(memory, studio, descriptor)?
        .into_iter()
        .filter_map(|(field, _)| property_object(memory, studio, descriptor, field).ok())
        .collect())
}

fn property_object(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    descriptor: usize,
    field: usize,
) -> Result<usize> {
    let object = memory.read_u64(descriptor + field)? as usize;
    anyhow::ensure!(
        likely_pointer(object)
            && complete_reflection_type(memory, studio, object).is_some_and(|kind| {
                (kind.starts_with(".?AV?$GetSetImpl@") || kind.starts_with(".?AV?$GetImpl@"))
                    && kind.contains("@?$PropDescriptor@")
            }),
        "The descriptor's field 0x{field:X} holds no property accessor"
    );
    Ok(object)
}

pub(super) fn complete_reflection_type(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    object: usize,
) -> Option<String> {
    let kind = read_rtti_type(memory, object, studio.base, studio.size)?;
    let table = memory.read_u64(object).ok()? as usize;
    let locator = memory.read_u64(table.checked_sub(8)?).ok()? as usize;
    (memory.read_u32(locator + 4).ok()? == 0
        && studio
            .base
            .checked_add(memory.read_u32(locator + 20).ok()? as usize)
            == Some(locator))
    .then_some(kind)
}

pub(super) fn reflection_functions(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    _layout: &PackageLayout,
    descriptor: usize,
) -> Result<(usize, usize)> {
    let kind = complete_reflection_type(memory, studio, descriptor)
        .context("Property descriptor has no validated RTTI")?;
    if !kind.starts_with(".?AV?$PropDescriptor@") && !kind.starts_with(".?AV?$EnumPropDescriptor@")
    {
        bail!("Unsupported protected-property descriptor: {kind}");
    }
    let table = table_rva(memory, studio, descriptor)?;
    let (codec, functions) = CODECS.keyed(&studio.path, table, |image| {
        let codec = accessors::text_codec(image, table)?;
        let functions = Functions::of(image, &[codec.getter.1, codec.setter.1])?;
        Ok((codec, functions))
    })?;
    property_object(memory, studio, descriptor, codec.binding)?;
    functions.verify(memory, studio)?;
    let [getter, setter] = [codec.getter, codec.setter].map(|(slot, method)| {
        let method = studio.base + method;
        anyhow::ensure!(
            memory.read_u64(studio.base + table + slot)? as usize == method,
            "The property descriptor's table changed"
        );
        Ok(method)
    });
    Ok((getter?, if codec.settable { setter? } else { 0 }))
}

fn debug_id_direct_member(pair: &[u8]) -> Result<usize> {
    // MSVC stores an int32 this-adjustment after the function pointer. The
    // remaining four bytes in a SIMD-loaded pair are padding, not adjustment.
    anyhow::ensure!(
        read_u32(pair, 8)? as i32 == 0,
        "Studio GetDebugId requires an unsupported Instance adjustment"
    );
    Ok(read_u64(pair, 0)? as usize)
}

/// Read-only discovery. Call once per native capture, not once per Instance.
/// Returns the direct MSVC member entry: RCX=Instance, RDX=uninitialized engine
/// string storage, R8D=int32 scope; RAX returns that storage. The caller owns the
/// Instance lifetime and must destroy the engine string with its matching ABI.
pub(super) fn debug_id_function(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
    instance: usize,
) -> Result<usize> {
    verify_loaded_image(memory, studio, layout.image_stamp)?;
    anyhow::ensure!(
        layout.text.characteristics & 0x2000_0000 != 0,
        "Studio GetDebugId discovery requires an executable text section"
    );
    let descriptor = find_class_member_descriptor(memory, instance, model.layout, "GetDebugId")?;
    anyhow::ensure!(
        complete_reflection_type(memory, studio, descriptor).is_some_and(|kind| kind.starts_with(
            concat!(
                ".?AV?$BoundFuncDesc@VInstance@RBX@@$$A6A?AV?$basic_string@DU?$char_traits@D@std@@",
                "V?$allocator@D@2@@std@@H@Z$0A@"
            )
        )),
        "Studio GetDebugId has an unsupported method signature"
    );
    let table = table_rva(memory, studio, descriptor)?;
    let (invoker, field) = STRING_INVOKERS.keyed(&studio.path, table, |image| {
        accessors::string_invoker(image, table)
    })?;
    let function = debug_id_direct_member(&memory.read_vec(descriptor + field, 12)?)?;
    let direct = code_rva(studio, function)?;
    let formatter = read_image(&studio.path, |image| {
        accessors::single_callee(image, direct)
    })
    .context("Studio GetDebugId is not the supported direct native entry")?;
    verify_functions(memory, studio, &[invoker, direct, formatter])?;
    Ok(function)
}

pub(super) fn identity_binding(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
    instance: usize,
) -> Result<(usize, usize)> {
    let descriptor = find_class_member_descriptor(memory, instance, model.layout, "UniqueId")?;
    if read_rtti_type(memory, descriptor, studio.base, studio.size).as_deref()
        != Some(".?AV?$PropDescriptor@VInstance@RBX@@VUniqueId@2@@Reflection@RBX@@")
    {
        bail!("Studio instance identity descriptor is unsupported");
    }
    let reads_identity = |object: &usize| {
        complete_reflection_type(memory, studio, *object).is_some_and(|kind| {
            kind.starts_with(".?AV?$GetSetImpl@P8InstanceProp@RBX@@EBA?AVUniqueId@")
        })
    };
    let binding = engine::only(
        "accessor of an instance's identity",
        bindings(memory, studio, descriptor)?
            .into_iter()
            .filter(reads_identity),
    )?;
    let table = table_rva(memory, studio, binding)?;
    let ((slot, getter, member), functions) =
        OUTPUT_READERS.keyed(&studio.path, table, |image| {
            let reader = accessors::output_reader(image, table)?;
            Ok((reader, Functions::of(image, &[reader.1])?))
        })?;
    functions.verify(memory, studio)?;
    let getter = studio.base + getter;
    anyhow::ensure!(
        memory.read_u64(studio.base + table + slot)? as usize == getter,
        "The identity accessor's table changed"
    );
    let function = memory.read_u64(binding + member)? as usize;
    verified_code(memory, studio, layout, function, 48)?;
    Ok((binding, getter))
}

#[path = "windows_property_batch.rs"]
mod batch;
pub(crate) use batch::NativePropertyBatch;

pub(super) fn resolve_path(
    memory: &ProcessMemory,
    model: &ActiveDataModel,
    segments: &[String],
    ordinals: &[usize],
) -> Result<Vec<SharedEntry>> {
    validate_property_path(segments, ordinals)?;
    let _search = memory.search();
    let mut children = model.roots.clone();
    let mut ancestors = Vec::with_capacity(segments.len());
    for (index, name) in segments.iter().enumerate() {
        let matches = if index == 0 {
            matching_roots(memory, model, name)?
        } else {
            children
                .iter()
                .copied()
                .filter(|entry| {
                    read_instance_name(memory, entry.instance, model.layout).as_deref()
                        == Some(name)
                })
                .collect::<Vec<_>>()
        };
        let entry = match ordinals.get(index) {
            Some(ordinal) => matches.get(ordinal - 1).copied(),
            None if matches.len() == 1 => Some(matches[0]),
            _ => None,
        }
        .with_context(|| {
            format!(
                "Property path segment '{name}' has {} matches; use --ords for duplicates",
                matches.len()
            )
        })?;
        ancestors.push(entry);
        if index + 1 < segments.len() {
            children = read_children(memory, entry.instance, model.layout)
                .context("Property hierarchy changed during lookup")?;
        }
    }
    Ok(ancestors)
}

/// Where an instance keeps its parent; the files of a build have no instances.
pub(super) fn probed_parent(
    memory: &ProcessMemory,
    model: &ActiveDataModel,
) -> Result<Option<usize>> {
    let running = memory.file.is_none();
    running.then(|| parent_offset(memory, model)).transpose()
}

pub(super) fn parent_offset(memory: &ProcessMemory, model: &ActiveDataModel) -> Result<usize> {
    let instance = model.outer + model.layout.data_model_instance;
    let samples = model
        .roots
        .iter()
        .take(3)
        .map(|entry| memory.read_vec(entry.instance, 0x208))
        .collect::<Result<Vec<_>>>()?;
    if samples.len() < 3 {
        bail!("Not enough roots to validate Studio parent layout");
    }
    let candidates = (0..=0x200)
        .step_by(8)
        .filter(|offset| {
            samples
                .iter()
                .all(|bytes| read_u64(bytes, *offset).ok() == Some(instance as u64))
        })
        .collect::<Vec<_>>();
    if candidates.len() != 1 {
        bail!("Studio parent layout is ambiguous");
    }
    Ok(candidates[0])
}

/// Hidden diagnostic: dumps the FinishRecording descriptor's pointer slots so
/// a Studio build that moved the member-function slot can be recognised
/// without installing the history hook.
pub(crate) fn history_diagnostic(pid: u32, title: &str) -> Result<serde_json::Value> {
    let prepared = prepare_property(
        pid,
        title,
        &["ChangeHistoryService".into()],
        &[],
        "Name",
        Duration::from_secs(3),
    )?;
    let current_modules = modules(pid)?;
    let studio = studio_module(&current_modules)?;
    let layout = package_layout(&studio.path)?;
    let model = active_data_model(pid, &prepared.memory, studio, layout.data, title)?;
    let instance = read_u64(&prepared.parameters, 16)? as usize;
    let descriptor =
        find_class_member_descriptor(&prepared.memory, instance, model.layout, "FinishRecording")?;
    let kind = read_rtti_type(&prepared.memory, descriptor, studio.base, studio.size);
    let mapped = ImageView::open(&studio.path)?;
    let image = PeImage::parse(mapped.bytes())?;
    let fields = prepared.memory.read_vec(descriptor, 512)?;
    let mut slots = Vec::new();
    for offset in (0..512).step_by(8) {
        let value = read_u64(&fields, offset)? as usize;
        let entry = match value.checked_sub(studio.base) {
            Some(rva) if rva < studio.size => {
                let function = image
                    .rva_to_offset(rva)
                    .and_then(|at| image.function_bounds(at))
                    .ok()
                    .map(|(start, end)| end - start);
                let executable = image.require_executable_rva(rva).is_ok();
                serde_json::json!({
                    "offset": offset,
                    "rva": format!("{rva:#x}"),
                    "executable": executable,
                    "functionLength": function,
                    "nextI32": read_i32(&fields, offset + 8).ok(),
                })
            }
            _ if likely_pointer(value) => serde_json::json!({
                "offset": offset,
                "pointer": format!("{value:#x}"),
                "rtti": read_rtti_type(&prepared.memory, value, studio.base, studio.size),
            }),
            _ => continue,
        };
        slots.push(entry);
    }
    Ok(serde_json::json!({
        "descriptor": format!("{descriptor:#x}"),
        "studioBase": format!("{:#x}", studio.base),
        "kind": kind,
        "slots": slots,
    }))
}

pub(crate) fn prepare_property(
    pid: u32,
    title: &str,
    segments: &[String],
    ordinals: &[usize],
    property: &str,
    timeout: Duration,
) -> Result<NativeProperty> {
    prepare(
        pid, title, segments, ordinals, property, timeout, None, None,
    )
    .map(|(prepared, _)| prepared)
}

/// A trusted snapshot read captures identity and value on the same engine task.
/// It does not create a write grant or change the ordinary approval flow.
pub(crate) fn read_property(
    pid: u32,
    title: &str,
    segments: &[String],
    ordinals: &[usize],
    class: &str,
    property: &str,
    timeout: Duration,
) -> Result<String> {
    prepare(
        pid,
        title,
        segments,
        ordinals,
        property,
        timeout,
        Some(class),
        None,
    )
    .map(|(_, value)| value)
}

#[allow(clippy::too_many_arguments)]
fn prepare(
    pid: u32,
    title: &str,
    segments: &[String],
    ordinals: &[usize],
    property: &str,
    timeout: Duration,
    read_class: Option<&str>,
    model_path: Option<&[String]>,
) -> Result<(NativeProperty, String)> {
    let deadline = Instant::now() + timeout;
    let mut batch = NativePropertyBatch::in_model(
        pid,
        title,
        &[NativePropertyPath { segments, ordinals }],
        timeout,
        model_path,
    )?;
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .context("Protected property discovery exceeded its deadline; retry the operation")?;
    batch.prepare_read(0, property, remaining, read_class)
}

pub(super) use batch::prepare_package_flag;

/// Posts `body` to a Roblox address under the Studio login of the place
/// `pid` has open, through `DataModel.HttpPostAsync`, and returns the answer
/// with whether it is an HTTP error. `declared` are the HTTP enum items the
/// engine names.
pub(crate) fn studio_post(
    pid: u32,
    (url, content_type): (&str, &str),
    body: &[u8],
    declared: &serde_json::Value,
) -> Result<serde_json::Value> {
    let input = super::super::functions::post_input(url, content_type)?;
    input.validate_enums(declared)?;
    batch::prepare_post(pid, input)?.post(body, Duration::from_secs(30))
}

#[cfg(test)]
mod tests {
    #[test]
    fn property_batch_matches_every_target_and_answers_each_field() {
        let result = crate::system::tools::hidden_command(
            std::path::Path::new(env!("OUT_DIR")).join("renium-property-exception-test.exe"),
        )
        .arg(super::super::publish_as::IDENTITY_TIMEOUT_MS.to_string())
        .output()
        .expect("run isolated property batch regression");
        assert!(
            result.status.success(),
            "native batch regression: {:?}\n{}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn functions_failure_transport_preserves_sent_state_and_detector_code() {
        for (code, discriminator, sent) in [
            (0xE413, 0, Some(false)),
            (0xE414, 1, Some(true)),
            (0xE415, 1, Some(true)),
            (0xE416, 0, Some(false)),
            (0xE412, 2, None),
            (0xE417, 2, None),
        ] {
            let mut parameters = vec![0; SIZE];
            put_u32(&mut parameters, 65912, 9);
            put_u32(&mut parameters, STATUS, code);
            put_u32(&mut parameters, EXCEPTION_CODE, discriminator);
            parameters[ERROR_TEXT..ERROR_TEXT + 8].copy_from_slice(b"detector");
            let error = task_result(code, &parameters).unwrap_err();
            let failure = error
                .downcast_ref::<super::super::super::functions::FunctionFailure>()
                .unwrap();
            assert_eq!((failure.code, failure.sent), (code, sent));
            assert_eq!(failure.message, "detector");
        }
        let mut parameters = vec![0; SIZE];
        put_u32(&mut parameters, INPUT + 20, 1);
        put_u32(&mut parameters, 88, 1);
        parameters[96] = 0xff;
        let error = function_value(&parameters).unwrap_err();
        let failure = error
            .downcast_ref::<super::super::super::functions::FunctionFailure>()
            .unwrap();
        assert_eq!((failure.code, failure.sent), (0xE415, Some(true)));
        assert!(failure.message.contains("yield-response-text detector"));
    }

    #[test]
    fn property_exception_messages_and_native_result_layout() {
        // Older helpers return only the exit code on a pre-submission refusal.
        let mut parameters = vec![0; SIZE];
        set_task(&mut parameters, 0, 15_000);
        let error = task_result(0xE401, &parameters).unwrap_err().to_string();
        assert!(
            error.contains("15000 ms") && error.contains("3000 ms"),
            "{error}"
        );

        let result = crate::system::tools::hidden_command(
            std::path::Path::new(env!("OUT_DIR")).join("renium-property-exception-test.exe"),
        )
        .output()
        .expect("run isolated property exception regression");
        assert!(
            result.status.success(),
            "native regression: {:?}\n{}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
        let layout = [SIZE, STATUS, EXCEPTION_CODE, ERROR_TEXT, ERROR_END];
        for (index, expected) in layout.into_iter().enumerate() {
            assert_eq!(
                read_u64(&result.stdout, index * 8).unwrap() as usize,
                expected
            );
        }
        let results = &result.stdout[layout.len() * 8..];
        assert_eq!(results.len(), SIZE * 25);
        for (index, parameters) in results.chunks_exact(SIZE).enumerate() {
            let status = if index == 0 {
                4
            } else if index == 1 {
                0xE404
            } else {
                0xE405
            };
            assert_eq!(read_u32(parameters, STATUS).unwrap(), status);
            let exception = match index {
                0 | 1 => 0,
                8 => 0xC0000005,
                9 => 0xC000001D,
                _ => 0xE06D7363,
            };
            assert_eq!(read_u32(parameters, EXCEPTION_CODE).unwrap(), exception);
            let outcome = task_result(if index == 0 { 0 } else { status }, parameters);
            if index == 0 {
                outcome.unwrap();
                continue;
            }
            let message = outcome.unwrap_err().to_string();
            let expected = match index {
                1 => "standard refusal",
                2 => "literal refusal",
                3 => "short refusal",
                4 => "xxxxxxxxxxxxxxxx",
                5 | 10 => "UnfamiliarException",
                _ => "Studio raised an exception while reading the property",
            };
            assert!(message.contains(expected), "case {index}: {message}");
            if matches!(index, 8 | 9) {
                assert!(
                    message.contains("fault=") && message.contains("+0x"),
                    "{message}"
                );
                assert!(
                    message.contains("stage=identity") && message.contains("entry="),
                    "{message}"
                );
            }
            if exception != 0 {
                assert!(message.contains(&format!("0x{exception:08X}")), "{message}");
                assert!(
                    message.contains(match index {
                        8 => "access violation",
                        9 => "illegal instruction",
                        _ => "C++ exception",
                    }),
                    "{message}"
                );
            }
        }
    }

    use super::*;

    #[test]
    fn engine_allocator_preserves_history_strings_and_delayed_callbacks() {
        let result = crate::system::tools::hidden_command(
            std::path::Path::new(env!("OUT_DIR")).join("allocator-test/renium-allocator-test.exe"),
        )
        .arg(std::path::Path::new(env!("OUT_DIR")).join("renium-studio-helper.dll"))
        .output()
        .expect("run isolated allocator regression");
        assert!(
            result.status.success(),
            "allocator ownership regression failed: {}\n{}\n{}",
            result.status,
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
}
