//! What Luau that a command runs in the game names, by the project's files: a
//! module by its bare name as the plugin finds it, the modules it requires and
//! the functions it calls of them. So a mistake shows before Studio is needed.
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::path::Path;

use rbx_reflection::ClassTag;

use super::luau_names::undefined;
use super::requires::{calls_of_none, from_service, required_nowhere, service_path};
use super::tools::{ScriptMapping, script_files};
use crate::app::mcp::checks;
use crate::project::sourcemap::SourcemapNode;
use crate::studio::automation::play_names::is_given;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Side {
    Server,
    Client,
    Edit,
    /// The server where Play runs, else the Edit window.
    Open,
}

/// Luau that a command runs in the game.
#[derive(Clone, Debug)]
pub(crate) struct Chunk {
    /// What an answer calls it: `--until`, or its file.
    pub(crate) of: String,
    pub(crate) side: Side,
    pub(crate) text: String,
}

/// The modules by their names, and the paths of each.
type Modules = BTreeMap<String, Vec<Vec<String>>>;

fn add_modules(node: &SourcemapNode, path: &mut Vec<String>, modules: &mut Modules) {
    for child in &node.children {
        path.push(child.name.clone());
        if child.class_name == "ModuleScript" {
            add_module(path.clone(), modules);
        }
        add_modules(child, path, modules);
        path.pop();
    }
}

/// `_Index` holds what the packages next to it link to, under the same names.
fn add_module(path: Vec<String>, modules: &mut Modules) {
    if let Some(name) = path
        .last()
        .filter(|_| !path.iter().any(|name| name == "_Index"))
    {
        modules.entry(name.clone()).or_default().push(path);
    }
}

/// Whether a chunk of a side gets the module at `path` by its bare name, as
/// `gameModules` of BridgePlayNames looks for it.
fn gets(side: Side, path: &[String]) -> bool {
    let below = path.get(1).map_or("", String::as_str);
    match path[0].as_str() {
        "ReplicatedStorage" | "ReplicatedFirst" => true,
        "ServerScriptService" | "ServerStorage" => side != Side::Client,
        "StarterGui" => matches!(side, Side::Client | Side::Edit),
        "StarterPlayer" => {
            side == Side::Edit || side == Side::Client && below == "StarterPlayerScripts"
        }
        "StarterPack" => side == Side::Edit,
        _ => false,
    }
}

fn several<'a>(name: &str, paths: impl Iterator<Item = &'a Vec<String>>) -> Option<String> {
    let paths = paths.map(|path| path.join(".")).collect::<Vec<_>>();
    (paths.len() > 1).then(|| {
        format!(
            "{} modules are called {name}: {}; require the one you mean by its path",
            paths.len(),
            paths.join(", ")
        )
    })
}

/// The bare names of modules in a chunk that more than one module has, which
/// ends it as it begins.
fn shared(chunk: &Chunk, names: &[(String, Vec<usize>)], modules: &Modules) -> Vec<String> {
    let told = names.iter().filter_map(|(name, lines)| {
        let paths = modules.get(name)?.iter();
        let told = several(name, paths.filter(|path| gets(chunk.side, path)))?;
        Some(format!("{}:{}: {told}", chunk.of, lines[0]))
    });
    told.collect()
}

/// The names a chunk uses that neither it, Roblox nor Renium has.
fn asked(chunk: &Chunk) -> Vec<(String, Vec<usize>)> {
    let mut names = undefined("", &chunk.text);
    names.retain(|(name, _)| !is_given(name));
    names
}

/// Why one of these chunks would end as it begins, by the files alone: a bare
/// name that two modules have.
pub(crate) fn refused(source: &Path, chunks: &[Chunk]) -> Option<String> {
    let modules = OnceCell::new();
    chunks.iter().find_map(|chunk| {
        let names = asked(chunk);
        if names.is_empty() {
            return None;
        }
        let modules = modules.get_or_init(|| {
            let mut modules = Modules::new();
            for file in script_files(source) {
                if let Some(spec) = service_path(source, &file)
                    && spec.class_name == "ModuleScript"
                {
                    add_module(spec.path_segments, &mut modules);
                }
            }
            modules
        });
        shared(chunk, &names, modules).into_iter().next()
    })
}

/// Why a bare name gives nil on a side, None where it gives something.
fn nothing(name: &str, side: Side, modules: &Modules) -> Option<String> {
    let paths = modules.get(name).map_or(&[][..], Vec::as_slice);
    if paths
        .iter()
        .any(|path| gets(side, path) || path[0] == "Workspace")
    {
        return None;
    }
    // It may run in the Edit window, which has every module.
    if side == Side::Open && !paths.is_empty() {
        return None;
    }
    let is_service = rbx_reflection_database::get().is_ok_and(|database| {
        let class = database.classes.get(name);
        class.is_some_and(|class| class.tags.contains(&ClassTag::Service))
    });
    if is_service {
        return None;
    }
    let Some(path) = paths.first().map(|path| path.join(".")) else {
        let near =
            crate::bytecode::closest_property_names(name, modules.keys().map(String::as_str));
        let near = match near.is_empty() {
            true => String::new(),
            false => format!("; nearest: {}", near.join(", ")),
        };
        return Some(format!(
            "{name} is nil: no local, global, service or ModuleScript has that name{near}"
        ));
    };
    Some(match side {
        Side::Client => format!("{name} is nil on the client: only the server has {path}"),
        _ => format!("{name} is nil on the server: {path} runs on the client"),
    })
}

/// What the chunks name that is not there once `texts` are laid over the
/// project, by the key an answer lists it under, and each chunk with the
/// modules it names required by their paths.
pub(super) fn astray(
    mapping: &ScriptMapping,
    map: &SourcemapNode,
    texts: &[&str],
    chunks: &[Chunk],
) -> (Vec<(&'static str, Vec<String>)>, Vec<checks::Chunk>) {
    let mut modules = Modules::new();
    add_modules(map, &mut Vec::new(), &mut modules);
    let (mut names, mut broken, mut whole) = (Vec::new(), Vec::new(), Vec::new());
    for chunk in chunks {
        let asked = asked(chunk);
        names.extend(shared(chunk, &asked, &modules));
        let mut required = String::new();
        for (name, lines) in &asked {
            if let Some(why) = nothing(name, chunk.side, &modules) {
                let lines = lines.iter().map(usize::to_string).collect::<Vec<_>>();
                names.push(format!("{}:{}: {why}", chunk.of, lines.join(",")));
            }
            let paths = modules.get(name).into_iter().flatten();
            let mut paths = paths.filter(|path| gets(chunk.side, path) || path[0] == "Workspace");
            if let (Some(path), None) = (paths.next(), paths.next()) {
                let path = from_service(path, false);
                required.push_str(&format!("local {name} = require({path}); "));
            }
        }
        let lines = required_nowhere(map, &chunk.text).into_iter();
        broken.extend(lines.map(|line| {
            let text = chunk.text.lines().nth(line - 1).unwrap_or_default();
            format!("{}:{line}: {}", chunk.of, text.trim())
        }));
        whole.push(checks::Chunk {
            file: chunk.of.clone().into(),
            text: required + &chunk.text,
        });
    }
    let calls = calls_of_none(mapping, &whole, texts, |file| file.to_string_lossy().into());
    let told = vec![
        ("undefinedNames", names),
        ("brokenRequires", broken),
        ("missingFunctions", calls),
    ];
    let told = told.into_iter().filter(|(_, lines)| !lines.is_empty());
    (told.collect(), whole)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_name_is_looked_up_where_the_chunk_runs() {
        let mut modules = Modules::new();
        for path in [
            "ReplicatedStorage.Clock",
            "ServerStorage.Clock",
            "ServerScriptService.Round",
            "StarterGui.Menu.Shop",
            "StarterPlayer.StarterCharacterScripts.Walk",
            "Workspace.Lift.Doors",
            "ReplicatedStorage.Packages._Index.kit.Clock",
        ] {
            add_module(path.split('.').map(str::to_string).collect(), &mut modules);
        }
        let told = |side, text: &str| {
            let chunk = Chunk {
                of: "it".into(),
                side,
                text: text.into(),
            };
            let names = asked(&chunk);
            let mut told = shared(&chunk, &names, &modules);
            told.extend(
                names
                    .iter()
                    .filter_map(|(name, _)| nothing(name, side, &modules)),
            );
            told.join("|")
        };
        let twice = "it:2: 2 modules are called Clock: ReplicatedStorage.Clock, ServerStorage.Clock; require the one you mean by its path";
        assert_eq!(told(Side::Server, "stand(me)\nClock.set(1)"), twice);
        assert_eq!(told(Side::Client, "stand(me)\nClock.set(1)"), "");
        assert_eq!(
            told(
                Side::Server,
                "local Clock = 1 return Clock, Lighting, Doors"
            ),
            ""
        );
        for (side, name, why) in [
            (Side::Server, "Round", ""),
            (
                Side::Client,
                "Round",
                "Round is nil on the client: only the server has ServerScriptService.Round",
            ),
            (Side::Client, "Shop", ""),
            (
                Side::Server,
                "Shop",
                "Shop is nil on the server: StarterGui.Menu.Shop runs on the client",
            ),
            (Side::Open, "Walk", ""),
            (
                Side::Open,
                "Rounds",
                "Rounds is nil: no local, global, service or ModuleScript has that name; nearest: Round",
            ),
        ] {
            assert_eq!(
                told(side, &format!("return {name}")),
                why,
                "{side:?} {name}"
            );
        }
    }
}
