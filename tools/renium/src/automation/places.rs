use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use super::BoundContext;
use crate::project::config;
use crate::project::experience::load_experience;
use crate::project::package_links::{links_leaving_project, project_link_inputs};
use crate::project::storage::service_directories;
use crate::project::workflows;
use crate::system::files::{atomic_write_file, retry_denied};

const PLACE_PROJECT_PATHS: &[&str] = &[
    "renium.project.jsonc",
    "renium.project.json",
    ".renium",
    "instances",
    "sourcemap.json",
    "renium-link.json",
    "wally.toml",
    "wally.lock",
    "Packages",
    "ServerPackages",
    "DevPackages",
];

/// A published id of the bound context; an unpublished place reports 0 and
/// decides nothing.
fn published_id(id: Option<i64>) -> Option<i64> {
    id.filter(|id| *id > 0)
}

/// Whether the place being added is the current project itself: only a
/// published current place can be the one named. An unpublished place keeps
/// its own entry (place id 0) and the named place is added beside it.
fn converts_current_place(bound_place_id: Option<i64>, place_id: i64) -> bool {
    published_id(bound_place_id) == Some(place_id)
}

/// Whether the project has nothing in it yet, so that the first place added
/// is the project itself.
fn builds_nothing(root: &Path) -> Result<bool> {
    let Some(loaded) = config::try_load_project(None, Some(root))? else {
        return Ok(true);
    };
    let source_root = loaded.root.join(&loaded.project.source_root);
    Ok(service_directories(&source_root)?.is_empty()
        && config::projection_source_owner_paths(&loaded).is_empty()
        && config::unbuilt_sources_note(&loaded, &config::stage_project_cached(&loaded, &[])?)?
            .is_none())
}

fn string(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(|value| match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    })
}

fn normalize_alias(value: &str, place_id: i64) -> String {
    let mut output = String::new();
    let mut separator = false;
    for character in value.chars() {
        if character.is_ascii_alphanumeric() {
            if separator && !output.is_empty() {
                output.push('_');
            }
            output.push(character.to_ascii_lowercase());
            separator = false;
        } else if character.is_ascii_whitespace() || character == '_' {
            separator = !output.is_empty();
        }
    }
    if output.is_empty() {
        format!("place{place_id}")
    } else {
        output
    }
}

fn write(path: &Path, manifest: &Value) -> Result<()> {
    atomic_write_file(path, &serde_json::to_vec_pretty(manifest)?)
}

fn read(context: &BoundContext) -> Result<(PathBuf, Value)> {
    let path = Path::new(&context.experience).join("renium.experience.json");
    if !path.is_file() {
        bail!(
            "This project has a single place, which has no alias and no order; `rbx pa PLACE_ID NAME` adds another place beside it"
        );
    }
    let manifest = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("Failed to read {}", path.display()))?,
    )?;
    Ok((path, manifest))
}

/// The folder of the experience and those of its places, all of which a change
/// of its places concerns, in the order in which every such request takes them.
pub(super) fn projects(context: &BoundContext) -> Vec<String> {
    let layout = load_experience(Path::new(&context.experience));
    let places = (layout.ok().flatten().into_iter()).flat_map(|layout| layout.places);
    let mut roots = (places.map(|place| place.root.display().to_string()))
        .chain([context.root.clone(), context.experience.clone()])
        .collect::<Vec<_>>();
    roots.sort();
    roots.dedup();
    roots
}

/// The published id of a place in the manifest.
fn id_of(place: &Value) -> Option<i64> {
    published_id(place.get("placeId").and_then(Value::as_i64))
}

fn place_root(experience: &Path, relative_root: &str) -> Result<(String, PathBuf)> {
    let normalized = relative_root.replace('\\', "/");
    let relative = Path::new(&normalized);
    if relative.is_absolute()
        || relative.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!("Place root must be a relative path inside the experience project");
    }
    let root = experience.join(relative);
    if root == experience || !root.starts_with(experience) {
        bail!("Place root must stay inside the experience project");
    }
    Ok((normalized, root))
}

fn rollback_migration(moves: &[(PathBuf, PathBuf)], roots: &[PathBuf]) -> Result<()> {
    let mut errors = Vec::new();
    for (source, destination) in moves.iter().rev() {
        if !destination.exists() {
            continue;
        }
        if source.exists() {
            errors.push(format!("{} already exists", source.display()));
            continue;
        }
        if let Err(error) = retry_denied(|| fs::rename(destination, source)) {
            errors.push(format!(
                "{} -> {}: {error}",
                destination.display(),
                source.display()
            ));
        }
    }
    if errors.is_empty() {
        for root in roots.iter().rev() {
            if root.exists()
                && let Err(error) = fs::remove_dir_all(root)
            {
                errors.push(format!("{}: {error}", root.display()));
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!(
            "Place migration rollback was incomplete: {}",
            errors.join("; ")
        )
    }
}

/// The project files of a single place and everything they name, which move
/// into the folder of that place together.
fn migration_paths(
    experience: &Path,
    root: &Path,
    source_root: &Path,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    if source_root.as_os_str().is_empty() || source_root == Path::new(".") {
        bail!(
            "A project with sourceRoot '.' cannot be converted to a multi-place layout automatically"
        );
    }
    if let Some((id, path)) = links_leaving_project(experience)?.first() {
        bail!(
            "Link {id} reads {path}, which a place folder would no longer reach; name its source by an absolute path in renium-link.json, then repeat the command"
        );
    }
    let mut entries = vec![source_root.to_path_buf()];
    let mut named = project_link_inputs(experience);
    if let Some(loaded) = config::try_load_project(None, Some(experience))? {
        named.extend(config::projection_source_owner_paths(&loaded));
        named.extend(
            config::project_target_source_mappings(&loaded, false)?
                .into_iter()
                .map(|mapping| mapping.source),
        );
    }
    for entry in fs::read_dir(experience)? {
        let entry = entry?;
        let path = entry.path();
        // By the name on disk: `packages` of links is not Wally's `Packages`.
        let of_place = |name: &&str| entry.file_name() == **name;
        if PLACE_PROJECT_PATHS.iter().any(of_place) || config::is_rojo_project(&path) {
            named.push(path);
        }
    }
    entries.extend(
        named
            .iter()
            .filter_map(|path| path.strip_prefix(experience).ok())
            .map(|path| path.components().collect::<PathBuf>())
            .filter(|path| !path.as_os_str().is_empty()),
    );
    entries.sort();
    entries.dedup();
    let all_entries = entries.clone();
    entries.retain(|candidate| {
        !all_entries
            .iter()
            .any(|other| other != candidate && candidate.starts_with(other))
    });
    let moves = entries.into_iter().filter_map(|entry| {
        let source = experience.join(&entry);
        source.exists().then(|| (source, root.join(entry)))
    });
    Ok(moves.collect())
}

fn run_migration(
    moves: &[(PathBuf, PathBuf)],
    roots: &[PathBuf],
    operation: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let roots = (roots.iter().filter(|root| !root.exists()))
        .cloned()
        .collect::<Vec<_>>();
    for (created, root) in roots.iter().enumerate() {
        if let Err(error) = fs::create_dir_all(root) {
            let cleanup = rollback_migration(&[], &roots[..created]);
            let error =
                anyhow::Error::new(error).context(format!("Failed to create {}", root.display()));
            return match cleanup {
                Ok(()) => Err(error),
                Err(rollback) => Err(error.context(rollback.to_string())),
            };
        }
    }
    let mut moved = 0;
    let result = (|| -> Result<()> {
        for (source, destination) in moves {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("Failed to create {}", parent.display()))?;
            }
            retry_denied(|| fs::rename(source, destination))
                .with_context(|| format!("Failed to move {}", source.display()))?;
            moved += 1;
        }
        operation()
    })();
    if let Err(error) = result {
        return match rollback_migration(&moves[..moved], &roots) {
            Ok(()) => Err(error),
            Err(rollback) => Err(error.context(rollback.to_string())),
        };
    }
    Ok(())
}

fn convert_single_place(
    context: &BoundContext,
    object: &Map<String, Value>,
    place_id: i64,
    game_id: i64,
    name: String,
    alias: String,
) -> Result<Value> {
    let bound_game_id = published_id(context.game_id);
    let bound_place_id = published_id(context.place_id);
    if let Some(current_game_id) = bound_game_id
        && game_id > 0
        && current_game_id != game_id
    {
        bail!("Place gameId {game_id} does not match project gameId {current_game_id}");
    }
    let experience = Path::new(&context.experience);
    let source_root = super::context::source_dir(context)?;
    let empty = bound_place_id.is_none() && builds_nothing(experience)?;
    let same_place = empty || converts_current_place(bound_place_id, place_id);
    let current_place_id = match same_place {
        true => place_id,
        false => bound_place_id.unwrap_or(0),
    };
    let current_name = if same_place {
        name.clone()
    } else {
        Path::new(&context.root)
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("main")
            .to_string()
    };
    let current_alias = if same_place {
        alias.clone()
    } else {
        normalize_alias(&current_name, current_place_id)
    };
    if !same_place && current_alias == alias {
        bail!(
            "Alias '{alias}' is what the game that is here now gets, from its folder; choose another with --alias"
        );
    }
    let requested_root = string(object, "root").unwrap_or_else(|| format!("places/{alias}"));
    let current_relative = if same_place {
        requested_root.clone()
    } else {
        format!("places/{current_alias}")
    };
    let (current_relative, current_root) = place_root(experience, &current_relative)?;
    let (requested_relative, requested_root) = if same_place {
        (current_relative.clone(), current_root.clone())
    } else {
        place_root(experience, &requested_root)?
    };
    if !same_place && current_root == requested_root {
        bail!("Place root {requested_relative} is already used by the current project");
    }
    let mut moves = migration_paths(experience, &current_root, &source_root)?;
    if empty {
        // Its source folder gives way to the one made for the place.
        moves.retain(|(source, place)| source.is_file() || !place.exists());
    }
    for (_, destination) in &moves {
        if destination.exists() {
            bail!(
                "Cannot migrate because {} already exists",
                destination.display()
            );
        }
    }
    let mut roots = vec![current_root.clone()];
    if !same_place {
        roots.push(requested_root.clone());
    }
    let mut places = Map::new();
    places.insert(
        current_alias.clone(),
        json!({
            "placeId": current_place_id,
            "name": current_name,
            "root": current_relative,
        }),
    );
    if !same_place {
        places.insert(
            alias.clone(),
            json!({ "placeId": place_id, "name": name, "root": requested_relative }),
        );
    }
    let mut order = Vec::new();
    if current_place_id > 0 {
        order.push(current_place_id);
    }
    if !same_place && place_id > 0 {
        order.push(place_id);
    }
    let manifest = json!({
        "version": 2,
        "gameId": bound_game_id.unwrap_or(game_id),
        "startPlace": current_alias,
        "placeOrder": order,
        "places": places,
    });
    let manifest_path = experience.join("renium.experience.json");
    let mut mapped = Default::default();
    run_migration(&moves, &roots, || {
        mapped = workflows::initialize_place_root(&current_root, &source_root, empty)?;
        if !same_place {
            mapped = workflows::initialize_place_root(&requested_root, Path::new("src"), false)?;
        }
        write(&manifest_path, &manifest)
    })?;
    if empty {
        let _ = fs::remove_dir(experience.join(&source_root));
    }
    let moved = moves
        .iter()
        .filter_map(|(source, _)| source.strip_prefix(experience).ok())
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .collect::<Vec<_>>();
    let mut result = json!({
        "alias": alias,
        "placeId": place_id,
        "root": if same_place { &current_relative } else { &requested_relative },
        "moved": {
            "alias": current_alias,
            "placeId": current_place_id,
            "root": current_relative,
            "files": moved,
        },
        "rebind": true,
    });
    if !mapped.is_empty() {
        result["mapped"] = json!(mapped);
    }
    if current_place_id == 0 && !same_place {
        result["note"] = json!(format!(
            "The game that was here is the place '{current_alias}', without an id: `rbx pn PLACE_ID {current_alias}` gives it its own"
        ));
    }
    Ok(result)
}

pub(super) fn add(context: &BoundContext, parameters: &Value) -> Result<Value> {
    let object = parameters.as_object().context("p must be an object")?;
    let place_id = object
        .get("placeId")
        .and_then(Value::as_i64)
        .context("place-add requires p.placeId")?;
    let game_id = object
        .get("gameId")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .or(published_id(context.game_id))
        .unwrap_or(0);
    let name = string(object, "name").context("place-add requires p.name")?;
    let requested_alias = string(object, "alias").unwrap_or_else(|| name.clone());
    let alias = normalize_alias(&requested_alias, place_id);
    let experience = Path::new(&context.experience);
    let manifest_path = experience.join("renium.experience.json");
    if !manifest_path.is_file() {
        return convert_single_place(context, object, place_id, game_id, name, alias);
    }
    let mut manifest = serde_json::from_slice::<Value>(&fs::read(&manifest_path)?)?;
    let manifest_game_id = manifest.get("gameId").and_then(Value::as_i64).unwrap_or(0);
    if manifest_game_id > 0 && game_id > 0 && manifest_game_id != game_id {
        bail!("Place gameId {game_id} does not match project gameId {manifest_game_id}");
    }
    let relative_root = string(object, "root").unwrap_or_else(|| format!("places/{alias}"));
    let (relative_root, place_root) = place_root(experience, &relative_root)?;
    let places = manifest
        .get_mut("places")
        .and_then(Value::as_object_mut)
        .context("Experience places must be an object")?;
    if let Some(place) = places.get(&alias) {
        match id_of(place) {
            Some(id) => {
                bail!("Alias '{alias}' is already used by place {id}; choose another with --alias")
            }
            None => bail!(
                "The place '{alias}' is here already, without an id: `rbx pn {place_id} {alias}` gives it this one, and --alias OTHER adds a new place"
            ),
        }
    }
    if let Some((configured, _)) = places
        .iter()
        .find(|(_, place)| id_of(place) == Some(place_id))
    {
        bail!("Place {place_id} is already configured as '{configured}'");
    }
    if places.values().any(|place| {
        place
            .get("root")
            .and_then(Value::as_str)
            .is_some_and(|root| root.replace('\\', "/") == relative_root)
    }) {
        bail!("Place root {relative_root} is already configured");
    }
    let root_existed = place_root.exists();
    let mapped = workflows::initialize_place_root(&place_root, Path::new("src"), false)?;
    places.insert(
        alias.clone(),
        json!({ "placeId": place_id, "name": name, "root": relative_root.clone() }),
    );
    let order = manifest
        .get_mut("placeOrder")
        .and_then(Value::as_array_mut)
        .context("Experience placeOrder must be an array")?;
    if place_id > 0 {
        order.push(json!(place_id));
    }
    manifest["version"] = json!(2);
    if manifest_game_id == 0 && game_id > 0 {
        manifest["gameId"] = json!(game_id);
    }
    if let Err(error) = write(&manifest_path, &manifest) {
        if !root_existed {
            fs::remove_dir_all(&place_root).with_context(|| {
                format!(
                    "Failed to write the experience manifest and remove {}",
                    place_root.display()
                )
            })?;
        }
        return Err(error);
    }
    let mut result =
        json!({ "alias": alias, "placeId": place_id, "root": relative_root, "rebind": true });
    if !mapped.is_empty() {
        result["mapped"] = json!(mapped);
    }
    Ok(result)
}

pub(super) fn rename(context: &BoundContext, parameters: &Value) -> Result<Value> {
    let object = parameters.as_object().context("p must be an object")?;
    let place_id = object
        .get("placeId")
        .and_then(Value::as_i64)
        .context("place-rename requires p.placeId")?;
    let requested = string(object, "alias").context("place-rename requires p.alias")?;
    let alias = normalize_alias(&requested, place_id);
    let (path, mut manifest) = read(context)?;
    let places = manifest
        .get_mut("places")
        .and_then(Value::as_object_mut)
        .context("Experience places must be an object")?;
    let current = places.iter().find_map(|(name, place)| {
        (place.get("placeId").and_then(Value::as_i64) == Some(place_id)).then(|| name.clone())
    });
    if current.as_ref() == Some(&alias) {
        return Ok(json!({ "alias": alias, "placeId": place_id, "rebind": false }));
    }
    if let Some(named) = places.get_mut(&alias) {
        if let Some(id) = id_of(named) {
            bail!("Alias '{alias}' is already used by place {id}; choose another");
        }
        named["placeId"] = json!(place_id);
        let mut result = json!({ "alias": alias, "placeId": place_id, "rebind": true });
        if let Some(current) = current {
            places[&current]["placeId"] = json!(0);
            result["note"] = json!(format!(
                "'{current}' had this id and has none now: `rbx pn PLACE_ID {current}` gives it another"
            ));
        } else if let Some(order) = manifest.get_mut("placeOrder").and_then(Value::as_array_mut) {
            order.push(json!(place_id));
        }
        write(&path, &manifest)?;
        return Ok(result);
    }
    let Some(current) = current else {
        let places = places.iter().map(|(name, place)| match id_of(place) {
            Some(id) => format!("{name} ({id})"),
            None => format!("{name} (no id)"),
        });
        bail!(
            "No place here has the id {place_id}: {}. `rbx pn {place_id} ALIAS` with a place that has no id gives it this one, and `rbx pa {place_id} NAME` adds a place",
            places.collect::<Vec<_>>().join(", ")
        );
    };
    let mut place = places
        .get(&current)
        .cloned()
        .context("Configured place disappeared")?;
    let old_root = place
        .get("root")
        .and_then(Value::as_str)
        .context("Place root is missing")?
        .to_string();
    let expected_old = format!("places/{current}");
    let renamed = if old_root.replace('\\', "/") == expected_old {
        let new_root = format!("places/{alias}");
        let source = Path::new(&context.experience).join(&old_root);
        let destination = Path::new(&context.experience).join(&new_root);
        if destination.exists() {
            bail!("Place root {} already exists", destination.display());
        }
        retry_denied(|| fs::rename(&source, &destination))
            .with_context(|| format!("Failed to rename {}", source.display()))?;
        place["root"] = Value::String(new_root);
        Some((source, destination))
    } else {
        None
    };
    places.remove(&current);
    places.insert(alias.clone(), place);
    if manifest.get("startPlace").and_then(Value::as_str) == Some(&current) {
        manifest["startPlace"] = Value::String(alias.clone());
    }
    for link in manifest
        .get_mut("sharedLinks")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if link.get("source").and_then(Value::as_str) == Some(&current) {
            link["source"] = Value::String(alias.clone());
        }
    }
    if let Err(error) = write(&path, &manifest) {
        if let Some((source, destination)) = renamed
            && let Err(rollback) = retry_denied(|| fs::rename(&destination, &source))
        {
            return Err(error.context(format!(
                "Failed to restore {} after the manifest write failed: {rollback}",
                source.display()
            )));
        }
        return Err(error);
    }
    Ok(json!({ "alias": alias, "placeId": place_id, "rebind": true }))
}

pub(super) fn reorder(context: &BoundContext, parameters: &Value) -> Result<Value> {
    let requested = parameters
        .get("order")
        .and_then(Value::as_array)
        .context("place-reorder requires p.order")?;
    let order = requested
        .iter()
        .map(|value| value.as_i64().context("p.order must contain place IDs"))
        .collect::<Result<Vec<_>>>()?;
    let (path, mut manifest) = read(context)?;
    let configured = manifest
        .get("places")
        .and_then(Value::as_object)
        .context("Experience places must be an object")?
        .values()
        .filter_map(|place| place.get("placeId").and_then(Value::as_i64))
        .filter(|id| *id > 0)
        .collect::<HashSet<_>>();
    let requested_set = order.iter().copied().collect::<HashSet<_>>();
    if order.len() != requested_set.len() || requested_set != configured {
        let mut ids = configured.iter().map(i64::to_string).collect::<Vec<_>>();
        ids.sort();
        bail!(
            "The order takes each published place id once: {}",
            ids.join(" ")
        );
    }
    manifest["placeOrder"] = serde_json::to_value(&order)?;
    write(&path, &manifest)?;
    Ok(json!({ "order": order, "rebind": true }))
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;

    #[test]
    fn a_place_takes_everything_its_project_names_along() {
        let root = crate::tests::support::temp_dir("place-migration");
        for (path, text) in [
            (
                "renium.project.jsonc",
                r#"{"schemaVersion":1,"tree":{"ReplicatedStorage":{"$path":"shared"}}}"#,
            ),
            ("default.project.json", "{}"),
            ("src/ServerScriptService/Main.server.luau", ""),
            ("shared/A.luau", ""),
            ("packages/Logger.luau", ""),
            ("ServerPackages/B.lua", ""),
            ("docs/notes.md", ""),
        ] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let link = |source: &str| {
            let manifest = json!({"version": 1, "broken": [], "links": [{
                "id": "logger",
                "source": {"type": "local", "path": source},
                "targets": [{"service": "ReplicatedStorage", "path": ["ReplicatedStorage", "Logger"]}],
            }]});
            fs::write(root.join("renium-link.json"), manifest.to_string()).unwrap();
        };
        let place = root.join("places/main");
        link("packages/Logger.luau");
        let moved = migration_paths(&root, &place, Path::new("src"))
            .unwrap()
            .into_iter()
            .map(|(from, _)| {
                let relative = from.strip_prefix(&root).unwrap();
                relative.to_string_lossy().replace('\\', "/")
            })
            .collect::<Vec<_>>();
        assert_eq!(
            moved,
            [
                "ServerPackages",
                "default.project.json",
                "packages/Logger.luau",
                "renium-link.json",
                "renium.project.jsonc",
                "shared",
                "src",
            ]
        );
        link("../Logger.luau");
        let refused = migration_paths(&root, &place, Path::new("src")).unwrap_err();
        assert!(
            refused
                .to_string()
                .starts_with("Link logger reads ../Logger.luau")
        );
    }

    fn context_of(root: &Path) -> BoundContext {
        BoundContext {
            id: 1,
            initialized: true,
            project: String::new(),
            root: root.to_string_lossy().into_owned(),
            experience: root.to_string_lossy().into_owned(),
            source: root.join("src").to_string_lossy().into_owned(),
            resource_lease: None,
            place_id: None,
            game_id: None,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint: String::new(),
        }
    }

    #[test]
    fn places_that_are_not_published_take_the_folders_made_for_them() {
        let root = crate::tests::support::temp_dir("place-new");
        workflows::initialize_place_root(&root, Path::new("src"), false).unwrap();
        for file in ["lobby/src/server", "arena/src/ServerScriptService"] {
            let folder = root.join("places").join(file);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("Main.server.luau"), "").unwrap();
        }
        let context = context_of(&root);
        let server = json!({"src/server": "ServerScriptService.Server"});
        for (name, mapped) in [("lobby", server), ("arena", Value::Null)] {
            let added = add(&context, &json!({"placeId": 0, "name": name})).unwrap();
            assert_eq!(added["mapped"], mapped, "{added}");
        }
        let (_, manifest) = read(&context).unwrap();
        let places = manifest["places"].as_object().unwrap();
        assert_eq!(places.keys().collect::<Vec<_>>(), ["arena", "lobby"]);
        assert!(!root.join("src").exists());
        let experience = crate::system::files::canonical_path(&root).unwrap();
        let context = context_of(&experience);
        let folders = ["", "places/arena", "places/lobby"].map(|folder| experience.join(folder));
        assert_eq!(
            projects(&context).iter().map(Path::new).collect::<Vec<_>>(),
            folders
        );
    }

    #[test]
    fn a_project_that_cannot_become_places_stays_as_it_was() {
        let root = crate::tests::support::temp_dir("place-refused");
        let files = [
            ("renium.project.jsonc", "{\n  \"schemaVersion\": 1\n}\n"),
            ("src/ServerScriptService/Main.server.luau", "return 1"),
            ("instances/Workspace.renium", "store"),
        ];
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        // The list of places is written last, when all have moved.
        fs::create_dir_all(root.join("renium.experience.json/taken")).unwrap();
        let context = context_of(&root);
        let refused = add(&context, &json!({"placeId": 7, "name": "lobby"}));
        assert!(refused.is_err(), "{refused:?}");
        for (path, text) in files {
            assert_eq!(fs::read_to_string(root.join(path)).unwrap(), text, "{path}");
        }
        assert_eq!(fs::read_dir(root.join("places")).unwrap().count(), 0);
        crate::system::files::retry_denied(|| {
            fs::remove_dir_all(root.join("renium.experience.json"))
        })
        .unwrap();
        let added = add(&context, &json!({"placeId": 7, "name": "lobby"})).unwrap();
        let place = root.join(added["moved"]["root"].as_str().unwrap());
        for (path, text) in files {
            let moved = place.join(path);
            assert_eq!(fs::read_to_string(moved).unwrap(), text, "{path}");
        }
    }

    #[test]
    fn a_place_is_renamed_while_another_program_reads_a_file_in_it() {
        let root = crate::tests::support::temp_dir("place-read");
        let script = root.join("places/main/src/A.luau");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, "return 1").unwrap();
        let places = json!({"main": {"placeId": 3, "root": "places/main"}});
        let manifest = json!({"gameId": 5, "placeOrder": [3], "places": places});
        fs::write(root.join("renium.experience.json"), manifest.to_string()).unwrap();
        let held = File::open(&script).unwrap();
        let reader = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(120));
            drop(held);
        });
        let renamed = rename(&context_of(&root), &json!({"placeId": 3, "alias": "lobby"}));
        reader.join().unwrap();
        renamed.unwrap();
        assert!(root.join("places/lobby/src/A.luau").exists());
        assert!(!script.exists());
    }

    #[test]
    fn renaming_gives_a_place_without_an_id_its_own() {
        let root = crate::tests::support::temp_dir("place-ids");
        let manifest = json!({"gameId": 5, "placeOrder": [1], "places": {
            "lobby": {"placeId": 1, "root": "lobby"},
            "main": {"placeId": 0, "root": "main"},
        }});
        let context = context_of(&root);
        let path = root.join("renium.experience.json");
        let single = rename(&context, &json!({"placeId": 3, "alias": "main"}));
        let single = single.unwrap_err().to_string();
        assert!(single.contains("`rbx pa PLACE_ID NAME` adds"), "{single}");
        write(&path, &manifest).unwrap();
        for (id, alias, ids) in [
            (3, "other", Err("lobby (1), main (no id)")),
            (3, "lobby", Err("already used by place 1")),
            (2, "main", Ok([1, 2])),
            (1, "hub", Ok([1, 2])),
        ] {
            let renamed = rename(&context, &json!({"placeId": id, "alias": alias}));
            match ids {
                Ok(ids) => {
                    renamed.unwrap();
                    let (_, written) = read(&context).unwrap();
                    assert_eq!(written["placeOrder"], json!(ids));
                    assert_eq!(written["places"][alias]["placeId"], json!(id));
                }
                Err(says) => {
                    let error = renamed.unwrap_err().to_string();
                    assert!(error.contains(says), "{error}");
                }
            }
        }
    }
}
