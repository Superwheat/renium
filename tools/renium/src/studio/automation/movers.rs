//! Names the lines of the game that place characters, for an answer which says
//! the game moved or removed one.
use std::sync::LazyLock;

use regex::Regex;

use super::*;
use crate::project::config;

const MOST_LINES: usize = 5;
const SAID: [&str; 2] = ["by the game after", "the game removed this character"];

static PLACES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:\w+\.)*\w*(?:char|player|plr|root|hrp)\w*(?:\.\w+)*(?::(?:PivotTo|MoveTo|SetPrimaryPartCFrame|LoadCharacter(?:Async)?)\(|\.CFrame\s*=[^=])",
    )
    .expect("valid character placing pattern")
});

fn placing_lines(source: &str) -> impl Iterator<Item = (usize, &str)> {
    let lines = source
        .lines()
        .map(str::trim)
        .enumerate()
        .filter(|(_, line)| !line.starts_with("--") && PLACES.is_match(line));
    lines.map(|(index, line)| (index + 1, line))
}

pub(crate) fn attach_movers(result: &mut Value, root: &Path) {
    let said = result["results"].to_string();
    if !SAID.iter().any(|words| said.contains(words)) {
        return;
    }
    let roots = config::try_load_project(None, Some(root))
        .ok()
        .flatten()
        .and_then(|loaded| config::project_source_roots(&loaded).ok());
    let mut found = Vec::new();
    for script in roots
        .unwrap_or_default()
        .iter()
        .flat_map(|folder| crate::automation::tools::script_files(folder))
    {
        let Ok(source) = fs::read_to_string(&script) else {
            continue;
        };
        let name = script.strip_prefix(root).unwrap_or(&script).display();
        found.extend(placing_lines(&source).map(|(line, text)| {
            format!(
                "{name}:{line} {}",
                text.chars().take(100).collect::<String>()
            )
        }));
    }
    if found.len() > MOST_LINES {
        let more = found.len() - MOST_LINES;
        found.truncate(MOST_LINES);
        found.push(format!("+{more} more"));
    }
    if !found.is_empty() {
        result["placesCharacters"] = json!(found);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_that_place_characters_are_named() {
        let source = "local a = 1\ncharacter:PivotTo(spawn.CFrame)\n-- root.CFrame = b\n\
                      door:PivotTo(open)\n  player.Character.HumanoidRootPart.CFrame = spot\n\
                      if hrp.CFrame == old then end\nplayer:LoadCharacter()";
        let lines = placing_lines(source).map(|(line, _)| line);
        assert_eq!(lines.collect::<Vec<_>>(), [2, 5, 7]);
        let mut silent = json!({ "results": [{ "on": "Pad" }] });
        attach_movers(&mut silent, Path::new("."));
        assert!(silent.get("placesCharacters").is_none());
    }
}
