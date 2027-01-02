use super::platform;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::system::LockRecover as _;

/// One test at a time shows windows.
static SHOWS: Mutex<()> = Mutex::new(());

/// Windows as Studio shows them, of a program that only has them.
struct Windows(Child, #[allow(dead_code)] MutexGuard<'static, ()>);

impl Windows {
    /// `made` makes them: `shows(TITLE, TEXT, BUTTON)` is a window whose button
    /// closes it, and `hidden` one that is not on the screen yet. None where
    /// macOS lets this program read no others.
    fn start(made: &str) -> Option<Self> {
        if !super::accessibility_granted() {
            eprintln!("not run: macOS lets this program read no windows");
            return None;
        }
        let alone = SHOWS.lock_recover();
        let script = format!(
            r#"ObjC.import("Cocoa");
const app = $.NSApplication.sharedApplication;
app.setActivationPolicy(1);
let count = 0;
const hidden = (title, text, button) => {{
  const place = $.NSMakeRect(120 + 40 * count, 300 + 40 * count++, 420, 200);
  const made = $.NSWindow.alloc.initWithContentRectStyleMaskBackingDefer(place, 11, 2, false);
  made.title = $(title);
  made.releasedWhenClosed = false;
  const label = $.NSTextField.labelWithString($(text));
  label.frame = $.NSMakeRect(10, 120, 400, 40);
  made.contentView.addSubview(label);
  const press = $.NSButton.buttonWithTitleTargetAction($(button), made, "close");
  press.frame = $.NSMakeRect(10, 10, 120, 30);
  made.contentView.addSubview(press);
  return made;
}};
const shows = (...told) => {{ const made = hidden(...told); made.orderFrontRegardless; return made; }};
{made}
app.run;"#
        );
        let program = Command::new("/usr/bin/osascript")
            .args(["-l", "JavaScript", "-e", &script])
            .spawn();
        Some(Self(program.unwrap(), alone))
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    /// The titles of its windows, in the order of the alphabet.
    fn titles(&self) -> Vec<String> {
        let windows = platform::windows_of(self.pid() as i32).unwrap_or_default();
        let mut titles = windows
            .into_iter()
            .map(|(title, _)| title)
            .collect::<Vec<_>>();
        titles.sort();
        titles
    }

    fn wait_for(&self, titles: &[&str]) {
        let until = Instant::now() + Duration::from_secs(20);
        while self.titles() != titles {
            assert!(
                Instant::now() < until,
                "{:?} are not {titles:?}",
                self.titles()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Windows {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn a_place(tag: &str) -> std::path::PathBuf {
    let folder = crate::tests::support::temp_dir(tag);
    let file = folder.join("Shop – 1.rbxl");
    std::fs::write(&file, "").unwrap();
    std::fs::canonicalize(file).unwrap()
}

#[test]
fn a_window_of_studio_tells_its_place_and_grows_to_a_desktop_view() {
    let file = a_place("window-place");
    let Some(studio) = Windows::start(&format!(
        r#"shows("Renium", "", "Stay");
const place = shows("Shop – 1.rbxl - Roblox Studio", "", "Stay");
place.representedURL = $.NSURL.fileURLWithPath($({:?}));
place.setFrameOrigin($.NSMakePoint($.NSScreen.mainScreen.frame.size.width - 430, 200));"#,
        file.to_str().unwrap()
    )) else {
        return;
    };
    studio.wait_for(&["Renium", "Shop – 1.rbxl - Roblox Studio"]);
    let title = super::studio_window_title(studio.pid());
    assert_eq!(title.unwrap(), "Shop – 1.rbxl - Roblox Studio");
    let shown = super::studio_document_path(studio.pid());
    assert_eq!(shown.unwrap(), file);
    let place = crate::editor::review::local_place_path_for_pid(studio.pid());
    assert_eq!(place, Some(file));
    assert!(platform::knows_window(studio.pid()));

    let front = platform::frontmost_pid(|name| name == "osascript");
    assert_eq!(front, Some(studio.pid()));
    assert_eq!(platform::frontmost_pid(|_| false), None);
    let owners = ["RobloxStudio", "Roblox Studio", "Roblox"].map(platform::is_studio_owner);
    assert_eq!(owners, [true, true, false]);

    let sides = || {
        let windows = platform::windows_of(studio.pid() as i32).unwrap();
        let mut windows = windows.into_iter();
        let place = windows.find(|(title, _)| title.contains("Shop"));
        let (_, [[left, _], [width, _]]) = place.unwrap();
        (left, left + width)
    };
    let before = sides();
    super::enlarge_small_view(studio.pid(), [400.0, 150.0]).unwrap();
    let after = sides();
    assert!(after.0 < before.0 - 200.0, "{before:?} {after:?}");
    assert!(after.1 <= before.1 + 10.0, "{before:?} {after:?}");
}

#[test]
fn looking_at_windows_leaves_no_memory_behind() {
    let test = concat!(
        "studio::input::macos_window_tests::",
        "looking_at_windows_leaves_no_memory_behind"
    );
    let alone = SHOWS.lock_recover();
    if !crate::tests::support::runs_in_its_own_process(test) {
        return;
    }
    drop(alone);
    let file = a_place("window-memory");
    let Some(studio) = Windows::start(&format!(
        r#"for (const title of ["Shop - Roblox Studio", "Town - Roblox Studio"])
  shows(title, "", "Stay").representedURL = $.NSURL.fileURLWithPath($({:?}));"#,
        file.to_str().unwrap()
    )) else {
        return;
    };
    studio.wait_for(&["Shop - Roblox Studio", "Town - Roblox Studio"]);
    let look = || {
        for _ in 0..200 {
            super::studio_window_title(studio.pid()).unwrap_err();
            super::studio_document_path(studio.pid()).unwrap();
            super::enlarge_small_view(studio.pid(), [2000.0, 2000.0]).unwrap();
            platform::frontmost_pid(|_| false);
            platform::prompts_of("osascript");
        }
        // SAFETY: the numbers are plain ones, and no zone means all of them.
        unsafe {
            let mut all = std::mem::zeroed::<libc::malloc_statistics_t>();
            libc::malloc_zone_statistics(std::ptr::null_mut(), &raw mut all);
            all.size_in_use
        }
    };
    look();
    let mut held = look();
    // What grows once is no leak, which grows with every look.
    let grown = (0..4).map(|_| {
        let before = std::mem::replace(&mut held, look());
        held.saturating_sub(before)
    });
    let kept = grown.min().unwrap();
    assert!(kept < 2000, "every 200 looks leave {kept} bytes in memory");
}

#[test]
fn only_what_studio_is_known_to_say_at_its_start_is_answered() {
    let Some(studio) = Windows::start(&format!(
        r#"shows("Auto-Recovery", "A place was left", "Ignore");
shows("Lighting Technology Migration", "", "Continue");
shows("", {:?}, "OK");
shows("Save Changes", "", "OK");
shows("", "Another error", "OK");"#,
        platform::PLUGIN_ASSET_DETAILS_ERROR
    )) else {
        return;
    };
    let notices = [
        "",
        "",
        "Auto-Recovery",
        "Lighting Technology Migration",
        "Save Changes",
    ];
    studio.wait_for(&notices);
    super::answer_start_of(studio.pid());
    studio.wait_for(&["", "Save Changes"]);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(studio.titles(), ["", "Save Changes"]);
}

#[test]
fn the_notice_of_changed_packages_is_accepted_while_a_push_watches_for_it() {
    let notice = format!(
        r#"const notice = hidden("Packages", {:?}, "OK");"#,
        super::PACKAGE_CHANGES_MESSAGE
    );
    let shown = format!("{notice}\nnotice.orderFrontRegardless;");
    let Some(studio) = Windows::start(&shown) else {
        return;
    };
    studio.wait_for(&["Packages"]);
    let watcher = super::watch_package_changes_dialog(studio.pid()).unwrap();
    studio.wait_for(&[]);
    assert!(watcher.finish().unwrap());
    drop(studio);

    // As a sheet of the window of the place.
    let sheet = format!(
        r#"const place = shows("Shop - Roblox Studio", "", "Stay");
const alert = $.NSAlert.alloc.init;
alert.messageText = $({:?});
alert.addButtonWithTitle($("OK"));
alert.beginSheetModalForWindowCompletionHandler(place, () => {{}});"#,
        super::PACKAGE_CHANGES_MESSAGE
    );
    let studio = Windows::start(&sheet).unwrap();
    studio.wait_for(&["Shop - Roblox Studio"]);
    let watcher = super::watch_package_changes_dialog(studio.pid()).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert!(watcher.finish().unwrap());
    drop(studio);

    // Who watches no more leaves one that comes later to the user.
    let later = r#"shows("Shop - Roblox Studio", "", "Stay");
notice.performSelectorWithObjectAfterDelay("orderFrontRegardless", $(), 2);"#;
    let studio = Windows::start(&format!("{notice}\n{later}")).unwrap();
    studio.wait_for(&["Shop - Roblox Studio"]);
    drop(super::watch_package_changes_dialog(studio.pid()).unwrap());
    studio.wait_for(&["Packages", "Shop - Roblox Studio"]);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(studio.titles().len(), 2);
}

#[test]
fn a_prompt_of_macos_is_read_from_the_windows_on_the_screen() {
    let asks = r#"shows("", "“RobloxStudio” would like to access files", "Allow");"#;
    let Some(prompt) = Windows::start(asks) else {
        return;
    };
    prompt.wait_for(&[""]);
    let until = Instant::now() + Duration::from_secs(10);
    let texts = loop {
        let texts = platform::prompts_of("osascript");
        if texts.iter().any(Option::is_some) || Instant::now() > until {
            break texts;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let [Some(text)] = &texts[..] else {
        panic!("{texts:?}")
    };
    assert_eq!(text, "“RobloxStudio” would like to access files");
    assert!(platform::prompts_of("no such program").is_empty());
}

#[test]
fn a_prompt_macos_itself_shows_is_told_until_it_goes() {
    if !super::accessibility_granted() {
        return;
    }
    let _alone = SHOWS.lock_recover();
    let text = format!("Renium {} asks", std::process::id());
    let told = || {
        let mut prompts = super::system_prompts().into_iter().flatten();
        prompts.any(|prompt| prompt.contains(&text))
    };
    assert!(!told());
    platform::show_prompt(&text, 4.0);
    for shown in [true, false] {
        let until = Instant::now() + Duration::from_secs(20);
        while told() != shown {
            assert!(Instant::now() < until, "told {}", !shown);
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// What a Studio that tells no window was started with names its place.
#[test]
fn a_place_is_known_by_the_command_line_of_its_studio() {
    let file = a_place("window-command-line");
    let beside = |name: &str| {
        let path = file.with_file_name(name);
        std::fs::write(&path, "").unwrap();
        path.to_str().unwrap().to_owned()
    };
    let named = |path: &str| serde_json::json!({ "localplacefile": path }).to_string();
    let (notes, other) = (beside("notes.txt"), beside("Other.rbxl"));
    let place = file.to_str().unwrap();
    let shown = |arguments: &[&str]| {
        let mut waits = Command::new("/bin/bash")
            .args(["-c", "read line", "studio"])
            .args(arguments)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let shown = super::studio_document_path(waits.id());
        let _ = waits.kill();
        let _ = waits.wait();
        shown
    };
    let (intent, unasked) = (named(place), named(&other));
    for arguments in [
        &[place][..],
        &["-launchIntentString", &intent],
        &[
            &notes,
            place,
            "-launchIntentString",
            &intent,
            "-other",
            &unasked,
        ],
    ] {
        assert_eq!(shown(arguments).unwrap(), file, "{arguments:?}");
    }
    let both = shown(&[place, &other]).unwrap_err();
    assert!(
        format!("{both:#}").contains("2 absolute local place arguments"),
        "{both:#}"
    );
    let here = std::env::current_dir().unwrap();
    let from_here = here.components().skip(1);
    let relative = from_here.map(|_| "..").collect::<std::path::PathBuf>();
    let relative = relative.join(place.trim_start_matches('/'));
    assert!(relative.is_file());
    for elsewhere in ["Shop.rbxl", relative.to_str().unwrap()] {
        assert!(shown(&[elsewhere]).is_err(), "{elsewhere}");
    }
}

/// A window of another program, as macOS shows one to ask for something.
struct Dialog(std::process::Child);

impl Drop for Dialog {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_window_is_read_and_moved_where_macos_allows_it() {
    if !super::accessibility_granted() {
        return;
    }
    let _alone = SHOWS.lock_recover();
    let ask = r#"display dialog "Renium asks" & return & "and waits" buttons {"Stay", "OK"} giving up after 20"#;
    let dialog = std::process::Command::new("osascript")
        .args(["-e", ask])
        .spawn();
    let dialog = Dialog(dialog.unwrap());
    let pid = dialog.0.id() as i32;
    let until = Instant::now() + Duration::from_secs(10);
    let texts = loop {
        let soon = Instant::now() + Duration::from_secs(2);
        let texts = platform::system_prompt_texts(pid, soon);
        if texts.iter().any(Option::is_some) || Instant::now() > until {
            break texts;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let [Some(text)] = &texts[..] else {
        panic!("{texts:?}")
    };
    assert!(
        text.contains("Renium asks") && text.contains("and waits"),
        "{text}"
    );
    let late = platform::system_prompt_texts(pid, Instant::now());
    assert!(late.is_empty(), "{late:?}");

    let (found, missing, places) = platform::tried_window(pid).unwrap();
    assert!(found && !missing);
    assert_eq!(places[1], [places[0][0] + 20.0, places[0][1] + 30.0]);
}
