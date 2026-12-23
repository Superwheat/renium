use super::fps::{decode_function, decode_range, find_unique_rdata_exact, remote_export_address};
use super::*;
use iced_x86::{FlowControl, Instruction, Mnemonic, OpKind, Register};
use std::sync::Arc;

const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-saves.dll"));
const PARAM_SIZE: usize = 504;
const PARAM_PREFIX: usize = 24;
const PARAM_TOKEN: usize = 56;
const PARAM_PATCHES: usize = 96;
const PARAM_STATUS: usize = 288;
const PARAM_ERROR: usize = 292;
const PARAM_CLOSED: usize = 480;
const MAX_PATCHES: usize = 8;
const JUMP_SIZE: usize = 14;
const HELPER_TIMEOUT: u32 = 30_000;
const NO_BODY: u32 = 44;
const UPLOAD: u32 = 46;
const POST: u32 = 47;
const HTTP_GET: u32 = 80;
const URL: u32 = 10002;
const POST_FIELDS: u32 = 10015;
const CUSTOM_REQUEST: u32 = 10036;
const OPTIONS: [(&[u8], u32); 8] = [
    (b"CURLOPT_URL\0", URL),
    (b"CURLOPT_PROXY\0", 10004),
    (b"CURLOPT_POSTFIELDS\0", POST_FIELDS),
    (b"CURLOPT_HTTPHEADER\0", 10023),
    (b"CURLOPT_COOKIEFILE\0", 10031),
    (b"CURLOPT_CUSTOMREQUEST\0", CUSTOM_REQUEST),
    (b"CURLOPT_SOCKOPTFUNCTION\0", 20148),
    (b"CURLOPT_OPENSOCKETFUNCTION\0", 20163),
];
const METHOD_OPTIONS: [u32; 6] = [NO_BODY, UPLOAD, POST, HTTP_GET, POST_FIELDS, CUSTOM_REQUEST];
const PUBLISH_CHECKS: [&[u8]; 2] = [
    b"You must publish this place to the web to access DataStore.\0",
    b"You must publish this place to use MemoryStoreService.\0",
];

#[derive(Debug)]
struct CodePatch {
    rva: usize,
    before: Vec<u8>,
    after: Vec<u8>,
}

#[derive(Debug)]
struct SavesLayout {
    setopt: usize,
    prefix: Vec<u8>,
    publish_checks: Vec<CodePatch>,
    image_stamp: [u32; 3],
}

type LayoutKey = (PathBuf, u64, Option<SystemTime>);

fn cached_layout(path: &Path) -> Result<Arc<SavesLayout>> {
    static LAYOUTS: OnceLock<Mutex<HashMap<LayoutKey, Arc<SavesLayout>>>> = OnceLock::new();
    let metadata = fs::metadata(path)?;
    let key = (path.to_owned(), metadata.len(), metadata.modified().ok());
    let mut layouts = LAYOUTS.get_or_init(Default::default).lock_recover();
    if let Some(layout) = layouts.get(&key) {
        return Ok(Arc::clone(layout));
    }
    let mapped = ImageView::open(path)?;
    let layout = Arc::new(discover(&PeImage::parse(mapped.bytes())?)?);
    layouts.insert(key, Arc::clone(&layout));
    Ok(layout)
}

fn discover(image: &PeImage<'_>) -> Result<SavesLayout> {
    let setopt = find_setopt(image)?;
    Ok(SavesLayout {
        setopt,
        prefix: movable_prefix(image, setopt)?,
        publish_checks: find_publish_checks(image)?,
        image_stamp: image.image_stamp,
    })
}

fn find_setopt(image: &PeImage<'_>) -> Result<usize> {
    let names = OPTIONS
        .iter()
        .filter_map(|(name, option)| {
            Some((find_unique_rdata_exact(image, name).ok()? as u64, *option))
        })
        .collect::<HashMap<_, _>>();
    let url = find_unique_rdata_exact(image, OPTIONS[0].0)?;
    let mut found = HashSet::new();
    for offset in find_rip_lea_references(image.bytes, image, url) {
        let (start, end) = image.function_bounds(offset)?;
        found.insert(setopt_in(&decode_range(image, start, end)?, &names)?);
    }
    anyhow::ensure!(
        found.len() == 1,
        "Expected 1 Studio request function, found {}",
        found.len()
    );
    let setopt = found.into_iter().next().unwrap_or_default();
    image.require_executable_rva(setopt)?;
    Ok(setopt)
}

fn setopt_in(code: &[Instruction], names: &HashMap<u64, u32>) -> Result<usize> {
    let mut option = None;
    let mut calls = Vec::new();
    let mut named = Vec::new();
    for instruction in code {
        match instruction.flow_control() {
            FlowControl::Call => {
                calls.push((instruction.near_branch_target(), option.take()));
                continue;
            }
            FlowControl::IndirectCall => option = None,
            _ => {}
        }
        if instruction.mnemonic() == Mnemonic::Mov
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::EDX
            && instruction.op1_kind() == OpKind::Immediate32
        {
            option = Some(instruction.immediate32());
        } else if instruction.mnemonic() == Mnemonic::Lea
            && instruction.is_ip_rel_memory_operand()
            && let Some(&name) = names.get(&instruction.ip_rel_memory_address())
            && let Some(&(target, Some(sent))) = calls.last()
            && sent == name
        {
            named.push((calls.len() - 1, target, name));
        }
    }
    let (url, target, _) = *named
        .iter()
        .find(|(_, _, name)| *name == URL)
        .context("Studio's request URL is not set where its option is named")?;
    anyhow::ensure!(
        named.len() >= 4 && named.iter().all(|(_, other, _)| *other == target),
        "Studio's request options do not share one function"
    );
    anyhow::ensure!(
        !calls[url + 1..]
            .iter()
            .any(|(other, option)| *other == target
                && option.is_some_and(|option| METHOD_OPTIONS.contains(&option))),
        "Studio sets a request's method after its URL"
    );
    Ok(usize::try_from(target)?)
}

fn movable_prefix(image: &PeImage<'_>, rva: usize) -> Result<Vec<u8>> {
    let mut size = 0;
    for instruction in decode_function(image, rva)? {
        if size >= JUMP_SIZE {
            break;
        }
        anyhow::ensure!(
            instruction.flow_control() == FlowControl::Next
                && !instruction.is_ip_rel_memory_operand(),
            "Studio's request function does not begin with movable instructions"
        );
        size += instruction.len();
    }
    anyhow::ensure!(
        (JUMP_SIZE..=PARAM_TOKEN - PARAM_PREFIX).contains(&size),
        "Studio's request function is too short to redirect"
    );
    Ok(slice(image.bytes, image.rva_to_offset(rva)?, size)?.to_vec())
}

fn find_publish_checks(image: &PeImage<'_>) -> Result<Vec<CodePatch>> {
    let mut patches = Vec::new();
    for message in PUBLISH_CHECKS {
        let text = find_unique_rdata_exact(image, message)?;
        let references = find_rip_lea_references(image.bytes, image, text);
        anyhow::ensure!(
            !references.is_empty(),
            "Studio does not use its message {:?}",
            String::from_utf8_lossy(message)
        );
        for offset in references {
            let (start, end) = image.function_bounds(offset)?;
            let shown = image.offset_to_rva(offset)? as u64;
            for (rva, size, skip) in checks_before(&decode_range(image, start, end)?, shown)? {
                let before = slice(image.bytes, image.rva_to_offset(rva)?, size)?.to_vec();
                patches.push(CodePatch {
                    rva,
                    after: passed_check(&before, skip)?,
                    before,
                });
            }
        }
    }
    anyhow::ensure!(
        patches.len() <= MAX_PATCHES,
        "Studio has {} publish checks, more than expected",
        patches.len()
    );
    Ok(patches)
}

fn checks_before(code: &[Instruction], shown: u64) -> Result<Vec<(usize, usize, bool)>> {
    let jumps = code
        .iter()
        .enumerate()
        .filter(|(_, jump)| jump.flow_control() == FlowControl::ConditionalBranch)
        .collect::<Vec<_>>();
    let mut checks = jumps
        .iter()
        .filter(|(_, jump)| jump.near_branch_target() == shown)
        .map(|(index, jump)| (*index, *jump, false))
        .collect::<Vec<_>>();
    if checks.is_empty() {
        checks.extend(
            jumps
                .iter()
                .rfind(|(_, jump)| jump.ip() < shown && shown < jump.near_branch_target())
                .map(|(index, jump)| (*index, *jump, true)),
        );
    }
    anyhow::ensure!(
        !checks.is_empty(),
        "Studio's publish message has no check before it"
    );
    checks
        .into_iter()
        .map(|(index, jump, skip)| {
            anyhow::ensure!(
                index
                    .checked_sub(1)
                    .and_then(|previous| code.get(previous))
                    .is_some_and(|test| test.mnemonic() == Mnemonic::Cmp
                        && test.op0_kind() == OpKind::Memory
                        && test.memory_size().size() == 8
                        && test.op1_kind() == OpKind::Immediate8to64
                        && test.immediate(1) == 0),
                "Studio's publish check does not test a place id"
            );
            Ok((usize::try_from(jump.ip())?, jump.len(), skip))
        })
        .collect()
}

fn passed_check(jump: &[u8], skip: bool) -> Result<Vec<u8>> {
    Ok(match (jump, skip) {
        ([0x70..=0x7f, _], false) => vec![0x90, 0x90],
        ([0x70..=0x7f, distance], true) => vec![0xeb, *distance],
        ([0x0f, 0x80..=0x8f, _, _, _, _], false) => vec![0x66, 0x0f, 0x1f, 0x44, 0, 0],
        ([0x0f, 0x80..=0x8f, distance @ ..], true) if distance.len() == 4 => {
            [&[0x90, 0xe9][..], distance].concat()
        }
        _ => bail!("Studio's publish check has an unknown jump"),
    })
}

fn is_saves_helper(module: &ModuleEntry) -> bool {
    module
        .name
        .to_ascii_lowercase()
        .starts_with("renium-saves-")
}

fn helper_path() -> Result<PathBuf> {
    let directory = crate::app::update::user_data_dir()?.join("native");
    fs::create_dir_all(&directory)?;
    let path = directory.join(format!("renium-saves-{:016x}.dll", fnv1a(HELPER)));
    if fs::read(&path).ok().as_deref() != Some(HELPER) {
        atomic_write_file(&path, HELPER)?;
    }
    Ok(path)
}

pub(super) fn probe(
    memory: &ProcessMemory,
    loaded: &[ModuleEntry],
    studio: &ModuleEntry,
) -> Result<serde_json::Value> {
    let layout = cached_layout(&studio.path)?;
    verify_loaded_image(memory, studio, layout.image_stamp)?;
    let live = memory.read_vec(studio.base + layout.setopt, layout.prefix.len())?;
    if live != layout.prefix {
        let target = read_u64(&live, 6)? as usize;
        anyhow::ensure!(
            live.starts_with(&[0xff, 0x25, 0, 0, 0, 0])
                && loaded.iter().any(|module| is_saves_helper(module)
                    && (module.base..module.base + module.size).contains(&target)),
            "Studio's request function was changed by something else"
        );
    }
    Ok(serde_json::json!({
        "requestOptionRva": layout.setopt,
        "publishCheckRvas": layout.publish_checks.iter().map(|check| check.rva).collect::<Vec<_>>(),
    }))
}

fn active_helper(pid: u32) -> Result<Option<(ModuleEntry, u16)>> {
    let memory = ProcessMemory::open_read_only(pid)?;
    for helper in modules(pid)?.into_iter().filter(is_saves_helper) {
        let port = memory.read_u32(remote_export_address(&memory, &helper, "ReniumSavesPort")?)?;
        if port != 0 {
            return Ok(Some((helper, u16::try_from(port)?)));
        }
    }
    Ok(None)
}

pub(crate) fn separate_saves_port(pid: u32) -> Result<Option<u16>> {
    Ok(active_helper(pid)?.map(|(_, port)| port))
}

/// `closed` is the experience Studio may not save to in a test.
pub(crate) fn separate_saves(pid: u32, port: u16, token: &str, closed: Option<i64>) -> Result<()> {
    let path = helper_path()?;
    if active_helper(pid)?.is_some_and(|(helper, _)| !module_path_matches(&helper, &path)) {
        restore_saves(pid)?;
    }
    let loaded = modules(pid)?;
    let studio = loaded.first().context("Studio has no loaded image")?;
    let layout = cached_layout(&studio.path)?;
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::SeparateSaves, "")?;
    let base = ensure_library_loaded(pid, &memory, &loaded, HELPER_TIMEOUT, &path)?;
    let start = base
        + helper_export_rvas_for(HELPER)?
            .get("ReniumSavesStart")
            .context("The saves helper has no entry point")?;
    let mut parameters = vec![0; PARAM_SIZE];
    put_u32(&mut parameters, 0, PARAM_SIZE as u32);
    put_u32(&mut parameters, 4, u32::from(port));
    put_u64(&mut parameters, 8, studio.base + layout.setopt);
    put_u32(&mut parameters, 16, layout.prefix.len() as u32);
    put_u32(&mut parameters, 20, layout.publish_checks.len() as u32);
    parameters[PARAM_PREFIX..][..layout.prefix.len()].copy_from_slice(&layout.prefix);
    anyhow::ensure!(
        token.len() < PARAM_PATCHES - PARAM_TOKEN,
        "The saves token is too long"
    );
    parameters[PARAM_TOKEN..][..token.len()].copy_from_slice(token.as_bytes());
    let closed = closed.map_or_else(String::new, |experience| experience.to_string());
    parameters[PARAM_CLOSED..][..closed.len()].copy_from_slice(closed.as_bytes());
    for (index, check) in layout.publish_checks.iter().enumerate() {
        let patch = PARAM_PATCHES + index * 24;
        put_u64(&mut parameters, patch, studio.base + check.rva);
        put_u32(&mut parameters, patch + 8, check.before.len() as u32);
        parameters[patch + 12..][..check.before.len()].copy_from_slice(&check.before);
        parameters[patch + 18..][..check.after.len()].copy_from_slice(&check.after);
    }
    retry_code_change(|| {
        let mut remote = memory.allocate(PARAM_SIZE)?;
        memory.write(remote.address, &parameters)?;
        let input = remote.address;
        remote.run(start, HELPER_TIMEOUT)?;
        let answer = memory.read_vec(input, PARAM_SIZE)?;
        anyhow::ensure!(
            read_u32(&answer, PARAM_STATUS)? == 1,
            "{}",
            String::from_utf8_lossy(&answer[PARAM_ERROR..PARAM_CLOSED]).trim_end_matches('\0')
        );
        Ok(())
    })
}

pub(crate) fn restore_saves(pid: u32) -> Result<()> {
    let Some((helper, _)) = active_helper(pid)? else {
        return Ok(());
    };
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::SeparateSaves, "")?;
    let stop = remote_export_address(&memory, &helper, "ReniumSavesStop")?;
    retry_code_change(|| {
        anyhow::ensure!(
            memory.allocate(4)?.run(stop, HELPER_TIMEOUT)? == 1,
            "Studio's own request code could not be put back"
        );
        Ok(())
    })
}

fn retry_code_change(mut change: impl FnMut() -> Result<()>) -> Result<()> {
    let started = Instant::now();
    loop {
        match change() {
            Err(_) if started.elapsed() < Duration::from_secs(2) => {
                std::thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced_x86::{Decoder, DecoderOptions};

    const SETOPT: u64 = 0x9000;
    const NAMES: u64 = 0x5000;

    fn decode(code: &[u8]) -> Vec<Instruction> {
        Decoder::with_ip(64, code, 0x1000, DecoderOptions::NONE)
            .iter()
            .collect()
    }

    fn relative(code: &mut Vec<u8>, opcode: &[u8], target: u64) {
        code.extend_from_slice(opcode);
        let next = 0x1000 + code.len() as i64 + 4;
        code.extend_from_slice(&((target as i64 - next) as i32).to_le_bytes());
    }

    fn requests(options: &[(u32, u64, u64)]) -> Vec<Instruction> {
        let mut code = Vec::new();
        for &(option, name, target) in options {
            code.push(0xba);
            code.extend_from_slice(&option.to_le_bytes());
            relative(&mut code, &[0xe8], target);
            relative(&mut code, &[0x48, 0x8d, 0x15], name);
        }
        decode(&code)
    }

    #[test]
    fn native_saves_helper_regression_passes() {
        assert!(
            crate::system::tools::hidden_command(
                Path::new(env!("OUT_DIR")).join("renium-saves-test.exe")
            )
            .status()
            .expect("run Windows saves helper regression")
            .success()
        );
    }

    #[test]
    fn request_function_is_the_one_every_named_option_goes_to() {
        let names = OPTIONS
            .iter()
            .enumerate()
            .map(|(index, (_, option))| (NAMES + index as u64 * 32, *option))
            .collect::<HashMap<_, _>>();
        let row = |index: usize, target| (OPTIONS[index].1, NAMES + index as u64 * 32, target);
        let valid = [
            row(1, SETOPT),
            row(5, SETOPT),
            row(3, SETOPT),
            row(0, SETOPT),
        ];
        assert_eq!(
            setopt_in(&requests(&valid), &names).unwrap(),
            SETOPT as usize
        );
        let mut split = valid;
        split[1].2 = SETOPT + 64;
        assert!(setopt_in(&requests(&split), &names).is_err());
        let late = [
            row(1, SETOPT),
            row(3, SETOPT),
            row(0, SETOPT),
            row(5, SETOPT),
        ];
        assert!(setopt_in(&requests(&late), &names).is_err());
        assert!(setopt_in(&requests(&valid[..3]), &names).is_err());
    }

    #[test]
    fn publish_checks_are_passed_in_both_shapes() {
        const PLACE_ID: [u8; 8] = [0x48, 0x83, 0xbe, 0xb8, 0x03, 0, 0, 0];
        let mut to_message = PLACE_ID.to_vec();
        to_message.extend_from_slice(&[0x74, 0x01, 0xc3, 0x90]);
        assert_eq!(
            checks_before(&decode(&to_message), 0x100b).unwrap(),
            [(0x1008, 2, false)]
        );
        let mut past_message = PLACE_ID.to_vec();
        past_message.extend_from_slice(&[0x75, 0x02, 0x90, 0x90, 0xc3]);
        assert_eq!(
            checks_before(&decode(&past_message), 0x100b).unwrap(),
            [(0x1008, 2, true)]
        );
        past_message[1] = 0x85;
        assert!(checks_before(&decode(&past_message), 0x100b).is_err());
        assert_eq!(passed_check(&[0x74, 5], false).unwrap(), [0x90, 0x90]);
        assert_eq!(passed_check(&[0x75, 5], true).unwrap(), [0xeb, 5]);
        assert_eq!(
            passed_check(&[0x0f, 0x85, 1, 2, 3, 4], true).unwrap(),
            [0x90, 0xe9, 1, 2, 3, 4]
        );
        assert_eq!(
            decode(&passed_check(&[0x0f, 0x8e, 1, 2, 3, 4], false).unwrap()).len(),
            1
        );
        assert!(passed_check(&[0xe9, 1, 2, 3, 4], false).is_err());
    }

    #[test]
    #[ignore = "set RENIUM_STUDIO_EXES to inspect installed Studio executables"]
    fn installed_studio_resolves_saves_layout() -> Result<()> {
        for path in std::env::var("RENIUM_STUDIO_EXES")?.split(';') {
            println!("{path}: {:#x?}", cached_layout(Path::new(path))?);
        }
        Ok(())
    }
}
