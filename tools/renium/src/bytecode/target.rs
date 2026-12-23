//! How a store command is told its target. Every command takes the same
//! words, `SERVICE PATH` or `SERVICE.PATH`, and finds the instance they name
//! here. A name in a path may hold any character, a dot or a slash as well,
//! and `Name[2]` is the second of the siblings with that name.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

use super::explorer::{display_path, path_of_names};
use super::query::prefer_shallowest;
use super::{high_level_path_ordinals, parse_bracket_path_segments, project_knows_service};
use crate::automation::tools::has_script_extension;
use crate::cli::{
    BytecodeFileArgs, BytecodeInstanceSelectorArgs, BytecodeParentArgs, ProjectInstanceArgs,
};
use crate::editor::paths::{
    StorePaths, build_editor_instance_paths_for_indices, infer_source_script, path_ordinals_match,
};
use crate::project::config;
use crate::roblox::services::DEFAULT_SYNC_SERVICES;
use crate::settings::bytecode::SettingsBytecode;

pub(crate) const SEPARATORS: [char; 3] = ['.', '/', '\\'];
pub(crate) const LISTED: usize = 8;
const ONE_TARGET: &str =
    "Give the target once: after the service, or with one of -i, -x, --path, -n and -c";

/// The service a dotted path starts with.
pub(crate) fn leading_service(path: &str, known: impl Fn(&str) -> bool) -> Option<&str> {
    let path = path.strip_prefix("game.").unwrap_or(path);
    let head = path.split(SEPARATORS).next()?;
    known(head).then_some(head)
}

/// What a command was given as the name or path of a file of the project
/// (`src/Workspace/Shop.server.luau`, `Shop.luau`) as the path of the instance
/// it holds; any other text, such as a query, as it is.
pub(crate) fn instance_path(project_root: &Path, typed: &str) -> String {
    let is_service = |name: &str| DEFAULT_SYNC_SERVICES.contains(&name);
    let is_script = has_script_extension(Path::new(typed));
    let is_file = is_script || typed.contains(['/', '\\']) && !typed.contains(['=', '<', '>', '*']);
    let held = || {
        let loaded = config::try_load_project(None, Some(project_root)).ok()??;
        let file = loaded.root.join(typed);
        let staged = config::project_source_to_staged_relatives(&loaded, &file).ok()?;
        let mut names = match staged.as_slice() {
            [staged] => (staged.iter())
                .map(|name| name.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            _ if is_script => typed.split(['/', '\\']).map(str::to_string).collect(),
            _ => return None,
        };
        let naming = config::project_script_naming(&loaded.project);
        if let Some((_, name, _)) = infer_source_script(names.last()?, &naming) {
            names.pop();
            names.extend(name);
        }
        (!names.is_empty()).then(|| display_path(&names, None))
    };
    (is_file && (is_script || leading_service(typed, is_service).is_none()))
        .then(held)
        .flatten()
        .unwrap_or_else(|| typed.to_string())
}

/// Gives the service a path starts with the letter case Roblox has for it.
pub(crate) fn spell_service(path: &mut String) {
    let head = path.split(SEPARATORS).next().unwrap_or_default();
    let mut services = DEFAULT_SYNC_SERVICES.iter();
    if let Some(service) = services.find(|name| name.eq_ignore_ascii_case(head)) {
        path.replace_range(..service.len(), service);
    }
}

/// The service and the targets in it that the words of a command name.
/// Further words after `SERVICE.PATH` lie below it, unless one of them names
/// its service too.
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

fn known_here(name: &str) -> bool {
    project_knows_service(Path::new("."), Path::new("src"), name)
}

/// The targets the words of a command on one store name. The store stays in
/// `input`; with `-f` or `-s` the first word is a target too.
pub(crate) fn place_store_words(
    input: &mut BytecodeFileArgs,
    service: Option<&str>,
    words: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let first = input.service_or_file.as_deref();
    if first.is_some_and(super::bytecode_input_looks_like_settings_file) {
        return words.into_iter().collect();
    }
    let all = input.service_or_file.take().into_iter().chain(words);
    if input.settings_file.is_some() || given(service).is_some() {
        return all.collect();
    }
    let all = all.map(|word| instance_path(Path::new("."), &word));
    let (service, targets) = place_words(all, known_here);
    input.service_or_file = service;
    targets
}

/// `place_store_words` for a command that takes one target.
pub(crate) fn place_store_target(
    input: &mut BytecodeFileArgs,
    service: Option<&str>,
    target: &mut Option<String>,
) -> Result<()> {
    *target = only(place_store_words(input, service, target.take()))?;
    Ok(())
}

fn only(mut targets: Vec<String>) -> Result<Option<String>> {
    let target = targets.pop();
    if !targets.is_empty() {
        bail!(ONE_TARGET);
    }
    Ok(target)
}

/// Places the words of a command on the project's instances. `last` is the
/// word that `rn` (the name) and `mv` (the parent) take after the target.
pub(crate) fn place_project_words(
    args: &mut ProjectInstanceArgs,
    last: Option<&mut Option<String>>,
) -> Result<()> {
    let known = |name: &str| project_knows_service(&args.project_root, Path::new("src"), name);
    args.service = instance_path(&args.project_root, &args.service);
    let whole = args.settings_id.is_some()
        || leading_service(&args.service, known).is_some_and(|service| service != args.service);
    if let Some(last) = last
        && whole
        && last.is_none()
    {
        *last = args.target.take();
    }
    place_parent_words(&mut args.service, &mut args.target, &args.project_root)
}

/// Places the words of a project command that takes a parent.
pub(crate) fn place_parent_words(
    service: &mut String,
    parent: &mut Option<String>,
    project_root: &Path,
) -> Result<()> {
    let known = |name: &str| project_knows_service(project_root, Path::new("src"), name);
    let words = std::iter::once(std::mem::take(service)).chain(parent.take());
    let words = words.map(|word| instance_path(project_root, &word));
    let (placed, targets) = place_words(words, known);
    *service = placed.unwrap_or_default();
    *parent = only(targets)?;
    Ok(())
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
        let target = given(selector.target.as_deref());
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
    /// different places share the name.
    pub(crate) fn matches(&self, document: &SettingsBytecode) -> Result<Vec<usize>> {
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
            return Ok(at_path(
                document,
                &Route::of(path),
                &self.ordinals,
                (Start::Name, false),
            ));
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
            Some(_) => found,
            None => prefer_shallowest(document, &found),
        })
    }

    /// The one instance it names in the store at `store`.
    pub(crate) fn find(&self, document: &SettingsBytecode, store: &Path) -> Result<usize> {
        if !self.is_given() {
            let service = super::query::document_root_service_name(document);
            bail!("Say which instance: its path after the service, as in {service}.Folder.Name");
        }
        let found = self.matches(document)?;
        match found[..] {
            [index] if !self.stands_for_declared(document, store, index) => Ok(index),
            [] | [_] => Err(self.missing(document, store)),
            _ => Err(self.ambiguous(document, &found)),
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
                && document.instances[found].parent_index != root(document)
                && declared_in(
                    store,
                    super::query::document_root_service_name(document),
                    name,
                )
                .is_some()
        })
    }

    /// `find`, and the service where nothing is named.
    pub(crate) fn find_or_service(
        &self,
        document: &SettingsBytecode,
        store: &Path,
    ) -> Result<usize> {
        match self.is_given() {
            true => self.find(document, store),
            false => root(document).context("The store has no service"),
        }
    }

    fn typed(&self) -> String {
        let name = self.path.or(self.id).or(self.name).or(self.class_name);
        name.map_or_else(
            || format!("-x {}", self.index.unwrap_or_default()),
            str::to_string,
        )
    }

    pub(crate) fn ambiguous(&self, document: &SettingsBytecode, found: &[usize]) -> anyhow::Error {
        anyhow!(
            "{} names {} instances: {}. Give one of these paths",
            self.typed(),
            found.len(),
            listed(document, found)
        )
    }

    pub(crate) fn missing(&self, document: &SettingsBytecode, store: &Path) -> anyhow::Error {
        let typed = self.typed();
        let Some(root) = root(document) else {
            return anyhow!("{typed} is not in {}, which is empty", store.display());
        };
        let service = document.instances[root].name.as_str();
        let Some(path) = self.path.or(self.id).or(self.name) else {
            return anyhow!("{typed} is not in {service}");
        };
        if let Some(file) = declared_in(store, service, path) {
            return anyhow!(
                "{typed} is defined in {file}, not in the {service} store; change it there"
            );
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
                listed(document, &found)
            );
        }
        let (parent, rest) = last_on_the_way(document, path, false)
            .map_or((root, path.to_string()), |(index, rest)| {
                (index, rest.text())
            });
        let mut answer = match parent == root {
            true => format!("{typed} is not in {service}"),
            false => format!(
                "{typed} is not in {service}: {} has no {rest}",
                path_text(document, parent)
            ),
        };
        if let Some((_, closest)) = closest(document, parent, path, &rest) {
            answer += &format!("; the closest is {}", path_text(document, closest));
        }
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
    target.find_or_service(document, store).map(Some)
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

/// `Name[2]` as the name and the number.
pub(crate) fn split_number(text: &str) -> Option<(&str, usize)> {
    let (name, digits) = text.strip_suffix(']')?.rsplit_once('[')?;
    let number = digits.parse::<usize>().ok()?;
    (!name.is_empty() && number > 0).then_some((name, number))
}

impl<'a> Route<'a> {
    pub(crate) fn of(path: &'a str) -> Self {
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
        let (at, number) = match before(text) {
            Some(at) => (at, None),
            None => {
                let (named, number) = split_number(text)?;
                (before(named)?, Some(number))
            }
        };
        if let Self::Names(_) = self {
            return (at == 0).then_some((end - 1, number));
        }
        let above = text[..at].strip_suffix(SEPARATORS);
        (at == 0 || above.is_some()).then(|| (above.map_or(at, str::len), number))
    }

    /// Where the path starts when it leads to `index`, and the number written
    /// behind each of its names.
    fn leads_to(
        &self,
        document: &SettingsBytecode,
        root: usize,
        index: usize,
        any_case: bool,
    ) -> Option<(Start, Vec<Option<usize>>)> {
        let mut end = self.end();
        let mut at = index;
        let mut numbers = Vec::new();
        while at != root {
            let instance = &document.instances[at];
            let (above, number) = self.above(end, &instance.name, any_case)?;
            numbers.push(number);
            end = above;
            at = instance.parent_index?;
            if end == 0 {
                numbers.reverse();
                let start = match numbers.len() {
                    _ if at == root => Start::BelowService,
                    1 => Start::Name,
                    _ => Start::Anywhere,
                };
                return Some((start, numbers));
            }
        }
        numbers.reverse();
        let (above, _) = self.above(end, &document.instances[root].name, any_case)?;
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

/// The instances a path leads to from its likeliest start, each with the
/// numbers written behind its names.
fn led_to(
    document: &SettingsBytecode,
    route: &Route<'_>,
    any_case: bool,
) -> (Start, Vec<Numbered>) {
    let mut start = Start::Anywhere;
    let mut found = Vec::new();
    let Some(root) = root(document) else {
        return (start, found);
    };
    for index in 0..document.instances.len() {
        let Some((from, numbers)) = route.leads_to(document, root, index, any_case) else {
            continue;
        };
        if from < start {
            found.clear();
            start = from;
        }
        if from == start {
            found.push((index, numbers));
        }
    }
    (start, found)
}

/// The instances a path leads to where it starts no later than `last`.
pub(crate) fn at_path(
    document: &SettingsBytecode,
    route: &Route<'_>,
    ordinals: &[usize],
    (last, any_case): (Start, bool),
) -> Vec<usize> {
    let (start, found) = led_to(document, route, any_case);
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
pub(crate) fn anywhere(document: &SettingsBytecode, route: &Route<'_>) -> (bool, Vec<usize>) {
    let found = |any_case| at_path(document, route, &[], (Start::Anywhere, any_case));
    match found(false) {
        exact if !exact.is_empty() => (false, exact),
        _ => (true, found(true)),
    }
}

/// The last instance the store has on the way down a path that leads
/// nowhere, and the rest of the path.
pub(crate) fn last_on_the_way<'a>(
    document: &SettingsBytecode,
    path: &'a str,
    from_service: bool,
) -> Result<(usize, Route<'a>)> {
    for (kept, rest) in Route::of(path).shortened() {
        let found = match from_service {
            true => at_path(document, &kept, &[], (Start::BelowService, false)),
            false => anywhere(document, &kept).1,
        };
        match found[..] {
            [] => {}
            [index] => return Ok((index, rest)),
            _ => return Err(Target::path(&kept.text()).ambiguous(document, &found)),
        }
    }
    let service = root(document).context("The store has no service")?;
    Ok((service, Route::of(path)))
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
    let service = super::query::document_root_service_name(document);
    let paths = build_editor_instance_paths_for_indices(document, service, &indices);
    let stands = |(index, numbers): &Numbered| {
        let Some(path) = paths.get(index) else {
            return false;
        };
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

/// The paths of `found`, each one naming its instance alone; many siblings
/// with one name as the first to the last.
fn listed(document: &SettingsBytecode, found: &[usize]) -> String {
    let of = |index: &usize| &document.instances[*index];
    let siblings = found.windows(2).all(|pair| {
        let (left, right) = (of(&pair[0]), of(&pair[1]));
        left.parent_index == right.parent_index && left.name == right.name
    });
    let shown = match found {
        [first, .., last] if siblings && found.len() > 2 => vec![*first, *last],
        _ => found[..found.len().min(LISTED)].to_vec(),
    };
    let texts = path_texts(document, &shown);
    match found.len() - shown.len() {
        0 => texts.join(", "),
        _ if siblings => texts.join(" to "),
        more => format!("{} and {more} more", texts.join(", ")),
    }
}

/// The project file and the place in it that define `path`, for an instance
/// that is no part of the store.
fn declared_in(store: &Path, service: &str, path: &str) -> Option<String> {
    let loaded = config::try_load_project(None, store.parent()).ok()??;
    let nodes = config::project_tree_nodes(&loaded.project.tree);
    let (names, _) = nodes.into_iter().find(|(names, _)| {
        let below = names[1..].join(".");
        names[0] == service && (path == names.join(".") || path == below)
    })?;
    let file = loaded.path.file_name()?.to_string_lossy();
    Some(format!("{file} under tree.{}", names.join(".")))
}

/// How far off a name is, whether it lies elsewhere than the path says and how
/// deep it lies, for something near to what was typed.
pub(crate) type Nearness = (usize, bool, usize);

pub(crate) fn depth(document: &SettingsBytecode, index: usize) -> usize {
    let above = |index: &usize| document.instances[*index].parent_index;
    std::iter::successors(Some(index), above).count()
}

/// The instance that a path naming none most likely means: the one it leads
/// to when it may start anywhere, one with the last name of it, `Spawn[3]` for
/// `Spawn3`, or the closest name, first among the children of `parent`, the
/// last instance on the way. Elsewhere in the store a name is only close when
/// no place was given for it.
fn closest(
    document: &SettingsBytecode,
    parent: usize,
    path: &str,
    rest: &str,
) -> Option<(Nearness, usize)> {
    let meant = numbered_sibling(document, path)
        .or_else(|| anywhere(document, &Route::of(path)).1.first().copied());
    if let Some(index) = meant {
        return Some(((0, false, depth(document, index)), index));
    }
    let last = path.rsplit(SEPARATORS).next().unwrap_or(path);
    let wanted = [rest, last].map(|name| split_number(name).map_or(name, |(name, _)| name));
    let distance = |name: &str| {
        let near = |wanted: &str| {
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
        wanted.iter().filter_map(|wanted| near(wanted)).min()
    };
    let mut distances = HashMap::new();
    let all = document.instances.iter().enumerate();
    all.filter(|(_, instance)| instance.parent_index.is_some())
        .filter_map(|(index, instance)| {
            let elsewhere = instance.parent_index != Some(parent);
            let name = instance.name.as_str();
            let distance = (*distances.entry(name).or_insert_with(|| distance(name)))?;
            (distance < 2 || !elsewhere || !path.contains(SEPARATORS))
                .then(|| ((distance, elsewhere, depth(document, index)), index))
        })
        .min()
}

/// The path of the instance nearest to `path` in a store that has nothing at
/// it.
pub(crate) fn nearest(document: &SettingsBytecode, path: &str) -> Option<(Nearness, String)> {
    let (parent, rest) = last_on_the_way(document, path, false).ok()?;
    let (nearness, index) = closest(document, parent, path, &rest.text())?;
    Some((nearness, path_text(document, index)))
}

/// The service a path nearly starts with.
pub(crate) fn nearest_service(path: &str) -> Option<(Nearness, &'static str)> {
    let head = path.split(SEPARATORS).next()?.to_lowercase();
    let services = DEFAULT_SYNC_SERVICES.iter();
    let distance = |service: &str| super::edit_distance(&head, &service.to_lowercase());
    let (distance, service) = services.map(|name| (distance(name), *name)).min()?;
    (distance <= 2).then_some(((1 + distance, false, 0), service))
}

/// The instance a path ending in `Spawn3` means when nothing has that name
/// but several siblings are named `Spawn`: the third of them, which the tree
/// prints inside `Spawn[1-10]`.
pub(crate) fn numbered_sibling(document: &SettingsBytecode, path: &str) -> Option<usize> {
    let name = path.trim_end_matches(|character: char| character.is_ascii_digit());
    let number = path[name.len()..].parse::<usize>().ok()?;
    if name.is_empty() || name.ends_with(SEPARATORS) {
        return None;
    }
    let siblings = Target::path(name).matches(document).ok()?;
    let found = Target::path(&format!("{name}[{number}]"))
        .matches(document)
        .ok()?;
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
            (r#"["Cars","Tyres","Meshes/Tyre.001"]"#, 7),
            (r#"["ServerStorage","Cars","Tyres"]"#, 4),
        ] {
            assert_eq!(find(Target::path(path)).unwrap(), index, "{path}");
        }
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
                "ServerStorage.Cars has no Tyers.Rim; the closest is ServerStorage.Cars.Tyres",
            ),
            (
                "Workspace.Cars",
                "is in Workspace, and this command was given ServerStorage",
            ),
        ] {
            let error = find(Target::path(path)).unwrap_err().to_string();
            assert!(error.contains(told), "{path}: {error}");
        }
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
