use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::app::context;
use crate::automation::StudioReopenTarget;
use crate::project::config::try_resolve_project_path;
use crate::project::experience::{how_to_add, resolve_experience_place};
use crate::studio::bridge::BridgeInfoPayload;
use crate::system::files::{path_extension_is, place_file_path};

pub(crate) fn set_place_filter(value: Option<String>) {
    context::set_place_selector(value);
}

pub(crate) fn place_filter() -> Option<String> {
    context::place_selector()
}

/// The selector as Studios are matched against it. Studio reports a local
/// place by its full path, so a selector that is a path to a place file
/// (`..\Place.rbxl`, `places/a.rbxl`, a path with 8.3 names) becomes that full
/// path, read from the working directory. A bare file name, a place name and
/// ids stay as written.
pub(crate) fn resolved_place_selector(selector: &str) -> String {
    let trimmed = selector.trim();
    if !names_place_file(trimmed) || !trimmed.contains(['/', '\\']) {
        return selector.to_string();
    }
    place_file_path(Path::new(trimmed))
        .to_string_lossy()
        .into_owned()
}

/// Pins the place `--place` names. An id is taken as it is; a name has to be
/// a place file, a place of the project or one open in Studio.
pub(crate) fn choose_place(given: &str, project: Option<&Path>) -> Result<()> {
    let selector = resolved_place_selector(given);
    let start = project.unwrap_or(Path::new("."));
    if crate::automation::published_place(selector.trim()).is_none()
        && named_place_file(&selector).is_none()
        && resolve_experience_place(start, Some(&selector))?.is_none()
    {
        let own = own_place_names(project);
        let named = |names: &[String]| names.iter().any(|name| name_matches(name, &selector));
        if !named(&own) {
            let open = open_place_names();
            if !named(&open) {
                let has_project =
                    try_resolve_project_path(project, None).is_ok_and(|p| p.is_some());
                let add = match has_project && !names_place_file(&selector) {
                    true => format!(" here; {}", how_to_add(&selector)),
                    false => String::new(),
                };
                let own = own.first().map_or_else(String::new, |own| {
                    format!(". This project's place is {own}; leave the place out to use it")
                });
                let open = match open.is_empty() {
                    true => ". No place is open in Studio".to_string(),
                    false => format!(". Open in Studio: {}", open.join(", ")),
                };
                bail!("No place is called '{}'{add}{own}{open}", selector.trim());
            }
        }
    }
    set_place_filter(Some(selector));
    Ok(())
}

/// What the place of a project without other places is called: the file every
/// command is pinned to, the one Studio last had open and its name there, and
/// the files beside the project, which may be exports.
fn own_place_names(project: Option<&Path>) -> Vec<String> {
    let Ok(Some(file)) = try_resolve_project_path(project, None) else {
        return Vec::new();
    };
    let root = file.parent().unwrap_or(Path::new("."));
    let pinned = context::persistent_place_selector().filter(|place| names_place_file(place));
    let opened = crate::automation::studio_target_for_root(root).and_then(|target| target.file);
    let files = std::fs::read_dir(root).into_iter().flatten().flatten();
    let files = files
        .map(|entry| entry.path())
        .filter(|path| path_extension_is(path, &["rbxl", "rbxlx"]));
    let name = |file: PathBuf| Some(file.file_name()?.to_str()?.to_string());
    let known = pinned.map(PathBuf::from).into_iter().chain(opened);
    known
        .filter_map(name)
        .chain(crate::project::workflows::last_place_name(root))
        .chain(files.filter_map(name))
        .collect()
}

fn open_place_names() -> Vec<String> {
    use crate::studio::automation::test_processes::{edit_window_pids, studio_process_table};

    let windows = edit_window_pids(&studio_process_table()).into_iter();
    #[cfg(target_os = "linux")]
    let names = windows
        .filter_map(crate::editor::review::local_place_path_for_pid)
        .map(|file| file.display().to_string());
    #[cfg(not(target_os = "linux"))]
    let names = windows
        .filter_map(|pid| crate::studio::input::studio_window_title(pid).ok())
        .filter_map(|title| Some(title.strip_suffix(" - Roblox Studio")?.to_string()));
    names.collect()
}

pub(crate) fn names_place_file(selector: &str) -> bool {
    path_extension_is(Path::new(selector.trim()), &["rbxl", "rbxlx"])
}

/// The place beside which a Studio holds `lock`. While it writes a recovery
/// file it holds one beside that too, which is none.
#[cfg(not(windows))]
pub(crate) fn place_of_lock(lock: &Path) -> Option<PathBuf> {
    let place = PathBuf::from(lock.to_str()?.strip_suffix(".lock")?);
    let opened = names_place_file(place.to_str()?) && !place.parent()?.ends_with("AutoSaves");
    opened.then_some(place)
}

/// The place file the selector names, when it names one that exists: what
/// `rbx so` opens when it is given no file.
pub(crate) fn pinned_place_file() -> Option<PathBuf> {
    named_place_file(&place_filter()?)
}

fn named_place_file(selector: &str) -> Option<PathBuf> {
    if !names_place_file(selector) {
        return None;
    }
    Some(place_file_path(Path::new(selector.trim()))).filter(|file| file.is_file())
}

/// Whether the selector can mean the place a project would open. A name that
/// fits neither that place nor one the project configures picks among the
/// open places only.
pub(crate) fn selects(selector: &str, target: &StudioReopenTarget, project: &Path) -> bool {
    names(selector, target) || crate::project::experience::configures_place(project, selector)
}

pub(crate) fn names(selector: &str, place: &StudioReopenTarget) -> bool {
    let file = place.file.as_ref();
    let info = BridgeInfoPayload {
        place_name: file.map_or_else(String::new, |file| file.display().to_string()),
        game_id: place.game_id,
        place_id: place.place_id,
        ..Default::default()
    };
    place_matches(&info, &resolved_place_selector(selector))
}

/// Whether the selector can mean the place a Studio window is on: a published
/// place tells its ids there and not yet its name.
pub(crate) fn may_mean(selector: &str, place: &StudioReopenTarget) -> bool {
    let is_name = !names_place_file(selector)
        && crate::automation::published_place(selector.trim()).is_none();
    names(selector, place) || is_name && place.file.is_none()
}

pub(crate) fn place_matches(info: &BridgeInfoPayload, selector: &str) -> bool {
    let trimmed = selector.trim();
    if trimmed.is_empty() {
        return true;
    }
    if let Some((game_id, place_id)) = trimmed.split_once(':')
        && let (Ok(game_id), Ok(place_id)) = (game_id.parse::<i64>(), place_id.parse::<i64>())
    {
        return info.game_id == Some(game_id) && info.place_id == Some(place_id);
    }
    if let Ok(id) = trimmed.parse::<i64>() {
        return info.place_id == Some(id);
    }
    name_matches(&info.place_name, trimmed)
}

fn name_matches(name: &str, selector: &str) -> bool {
    let name = name
        .trim()
        .trim_end_matches('*')
        .trim()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let wanted = selector.trim().replace('\\', "/").to_ascii_lowercase();
    // The folders above a file say nothing about which place it is.
    let name = match names_place_file(&name) && !wanted.contains('/') {
        true => name.rsplit('/').next().unwrap_or_default(),
        false => &name,
    };
    if names_place_file(&wanted) {
        return name == wanted;
    }
    !name.is_empty() && name.contains(&wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_selectors_match_documents_instead_of_directory_substrings() {
        let info = BridgeInfoPayload {
            place_name: r"E:\projects\place2.rbxl\place.rbxl".into(),
            ..Default::default()
        };
        assert!(!place_matches(&info, "place2.rbxl"));
        assert!(place_matches(&info, "PLACE.RBXL"));
        assert!(place_matches(&info, "E:/projects/place2.rbxl/place.rbxl"));
        assert!(!place_matches(&info, "E:/other/place.rbxl"));
        let modified = BridgeInfoPayload {
            place_name: "/work/place2.rbxl*".into(),
            ..Default::default()
        };
        assert!(place_matches(&modified, "place2.rbxl"));
    }

    #[test]
    fn a_name_picks_the_file_and_not_the_folder_it_lies_in() {
        let place = |name: &str| BridgeInfoPayload {
            place_name: name.into(),
            ..Default::default()
        };
        assert!(place_matches(&place(r"C:\game\game.rbxlx"), "game"));
        assert!(!place_matches(&place(r"C:\game\arena.rbxlx"), "game"));
        assert!(place_matches(&place(r"C:\game\arena.rbxlx"), "game/arena"));
        assert!(place_matches(&place("Race 1/4 Mile"), "race"));
    }

    #[test]
    fn a_path_is_the_same_place_however_it_is_written() {
        let folder = crate::tests::support::temp_dir("place written");
        std::fs::create_dir(folder.join("another folder")).unwrap();
        let place = folder.join("A place of ours.rbxl");
        std::fs::write(&place, "").unwrap();
        let here = std::env::current_dir().unwrap().join("Nowhere.rbxl");
        let cases = [
            (
                folder.join("./another folder/../A place of ours.rbxl"),
                &place,
            ),
            (PathBuf::from("./Nowhere.rbxl"), &here),
            (PathBuf::from("src/../Nowhere.rbxl"), &here),
            #[cfg(windows)]
            (short_form(&folder).join("A place of ours.rbxl"), &place),
        ];
        for (written, meant) in cases {
            let open = StudioReopenTarget {
                file: Some(meant.clone()),
                game_id: None,
                place_id: None,
            };
            let written = written.to_str().unwrap();
            assert_eq!(Path::new(&resolved_place_selector(written)), meant);
            assert!(names(written, &open), "{written}");
        }
        for stays in ["A place of ours.rbxl", "Race 1/4 Mile", "10:20"] {
            assert_eq!(resolved_place_selector(stays), stays);
        }
    }

    #[cfg(windows)]
    fn short_form(path: &Path) -> PathBuf {
        use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
        let wide = path.as_os_str().encode_wide().chain([0]);
        let wide = wide.collect::<Vec<_>>();
        let mut short = vec![0; 1024];
        // SAFETY: both buffers are open for the lengths that go with them.
        let length =
            unsafe { GetShortPathNameW(wide.as_ptr(), short.as_mut_ptr(), short.len() as u32) };
        std::ffi::OsString::from_wide(&short[..length as usize]).into()
    }

    #[cfg(not(windows))]
    #[test]
    fn a_link_names_the_place_it_leads_to() {
        let folder = crate::tests::support::temp_dir("linked-place");
        let [place, link] = ["Place.rbxl", "link.rbxl"].map(|name| folder.join(name));
        std::fs::write(&place, "").unwrap();
        std::os::unix::fs::symlink(&place, &link).unwrap();
        let info = BridgeInfoPayload {
            place_name: place.canonicalize().unwrap().display().to_string(),
            ..Default::default()
        };
        let selector = resolved_place_selector(link.to_str().unwrap());
        std::fs::remove_dir_all(folder).unwrap();
        assert!(place_matches(&info, &selector), "{selector}");
    }
}
