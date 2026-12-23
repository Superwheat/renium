use std::path::{Path, PathBuf};

use crate::app::context;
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

pub(crate) fn names_place_file(selector: &str) -> bool {
    path_extension_is(Path::new(selector.trim()), &["rbxl", "rbxlx"])
}

/// The place file the selector names, when it names one that exists: what
/// `rbx so` opens when it is given no file.
pub(crate) fn pinned_place_file() -> Option<PathBuf> {
    let selector = place_filter().filter(|selector| names_place_file(selector))?;
    Some(place_file_path(Path::new(selector.trim()))).filter(|file| file.is_file())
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
    let name = info
        .place_name
        .trim()
        .trim_end_matches('*')
        .trim()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let wanted = trimmed.replace('\\', "/").to_ascii_lowercase();
    if names_place_file(&wanted) {
        return if wanted.contains('/') {
            name == wanted
        } else {
            name.rsplit('/').next() == Some(wanted.as_str())
        };
    }
    !name.is_empty() && (name == wanted || name.contains(&wanted))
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
}
