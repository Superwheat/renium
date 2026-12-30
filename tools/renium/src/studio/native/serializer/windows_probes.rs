//! Read-only structural probes and previously confirmed process-scoped answers.
use super::super::host;
use super::*;
use crate::studio::renium::Kind;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

pub(in super::super) fn probe_operation(
    pid: u32,
    title: &str,
    operation: NativeOperation,
) -> Result<Value> {
    check(&ProcessMemory::open_read_only(pid)?, title, operation)
}

type Build = Rc<(ProcessMemory, Vec<ModuleEntry>)>;

thread_local! {
    /// The build probed last; every operation asks for the same one.
    static BUILD: RefCell<Option<(PathBuf, Build)>> =
        const { RefCell::new(None) };
}

pub(in super::super) fn probe_file(path: &Path, operation: NativeOperation) -> Result<Value> {
    let known = BUILD.with_borrow(|build| {
        build
            .as_ref()
            .filter(|(known, _)| known == path)
            .map(|(_, build)| build.clone())
    });
    let build = match known {
        Some(build) => build,
        None => {
            BUILD.set(None);
            let (memory, loaded) = file::FileMemory::open(path)?;
            let build = Rc::new((ProcessMemory::of_file(memory), loaded));
            BUILD.set(Some((path.to_owned(), build.clone())));
            build
        }
    };
    let (memory, loaded) = &*build;
    judge(memory, "", operation, loaded)
}

pub(super) fn check(
    memory: &ProcessMemory,
    title: &str,
    operation: NativeOperation,
) -> Result<Value> {
    let loaded = memory.modules()?;
    judge(memory, title, operation, &loaded)
}

fn judge(
    memory: &ProcessMemory,
    title: &str,
    operation: NativeOperation,
    loaded: &[ModuleEntry],
) -> Result<Value> {
    let studio = loaded.first().context("Studio has no loaded image")?;
    anyhow::ensure!(
        is_studio_program(&studio.name),
        "Probe target is not Roblox Studio"
    );
    check_locators(memory, title, operation, loaded, studio).map_err(|error| {
        if error.is::<Unjudged>() {
            return error;
        }
        anyhow::Error::new(super::super::NativeOperationUnavailable(format!(
            "{error:#}"
        )))
    })
}

fn check_locators(
    memory: &ProcessMemory,
    title: &str,
    operation: NativeOperation,
    loaded: &[ModuleEntry],
    studio: &ModuleEntry,
) -> Result<Value> {
    let _search = memory.search();
    let pid = memory.pid;
    let from_file = memory.file.is_some();
    match operation {
        NativeOperation::UndoSelection => return undo_selection::probe(memory, studio),
        NativeOperation::PackageNotices => return package_notice::probe(memory, studio),
        NativeOperation::TextureMemory => return texture_memory::probe(memory, studio),
        NativeOperation::AudioGate => return audio_probe(memory, loaded),
        NativeOperation::FpsUnlock if Kind::of(pid) == Kind::Headless => {
            return Ok(json!({ "contract": crate::studio::fps::NEVER_HELD }));
        }
        NativeOperation::FpsUnlock => return fps::probe(memory, studio),
        NativeOperation::Recording => return film::probe(loaded, from_file),
        NativeOperation::Pace => return pace::probe(studio),
        NativeOperation::WeakPlayer => return Ok(weak::contract()),
        NativeOperation::SeparateSaves => return saves::probe(memory, loaded, studio),
        NativeOperation::StudioActions => return action_probe(memory, title, loaded, studio),
        NativeOperation::Gamepad => return gamepad::probe(memory, pid, title, loaded),
        NativeOperation::MeshWait if crate::studio::headless::of(memory.pid).is_some() => {
            return Err(Unjudged::Unsupported("Renium Studio ends its tests without this").into());
        }
        NativeOperation::LayoutSaving
        | NativeOperation::BackgroundLaunch
        | NativeOperation::TestPanels
        | NativeOperation::SettingsWait
        | NativeOperation::TestCopy
        | NativeOperation::ShaderCache
            if crate::studio::headless::of(memory.pid).is_some() =>
        {
            return Err(Unjudged::Unsupported(
                "This is about Studio's own window, which Renium Studio does not show",
            )
            .into());
        }
        NativeOperation::LayoutSaving => return layout::probe(memory, loaded, studio),
        NativeOperation::TestPanels => {
            return panels::probe(memory, studio, panels::layout(&studio.path)?);
        }
        NativeOperation::MeshWait => {
            return panels::probe(memory, studio, panels::mesh_wait(&studio.path)?);
        }
        NativeOperation::SettingsWait => {
            return panels::probe(memory, studio, panels::settings_wait(&studio.path)?);
        }
        NativeOperation::TestCopy => {
            return panels::probe(memory, studio, panels::test_copy(&studio.path)?);
        }
        NativeOperation::BackgroundLaunch => return layout::probe_launch(memory, loaded, studio),
        NativeOperation::InstanceLimit => return instance_limit_probe(studio),
        NativeOperation::SignIn => return layout::probe_sign_in(memory, loaded, studio),
        NativeOperation::ShaderCache => return layout::probe_shader_cache(memory, loaded),
        NativeOperation::MemoryAreas => return memory_areas::probe(memory, loaded),
        NativeOperation::Input | NativeOperation::ViewportCapture => {
            if from_file {
                return Err(Unjudged::RunningOnly("its windows").into());
            }
            if host::serves() {
                return Err(Unjudged::Unsupported(
                    "On Linux Renium does this without the Windows program",
                )
                .into());
            }
            let (window, _) = memory.window(title)?;
            return Ok(match window {
                NO_WINDOW => json!({"contract": "requests to headless Studio"}),
                _ => {
                    json!({"window": window, "contract": "PID-scoped Windows window APIs; no engine offsets"})
                }
            });
        }
        _ => {}
    }
    let layout = package_layout(&studio.path)?;
    verify_loaded_image(memory, studio, layout.image_stamp)?;
    let model = active_data_model(pid, memory, studio, &layout, title)?;
    properties::verified_code(
        memory,
        studio,
        &layout,
        studio.base + layout.tasks.submit,
        64,
    )?;
    let allocator = allocator_probe(memory, studio, loaded)?;
    if from_file {
        let context = read_image(&studio.path, |image| image.vtable(TASK_CONTEXT))?;
        let details = engine_probe(memory, studio, &layout, &model, 0, operation)?;
        return Ok(
            json!({"imageStamp": layout.image_stamp, "submitTaskRva": layout.tasks.submit,
            "taskContextTableRva": context, "binding": details, "allocator": allocator,
            "runningOnly": "the DataModel, its services and its task context"}),
        );
    }
    let capture_binding = (operation == NativeOperation::Capture)
        .then(|| data_model_task_binding(memory, studio, &layout, &model))
        .transpose()?;
    let context = match capture_binding {
        Some(binding) => binding.field.pointer,
        None => data_model_task_context(memory, studio, &layout, &model)?,
    };
    let task_abi = task_abi::resolve(memory, studio, &layout, context)?;
    let details = engine_probe(memory, studio, &layout, &model, context, operation)?;
    Ok(json!({
        "imageStamp": layout.image_stamp, "imageBase": studio.base,
        "dataModel": model.outer, "owner": model.owner,
        "instanceOffset": model.layout.data_model_instance,
        "childrenOffset": model.layout.children, "selfOffset": model.layout.self_pointer,
        "taskContext": context, "submitTaskRva": layout.tasks.submit,
        "taskContinuationAbi": task_abi as u32,
        "captureTaskContext": capture_binding.map(TaskContextBinding::readings),
        "binding": details, "allocator": allocator,
    }))
}

fn instance_limit_probe(studio: &ModuleEntry) -> Result<Value> {
    static KNOWN: PerBuild<Value> = PerBuild::new();
    KNOWN.get(&studio.path, |image| {
        super::super::probes::instance_limit(|name| !image.text(name).is_empty())
    })
}

fn engine_probe(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
    context: usize,
    operation: NativeOperation,
) -> Result<Value> {
    match operation {
        NativeOperation::TaskQueue => Ok(json!({
            "managerField": layout.tasks.manager, "consumerRva": layout.tasks.consumer,
            "continuationAbi": layout.tasks.abi,
        })),
        NativeOperation::Snapshot => snapshot_probe(memory, studio, layout),
        NativeOperation::FunctionCalls => {
            properties::probe_functions(memory, studio, layout, model)
        }
        NativeOperation::Capture => {
            let serializer = snapshot_probe(memory, studio, layout)?;
            let instance = model.outer + model.layout.data_model_instance;
            let (binding, getter) =
                properties::identity_binding(memory, studio, layout, model, instance)?;
            let debug_id = properties::debug_id_function(memory, studio, layout, model, instance)?;
            let parent = properties::probed_parent(memory, model)?;
            Ok(json!({"serializer": serializer, "identityBinding": binding,
                "identityGetter": getter, "debugIdGetter": debug_id, "parentOffset": parent}))
        }
        NativeOperation::ServiceReader => {
            let reader = verified_loader(memory, studio)?;
            anyhow::ensure!(
                reader.instance_offset == model.layout.data_model_instance,
                "Native reader and live DataModel disagree on instance ownership"
            );
            let serializer = snapshot_probe(memory, studio, layout)?;
            Ok(
                json!({"loaderRva": reader.loader, "readerRva": reader.reader,
                "factoryRva": reader.factory.lookup, "creatorReturnRva": reader.factory.origin,
                "internNameRva": reader.factory.intern_name,
                "instanceReaderRva": reader.factory.instance_reader,
                "contextBytes": reader.factory.context_bytes,
                "serializer": serializer}),
            )
        }
        NativeOperation::DescriptorBinding => {
            properties::probe_binding(memory, studio, layout, model)
        }
        NativeOperation::PublishAs => publish_as::probe(memory, studio, layout, model, context),
        NativeOperation::History => {
            let binding = properties::probe_history(memory, studio, layout, model)?;
            Ok(
                json!({"descriptor": read_u64(&binding, 0)?, "memberSlot": read_u64(&binding, 16)?,
                "finishRecording": read_u64(&binding, 24)?,
                "author": read_u64(&binding, 48)?, "teammate": read_u32(&binding, 40)?}),
            )
        }
        NativeOperation::TerrainObservation => {
            let binding = properties::probe_terrain_observation(memory, studio, model)?;
            Ok(
                json!({"engineVtable": read_u64(&binding, 0)?, "listenerOffset": read_u64(&binding, 8)?,
                "vtableEntries": read_u64(&binding, 16)?, "callbackSlot": read_u64(&binding, 24)?}),
            )
        }
        NativeOperation::AttributeObservation => observation::probe(memory, studio),
        NativeOperation::PackageActions => {
            let bindings = ["PublishPackage", "SetPackageVersion"].into_iter().map(|name| {
                let binding = package_ui_binding(memory, studio, model, name)?;
                properties::verified_code(memory, studio, layout, studio.base + binding.operation_rva, 64)?;
                Ok(json!({"name": name, "service": binding.service, "operationRva": binding.operation_rva}))
            }).collect::<Result<Vec<_>>>()?;
            Ok(json!({"actions": bindings}))
        }
        NativeOperation::Terrain => properties::probe_terrain(memory, studio, layout, model),
        _ => anyhow::bail!("Operation does not use an engine binding"),
    }
}

fn snapshot_probe(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
) -> Result<Value> {
    let trace = serializer_trace(&studio.path)?;
    for rva in [
        trace.serializer,
        trace.context_builder,
        trace.context_destroy,
        trace.root_collector,
        trace.deallocator,
    ] {
        properties::verified_code(memory, studio, layout, studio.base + rva, 64)?;
    }
    Ok(
        json!({"serializerRva": trace.serializer, "contextBuilderRva": trace.context_builder,
        "contextDestroyRva": trace.context_destroy, "rootCollectorRva": trace.root_collector,
        "deallocatorRva": trace.deallocator}),
    )
}

pub(super) fn audio_probe(memory: &ProcessMemory, loaded: &[ModuleEntry]) -> Result<Value> {
    // Wine's audio client is in the library that finds the devices.
    let library = match host::serves() {
        true => "mmdevapi.dll",
        false => "audioses.dll",
    };
    if memory.file.is_some() {
        return Err(Unjudged::RunningOnly("the audio client Windows gives it").into());
    }
    let factory = library_exports(memory, loaded, library, &["DllGetClassObject"])?.ok_or(
        Unjudged::Unsupported(
            "Windows audio client is not initialized; the render gate will probe when a stream exists",
        ),
    )?;
    Ok(json!({"module": library, "factoryRva": factory[0].1,
        "contract": "IAudioRenderClient OS ABI; every actual vtable entry is probed before attachment"}))
}

fn action_probe(
    memory: &ProcessMemory,
    title: &str,
    loaded: &[ModuleEntry],
    studio: &ModuleEntry,
) -> Result<Value> {
    const NEEDS: [(&str, &[&str]); 2] = [
        (
            "Qt5Core.dll",
            &[
                "?children@QObject@@QEBAAEBV?$QList@PEAVQObject@@@@XZ",
                "?objectName@QObject@@QEBA?AVQString@@XZ",
                "??1QString@@QEAA@XZ",
                "?inherits@QObject@@QEBA_NPEBD@Z",
            ],
        ),
        (
            "Qt5Widgets.dll",
            &[
                "?find@QWidget@@SAPEAV1@_K@Z",
                "?winId@QWidget@@QEBA_KXZ",
                "?activate@QAction@@QEAAXW4ActionEvent@1@@Z",
                "?isEnabled@QAction@@QEBA_NXZ",
            ],
        ),
    ];
    static NAMED: PerBuild<()> = PerBuild::new();
    NAMED.get(&studio.path, |image| {
        for action in super::super::PROBED_ACTIONS {
            anyhow::ensure!(
                !image.text(action).is_empty(),
                "This Studio does not name an action {action}"
            );
        }
        Ok(())
    })?;
    let mut report = json!({"contract": "Qt named exports and QObject/QAction runtime types",
        "actions": super::super::PROBED_ACTIONS});
    let mut complete = true;
    for (library, names) in NEEDS {
        match library_exports(memory, loaded, library, names)? {
            Some(exports) => report["exports"][library] = json!(exports),
            None => complete = false,
        }
    }
    if memory.file.is_some() {
        report["runningOnly"] = json!(layout::windows_and_libraries(complete));
        return Ok(report);
    }
    anyhow::ensure!(complete, "Studio has not loaded its Qt libraries");
    let (window, _) = memory.window(title)?;
    if window == NO_WINDOW {
        return Err(Unjudged::Unsupported(NEEDS_WINDOW).into());
    }
    report["window"] = json!(window);
    Ok(report)
}

fn allocator_imports(image: &PeImage<'_>) -> Result<Vec<(String, usize)>> {
    let imports = image.imports()?;
    let named = |library: &dyn Fn(&str) -> bool, names: &[&str]| {
        let mut found = imports
            .iter()
            .filter(|import| library(import.library) && names.contains(&import.name))
            .map(|import| (import.name.to_owned(), import.slot))
            .collect::<Vec<_>>();
        found.sort_unstable();
        found.dedup();
        found
    };
    let mimalloc = named(
        &|library| library.eq_ignore_ascii_case("mimalloc.dll"),
        &["mi_malloc", "mi_free", "mi_malloc_aligned"],
    );
    if !mimalloc.is_empty() {
        anyhow::ensure!(
            mimalloc.len() == 3,
            "Engine allocator requires mi_malloc, mi_free and mi_malloc_aligned"
        );
        return Ok(mimalloc);
    }
    let crt = named(
        &|library| {
            library.eq_ignore_ascii_case("api-ms-win-crt-heap-l1-1-0.dll")
                || library.eq_ignore_ascii_case("ucrtbase.dll")
        },
        &["malloc", "free", "_aligned_malloc", "_aligned_free"],
    );
    anyhow::ensure!(
        crt.len() == 4,
        "Engine has no complete recognized allocator contract"
    );
    Ok(crt)
}

/// The functions through which the engine's deallocator reaches the imported
/// one.
fn deallocator_calls(
    image: &PeImage<'_>,
    deallocator: usize,
    free_slot: usize,
) -> Result<Functions> {
    let mut queue = std::collections::VecDeque::from([(deallocator, 0)]);
    let mut seen = BTreeMap::new();
    while let Some((rva, depth)) = queue.pop_front() {
        if seen.contains_key(&rva) {
            continue;
        }
        anyhow::ensure!(
            seen.len() < 128,
            "Engine deallocator call graph exceeds the probe budget"
        );
        let offset = image.rva_to_offset(rva)?;
        let boundary = image.function_end(offset);
        let bounded = boundary.is_ok();
        let end = boundary.unwrap_or((offset + 32).min(image.bytes.len()));
        let bytes = &image.bytes[offset..end];
        seen.insert(rva, bytes.to_vec());
        for i in iced_x86::Decoder::with_ip(64, bytes, rva as u64, iced_x86::DecoderOptions::NONE) {
            anyhow::ensure!(
                !i.is_invalid(),
                "Engine deallocator contains an invalid instruction"
            );
            if !bounded && i.mnemonic() == iced_x86::Mnemonic::Ret {
                break;
            }
            if !matches!(
                i.mnemonic(),
                iced_x86::Mnemonic::Call | iced_x86::Mnemonic::Jmp
            ) {
                continue;
            }
            if i.is_ip_rel_memory_operand() && i.ip_rel_memory_address() as usize == free_slot {
                return Ok(Functions(seen.into_iter().collect()));
            }
            if depth < 3 && i.op0_kind() == iced_x86::OpKind::NearBranch64 {
                let target = i.near_branch_target() as usize;
                if image.require_executable_rva(target).is_ok() {
                    queue.push_back((target, depth + 1));
                }
            }
            if !bounded && i.mnemonic() == iced_x86::Mnemonic::Jmp {
                break;
            }
        }
    }
    bail!("Engine deallocator does not reach the selected allocator's imported free")
}

fn allocator_probe(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    loaded: &[ModuleEntry],
) -> Result<Value> {
    static KNOWN: PerBuild<(Vec<(String, usize)>, Functions)> = PerBuild::new();
    let (imports, calls) = KNOWN.get(&studio.path, |image| {
        let imports = allocator_imports(image)?;
        let (_, free_slot) = (imports.iter())
            .find(|(name, _)| matches!(name.as_str(), "mi_free" | "free"))
            .context("Engine free import missing")?;
        let deallocator = serializer_trace(&studio.path)?.deallocator;
        let calls = deallocator_calls(image, deallocator, *free_slot)?;
        Ok((imports, calls))
    })?;
    calls.verify(memory, studio)?;
    let (kind, module_name) = match imports.iter().any(|(name, _)| name == "mi_free") {
        true => ("mimalloc", "mimalloc.dll"),
        false => ("process CRT", "ucrtbase.dll"),
    };
    let calls = calls.0.iter().map(|(rva, _)| rva).collect::<Vec<_>>();
    let mut report =
        json!({"kind": kind, "module": module_name, "deallocatorCallGraphRvas": calls});
    let names = imports
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    let Some(exports) = library_exports(memory, loaded, module_name, &names)? else {
        anyhow::ensure!(
            memory.file.is_some(),
            "Engine allocator module is not loaded"
        );
        return Ok(report);
    };
    let module =
        find_module(loaded, module_name).context("Engine allocator module is not loaded")?;
    let mut bindings = Vec::new();
    for ((name, slot), (_, rva)) in imports.iter().zip(exports) {
        let address = memory.read_u64(studio.base + slot)? as usize;
        anyhow::ensure!(
            address == module.base + rva,
            "Engine allocator import {name} differs from its export"
        );
        bindings.push(json!({"name": name, "iatRva": slot, "address": address}));
    }
    report["bindings"] = json!(bindings);
    Ok(report)
}
