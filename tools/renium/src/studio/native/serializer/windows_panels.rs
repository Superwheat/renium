//! Tells Renium's part in Studio which calls of this Studio it changes: where
//! it loads its own panels, so that a test Renium starts leaves out those that
//! only a person looks at, where it waits for a mesh or for the settings of the
//! account, so that no test stands still at its end or its start, where it
//! writes the copy of the place for an ordinary Play, which can try scripts, and
//! where it tells a game that its player has a keyboard or a mouse.
use super::*;
use crate::project::workflows::windows_launch;
use iced_x86::{Decoder, DecoderOptions};
use x64::panels::Call;

#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub(super) struct Layout {
    calls: Arc<[Call]>,
    /// What else Renium's part has to know, in the same form.
    notes: Arc<[Call]>,
    image_stamp: [u32; 3],
}

static PANELS: PerBuild<Layout> = PerBuild::new();
static MESH_WAIT: PerBuild<Layout> = PerBuild::new();
static SETTINGS_WAIT: PerBuild<Layout> = PerBuild::new();
static TEST_COPY: PerBuild<Layout> = PerBuild::new();
static PLAYER_INPUT: PerBuild<Layout> = PerBuild::new();

pub(super) fn layout(path: &Path) -> Result<Layout> {
    PANELS.get(path, |image| {
        Ok(Layout {
            calls: x64::panels::calls(image)?.into(),
            notes: [].into(),
            image_stamp: image.image_stamp,
        })
    })
}

pub(super) fn mesh_wait(path: &Path) -> Result<Layout> {
    MESH_WAIT.get(path, |image| {
        let (fetch, (at, function)) = x64::mesh_wait::mesh_wait(image)?;
        // From where to where the function goes that does a test's tasks.
        let tasks = Call {
            what: "tasks".into(),
            at,
            function,
        };
        Ok(Layout {
            calls: [fetch].into(),
            notes: [tasks].into(),
            image_stamp: image.image_stamp,
        })
    })
}

pub(super) fn settings_wait(path: &Path) -> Result<Layout> {
    SETTINGS_WAIT.get(path, |image| {
        Ok(Layout {
            calls: [x64::settings_wait::settings_wait(image)?].into(),
            notes: [].into(),
            image_stamp: image.image_stamp,
        })
    })
}

pub(super) fn test_copy(path: &Path) -> Result<Layout> {
    TEST_COPY.get(path, |image| {
        Ok(Layout {
            calls: [x64::test_copy::test_copy(image)?].into(),
            notes: [].into(),
            image_stamp: image.image_stamp,
        })
    })
}

pub(super) fn player_input(path: &Path) -> Result<Layout> {
    PLAYER_INPUT.get(path, |image| {
        let (calls, notes) = x64::player_input::player_input(image)?;
        Ok(Layout {
            calls: calls.into(),
            notes: notes.into(),
            image_stamp: image.image_stamp,
        })
    })
}

fn lines<'a>(known: impl IntoIterator<Item = &'a Layout>) -> String {
    let calls = (known.into_iter()).flat_map(|known| known.calls.iter().chain(known.notes.iter()));
    calls
        .map(|call| format!("{} {:x} {:x}\n", call.what, call.at, call.function))
        .collect()
}

fn places(of: &Layout) -> Result<PathBuf> {
    let [stamp, size, checksum] = of.image_stamp;
    let name = format!("panels-{stamp:08x}{size:08x}{checksum:08x}.txt");
    Ok(crate::app::update::user_data_dir()?.join(name))
}

/// Of the places, a Studio without a window needs those of its player's input.
/// It has no window to have it look with, and is the same program to the file.
fn find_player_input(pid: u32, loaded: &[ModuleEntry], studio: &ModuleEntry) -> Result<()> {
    let input = player_input(&studio.path)?;
    let (path, own) = (places(&input)?, lines([&input]));
    let kept = fs::read_to_string(&path).unwrap_or_default();
    if !kept.contains(&own) {
        crate::system::files::atomic_write_file(&path, (kept + &own).as_bytes())?;
    }
    let memory = ProcessMemory::open(pid)?;
    if !lead_elsewhere(&memory, studio, &input)? {
        memory.verified.set(true);
        let helper = ensure_helper_loaded(&memory, loaded)?;
        let keep = helper.export("ReniumKeepPlayerInput")?;
        memory.allocate(1)?.run(keep, REMOTE_TIMEOUT)?;
    }
    memory.authorize(NativeOperation::PlayerInput, "")
}

/// Leaves the places where a Studio looks for them as it starts, and has this
/// one look now in case it started before.
pub(crate) fn find_panels(pid: u32) -> Result<()> {
    let modules = modules(pid)?;
    let module = studio_module(&modules)?;
    let studio = &module.path;
    if module
        .name
        .eq_ignore_ascii_case(crate::studio::headless::ENGINE)
    {
        return find_player_input(pid, &modules, module);
    }
    let found = [
        layout(studio),
        mesh_wait(studio),
        settings_wait(studio),
        test_copy(studio),
        player_input(studio),
    ];
    let known = found.iter().flatten().collect::<Vec<_>>();
    if let Some(first) = known.first() {
        let path = places(first)?;
        let text = lines(known);
        if fs::read(&path).ok().as_deref() != Some(text.as_bytes()) {
            crate::system::files::atomic_write_file(&path, text.as_bytes())?;
        }
        windows_launch::find_panels(pid)?;
    }
    found.into_iter().collect::<Result<Vec<_>>>().map(drop)
}

/// Whether the calls lead to Renium. Each is where it was found.
fn lead_elsewhere(memory: &ProcessMemory, studio: &ModuleEntry, layout: &Layout) -> Result<bool> {
    verify_loaded_image(memory, studio, layout.image_stamp)?;
    let mut changed = true;
    for call in layout.calls.iter() {
        let live = memory.read_vec(studio.base + call.at, 6)?;
        let live = Decoder::with_ip(64, &live, call.at as u64, DecoderOptions::NONE).decode();
        let own = live.near_branch_target() == call.function as u64;
        let (known, now) = if call.what == "settings" {
            let leads = live.is_jmp_short_or_near() && own;
            (leads || live.is_jcc_short_or_near(), leads)
        } else {
            (
                live.is_call_near() || live.is_jmp_near(),
                own == (call.what == "track"),
            )
        };
        anyhow::ensure!(known, "Studio's code at 0x{:X} is another", call.at);
        changed &= now;
    }
    Ok(changed)
}

pub(super) fn probe(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    operation: NativeOperation,
) -> Result<serde_json::Value> {
    let path = &studio.path;
    let layout = match operation {
        NativeOperation::TestPanels => layout(path),
        NativeOperation::MeshWait => mesh_wait(path),
        NativeOperation::SettingsWait => settings_wait(path),
        NativeOperation::TestCopy => test_copy(path),
        _ => player_input(path),
    }?;
    let changed = lead_elsewhere(memory, studio, &layout)?;
    anyhow::ensure!(
        memory.file.is_some() || changed,
        "This Studio started before Renium knew its calls; open it anew"
    );
    let calls = layout.calls.iter().map(|call| {
        serde_json::json!({"name": call.what, "callRva": call.at, "functionRva": call.function})
    });
    Ok(serde_json::json!({"calls": calls.collect::<Vec<_>>()}))
}
