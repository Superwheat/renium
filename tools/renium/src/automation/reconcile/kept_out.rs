//! What the project's `filters` keep out of a push as whole instances: it is
//! no part of the push and stays work of the files, as an edit that nobody
//! sent does. Single fields are left out as the push is written. And where they
//! may keep something of a pull from the files.

use super::common_state::{edits_beside_own_changes, script_folders, without_changes_of};
use super::instance_pull::TouchedStore;
use super::merge::{
    paths_as_held, script_paths_of, scripts_document, source_paths_by_settings_index,
};
use super::unlike_rows::{pair_off, rows_unalike, under_ids_of, with_the_files_ids};
use super::*;
use crate::editor::paths::{build_editor_instance_paths, infer_editor_source_path_spec_in_service};
use crate::project::config::{
    FilterCandidate, FilterDirection, FilterRule, filter_allows_attribute, filter_allows_instance,
    filter_allows_property, filter_candidate_fields, filter_path_segments,
};
use crate::project::storage::store_target;
use crate::settings::bytecode::blocks::decode_rows_with_structure;
use crate::snapshot::export::is_store_path;

#[derive(Default)]
pub(super) struct KeptOut {
    /// The stores as both sides hold them once the rest of a push went.
    pub(super) stores: BTreeMap<PathBuf, FileBytes>,
    pub(super) scripts: BTreeSet<PathBuf>,
}

/// What `judge` says of the `instance` at `path` for a push.
fn judged(
    instance: &SettingsBytecodeInstance,
    path: &[String],
    judge: impl FnOnce(FilterDirection, &FilterCandidate<'_>) -> Result<bool>,
) -> Result<bool> {
    let fields = filter_candidate_fields(&instance.properties, &instance.attributes);
    let path = filter_path_segments(path);
    let (id, name) = (&instance.settings_id, &instance.name);
    let candidate = fields.candidate(id, &path, name, &instance.class_name);
    judge(FilterDirection::FilesToStudio, &candidate)
}

fn allows(
    rules: &[FilterRule],
    instance: &SettingsBytecodeInstance,
    path: &[String],
) -> Result<bool> {
    judged(instance, path, |direction, candidate| {
        filter_allows_instance(rules, direction, candidate)
    })
}

/// Whether the `rules` leave the value `name` of the instance at `path` as
/// Studio has it, which is the second of `sides` beside that of the files.
pub(super) fn leaves_value(
    rules: &[FilterRule],
    path: &[String],
    sides: [&SettingsBytecodeInstance; 2],
    (attribute, name): (bool, &str),
) -> Result<bool> {
    if rules.is_empty() {
        return Ok(false);
    }
    let allowed = match attribute {
        true => filter_allows_attribute,
        false => filter_allows_property,
    };
    for side in sides {
        if !judged(side, path, |direction, candidate| {
            allowed(rules, direction, candidate, name)
        })? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The services where one of the `rules`, each of which keeps something from
/// the files, names what Studio changed of the `held` stores: a row that the
/// `taken` ones have otherwise, one above it, or that of a script.
pub(super) fn services_kept_back(
    rules: &[FilterRule],
    held: &ProjectSnapshot,
    taken: &[TouchedStore],
) -> Result<BTreeSet<String>> {
    let mut kept = BTreeSet::new();
    if rules.is_empty() {
        return Ok(kept);
    }
    for (path, before) in held.entries.iter().filter(|(path, _)| is_store_path(path)) {
        let (Some(service), Some(target)) = (service_of_store(path), store_target(path)) else {
            continue;
        };
        let of_service = || taken.iter().filter(|store| store.service == service);
        let SnapshotEntry::File(before) = before else {
            continue;
        };
        let now = (of_service().find(|store| store.path == *path)).and_then(|it| it.now.as_ref());
        let scripts = (of_service().map(|store| &store.path))
            .filter(|path| !is_store_path(path))
            .collect::<HashSet<_>>();
        if kept.contains(&service) || now.is_none() && scripts.is_empty() {
            continue;
        }
        let holders = &target[..target.len().saturating_sub(1)];
        let sides = [before, now.unwrap_or(before)];
        if names_a_change(rules, (path, holders), sides, &scripts)? {
            kept.insert(service);
        }
    }
    Ok(kept)
}

fn names_a_change(
    rules: &[FilterRule],
    (path, holders): (&Path, &[String]),
    stores: [&FileBytes; 2],
    scripts: &HashSet<&PathBuf>,
) -> Result<bool> {
    let Some(unalike) = rows_unalike(stores[0], stores[1])? else {
        return Ok(true);
    };
    let mut sides = Vec::new();
    for (store, (structure, rows)) in stores.into_iter().zip(unalike) {
        let mut edited = Vec::new();
        if !scripts.is_empty() {
            let document = scripts_document(Some(&SnapshotEntry::File(store.clone())))?;
            let paths = source_paths_by_settings_index(&document, path)?;
            edited.extend((paths.into_iter().enumerate()).filter_map(|(row, path)| {
                let path = path?;
                let is_edited = |path: &PathBuf| scripts.contains(path);
                (is_edited(&path) || other_file_form(&path).is_some_and(|path| is_edited(&path)))
                    .then_some(row)
            }));
        }
        let mut read = BTreeSet::new();
        for row in rows.iter().chain(&edited) {
            let mut line = Some(*row);
            while let Some(row) = line.filter(|row| read.insert(*row)) {
                line = structure.instances[row].parent_index;
            }
        }
        let read = Vec::from_iter(read);
        let instances = decode_rows_with_structure(store, &structure.instances, &read)?;
        let instances = read.into_iter().zip(instances).collect::<BTreeMap<_, _>>();
        sides.push((rows, edited, instances));
    }
    for (at, (rows, edited, instances)) in sides.iter().enumerate() {
        let (others, _, other_instances) = &sides[1 - at];
        let others = (others.iter())
            .map(|row| (&other_instances[row].settings_id, &other_instances[row]))
            .collect::<HashMap<_, _>>();
        let texts = edited.iter().map(|row| (row, true));
        for (row, is_text) in rows.iter().map(|row| (row, false)).chain(texts) {
            let line = std::iter::successors(Some(&instances[row]), |instance| {
                instances.get(&instance.parent_index?)
            });
            let line = line.collect::<Vec<_>>();
            let names = line.iter().rev().map(|row| row.name.clone());
            let mut place = holders.iter().cloned().chain(names).collect::<Vec<_>>();
            let differs = |attribute: bool, name: &str| {
                let value = |row: &SettingsBytecodeInstance| match attribute {
                    true => row.attributes.get(name).cloned(),
                    false => row.properties.get(name).cloned(),
                };
                if is_text {
                    return !attribute && name == "Source";
                }
                let other = others.get(&line[0].settings_id);
                other.is_none_or(|other| value(other) != value(line[0]))
            };
            for rule in rules {
                let (attribute, name) = match (&rule.property, &rule.attribute) {
                    (Some(name), _) => (false, name),
                    (None, Some(name)) => (true, name),
                    (None, None) => continue,
                };
                let allowed = match attribute {
                    true => filter_allows_attribute,
                    false => filter_allows_property,
                };
                let rule = std::slice::from_ref(rule);
                if differs(attribute, name)
                    && !judged(line[0], &place, |_, candidate| {
                        allowed(rule, FilterDirection::StudioToFiles, candidate, name)
                    })?
                {
                    return Ok(true);
                }
            }
            for row in line {
                if !judged(row, &place, |_, candidate| {
                    filter_allows_instance(rules, FilterDirection::StudioToFiles, candidate)
                })? {
                    return Ok(true);
                }
                place.pop();
            }
        }
    }
    Ok(false)
}

/// The rules of the project at `root` that can keep a whole instance out.
pub(super) fn rules_of_instances(root: &Path) -> Result<Option<Vec<FilterRule>>> {
    let rules = crate::editor::sync::files_to_studio_filter_rules(root)?;
    Ok(rules.filter(|rules| {
        let mut rules = rules.iter();
        rules.any(|rule| rule.property.is_none() && rule.attribute.is_none())
    }))
}

impl KeptOut {
    /// Gives `both` the scripts left out as the `last` sync has them, but for
    /// those its stores `settled`, and answers which those are.
    pub(super) fn put_back(
        &self,
        both: &mut std::borrow::Cow<'_, ProjectSnapshot>,
        last: &ProjectSnapshot,
        settled: impl Fn(&Path) -> bool,
    ) -> Vec<PathBuf> {
        let scripts = self.scripts.iter().filter(|path| !settled(path));
        let scripts = scripts.cloned().collect::<Vec<_>>();
        if !scripts.is_empty() {
            overlay(both.to_mut(), last, scripts.iter());
        }
        scripts
    }

    /// Of what differs between the `files` and Studio, which the `last` sync
    /// left otherwise.
    pub(super) fn of(
        context: &BoundContext,
        rules: Option<&[FilterRule]>,
        [last, files, studio]: [&ProjectSnapshot; 3],
        (settled, differences): (&BTreeMap<PathBuf, FileBytes>, &HashSet<PathBuf>),
    ) -> Result<Self> {
        let mut out = Self::default();
        let Some(rules) = rules else {
            return Ok(out);
        };
        let root = Path::new(&context.root);
        let services = services_for_snapshot_paths(context, differences);
        let (mut known, mut above) = (HashSet::new(), HashSet::new());
        let stores = (studio.entries.keys())
            .filter(|path| is_store_path(path))
            .filter_map(|path| Some((path, store_target(path)?)))
            .filter(|(_, target)| target.first().is_some_and(|name| services.contains(name)))
            .collect::<Vec<_>>();
        for (path, target) in &stores {
            let Some((name, holders)) = target.split_last() else {
                continue;
            };
            let now = settled.get(*path).cloned().map(SnapshotEntry::File);
            let now = now.as_ref().or_else(|| files.entries.get(*path));
            let was = (last.entries.get(*path)).or_else(|| studio.entries.get(*path));
            let (Some(SnapshotEntry::File(now)), Some(SnapshotEntry::File(was))) = (now, was)
            else {
                continue;
            };
            // Studio has numbers of its own for its instances.
            let named = |side: &FileBytes| -> Result<SnapshotEntry> {
                let side = match differences.contains(*path) && !pair_off(side, now) {
                    true => under_ids_of(now, side)?.map_or_else(|| side.clone(), FileBytes::from),
                    false => side.clone(),
                };
                Ok(SnapshotEntry::File(side))
            };
            let (now, was) = (SnapshotEntry::File(now.clone()), named(was)?);
            let there = match studio.entries.get(*path) {
                Some(SnapshotEntry::File(there)) => Some(named(there)?),
                _ => None,
            };
            let sides = [
                (Some(&was), last),
                (there.as_ref(), studio),
                (Some(&now), files),
            ];
            let mut ids = HashSet::new();
            let mut scripts = Vec::new();
            for (store, side) in sides {
                let document = settings_document(store)?;
                let places = build_editor_instance_paths(&document, name);
                for (instance, place) in document.instances.iter().zip(places) {
                    let Some(place) = place else {
                        continue;
                    };
                    let place = [holders, &place.path_segments].concat();
                    if !allows(rules, instance, &place)? {
                        ids.insert(instance.settings_id.clone());
                        above.insert(place);
                    }
                }
                let named = script_paths_of(&document, path)?;
                scripts.extend(paths_as_held(named, |path| side.entries.contains_key(path)));
            }
            for (id, script) in scripts {
                if ids.contains(&id) && differences.contains(&script) {
                    out.scripts.insert(script.clone());
                }
                known.insert(script);
            }
            if differences.contains(*path)
                && let (SnapshotEntry::File(was), SnapshotEntry::File(now)) = (&was, &now)
                && let Some(both) = without_changes_of([was, now], &ids)?
            {
                out.stores.insert((*path).clone(), both);
            }
        }
        // A new script has its file before it has a row in a store.
        for (store, folder) in script_folders(root, stores.iter().map(|(path, _)| *path)) {
            let Some(target) = store_target(store) else {
                continue;
            };
            let new = (differences.iter())
                .filter(|path| is_source_path(path) && path.starts_with(&folder))
                .filter(|path| !known.contains(*path));
            for path in new {
                let (folder, file) = (root.join(&folder), root.join(path));
                let Some(spec) =
                    infer_editor_source_path_spec_in_service(&folder, &target[0], &file)
                else {
                    continue;
                };
                let script = SettingsBytecodeInstance::new(
                    String::new(),
                    spec.instance_name.clone(),
                    spec.class_name.clone(),
                    None,
                );
                let place = [&target[..], &spec.path_segments[1..]].concat();
                let is_below = (1..place.len()).any(|depth| above.contains(&place[..depth]));
                if is_below || !allows(rules, &script, &place)? {
                    out.scripts.insert(path.clone());
                }
            }
        }
        Ok(out)
    }
}

/// The files of a push that `filters` let go in part.
pub(super) struct LeftOut {
    /// What both sides hold once it went.
    pub(super) both: ProjectSnapshot,
    /// Where the files hold something else.
    pub(super) paths: HashSet<PathBuf>,
}

impl LeftOut {
    /// Of a push that makes the `files` of the `last` sync's, from which they
    /// differ at `differences`. `None` where all of it goes.
    pub(super) fn of(
        context: &BoundContext,
        [last, files]: [&ProjectSnapshot; 2],
        differences: &HashSet<PathBuf>,
    ) -> Result<Option<Self>> {
        let Some(rules) = rules_of_instances(Path::new(&context.root))? else {
            return Ok(None);
        };
        let none = BTreeMap::new();
        let KeptOut { stores, scripts } = KeptOut::of(
            context,
            Some(&rules),
            [last, files, last],
            (&none, differences),
        )?;
        let mut both = files.clone();
        overlay(&mut both, last, scripts.iter());
        for (path, store) in stores {
            let store = SnapshotEntry::File(store);
            let named = |store: Option<&SnapshotEntry>, sides: &[&ProjectSnapshot]| {
                let held = |path: &Path| sides.iter().any(|side| side.entries.contains_key(path));
                let names = script_paths_of(&scripts_document(store)?, &path)?;
                anyhow::Ok(paths_as_held(names, held))
            };
            let was = named(last.entries.get(&path), &[last])?;
            let now = named(files.entries.get(&path), &[files])?;
            let stands = named(Some(&store), &[last, files])?;
            // One below something that is left out has its file there.
            for file in was.values().chain(now.values()) {
                both.entries.remove(file);
            }
            for (id, script) in stands {
                let sent = now.get(&id).filter(|file| !scripts.contains(*file));
                let text = (sent.and_then(|file| files.entries.get(file)))
                    .or_else(|| last.entries.get(was.get(&id)?));
                both.entries
                    .extend(text.cloned().map(|text| (script, text)));
            }
            both.entries.insert(path, store);
        }
        let paths = files.unlike(&both).cloned().collect::<HashSet<_>>();
        Ok((!paths.is_empty()).then_some(Self { both, paths }))
    }
}

fn overlay<'a>(
    target: &mut ProjectSnapshot,
    source: &ProjectSnapshot,
    paths: impl Iterator<Item = &'a PathBuf>,
) {
    for path in paths {
        match source.entries.get(path) {
            Some(entry) => target.entries.insert(path.clone(), entry.clone()),
            None => target.entries.remove(path),
        };
    }
}

/// Whether the project at `root` has rules that can keep an instance out.
pub(super) fn keeps_instances_out(root: &Path) -> Result<bool> {
    Ok(rules_of_instances(root)?.is_some())
}

/// What the `files` hold once Studio has `now` of what was to be `both`.
fn with_own_writes(
    path: &Path,
    [both, now, files]: [Option<&SnapshotEntry>; 3],
) -> Result<Option<SnapshotEntry>> {
    if let [
        Some(SnapshotEntry::File(both)),
        Some(SnapshotEntry::File(now)),
        Some(SnapshotEntry::File(held)),
    ] = [both, now, files]
        && is_store_path(path)
        && both != now
        && let Some(after) = edits_beside_own_changes([both, now, held])?
    {
        return Ok(Some(SnapshotEntry::file(after)));
    }
    Ok(files.cloned())
}

/// Puts what a push wrote to the stores at `paths`, which were to be as in
/// `both`, into the files at `root` as they are now, and has `written` say what
/// that makes of the `files` it found.
pub(super) fn write_beside(
    root: &Path,
    paths: &HashSet<PathBuf>,
    [both, files]: [&ProjectSnapshot; 2],
    written: &mut ProjectSnapshot,
) -> Result<()> {
    for path in paths {
        let Some(now) = written.entries.get(path).cloned() else {
            continue;
        };
        let beside =
            |held: Option<&_>| with_own_writes(path, [both.entries.get(path), Some(&now), held]);
        let file = root.join(path);
        let _lock = crate::bytecode::acquire_settings_file_lock(&file)?;
        let held = reach(&file, |at| unless_gone(fs::read(at)))?.map(SnapshotEntry::file);
        if let Some(SnapshotEntry::File(after)) = beside(held.as_ref())?
            && held != Some(SnapshotEntry::File(after.clone()))
        {
            crate::system::files::atomic_write_file(&file, &after)?;
        }
        match beside(files.entries.get(path))? {
            Some(after) => written.entries.insert(path.clone(), after),
            None => written.entries.remove(path),
        };
    }
    Ok(())
}

/// What a comparison of both sides leaves out of its push.
#[derive(Default)]
pub(super) struct LeftAtStart {
    /// Studio under the ids of the files where something is left out.
    pub(super) there: Option<ProjectSnapshot>,
    /// What is merged at `paths` with what is left out, as the files get it.
    pub(super) files: ProjectSnapshot,
    pub(super) paths: HashSet<PathBuf>,
}

impl LeftAtStart {
    /// Has the `merged` files be what both sides hold after it, and the
    /// `changes` of Studio what goes there.
    pub(super) fn take(
        context: &BoundContext,
        studio: &ProjectSnapshot,
        merged: &mut ProjectSnapshot,
        changes: &mut MergeChanges,
    ) -> Result<Self> {
        if changes.studio.is_empty() || !keeps_instances_out(Path::new(&context.root))? {
            return Ok(Self::default());
        }
        let named = with_the_files_ids(
            merged,
            studio,
            (
                |_: &Path| None,
                |path: &Path| match merged.entries.get(path) {
                    Some(SnapshotEntry::File(bytes)) => Some(bytes.clone()),
                    _ => None,
                },
            ),
        );
        let Some(LeftOut { both, paths }) =
            LeftOut::of(context, [&named, merged], &changes.studio)?
        else {
            return Ok(Self::default());
        };
        let mut there = studio.clone();
        overlay(&mut there, &named, paths.iter());
        for path in &paths {
            changes.let_go_of(path);
            let sides = [&there, &both].map(|side| side.entries.get(path));
            match entries_equivalent(path, sides[0], sides[1]) {
                true => changes.studio.remove(path),
                false => changes.studio.insert(path.clone()),
            };
        }
        let mut files = std::mem::replace(merged, both);
        files.entries.retain(|path, _| paths.contains(path));
        Ok(Self {
            there: Some(there),
            files,
            paths,
        })
    }

    /// What `merged` holds where something is left out.
    pub(super) fn held_by(&self, merged: &ProjectSnapshot) -> ProjectSnapshot {
        let mut held = ProjectSnapshot::default();
        overlay(&mut held, merged, self.paths.iter());
        held
    }

    /// What Studio has of a push: what the `files` hold, or what is `merged`
    /// where that leaves something out.
    pub(super) fn pushed<'a>(
        &self,
        [files, merged]: [&'a ProjectSnapshot; 2],
    ) -> &'a ProjectSnapshot {
        if self.paths.is_empty() { files } else { merged }
    }

    /// `publish_captured_studio` beside what is left out.
    pub(super) fn publish(
        &self,
        (context, bridge): (&BoundContext, &BridgeServer),
        (stage, mut studio, guard): (ExportProjectStage, ProjectSnapshot, &StudioChangeGuard),
        paths: &HashSet<PathBuf>,
        [merged, editor]: [&ProjectSnapshot; 2],
    ) -> Result<ProjectSnapshot> {
        if !self.stage(&stage, paths, [merged; 2])? {
            return publish_captured_studio(context, bridge, stage, studio, guard, paths, editor);
        }
        overlay(&mut studio, merged, self.paths.iter());
        publish_studio_paths(context, stage, paths, editor)?;
        Ok(studio)
    }

    /// Takes what a push made of the `sent` stores, which `merged` holds now,
    /// into the files', and names those.
    pub(super) fn take_written(
        &mut self,
        sent: &ProjectSnapshot,
        merged: &ProjectSnapshot,
    ) -> Result<Vec<PathBuf>> {
        let mut written = Vec::new();
        for path in &self.paths {
            let [was, now] = [sent, merged].map(|side| side.entries.get(path));
            if was == now {
                continue;
            }
            if let Some(after) = with_own_writes(path, [was, now, self.files.entries.get(path)])? {
                self.files.entries.insert(path.clone(), after);
                written.push(path.clone());
            }
        }
        Ok(written)
    }

    /// Puts the files among the `published` into the `stage`, with what Studio
    /// made of the `merged` ones, as `now` has it. Whether there are any.
    pub(super) fn stage(
        &self,
        stage: &ExportProjectStage,
        published: &HashSet<PathBuf>,
        [merged, now]: [&ProjectSnapshot; 2],
    ) -> Result<bool> {
        let paths = published.intersection(&self.paths).cloned();
        let paths = paths.collect::<HashSet<_>>();
        let mut files = ProjectSnapshot::default();
        for path in &paths {
            let [both, now, held] = [merged, now, &self.files].map(|side| side.entries.get(path));
            let held = with_own_writes(path, [both, now, held])?;
            files
                .entries
                .extend(held.map(|entry| (path.clone(), entry)));
        }
        apply_snapshot_paths(&stage.project_root, &paths, &files)?;
        Ok(!paths.is_empty())
    }
}
