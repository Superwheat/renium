use super::*;
use crate::studio::native::serializer::x64::flow::{Code, Range};

fn hex(value: &str) -> Result<Vec<u8>> {
    value
        .as_bytes()
        .chunks(2)
        .map(|digits| Ok(u8::from_str_radix(std::str::from_utf8(digits)?, 16)?))
        .collect()
}

fn checked(bytes: &[u8], entry: u64, argument: usize, table: u64) -> Option<usize> {
    dispatch_field_fetch(
        entry,
        &mut |address, _| (address == entry).then(|| bytes.to_vec()),
        false,
        None,
        &mut |_, state| callback_table(state, argument) == Some(table),
    )
}

fn dispatcher(field: i32, buffer: u8, argument: usize) -> Vec<u8> {
    let mut code = vec![
        0x48,
        0x89,
        0xcb, // mov rbx,rcx (descriptor)
        0x48,
        0x89,
        0xd6, // mov rsi,rdx (instance)
        0x48,
        0x81,
        0xec,
        0x00,
        0x02,
        0x00,
        0x00, // sub rsp,512
        0x48,
        0x8d,
        0x05,
        0xec,
        0x0f,
        0x00,
        0x00, // lea rax,[rip] => 0x1000
        0x48,
        0x89,
        0x44,
        0x24,
        buffer, // mov [rsp+buffer],rax (vtable)
        0x4c,
        0x8d,
        0x4c,
        0x24,
        buffer, // lea r9,[rsp+buffer]
        0x4c,
        0x89,
        0x4c,
        0x24,
        buffer + 56, // mov [rsp+buffer+56],r9
    ];
    if argument == 5 {
        code.extend([0x4c, 0x89, 0x4c, 0x24, 0x28]); // fifth stack slot
    }
    code.extend([0x48, 0x63, 0x8b]); // movsxd rcx,[rbx+adjustment]
    code.extend((field + 8).to_le_bytes());
    code.extend([0x48, 0x01, 0xf1, 0x48, 0x8b, 0x83]); // add rcx,rsi; mov rax,[rbx+field]
    code.extend(field.to_le_bytes());
    code.extend([0xff, 0xd0, 0xc3]); // call rax; ret
    code
}

#[test]
fn yield_callback_rejects_unproven_paths_and_unmodelled_mutation() {
    let code = dispatcher(0xa8, 0x40, 3);
    for at in [13usize, 20, 25, 30] {
        let mut branched = code.clone();
        // A conditional path skips the next constructor operation.
        branched.splice(at..at, [0x74, if at == 13 { 7 } else { 5 }]);
        assert_eq!(checked(&branched, 0, 3, 0x1000), None);
    }
    let mut escaped = code.clone();
    escaped.splice(35..35, [0x4c, 0x89, 0xc9, 0xe8, 0, 0, 0, 0]);
    assert_eq!(checked(&escaped, 0, 3, 0x1000), None);
    for end in [13, 20, 35, code.len() - 1] {
        assert_eq!(checked(&code[..end], 0, 3, 0x1000), None);
    }
}

#[test]
fn continuation_analysis_follows_verified_unwind_fragments_and_refuses_missing_ones() {
    let rows: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../../native/tests/windows-yield-fragments.json"
    ))
    .unwrap();
    for slide in [0, 0x40000000] {
        let entry = 0xfcc640 + slide;
        let analyze = |missing: bool| {
            dispatch_analysis(
                entry,
                &mut |at, _| {
                    rows.iter().find_map(|row| {
                        let rva = row["entry"].as_u64().unwrap();
                        (at == rva + slide && !(missing && rva == 0x7a45df))
                            .then(|| hex(row["hex"].as_str().unwrap()).unwrap())
                    })
                },
                false,
                0,
                &mut |_, _| true,
            )
        };
        assert_eq!(analyze(false), Some(HashSet::new()));
        assert_eq!(analyze(true), None);
    }
}

#[test]
fn tagged_consumers_validate_ownership_and_changed_layouts() {
    for (role, entry, encoded) in [
        (
            1,
            0x775fc0,
            "48895c2408488974242057415641574883ec20488bda488bf9488b4a18488bc14883e0fc4c8bc04983e0f87420d0f9f6c101743ec0f802f6d0a801742c0f10020f1107f20f104a10f20f114f10488b431848894718488b5c2440488b7424584883c420415f415e5fc3488bcf41ff5008ebdb4c8b72084c8b7a104c897c2448498bd7498bcee89697f302488bf04889442450488b43184883e0fc0fb6c8c0f902f6d1f6c101741b4d8bc6488b13488bcee87ddf04074889374c8977084c897f10eb8b4883e0f8488b4008488b13488bceffd0904889374c8977084c897f10e96affffff",
        ),
        (
            3,
            0x770bf0,
            "48895c2408574883ec204c8b4118498bc04883e0fc48a9f8ffffff745e0fb6d0c0fa02f6d24533c9f6c2017405418bc1eb084883e0f8488b401841d0f841f6c00174174c8949184885c0742fffd090488b5c24304883c4205fc3488b19488b79104c8949184885c07405488bcbffd0488bd7488bcbe8b6ebf30290488b5c24304883c4205fc3",
        ),
    ] {
        let bytes = hex(encoded).unwrap();
        assert!(callable_consumer(&bytes, entry, role), "role {role}");
        assert!(!callable_consumer(&bytes, entry, 4 - role));
        // The first load of the callable's tag must be from the helper ABI field.
        let mut wrong = bytes.clone();
        let tag = wrong
            .windows(4)
            .position(|w| matches!(w, [0x48, 0x8b, 0x4a, 24] | [0x4c, 0x8b, 0x41, 24]))
            .unwrap();
        wrong[tag + 3] = 16;
        assert!(!callable_consumer(&wrong, entry, role));
        assert!(!callable_consumer(&bytes[..tag], entry, role));
    }
}

fn extra_parameter(
    entry: u64,
    count: i64,
    code: &mut impl FnMut(u64) -> Option<Vec<u8>>,
) -> Vec<u8> {
    let bytes = code(entry).unwrap();
    let initial = State {
        registers: HashMap::from([(Register::RSP, Value::Pointer(Storage::Stack, 0))]),
        stack: BTreeMap::new(),
        lua_callback: false,
        zero: None,
        complete_receiver: false,
    };
    let analysis = flow(entry, initial, &mut |at, _| code(at), &mut 32768).unwrap();
    let mut changed = bytes.clone();
    let mut decoder = Decoder::with_ip(64, &bytes, entry, DecoderOptions::NONE);
    while decoder.can_decode() {
        let i = decoder.decode();
        if i.mnemonic() != Mnemonic::Mov || i.op1_kind() != OpKind::Memory {
            continue;
        }
        let Some(state) = analysis.states.get(&i.ip()) else {
            continue;
        };
        if state.address(&i) != Some((Storage::Stack, count * 8)) {
            continue;
        }
        // Same instructions/branches, but now the body consumes an appended
        // native parameter. Existing callback positions at dispatch still pass.
        let offsets = decoder.get_constant_offsets(&i);
        assert_eq!(offsets.displacement_size(), 4);
        let offset = (i.ip() - entry) as usize + offsets.displacement_offset();
        changed[offset..offset + 4]
            .copy_from_slice(&((i.memory_displacement64() as i32 + 8).to_le_bytes()));
        break;
    }
    assert_ne!(changed, bytes);
    changed
}

// Leave the valid consumer in the graph, but stop passing our callback to it.
fn disconnect_invocation(bytes: &mut [u8], entry: u64, consumer: u64) {
    let mut previous = None;
    let instructions: Vec<_> = Decoder::with_ip(64, bytes, entry, DecoderOptions::NONE)
        .into_iter()
        .collect();
    for i in instructions {
        if i.flow_control() == FlowControl::Call && i.near_branch_target() == consumer {
            let before: Instruction = previous.unwrap();
            let start = (before.ip() - entry) as usize;
            bytes[start..(before.next_ip() - entry) as usize].fill(0x90);
            bytes[start..start + 3].copy_from_slice(&[0x48, 0x31, 0xc9]); // xor rcx,rcx
        }
        previous = Some(i);
    }
}

type Change<'a> = &'a dyn Fn(u64, &mut Vec<u8>);

/// Functions of a Studio by where they are in it. Captured code is only fixture
/// data; production discovers every address.
struct Captured(BTreeMap<u64, Vec<u8>>);

impl Code for Captured {
    fn range(&self, at: u64) -> Option<Range> {
        let (start, bytes) = self.0.range(..=at).next_back()?;
        let end = start + bytes.len() as u64;
        (at < end).then_some(Range {
            start: *start,
            end,
            function: *start,
        })
    }
    fn bytes(&self, start: u64, end: u64) -> Option<&[u8]> {
        let (at, bytes) = self.0.range(..=start).next_back()?;
        bytes.get((start - at) as usize..end.checked_sub(*at)? as usize)
    }
    fn constant(&self, _: u64, _: usize) -> Option<u64> {
        None
    }
}

/// Qualifies a captured member at a place in memory, with `change` applied to
/// each of the functions.
fn qualified(
    fixture: &serde_json::Value,
    member: Member,
    (entry, method): (&serde_json::Value, &serde_json::Value),
    slide: u64,
    change: Change<'_>,
) -> Result<u32> {
    let code = fixture["code"].as_object().unwrap().iter();
    let code = Captured(
        code.map(|(at, bytes)| {
            let at = at.parse().unwrap();
            let mut bytes = hex(bytes.as_str().unwrap()).unwrap();
            change(at, &mut bytes);
            (at, bytes)
        })
        .collect(),
    );
    qualify(
        member,
        0xa8,
        entry.as_u64().unwrap() + slide,
        &[method.as_u64().unwrap() + slide],
        &mut |at| code.0.get(&at.checked_sub(slide)?).cloned(),
        &mut |at| {
            fixture["operations"][at.checked_sub(slide)?.to_string()]
                .as_u64()
                .map(|rva| rva + slide)
        },
        &mut |at| requests::answer(&code, at.checked_sub(slide)?),
    )
}

fn replaced(bytes: &mut [u8], from: &[u8], to: &[u8]) {
    let at = bytes
        .windows(from.len())
        .position(|window| window == from)
        .expect("the captured instruction");
    bytes[at..at + to.len()].copy_from_slice(to);
}

/// The layout of the strings the helper is compiled with.
fn helper_layout() -> Result<u32> {
    let helper = crate::system::tools::hidden_command(concat!(
        env!("OUT_DIR"),
        "/renium-functions-test.exe"
    ))
    .arg("--contract")
    .output()?;
    Ok(String::from_utf8(helper.stdout)?.trim().parse()?)
}

#[test]
fn captured_http_yield_contract() -> Result<()> {
    const RUNS: u64 = 0x775f30;
    const EMPTIES: u64 = 0x762ff0;
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../native/tests/windows-http-yield.json"
    ))?;
    let mut code = |at: u64| hex(fixture["code"][at.to_string()].as_str()?).ok();
    let mover = 0x8164b0;
    let mut bytes = code(mover).unwrap();
    assert!(callable_move(&bytes, mover, &mut code));
    // A changed move slot must refuse even when copy/invoke/destroy still match.
    for at in 0..bytes.len().saturating_sub(3) {
        if bytes[at..at + 4] == [0x4c, 0x8b, 0x40, 16] {
            bytes[at + 3] = 8;
        }
    }
    assert!(!callable_move(&bytes, mover, &mut code));
    let layout = helper_layout()?;
    for (index, place) in fixture["members"].as_array().unwrap().iter().enumerate() {
        let entry = place.as_u64().unwrap();
        let (mode, method, arguments) = if index < 2 { (1, 0, 6) } else { (2, 1, 8) };
        assert!(incoming_ownership(entry, arguments - 1, &mut code).is_err());
        let longer = extra_parameter(entry, arguments as i64, &mut code);
        let places = (place, &fixture["methods"][method]);
        let member = || Member::of(mode, None);
        for slide in [0, 0x140000000] {
            let found = qualified(&fixture, member(), places, slide, &|_, _| ());
            assert_eq!(
                found.with_context(|| format!("0x{entry:x}+0x{slide:x}"))?,
                layout
            );
        }
        let proved = |change: Change<'_>| qualified(&fixture, member(), places, 0, change);
        let refused = |change: Change<'_>, reason| {
            let error = format!("{:#}", proved(change).unwrap_err());
            assert!(error.contains(reason), "{error}");
        };
        refused(
            &|at, bytes| {
                if at == entry {
                    bytes.clone_from(&longer);
                }
            },
            "yield-native-arity: access beyond",
        );
        refused(
            &|at, bytes| disconnect_invocation(bytes, at, RUNS),
            "yield-callback-consumers",
        );
        // What runs the callback empties something else than what it handed
        // over, or leaves its size as it was.
        for (function, from, to) in [
            (
                RUNS,
                &[0x90, 0x48, 0x8b, 0xcb][..],
                &[0x90, 0x48, 0x8b, 0xcf][..],
            ),
            (EMPTIES, &[0x48, 0xc7, 0x43, 0x10, 0, 0, 0, 0], &[0x90; 8]),
        ] {
            refused(
                &|at, bytes| {
                    if at == function {
                        replaced(bytes, from, to);
                    }
                },
                "yield-callback-consumers",
            );
        }
        // A string that keeps more in itself is not the helper's.
        let roomier = proved(&|at, bytes| {
            if at == EMPTIES {
                replaced(bytes, &[0x43, 0x18, 0x0f], &[0x43, 0x18, 0x1f]);
            }
        });
        assert_ne!(roomier?, layout);
    }
    Ok(())
}

#[test]
fn failed_qualification_clears_reserved() {
    let mut input = crate::studio::native::serializer::functions::input(
        "HttpRbxApiService",
        "GetAsyncFullUrl",
        &[serde_json::json!("https://apis.roblox.com/x")],
    )
    .unwrap();
    input.bytes[52..56].copy_from_slice(&2u32.to_le_bytes());
    let error = input
        .qualify_yield(|| {
            qualify(
                Member::of(1, None),
                8,
                0,
                &[0],
                &mut |_| Some(vec![0xc3]),
                &mut |_| None,
                &mut |_| None,
            )
        })
        .unwrap_err()
        .to_string();
    assert!(error.contains("yield-callback-construction"));
    assert_eq!(&input.bytes[52..56], &[0; 4]);
}

#[test]
fn native_arity_keeps_local_addresses_apart_from_parameters() {
    let arity = |bytes: &str| {
        let bytes = hex(bytes).unwrap();
        let initial = State {
            registers: HashMap::from([(Register::RSP, Value::Pointer(Storage::Stack, 0))]),
            stack: BTreeMap::new(),
            lua_callback: false,
            zero: None,
            complete_receiver: false,
        };
        let analysis = flow(
            0x2000,
            initial,
            &mut |at, _| (at == 0x2000).then(|| bytes.clone()),
            &mut 32768,
        )
        .unwrap();
        verify_arity(0x2000, &analysis, 4)
    };
    for bytes in [
        "4883ec28c6440c08004883c428c3", // sub rsp,28h; mov byte [rsp+rcx+8],0: an indexed local.
        "4883ec28488d4c2420e800000000488b40084883c428c3", // What a callee returns of a local it was handed.
        "488d5424f0488b0411c3", // lea rdx,[rsp-10h]; mov rax,[rcx+rdx]: a local as the index.
        "488d542420c3",         // lea rdx,[rsp+20h]: the address of the fourth parameter's home.
        "4883ec28488d7c242031c0b908000000f3aac607004883c428c3", // A local buffer filled by rep stosb, then written past its end.
    ] {
        arity(bytes).unwrap();
    }
    for (bytes, refusal) in [
        ("488b442430c3", "access beyond"), // mov rax,[rsp+30h]: a fifth parameter.
        ("488d542430c3", "address beyond"), // lea rdx,[rsp+30h]: its address, for a callee.
        ("488d7c242048ab488b07c3", "address beyond"), // lea rdi,[rsp+20h]; stosq; mov rax,[rdi]: stepped past the last one.
        ("488d4424204889442408488344240810c3", "address beyond"), // The same address made inside a stack slot.
        (
            "488d442420488d7c2408ab48c1e820ab488b4c2408488b4140c3",
            "lost memory origin",
        ), // An address stored in two halves by stosd.
        (
            "488d442420488d7c24084885c97405488d7c241048ab488b4c2410488b4140c3",
            "unproved memory provenance",
        ), // stosq to one of two slots.
        (
            "488d442420488d7c2410fd48ab48abfc488b4c2408488b4140c3",
            "unproved memory provenance",
        ), // std: stores run downward.
        (
            "4883ec10488d4424304889442404595a480facd120488b4140c3",
            "lost memory origin",
        ), // pop of half a stored address.
        ("488d7c24e0488d742408f3a4c3", "access beyond"), // lea rdi,[rsp-20h]; lea rsi,[rsp+8]; rep movsb: a copy out of the parameters.
        ("4885c97406488d0424eb029090488b00c3", "lost memory origin"), // rax set on one path only, then read through.
        ("4889e04883c030c3", "address beyond"), // mov rax,rsp; add rax,30h: the same, computed.
        ("488b44cc28c3", "lost memory origin"), // mov rax,[rsp+rcx*8+28h]: indexed from the parameters.
        (
            "4883ec28488d4c2430e800000000488b004883c428c3",
            "lost memory origin",
        ), // A callee handed a home slot.
        ("488d5424f0488b04d1c3", "lost memory origin"), // mov rax,[rcx+rdx*8]: a scaled local.
    ] {
        let error = format!("{:#}", arity(bytes).unwrap_err());
        assert!(
            error.contains("yield-native-arity") && error.contains(refusal),
            "{bytes}: {error}"
        );
    }
}

#[test]
fn captured_post_yield_contract() -> Result<()> {
    // The member takes the converted DataModel as it is, moves both
    // continuations into a bound closure, and answers an empty body with a
    // string it initialized itself. Captured code is only fixture data.
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../native/tests/windows-post-yield.json"
    ))?;
    let member = || Member::of(5, Some(0x1f0));
    let proved = |member, slide| {
        let places = (&fixture["entry"], &fixture["method"]);
        qualified(&fixture, member, places, slide, &|_, _| ())
    };
    let layout = helper_layout()?;
    assert_eq!(proved(member(), 0)?, layout);
    assert_eq!(proved(member(), 0x140000000)?, layout);

    assert!(proved(Member::of(5, Some(0x1f8)), 0).is_err());
    assert!(proved(Member::of(5, None), 0).is_err());
    assert!(proved(Member::of(1, None), 0).is_err());
    let adjusted = Member {
        unadjusted: false,
        ..member()
    };
    assert!(
        proved(adjusted, 0).is_err(),
        "a function the dispatch calls another way than the helper will"
    );
    Ok(())
}
