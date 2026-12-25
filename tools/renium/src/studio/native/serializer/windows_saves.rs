use super::fps::remote_export_address;
use super::*;
use iced_x86::{FlowControl, Instruction, Mnemonic, OpKind, Register};

const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/renium-saves.dll"));
const PARAM_SIZE: usize = 504;
const PARAM_PREFIX: usize = 24;
const PARAM_TOKEN: usize = 56;
const PARAM_PATCHES: usize = 96;
const PARAM_STATUS: usize = 288;
const PARAM_ERROR: usize = 292;
const PARAM_CLOSED: usize = 480;
const MAX_PATCHES: usize = 8;
/// The size of a jump to an address less than 2 GiB away.
const JUMP_SIZE: usize = 5;
const HELPER_TIMEOUT: u32 = 30_000;
/// The beginning of a jump to an address that follows it.
const OTHER_JUMP: [u8; 6] = [0xff, 0x25, 0, 0, 0, 0];

#[derive(Clone, Debug)]
struct CodePatch {
    rva: usize,
    before: Vec<u8>,
    after: Vec<u8>,
}

#[derive(Clone, Debug)]
struct SavesLayout {
    setopt: usize,
    prefix: Vec<u8>,
    /// Where in `prefix` its last instruction begins, which becomes a jump.
    entry: usize,
    publish_checks: Vec<CodePatch>,
    image_stamp: [u32; 3],
}

static LAYOUTS: PerBuild<SavesLayout> = PerBuild::new();

fn layout(path: &Path) -> Result<SavesLayout> {
    LAYOUTS.get(path, discover)
}

fn discover(image: &PeImage<'_>) -> Result<SavesLayout> {
    let setopt = x64::saves::request_option(image)?;
    anyhow::ensure!(
        image
            .imports()?
            .iter()
            .any(|import| import.name == "CreateProcessW"),
        "Studio no longer imports CreateProcessW, so its Play processes cannot be followed"
    );
    let (entry, size) = entry(
        flow::instructions(image, setopt as u64)
            .context("Studio's request function is unreadable")?,
    )?;
    Ok(SavesLayout {
        setopt,
        prefix: slice(image.bytes, image.rva_to_offset(setopt)?, size)?.to_vec(),
        entry,
        publish_checks: passed_checks(image)?,
        image_stamp: image.image_stamp,
    })
}

/// The first instruction with room for a jump, as where it begins and ends. The
/// ones before it only put arguments on the stack, so a thread that has run them
/// can still go to the hook, and one instruction is replaced without a pause.
fn entry(instructions: impl IntoIterator<Item = Instruction>) -> Result<(usize, usize)> {
    let mut begins = 0;
    for instruction in instructions {
        anyhow::ensure!(
            instruction.flow_control() == FlowControl::Next
                && !instruction.is_ip_rel_memory_operand()
                && begins + instruction.len() <= PARAM_TOKEN - PARAM_PREFIX,
            "Studio's request function does not begin with movable instructions"
        );
        let ends = begins + instruction.len();
        if instruction.len() >= JUMP_SIZE {
            return Ok((begins, ends));
        }
        anyhow::ensure!(
            instruction.mnemonic() == Mnemonic::Mov
                && instruction.op0_kind() == OpKind::Memory
                && instruction.memory_base() == Register::RSP,
            "Studio's request function has no place for a jump"
        );
        begins = ends;
    }
    bail!("Studio's request function is too short to redirect")
}

fn passed_checks(image: &PeImage<'_>) -> Result<Vec<CodePatch>> {
    let checks = x64::saves::publish_checks(image)?;
    anyhow::ensure!(
        checks.len() <= MAX_PATCHES,
        "Studio has {} publish checks, more than expected",
        checks.len()
    );
    checks
        .into_iter()
        .map(|check| {
            let before = slice(image.bytes, image.rva_to_offset(check.jump)?, check.size)?;
            Ok(CodePatch {
                rva: check.jump,
                before: before.to_vec(),
                after: passed_check(before, !check.refuses_when_taken)?,
            })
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
    let layout = layout(&studio.path)?;
    verify_loaded_image(memory, studio, layout.image_stamp)?;
    let live = memory.read_vec(studio.base + layout.setopt, PARAM_TOKEN - PARAM_PREFIX)?;
    if !live.starts_with(&layout.prefix) && active_helper(memory.pid)?.is_none() {
        let target = read_u64(&live, 6)? as usize;
        anyhow::ensure!(
            live.starts_with(&OTHER_JUMP)
                && loaded
                    .iter()
                    .any(|module| (module.base..module.base + module.size).contains(&target)),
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
    for helper in modules(pid)?
        .iter()
        .filter(|module| is_saves_helper(module))
    {
        let port = memory.read_u32(remote_export_address(&memory, helper, "ReniumSavesPort")?)?;
        if port != 0 {
            return Ok(Some((helper.clone(), u16::try_from(port)?)));
        }
    }
    Ok(None)
}

pub(crate) fn separate_saves_port(pid: u32) -> Result<Option<u16>> {
    Ok(active_helper(pid)?.map(|(_, port)| port))
}

/// `test` is a test process that Studio `pid` just started, by the number that
/// Studio knows it by; without one it is that Studio itself. `closed` is the
/// experience it may not save to in a test.
pub(crate) fn separate_saves(
    pid: u32,
    test: Option<u32>,
    port: u16,
    token: &str,
    closed: Option<i64>,
) -> Result<()> {
    let pid = test.unwrap_or(pid);
    let path = helper_path()?;
    let mut active = active_helper(pid)?;
    if active
        .take_if(|(helper, _)| !module_path_matches(helper, &path))
        .is_some()
    {
        restore_saves(pid)?;
    }
    let loaded = modules(pid)?;
    let studio = loaded.first().context("Studio has no loaded image")?;
    let layout = layout(&studio.path)?;
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::SeparateSaves, "")?;
    if active.is_none() && studio.name.eq_ignore_ascii_case("renium-engine.exe") {
        // It puts a jump of its own there right after a process starts.
        let setopt = studio.base + layout.setopt;
        let started = Instant::now();
        while memory.read_vec(setopt, OTHER_JUMP.len())? != OTHER_JUMP {
            anyhow::ensure!(
                started.elapsed() < Duration::from_secs(5),
                "Renium Studio did not finish its start"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let base = ensure_library_loaded(&memory, &loaded, HELPER_TIMEOUT, &path)?;
    let start = base
        + helper_export_rvas_for(HELPER)?
            .get("ReniumSavesStart")
            .context("The saves helper has no entry point")?;
    let mut parameters = vec![0; PARAM_SIZE];
    put_u32(&mut parameters, 0, PARAM_SIZE as u32);
    put_u32(
        &mut parameters,
        4,
        u32::from(port) | (layout.entry as u32) << 16,
    );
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
    let mut remote = memory.allocate(PARAM_SIZE)?;
    memory.write(remote.address, &parameters)?;
    let input = remote.address;
    remote.run(start, HELPER_TIMEOUT)?;
    let answer = memory.read_vec(input, PARAM_SIZE)?;
    anyhow::ensure!(
        read_u32(&answer, PARAM_STATUS)? == 1,
        "{}",
        refusal(&answer[PARAM_ERROR..PARAM_CLOSED])
    );
    Ok(())
}

pub(crate) fn restore_saves(pid: u32) -> Result<()> {
    let Some((helper, _)) = active_helper(pid)? else {
        return Ok(());
    };
    let memory = ProcessMemory::open(pid)?;
    memory.authorize(NativeOperation::SeparateSaves, "")?;
    let stop = remote_export_address(&memory, &helper, "ReniumSavesStop")?;
    anyhow::ensure!(
        memory.allocate(4)?.run(stop, HELPER_TIMEOUT)? == 1,
        "Studio's own request code could not be put back"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced_x86::{Decoder, DecoderOptions};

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
    fn the_jump_takes_the_place_of_one_instruction() {
        let found = |code: &[u8]| entry(Decoder::new(64, code, DecoderOptions::NONE)).ok();
        let stores_of = |first: &[u8]| [first, &[0x4c, 0x89, 0x44, 0x24, 0x18, 0x53]].concat();
        assert_eq!(found(&stores_of(&[0x89, 0x54, 0x24, 0x10])), Some((4, 9)));
        assert_eq!(found(&stores_of(&[])), Some((0, 5)));
        for changes_the_arguments in [&[0x53][..], &[0x48, 0x8b, 0xca], &[0x74, 1]] {
            assert_eq!(found(&stores_of(changes_the_arguments)), None);
        }
    }

    #[test]
    fn passed_checks_keep_the_length_of_the_jump() {
        assert_eq!(passed_check(&[0x74, 5], false).unwrap(), [0x90, 0x90]);
        assert_eq!(passed_check(&[0x75, 5], true).unwrap(), [0xeb, 5]);
        assert_eq!(
            passed_check(&[0x0f, 0x85, 1, 2, 3, 4], true).unwrap(),
            [0x90, 0xe9, 1, 2, 3, 4]
        );
        let passed = passed_check(&[0x0f, 0x8e, 1, 2, 3, 4], false).unwrap();
        assert_eq!(
            Decoder::new(64, &passed, DecoderOptions::NONE)
                .iter()
                .count(),
            1
        );
        assert!(passed_check(&[0xe9, 1, 2, 3, 4], false).is_err());
    }
}
