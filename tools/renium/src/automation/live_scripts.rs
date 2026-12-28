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
/// takes them itself.
pub(super) fn open_wanted(
    context: &BoundContext,
    bridge: &BridgeServer,
    control: &Control,
    state: &Value,
) -> Result<()> {
    if state["editorActionCount"].as_u64().unwrap_or(0) == 0 || control.has_editor() {
        return Ok(());
    }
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
    let mut wanted = ask(json!({ "start": false }))?["editorActions"].take();
    let wanted = wanted
        .as_array_mut()
        .map(std::mem::take)
        .unwrap_or_default();
    let (wanted, ids): (Vec<_>, Vec<_>) = (wanted.into_iter())
        .filter(|action| action["type"] == "revealScript")
        .map(|action| (action.clone(), action["id"].clone()))
        .unzip();
    if ids.is_empty() {
        return Ok(());
    }
    ask(json!({
        "start": false, "compact": true, "runtimeId": runtime_id, "ackEditorActions": ids,
    }))?;
    let loaded = config::load_project(Some(Path::new(&context.project)), None)?;
    let map = build_project_sourcemap_with_loaded(&loaded.root, Some(&loaded))?;
    for action in &wanted {
        let file = script_file(&map, action).with_context(|| {
            let path = action["pathSegments"].as_array().into_iter().flatten();
            let path = path.filter_map(Value::as_str).collect::<Vec<_>>().join(".");
            format!("No file of the project holds {path}")
        })?;
        open_file(&loaded.root.join(file))?;
    }
    Ok(())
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
    // SAFETY: the name ends with a zero, and the rest may be left out.
    let opened = unsafe {
        let window = std::ptr::null_mut();
        ShellExecuteW(window, none, name.as_ptr(), none, none, SW_SHOWNORMAL)
    } as usize;
    // Up to 32 it is an error, not a program.
    if opened <= 32 {
        bail!("Windows opens no program for {} ({opened})", file.display());
    }
    Ok(())
}

#[cfg(not(windows))]
fn open_file(file: &Path) -> Result<()> {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let opened = (std::process::Command::new(opener).arg(file))
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| format!("{opener} did not start"))?;
    if !opened.status.success() {
        let said = String::from_utf8_lossy(&opened.stderr);
        bail!("{opener} did not open {}: {}", file.display(), said.trim());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
