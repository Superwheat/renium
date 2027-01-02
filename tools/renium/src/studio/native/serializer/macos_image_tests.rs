use super::super::super::arm64_flow::assembly::*;
use super::sample::{BASE, DATA, Sample, open, put, segment};
use super::*;

/// What a linker may write in another way one day: first functions as offsets
/// or under a name of Studio's own, constants in a segment the loader closes,
/// space no file holds, library calls through stubs and pointers in a chain.
fn executable() -> Vec<u8> {
    let mut text = segment(
        "__TEXT",
        false,
        &[
            ("__text", 0x1000, 0x300, 0x8000_0400),
            ("__stubs", 0x1400, 36, 0x8000_0408),
            ("__init_offsets", 0x1500, 8, 0x16),
        ],
    );
    put(&mut text, 72 + 80 + 68, &[1, 12]);
    let closed = segment("__DATA_CONST", true, &[("__const", 0x2000, 0x100, 0)]);
    let mut guarded = segment("__AUTH_CONST", true, &[("__const", 0x2100, 0x100, 0)]);
    put(&mut guarded, 68, &[0x10]);
    let mut data = segment(
        "__DATA",
        true,
        &[
            ("__data", 0x3000, 0x100, 0),
            ("__late_init", 0x3200, 16, 0),
            ("__bss", 0x3400, 0x800, 1),
        ],
    );
    put(&mut data, 72 + 2 * 80 + 48, &[0]);
    let mut commands = vec![text, closed, guarded, data];
    let mut indirect = [0; 20];
    indirect[..2].copy_from_slice(&[0xb, 80]);
    indirect[14..16].copy_from_slice(&[0x4600, 4]);
    for words in [
        &[0x1b, 24, 1, 2, 3, 4][..],
        &[0x26, 16, 0x4000, 0x20],
        &[2, 24, 0x4100, 3, 0x4200, 0x200],
        &indirect,
        &[0x8000_0034, 16, 0x4800, 0x100],
    ] {
        let mut command = vec![0; words.len() * 4];
        put(&mut command, 0, words);
        commands.push(command);
    }
    let mut bytes = vec![0; 0x5000];
    let count = commands.len() as u32;
    put(&mut bytes, 0, &[0xfeed_facf, ARM64, 0, 2, count]);
    let commands = commands.concat();
    bytes[32..32 + commands.len()].copy_from_slice(&commands);
    put(&mut bytes, 0x1500, &[0x1000, 0x1100]);
    put(&mut bytes, 0x2000, &[0x1234, 1]);
    put(&mut bytes, 0x2100, &[0x5678, 1]);
    // Two functions, the end, and what fills the page after it.
    bytes[0x4000..0x4008].copy_from_slice(&[0x80, 0x20, 0x80, 0x02, 0, 0x80, 0x02, 0]);
    put(&mut bytes, 0x4100, &[0, 0, 0x1100, 1]);
    put(&mut bytes, 0x4110, &[0x10]);
    put(&mut bytes, 0x4120, &[0x40]);
    bytes[0x4200..0x4206].copy_from_slice(b"_other");
    bytes[0x4210..][..NEW.len()].copy_from_slice(NEW);
    bytes[0x4240..][..STREAM_WRITE.len()].copy_from_slice(STREAM_WRITE);
    put(&mut bytes, 0x4600, &[9, 0, 1, 2]);
    put(&mut bytes, 0x4804, &[0x20]);
    put(&mut bytes, 0x4820, &[4, 0, 0, 0, 0x18]);
    put(&mut bytes, 0x483c, &[0x1000 | 2 << 16]);
    put(&mut bytes, 0x484c, &[1 | 0x200 << 16]);
    for (at, word) in [(0x3200, BASE + 0x1180 | 2 << 51), (0x3208, BASE + 0x1200)] {
        bytes[at..at + 8].copy_from_slice(&word.to_le_bytes());
    }
    bytes
}

#[test]
fn an_executable_is_read_by_what_it_says_of_its_sections() {
    let bytes = executable();
    let image = open(&bytes).unwrap();
    let [first, second] = [0x1000, 0x1100].map(|at| BASE + at);
    assert_eq!(image.functions, [first, second]);
    let sizes = [first, second].map(|at| image.function(at).unwrap().len());
    assert_eq!(sizes, [0x100, 0x200]);
    assert_eq!(image.containing(second + 0x40), Some(second));
    let started = [0x1000, 0x1100, 0x1180, 0x1200].map(|at| BASE + at);
    assert_eq!(image.initializers, started.into());

    let [other, new, write] = [0x1400, 0x140c, 0x1418].map(|at| BASE + at);
    assert!(image.allocates(new) && !image.allocates(other) && !image.allocates(0));
    assert_eq!(image.stream_writers, [write].into());
    assert_eq!(image.function(new).unwrap().len(), 12);
    assert!(image.function(new + 4).is_none() && image.function(first + 4).is_none());

    let [closed, guarded, data, empty] = [0x2000, 0x2100, 0x3000, 0x3400].map(|at| BASE + at);
    let writable = [closed, guarded, data, empty].map(|at| image.writable(at));
    assert_eq!(writable, [false, false, true, true]);
    let words = [closed, guarded, data, empty].map(|at| image.word(at, 8));
    assert_eq!(
        words,
        [Some(0x1_0000_1234), Some(0x1_0000_5678), None, None]
    );
    assert_eq!(image.word(closed, 2), Some(0x1234));
    assert!(image.is_code(first) && !image.is_code(closed));
    assert!(image.holds(empty) && !image.holds(BASE + 0x3300));
    assert_eq!(image.pointer(empty + 0x7f8), Some(0));
    assert_eq!(image.pointer(empty + 0x7fc), None);
    // Only the list of sections in the file itself has this address.
    assert_eq!(image.pointers_to(&[first].into()), []);

    for (form, at, word, told) in [
        ("another system", 4, 7, "Only an Apple Silicon"),
        ("cut off", 32 + 72 + 40, 0x5000, "a truncated section"),
        ("broken", 32 + 4, 0, "an invalid load command"),
    ] {
        let mut bytes = bytes.clone();
        put(&mut bytes, at, &[word]);
        let error = open(&bytes).err().unwrap().to_string();
        assert!(error.contains(told), "{form}: {error}");
    }
}

#[test]
fn a_text_is_found_whole_before_it_is_the_end_of_another() {
    let mut sample = Sample::new();
    let name = sample.text("Name");
    sample.text("OtherName");
    let long = sample.text("LongOnly");
    let word = u64::from_le_bytes(*b"Name\0\0\0\0");
    sample.data(DATA, word);
    sample.function(|_| vec![word as u32, 0]);
    let image = sample.image();
    assert_eq!(image.strings("Name"), [name].into());
    assert_eq!(image.strings("Only"), [long + 4].into());
    assert_eq!(image.strings("Long"), [].into());
}

#[test]
fn code_refers_to_what_it_forms_or_reads_by_the_page_it_keeps() {
    let mut sample = Sample::new();
    let page = sample.constants(&[0; 32]);
    let first = |at: u64, of: u64| address(8, at, of)[0];
    let nothing = 0xd503_201f;
    let reads = sample.function(|at| {
        vec![
            first(at, page),
            add(9, 8, 0x10),
            load(10, 8, 0x20),
            load_byte(10, 8, 0x31),
            0xb980_610a, // ldrsw x10, [x8, #0x60]
            0xbd40_4500, // ldr s0, [x8, #0x44]
            0xfd40_2900, // ldr d0, [x8, #0x50]
            0x3dc0_2100, // ldr q0, [x8, #0x80]
            load(10, 9, 0x70),
            nothing,
            first(at + 40, DATA),
            load(10, 8, 0x28),
            RET,
        ]
    });
    let moves = sample.function(|at| vec![first(at, page), add(8, 8, 0x10), load(10, 8, 0x28)]);
    sample.function(|at| {
        let mut code = vec![nothing; 63];
        code.push(first(at + 252, page));
        code
    });
    sample.function(|_| vec![load(10, 8, 0x28), RET]);
    let places = [0x10, 0x20, 0x28, 0x31, 0x44, 0x50, 0x60, 0x70, 0x80];
    let targets = places.map(|at| page + at).into();
    let mut found = sample.image().references(&targets);
    found.sort_unstable();
    let read = [0x10, 0x20, 0x31, 0x44, 0x50, 0x60, 0x80].map(|at| (reads, page + at));
    assert_eq!(found, [&read[..], &[(moves, page + 0x10)]].concat());
}

#[test]
fn calls_and_last_jumps_lead_from_one_function_to_another() {
    let mut sample = Sample::new();
    let [first, between, last] = [(); 3].map(|()| sample.function(|_| vec![RET]));
    let caller = sample.function(|at| {
        vec![
            call(at, first),
            call(at + 4, between),
            call(at + 8, first + 4),
            jump(at + 12, last),
        ]
    });
    let again = sample.function(|at| vec![call(at, at), call(at + 4, first), RET]);
    let image = sample.image();
    let found = image.callers(&[first, last, again].into());
    assert_eq!(
        found,
        [
            (caller, caller, first),
            (caller, caller + 12, last),
            (again, again + 4, first),
        ]
    );
    assert_eq!(image.callees(caller), [first, between, last].into());
    assert_eq!(image.callees(again), [first].into());
}

#[test]
fn types_are_told_by_their_name_and_tables_by_what_is_around_them() {
    let mut sample = Sample::new();
    let method = sample.function(|_| vec![RET]);
    let first = sample.class("N3RBX5FirstE", &[]);
    sample.class("N3abc5OtherE", &[]);
    let (part, base) = (sample.text("5numbN3RBX4LastE"), sample.text("N3RBX4BaseE"));
    let base = sample.constants(&[0, base, 0]);
    // The base at 8, and one that every part of an object shares.
    let bases = [base, 8 << 8 | 2, first, 24 << 8 | 3];
    let last = sample.constants(&[0, part + 5, 2 << 32]);
    sample.constants(&bases);
    let whole = sample.table(last, 0, &[method, method]);
    let inner = sample.table(last, 8, &[method]);
    sample.table(last, 0x2_0000, &[method]);
    sample.constants(&[8, last, method, 0]);
    sample.constants(&[0, last, 5, 0]);
    sample.function(|_| vec![last as u32, 1]);
    let image = sample.image();
    let named = |name: &str| format!("RBX::{name}");
    assert_eq!(
        image.types("RBX", |name| name != "RBX::Base"),
        [(first, named("First")), (last, named("Last"))].into()
    );
    assert_eq!(image.bases(last), [(8, named("Base"))]);
    assert_eq!(
        image.tables(&[last].into()),
        [(whole, 0, last), (inner, 8, last)]
    );
    assert_eq!(image.methods(whole), [method, method]);
    assert_eq!(image.kind(inner), Some(named("Last")));
}

#[test]
fn a_member_is_the_one_its_registration_names() {
    let mut sample = Sample::new();
    let constructors = ["3One", "3Two"].map(|class| {
        let kind = format!("N3RBX10Reflection4DescINS_{class}EFvvEEE");
        let class = sample.class(&kind, &[]);
        let table = sample.table(class, 0, &[BASE + 0x1000]);
        sample.function(|at| {
            let code = address(8, at, table);
            [&code[..], &[store(8, 0, 0), store(2, 0, 8), RET]].concat()
        })
    });
    let [name, twice] = ["Name", "Twice"].map(|name| sample.text(name));
    let member = |at: u64, place: u64, name: u64, constructor: u64| {
        let mut code = address(0, at, DATA + place).to_vec();
        code.extend(address(1, at + 8, name));
        code.extend([set(2, place as u32), call(at + 20, constructor)]);
        code
    };
    let members = [
        (0x100, name, constructors[0]),
        (0x180, name, constructors[1]),
        (0x200, twice, constructors[0]),
        (0x280, twice, constructors[0]),
    ];
    sample.initializer(|at| {
        let mut code = Vec::new();
        for (place, name, constructor) in members {
            code.extend(member(at + code.len() as u64 * 4, place, name, constructor));
        }
        code.push(RET);
        code
    });
    // Code that runs later makes one of its own.
    sample.function(|at| [member(at, 0x300, name, constructors[0]), vec![RET]].concat());
    let image = sample.image();
    let wanted = [
        ("RBX::One", "Name"),
        ("RBX::Two", "Name"),
        ("RBX::One", "Twice"),
        ("RBX::Two", "Twice"),
        ("RBX::One", "Gone"),
    ];
    let found = image.members(&wanted).into_iter().map(|found| {
        let found = found.map_err(|error| error.to_string())?;
        assert_eq!(found.word(&image, found.descriptor + 8), {
            Some(found.descriptor - DATA)
        });
        Ok(found.descriptor - DATA)
    });
    let twice = format!(
        "RBX::One.Twice has 2 candidates {:#x} {:#x}",
        DATA + 0x200,
        DATA + 0x280
    );
    assert_eq!(
        found.collect::<Vec<Result<u64, String>>>(),
        [
            Ok(0x100),
            Ok(0x180),
            Err(twice),
            Err("RBX::Two.Twice has 0 candidates".to_owned()),
            Err("This Studio has no member named Gone".to_owned()),
        ]
    );
}

#[test]
fn a_part_of_a_word_of_a_member_is_its_own() {
    let mut sample = Sample::new();
    let constant = sample.constants(&[0x1111, 0x2222]);
    let image = sample.image();
    let member = Member {
        descriptor: constant,
        words: [(constant, 0x8877_6655_4433_2211)].into(),
    };
    let view = View {
        image: &image,
        member: &member,
    };
    for (at, size, word) in [
        (0, 8, Some(0x8877_6655_4433_2211)),
        (4, 4, Some(0x8877_6655)),
        (7, 1, Some(0x88)),
        (8, 8, Some(0x2222)),
        (0x5000, 8, None),
    ] {
        assert_eq!(view.word(constant + at, size), word, "{size} bytes at {at}");
    }
}

#[test]
fn a_library_offers_what_it_defines_for_others() {
    let mut bytes = vec![0; 0x200];
    put(&mut bytes, 0, &[0xfeed_facf, ARM64, 0, 6, 2]);
    put(&mut bytes, 32, &[0x1b, 24]);
    put(&mut bytes, 56, &[2, 24, 0x80, 4, 0x100, 0x100]);
    for (index, (name, kind)) in [
        ("_offered", 0x0f),
        ("_wanted", 0x01),
        ("_kept", 0x0e),
        ("plain", 0x0f),
    ]
    .into_iter()
    .enumerate()
    {
        let at = index as u32 * 0x10;
        put(&mut bytes, 0x80 + index * 16, &[at, kind]);
        bytes[0x100 + index * 0x10..][..name.len()].copy_from_slice(name.as_bytes());
    }
    let path = std::env::temp_dir().join(format!("renium-library-{}", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();
    let offered = exports(&path);
    std::fs::write(&path, &bytes[..0x38]).unwrap();
    let cut = exports(&path);
    std::fs::remove_file(path).unwrap();
    assert_eq!(offered.unwrap(), ["offered"]);
    assert_eq!(cut.unwrap_err().to_string(), "Library is truncated");
}

#[test]
fn the_arguments_of_a_template_are_split_where_they_end() {
    let name = "RBX::Bound<RBX::Part, void (int, int), std::pair<A, B>>";
    let parts = ["RBX::Part", "void (int, int)", "std::pair<A, B>"];
    assert_eq!(template(name), Some(("RBX::Bound", parts.to_vec())));
    assert_eq!(template("RBX::Part"), None);
}
