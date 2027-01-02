use super::*;
use crate::project::sourcemap::{SourcemapNode, build_project_sourcemap_with_loaded};

/// How long after an editor's last look at the session it still takes the
/// scripts Studio wants opened.
const EDITOR_LOOKS: Duration = Duration::from_secs(3);

impl Control {
    pub(super) fn note_editor(&self) {
        *self.editor_looked.lock_recover() = Some(Instant::now());
    }

    fn has_editor(&self) -> bool {
        (*self.editor_looked.lock_recover()).is_some_and(|looked| looked.elapsed() < EDITOR_LOOKS)
    }
}

/// Opens the scripts Studio wants opened in the program the system has for
/// them, unless an editor with Renium's extension follows the session and
/// takes them itself. A thread of its own does it: a program can take its time.
pub(super) fn open_wanted(
    context: &BoundContext,
    bridge: &Arc<BridgeServer>,
    control: &Arc<Control>,
    state: &Value,
) {
    if state["editorActionCount"].as_u64().unwrap_or(0) == 0
        || control.has_editor()
        || control.opens_scripts.swap(true, Ordering::AcqRel)
    {
        return;
    }
    let (context, bridge, mine) = (context.clone(), Arc::clone(bridge), Arc::clone(control));
    let opening = thread::Builder::new()
        .name("renium-open-scripts".to_string())
        .spawn(move || {
            let _selection = bound_context::select_for_thread(&context);
            loop {
                let opened = open_each_wanted(&context, &bridge);
                mine.opens_scripts.store(false, Ordering::Release);
                match opened {
                    // One wanted meanwhile saw this thread at work.
                    Ok(true) if !mine.opens_scripts.swap(true, Ordering::AcqRel) => {}
                    Ok(_) => return,
                    Err(error) => {
                        log_global(2, format_args!("[renium] scripts not opened: {error:#}"));
                        return;
                    }
                }
            }
        });
    if opening.is_err() {
        control.opens_scripts.store(false, Ordering::Release);
    }
}

/// Opens what Studio wants opened now and tells it which script opened, which
/// it closes then, and why another did not. Whether there was any.
fn open_each_wanted(context: &BoundContext, bridge: &BridgeServer) -> Result<bool> {
    let runtime_id = (context.runtime_id.as_deref()).context("Live Sync has no Studio runtime")?;
    let ask = |request: Value| {
        let limit = Some(Duration::from_secs(5));
        let method = "getStudioChangeState";
        let edit = BridgeTarget::Edit;
        let answer =
            bridge.call_for_runtime_with_timeout(method, request, edit, runtime_id, limit)?;
        ensure_plugin_api_ok(&answer)?;
        Ok::<_, anyhow::Error>(answer)
    };
    let answer = ask(json!({ "start": false }))?;
    let wanted = answer["editorActions"].as_array().into_iter().flatten();
    let wanted = wanted
        .filter(|action| action["type"] == "revealScript")
        .collect::<Vec<_>>();
    if wanted.is_empty() {
        return Ok(false);
    }
    let map = config::load_project(Some(Path::new(&context.project)), None).and_then(|loaded| {
        let map = build_project_sourcemap_with_loaded(&loaded.root, Some(&loaded))?;
        Ok((loaded.root, map))
    });
    let (mut opened, mut failed) = (Vec::new(), Vec::new());
    for action in wanted {
        let result = match &map {
            Ok((root, map)) => script_file(map, action)
                .context("No file of the project holds it")
                .and_then(|file| open_file(&root.join(file))),
            Err(error) => Err(anyhow::anyhow!("The project cannot be read: {error:#}")),
        };
        match result {
            Ok(()) => opened.push(&action["id"]),
            Err(error) => {
                failed.push(json!({ "id": action["id"], "error": format!("{error:#}") }));
            }
        }
    }
    ask(json!({
        "start": false, "compact": true, "runtimeId": runtime_id,
        "ackEditorActions": opened, "failedEditorActions": failed,
    }))?;
    Ok(true)
}

/// The file of the script an action of the plugin names by its path.
fn script_file<'a>(map: &'a SourcemapNode, action: &Value) -> Option<&'a str> {
    let mut node = map;
    for (index, name) in action["pathSegments"].as_array()?.iter().enumerate() {
        let ordinal = action["pathOrdinals"][index].as_u64().unwrap_or(1).max(1);
        node = (node.children.iter())
            .filter(|child| Some(child.name.as_str()) == name.as_str())
            .nth(ordinal as usize - 1)?;
    }
    (node.file_paths.iter().map(String::as_str)).find(|file| is_source_path(Path::new(file)))
}

#[cfg(windows)]
fn open_file(file: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

    let name = (file.as_os_str().encode_wide().chain([0])).collect::<Vec<_>>();
    let none = std::ptr::null();
    // SAFETY: the name ends with a zero, and the rest may be left out. What
    // opens files for the shell may need COM, which ends with this thread.
    let opened = unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
        let window = std::ptr::null_mut();
        ShellExecuteW(window, none, name.as_ptr(), none, none, SW_SHOWNORMAL)
    } as usize;
    // Up to 32 it is an error, not a program.
    if opened <= 32 {
        bail!("Windows opens no program for {} ({opened})", file.display());
    }
    Ok(())
}

/// How long a program may take to say that it does not open a file. Without a
/// desktop's own opener, `xdg-open` runs until the editor is closed.
#[cfg(not(windows))]
const OPENER_FAILS_WITHIN: Duration = Duration::from_secs(2);

#[cfg(not(windows))]
fn open_file(file: &Path) -> Result<()> {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    open_with(opener, file)
}

#[cfg(not(windows))]
fn open_with(opener: &str, file: &Path) -> Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let mut opening = (std::process::Command::new(opener).arg(file))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .with_context(|| format!("{opener} did not start"))?;
    let started = Instant::now();
    while started.elapsed() < OPENER_FAILS_WITHIN {
        if let Some(ended) = opening.try_wait()? {
            anyhow::ensure!(
                ended.success(),
                "{opener} found no program for {}",
                file.display()
            );
            return Ok(());
        }
        thread::sleep(Duration::from_millis(20));
    }
    thread::spawn(move || opening.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_opens_a_file_with_its_program_or_says_that_none_does() {
        let folder = crate::tests::support::temp_dir("opened file");
        std::fs::create_dir_all(&folder).unwrap();
        let script = folder.join("it opens.cmd");
        std::fs::write(&script, "@echo opened> \"%~dp0seen.txt\"\r\n").unwrap();
        open_file(&script).unwrap();
        let opened = Instant::now();
        while !folder.join("seen.txt").exists() {
            assert!(opened.elapsed().as_secs() < 30, "nothing opened it");
            std::thread::sleep(Duration::from_millis(20));
        }
        let none = open_file(&folder.join("gone.cmd")).unwrap_err();
        assert!(none.to_string().contains("opens no program"), "{none}");
    }

    #[test]
    fn a_script_studio_wants_opened_is_found_by_its_place() {
        let map: SourcemapNode = serde_json::from_value(json!({
            "name": "game", "className": "DataModel", "children": [{
                "name": "ServerStorage", "className": "ServerStorage", "children": [
                    { "name": "Kit", "className": "Folder" },
                    { "name": "Kit", "className": "ModuleScript",
                      "filePaths": ["lib/default.project.json", "lib/src/init.luau"] },
                ],
            }],
        }))
        .unwrap();
        let at = |ordinal: u64| {
            script_file(
                &map,
                &json!({
                    "pathSegments": ["ServerStorage", "Kit"], "pathOrdinals": [1, ordinal],
                }),
            )
        };
        assert_eq!(at(2), Some("lib/src/init.luau"));
        assert_eq!(at(1), None);
        assert_eq!(at(3), None);
    }

    #[cfg(unix)]
    #[test]
    fn an_editor_that_stays_open_holds_nobody_up() {
        let file = crate::tests::support::temp_dir("opener").join("Main.luau");
        let opener = |text: &str| {
            fs::write(&file, text).unwrap();
            let started = Instant::now();
            let opened = open_with("sh", &file);
            (opened.is_ok(), started.elapsed() < Duration::from_secs(10))
        };
        assert_eq!(opener("sleep 20"), (true, true));
        assert_eq!(opener("exit 0"), (true, true));
        assert_eq!(opener("exit 3"), (false, true));
    }

    /// A script somebody opens in Studio opens in the program the system has
    /// for its file, unless an editor follows the session. Studio hears which
    /// one opened and why another did not.
    #[cfg(unix)]
    #[test]
    fn a_script_opened_in_studio_opens_in_the_program_for_its_file() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        use std::os::unix::fs::PermissionsExt;
        use tungstenite::{Message, WebSocket, protocol::Role};

        let name = "automation::live::scripts::tests::a_script_opened_in_studio_opens_in_the_program_for_its_file";
        let bin = crate::tests::support::program_dir("openers");
        let path = std::env::var("PATH").unwrap();
        let path = format!("{}:{path}", bin.display());
        if !crate::tests::support::runs_alone_with(name, &[("PATH", &path)]) {
            return;
        }
        let path = std::env::var("PATH").unwrap();
        let bin = PathBuf::from(path.split(':').next().unwrap());
        for opener in ["xdg-open", "open"] {
            let text = "#!/bin/sh\necho \"$1\" >> \"$(dirname \"$0\")/opened\"\n";
            fs::write(bin.join(opener), text).unwrap();
            let runs = fs::Permissions::from_mode(0o755);
            fs::set_permissions(bin.join(opener), runs).unwrap();
        }
        let root = crate::tests::support::project_dir("open-scripts");
        let file = root.join("src/ServerStorage/Main.luau");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "return 1").unwrap();
        let mut context = crate::tests::support::bound_to(&root);
        context.runtime_id = Some("one".into());
        let bridge = Arc::new(fixture());
        let stream = connect(&bridge, 0, edit_info("one", 5));
        let (told, asked) = mpsc::channel();
        thread::spawn(move || {
            let mut wanted = vec![("1", "Main"), ("2", "Lost")];
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            while let Ok(message) = socket.read() {
                let Message::Text(text) = message else {
                    continue;
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                let action = |id: &str, name: &str| {
                    json!({
                        "id": id, "type": "revealScript", "pathOrdinals": [1, 1],
                        "pathSegments": ["ServerStorage", name],
                    })
                };
                let actions = wanted.iter().map(|(id, name)| action(id, name));
                let actions = actions.collect::<Vec<_>>();
                if !request["params"]["ackEditorActions"].is_null() {
                    wanted.clear();
                }
                let result = json!({ "ok": true, "editorActions": actions });
                let answer = json!({ "id": request["id"], "ok": true, "result": result });
                told.send(request["params"].clone()).unwrap();
                if (socket.send(Message::Text(answer.to_string().into()))).is_err() {
                    return;
                }
            }
        });
        let mode = PairMode::Reconcile;
        let control = Arc::new(Control::new(root.clone(), true, false, mode, false));
        let state = json!({ "editorActionCount": 2 });
        control.note_editor();
        open_wanted(&context, &bridge, &control, &state);
        assert!(!control.opens_scripts.load(Ordering::Acquire));
        *control.editor_looked.lock_recover() = None;
        open_wanted(
            &context,
            &bridge,
            &control,
            &json!({ "editorActionCount": 0 }),
        );
        assert!(!control.opens_scripts.load(Ordering::Acquire));

        open_wanted(&context, &bridge, &control, &state);
        let wait = Duration::from_secs(20);
        assert_eq!(
            asked.recv_timeout(wait).unwrap()["ackEditorActions"],
            Value::Null
        );
        let answer = asked.recv_timeout(wait).unwrap();
        assert_eq!(answer["ackEditorActions"], json!(["1"]));
        let [failed] = &answer["failedEditorActions"].as_array().unwrap()[..] else {
            panic!("{answer}");
        };
        assert_eq!(failed["id"], "2");
        assert!(
            failed["error"]
                .as_str()
                .unwrap()
                .contains("No file of the project")
        );
        let opened = fs::read_to_string(bin.join("opened")).unwrap();
        assert_eq!(opened.lines().collect::<Vec<_>>(), [file.to_str().unwrap()]);
        while control.opens_scripts.load(Ordering::Acquire) {
            thread::yield_now();
        }
    }
}
