//! Renium Studio shows Studio's own engine in a window of its own, and also
//! runs it without one. Here is where it lies and how its window opens a place.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use std::{env, fs, thread};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::headless::{self, Session};
use crate::automation::StudioReopenTarget;
use crate::automation::presence::WaitNote;
use crate::project::workflows;
use crate::system::files::place_file_path;

const PROGRAM: &str = if cfg!(windows) {
    "renium-shell.exe"
} else {
    "renium-studio"
};
/// Where a running window writes how to reach it, in the user's `AppData\Local`.
pub(super) const WINDOWS: &str = "ReniumStudio/open";
// Its first start fetches Roblox Studio.
const START_LIMIT: Duration = Duration::from_secs(1200);

/// Which Studio has a place open, or is to open it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    /// The one that opens places on this computer.
    #[default]
    Usual,
    Roblox,
    /// Renium Studio with its window.
    Renium,
    /// Renium Studio without one.
    Headless,
}

impl Kind {
    /// The one the user asks for.
    pub(crate) fn asked() -> Option<Self> {
        crate::app::context::headless().map(|headless| match headless {
            true => Self::Headless,
            false => Self::Usual,
        })
    }

    /// The one a request or an answer names as its `studio`.
    pub(crate) fn named(value: &Value) -> Option<Self> {
        Self::deserialize(&value["studio"]).ok()
    }

    /// The one that a launch, or a Studio that was open, answered with.
    pub(crate) fn that_opened(result: &Value) -> Self {
        let pid = || result["pid"].as_u64()?.try_into().ok();
        Self::named(result)
            .or_else(|| pid().map(Self::of))
            .unwrap_or_default()
    }

    /// The one a process is of.
    pub(crate) fn of(pid: u32) -> Self {
        match headless::of(pid) {
            Some(session) if session.is_windowless() => Self::Headless,
            Some(_) => Self::Renium,
            None => Self::Roblox,
        }
    }
}

/// The program that opens a place, and which Studio it starts.
pub(crate) fn opener(kind: Kind) -> Result<(PathBuf, Kind)> {
    let roblox = || anyhow::Ok((workflows::studio_executable()?, Kind::Roblox));
    let renium = || anyhow::Ok((program()?, Kind::Renium));
    let headless = || anyhow::Ok((headless::program()?, Kind::Headless));
    match kind {
        Kind::Roblox => roblox(),
        Kind::Renium => renium(),
        Kind::Headless => headless(),
        Kind::Usual => match crate::project::config::user_studio_program()?.as_deref() {
            Some("roblox") => roblox(),
            Some(_) => renium(),
            None if opens_place_files() => renium().or_else(|_| roblox()),
            None => {
                roblox().or_else(|missing| renium().or_else(|_| headless()).map_err(|_| missing))
            }
        },
    }
}

/// The program of Renium Studio's window.
fn program() -> Result<PathBuf> {
    ensure!(
        !cfg!(target_os = "macos"),
        "Renium works with Renium Studio on Windows and Linux, not on a Mac yet"
    );
    let named = crate::project::config::user_studio_program()?;
    if let Some(named) = named.filter(|named| named != "renium" && named != "roblox") {
        ensure!(
            Path::new(&named).is_file(),
            "studioProgram names {named}, which does not exist. It takes `roblox`, `renium` or the path of Renium Studio's program"
        );
        return Ok(named.into());
    }
    installed(PROGRAM).context(
        "Renium Studio is not installed here. Where it lies elsewhere, name it with `rbx cfg set studioProgram PATH`",
    )
}

/// A program of Renium Studio in the folder it installs itself into.
pub(super) fn installed(program: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let folder = PathBuf::from(env::var_os("LOCALAPPDATA")?).join("Programs/Renium Studio");
    #[cfg(not(windows))]
    let folder = data()?.join("app");
    Some(folder.join(program)).filter(|program| program.is_file())
}

/// Where Renium Studio puts the Roblox Studio that it fetches for a computer
/// without one.
#[cfg(not(target_os = "macos"))]
pub(crate) fn fetched_versions() -> Option<PathBuf> {
    #[cfg(windows)]
    let folder = PathBuf::from(env::var_os("LOCALAPPDATA")?).join("ReniumStudio");
    #[cfg(not(windows))]
    let folder = data()?;
    Some(folder.join("studio/Versions"))
}

/// Where Renium Studio keeps its things on Linux.
#[cfg(not(windows))]
pub(crate) fn data() -> Option<PathBuf> {
    let home = || Some(PathBuf::from(env::var_os("HOME")?).join(".local/share"));
    let data = env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    Some(data.or_else(home)?.join("renium-studio"))
}

/// Whether a double click on a place file opens it in Renium Studio.
#[cfg(windows)]
fn opens_place_files() -> bool {
    use windows_sys::Win32::UI::Shell::{ASSOCF_NONE, ASSOCSTR_EXECUTABLE, AssocQueryStringW};

    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
    let mut program = [0; 1024];
    let mut length = program.len() as u32;
    // SAFETY: the texts end with a zero and `length` is the room in `program`.
    let found = unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_EXECUTABLE,
            wide(".rbxl").as_ptr(),
            wide("open").as_ptr(),
            program.as_mut_ptr(),
            &mut length,
        )
    };
    let program = String::from_utf16_lossy(&program[..(length as usize).min(program.len())]);
    found == 0 && (program.trim_end_matches('\0').to_ascii_lowercase()).ends_with(PROGRAM)
}

#[cfg(target_os = "linux")]
fn opens_place_files() -> bool {
    let asked = std::process::Command::new("xdg-mime")
        .args(["query", "default", "application/x-roblox-rbxl"])
        .output();
    asked.is_ok_and(|told| told.stdout.starts_with(b"renium-studio.desktop"))
}

#[cfg(target_os = "macos")]
fn opens_place_files() -> bool {
    false
}

/// The windows of Renium Studio that are open, whoever opened them.
pub(super) fn windows() -> Vec<Session> {
    #[cfg(windows)]
    let users = env::var_os("LOCALAPPDATA").map(PathBuf::from).into_iter();
    #[cfg(not(windows))]
    let users = (data().and_then(|data| fs::read_dir(data.join("prefix/drive_c/users")).ok()))
        .into_iter()
        .flat_map(|users| {
            users
                .flatten()
                .map(|user| user.path().join("AppData/Local"))
        });
    users
        .filter_map(|local| fs::read_dir(local.join(WINDOWS)).ok())
        .flat_map(|files| files.flatten().map(|file| file.path()))
        .filter(|file| file.extension() == Some(OsStr::new("json")))
        .map(Session)
        .collect()
}

/// The windows with the time each wrote its file. One that was ended leaves
/// its file, and a later one gets the same number in Wine.
fn dated_windows() -> Vec<(Session, Option<SystemTime>)> {
    let written = |file: &Path| fs::metadata(file).and_then(|file| file.modified()).ok();
    (windows().into_iter())
        .map(|window| (window.clone(), written(&window.0)))
        .collect()
}

/// The engine of the window that shows the place, where one came after
/// `before`: the one that was started, or a newer build it handed over to.
fn opened_since(
    before: &[(Session, Option<SystemTime>)],
    target: &StudioReopenTarget,
) -> Result<Option<u32>> {
    let mut windows = dated_windows();
    windows.retain(|window| !before.contains(window));
    if let Some(why) = windows.iter().find_map(|(window, _)| window.failure()) {
        bail!("Renium Studio did not start: {why}");
    }
    let shows = |place| headless::same_place(&place, target);
    let opened = (windows.iter()).find(|(window, _)| window.place().is_some_and(shows));
    Ok(opened.and_then(|(window, _)| window.engine()))
}

/// How its program is told of a place.
fn named_to_it(target: &StudioReopenTarget) -> Result<(&'static str, String)> {
    Ok(match (&target.file, target.game_id, target.place_id) {
        (Some(file), ..) => ("--place", headless::engine_path(&place_file_path(file))),
        (None, Some(universe), Some(place)) => ("--cloud", format!("{universe}:{place}")),
        _ => bail!("Renium Studio needs a place file, or the numbers of a published place"),
    })
}

/// Opens a place in a window that stays behind the others, and tells the pid
/// of its engine.
pub(crate) fn open(program: &Path, target: &StudioReopenTarget) -> Result<u32> {
    let (key, place) = named_to_it(target)?;
    // Studio loads no plugin that comes after it started.
    #[cfg(target_os = "linux")]
    {
        workflows::vinegar::prepare_renium_prefix()?;
        super::input::open_behind("renium-shell.exe")?;
    }
    started(program, &["--background", key, &place], target)
}

/// Starts the program and waits until its window shows the place.
fn started(program: &Path, arguments: &[&str], target: &StudioReopenTarget) -> Result<u32> {
    let before = dated_windows();
    let arguments = arguments.iter().map(OsStr::new).collect::<Vec<_>>();
    let mut ended = start(program, &arguments)?;
    let started = Instant::now();
    let mut note = WaitNote::new();
    loop {
        let over = ended();
        if let Some(engine) = opened_since(&before, target)? {
            return Ok(engine);
        }
        ensure!(
            !over,
            "Renium Studio ended before the place was open. Start `{}` to see why",
            program.display()
        );
        ensure!(
            started.elapsed() < START_LIMIT,
            "Renium Studio did not open the place within {} s",
            START_LIMIT.as_secs()
        );
        note.tell(|| {
            "Waiting for Renium Studio to start. Its first start can fetch Roblox Studio, which takes a few minutes".to_owned()
        });
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(windows)]
fn start(program: &Path, arguments: &[&OsStr]) -> Result<impl FnMut() -> bool + use<>> {
    let pid = workflows::windows_launch::spawn(program, arguments)?;
    Ok(move || !crate::daemon::is_process_alive(pid))
}

#[cfg(not(windows))]
fn start(program: &Path, arguments: &[&OsStr]) -> Result<impl FnMut() -> bool + use<>> {
    headless::start(program, arguments, None)
}

#[cfg(target_os = "linux")]
#[test]
fn a_place_opens_in_the_studio_the_user_chose() {
    use std::os::unix::fs::PermissionsExt as _;
    const NAME: &str = "studio::renium::a_place_opens_in_the_studio_the_user_chose";
    if !crate::tests::support::runs_for_a_new_user(NAME) {
        return;
    }
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    let put = |file: &str, text: &str| {
        let file = home.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, text).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    };
    // Nothing may be started from some temporary folders.
    let bin = crate::tests::support::program_dir("desktop");
    std::os::unix::fs::symlink(&bin, home.join("bin")).unwrap();
    // SAFETY: only this test runs in this process.
    unsafe { env::set_var("PATH", home.join("bin")) };
    let opener = |kind| {
        let (program, kind) = opener(kind).map_err(|error| error.to_string())?;
        let program = program.strip_prefix(&home).unwrap().to_str().unwrap();
        Ok::<_, String>((program.to_owned(), kind))
    };
    let usual = || opener(Kind::Usual);
    let opens = |program: &str, kind| Ok((program.to_owned(), kind));
    let setting = |value: &str| {
        let config = format!(r#"{{"studioProgram":"{value}"}}"#);
        put("renium/config.json", &config);
    };
    let missing = |told: Result<_, String>, why: &str| {
        let told = told.unwrap_err();
        assert!(told.contains(why), "{told}");
    };
    let app = "renium-studio/app/renium-studio";

    missing(opener(Kind::Renium), "`rbx cfg set studioProgram PATH`");
    // A container has nowhere to install it to.
    let vinegar = |told: Result<_, String>| {
        let told = told.unwrap_err();
        let why = ["Vinegar", "This is a container"];
        assert!(why.iter().any(|why| told.contains(why)), "{told}");
    };
    vinegar(opener(Kind::Roblox));
    vinegar(usual());
    put("renium-studio/app/rodium", "");
    let engine = opens("renium-studio/app/rodium", Kind::Headless);
    assert_eq!(usual(), engine);
    put(app, "");
    assert_eq!(usual(), opens(app, Kind::Renium));
    put("bin/vinegar", "");
    let roblox = opens("bin/vinegar", Kind::Roblox);
    assert_eq!(usual(), roblox);
    put("bin/xdg-mime", "#!/bin/sh\necho renium-studio.desktop\n");
    assert_eq!(usual(), opens(app, Kind::Renium));
    setting("roblox");
    assert_eq!(usual(), roblox);
    assert_eq!(opener(Kind::Renium), opens(app, Kind::Renium));
    setting("renium");
    assert_eq!(usual(), opens(app, Kind::Renium));
    let other = home.join("other/studio");
    setting(other.to_str().unwrap());
    missing(usual(), "which does not exist");
    put("other/studio", "");
    assert_eq!(usual(), opens("other/studio", Kind::Renium));
    assert_eq!(opener(Kind::Headless), engine);
}

/// Where a new user's windows of Renium Studio put their files.
#[cfg(test)]
fn windows_folder() -> PathBuf {
    let local = match cfg!(windows) {
        true => PathBuf::from(env::var_os("LOCALAPPDATA").unwrap()),
        false => {
            let home = PathBuf::from(env::var_os("XDG_DATA_HOME").unwrap());
            home.join("renium-studio/prefix/drive_c/users/me/AppData/Local")
        }
    };
    let folder = local.join(WINDOWS);
    fs::create_dir_all(&folder).unwrap();
    folder
}

/// The file of a window that shows this place in this engine, and answers.
#[cfg(test)]
fn window_that_shows(place: u32, engine: u32) -> Value {
    use std::io::{BufRead as _, BufReader, Write as _};
    let window = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = window.local_addr().unwrap().port();
    let edit = serde_json::json!({ "name": "edit", "pid": engine, "unix_pid": engine });
    let place = serde_json::json!({ "placeId": place, "universeId": 10 });
    let status = serde_json::json!({ "result": { "place": place, "processes": [edit] } });
    thread::spawn(move || {
        for mut asks in window.incoming().flatten() {
            let asked = BufReader::new(&asks).lines().nth(1);
            assert!(asked.unwrap().unwrap().contains("status"));
            writeln!(asks, "{status}").unwrap();
        }
    });
    serde_json::json!({ "port": port, "token": "secret", "pid": 1 })
}

#[cfg(target_os = "linux")]
#[test]
fn what_a_double_click_opens_is_asked_of_the_desktop() {
    use std::os::unix::fs::PermissionsExt as _;
    const NAME: &str = "studio::renium::what_a_double_click_opens_is_asked_of_the_desktop";
    if !crate::tests::support::runs_for_a_new_user(NAME) {
        return;
    }
    let bin = crate::tests::support::program_dir("desktop");
    // SAFETY: nothing else runs in this process.
    unsafe { env::set_var("PATH", &bin) };
    assert!(!opens_place_files(), "no desktop to ask");
    let asks = bin.join("xdg-mime");
    for (answer, opens) in [("renium-studio", true), ("org.vinegarhq.Vinegar", false)] {
        let script = format!(
            "#!/bin/sh\n[ \"$*\" = 'query default application/x-roblox-rbxl' ] && echo {answer}.desktop\n"
        );
        fs::write(&asks, script).unwrap();
        fs::set_permissions(&asks, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(opens_place_files(), opens, "{answer}");
    }
}

#[cfg(unix)]
#[test]
fn the_program_is_told_the_place_and_waited_for_until_its_window_shows_it() {
    use std::os::unix::fs::PermissionsExt as _;
    const NAME: &str =
        "studio::renium::the_program_is_told_the_place_and_waited_for_until_its_window_shows_it";
    if !crate::tests::support::runs_for_a_new_user(NAME) {
        return;
    }
    let target = |file: Option<&str>, place_id| StudioReopenTarget {
        file: file.map(PathBuf::from),
        game_id: Some(10),
        place_id,
    };
    let (key, file) = named_to_it(&target(Some("/places/Shop.rbxl"), None)).unwrap();
    assert_eq!(key, "--place");
    assert!(file.ends_with("Shop.rbxl"), "{file}");
    let cloud = target(None, Some(5));
    assert_eq!(named_to_it(&cloud).unwrap(), ("--cloud", "10:5".to_owned()));
    assert!(named_to_it(&target(None, None)).is_err());

    let (folder, bin) = (
        windows_folder(),
        crate::tests::support::program_dir("shell"),
    );
    let program = bin.join("renium-studio");
    let does = |what: &str| {
        fs::write(&program, format!("#!/bin/sh\n{what}\n")).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    };
    let opened = || started(&program, &["--cloud", "10:5"], &cloud);
    does("exit 3");
    let error = opened().unwrap_err().to_string();
    assert!(error.contains("ended before the place was open"), "{error}");
    let window = bin.join("window.json");
    fs::write(&window, window_that_shows(5, 44).to_string()).unwrap();
    let (window, folder) = (window.display(), folder.display());
    does(&format!(
        "[ \"$*\" = \"--cloud 10:5\" ] && mv '{window}' '{folder}/1.json' && exec sleep 2"
    ));
    assert_eq!(opened().unwrap(), 44);
}

#[test]
fn only_a_window_that_came_since_counts_as_the_one_that_opened_the_place() {
    const NAME: &str =
        "studio::renium::only_a_window_that_came_since_counts_as_the_one_that_opened_the_place";
    if !crate::tests::support::runs_for_a_new_user(NAME) {
        return;
    }
    let (folder, shows) = (windows_folder(), window_that_shows);
    let write = |name: &str, said: Value| fs::write(folder.join(name), said.to_string()).unwrap();
    let target = StudioReopenTarget {
        file: None,
        game_id: Some(10),
        place_id: Some(5),
    };
    write("1.json", shows(5, 41));
    let before = dated_windows();
    assert_eq!(before.len(), 1);
    let opened = || opened_since(&before, &target).map_err(|error| error.to_string());
    assert_eq!(opened(), Ok(None), "it was open before");
    write("2.json", shows(6, 42));
    write("3.txt", shows(5, 43));
    assert_eq!(opened(), Ok(None), "it shows another place");
    write("4.json", shows(5, 44));
    assert_eq!(opened(), Ok(Some(44)));
    write("5.json", serde_json::json!({ "error": "no room" }));
    let why = "Renium Studio did not start: no room";
    assert_eq!(opened(), Err(why.to_owned()));
}
