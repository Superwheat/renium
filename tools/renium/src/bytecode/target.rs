//! How a store command is told its target. Every command takes the same
//! words, `SERVICE PATH` or `SERVICE.PATH`, and finds the instance they name
//! here. A name in a path may hold any character, a dot or a slash as well,
//! and `Name[2]` is the second of the siblings with that name.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use rayon::prelude::*;

use super::explorer::{display_path, path_of_names};
use super::query::prefer_shallowest;
use super::{
    high_level_path_ordinals, parse_bracket_path_segments, place_names, project_knows_service,
};
use crate::app::mcp::checks::quoted;
use crate::automation::tools::has_script_extension;
use crate::cli::{
    BytecodeFileArgs, BytecodeInstanceSelectorArgs, BytecodeParentArgs, ProjectInstanceArgs,
    ProjectSourceArgs,
};
use crate::editor::paths::{StorePaths, infer_source_script, path_ordinals_match};
use crate::project::commands::load_structural_project;
use crate::project::config;
use crate::project::experience::project_path;
use crate::project::storage::{mapped_stores, names_above};
use crate::roblox::services::DEFAULT_SYNC_SERVICES;
use crate::settings::bytecode::SettingsBytecode;
use crate::system::files::SERVICE_SETTINGS_FILE_NAME;

pub(crate) const SEPARATORS: [char; 3] = ['.', '/', '\\'];
pub(crate) const LISTED: usize = 8;
const ONE_TARGET: &str =
    "Give the target once: after the service, or with one of -i, -x, --path, -n and -c";

/// The service a path starts with, dotted or a JSON array.
pub(crate) fn leading_service(path: &str, known: impl Fn(&str) -> bool) -> Option<&str> {
    let path = path.strip_prefix("game.").unwrap_or(path);
    let head = match path.strip_prefix('[') {
        Some(names) => names.split([',', ']']).next()?.trim().trim_matches('"'),
        None => path.split(SEPARATORS).next()?,
    };
    known(head).then_some(head)
}

/// The path that a file or folder of the project has as an instance, by where
/// it lies and its name alone (`src/Workspace/Shop.server.luau`, `Shop.luau`),
/// the service for a store; none for any other text, such as a query.
pub(crate) fn path_of_file(project_root: &Path, typed: &str) -> Option<String> {
    let is_script = has_script_extension(Path::new(typed));
    let is_query = typed.contains(['=', '<', '>', '*']);
    if is_query || !is_script && !typed.contains(['/', '\\']) {
        return None;
    }
    let loaded = load_structural_project(None, project_root).ok();
    let staged = loaded.as_ref().and_then(|loaded| {
        let file = loaded.root.join(project_path(&loaded.root, typed));
        config::project_source_to_staged_relatives(loaded, &file).ok()
    });
    let mut names = match staged.as_deref() {
        Some([staged]) => (staged.iter())
            .map(|name| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        _ if is_script => {
            let names = typed.split(['/', '\\']).collect::<Vec<_>>();
            // The folders above its service are not part of its path.
            let service = (names.iter()).position(|name| DEFAULT_SYNC_SERVICES.contains(name));
            let names = names[service.unwrap_or_default()..].iter();
            names.map(ToString::to_string).collect()
        }
        _ => return None,
    };
    let naming = (loaded.as_ref()).map(|loaded| config::project_script_naming(&loaded.project));
    let naming = naming.unwrap_or_default();
    if let Some((_, name, _)) = infer_source_script(names.last()?, &naming) {
        names.pop();
        names.extend(name);
    }
    names.pop_if(|name| name == SERVICE_SETTINGS_FILE_NAME);
    (!names.is_empty()).then(|| display_path(&names, None))
}

/// The service that a path starts with in any letter case.
pub(crate) fn service_in_any_case(path: &str) -> Option<&'static str> {
    let path = path.strip_prefix("game.").unwrap_or(path);
    let head = path.split(SEPARATORS).next().unwrap_or_default();
    let mut services = DEFAULT_SYNC_SERVICES.iter().copied();
    services.find(|name| name.eq_ignore_ascii_case(head))
}

/// Gives the service a path starts with the letter case Roblox has for it.
pub(crate) fn spell_service(path: &mut String) {
    if let Some(service) = service_in_any_case(path) {
        let start = path.strip_prefix("game.").map_or(0, |_| "game.".len());
        path.replace_range(start..start + service.len(), service);
    }
}

/// The service and the targets in it that the words of a command name.
/// Further words after `SERVICE.PATH` lie below it, unless one of them names
/// its service too or the path is a JSON array.
pub(crate) fn place_words(
    words: impl IntoIterator<Item = String>,
    known: impl Fn(&str) -> bool,
) -> (Option<String>, Vec<String>) {
    let mut words = words.into_iter();
    let Some(first) = words.next() else {
        return (None, Vec::new());
    };
    let first = first.trim();
    let first = first.strip_prefix("game.").unwrap_or(first);
    let mut targets = words.collect::<Vec<_>>();
    let service = leading_service(first, &known).unwrap_or(first).to_string();
    if service != first {
        if targets.is_empty()
            || first.starts_with('[')
            || targets
                .iter()
                .any(|word| leading_service(word, &known).is_some())
        {
            targets.insert(0, first.to_string());
        } else {
            for word in &mut targets {
                *word = format!("{first}.{word}");
            }
        }
    }
    (Some(service), targets)
}

pub(crate) fn known_here(name: &str) -> bool {
    project_knows_service(Path::new("."), Path::new("src"), name)
}

/// The folders below a service that the project maps to a source of their own,
/// by the names from the service down, each with its store.
#[derive(Default)]
pub(crate) struct MappedStores(Vec<(Vec<String>, PathBuf)>);

impl MappedStores {
    pub(crate) fn of(project_root: &Path) -> Self {
        let explicit = crate::app::context::project_override();
        let loaded = config::try_load_project(explicit.as_deref(), Some(project_root));
        let loaded = loaded.ok().flatten();
        Self(loaded.map_or_else(Vec::new, |loaded| mapped_stores(&loaded.root)))
    }

    /// The store that holds what lies at `path` in `service`, and the path
    /// there. None where the store of the service holds it.
    pub(crate) fn place(&self, service: Option<&str>, path: &str) -> Option<(PathBuf, String)> {
        let holds = |(target, store): &(Vec<String>, PathBuf)| {
            let (folder, above) = target.split_last()?;
            if service.is_some_and(|service| above.first().is_some_and(|name| name != service)) {
                return None;
            }
            let mut route = Route::of(path);
            for (depth, name) in above.iter().enumerate() {
                route = match route.below(name) {
                    Some(below) => below?,
                    None if depth == 0 && service == Some(name) => route,
                    None => return None,
                };
            }
            route.below(folder)?;
            let path = match route {
                Route::Text(text) => text.to_string(),
                Route::Names(names) => serde_json::json!(names).to_string(),
            };
            Some((target.len(), (store.clone(), path)))
        };
        let found = self.0.iter().filter_map(holds);
        found
            .max_by_key(|(depth, _)| *depth)
            .map(|(_, found)| found)
    }
}

fn names_a_store(input: &BytecodeFileArgs, service: Option<&str>) -> bool {
    let first = input.service_or_file.as_deref();
    first.is_some_and(super::bytecode_input_looks_like_settings_file)
        || input.settings_file.is_some()
        || given(service).is_some()
}

/// The targets the words of a command that reads name, in the project as it
/// is built. The store stays in `input`; with `-f` or `-s` the first word is a
/// target too. With `each`, every word is a target that may name an instance
/// as `place_names` reads it.
fn place_read_words(
    input: &mut BytecodeFileArgs,
    service: Option<&str>,
    words: impl IntoIterator<Item = String>,
    each: bool,
) -> Result<Vec<String>> {
    let first = input.service_or_file.as_deref();
    if first.is_some_and(super::bytecode_input_looks_like_settings_file) {
        return Ok(words.into_iter().collect());
    }
    let named = names_a_store(input, service);
    let all = input.service_or_file.take().into_iter().chain(words);
    let mut all = all.collect::<Vec<_>>();
    if named {
        return Ok(all);
    }
    place_names(&ProjectSourceArgs::current(), &mut all, each)?;
    let (service, targets) = place_words(all, known_here);
    input.service_or_file = service;
    Ok(targets)
}

/// `place_read_words` for a command that reads one target.
pub(crate) fn place_read_target(
    input: &mut BytecodeFileArgs,
    service: Option<&str>,
    target: &mut Option<String>,
) -> Result<()> {
    *target = only(place_read_words(input, service, target.take(), false)?)?;
    Ok(())
}

/// `place_read_words` for a command that changes the store its targets are in,
/// which is the one of the folder they lie in where the project maps it.
pub(crate) fn place_store_words(
    input: &mut BytecodeFileArgs,
    service: Option<&str>,
    words: impl IntoIterator<Item = String>,
    each: bool,
) -> Result<Vec<String>> {
    let named = names_a_store(input, service);
    let targets = place_read_words(input, service, words, each)?;
    if named {
        return Ok(targets);
    }
    let mapped = MappedStores::of(Path::new("."));
    let placed = (targets.iter())
        .map(|target| mapped.place(input.service_or_file.as_deref(), target))
        .collect::<Option<Vec<_>>>()
        .filter(|placed| {
            !placed.is_empty() && placed.windows(2).all(|pair| pair[0].0 == pair[1].0)
        });
    let Some(placed) = placed else {
        return Ok(targets);
    };
    let (mut stores, targets) = placed.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
    input.service_or_file = None;
    input.settings_file = stores.pop();
    Ok(targets)
}

/// `place_store_words` for a command that takes one target.
pub(crate) fn place_store_target(
    input: &mut BytecodeFileArgs,
    service: Option<&str>,
    target: &mut Option<String>,
) -> Result<()> {
    *target = only(place_store_words(input, service, target.take(), false)?)?;
    Ok(())
}

/// `place_store_target` for the parent of `ba` and `bim`, whose `-I` names the
/// service too where no word does.
pub(crate) fn place_store_parent(
    input: &mut BytecodeFileArgs,
    service: Option<&str>,
    parent: &mut BytecodeParentArgs,
) -> Result<()> {
    if input.service_or_file.is_none() && input.settings_file.is_none() && given(service).is_none()
    {
        parent.parent = (parent.parent.take()).or_else(|| parent.parent_settings_id.take());
    }
    place_store_target(input, service, &mut parent.parent)
}

fn only(mut targets: Vec<String>) -> Result<Option<String>> {
    let target = targets.pop();
    if !targets.is_empty() {
        bail!(ONE_TARGET);
    }
    Ok(target)
}

/// The targets that the words of a command name in the project, `more` after
/// the first two, and with `takes_last` the word that `rn` and `cp` (the name)
/// and `mv` (the parent) take after them. With `each`, every word may name an
/// instance as `place_names` reads it.
pub(crate) fn place_project_words(
    args: &mut ProjectInstanceArgs,
    more: Vec<String>,
    takes_last: bool,
    each: bool,
) -> Result<(Vec<String>, Option<String>)> {
    let known = |name: &str| project_knows_service(&args.project_root, Path::new("src"), name);
    let whole = args.settings_id.is_some()
        || leading_service(&args.service, known).is_none_or(|service| service != args.service);
    let mut words = args
        .target
        .take()
        .into_iter()
        .chain(more)
        .collect::<Vec<_>>();
    let last = match takes_last && words.len() > usize::from(!whole) {
        true => words.pop(),
        false => None,
    };
    words.insert(0, std::mem::take(&mut args.service));
    place_names(&ProjectSourceArgs::at(&args.project_root), &mut words, each)?;
    let (service, targets) = place_words(words, known);
    args.service = service.unwrap_or_default();
    Ok((targets, last))
}

/// `place_project_words` for a command that takes one target. `last` is the
/// word after it.
pub(crate) fn place_project_target(
    args: &mut ProjectInstanceArgs,
    last: Option<&mut Option<String>>,
) -> Result<()> {
    let takes_last = last.is_some();
    let mut none = None;
    let last = last.unwrap_or(&mut none);
    let more = last.take().into_iter().collect();
    let (targets, word) = place_project_words(args, more, takes_last, false)?;
    *last = word;
    args.target = only(targets)?;
    Ok(())
}

/// Places the words of a project command that takes a parent.
pub(crate) fn place_parent_words(
    service: &mut String,
    parent: &mut Option<String>,
    project_root: &Path,
) -> Result<()> {
    let known = |name: &str| project_knows_service(project_root, Path::new("src"), name);
    let words = std::iter::once(std::mem::take(service)).chain(parent.take());
    let mut words = words.collect::<Vec<_>>();
    place_names(&ProjectSourceArgs::at(project_root), &mut words, false)?;
    let (placed, targets) = place_words(words, known);
    *service = placed.unwrap_or_default();
    *parent = only(targets)?;
    Ok(())
}

/// Which instance a name means that several have.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Shared {
    /// For a read the one nearest its service, when no other is as near.
    Nearest,
    /// None for an edit, which changes only what it was told.
    Refused,
}

/// What a command says about one instance of a store.
#[derive(Clone, Default)]
pub(crate) struct Target<'a> {
    pub(crate) path: Option<&'a str>,
    /// A settings ID, or a path.
    pub(crate) id: Option<&'a str>,
    pub(crate) index: Option<usize>,
    pub(crate) name: Option<&'a str>,
    pub(crate) class_name: Option<&'a str>,
    /// One number for each name of the path, for siblings that share one.
    pub(crate) ordinals: Vec<usize>,
}

fn given(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

impl<'a> Target<'a> {
    pub(crate) fn path(path: &'a str) -> Self {
        Self {
            path: Some(path),
            ..Self::default()
        }
    }

    pub(crate) fn id(id: &'a str) -> Self {
        Self {
            id: Some(id),
            ..Self::default()
        }
    }

    pub(crate) fn of_project(args: &'a ProjectInstanceArgs) -> Self {
        Self {
            path: given(args.target.as_deref()),
            id: given(args.settings_id.as_deref()),
            ..Self::default()
        }
    }

    pub(crate) fn of(selector: &'a BytecodeInstanceSelectorArgs) -> Result<Self> {
        let path = given(selector.path_segments_json.as_deref());
        // A dot stands for the service itself, as if none were given.
        let target = given(selector.target.as_deref()).filter(|target| *target != ".");
        if path.is_some() && target.is_some() {
            bail!(ONE_TARGET);
        }
        Ok(Self {
            path: target.or(path),
            id: given(selector.settings_id.as_deref()),
            index: selector.index,
            name: given(selector.name.as_deref()),
            class_name: given(selector.class_name.as_deref()),
            ordinals: high_level_path_ordinals(Some(&selector.path_ordinals_json))?,
        })
    }

    pub(crate) fn is_given(&self) -> bool {
        self.ways() > 0
    }

    fn ways(&self) -> usize {
        usize::from(self.path.is_some())
            + usize::from(self.id.is_some())
            + usize::from(self.index.is_some())
            + usize::from(self.name.is_some() || self.class_name.is_some())
    }

    /// Every instance it names, several where siblings or instances in
    /// different places share the name. A path that leads nowhere as it is
    /// typed may start anywhere and be in any letter case.
    pub(crate) fn matches(
        &self,
        document: &SettingsBytecode,
        shared: Shared,
    ) -> Result<Vec<usize>> {
        if self.ways() > 1 {
            bail!(ONE_TARGET);
        }
        let all = || document.instances.iter().enumerate();
        if let Some(index) = self.index {
            return Ok(Vec::from_iter(
                (index < document.instances.len()).then_some(index),
            ));
        }
        if let Some(id) = self.id
            && let Some((index, _)) = all().find(|(_, instance)| instance.settings_id == id)
        {
            return Ok(vec![index]);
        }
        if let Some(path) = self.path.or(self.id) {
            let route = Route::of(path);
            let last = match shared {
                Shared::Nearest => Start::Name,
                Shared::Refused => Start::BelowService,
            };
            let found = at_path(document, &route, &self.ordinals, (last, false));
            if !found.is_empty() {
                return Ok(found);
            }
            let numbered = (shared == Shared::Nearest)
                .then(|| numbered_sibling(document, path))
                .flatten();
            return Ok(match numbered {
                Some(index) => vec![index],
                None => anywhere(document, &route, &self.ordinals, shared).1,
            });
        }
        let found = all()
            .filter(|(_, instance)| {
                self.name.is_none_or(|name| instance.name == name)
                    && self
                        .class_name
                        .is_none_or(|class_name| instance.class_name == class_name)
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        Ok(match self.class_name {
            None if shared == Shared::Nearest => prefer_shallowest(document, &found),
            _ => found,
        })
    }

    /// Whether the instance found has the name or the path below the service
    /// that was typed, or another way to name it was used.
    pub(crate) fn is_as_typed(&self, document: &SettingsBytecode, found: usize) -> bool {
        let Some(path) = self.path.or(self.id) else {
            return true;
        };
        let route = Route::of(path);
        self.id == Some(document.instances[found].settings_id.as_str())
            || (route.leads_to(document, found, false))
                .is_some_and(|(start, _)| start <= Start::Name)
    }

    /// The one instance it names in the store at `store`.
    pub(crate) fn find(&self, document: &SettingsBytecode, store: &Path) -> Result<usize> {
        self.find_one(document, store, Shared::Refused)
    }

    fn find_one(&self, document: &SettingsBytecode, store: &Path, shared: Shared) -> Result<usize> {
        if !self.is_given() {
            let service = super::query::document_root_service_name(document);
            bail!("Say which instance: its path after the service, as in {service}.Folder.Name");
        }
        let found = self.matches(document, shared)?;
        match found[..] {
            [index] if !self.stands_for_declared(document, store, index) => Ok(index),
            [] | [_] => Err(self.missing(document, store)),
            _ => Err(self.ambiguous(document, store, &found)),
        }
    }

    /// Whether the instance found for a bare name lies deeper in the store
    /// than the one of that name that the project file defines.
    pub(crate) fn stands_for_declared(
        &self,
        document: &SettingsBytecode,
        store: &Path,
        found: usize,
    ) -> bool {
        let name = self.path.or(self.id);
        name.is_some_and(|name| {
            document.instances[found].name == name
                && (document.instances[found].parent_index)
                    .is_some_and(|parent| Some(parent) != root(document))
                && Declared::of(
                    store,
                    super::query::document_root_service_name(document),
                    name,
                )
                .is_some_and(|declared| !declared.below)
        })
    }

    /// `find`, and the service where nothing is named.
    pub(crate) fn find_or_service(
        &self,
        document: &SettingsBytecode,
        store: &Path,
    ) -> Result<usize> {
        self.find_one_or_service(document, store, Shared::Refused)
    }

    pub(crate) fn find_one_or_service(
        &self,
        document: &SettingsBytecode,
        store: &Path,
        shared: Shared,
    ) -> Result<usize> {
        match self.is_given() {
            true => self.find_one(document, store, shared),
            false => root(document).context("The store has no service"),
        }
    }

    /// `find_or_service` for a parent.
    pub(crate) fn find_as_parent(
        &self,
        document: &SettingsBytecode,
        store: &Path,
    ) -> Result<usize> {
        self.find_or_service(document, store)
            .map_err(|error| self.with_creation(document, store, error))
    }

    /// The error of a parent the store lacks, with the command that makes it.
    pub(crate) fn with_creation(
        &self,
        document: &SettingsBytecode,
        store: &Path,
        error: anyhow::Error,
    ) -> anyhow::Error {
        match self.creation(document, store) {
            Some(creation) => anyhow!("{error}, and {creation}"),
            None => error,
        }
    }

    /// Where the folders go that a path to a parent lacks, and their names;
    /// None for a path that is likely misspelled or leads to no folder.
    pub(crate) fn new_place(
        &self,
        document: &SettingsBytecode,
        store: &Path,
    ) -> Option<(usize, Vec<String>)> {
        self.creation(document, store)?;
        let path = self.path.or(self.id)?;
        let named = Target::id(path).matches(document, Shared::Refused).ok()?;
        let (parents, _, rest) = way_down(document, path, false);
        let near = closest(document, &parents, path, &rest.text());
        let is_misspelled =
            near.is_some_and(|((distance, place, _), _)| distance < 4 && place == 0);
        let (parent, rest) = last_on_the_way(document, path, false).ok()?;
        let names = rest.names();
        // A bare name that nothing has is likelier a wrong name or id.
        let is_placed = Some(parent) != root(document)
            || Route::of(path)
                .below(&document.instances[parent].name)
                .is_some();
        let is_open = is_placed
            && document.instances[parent].class_name != "StarterGui"
            && !names.iter().any(|name| split_number(name).is_some());
        (is_open && named.is_empty() && !is_misspelled).then_some((parent, names))
    }

    /// Whether a path the store lacks names something new directly below what
    /// it has, close to no name there.
    pub(crate) fn is_unlike_any(&self, document: &SettingsBytecode) -> bool {
        self.path.is_some_and(|path| {
            let (parents, front, rest) = way_down(document, path, false);
            let names = rest.names();
            let is_child = !front.is_empty() && parents.len() == 1 && names.len() == 1;
            is_child
                && split_number(&names[0]).is_none()
                && closest(document, &parents, path, &names[0]).is_none()
        })
    }

    /// The command that makes the first instance on the way to a path that
    /// the store lacks.
    fn creation(&self, document: &SettingsBytecode, store: &Path) -> Option<String> {
        let path = self
            .path
            .or(self.id)
            .filter(|path| !path.contains([':', '[']))?;
        let service = super::query::document_root_service_name(document);
        let other = leading_service(path, |name| DEFAULT_SYNC_SERVICES.contains(&name));
        let named = || {
            !anywhere(document, &Route::of(path), &[], Shared::Refused)
                .1
                .is_empty()
        };
        if other.is_some_and(|other| other != service)
            || named()
            || Declared::anywhere(store, service, path).is_some()
        {
            return None;
        }
        let (parent, rest) = last_on_the_way(document, path, false).ok()?;
        let name = rest.names().into_iter().next()?;
        let parent = quoted(&place_text(document, store, parent));
        Some(format!(
            "`rbx ba {parent} -n {} -c Folder` makes a folder of that name",
            quoted(&name)
        ))
    }

    fn typed(&self) -> String {
        let name = self.path.or(self.id).or(self.name).or(self.class_name);
        name.map_or_else(
            || format!("-x {}", self.index.unwrap_or_default()),
            str::to_string,
        )
    }

    pub(crate) fn ambiguous(
        &self,
        document: &SettingsBytecode,
        store: &Path,
        found: &[usize],
    ) -> anyhow::Error {
        let listed = listed(document, store, found);
        shared_name(&self.typed(), found.len(), &listed)
    }

    pub(crate) fn missing(&self, document: &SettingsBytecode, store: &Path) -> anyhow::Error {
        let mut typed = self.typed();
        let Some(root) = root(document) else {
            return anyhow!("{typed} is not in {}, which is empty", store.display());
        };
        let service = document.instances[root].name.as_str();
        let place = place_text(document, store, root);
        let Some(path) = self.path.or(self.id).or(self.name) else {
            return anyhow!("{typed} is not in {place}");
        };
        if Route::of(path).below(service).is_some() && !path.starts_with('[') {
            typed.insert_str(0, &place[..place.len() - service.len()]);
        }
        if let Some(declared) = Declared::anywhere(store, service, path) {
            return declared.refusal(&typed, &place);
        }
        let other = leading_service(path, |name| DEFAULT_SYNC_SERVICES.contains(&name));
        if let Some(other) = other
            && other != service
            && at_path(document, &Route::of(other), &[], (Start::Name, false)).is_empty()
        {
            return anyhow!(
                "{typed} is in {other}, and this command was given {service}; start with {other}"
            );
        }
        let unnumbered = split_number(path).map_or(path, |(name, _)| name);
        let found = at_path(document, &Route::of(unnumbered), &[], (Start::Name, false));
        if let Some(first) = found.first().filter(|_| unnumbered != path) {
            let name = &document.instances[*first].name;
            let count = match found.len() {
                1 => "one is".to_string(),
                count => format!("{count} are"),
            };
            return anyhow!(
                "{typed}: only {count} named {name}, {}",
                listed(document, store, &found)
            );
        }
        let (parents, front, rest) = way_down(document, path, false);
        let rest = rest.text();
        let parent = parents[0];
        let first = rest.split('.').next().unwrap_or_default();
        if super::is_property(&document.instances[parent], first) {
            if parents.len() > 1 {
                return Target::path(&front).ambiguous(document, store, &parents);
            }
            let owner = quoted(&place_text(document, store, parent));
            return anyhow!(
                "{typed} is no instance but a property of the {}: `rbx bg {owner} {rest}` reads it, `rbx bs {owner} {rest}=VALUE` sets it",
                document.instances[parent].class_name
            );
        }
        let mut answer = match parent == root || parents.len() > 1 {
            true => format!("{typed} is not in {place}"),
            false => format!(
                "{typed} is not in {place}: {} has no {rest}",
                place_text(document, store, parent)
            ),
        };
        if let Some((_, closest)) = closest(document, &parents, path, &rest) {
            answer += &format!("; the closest is {}", place_text(document, store, closest));
        }
        let above = names_above(store).into_iter().next();
        let service = above.as_deref().unwrap_or(service);
        anyhow!("{answer}. `rbx pl -s {service}` pulls what only Studio has")
    }
}

/// The parent that `ba` and `bim` put a new instance under, the service where
/// none is named. An empty store has none.
pub(crate) fn find_parent(
    args: &BytecodeParentArgs,
    document: &SettingsBytecode,
    store: &Path,
) -> Result<Option<usize>> {
    let target = Target {
        path: given(args.parent.as_deref()),
        id: given(args.parent_settings_id.as_deref()),
        index: args.parent_index,
        name: given(args.parent_name.as_deref()),
        class_name: given(args.parent_class_name.as_deref()),
        ordinals: Vec::new(),
    };
    if args.no_parent {
        if target.is_given() {
            bail!("--no-parent cannot be combined with a parent");
        }
        return Ok(root(document));
    }
    target.find_as_parent(document, store).map(Some)
}

/// The refusal of a name that `count` instances have.
pub(crate) fn shared_name(typed: &str, count: usize, listed: &str) -> anyhow::Error {
    anyhow!("{typed} names {count} instances: {listed}. Give one of these paths")
}

fn root(document: &SettingsBytecode) -> Option<usize> {
    let mut instances = document.instances.iter();
    instances.position(|instance| instance.parent_index.is_none())
}

/// A path as it was typed: one text, whose names end where the names of the
/// store do, or the names of a JSON array.
pub(crate) enum Route<'a> {
    Text(&'a str),
    Names(Vec<String>),
}

fn unnumbered(name: &str) -> &str {
    name.trim_end_matches(|character: char| character.is_ascii_digit())
}

/// Whether `name` comes after `previous` in a run of numbered names, as
/// `Wall10` after `Wall9` and `Wall02` after `Wall01`.
pub(crate) fn follows_in_run(name: &str, previous: &str) -> bool {
    let stem = unnumbered(name);
    if stem != unnumbered(previous) {
        return false;
    }
    let digits = [previous, name].map(|name| &name[stem.len()..]);
    let numbers = digits.map(|digits| digits.parse::<u64>().ok());
    let padded = digits.iter().any(|digits| digits.starts_with('0'));
    matches!(numbers, [Some(before), Some(number)] if before.checked_add(1) == Some(number))
        && (!padded || digits[0].len() == digits[1].len())
}

/// A run of numbered names as one: `Wall1-8`.
pub(crate) fn run_name(first: &str, last: &str) -> String {
    format!("{first}-{}", &last[unnumbered(last).len()..])
}

/// `Name[2]` as the name, which may be empty, and the number.
pub(crate) fn split_number(text: &str) -> Option<(&str, usize)> {
    let (name, digits) = text.strip_suffix(']')?.rsplit_once('[')?;
    let number = digits.parse::<usize>().ok()?;
    (number > 0).then_some((name, number))
}

/// The names of a path as Studio prints it, with a backslash before a dot or a
/// bracket that is part of a name.
fn escaped_names(path: &str) -> Vec<String> {
    let mut names = vec![String::new()];
    let mut marks = path.chars();
    while let Some(mark) = marks.next() {
        let read = match mark {
            '.' => {
                names.push(String::new());
                continue;
            }
            '\\' => marks.next(),
            mark => Some(mark),
        };
        if let Some(name) = names.last_mut() {
            name.extend(read);
        }
    }
    names
}

impl<'a> Route<'a> {
    pub(crate) fn of(path: &'a str) -> Self {
        if ["\\.", "\\[", "\\]"].iter().any(|mark| path.contains(mark)) {
            return Self::Names(escaped_names(path));
        }
        // A shell takes the quotes out of a JSON array.
        let bare = path.starts_with('[') && path.ends_with(']') && path.contains(',');
        match serde_json::from_str(path) {
            Ok(names) => Self::Names(names),
            Err(_) if bare => {
                parse_bracket_path_segments(path).map_or(Self::Text(path), Self::Names)
            }
            Err(_) => Self::Text(path),
        }
    }

    /// Its names, each separator in a text ending one.
    pub(crate) fn names(self) -> Vec<String> {
        match self {
            Self::Text(text) => text.split(SEPARATORS).map(str::to_string).collect(),
            Self::Names(names) => names,
        }
    }

    fn text(self) -> String {
        match self {
            Self::Text(text) => text.to_string(),
            Self::Names(names) => names.join("."),
        }
    }

    /// What is left of it below `service`, which it may start with: `None`
    /// where it does not, and no path where it is the service.
    pub(crate) fn below(&self, service: &str) -> Option<Option<Self>> {
        match self {
            Self::Text(text) => {
                let path = text.strip_prefix("game.").unwrap_or(text);
                let rest = path.strip_prefix(service)?;
                let below = rest.strip_prefix(SEPARATORS).map(Self::Text);
                (rest.is_empty() || below.is_some()).then_some(below)
            }
            Self::Names(names) => {
                let names = names.strip_prefix(&["game".to_string()]).unwrap_or(names);
                let (first, rest) = names.split_first()?;
                let rest = (!rest.is_empty()).then(|| Self::Names(rest.to_vec()));
                (first == service).then_some(rest)
            }
        }
    }

    /// The ways to end it one or more names earlier, the longest first, each
    /// with the names left out.
    pub(crate) fn shortened(&self) -> Vec<(Self, Self)> {
        match self {
            Self::Text(text) => text
                .rmatch_indices(SEPARATORS)
                .map(|(at, _)| (Self::Text(&text[..at]), Self::Text(&text[at + 1..])))
                .collect(),
            Self::Names(names) => (1..names.len())
                .rev()
                .map(|at| (names[..at].to_vec(), names[at..].to_vec()))
                .map(|(kept, rest)| (Self::Names(kept), Self::Names(rest)))
                .collect(),
        }
    }

    fn end(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Names(names) => names.len(),
        }
    }

    /// Where the path above `name` ends, and the number written behind the
    /// name, when the path up to `end` ends with it.
    fn above(&self, end: usize, name: &str, any_case: bool) -> Option<(usize, Option<usize>)> {
        let text = match self {
            Self::Names(names) => names[..end].last()?,
            Self::Text(text) => &text[..end],
        };
        let before = |text: &str| {
            let at = text.len().checked_sub(name.len())?;
            let same = match any_case {
                true => text.get(at..)?.eq_ignore_ascii_case(name),
                false => text.ends_with(name),
            };
            same.then_some(at)
        };
        // An empty name ends every text, also one that ends in its number.
        let starts = |at: &usize| *at == 0 || text[..*at].ends_with(SEPARATORS);
        let (at, number) = match before(text).filter(starts) {
            Some(at) => (at, None),
            None => {
                let (named, number) = split_number(text)?;
                (before(named).filter(starts)?, Some(number))
            }
        };
        if let Self::Names(_) = self {
            return (at == 0).then_some((end - 1, number));
        }
        let above = text[..at].strip_suffix(SEPARATORS);
        Some((above.map_or(at, str::len), number))
    }

    /// The instance that the path starts below when it leads to `index`, and
    /// the number written behind each of its names. Where it goes on above the
    /// service, the service and where that part of it ends.
    fn way_up(
        &self,
        document: &SettingsBytecode,
        index: usize,
        any_case: bool,
    ) -> Option<(usize, usize, Vec<Option<usize>>)> {
        let mut end = self.end();
        let mut at = index;
        let mut numbers = Vec::new();
        while let Some(parent) = document.instances[at].parent_index {
            let (above, number) = self.above(end, &document.instances[at].name, any_case)?;
            numbers.push(number);
            end = above;
            at = parent;
            if end == 0 {
                break;
            }
        }
        numbers.reverse();
        Some((at, end, numbers))
    }

    /// Where the path starts when it leads to `index`, and the number written
    /// behind each of its names.
    fn leads_to(
        &self,
        document: &SettingsBytecode,
        index: usize,
        any_case: bool,
    ) -> Option<(Start, Vec<Option<usize>>)> {
        let (at, end, numbers) = self.way_up(document, index, any_case)?;
        if end == 0 && at != index {
            let start = match numbers.len() {
                _ if document.instances[at].parent_index.is_none() => Start::BelowService,
                1 => Start::Name,
                _ => Start::Anywhere,
            };
            return Some((start, numbers));
        }
        let (above, _) = self.above(end, &document.instances[at].name, any_case)?;
        let game = || self.above(above, "game", any_case);
        let whole = above == 0 || game().is_some_and(|(end, _)| end == 0);
        whole.then_some((Start::Service, numbers))
    }
}

/// Where a path that leads somewhere starts, the likeliest first.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Start {
    Service,
    BelowService,
    /// It is the name of one instance, wherever that is.
    Name,
    Anywhere,
}

type Numbered = (usize, Vec<Option<usize>>);

/// What `found` says of the instances of a store, in their order.
fn of_each<T: Send>(
    document: &SettingsBytecode,
    found: impl Fn(usize) -> Option<T> + Send + Sync,
) -> Vec<T> {
    const AT_ONCE: usize = 8192;
    let rows = 0..document.instances.len();
    match rows.len() {
        ..=AT_ONCE => rows.filter_map(found).collect(),
        _ => {
            let rows = rows.into_par_iter().with_min_len(AT_ONCE);
            rows.filter_map(found).collect()
        }
    }
}

/// The instances a path leads to from its likeliest start, each with the
/// numbers written behind its names. Where a shared name is refused, every
/// start below the service is as good as another.
fn led_to(
    document: &SettingsBytecode,
    route: &Route<'_>,
    any_case: bool,
    shared: Shared,
) -> (Start, Vec<Numbered>) {
    let led = of_each(document, |index| {
        let (from, numbers) = route.leads_to(document, index, any_case)?;
        let from = match shared {
            Shared::Refused if from != Start::Service => Start::Anywhere,
            _ => from,
        };
        Some((from, (index, numbers)))
    });
    let start = led.iter().map(|(from, _)| *from).min();
    let start = start.unwrap_or(Start::Anywhere);
    let found = led.into_iter().filter(|(from, _)| *from == start);
    (start, found.map(|(_, found)| found).collect())
}

/// The instances a path leads to where it starts no later than `last`.
pub(crate) fn at_path(
    document: &SettingsBytecode,
    route: &Route<'_>,
    ordinals: &[usize],
    (last, any_case): (Start, bool),
) -> Vec<usize> {
    let (start, found) = led_to(document, route, any_case, Shared::Nearest);
    if start > last {
        return Vec::new();
    }
    let found = numbered_as_said(document, found, ordinals);
    match start {
        Start::Service | Start::BelowService => found,
        Start::Name | Start::Anywhere => prefer_shallowest(document, &found),
    }
}

/// The instances a path leads to wherever it starts, and whether it does so
/// in another letter case alone.
pub(crate) fn anywhere(
    document: &SettingsBytecode,
    route: &Route<'_>,
    ordinals: &[usize],
    shared: Shared,
) -> (bool, Vec<usize>) {
    let found = |any_case| match shared {
        Shared::Nearest => at_path(document, route, ordinals, (Start::Anywhere, any_case)),
        Shared::Refused => {
            let (_, found) = led_to(document, route, any_case, shared);
            numbered_as_said(document, found, ordinals)
        }
    };
    match found(false) {
        exact if !exact.is_empty() => (false, exact),
        _ => (true, found(true)),
    }
}

/// The last instances the store has on the way down a path that leads
/// nowhere, its service where it has none, the part of the path that leads to
/// them and the rest of it.
fn way_down<'a>(
    document: &SettingsBytecode,
    path: &'a str,
    from_service: bool,
) -> (Vec<usize>, String, Route<'a>) {
    let ways = Route::of(path).shortened().into_iter();
    let mut ways = ways.map(|(front, rest)| {
        let found = match from_service {
            true => at_path(document, &front, &[], (Start::BelowService, false)),
            false => anywhere(document, &front, &[], Shared::Nearest).1,
        };
        (found, front.text(), rest)
    });
    let way = ways.find(|(found, ..)| !found.is_empty());
    way.unwrap_or_else(|| {
        let service = root(document).into_iter().collect();
        (service, String::new(), Route::of(path))
    })
}

/// The one instance `way_down` ends at.
pub(crate) fn last_on_the_way<'a>(
    document: &SettingsBytecode,
    path: &'a str,
    from_service: bool,
) -> Result<(usize, Route<'a>)> {
    let (found, front, rest) = way_down(document, path, from_service);
    match found[..] {
        [] => bail!("The store has no service"),
        [index] => Ok((index, rest)),
        _ => Err(Target::path(&front).ambiguous(document, Path::new(""), &found)),
    }
}

/// Those of `found` that stand where the numbers say. With a number behind
/// one name, a name without one is the first of its siblings.
fn numbered_as_said(
    document: &SettingsBytecode,
    found: Vec<Numbered>,
    ordinals: &[usize],
) -> Vec<usize> {
    let plain = |numbers: &[Option<usize>]| numbers.iter().all(Option::is_none);
    let indices = found.iter().map(|(index, _)| *index).collect::<Vec<_>>();
    if ordinals.is_empty() && found.iter().all(|(_, numbers)| plain(numbers)) {
        return indices;
    }
    let paths = StorePaths::default();
    let stands = |(index, numbers): &Numbered| {
        let path = paths.of(document, *index);
        let written = numbers.iter().map(|number| number.unwrap_or(1));
        path_ordinals_match(&path.path_ordinals, ordinals)
            && (plain(numbers)
                || path
                    .path_ordinals
                    .ends_with(&written.collect::<Vec<usize>>()))
    };
    let found = found.into_iter().filter(stands);
    found.map(|(index, _)| index).collect()
}

/// The path of an instance as every command takes it.
pub(crate) fn path_text(document: &SettingsBytecode, index: usize) -> String {
    path_texts(document, &[index]).pop().unwrap_or_default()
}

pub(crate) fn path_texts(document: &SettingsBytecode, indices: &[usize]) -> Vec<String> {
    let paths = StorePaths::default();
    let names = indices.iter().map(|index| paths.names(document, *index));
    names.map(|names| path_of_names(&names)).collect()
}

/// `path_text` with what the store at `store` has above its root.
pub(crate) fn place_text(document: &SettingsBytecode, store: &Path, index: usize) -> String {
    place_texts(document, store, &[index])
        .pop()
        .unwrap_or_default()
}

pub(crate) fn place_texts(
    document: &SettingsBytecode,
    store: &Path,
    indices: &[usize],
) -> Vec<String> {
    let above = names_above(store);
    let paths = StorePaths::default();
    let names = indices.iter().map(|index| {
        let above = above.iter().map(|name| (name.as_str(), None));
        above
            .chain(paths.names(document, *index))
            .collect::<Vec<_>>()
    });
    names.map(|names| path_of_names(&names)).collect()
}

/// The paths of `found`, each one naming its instance alone; many siblings
/// with one name as the first to the last.
fn listed(document: &SettingsBytecode, store: &Path, found: &[usize]) -> String {
    let of = |index: &usize| &document.instances[*index];
    let siblings = found.windows(2).all(|pair| {
        let (left, right) = (of(&pair[0]), of(&pair[1]));
        left.parent_index == right.parent_index && left.name == right.name
    });
    let shown = match found {
        [first, .., last] if siblings && found.len() > 2 => vec![*first, *last],
        _ => found[..found.len().min(LISTED)].to_vec(),
    };
    let texts = place_texts(document, store, &shown);
    match found.len() - shown.len() {
        0 => texts.join(", "),
        _ if siblings => texts.join(" to "),
        more => format!("{} and {more} more", texts.join(", ")),
    }
}

/// What defines an instance that is no part of the store.
struct Declared {
    /// The place in the project file, or the file that makes the instance.
    node: String,
    /// Whether the instance is in what the file at that place holds.
    below: bool,
}

impl Declared {
    /// By the project file or by a model, data or metadata file.
    fn anywhere(store: &Path, service: &str, path: &str) -> Option<Self> {
        Self::of(store, service, path).or_else(|| {
            let loaded = config::try_load_project(None, store.parent()).ok()??;
            let stage = config::stage_project_cached(&loaded, &[]).ok()?;
            let path = whole_path(store, service, path);
            let mut adapters = loaded.project.adapters.iter();
            let source = stage.source_of(&path).or_else(|| {
                let made = adapters.find(|made| {
                    let below = path.strip_prefix(&made.target.segments().join("."));
                    below.is_some_and(|below| below.is_empty() || below.starts_with('.'))
                });
                Some(made?.source.as_path())
            })?;
            let source = source.strip_prefix(&loaded.root).unwrap_or(source);
            Some(Self {
                node: source.to_string_lossy().replace('\\', "/"),
                below: false,
            })
        })
    }

    /// By the project file, or by a file it maps; a folder it maps has a store.
    fn of(store: &Path, service: &str, path: &str) -> Option<Self> {
        let loaded = config::try_load_project(None, store.parent()).ok()??;
        let path = whole_path(store, service, path);
        let nodes = config::project_tree_nodes(&loaded.project.tree);
        let nodes = nodes.into_iter().filter_map(|(names, node)| {
            let name = names.join(".");
            let rest = path.strip_prefix(&name)?;
            let place = format!(
                "{} under tree.{name}",
                project_file_name(&loaded.tree_file())
            );
            if rest.is_empty() {
                return Some(Self {
                    node: place,
                    below: false,
                });
            }
            let file = node.path.filter(|path| loaded.root.join(path).is_file())?;
            rest.starts_with('.').then(|| Self {
                node: format!("{} ({place})", file.to_string_lossy().replace('\\', "/")),
                below: true,
            })
        });
        nodes.max_by_key(|declared| declared.node.len())
    }

    fn refusal(&self, typed: &str, service: &str) -> anyhow::Error {
        let node = &self.node;
        anyhow!("{typed} is defined in {node}, not in the {service} store; change it there")
    }
}

/// Refuses to rename, move, copy or remove a folder the project maps, which is
/// the root of its store.
pub(crate) fn reject_mapped_root(
    document: &SettingsBytecode,
    store: &Path,
    index: usize,
) -> Result<()> {
    let instance = &document.instances[index];
    if instance.parent_index.is_none()
        && let Some(service) = names_above(store).first()
        && let Some(declared) = Declared::of(store, &instance.name, &instance.name)
    {
        return Err(declared.refusal(&place_text(document, store, index), service));
    }
    Ok(())
}

/// A path typed for the store at `store`, whose root is `service`, with dots
/// and every name from the service down.
fn whole_path(store: &Path, service: &str, path: &str) -> String {
    let path = path.replace(SEPARATORS, ".");
    let path = match leading_service(&path, |name| name == service) {
        Some(_) => path,
        None => format!("{service}.{path}"),
    };
    let mut names = names_above(store);
    names.push(path);
    names.join(".")
}

fn project_file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// How far off a name is, whether it lies where the path says (0), below that
/// (1) or elsewhere (2), and how deep, for something near to what was typed.
pub(crate) type Nearness = (usize, usize, usize);

/// An instance and every one it is in, up to the service.
fn lineage(document: &SettingsBytecode, index: usize) -> impl Iterator<Item = usize> {
    std::iter::successors(Some(index), |index| document.instances[*index].parent_index)
}

pub(crate) fn depth(document: &SettingsBytecode, index: usize) -> usize {
    lineage(document, index).count()
}

/// The instance that a path naming none most likely means: the one it leads
/// to when it may start anywhere, one with the last name of it, `Spawn[3]` for
/// `Spawn3`, what the rest of it leads to below a child of `parents`, the last
/// instances on the way, whose name is misspelled in it, or the closest name,
/// first among their children, then below them. Elsewhere in the store a name
/// is only close when no place was given for it. Last the instance that the
/// path without a property at its end may mean.
fn closest(
    document: &SettingsBytecode,
    parents: &[usize],
    path: &str,
    rest: &str,
) -> Option<(Nearness, usize)> {
    let anywhere = || anywhere(document, &Route::of(path), &[], Shared::Nearest).1;
    let meant = numbered_sibling(document, path).or_else(|| anywhere().first().copied());
    if let Some(index) = meant {
        return Some(((0, 0, depth(document, index)), index));
    }
    let near = |wanted: &str, name: &str| {
        if name == wanted {
            return Some(0);
        }
        let (name, wanted) = (name.to_lowercase(), wanted.to_lowercase());
        if name == wanted {
            return Some(1);
        }
        let within = |long: &str, short: &str| short.len() > 2 && long.contains(short);
        match super::edit_distance(&wanted, &name) {
            distance @ 0..=2 if wanted.chars().count() > 2 * distance => Some(1 + distance),
            _ if within(&name, &wanted) || within(&wanted, &name) => Some(4),
            _ => None,
        }
    };
    let unnumbered = |name| split_number(name).map_or(name, |(name, _)| name);
    // A name may hold a separator, so each can end the misspelled one.
    let misspelled = rest.match_indices(SEPARATORS).find_map(|(at, _)| {
        let (misspelled, below) = (unnumbered(&rest[..at]), Route::of(&rest[at + 1..]));
        let mut led = of_each(document, |index| {
            let (child, end, numbers) = below.way_up(document, index, false)?;
            let above = document.instances[child].parent_index?;
            if end > 0 || !parents.contains(&above) {
                return None;
            }
            let distance = near(misspelled, &document.instances[child].name)?;
            Some(((distance, child, index), numbers))
        });
        led.sort_unstable();
        let led = led
            .into_iter()
            .map(|((.., index), numbers)| (index, numbers));
        let found = numbered_as_said(document, led.collect(), &[]);
        found.first().copied()
    });
    if let Some(index) = misspelled {
        return Some(((0, 0, depth(document, index)), index));
    }
    let last = path.rsplit(SEPARATORS).next().unwrap_or(path);
    let wanted = [rest, last].map(unnumbered);
    let distance = |name: &str| wanted.iter().filter_map(|wanted| near(wanted, name)).min();
    let mut distances = ahash::AHashMap::new();
    let all = document.instances.iter().enumerate();
    all.filter(|(_, instance)| instance.parent_index.is_some())
        .filter_map(|(index, instance)| {
            let name = instance.name.as_str();
            let distance = (*distances.entry(name).or_insert_with(|| distance(name)))?;
            let above = |index: &usize| document.instances[*index].parent_index;
            let mut levels = std::iter::successors(instance.parent_index, above);
            let levels = levels.position(|at| parents.contains(&at));
            let place = levels.map_or(2, |levels| levels.min(1));
            (distance < 2 || place == 0 || !path.contains(SEPARATORS))
                .then(|| ((distance, place, depth(document, index)), index))
        })
        .min()
        .or_else(|| {
            let (owner, name) = path.rsplit_once(SEPARATORS)?;
            super::search::known_property(name)?;
            let (parents, _, rest) = way_down(document, owner, false);
            let found = closest(document, &parents, owner, &rest.text())?;
            super::is_property(&document.instances[found.1], name).then_some(found)
        })
}

/// The path of the instance nearest to `path` in a store that has nothing at
/// it.
pub(crate) fn nearest(document: &SettingsBytecode, path: &str) -> Option<(Nearness, String)> {
    let (parents, _, rest) = way_down(document, path, false);
    let (nearness, index) = closest(document, &parents, path, &rest.text())?;
    Some((nearness, path_text(document, index)))
}

/// The service a path nearly starts with.
pub(crate) fn nearest_service(path: &str) -> Option<(Nearness, &'static str)> {
    let head = path.split(SEPARATORS).next()?.to_lowercase();
    let services = DEFAULT_SYNC_SERVICES.iter();
    let distance = |service: &str| super::edit_distance(&head, &service.to_lowercase());
    let (distance, service) = services.map(|name| (distance(name), *name)).min()?;
    (distance <= 2).then_some(((1 + distance, 0, 0), service))
}

/// The instance a path ending in `Spawn3` means when nothing has that name
/// but several siblings are named `Spawn`: the third of them, which the tree
/// prints inside `Spawn[1-10]`.
pub(crate) fn numbered_sibling(document: &SettingsBytecode, path: &str) -> Option<usize> {
    let name = unnumbered(path);
    let number = path[name.len()..].parse::<usize>().ok()?;
    if name.is_empty() || name.ends_with(SEPARATORS) {
        return None;
    }
    let named = |path: &str| at_path(document, &Route::of(path), &[], (Start::Name, false));
    let siblings = named(name);
    let found = named(&format!("{name}[{number}]"));
    match found[..] {
        [index] if siblings.len() > 1 => Some(index),
        _ => None,
    }
}

/// Refuses a service that no place has, which would get a store of its own.
pub(crate) fn check_service(name: &str) -> Result<()> {
    let real = DEFAULT_SYNC_SERVICES.contains(&name)
        || rbx_reflection_database::get().is_ok_and(|database| {
            database
                .classes
                .get(name)
                .is_some_and(|class| class.tags.contains(&rbx_reflection::ClassTag::Service))
        });
    if real {
        return Ok(());
    }
    match nearest_service(name) {
        Some((_, service)) => bail!("There is no service {name}; the closest is {service}"),
        None => bail!(
            "There is no service {}; start the path with one. `rbx f {}` finds the instance",
            name.split(SEPARATORS).next().unwrap_or(name),
            name.rsplit(SEPARATORS).next().unwrap_or(name)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::bytecode::{SETTINGS_BINARY_VERSION, SettingsBytecodeInstance};

    fn store(instances: &[(&str, &str, Option<usize>)]) -> SettingsBytecode {
        let instances = instances.iter().map(|(id, name, parent)| {
            let (id, name) = (id.to_string(), name.to_string());
            SettingsBytecodeInstance::new(id, name, "Folder".into(), *parent)
        });
        SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: instances.collect(),
        }
    }

    #[test]
    fn a_target_is_the_instance_it_names_in_every_form() {
        let document = store(&[
            ("1", "ServerStorage", None),
            ("a8d7", "Cars", Some(0)),
            ("10b76", "Public", Some(0)),
            ("editor:3", "Cars", Some(2)),
            ("4", "Tyres", Some(1)),
            ("5", "Meshes/Tyre", Some(4)),
            ("6", "Meshes/Tyre", Some(4)),
            ("7", "Meshes/Tyre.001", Some(4)),
            ("8", "Rim", Some(6)),
            ("9", "Part[2]", Some(4)),
            ("10", "Rim", Some(7)),
            ("11", "Nut", Some(4)),
            ("12", "Nut", Some(8)),
            ("13", "", Some(4)),
            ("14", "", Some(4)),
            ("15", "Bolt", Some(14)),
            ("16", "", Some(8)),
        ]);
        let store = Path::new("ServerStorage.renium");
        let find = |target: Target<'_>| target.find(&document, store);
        for (id, index) in [
            ("a8d7", 1),
            ("editor:3", 3),
            ("Public.Cars", 3),
            ("Cars", 1),
        ] {
            assert_eq!(find(Target::id(id)).unwrap(), index, "{id}");
        }
        assert!(find(Target::path("a8d7")).is_err());
        for (path, index) in [
            ("Public.Cars", 3),
            ("Public/Cars", 3),
            ("ServerStorage.Public.Cars", 3),
            ("game.ServerStorage.Cars", 1),
            ("ServerStorage", 0),
            ("Cars.Tyres.Meshes/Tyre[1]", 5),
            ("Cars.Tyres.Meshes/Tyre[2]", 6),
            ("Cars.Tyres.Meshes/Tyre[2].Rim", 8),
            ("Cars.Tyres.Meshes/Tyre.001", 7),
            ("Cars.Tyres.Meshes/Tyre.001.Rim", 10),
            ("Meshes/Tyre.001", 7),
            ("Cars.Tyres.Part[2]", 9),
            ("Tyres.Meshes/Tyre.001", 7),
            ("serverstorage.cars.TYRES", 4),
            ("tyres", 4),
            (r#"["Cars","Tyres","Meshes/Tyre.001"]"#, 7),
            (r#"["ServerStorage","Cars","Tyres"]"#, 4),
            (r"game.ServerStorage.Cars.Tyres.Part\[2\]", 9),
            (r"Cars.Tyres.Meshes/Tyre\.001.Rim", 10),
        ] {
            assert_eq!(find(Target::path(path)).unwrap(), index, "{path}");
        }
        for index in 0..document.instances.len() {
            let path = path_text(&document, index);
            assert_eq!(find(Target::path(&path)).unwrap(), index, "{path}");
        }
        assert_eq!(
            path_text(&document, 15),
            "ServerStorage.Cars.Tyres.[2].Bolt"
        );
        let lone = "ServerStorage.Cars.Tyres.Meshes/Tyre[2].Rim.[1]";
        assert_eq!(path_text(&document, 16), lone);
        for (path, told) in [
            ("editor:9", "editor:9 is not in ServerStorage."),
            (
                "Cars.Tyres.Meshes/Tyre",
                "names 2 instances: ServerStorage.Cars.Tyres.Meshes/Tyre[1], ServerStorage.Cars.Tyres.Meshes/Tyre[2]",
            ),
            (
                "Cars.Tyres.Meshes/Tyre[3]",
                "only 2 are named Meshes/Tyre, ServerStorage.Cars.Tyres.Meshes/Tyre[1], ",
            ),
            (
                "Cars.Tyers.Rim",
                "ServerStorage.Cars has no Tyers.Rim; the closest is ServerStorage.Cars.Tyres.Meshes/Tyre[2].Rim",
            ),
            (
                "Tyres.Meshes/Tyr.001.Rim",
                "the closest is ServerStorage.Cars.Tyres.Meshes/Tyre.001.Rim",
            ),
            (
                "Cras.Tyres.Meshes/Tyre[2]",
                "the closest is ServerStorage.Cars.Tyres.Meshes/Tyre[2]. ",
            ),
            (
                "Cars.Tyers.[2].Bolt",
                "the closest is ServerStorage.Cars.Tyres.[2].Bolt. ",
            ),
            (
                "Nut",
                "Nut names 2 instances: ServerStorage.Cars.Tyres.Nut, ",
            ),
            (
                "Workspace.Cars",
                "is in Workspace, and this command was given ServerStorage",
            ),
        ] {
            let error = find(Target::path(path)).unwrap_err().to_string();
            assert!(error.contains(told), "{path}: {error}");
        }
        let read = Target::path("Nut").matches(&document, Shared::Nearest);
        assert_eq!(read.unwrap(), [11]);
        for index in 1..document.instances.len() {
            let path = path_text(&document, index);
            assert_eq!(find(Target::path(&path)).unwrap(), index, "{path}");
        }
    }

    #[test]
    fn the_words_of_a_command_are_its_service_and_targets() {
        for (words, service, targets) in [
            (&["Workspace"][..], "Workspace", &[][..]),
            (&["Workspace", "Map.Door"], "Workspace", &["Map.Door"]),
            (
                &["Workspace.Map.Door"],
                "Workspace",
                &["Workspace.Map.Door"],
            ),
            (
                &["game.Workspace.Map", "Door"],
                "Workspace",
                &["Workspace.Map.Door"],
            ),
            (
                &["Workspace.Map", "Workspace.Door"],
                "Workspace",
                &["Workspace.Map", "Workspace.Door"],
            ),
            (
                &[r#"["Workspace","Map.v1"]"#, "Door"],
                "Workspace",
                &[r#"["Workspace","Map.v1"]"#, "Door"],
            ),
        ] {
            let typed = words.iter().map(|word| word.to_string());
            let placed = place_words(typed, |name| name == "Workspace");
            let targets = targets.iter().map(|target| target.to_string()).collect();
            assert_eq!(placed, (Some(service.to_string()), targets), "{words:?}");
        }
        assert!(check_service("Workspace").is_ok() && check_service("TestService").is_ok());
        for (name, told) in [
            ("Workspce", "the closest is Workspace"),
            (
                "StarterGui.PetShop",
                "There is no service StarterGui.PetShop",
            ),
            (
                "Lobby.Door",
                "There is no service Lobby; start the path with one. `rbx f Door`",
            ),
        ] {
            let error = check_service(name).unwrap_err().to_string();
            assert!(error.contains(told), "{name}: {error}");
        }
    }
}
