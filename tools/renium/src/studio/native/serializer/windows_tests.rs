use super::*;

/// Invalid handles and addresses must never reach a Windows mutation API.
fn unopened(verified: bool) -> std::mem::ManuallyDrop<ProcessMemory> {
    std::mem::ManuallyDrop::new(ProcessMemory {
        handle: null_mut(),
        pid: 0,
        start_identity: None,
        verified: Cell::new(verified),
        task_abi: Cell::new(None),
        seen: RefCell::default(),
        files: RefCell::default(),
        file: None,
    })
}

#[test]
fn a_helper_that_several_need_at_once_is_written_once() {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    let path = crate::tests::support::temp_dir("helper-at-once").join("helper.dll");
    let cut_off = path.with_file_name("cut-off.dll");
    fs::write(&cut_off, [7; 96]).unwrap();
    install_helper(&cut_off, &[7; 4096]).unwrap();
    assert_eq!(fs::read(&cut_off).unwrap(), [7; 4096]);
    let start = std::sync::Barrier::new(8);
    let install = || {
        start.wait();
        install_helper(&path, &[7; 4096]).unwrap();
        // Loaded from now on, as far as whoever replaces it can tell.
        let mut loaded = fs::OpenOptions::new();
        let loaded = loaded.read(true).share_mode(FILE_SHARE_READ);
        loaded.open(&path).unwrap()
    };
    std::thread::scope(|scope| {
        let all = [(); 8].map(|()| scope.spawn(install));
        all.map(|one| one.join().unwrap())
    });
}

#[test]
fn a_search_reads_a_page_once_and_forgets_it_at_its_end() {
    let memory = ProcessMemory::open_read_only(std::process::id()).unwrap();
    let value = Box::new(Cell::new(1u32));
    let address = value.as_ptr() as usize;
    let page = |at, kind| unsafe {
        windows_sys::Win32::System::Memory::VirtualAlloc(at, PAGE, kind, PAGE_READWRITE)
    };
    let missing = page(null(), MEM_RESERVE);
    {
        let _search = memory.search();
        assert_eq!(memory.read_u32(address).unwrap(), 1);
        value.set(2);
        drop(memory.search());
        assert_eq!(memory.read_u32(address).unwrap(), 1);
        assert!(memory.read_u32(missing as usize).is_err());
        page(missing, MEM_COMMIT);
        assert!(memory.read_u32(missing as usize).is_err());
        memory.look_again();
        assert_eq!(memory.read_u32(address).unwrap(), 2);
        value.set(3);
        assert_eq!(memory.read_u32(address).unwrap(), 2);
    }
    assert_eq!(memory.read_u32(missing as usize).unwrap(), 0);
    assert_eq!(memory.read_u32(address).unwrap(), 3);
}

#[test]
fn libraries_are_listed_again_only_after_one_was_loaded() {
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let memory = ProcessMemory::open_read_only(std::process::id()).unwrap();
    // Other tests may load libraries meanwhile.
    let kept = |_| Arc::ptr_eq(&memory.modules().unwrap(), &memory.modules().unwrap());
    assert!((0..20).any(kept));
    let name = wide("sfc.dll");
    let library = unsafe { GetModuleHandleW(name.as_ptr()) };
    assert!(library.is_null());
    assert!(find_module(&memory.modules().unwrap(), "sfc.dll").is_none());
    let library = unsafe { LoadLibraryW(name.as_ptr()) };
    assert!(!library.is_null());
    let loaded = memory.modules().unwrap();
    let listed = find_module(&loaded, "sfc.dll").unwrap();
    assert_eq!(listed.base, library as usize);
}

#[test]
fn libraries_are_listed_as_windows_lists_them() {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
    };
    let text =
        |text: &[u16]| String::from_utf16_lossy(text.split(|unit| *unit == 0).next().unwrap());
    let windows = || unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, std::process::id());
        let mut entry: MODULEENTRY32W = zeroed();
        entry.dwSize = size_of_val(&entry) as u32;
        let mut listed = Vec::new();
        let mut is_there = Module32FirstW(snapshot, &mut entry);
        while is_there != 0 {
            let names = [&entry.szModule[..], &entry.szExePath].map(text);
            listed.push((
                entry.modBaseAddr as usize,
                entry.modBaseSize as usize,
                names,
            ));
            is_there = Module32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
        listed
    };
    let memory = ProcessMemory::open_read_only(std::process::id()).unwrap();
    let own = || {
        let listed = memory.modules().unwrap();
        let entry = |module: &ModuleEntry| {
            let names = [module.name.clone(), module.path.display().to_string()];
            (module.base, module.size, names)
        };
        listed.iter().map(entry).collect::<Vec<_>>()
    };
    // Other tests may load libraries meanwhile.
    assert!(
        (0..20).any(|_| own() == windows()),
        "{:?}\n{:?}",
        own(),
        windows()
    );
}

#[test]
fn native_gate_rejects_writes_allocations_and_both_thread_ownership_modes() {
    let memory = unopened(false);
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
    let memory = unopened(false);
    let path = Path::new("resident-helper.dll");
    let resident = [ModuleEntry {
        base: 1,
        size: 1,
        name: "resident-helper.dll".into(),
        path: path.into(),
    }];
    for modules in [&[][..], &resident[..]] {
        assert_eq!(
            ensure_library_loaded(&memory, modules, 0, path)
                .unwrap_err()
                .to_string(),
            NATIVE_WRITES_DISABLED
        );
    }
    assert_eq!(
        ensure_helper_loaded(&memory, &[]).unwrap_err().to_string(),
        NATIVE_WRITES_DISABLED
    );
    let verified = unopened(true);
    assert_eq!(
        ensure_library_loaded(&verified, &resident, 0, path).unwrap(),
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
        .iter()
        .filter(|module| module.name.starts_with("renium-studio-helper"))
        .count();
    assert_eq!(helpers, 0);
    Ok(())
}

#[test]
fn a_studio_that_has_not_opened_its_sound_yet_has_no_defect() {
    let silent = probes::audio_probe(&unopened(true), &[]).unwrap_err();
    assert!(silent.is::<Unjudged>(), "{silent:#}");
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
fn property_paths_go_through_instances_without_a_name() -> Result<()> {
    let memory = ProcessMemory::open_read_only(std::process::id())?;
    let mut fixture = PathFixture::default();
    let part = fixture.instance("Part", "Part", &[]);
    let named = fixture.instance("Model", "Model", &[]);
    let unnamed = fixture.instance("", "Model", &[part]);
    let service = fixture.instance("Workspace", "Workspace", &[named, unnamed]);
    let model = PathFixture::model(&[service]);
    let path = ["Workspace", "", "Part"].map(String::from);
    let resolved = properties::resolve_path(&memory, &model, &path, &[1, 1, 1])?;
    assert_eq!(resolved[2].instance, part.instance);
    Ok(())
}

#[test]
fn names_classes_and_children_are_read_as_studio_keeps_them() -> Result<()> {
    let memory = ProcessMemory::open_read_only(std::process::id())?;
    let mut fixture = PathFixture::default();
    let name = |fixture: &mut PathFixture, name| {
        let instance = fixture.words(&[name]);
        read_instance_name_at(&memory, instance, 0)
    };
    for (written, read) in [
        ("Base plate", Some("Base plate")),
        ("two\nlines\tof it", Some("two\nlines\tof it")),
        ("no\u{14}name", None),
        ("", Some("")),
    ] {
        let text = fixture.string(written);
        assert_eq!(name(&mut fixture, text).as_deref(), read);
    }
    let text = fixture.bytes(b"Baseplate".to_vec());
    let counted = fixture.words(&[5, text, 0, 9, 16]);
    assert_eq!(name(&mut fixture, counted).as_deref(), Some("Baseplate"));
    assert_eq!(name(&mut fixture, 7), None);

    let class = fixture.string("Part");
    let descriptor = fixture.words(&[0, class]);
    for (descriptor, read) in [(descriptor, Some("Part")), (0, None), (7, None)] {
        let instance = fixture.words(&[descriptor]);
        let class = read_instance_class_at(&memory, instance, 0);
        assert_eq!(class.as_deref(), read);
    }

    let part = fixture.instance("Part", "Part", &[]);
    let gone = SharedEntry {
        instance: 0,
        owner: 0,
    };
    let model = fixture.instance("Model", "Model", &[part, gone, part]);
    let children = |instance| read_children_at(&memory, instance, 16);
    assert!(children(model.instance).unwrap() == [part, part]);
    assert!(children(part.instance).unwrap().is_empty());
    let list = fixture.words(&[part.instance, part.owner]);
    for (begin, end, capacity) in [(16, 0, 16), (0, 16, 8), (0, 8, 16)] {
        let vector = fixture.words(&[list + begin, list + end, list + capacity]);
        let broken = fixture.words(&[0, 0, vector]);
        assert!(children(broken).is_none(), "{begin} {end} {capacity}");
    }
    let broken = fixture.words(&[0, 0, 7]);
    assert!(children(broken).is_none());
    Ok(())
}

#[test]
fn a_function_of_a_loaded_library_is_found_in_it() -> Result<()> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    let memory = ProcessMemory::open_read_only(std::process::id())?;
    let loaded = memory.modules()?;
    let found = library_exports(&memory, &loaded, "kernel32.dll", &["Sleep"])?.unwrap();
    // SAFETY: both names end with a zero, and the library is always loaded.
    let sleep = unsafe {
        let library = GetModuleHandleW(windows_sys::w!("kernel32.dll"));
        GetProcAddress(library, c"Sleep".as_ptr().cast()).unwrap() as usize - library as usize
    };
    assert_eq!(found, [("Sleep".to_owned(), sleep)]);
    let absent = library_exports(&memory, &loaded, "no-such-library.dll", &["Sleep"])?;
    assert!(absent.is_none());
    assert!(library_exports(&memory, &loaded, "kernel32.dll", &["NoSuchName"]).is_err());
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
    let service = fixture.instance("World", "Workspace", &[]);
    for known in [service.instance, shadow.instance] {
        let mut model = PathFixture::model(&[shadow, service]);
        model.classes = HashMap::from([(known, "Workspace".into())]).into();
        assert!(service_roots(&memory, &model, "Workspace") == [service]);
    }
    let shadow = fixture.instance("StudioPublishService", "Folder", &[]);
    let service = fixture.instance("Renamed", "StudioPublishService", &[]);
    let resolve = |roots: &[SharedEntry]| {
        service_root(&memory, &PathFixture::model(roots), "StudioPublishService")
    };
    assert_eq!(resolve(&[shadow, service])?.instance, service.instance);
    assert!(resolve(&[shadow]).is_err());
    assert!(resolve(&[service, service]).is_err());
    Ok(())
}

#[test]
fn publish_as_discovers_relocated_defaults_and_rejects_ambiguous_or_invalid_tables() -> Result<()> {
    let memory = ProcessMemory::open_read_only(std::process::id())?;
    let mut fixture = PathFixture::default();
    let void_type = fixture.words(&[0]);
    let empty = fixture.words(&[void_type, 0]);
    let missing_type = fixture.words(&[0, 0]);
    let data = fixture.words(&[void_type, 1]);
    let yes = fixture.words(&[1]);
    let no = fixture.words(&[0]);
    let invalid = fixture.words(&[2]);
    let defaults = [0, 0, 0, 0, empty, yes, no];
    let fields = |slot: usize| (4..7).map(move |i| ((slot + i) * 8, usize::MAX));
    for slot in [10, 39] {
        let mut words = vec![0; slot];
        words.extend(defaults);
        words.extend(defaults); // A lookalike outside the referenced fields must be ignored.
        let mut read = |words: &[usize], fields: &BTreeSet<_>| {
            publish_as::publish_as_defaults(&memory, fixture.words(words), fields)
        };
        let mut referenced = fields(slot).collect::<BTreeSet<_>>();
        assert_eq!(read(&words, &referenced)?, (slot * 8, void_type as u64));
        for (index, value, reason) in [
            (3, yes, "required parameter"),
            (4, 0, "default table not found"),
            (4, missing_type, "Variant type pointer"),
            (4, data, "not empty"),
            (5, invalid, "bool parameter 6"),
            (6, 0, "bool parameter 7"),
        ] {
            let mut changed = words.clone();
            changed[slot + index] = value;
            let error = read(&changed, &referenced).unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
        }
        referenced.extend(fields(slot + 7));
        let error = read(&words, &referenced).unwrap_err().to_string();
        assert!(error.contains("multiple matching"), "{error}");
    }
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
fn the_edited_place_is_told_from_a_running_test() -> Result<()> {
    let memory = ProcessMemory::open_read_only(std::process::id())?;
    let mut fixture = PathFixture::default();
    let mut signs = |net: Option<&str>, in_player: Option<&str>| {
        let below = Vec::from_iter(in_player.map(|class| fixture.instance(class, class, &[])));
        let player = fixture.instance("Player1", "Player", &below);
        let mut roots = vec![fixture.instance("Players", "Players", &[player])];
        roots.extend(net.map(|class| fixture.instance(class, class, &[])));
        let mut model = PathFixture::model(&roots);
        model.classes = root_classes(&memory, &roots, model.layout).into();
        signs_of_a_test(&memory, &model)
    };
    let client = signs(Some("NetworkClient"), Some("PlayerScripts"));
    let shared = signs(Some("NetworkClient"), Some("PlayerGui"));
    let alone = signs(None, None);
    assert!(alone < shared && shared < client);
    Ok(())
}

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
        if value.is_empty() {
            return self.words(&[0, 0, 0, 15]);
        }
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
            classes: Arc::default(),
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
