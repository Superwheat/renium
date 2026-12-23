//! How a store command is told its target. Every command takes the same
//! words, `SERVICE PATH` or `SERVICE.PATH`, and finds the instance they name
//! here. A name in a path may hold any character, a dot or a slash as well,
//! and `Name[2]` is the second of the siblings with that name.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

use super::explorer::compact_path_string;
use super::query::prefer_shallowest;
use super::search::ClassProperty;
use super::{
    high_level_path_ordinals, parse_bracket_path_segments, place_names, project_knows_service,
};
use crate::app::mcp::checks::quoted;
use crate::cli::{
    BytecodeFileArgs, BytecodeInstanceSelectorArgs, BytecodeParentArgs, ProjectInstanceArgs,
    ProjectSourceArgs,
};
use crate::editor::paths::{build_editor_instance_paths_for_indices, path_ordinals_match};
use crate::editor::types::EditorInstancePath;
use crate::project::config;
use crate::roblox::services::DEFAULT_SYNC_SERVICES;
use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};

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

/// The service and the targets in it that the words of a command name.
/// Further words after `SERVICE.PATH` lie below it, unless one of them names
/// its service too.
pub(crate) fn place_words(
    words: Vec<String>,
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
/// `input`; with `-f` or `-s` the first word is a target too. With `each`,
/// every word is a target that may name an instance as `place_names` reads it.
pub(crate) fn place_store_words(
    input: &mut BytecodeFileArgs,
    service: Option<&str>,
    words: impl IntoIterator<Item = String>,
    each: bool,
) -> Result<Vec<String>> {
    let first = input.service_or_file.as_deref();
    if first.is_some_and(super::bytecode_input_looks_like_settings_file) {
        return Ok(words.into_iter().collect());
    }
    let all = input.service_or_file.take().into_iter().chain(words);
    let mut all = all.collect::<Vec<_>>();
    if input.settings_file.is_some() || given(service).is_some() {
        return Ok(all);
    }
    place_names(&ProjectSourceArgs::current(), &mut all, each)?;
    let (service, targets) = place_words(all, known_here);
    input.service_or_file = service;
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
            return Ok(numbered_as_said(
                document,
                named_by(document, path),
                &self.ordinals,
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
    fn stands_for_declared(&self, document: &SettingsBytecode, store: &Path, found: usize) -> bool {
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

    /// `find_or_service` for a parent. One the store lacks is told with the
    /// command that makes it.
    pub(crate) fn find_as_parent(
        &self,
        document: &SettingsBytecode,
        store: &Path,
    ) -> Result<usize> {
        self.find_or_service(document, store)
            .map_err(|error| match self.creation(document) {
                Some(creation) => anyhow!("{error}, and {creation}"),
                None => error,
            })
    }

    /// The command that makes the first instance on the way to a path that
    /// the store lacks.
    fn creation(&self, document: &SettingsBytecode) -> Option<String> {
        let path = self
            .path
            .or(self.id)
            .filter(|path| !path.contains([':', '[']))?;
        let service = super::query::document_root_service_name(document);
        let other = leading_service(path, |name| DEFAULT_SYNC_SERVICES.contains(&name));
        if other.is_some_and(|other| other != service) || !named_by(document, path).is_empty() {
            return None;
        }
        let (parent, rest) = last_on_the_way(document, path).ok()?;
        let name = rest.names().into_iter().next()?;
        let parent = quoted(&path_text(document, parent));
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
            && named_by(document, other).is_empty()
        {
            return anyhow!(
                "{typed} is in {other}, and this command was given {service}; start with {other}"
            );
        }
        let mut found = named_by(document, path);
        if found.is_empty()
            && let Some((name, _)) = split_number(path)
        {
            found = named_by(document, name);
        }
        let found = found.iter().map(|(index, _)| *index).collect::<Vec<_>>();
        if let Some(first) = found.first() {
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
        let (parent, rest) = last_on_the_way(document, path)
            .map_or((root, path.to_string()), |(index, rest)| {
                (index, rest.text())
            });
        let class_name = &document.instances[parent].class_name;
        if ClassProperty::of(class_name, &rest).name.is_some() {
            let owner = quoted(&path_text(document, parent));
            return anyhow!(
                "{typed} is no instance but a property of the {class_name}: `rbx bg {owner} {rest}` reads it, `rbx bs {owner} {rest}=VALUE` sets it"
            );
        }
        let mut answer = match parent == root {
            true => format!("{typed} is not in {service}"),
            false => format!(
                "{typed} is not in {service}: {} has no {rest}",
                path_text(document, parent)
            ),
        };
        if let Some(closest) = closest(document, parent, path, &rest) {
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
    target.find_as_parent(document, store).map(Some)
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
    fn above(&self, end: usize, name: &str) -> Option<(usize, Option<usize>)> {
        let text = match self {
            Self::Names(names) => {
                return (names[..end].last()? == name).then_some((end - 1, None));
            }
            Self::Text(text) => &text[..end],
        };
        let (before, number) = match text.strip_suffix(name) {
            Some(before) => (before, None),
            None => {
                let (named, number) = split_number(text)?;
                (named.strip_suffix(name)?, Some(number))
            }
        };
        let above = before.strip_suffix(SEPARATORS);
        (before.is_empty() || above.is_some()).then(|| (above.unwrap_or(before).len(), number))
    }

    /// The number written behind each name from the service down to `index`,
    /// when the path leads there, and whether it starts with the service.
    fn leads_to(
        &self,
        document: &SettingsBytecode,
        root: usize,
        index: usize,
    ) -> Option<(bool, Vec<Option<usize>>)> {
        let mut end = self.end();
        let mut at = index;
        let mut numbers = Vec::new();
        while at != root {
            let instance = &document.instances[at];
            let (above, number) = self.above(end, &instance.name)?;
            numbers.push(number);
            end = above;
            at = instance.parent_index?;
        }
        numbers.reverse();
        if end == 0 && index != root {
            return Some((false, numbers));
        }
        let (above, _) = self.above(end, &document.instances[root].name)?;
        let whole = above == 0 || self.above(above, "game").is_some_and(|(end, _)| end == 0);
        whole.then_some((true, numbers))
    }
}

type Numbered = (usize, Vec<Option<usize>>);

/// The instances a path leads to from the service down, each with the
/// numbers written behind its names.
fn led_to(document: &SettingsBytecode, route: &Route<'_>) -> Vec<Numbered> {
    let Some(root) = root(document) else {
        return Vec::new();
    };
    let mut found = (0..document.instances.len())
        .filter_map(|index| Some((index, route.leads_to(document, root, index)?)))
        .collect::<Vec<_>>();
    if found.iter().any(|(_, (from_service, _))| *from_service) {
        found.retain(|(_, (from_service, _))| *from_service);
    }
    let found = found.into_iter();
    found
        .map(|(index, (_, numbers))| (index, numbers))
        .collect()
}

/// The instances a path leads to, or else those that have the text as their
/// own name, wherever they are.
fn named_by(document: &SettingsBytecode, path: &str) -> Vec<Numbered> {
    let found = led_to(document, &Route::of(path));
    if !found.is_empty() {
        return found;
    }
    let named = |name: &str| {
        let all = document.instances.iter().enumerate();
        all.filter(|(_, instance)| instance.name == name)
            .map(|(index, _)| index)
            .collect::<Vec<_>>()
    };
    let mut found = named(path);
    if let Some((name, number)) = split_number(path).filter(|_| found.is_empty()) {
        let mut before = HashMap::new();
        found = named(name);
        found.retain(|index| {
            let count = before.entry(document.instances[*index].parent_index);
            *count.and_modify(|count| *count += 1).or_insert(1) == number
        });
    }
    let found = prefer_shallowest(document, &found).into_iter();
    found.map(|index| (index, vec![None])).collect()
}

/// The instances a path leads to from the service down.
pub(crate) fn at_path(document: &SettingsBytecode, path: &str) -> Vec<usize> {
    numbered_as_said(document, led_to(document, &Route::of(path)), &[])
}

/// The last instance the store has on the way down a path that leads
/// nowhere, and the rest of the path.
pub(crate) fn last_on_the_way<'a>(
    document: &SettingsBytecode,
    path: &'a str,
) -> Result<(usize, Route<'a>)> {
    for (kept, rest) in Route::of(path).shortened() {
        let found = numbered_as_said(document, led_to(document, &kept), &[]);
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

/// The path of an instance as every command takes it, with a number where a
/// sibling has its name.
pub(crate) fn path_text(document: &SettingsBytecode, index: usize) -> String {
    let instance = &document.instances[index];
    let named = |other: &&SettingsBytecodeInstance| {
        other.parent_index == instance.parent_index && other.name == instance.name
    };
    let shares_name = document.instances.iter().filter(named).nth(1).is_some();
    let path = paths_of(document, &[index]).pop();
    path.map_or_else(String::new, |path| text_of(&path, shares_name))
}

pub(crate) fn path_texts(document: &SettingsBytecode, indices: &[usize]) -> Vec<String> {
    let texts = paths_of(document, indices).into_iter();
    texts.map(|path| text_of(&path, false)).collect()
}

fn paths_of(document: &SettingsBytecode, indices: &[usize]) -> Vec<EditorInstancePath> {
    let service = super::query::document_root_service_name(document);
    let mut paths = build_editor_instance_paths_for_indices(document, service, indices);
    let paths = indices.iter().filter_map(|index| paths.remove(index));
    paths.collect()
}

/// `numbered` where a sibling with the same name is told beside it.
pub(crate) fn text_of(path: &EditorInstancePath, numbered: bool) -> String {
    let first = path.path_ordinals.iter().all(|ordinal| *ordinal == 1);
    match compact_path_string(&path.path_segments, Some(&path.path_ordinals)) {
        Some(text) if first && numbered => format!("{text}[1]"),
        Some(text) => text,
        None => serde_json::json!(path.path_segments).to_string(),
    }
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
    let paths = paths_of(document, &shown);
    let texts = paths.iter().map(|path| {
        let same = |other: &&EditorInstancePath| other.path_segments == path.path_segments;
        text_of(path, paths.iter().filter(same).count() > 1)
    });
    let texts = texts.collect::<Vec<_>>();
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

/// The instance that a path naming none most likely means: one with the last
/// name of it, `Spawn[3]` for `Spawn3`, or the closest name, first among the
/// children of `parent`, the last instance on the way. Elsewhere in the store
/// a name is only close when no place was given for it.
fn closest(document: &SettingsBytecode, parent: usize, path: &str, rest: &str) -> Option<usize> {
    if let Some(index) = numbered_sibling(document, path) {
        return Some(index);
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
            match super::small_edit_distance(&wanted, &name) {
                distance @ 0..=2 if wanted.chars().count() > 2 * distance => Some(1 + distance),
                _ if within(&name, &wanted) || within(&wanted, &name) => Some(4),
                _ => None,
            }
        };
        wanted.iter().filter_map(|wanted| near(wanted)).min()
    };
    let depth = |index: usize| {
        let above = |index: &usize| document.instances[*index].parent_index;
        std::iter::successors(Some(index), above).count()
    };
    let all = document.instances.iter().enumerate();
    all.filter(|(_, instance)| instance.parent_index.is_some())
        .filter_map(|(index, instance)| {
            let elsewhere = instance.parent_index != Some(parent);
            let distance = distance(&instance.name)?;
            (distance < 2 || !elsewhere || !path.contains(SEPARATORS))
                .then(|| (distance, elsewhere, depth(index), index))
        })
        .min()
        .map(|(.., index)| index)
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
    if let Some(service) = closest_service(name) {
        bail!("There is no service {name}; the closest is {service}");
    }
    bail!(
        "There is no service {}; start the path with one. `rbx f {}` finds the instance",
        name.split(SEPARATORS).next().unwrap_or(name),
        name.rsplit(SEPARATORS).next().unwrap_or(name)
    )
}

/// The service that a word which starts with none most likely means.
fn closest_service(name: &str) -> Option<&'static str> {
    let head = name.split(SEPARATORS).next().unwrap_or(name).to_lowercase();
    let distance = |service: &str| super::small_edit_distance(&head, &service.to_lowercase());
    let closest = (DEFAULT_SYNC_SERVICES.iter()).min_by_key(|service| distance(service))?;
    (distance(closest) <= 2).then_some(closest)
}

/// The refusal of a word that starts with no service and that no instance
/// goes by.
pub(crate) fn unknown_name(name: &str) -> anyhow::Error {
    match closest_service(name) {
        Some(service) => anyhow!("There is no service {name}; the closest is {service}"),
        None => anyhow!(
            "No service or instance is named {name}; `rbx f {}` finds names that hold it",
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
        for index in (1..document.instances.len()).filter(|index| *index != 5) {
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
            let typed = words.iter().map(|word| word.to_string()).collect();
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
