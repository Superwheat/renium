use super::*;

// Real ReadProcessMemory calls against owned instance-layout fixtures. No
// Studio process or native write authorization is needed for path resolution.
#[derive(Default)]
struct PathFixture(Vec<Box<[u8]>>);

impl PathFixture {
    fn bytes(&mut self, bytes: Vec<u8>) -> usize {
        let bytes = bytes.into_boxed_slice();
        let pointer = bytes.as_ptr() as usize;
        self.0.push(bytes);
        pointer
    }

    fn words(&mut self, words: &[usize]) -> usize {
        self.bytes(words.iter().flat_map(|word| word.to_le_bytes()).collect())
    }

    fn string(&mut self, value: &str) -> usize {
        let data = self.bytes(value.as_bytes().to_vec());
        self.words(&[data, 0, value.len(), value.len().max(16)])
    }

    fn instance(&mut self, name: &str, class: &str, children: &[SharedEntry]) -> SharedEntry {
        let name = self.string(name);
        let class = self.string(class);
        let descriptor = self.words(&[0, class]);
        let children = if children.is_empty() {
            0
        } else {
            let entries = children
                .iter()
                .flat_map(|child| [child.instance, child.owner])
                .collect::<Vec<_>>();
            let start = self.words(&entries);
            let end = start + entries.len() * 8;
            self.words(&[start, end, end])
        };
        let instance = self.words(&[descriptor, name, children]);
        SharedEntry {
            instance,
            owner: instance,
        }
    }

    fn model(roots: &[SharedEntry]) -> ActiveDataModel {
        ActiveDataModel {
            outer: 0,
            owner: 0,
            roots: roots.to_vec(),
            layout: InstanceLayout {
                data_model_instance: 0,
                self_pointer: 0,
                class_descriptor: 0,
                name: 8,
                children: 16,
            },
        }
    }
}

/// Run in a fresh test process for each image/build, with
/// RENIUM_TEST_STUDIO_IMAGE pointing to a retained Studio executable.
#[test]
#[ignore]
fn measure_cold_image_probes() -> Result<()> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    fn counters() -> Result<PROCESS_MEMORY_COUNTERS_EX> {
        let mut value: PROCESS_MEMORY_COUNTERS_EX = unsafe { zeroed() };
        value.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        anyhow::ensure!(
            unsafe {
                GetProcessMemoryInfo(
                    GetCurrentProcess(),
                    (&mut value as *mut PROCESS_MEMORY_COUNTERS_EX)
                        .cast::<PROCESS_MEMORY_COUNTERS>(),
                    value.cb,
                )
            } != 0,
            "Cannot measure process memory"
        );
        Ok(value)
    }
    let path = PathBuf::from(
        std::env::var_os("RENIUM_TEST_STUDIO_IMAGE").context("Set RENIUM_TEST_STUDIO_IMAGE")?,
    );
    let length = fs::metadata(&path)?.len();
    let before = counters()?;
    let started = Instant::now();
    let (_, serializer, stamp) = studio_layout(&path)?;
    let package = package_layout(&path)?;
    let loader = loader::prepare(&path)?;
    let after = counters()?;
    let cold_millis = started.elapsed().as_millis();
    let warm = Instant::now();
    studio_layout(&path)?;
    package_layout(&path)?;
    loader::prepare(&path)?;
    let warm_micros = warm.elapsed().as_micros();
    println!(
        "{}",
        serde_json::json!({
            "image": path, "fileBytes": length,
            "privateBefore": before.PrivateUsage, "privateAfter": after.PrivateUsage,
            "peakCommitBefore": before.PeakPagefileUsage, "peakCommitAfter": after.PeakPagefileUsage,
            "workingSetBefore": before.WorkingSetSize, "workingSetAfter": after.WorkingSetSize,
            "peakWorkingSet": after.PeakWorkingSetSize,
            "coldMillis": cold_millis, "warmMicros": warm_micros,
            "imageStamp": stamp,
            "serializer": [serializer.serializer, serializer.context_builder, serializer.context_destroy, serializer.root_collector, serializer.deallocator],
            "submitTask": package.submit_task, "functionRanges": package.function_ranges.len(),
            "loader": format!("{loader:?}"),
        })
    );
    Ok(())
}

#[test]
fn loader_retries_discovery_after_an_image_mapping_failure() -> Result<()> {
    let directory = crate::tests::support::temp_dir("native-image-retry");
    let path = directory.join("image.exe");
    fs::write(&path, b"not a PE image")?;
    let writer = fs::OpenOptions::new().write(true).open(&path)?;
    let blocked = loader::prepare(&path).unwrap_err();
    assert!(
        blocked
            .to_string()
            .contains("Cannot read Studio binary-loader image")
    );
    drop(writer);
    // No bytes or timestamps changed: retry must reach PE discovery instead
    // of retaining the temporary sharing violation as an unsupported image.
    let retried = loader::prepare(&path).unwrap_err();
    assert!(
        retried
            .to_string()
            .contains("Studio executable is too small"),
        "{retried:#}"
    );
    fs::remove_dir_all(directory)?;
    Ok(())
}

#[test]
fn property_paths_use_service_class_before_display_name() -> Result<()> {
    let memory = ProcessMemory::open_read_only(std::process::id())?;
    let mut fixture = PathFixture::default();
    let shadow = fixture.instance("ServerStorage", "Folder", &[]);
    for name in ["Vault", "ServerStorage"] {
        let service = fixture.instance(name, "ServerStorage", &[]);
        let model = PathFixture::model(&[shadow, service]);
        let path = ["ServerStorage".into()];
        for ordinals in [&[][..], &[1][..]] {
            let resolved = properties::resolve_path(&memory, &model, &path, ordinals)?;
            assert_eq!(
                resolved[0].instance, service.instance,
                "display name {name}"
            );
        }
        assert!(properties::resolve_path(&memory, &model, &path, &[2]).is_err());
    }
    let shadow_only = PathFixture::model(&[shadow]);
    assert!(
        properties::resolve_path(&memory, &shadow_only, &["ServerStorage".into()], &[]).is_err()
    );
    Ok(())
}

#[test]
fn service_capture_does_not_select_a_namesake_folder() -> Result<()> {
    let memory = ProcessMemory::open_read_only(std::process::id())?;
    let mut fixture = PathFixture::default();
    let shadow = fixture.instance("Workspace", "Folder", &[]);
    for name in ["World", "Workspace"] {
        let service = fixture.instance(name, "Workspace", &[]);
        let mut model = PathFixture::model(&[shadow, service]);
        select_service_root(&memory, &mut model, "Workspace")?;
        assert_eq!(model.roots[0].instance, service.instance);
    }
    assert!(select_service_root(&memory, &mut PathFixture::model(&[shadow]), "Workspace").is_err());
    Ok(())
}

#[test]
fn package_paths_use_service_class_and_keep_descendant_ordinals() -> Result<()> {
    let memory = ProcessMemory::open_read_only(std::process::id())?;
    let mut fixture = PathFixture::default();
    let link = fixture.instance("PackageLink", "PackageLink", &[]);
    let first = fixture.instance("Kit", "Model", &[link]);
    let second = fixture.instance("Kit", "Model", &[link]);
    let shadow = fixture.instance("ServerStorage", "Folder", &[first]);
    let service = fixture.instance("Vault", "ServerStorage", &[first, second]);
    let model = PathFixture::model(&[shadow, service]);
    let mut target = super::super::PackageTarget {
        path_segments: vec!["ServerStorage".into(), "Kit".into()],
        path_ordinals: vec![1, 2],
        expected_version: 0,
    };
    let resolved = resolve_package_target(&memory, &model, &target)?;
    assert_eq!(resolved.root.instance, second.instance);
    assert_eq!(resolved.link.instance, link.instance);
    for ordinals in [vec![], vec![1, 0], vec![1, 3], vec![0, 1], vec![2, 1]] {
        target.path_ordinals = ordinals;
        assert!(resolve_package_target(&memory, &model, &target).is_err());
    }
    target.path_ordinals = vec![1, 1];
    assert!(resolve_package_target(&memory, &PathFixture::model(&[shadow]), &target).is_err());
    Ok(())
}

#[test]
fn ordinary_native_paths_keep_names_and_positive_ordinals() -> Result<()> {
    let memory = ProcessMemory::open_read_only(std::process::id())?;
    let mut fixture = PathFixture::default();
    let first = fixture.instance("Workspace", "Folder", &[]);
    let second = fixture.instance("Workspace", "Folder", &[]);
    let root = fixture.instance("Loose", "Folder", &[first, second]);
    let model = PathFixture::model(&[root]);
    let path = ["Loose".into(), "Workspace".into()];
    let resolved = properties::resolve_path(&memory, &model, &path, &[1, 2])?;
    assert_eq!(resolved[1].instance, second.instance);
    for ordinals in [&[][..], &[1, 0], &[1, 3], &[1]] {
        assert!(properties::resolve_path(&memory, &model, &path, ordinals).is_err());
    }
    Ok(())
}

#[test]
fn native_gate_rejects_writes_allocations_and_both_thread_ownership_modes() {
    // Invalid handles/addresses must never reach a Windows mutation API.
    let memory = std::mem::ManuallyDrop::new(ProcessMemory {
        handle: null_mut(),
        pid: 0,
        start_identity: None,
        verified: Cell::new(false),
        task_abi: Cell::new(None),
    });
    assert_eq!(
        memory.write(0, &[1]).unwrap_err().to_string(),
        NATIVE_WRITES_DISABLED
    );
    assert_eq!(
        memory.allocate(1).err().unwrap().to_string(),
        NATIVE_WRITES_DISABLED
    );
    assert_eq!(
        memory.start_thread(0, 0).unwrap_err().to_string(),
        NATIVE_WRITES_DISABLED
    );
    for helper_owned in [false, true] {
        let mut remote = RemoteAllocation {
            memory: &memory,
            address: 0,
        };
        assert_eq!(
            remote
                .run_with_input_ownership(0, 0, helper_owned)
                .unwrap_err()
                .to_string(),
            NATIVE_WRITES_DISABLED
        );
    }
}

#[test]
fn native_gate_rejects_new_and_resident_helpers() {
    let memory = std::mem::ManuallyDrop::new(ProcessMemory {
        handle: null_mut(),
        pid: 0,
        start_identity: None,
        verified: Cell::new(false),
        task_abi: Cell::new(None),
    });
    let path = Path::new("resident-helper.dll");
    let resident = [ModuleEntry {
        base: 1,
        size: 1,
        name: "resident-helper.dll".into(),
        path: path.into(),
    }];
    for modules in [&[][..], &resident[..]] {
        assert_eq!(
            ensure_library_loaded(0, &memory, modules, 0, path)
                .unwrap_err()
                .to_string(),
            NATIVE_WRITES_DISABLED
        );
    }
    assert_eq!(
        ensure_helper_loaded(0, &memory, &[])
            .unwrap_err()
            .to_string(),
        NATIVE_WRITES_DISABLED
    );
    let verified = std::mem::ManuallyDrop::new(ProcessMemory {
        handle: null_mut(),
        pid: 0,
        start_identity: None,
        verified: Cell::new(true),
        task_abi: Cell::new(None),
    });
    assert_eq!(
        ensure_library_loaded(0, &verified, &resident, 0, path).unwrap(),
        1
    );
}

#[test]
fn read_only_probes_refuse_non_studio_processes_without_loading_a_helper() -> Result<()> {
    let pid = std::process::id();
    for operation in NativeOperation::ALL {
        let error = probe_operation(pid, "", operation).unwrap_err().to_string();
        assert!(
            error.contains("not Roblox Studio"),
            "{operation:?}: {error}"
        );
    }
    // Other tests of this process load system libraries meanwhile, so the
    // helper is looked for by its name.
    let helpers = modules(pid)?
        .into_iter()
        .filter(|module| module.name.starts_with("renium-studio-helper"))
        .count();
    assert_eq!(helpers, 0);
    Ok(())
}

#[test]
fn snapshot_parameters_use_discovered_layout_and_captured_roots() -> Result<()> {
    let trace = SerializerTrace {
        serializer: 1,
        context_builder: 2,
        context_destroy: 3,
        root_collector: 4,
        deallocator: 5,
    };
    for offset in [0, 0x1c8, 0x1f0, 0x298] {
        let model = ActiveDataModel {
            outer: 0x10000,
            owner: 0x20000,
            roots: vec![SharedEntry {
                instance: 0x30000,
                owner: 0x40000,
            }],
            layout: InstanceLayout {
                data_model_instance: offset,
                self_pointer: 8,
                class_descriptor: 24,
                children: 0x98,
                name: 0x50,
            },
        };
        for place in [false, true] {
            let params =
                build_parameters(0x100000, trace, &model, Path::new("snapshot.rbxl"), place)?;
            assert_eq!(
                read_u32(&params, PARAM_DATA_MODEL_INSTANCE_OFFSET)?,
                offset as u32
            );
            assert_eq!(read_u64(&params, 48)?, 0x10000);
            assert_eq!(read_u64(&params, PARAM_ROOTS)?, 0x30000);
            assert_eq!(read_u64(&params, PARAM_ROOTS + 8)?, 0x40000);
            assert_eq!(read_u32(&params, 64)?, 1);
            assert_eq!(read_u32(&params, PARAM_TIMEOUT)?, 15_000);
            assert_eq!(read_u32(&params, PARAM_CHILDREN_OFFSET)?, 0x98);
            assert_eq!(read_u32(&params, PARAM_SELF_OFFSET)?, 8);
            assert_eq!(params.len(), PARAM_SIZE);
            assert_eq!(
                read_u32(&params, PARAM_PROTOCOL_VERSION)?,
                SERIALIZER_VERSION
            );
        }
    }
    Ok(())
}

#[test]
fn embedded_helper_exports_the_matching_serializer_protocol() -> Result<()> {
    let image = PeImage::parse(HELPER_BYTES)?;
    let exports = helper_export_rvas_for(HELPER_BYTES)?;
    let rva = exports
        .get("ReniumSerializerAbiVersion")
        .copied()
        .context("Embedded helper missing ReniumSerializerAbiVersion")?;
    assert_eq!(
        read_u32(HELPER_BYTES, image.rva_to_offset(rva)?)?,
        SERIALIZER_VERSION
    );
    Ok(())
}

/// `RENIUM_PROBE_PID=PID cargo test probe_reflection_members -- --ignored --nocapture`
/// prints the reflection descriptors of the listed members in a running Studio.
#[test]
#[ignore]
fn probe_reflection_members() -> Result<()> {
    let pid: u32 = std::env::var("RENIUM_PROBE_PID")?.parse()?;
    let title = crate::studio::input::studio_window_title(pid)?;
    let current = modules(pid)?;
    let studio = current
        .iter()
        .find(|module| module.name.eq_ignore_ascii_case("RobloxStudioBeta.exe"))
        .context("Studio module missing")?;
    let layout = package_layout(&studio.path)?;
    let memory = ProcessMemory::open(pid)?;
    let model = active_data_model(pid, &memory, studio, layout.data, &title)?;
    for (class, members) in [
        (
            "StudioPublishService",
            &[
                "PublishAs",
                "ShowSaveOrPublishPlaceToRoblox",
                "SetUploadNames",
                "PublishLocked",
            ][..],
        ),
        (
            "HttpRbxApiService",
            &["GetAsync", "GetDocumentationUrl"][..],
        ),
    ] {
        let Some(service) = model.roots.iter().copied().find(|entry| {
            read_instance_class(&memory, entry.instance, model.layout).as_deref() == Some(class)
        }) else {
            println!("{class}: no service root");
            continue;
        };
        for name in members {
            match find_class_member_descriptor(&memory, service.instance, model.layout, name) {
                Ok(descriptor) => {
                    let signature = read_rtti_type(&memory, descriptor, studio.base, studio.size);
                    let kind = memory
                        .read_u64(descriptor + 0x28)
                        .ok()
                        .and_then(|kind| read_msvc_string(&memory, kind as usize));
                    println!(
                        "{class}.{name}: descriptor={descriptor:#x} kind={kind:?} rtti={signature:?}"
                    );
                }
                Err(error) => println!("{class}.{name}: {error:#}"),
            }
        }
    }
    Ok(())
}

/// `RENIUM_PROBE_PID=PID cargo test probe_publish_as_binding -- --ignored --nocapture`
/// runs the read-only StudioPublishService::PublishAs binding check without invoking it.
#[test]
#[ignore]
fn probe_publish_as_binding() -> Result<()> {
    let pid: u32 = std::env::var("RENIUM_PROBE_PID")?.parse()?;
    let title = crate::studio::input::studio_window_title(pid)?;
    let outcome = super::probe_publish_place_as(pid, &title)?;
    println!(
        "StudioPublishService.PublishAs verified on {:?}",
        outcome.window_title
    );
    Ok(())
}

/// Explicitly opt into exercising only a dedicated scratch Studio.
#[test]
#[ignore]
fn exercise_native_scratch_capture() -> Result<()> {
    let pid: u32 = std::env::var("RENIUM_NATIVE_TARGET_PID")?.parse()?;
    let title = crate::studio::input::studio_window_title(pid)?;
    anyhow::ensure!(
        title.contains("astra-native-") || title.contains("renium-native-canary-"),
        "A dedicated scratch place is required"
    );
    let directory = PathBuf::from(std::env::var("RENIUM_NATIVE_ARTIFACTS")?);
    fs::create_dir_all(&directory)?;
    let start = Instant::now();
    for index in 0..20 {
        let capture = capture_live_services(
            pid,
            &title,
            &["Workspace".into(), "ServerScriptService".into()],
            Duration::from_secs(30),
        )?;
        assert!(!capture.identities.is_empty());
        if index == 0 || index == 19 {
            println!(
                "capture {index}: {} rows",
                capture.identities.len() / CAPTURE_ROW_SIZE
            );
        }
    }
    let output = directory.join(format!(
        "native-{pid}-{}.rbxl",
        crate::app::timing::current_millis()
    ));
    let result = write_live_place(pid, &title, &output)?;
    assert!(result.instance_count > 0);
    println!(
        "snapshot: {} instances, {} bytes; 20 captures + snapshot {:.3}s; {}",
        result.instance_count,
        result.output_size,
        start.elapsed().as_secs_f64(),
        output.display()
    );
    Ok(())
}

/// Exercise engine-owned strings and the Terrain dispatcher only in a canary.
#[test]
#[ignore]
fn exercise_native_scratch_properties_and_terrain() -> Result<()> {
    use rbx_dom_weak::types::Variant;
    let pid: u32 = std::env::var("RENIUM_NATIVE_TARGET_PID")?.parse()?;
    let title = crate::studio::input::studio_window_title(pid)?;
    anyhow::ensure!(
        title.contains("astra-native-") || title.contains("renium-native-canary-"),
        "A dedicated scratch place is required"
    );
    let directory = PathBuf::from(std::env::var("RENIUM_NATIVE_ARTIFACTS")?);
    fs::create_dir_all(&directory)?;
    let mut property = prepare_property(
        pid,
        &title,
        &["ServerScriptService".into()],
        &[],
        "Name",
        Duration::from_secs(60),
    )?;
    for _ in 0..100 {
        assert_eq!(property.read()?, "ServerScriptService");
    }
    println!("100 engine-owned heap-string reads passed");

    let snapshot = directory.join(format!(
        "terrain-before-{pid}-{}.rbxl",
        crate::app::timing::current_millis()
    ));
    write_live_place(pid, &title, &snapshot)?;
    let dom = rbx_binary::from_reader(std::io::BufReader::new(fs::File::open(snapshot)?))?;
    let original = dom
        .descendants()
        .find(|node| node.class == "Terrain")
        .context("Scratch snapshot has no Terrain")?;
    let bytes = |name: &str| -> Result<Vec<u8>> {
        match original.properties.get(&name.into()) {
            Some(Variant::BinaryString(value)) => {
                let bytes: &[u8] = value.as_ref();
                Ok(bytes.to_vec())
            }
            None => Ok(Vec::new()),
            _ => bail!("Unexpected Terrain {name} representation"),
        }
    };
    let smooth = bytes("SmoothGrid")?;
    let physics = bytes("PhysicsGrid")?;
    let token = format!(
        "native-canary-terrain-{}",
        crate::app::timing::current_millis()
    );
    register_history(pid, &title, &token)?;
    let mut terrain = prepare_terrain(
        pid,
        &title,
        &["Workspace".into(), "Terrain".into()],
        &[],
        Duration::from_secs(60),
    )?;
    assert!(!terrain.write(&token, None, None)?);
    let fingerprint = terrain.fingerprint();
    // One canonical v1 chunk, 128 runs of 256 solid material-1 cells.
    let mut changed = vec![1, 5];
    changed.extend_from_slice(&[0; 12]);
    for _ in 0..128 {
        changed.extend_from_slice(&[0x81, 255]);
    }
    if smooth == changed {
        changed[13] = 1;
    }
    let result = terrain.write(&token, Some(&changed), None);
    println!(
        "Terrain mutation: {result:?}; saved grids {} / {} bytes",
        smooth.len(),
        physics.len()
    );
    // These are two standalone writes. Let deferred physics work settle, then
    // give restoration its own guard instead of reusing the first write's state.
    std::thread::sleep(Duration::from_millis(100));
    let restore = format!("{token}-restore");
    register_history(pid, &title, &restore)?;
    terrain
        .write(&restore, None, None)
        .context("Read restoration baseline")?;
    terrain
        .write(&restore, Some(&smooth), Some(&physics))
        .context("Restore saved Terrain grids")?;
    assert_eq!(terrain.fingerprint(), fingerprint);
    assert!(result?);
    println!("Terrain Clear/replace/restore passed; original fingerprint {fingerprint}");
    Ok(())
}

#[test]
fn serializer_discovery_follows_relocated_calls_and_callback_slots() -> Result<()> {
    for (call_at, lea_at, slot, capture) in [(8, 32, 16, 8), (64, 64, 0, 0), (24, 48, 40, 24)] {
        let mut fixture = SerializerFixture::new(capture)?;
        fixture.relative(0x1000 + call_at, &[0xe8], 0x1100);
        fixture.relative(0x1100 + lea_at, &[0x48, 0x8d, 0x0d], 0x3000);
        for at in (0..=slot + 8).step_by(8) {
            fixture.pointer(0x3000 + at, 0x1500);
        }
        fixture.pointer(0x3000 + slot, 0x1200);
        fixture.pointer(0x3000 + slot + 8, 0x1280);
        let image = fixture.image();
        assert_eq!(serializer_callback_target(&image, 0x1200), Some(0x1300));
        assert_eq!(serializer_callback_target(&image, 0x1280), Some(0x1400));
        assert_eq!(serializer_implementation(&image, 0x1000)?, 0x1300);
    }
    Ok(())
}

#[test]
fn serializer_discovery_refuses_wrong_stream_abi_and_ambiguous_targets() -> Result<()> {
    let mut fixture = SerializerFixture::new(0)?;
    fixture.relative(0x1020, &[0xe8], 0x1100);
    fixture.relative(0x1140, &[0x48, 0x8d, 0x0d], 0x3000);
    fixture.pointer(0x3000, 0x1280); // Binary serializer, but takes a string buffer.
    assert!(serializer_implementation(&fixture.image(), 0x1000).is_err());
    fixture.pointer(0x3008, 0x1200);
    assert_eq!(serializer_implementation(&fixture.image(), 0x1000)?, 0x1300);
    fixture.relative(0x140a, &[0xff, 0x15], 0x3100);
    assert!(serializer_implementation(&fixture.image(), 0x1000).is_err());
    // Duplicate table entries for one implementation are not ambiguity.
    fixture.pointer(0x3000, 0x1200);
    assert_eq!(serializer_implementation(&fixture.image(), 0x1000)?, 0x1300);
    Ok(())
}

#[test]
fn serializer_discovery_validates_all_forwarded_arguments_and_binary_format() -> Result<()> {
    let fixture = SerializerFixture::new(8)?;
    let original = fixture.bytes.clone();
    // Capture loads must retain their relationship, including the stack arguments.
    for needle in [
        "4c8b4920", "4c8b4118", "488b5110", "488b4148", "8b4128", "488b4908",
    ] {
        let mut changed = SerializerFixture {
            bytes: original.clone(),
        };
        let pattern = hex(needle)?;
        let at = memmem::find(&changed.bytes[0x600..0x660], &pattern).unwrap() + 0x600;
        changed.bytes[at + pattern.len() - 1] += 8;
        assert_eq!(serializer_callback_target(&changed.image(), 0x1200), None);
    }
    assert!(serializer_stream_contract(
        &fixture.image(),
        0x1300,
        0x3100
    )?);
    for offset in [0x702, 0x712, 0x1520] {
        // Header, chunk reference, import name.
        let mut changed = SerializerFixture {
            bytes: original.clone(),
        };
        changed.bytes[offset] ^= 1;
        let image = changed.image();
        assert!(
            serializer_stream_write(&image).is_err()
                || !serializer_stream_contract(&image, 0x1300, 0x3100)?
        );
    }
    Ok(())
}

struct SerializerFixture {
    bytes: Vec<u8>,
}

impl SerializerFixture {
    fn new(capture: u8) -> Result<Self> {
        let mut fixture = Self {
            bytes: vec![0; 0x1900],
        };
        fixture.bytes[0x400..0x1400].fill(0x90);
        put_u32(&mut fixture.bytes, 0x3c, 0x80);
        put_u32(&mut fixture.bytes, 0x98 + 108, 16);
        put_u32(&mut fixture.bytes, 0x98 + 112 + 12 * 8, 0x3100);
        put_u32(&mut fixture.bytes, 0x98 + 116 + 12 * 8, 8);
        put_u64(&mut fixture.bytes, 0x1500, 0x311e);
        let name = b"?write@?$basic_ostream@DU?$char_traits@D@std@@@std@@QEAAAEAV12@PEBD_J@Z\0";
        fixture.bytes[0x1520..0x1520 + name.len()].copy_from_slice(name);
        for (n, start) in [0x1000, 0x1100, 0x1200, 0x1280, 0x1300, 0x1400, 0x1500]
            .into_iter()
            .enumerate()
        {
            put_u32(&mut fixture.bytes, 0x1800 + n * 12, start);
            put_u32(&mut fixture.bytes, 0x1804 + n * 12, start + 0x80);
        }
        // Deliberately unrelated prologues: neither is a locator signature.
        let prologue = hex("48895c2410488974241848897c242055")?;
        fixture.bytes[0x500..0x500 + prologue.len()].copy_from_slice(&prologue);
        fixture.callback(0x1200, capture, 0x1300)?;
        fixture.callback(0x1280, capture, 0x1400)?;
        for rva in [0x1300, 0x1400] {
            let offset = fixture.image().rva_to_offset(rva)?;
            fixture.bytes[offset..offset + 2].copy_from_slice(&[0x48, 0xb8]);
            fixture.bytes[offset + 2..offset + 10].copy_from_slice(b"<roblox!");
            for (n, chunk) in [b"INST\0", b"PROP\0", b"PRNT\0", b"END\0\0"]
                .into_iter()
                .enumerate()
            {
                fixture.bytes[0x15c0 + n * 8..0x15c5 + n * 8].copy_from_slice(chunk);
                fixture.relative(rva + 16 + n * 7, &[0x48, 0x8d, 0x15], 0x31c0 + n * 8);
            }
        }
        fixture.relative(0x130a, &[0xff, 0x15], 0x3100);
        Ok(fixture)
    }

    fn callback(&mut self, rva: usize, base: u8, target: usize) -> Result<()> {
        let mut code = hex("4883ec68488b41")?;
        code.push(base + 72);
        for (opcode, field) in [("4c8b49", 24), ("4c8b41", 16), ("488b51", 8)] {
            code.extend(hex(opcode)?);
            code.push(base + field);
        }
        code.extend(hex("48c7442450000000004889442448")?);
        for (field, stack) in [(64, 0x40), (56, 0x38), (48, 0x30), (40, 0x28)] {
            code.extend([
                0x48,
                0x8b,
                0x41,
                base + field,
                0x48,
                0x89,
                0x44,
                0x24,
                stack,
            ]);
        }
        code.extend([0x8b, 0x41, base + 32]);
        if base == 0 {
            code.extend([0x48, 0x8b, 0x09]);
        } else {
            code.extend([0x48, 0x8b, 0x49, base]);
        }
        code.extend([0x89, 0x44, 0x24, 0x20]);
        let offset = self.image().rva_to_offset(rva)?;
        self.bytes[offset..offset + code.len()].copy_from_slice(&code);
        self.relative(rva + code.len(), &[0xe8], target);
        self.bytes[offset + code.len() + 5..offset + code.len() + 10]
            .copy_from_slice(&[0x48, 0x83, 0xc4, 0x68, 0xc3]);
        Ok(())
    }

    fn relative(&mut self, rva: usize, opcode: &[u8], target: usize) {
        let offset = self.image().rva_to_offset(rva).unwrap();
        self.bytes[offset..offset + opcode.len()].copy_from_slice(opcode);
        let displacement = target as i32 - (rva + opcode.len() + 4) as i32;
        self.bytes[offset + opcode.len()..offset + opcode.len() + 4]
            .copy_from_slice(&displacement.to_le_bytes());
    }

    fn pointer(&mut self, rva: usize, target: usize) {
        let offset = self.image().rva_to_offset(rva).unwrap();
        put_u64(&mut self.bytes, offset, 0x100000 + target);
    }

    fn image(&self) -> PeImage<'_> {
        let sections = [
            (b".text\0\0\0", 0x1000, 0x400, 0x1000, 0x2000_0000),
            (b".rdata\0\0", 0x3000, 0x1400, 0x400, 0),
            (b".pdata\0\0", 0x4000, 0x1800, 7 * 12, 0),
        ]
        .into_iter()
        .map(
            |(name, virtual_address, raw_offset, raw_size, characteristics)| PeSection {
                name: *name,
                virtual_address,
                virtual_size: raw_size,
                raw_offset,
                raw_size,
                characteristics,
            },
        )
        .collect();
        PeImage {
            bytes: &self.bytes,
            image_base: 0x100000,
            image_stamp: [1, 2, 3],
            sections,
        }
    }
}

#[test]
fn task_submitter_discovery_survives_relocated_context_fields() {
    // Exercise 0.748 (+0x20/+0x30), 0.749 (+0x30/+0x40), and a future 32-bit
    // displacement (+0x120/+0x130) layout through the structural anchor path.
    for (receiver_field, ctrl_field, use_disp32) in [
        (0x20u32, 0x30u32, false),
        (0x30u32, 0x40u32, false),
        (0x120u32, 0x130u32, true),
    ] {
        let mut fixture = SerializerFixture::new(0).unwrap();
        for fn_rva in [0x1100, 0x1200, 0x1400] {
            let off = fixture.image().rva_to_offset(fn_rva).unwrap();
            fixture.bytes[off..off + 0x80].fill(0x90);
        }
        let anchor = b"[DFLog::RealtimeMedia] Failed to submit {} task\0";
        let str_off = fixture.image().rva_to_offset(0x3200).unwrap();
        fixture.bytes[str_off..str_off + anchor.len()].copy_from_slice(anchor);

        // Function at 0x1100: caller that calls submitter (0x1200) and a decoy
        // logger (0x1400) before referencing the log string at 0x3200.
        fixture.relative(0x1100, &[0xE8], 0x1200);
        fixture.relative(0x1105, &[0xE8], 0x1400);
        fixture.relative(0x110A, &[0x48, 0x8D, 0x15], 0x3200);
        let caller_ret = fixture.image().rva_to_offset(0x1111).unwrap();
        fixture.bytes[caller_ret] = 0xC3;

        // Function at 0x1200: realistic submit_task body with lock inc + vtable call.
        let mut submit = vec![
            0x48, 0x89, 0x5C, 0x24, 0x10, // mov [rsp+10h], rbx
            0x48, 0x89, 0x74, 0x24, 0x18, // mov [rsp+18h], rsi
            0x57, // push rdi
            0x48, 0x83, 0xEC, 0x60, // sub rsp, 60h
            0x41, 0x8B, 0xF8, // mov edi, r8d
            0x48, 0x8B, 0xF2, // mov rsi, rdx
            0x48, 0x8B, 0xD9, // mov rbx, rcx
            0x0F, 0x57, 0xC0, // xorps xmm0, xmm0
            0xF3, 0x0F, 0x7F, 0x44, 0x24, 0x20, // movdqu [rsp+20h], xmm0
        ];
        if use_disp32 {
            submit.extend([0x4C, 0x8B, 0x89]);
            submit.extend(ctrl_field.to_le_bytes());
        } else {
            submit.extend([0x4C, 0x8B, 0x49, ctrl_field as u8]);
        }
        submit.extend([
            0x4D, 0x85, 0xC9, // test r9, r9
            0x74, 0x05, // jz +5
            0xF0, 0x41, 0xFF, 0x41, 0x08, // lock inc dword [r9+8]
        ]);
        if use_disp32 {
            submit.extend([0x48, 0x8B, 0x8B]);
            submit.extend(receiver_field.to_le_bytes());
        } else {
            submit.extend([0x48, 0x8B, 0x4B, receiver_field as u8]);
        }
        submit.extend([
            0x48, 0x8B, 0x01, // mov rax, [rcx]
            0x44, 0x8B, 0xC7, // mov r8d, edi
            0x48, 0x8B, 0xD6, // mov rdx, rsi
            0xFF, 0x50, 0x40, // call qword [rax+40h]
            0xB0, 0x01, // mov al, 1
            0x48, 0x83, 0xC4, 0x60, // add rsp, 60h
            0x5F, // pop rdi
            0xC3, // ret
        ]);
        let submit_off = fixture.image().rva_to_offset(0x1200).unwrap();
        fixture.bytes[submit_off..submit_off + submit.len()].copy_from_slice(&submit);

        // Decoy logger at 0x1400 (no submit_fields, no lock inc).
        let decoy_off = fixture.image().rva_to_offset(0x1400).unwrap();
        fixture.bytes[decoy_off..decoy_off + 3].copy_from_slice(&[0x33, 0xC0, 0xC3]);

        let image = fixture.image();
        assert_eq!(
            renderer_submit_task_rva(&fixture.bytes, &image).unwrap(),
            0x1200
        );
    }

    // Without a valid submitter body (decoy only), discovery must refuse.
    let mut broken = SerializerFixture::new(0).unwrap();
    for fn_rva in [0x1100, 0x1200, 0x1400] {
        let off = broken.image().rva_to_offset(fn_rva).unwrap();
        broken.bytes[off..off + 0x80].fill(0x90);
    }
    let anchor = b"[DFLog::RealtimeMedia] Failed to submit {} task\0";
    let str_off = broken.image().rva_to_offset(0x3200).unwrap();
    broken.bytes[str_off..str_off + anchor.len()].copy_from_slice(anchor);
    broken.relative(0x1100, &[0xE8], 0x1400);
    broken.relative(0x1105, &[0x48, 0x8D, 0x15], 0x3200);
    let decoy_off = broken.image().rva_to_offset(0x1400).unwrap();
    broken.bytes[decoy_off..decoy_off + 3].copy_from_slice(&[0x33, 0xC0, 0xC3]);
    let image = broken.image();
    assert!(renderer_submit_task_rva(&broken.bytes, &image).is_err());
}
