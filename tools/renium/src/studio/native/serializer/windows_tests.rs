use super::*;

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

#[test]
fn serializer_discovery_accepts_frame_alias_and_twelve_arg_abi_but_rejects_thirteenth() -> Result<()>
{
    let mut fixture = SerializerFixture::new(0)?;
    fixture.relative(0x1020, &[0xe8], 0x1100);
    fixture.relative(0x1140, &[0x48, 0x8d, 0x0d], 0x3000);
    fixture.pointer(0x3000, 0x1200);
    // 0.750-style callback: mov r11, rsp; sub rsp, 0x68; xor eax, eax;
    // stores [r11 - 0x10] (= [rsp + 0x58]) and [r11 - 0x18] (= [rsp + 0x50]) = 0,
    // plus captured fields via [r11 - disp] and [rsp + 0x20].
    let mut code = hex("4c8bdc4883ec684c8b491833c04c8b4110488b5108\
         498943f0498943e8\
         488b4148498943e0\
         488b4140498943d8\
         488b4138498943d0\
         488b4130498943c8\
         488b4128498943c0\
         8b4120488b0989442420")?;
    let offset = fixture.image().rva_to_offset(0x1200)?;
    fixture.bytes[offset..offset + 0x80].fill(0x90);
    fixture.bytes[offset..offset + code.len()].copy_from_slice(&code);
    fixture.relative(0x1200 + code.len(), &[0xe8], 0x1300);
    fixture.bytes[offset + code.len() + 5..offset + code.len() + 10]
        .copy_from_slice(&[0x48, 0x83, 0xc4, 0x68, 0xc3]);
    assert_eq!(serializer_implementation(&fixture.image(), 0x1000)?, 0x1300);

    // Adding a 13th stack argument at [r11 - 0x08] (= [rsp + 0x60]) must be rejected.
    let mut thirteen = SerializerFixture {
        bytes: fixture.bytes.clone(),
    };
    code = hex("4c8bdc4883ec684c8b491833c04c8b4110488b5108\
         498943f8498943f0498943e8\
         488b4148498943e0\
         488b4140498943d8\
         488b4138498943d0\
         488b4130498943c8\
         488b4128498943c0\
         8b4120488b0989442420")?;
    thirteen.bytes[offset..offset + 0x80].fill(0x90);
    thirteen.bytes[offset..offset + code.len()].copy_from_slice(&code);
    thirteen.relative(0x1200 + code.len(), &[0xe8], 0x1300);
    thirteen.bytes[offset + code.len() + 5..offset + code.len() + 10]
        .copy_from_slice(&[0x48, 0x83, 0xc4, 0x68, 0xc3]);
    assert_eq!(serializer_callback_target(&thirteen.image(), 0x1200), None);
    Ok(())
}

#[test]
fn bound_func_rtti_matcher_accepts_749_and_750_and_rejects_mismatches() {
    let cases = [
        (
            publish_as::PUBLISH_AS_RTTI,
            ".?AV?$BoundFuncDesc@VStudioPublishService@RBX@@$$A6AX_J00_NVVariant@Reflection@2@11@Z$0A@V?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@std@@$06@Reflection@RBX@@",
        ),
        (
            ".?AV?$BoundFuncDesc@VChangeHistoryService@RBX@@$$A6AXXZ$0A@$0A@@Reflection@RBX@@",
            ".?AV?$BoundFuncDesc@VChangeHistoryService@RBX@@$$A6AXXZ$0A@V?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@std@@$0A@@Reflection@RBX@@",
        ),
        (
            ".?AV?$BoundFuncDesc@VVirtualInputManager@RBX@@$$A6AXH@Z$0A@$00@Reflection@RBX@@",
            ".?AV?$BoundFuncDesc@VVirtualInputManager@RBX@@$$A6AXH@Z$0A@V?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@std@@$00@Reflection@RBX@@",
        ),
        (
            gamepad::KEY.signature,
            ".?AV?$BoundFuncDesc@VVirtualInputManager@RBX@@$$A6AX_NW4KeyCode@2@0V?$shared_ptr@VInstance@RBX@@@std@@@Z$0A@V?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@5@$03@Reflection@RBX@@",
        ),
        (
            gamepad::MOUSE_BUTTON.signature,
            ".?AV?$BoundFuncDesc@VVirtualInputManager@RBX@@$$A6AXHHH_NV?$shared_ptr@VInstance@RBX@@@std@@H@Z$0A@V?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@4@$05@Reflection@RBX@@",
        ),
        (
            ".?AV?$BoundFuncDesc@VInstance@RBX@@$$A6A?AV?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@std@@H@Z$0A@$00@Reflection@RBX@@",
            ".?AV?$BoundFuncDesc@VInstance@RBX@@$$A6A?AV?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@std@@H@Z$0A@V34@$00@Reflection@RBX@@",
        ),
        (
            ".?AV?$BoundYieldFuncDesc@VDataModel@RBX@@$$A6A?AV?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@std@@V34@00W4HttpRequestType@2@@Z$00$03@Reflection@RBX@@",
            ".?AV?$BoundYieldFuncDesc@VDataModel@RBX@@$$A6A?AV?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@std@@V34@00W4HttpRequestType@2@@Z$00V34@$03@Reflection@RBX@@",
        ),
        (
            ".?AV?$BoundFuncDesc@VSelection@RBX@@$$A6AXV?$shared_ptr@$$CBV?$vector@V?$shared_ptr@VInstance@RBX@@@std@@V?$allocator@V?$shared_ptr@VInstance@RBX@@@std@@@2@@std@@@std@@@Z$0A@$00@Reflection@RBX@@",
            ".?AV?$BoundFuncDesc@VSelection@RBX@@$$A6AXV?$shared_ptr@$$CBV?$vector@V?$shared_ptr@VInstance@RBX@@@std@@V?$allocator@V?$shared_ptr@VInstance@RBX@@@std@@@2@@std@@@std@@@Z$0A@V?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@4@$00@Reflection@RBX@@",
        ),
    ];
    for (v749, v750) in cases {
        assert!(matches_bound_func_rtti(v749, v749), "{v749}");
        assert!(matches_bound_func_rtti(v750, v749), "{v750}");
    }
    // Wrong arity, non-string extra template param, and backref without prior std::string must fail.
    let expected =
        ".?AV?$BoundFuncDesc@VVirtualInputManager@RBX@@$$A6AXH@Z$0A@$00@Reflection@RBX@@";
    assert!(!matches_bound_func_rtti(
        ".?AV?$BoundFuncDesc@VVirtualInputManager@RBX@@$$A6AXH@Z$0A@V?$basic_string@DU?$char_traits@D@std@@V?$allocator@D@2@@std@@$01@Reflection@RBX@@",
        expected,
    ));
    assert!(!matches_bound_func_rtti(
        ".?AV?$BoundFuncDesc@VVirtualInputManager@RBX@@$$A6AXH@Z$0A@H$00@Reflection@RBX@@",
        expected,
    ));
    assert!(!matches_bound_func_rtti(
        ".?AV?$BoundFuncDesc@VVirtualInputManager@RBX@@$$A6AXH@Z$0A@V34@$00@Reflection@RBX@@",
        expected,
    ));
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
    let shadow = fixture.instance("StudioPublishService", "Folder", &[]);
    let service = fixture.instance("Renamed", "StudioPublishService", &[]);
    let resolve = |roots: &[SharedEntry]| {
        publish_as::find_studio_publish_service(&memory, &PathFixture::model(roots))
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
        let mut read = |words: &[usize], fields: &HashSet<_>| {
            publish_as::publish_as_defaults(&memory, fixture.words(words), fields)
        };
        let mut referenced = fields(slot).collect::<HashSet<_>>();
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
