//! What the scripts of the project say to an answer: the lines that place
//! characters, when it tells that the game moved or removed one, and whether
//! any listens to the markers of an animation it names.
use std::collections::BTreeSet;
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

static MARKERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"marker \\"([^"\\]+)\\""#).expect("valid marker pattern"));

/// The scripts of the project at `root` with their sources.
fn project_scripts(root: &Path) -> impl Iterator<Item = (PathBuf, String)> {
    let roots = config::try_load_project(None, Some(root))
        .ok()
        .flatten()
        .and_then(|loaded| config::project_source_roots(&loaded).ok());
    let scripts = roots
        .unwrap_or_default()
        .into_iter()
        .flat_map(|folder| crate::automation::tools::script_files(&folder));
    scripts.filter_map(|script| {
        let source = fs::read_to_string(&script).ok()?;
        Some((script, source))
    })
}

/// The markers an answer tells of: in its text, or listed as `Hit 0.30`.
fn told_markers(result: &Value, said: &str) -> BTreeSet<String> {
    let told = MARKERS
        .captures_iter(said)
        .map(|found| found[1].to_string());
    let listed = result["motion"]["markers"].as_array().into_iter().flatten();
    let listed = listed.filter_map(|marker| marker.as_str()?.rsplit_once(' '));
    told.chain(listed.map(|(name, _)| name.to_string()))
        .collect()
}

/// The markers that no script of `sources` can hear, with the reason.
fn unheard(markers: BTreeSet<String>, sources: &[String]) -> Vec<String> {
    let listens = sources.iter().any(|source| {
        source.contains("GetMarkerReachedSignal") || source.contains("KeyframeReached")
    });
    let is_named = |marker: &String| {
        let word = Regex::new(&format!(r"(?:^|\W){}(?:\W|$)", regex::escape(marker)));
        word.is_ok_and(|word| sources.iter().any(|source| word.is_match(source)))
    };
    let missing = match listens {
        true => "no script of this project names it",
        false => "no script of this project calls GetMarkerReachedSignal",
    };
    markers
        .into_iter()
        .filter(|marker| !(sources.is_empty() || listens && is_named(marker)))
        .map(|marker| format!("{marker}: {missing}"))
        .collect()
}

fn placing_lines(source: &str) -> impl Iterator<Item = (usize, &str)> {
    let lines = source
        .lines()
        .map(str::trim)
        .enumerate()
        .filter(|(_, line)| !line.starts_with("--") && PLACES.is_match(line));
    lines.map(|(index, line)| (index + 1, line))
}

/// The lines of the project's scripts that place characters.
fn character_placers(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for (script, source) in project_scripts(root) {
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
    found
}

pub(crate) fn attach_script_notes(result: &mut Value, root: &Path) {
    let said = result.to_string();
    let markers = told_markers(result, &said);
    if SAID.iter().any(|words| said.contains(words)) {
        result["placesCharacters"] = json!(character_placers(root));
    }
    if !markers.is_empty() {
        let sources = project_scripts(root).map(|(_, source)| source);
        result["unheardMarkers"] = json!(unheard(markers, &sources.collect::<Vec<_>>()));
    }
    for key in ["placesCharacters", "unheardMarkers"] {
        if result[key].as_array().is_some_and(Vec::is_empty) {
            result.as_object_mut().map(|result| result.remove(key));
        }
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
        attach_script_notes(&mut silent, Path::new("."));
        assert_eq!(silent, json!({ "results": [{ "on": "Pad" }] }));
    }

    #[test]
    fn an_answer_about_a_moved_character_names_the_scripts_that_move_one() {
        let root = crate::tests::support::temp_dir("placers");
        let write = |file: &str, text: &str| fs::write(root.join(file), text).unwrap();
        let project = r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#;
        write("renium.project.jsonc", project);
        fs::create_dir_all(root.join("src")).unwrap();
        let said = |words: &str| {
            let mut result = json!({ "results": [words] });
            attach_script_notes(&mut result, &root);
            let named = result["placesCharacters"].as_array().cloned();
            named.map(|lines| {
                lines
                    .iter()
                    .map(|line| line.as_str().unwrap().replace('\\', "/"))
                    .collect::<Vec<_>>()
            })
        };
        let moved = "0.4 s Ann 12 studs by the game after 0.2 s";
        assert_eq!(said(moved), None, "No script places one");
        write(
            "src/Spawn.server.luau",
            "local a = 1\n  character:PivotTo(spawn)",
        );
        let line = "src/Spawn.server.luau:2 character:PivotTo(spawn)";
        assert_eq!(said(moved), Some(vec![line.to_owned()]));
        assert_eq!(said("the game removed this character"), said(moved));
        assert_eq!(said("0.4 s Ann 12 studs"), None);
        write(
            "src/Spawn.server.luau",
            &"player:LoadCharacter()\n".repeat(7),
        );
        let told = said(moved).unwrap();
        assert_eq!((told.len(), told[5].as_str()), (6, "+2 more"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_marker_that_no_script_listens_to_is_named() {
        let result = json!({
            "results": [["0.3 s Ann Slash marker \"Hit\" 0.15 s after it began"]],
            "motion": { "markers": ["Step 0.10", "Wind Up 0.20"] },
        });
        let markers = told_markers(&result, &result.to_string());
        let heard = |sources: &[&str]| {
            let sources = sources.iter().map(|source| source.to_string());
            unheard(markers.clone(), &sources.collect::<Vec<_>>())
        };
        let listener = "track:GetMarkerReachedSignal(name) { 'Hit', \"Wind Up\", FootSteps }";
        assert_eq!(
            heard(&["local HitBox", listener]),
            ["Step: no script of this project names it"]
        );
        let deaf = "Hit: no script of this project calls GetMarkerReachedSignal";
        assert_eq!(heard(&["Hit(Step)"])[0], deaf);
        assert!(heard(&[]).is_empty(), "without a project nothing is known");
    }
}
