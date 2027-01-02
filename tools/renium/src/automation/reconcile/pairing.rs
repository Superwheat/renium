use super::lost_stores::are_script_and_folder;
use super::*;

pub(super) mod twins;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct StructuralPart {
    pub(crate) name: String,
    pub(crate) class_name: String,
    pub(crate) ordinal: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PairingPart {
    pub(crate) name: String,
    pub(crate) ordinal: usize,
}

pub(crate) type PathId = usize;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PathNode<P> {
    pub(crate) parent: Option<PathId>,
    pub(crate) part: P,
}

pub(crate) struct PathInterner<P> {
    pub(crate) nodes: Vec<PathNode<P>>,
    pub(crate) ids: HashMap<PathNode<P>, PathId>,
}

impl<P> PathInterner<P>
where
    P: Clone + Eq + std::hash::Hash,
{
    pub(crate) fn new() -> Self {
        Self {
            nodes: Vec::new(),
            ids: HashMap::new(),
        }
    }

    pub(crate) fn intern(&mut self, parent: Option<PathId>, part: P) -> PathId {
        let node = PathNode { parent, part };
        if let Some(id) = self.ids.get(&node) {
            return *id;
        }
        let id = self.nodes.len();
        self.nodes.push(node.clone());
        self.ids.insert(node, id);
        id
    }

    pub(crate) fn find(&self, parent: Option<PathId>, part: &P) -> Option<PathId> {
        self.ids
            .get(&PathNode {
                parent,
                part: part.clone(),
            })
            .copied()
    }

    pub(crate) fn node(&self, id: PathId) -> &PathNode<P> {
        &self.nodes[id]
    }
}

pub(crate) fn intern_paths<P>(
    document: &SettingsBytecode,
    ordinals: &[usize],
    interner: &mut PathInterner<P>,
    make_part: impl Fn(&SettingsBytecodeInstance, usize) -> P,
) -> Vec<PathId>
where
    P: Clone + Eq + std::hash::Hash,
{
    let mut ids = vec![None; document.instances.len()];
    let mut chain = Vec::new();
    for start in 0..document.instances.len() {
        if ids[start].is_some() {
            continue;
        }
        chain.clear();
        let mut current = start;
        let mut parent_id = loop {
            if let Some(id) = ids[current] {
                break Some(id);
            }
            chain.push(current);
            let Some(parent) = document.instances[current].parent_index else {
                break None;
            };
            current = parent;
        };
        while let Some(index) = chain.pop() {
            let id = interner.intern(
                parent_id,
                make_part(&document.instances[index], ordinals[index]),
            );
            ids[index] = Some(id);
            parent_id = Some(id);
        }
    }
    ids.into_iter().map(Option::unwrap).collect()
}

pub(crate) fn structural_path_ids(
    document: &SettingsBytecode,
    interner: &mut PathInterner<StructuralPart>,
) -> Vec<PathId> {
    let mut ordinals = Vec::with_capacity(document.instances.len());
    let mut counts = HashMap::<(Option<usize>, &str, &str), usize>::new();
    for instance in &document.instances {
        let count = counts
            .entry((
                instance.parent_index,
                instance.name.as_str(),
                instance.class_name.as_str(),
            ))
            .and_modify(|value| *value += 1)
            .or_insert(1);
        ordinals.push(*count);
    }
    intern_paths(document, &ordinals, interner, |instance, ordinal| {
        StructuralPart {
            name: instance.name.clone(),
            class_name: instance.class_name.clone(),
            ordinal,
        }
    })
}

pub(crate) fn pairing_path_ids(
    document: &SettingsBytecode,
    interner: &mut PathInterner<PairingPart>,
) -> Vec<PathId> {
    let mut ordinals = Vec::with_capacity(document.instances.len());
    let mut counts = HashMap::<(Option<usize>, &str), usize>::new();
    for instance in &document.instances {
        let ordinal = counts
            .entry((instance.parent_index, instance.name.as_str()))
            .and_modify(|value| *value += 1)
            .or_insert(1);
        ordinals.push(*ordinal);
    }
    intern_paths(document, &ordinals, interner, |instance, ordinal| {
        PairingPart {
            name: instance.name.clone(),
            ordinal,
        }
    })
}

/// Re-key parents before descendants for both structural and class-check paths.
/// Matched instances use the editor's actual key, including identity-locked twins.
fn resolved_path_ids<P: Clone + Eq + std::hash::Hash>(
    document: &SettingsBytecode,
    original: &[PathId],
    editor: &[PathId],
    partners: &[Option<usize>],
    interner: &mut PathInterner<P>,
    set_ordinal: impl Fn(&mut P, usize),
) -> Vec<PathId> {
    let mut keys = vec![None; original.len()];
    // Reserve every published partner before assigning any unmatched sibling.
    let mut occupied = partners
        .iter()
        .flatten()
        .map(|&target| editor[target])
        .collect::<HashSet<_>>();
    let mut chain = Vec::new();
    for start in 0..keys.len() {
        let mut current = Some(start);
        while let Some(index) = current {
            if keys[index].is_some() {
                break;
            }
            chain.push(index);
            current = document.instances[index].parent_index;
        }
        while let Some(index) = chain.pop() {
            let key = partners[index]
                .map(|target| editor[target])
                .unwrap_or_else(|| {
                    let parent = document.instances[index]
                        .parent_index
                        .and_then(|parent| keys[parent]);
                    let mut part = interner.node(original[index]).part.clone();
                    let mut key = interner.intern(parent, part.clone());
                    if occupied.contains(&key) {
                        // All ordinary ordinals are bounded by document size.
                        set_ordinal(&mut part, original.len() + editor.len() + index + 1);
                        key = interner.intern(parent, part);
                    }
                    assert!(occupied.insert(key), "unmatched pairing key collision");
                    key
                });
            keys[index] = Some(key);
        }
    }
    let keys = keys.into_iter().map(Option::unwrap).collect::<Vec<_>>();
    assert_unique_path_ids(&keys);
    keys
}

fn assert_unique_path_ids(keys: &[PathId]) {
    assert_eq!(
        keys.iter().collect::<HashSet<_>>().len(),
        keys.len(),
        "first-pairing paths must be unique before indexing"
    );
}

fn first_pairing_id_remap(
    editor: &SettingsBytecode,
    studio: &SettingsBytecode,
    partners: &[Option<usize>],
) -> HashMap<String, String> {
    let mut remap = partners
        .iter()
        .enumerate()
        .filter_map(|(source, target)| {
            target.map(|target| {
                (
                    studio.instances[source].settings_id.clone(),
                    editor.instances[target].settings_id.clone(),
                )
            })
        })
        .collect::<HashMap<_, _>>();
    let editor_ids = editor
        .instances
        .iter()
        .map(|instance| instance.settings_id.as_str())
        .collect::<HashSet<_>>();
    let mut all_ids = editor_ids
        .iter()
        .copied()
        .chain(
            studio
                .instances
                .iter()
                .map(|instance| instance.settings_id.as_str()),
        )
        .map(str::to_owned)
        .collect::<HashSet<_>>();
    let mut seed = crate::bytecode::edit::fresh_id_start(all_ids.len());
    for (source, target) in partners.iter().enumerate() {
        let id = &studio.instances[source].settings_id;
        if target.is_none() && editor_ids.contains(id.as_str()) {
            remap.insert(
                id.clone(),
                crate::bytecode::edit::next_editor_settings_id_fast(&mut all_ids, &mut seed),
            );
        }
    }
    remap
}

pub(crate) fn align_observation_ids_to_baseline(
    baseline: &SettingsBytecode,
    observed: &mut SettingsBytecode,
) {
    align_settings_ids_to_reference(baseline, observed);
}

/// The same for the files, where an instance whose class they changed is still
/// the one of its identity: what it holds tells it as if it had kept its class.
pub(super) fn align_editor_ids_to_baseline(
    baseline: &SettingsBytecode,
    editor: &mut SettingsBytecode,
) {
    let changed = other_classes(baseline, editor)
        .filter(|(synced, row)| synced.name == editor.instances[*row].name)
        .map(|(synced, row)| (row, synced.class_name.clone()))
        .collect::<Vec<_>>();
    let own = changed
        .into_iter()
        .map(|(row, class)| {
            let own = std::mem::replace(&mut editor.instances[row].class_name, class);
            (row, own)
        })
        .collect::<Vec<_>>();
    align_settings_ids_to_reference(baseline, editor);
    for (row, own) in own {
        editor.instances[row].class_name = own;
    }
}

/// The rows of `editor` whose identity the last sync had for another class.
fn other_classes<'a>(
    baseline: &'a SettingsBytecode,
    editor: &'a SettingsBytecode,
) -> impl Iterator<Item = (&'a SettingsBytecodeInstance, usize)> {
    let synced = baseline
        .instances
        .iter()
        .map(|instance| (instance.settings_id.as_str(), instance))
        .collect::<HashMap<_, _>>();
    (editor.instances.iter().enumerate()).filter_map(move |(row, instance)| {
        let synced = *synced.get(instance.settings_id.as_str())?;
        (synced.class_name != instance.class_name).then_some((synced, row))
    })
}

/// The identities the files give to another instance than the last sync did: a
/// store numbers fresh identities from its size, so a replaced subtree can
/// reuse them. Another name with another class tells them apart; one name with
/// another class is an instance whose class changed.
pub(super) fn reassigned_ids<'a>(
    baseline: &'a SettingsBytecode,
    editor: &'a SettingsBytecode,
) -> impl Iterator<Item = &'a str> {
    other_classes(baseline, editor)
        .map(|(synced, row)| (synced, &editor.instances[row]))
        .filter(|(synced, instance)| synced.name != instance.name)
        .map(|(_, instance)| instance.settings_id.as_str())
}

/// Gives a reassigned identity's new instance a fresh one before pairing, so
/// that the baseline's instance is merged as removed instead of as replaced in
/// place by a stranger.
pub(crate) fn release_reassigned_editor_ids(
    baseline: &SettingsBytecode,
    editor: &mut SettingsBytecode,
    studio: &SettingsBytecode,
    referenced_elsewhere: &HashSet<String>,
) {
    // A reference from another store names the identity as the files author
    // it; renaming it here would leave that reference behind, so such an
    // identity keeps the alignment it had.
    let reassigned = reassigned_ids(baseline, editor)
        .filter(|id| !referenced_elsewhere.contains(*id))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if reassigned.is_empty() {
        return;
    }
    let mut all_ids = baseline
        .instances
        .iter()
        .chain(&editor.instances)
        .chain(&studio.instances)
        .map(|instance| instance.settings_id.clone())
        .collect::<HashSet<_>>();
    let mut seed = crate::bytecode::edit::fresh_id_start(all_ids.len());
    let remap = reassigned
        .into_iter()
        .map(|id| {
            let fresh =
                crate::bytecode::edit::next_editor_settings_id_fast(&mut all_ids, &mut seed);
            (id, fresh)
        })
        .collect::<HashMap<_, _>>();
    let service = store_service(editor).map(str::to_string);
    for instance in &mut editor.instances {
        if let Some(id) = remap.get(&instance.settings_id) {
            instance.settings_id.clone_from(id);
        }
        remap_record_reference_ids(&mut instance.properties, &remap, service.as_deref());
        remap_record_reference_ids(&mut instance.attributes, &remap, service.as_deref());
    }
}

pub(crate) fn align_new_instance_ids(
    baseline: &SettingsBytecode,
    editor: &SettingsBytecode,
    studio: &mut SettingsBytecode,
) -> Result<()> {
    let baseline_ids = baseline
        .instances
        .iter()
        .map(|instance| instance.settings_id.as_str())
        .collect::<HashSet<_>>();
    let holds_new = |document: &SettingsBytecode| {
        let mut ids = document.instances.iter().map(|row| &row.settings_id);
        ids.any(|id| !baseline_ids.contains(id.as_str()))
    };
    if !holds_new(editor) || !holds_new(studio) {
        return Ok(());
    }
    let mut interner = PathInterner::new();
    let editor_keys = structural_path_ids(editor, &mut interner);
    let studio_keys = structural_path_ids(studio, &mut interner);
    let editor_by_key = editor_keys
        .iter()
        .copied()
        .enumerate()
        .map(|(index, key)| (key, index))
        .collect::<HashMap<_, _>>();
    let studio_by_key = studio_keys
        .iter()
        .copied()
        .enumerate()
        .map(|(index, key)| (key, index))
        .collect::<HashMap<_, _>>();
    let editor_persistent = persistent_identity_index(editor);
    let studio_persistent = persistent_identity_index(studio);
    let persistent_pairs = studio
        .instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| {
            let id = persistent_identity(instance)?;
            if studio_persistent.get(id) != Some(&Some(index)) {
                return None;
            }
            let target = editor_persistent.get(id).copied().flatten()?;
            (editor.instances[target].class_name == instance.class_name).then_some((index, target))
        })
        .collect::<HashMap<_, _>>();
    let persistent_targets = persistent_pairs.values().copied().collect::<HashSet<_>>();
    let editor_index_by_id = editor
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.as_str(), index))
        .collect::<HashMap<_, _>>();
    // Ordinal pairing alone resolves references inside the values compared below.
    let provisional = studio_keys
        .iter()
        .copied()
        .enumerate()
        .filter_map(|(studio_index, key)| {
            let editor_index = persistent_pairs.get(&studio_index).copied().or_else(|| {
                editor_by_key
                    .get(&key)
                    .copied()
                    .filter(|index| !persistent_targets.contains(index))
            })?;
            let editor_id = editor.instances[editor_index].settings_id.as_str();
            let studio_id = studio.instances[studio_index].settings_id.as_str();
            (!baseline_ids.contains(editor_id)
                && !baseline_ids.contains(studio_id)
                && editor_id != studio_id)
                .then(|| (studio_id.to_string(), editor_id.to_string()))
        })
        .collect::<HashMap<_, _>>();
    let service = store_service(studio).map(str::to_string);
    let observed_record = |studio_index: usize| {
        let observed = &studio.instances[studio_index];
        let mut properties = observed.properties.clone();
        let mut attributes = observed.attributes.clone();
        remap_record_reference_ids(&mut properties, &provisional, service.as_deref());
        remap_record_reference_ids(&mut attributes, &provisional, service.as_deref());
        (properties, attributes)
    };
    let records_equal = |editor_index: usize, record: &(Map<String, Value>, Map<String, Value>)| {
        let desired = &editor.instances[editor_index];
        reconciliation_store_maps_equal(
            service.as_deref(),
            &desired.class_name,
            &desired.properties,
            &record.0,
        ) && reconciliation_store_values_map_equal(
            service.as_deref(),
            &desired.attributes,
            &record.1,
        )
    };
    fn slot_available(
        editor: &SettingsBytecode,
        editor_index: usize,
        class_name: &str,
        persistent_targets: &HashSet<usize>,
        baseline_ids: &HashSet<&str>,
        claimed: &HashSet<String>,
    ) -> bool {
        let desired = &editor.instances[editor_index];
        !persistent_targets.contains(&editor_index)
            && !baseline_ids.contains(desired.settings_id.as_str())
            && !claimed.contains(&desired.settings_id)
            && desired.class_name == class_name
    }
    // Parents pair before their children, so a subtree follows a parent that
    // matched a differently ordered sibling instead of the slot at its ordinal.
    let mut depth = vec![0usize; studio.instances.len()];
    for (index, slot) in depth.iter_mut().enumerate() {
        let mut current = index;
        let mut level = 0;
        while let Some(parent) = studio.instances[current].parent_index {
            level += 1;
            current = parent;
            if level > studio.instances.len() {
                break;
            }
        }
        *slot = level;
    }
    let mut order = (0..studio.instances.len()).collect::<Vec<_>>();
    order.sort_by_key(|index| depth[*index]);
    let mut editor_key_of = HashMap::<PathId, PathId>::new();
    let mut remap = HashMap::<String, String>::new();
    let mut claimed = HashSet::<String>::new();
    let mut unmatched = Vec::new();
    for studio_index in order {
        let key = studio_keys[studio_index];
        let node = interner.node(key);
        let mapped_parent = node
            .parent
            .map(|parent| editor_key_of.get(&parent).copied().unwrap_or(parent));
        let observed = &studio.instances[studio_index];
        let studio_id = observed.settings_id.as_str();
        if baseline_ids.contains(studio_id) {
            if let Some(editor_index) = editor_index_by_id.get(studio_id).copied() {
                editor_key_of.insert(key, editor_keys[editor_index]);
            }
            continue;
        }
        // A unique engine identity remains valid across source edits and sibling
        // reordering. Only structural fallback candidates need value evidence.
        if let Some(editor_index) = persistent_pairs.get(&studio_index).copied() {
            let editor_id = editor.instances[editor_index].settings_id.as_str();
            editor_key_of.insert(key, editor_keys[editor_index]);
            if !baseline_ids.contains(editor_id) && editor_id != studio_id {
                claimed.insert(editor_id.to_string());
                remap.insert(studio_id.to_string(), editor_id.to_string());
            }
            continue;
        }
        let ordinal_partner = interner
            .find(mapped_parent, &node.part)
            .and_then(|sibling| editor_by_key.get(&sibling).copied());
        if let Some(editor_index) = ordinal_partner
            && editor.instances[editor_index].settings_id == studio_id
        {
            editor_key_of.insert(key, editor_keys[editor_index]);
            continue;
        }
        // A script without its file is a folder, so that is no other instance.
        let other_kind = ["Folder", "Script", "LocalScript", "ModuleScript"]
            .into_iter()
            .filter(|_| ordinal_partner.is_none() && node.part.ordinal == 1)
            .find_map(|class_name| {
                let mut part = node.part.clone();
                part.class_name = class_name.to_string();
                let taken = interner.find(node.parent, &part);
                if taken.is_some_and(|taken| studio_by_key.contains_key(&taken)) {
                    return None;
                }
                let sibling = interner.find(mapped_parent, &part)?;
                let row = *editor_by_key.get(&sibling)?;
                let desired = &editor.instances[row];
                (are_script_and_folder(desired, observed)
                    && slot_available(
                        editor,
                        row,
                        class_name,
                        &persistent_targets,
                        &baseline_ids,
                        &claimed,
                    ))
                .then_some(row)
            });
        if let Some(editor_index) = other_kind {
            let editor_id = editor.instances[editor_index].settings_id.clone();
            editor_key_of.insert(key, editor_keys[editor_index]);
            claimed.insert(editor_id.clone());
            if editor_id != studio_id {
                remap.insert(studio_id.to_string(), editor_id);
            }
            continue;
        }
        let mut second = node.part.clone();
        second.ordinal = 2;
        // New identities are paired by their unique structural location, not by
        // value. Duplicate-name slots still require equivalent data: their
        // ordinal alone is not identity, and the same new duplicates can sit in
        // a different sibling order on each side.
        let duplicate_slot = node.part.ordinal > 1
            || interner
                .find(mapped_parent, &second)
                .is_some_and(|sibling| editor_by_key.contains_key(&sibling))
            || interner
                .find(node.parent, &second)
                .is_some_and(|sibling| studio_by_key.contains_key(&sibling));
        let record = observed_record(studio_index);
        let mut partner = ordinal_partner.filter(|editor_index| {
            slot_available(
                editor,
                *editor_index,
                &observed.class_name,
                &persistent_targets,
                &baseline_ids,
                &claimed,
            )
        });
        if duplicate_slot
            && partner.is_some_and(|editor_index| !records_equal(editor_index, &record))
        {
            partner = None;
        }
        if partner.is_none() && duplicate_slot {
            let mut probe = node.part.clone();
            for ordinal in 1.. {
                probe.ordinal = ordinal;
                let Some(sibling) = interner.find(mapped_parent, &probe) else {
                    break;
                };
                let Some(editor_index) = editor_by_key.get(&sibling).copied() else {
                    continue;
                };
                if slot_available(
                    editor,
                    editor_index,
                    &observed.class_name,
                    &persistent_targets,
                    &baseline_ids,
                    &claimed,
                ) && records_equal(editor_index, &record)
                {
                    partner = Some(editor_index);
                    break;
                }
            }
        }
        match partner {
            Some(editor_index) => {
                let editor_id = editor.instances[editor_index].settings_id.clone();
                editor_key_of.insert(key, editor_keys[editor_index]);
                claimed.insert(editor_id.clone());
                remap.insert(studio_id.to_string(), editor_id);
            }
            None if duplicate_slot => unmatched.push((studio_index, key, mapped_parent, record)),
            None => {}
        }
    }
    // Slots left without a partner are additions of their own side, unless both
    // sides keep unmatched siblings: then nothing tells an edit apart from a
    // new instance.
    for (studio_index, key, mapped_parent, record) in unmatched {
        let observed = &studio.instances[studio_index];
        let node = interner.node(key);
        let mut probe = node.part.clone();
        for ordinal in 1.. {
            probe.ordinal = ordinal;
            let Some(sibling) = interner.find(mapped_parent, &probe) else {
                break;
            };
            let Some(editor_index) = editor_by_key.get(&sibling).copied() else {
                continue;
            };
            if slot_available(
                editor,
                editor_index,
                &observed.class_name,
                &persistent_targets,
                &baseline_ids,
                &claimed,
            ) {
                let desired = &editor.instances[editor_index];
                let difference = first_record_difference(
                    &desired.class_name,
                    (&record.0, &record.1),
                    (&desired.properties, &desired.attributes),
                )
                .map(|difference| format!(" ({difference})"))
                .unwrap_or_default();
                bail!(
                    "Ambiguous new duplicate instances at {}; Studio was not changed{difference}",
                    render_structural_key(&interner, key)
                );
            }
        }
    }
    let targets = remap.values().cloned().collect::<HashSet<_>>();
    let mut all_ids = editor
        .instances
        .iter()
        .chain(&studio.instances)
        .map(|instance| instance.settings_id.clone())
        .collect::<HashSet<_>>();
    let mut seed = crate::bytecode::edit::fresh_id_start(all_ids.len());
    for instance in &studio.instances {
        let id = &instance.settings_id;
        if targets.contains(id) && !remap.contains_key(id) {
            remap.insert(
                id.clone(),
                crate::bytecode::edit::next_editor_settings_id_fast(&mut all_ids, &mut seed),
            );
        }
    }
    for instance in &mut studio.instances {
        if let Some(id) = remap.get(&instance.settings_id) {
            instance.settings_id.clone_from(id);
        }
        remap_record_reference_ids(&mut instance.properties, &remap, service.as_deref());
        remap_record_reference_ids(&mut instance.attributes, &remap, service.as_deref());
    }
    Ok(())
}

/// What a preference overwrote while aligning a first pairing. The merge
/// compares the aligned documents, so an overwritten side still has to be
/// written out, and a push into Studio needs the document Studio actually
/// holds rather than the overwritten copy.
#[derive(Default)]
pub(crate) struct FirstPairingAlignment {
    pub(crate) editor_overwritten: bool,
    pub(crate) studio_before: Option<SettingsBytecode>,
}

const WELD: &str = "AccessoryWeld";
const CONSTRAINT: &str = "AccessoryRigidConstraint";

/// Gives Studio's copy, aligned with the files', each weld of an accessory
/// that Studio replaced by a constraint. Says whether there was one.
pub(super) fn give_joints_studio_replaced(
    files: &SettingsBytecode,
    studio: &mut SettingsBytecode,
) -> bool {
    let places = (studio.instances.iter().enumerate())
        .map(|(place, instance)| (instance.settings_id.as_str(), place))
        .collect::<HashMap<_, _>>();
    let constrained = (studio.instances.iter())
        .filter(|joint| joint.class_name == "RigidConstraint" && joint.name == CONSTRAINT)
        .filter_map(|joint| joint.parent_index)
        .collect::<HashSet<_>>();
    let replaced = (files.instances.iter().enumerate())
        .filter(|(_, joint)| joint.class_name == "Weld" && joint.name == WELD)
        .filter(|(_, joint)| !places.contains_key(joint.settings_id.as_str()))
        .filter_map(|(row, joint)| {
            let handle = *places.get(settings_parent_id(files, row)?)?;
            let mut joint = joint.clone();
            joint.parent_index = Some(handle);
            constrained.contains(&handle).then_some(joint)
        })
        .collect::<Vec<_>>();
    let any = !replaced.is_empty();
    studio.instances.extend(replaced);
    any
}

/// Studio 0.746 replaces an accessory's `AccessoryWeld` with an
/// `AccessoryRigidConstraint` (and no-collision constraints) while it loads
/// a place. A weld the files still hold under a handle where Studio holds the
/// constraint and no weld is that migration, not an edit, so the first
/// pairing does not put it back; a pull then writes Studio's constraints.
pub(crate) fn drop_joints_studio_migrated(
    editor: &mut SettingsBytecode,
    studio: &SettingsBytecode,
) -> Vec<usize> {
    fn sibling_counts(document: &SettingsBytecode) -> HashMap<(Option<usize>, &str), usize> {
        let mut counts = HashMap::new();
        for instance in &document.instances {
            *counts
                .entry((instance.parent_index, instance.name.as_str()))
                .or_default() += 1;
        }
        counts
    }
    fn name_path(
        document: &SettingsBytecode,
        mut index: usize,
        counts: &HashMap<(Option<usize>, &str), usize>,
    ) -> Option<Vec<String>> {
        let mut path = Vec::new();
        for _ in 0..document.instances.len() {
            let instance = &document.instances[index];
            // A constraint under a same-named accessory cannot prove which
            // saved handle migrated. Leave ambiguity to ordinary pairing.
            if counts.get(&(instance.parent_index, instance.name.as_str())) != Some(&1) {
                return None;
            }
            path.push(instance.name.clone());
            match instance.parent_index {
                Some(parent) => index = parent,
                None => break,
            }
        }
        path.reverse();
        Some(path)
    }
    // Per handle: whether Studio holds the constraint, and whether it still
    // holds a weld.
    let mut handles = HashMap::<Vec<String>, (bool, bool)>::new();
    let studio_counts = sibling_counts(studio);
    for instance in &studio.instances {
        let Some(parent) = instance.parent_index else {
            continue;
        };
        let (constraint, weld) = match (instance.class_name.as_str(), instance.name.as_str()) {
            ("RigidConstraint", CONSTRAINT) => (true, false),
            ("Weld", WELD) => (false, true),
            _ => continue,
        };
        let Some(path) = name_path(studio, parent, &studio_counts) else {
            continue;
        };
        let entry = handles.entry(path).or_default();
        entry.0 |= constraint;
        entry.1 |= weld;
    }
    if handles.is_empty() {
        return Vec::new();
    }
    let editor_counts = sibling_counts(editor);
    let migrated = editor
        .instances
        .iter()
        .enumerate()
        .filter(|(_, instance)| {
            instance.class_name == "Weld"
                && instance.name == WELD
                && instance.parent_index.is_some_and(|parent| {
                    name_path(editor, parent, &editor_counts)
                        .is_some_and(|path| handles.get(&path) == Some(&(true, false)))
                })
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    crate::settings::instance::remove_instances_at_indices(editor, &migrated, true)
        .unwrap_or_default()
}

pub(crate) fn align_first_pairing(
    path: &Path,
    editor: &mut SettingsBytecode,
    studio: &mut SettingsBytecode,
    names: &mut [InstanceNames<'_>; 3],
    conflicts: &mut ConflictLog,
) -> FirstPairingAlignment {
    let shown = conflict_path(path);
    let mut alignment = FirstPairingAlignment::default();
    names[1].lose(&drop_joints_studio_migrated(editor, studio));
    align_settings_ids_to_reference(editor, studio);
    let mut structural_interner = PathInterner::new();
    let editor_keys = structural_path_ids(editor, &mut structural_interner);
    let original_studio_keys = structural_path_ids(studio, &mut structural_interner);
    let resolved = twins::resolve(editor, studio);
    let studio_keys = resolved_path_ids(
        studio,
        &original_studio_keys,
        &editor_keys,
        &resolved.partners,
        &mut structural_interner,
        |part, ordinal| part.ordinal = ordinal,
    );
    let mut pairing_interner = PathInterner::new();
    let editor_pairing_keys = pairing_path_ids(editor, &mut pairing_interner);
    let original_pairing_keys = pairing_path_ids(studio, &mut pairing_interner);
    let studio_pairing_keys = resolved_path_ids(
        studio,
        &original_pairing_keys,
        &editor_pairing_keys,
        &resolved.partners,
        &mut pairing_interner,
        |part, ordinal| part.ordinal = ordinal,
    );
    assert_unique_path_ids(&editor_keys);
    assert_unique_path_ids(&editor_pairing_keys);
    let editor_by_key = editor_keys
        .iter()
        .cloned()
        .enumerate()
        .map(|(index, key)| (key, index))
        .collect::<HashMap<_, _>>();
    let studio_by_key = studio_keys
        .iter()
        .cloned()
        .enumerate()
        .map(|(index, key)| (key, index))
        .collect::<HashMap<_, _>>();
    let stable_pairs = editor_by_key
        .iter()
        .filter_map(|(key, editor_index)| {
            studio_by_key.get(key).and_then(|studio_index| {
                (editor.instances[*editor_index].settings_id
                    == studio.instances[*studio_index].settings_id
                    || resolved.locked[*studio_index] == Some(*editor_index))
                .then_some(*key)
            })
        })
        .collect::<HashSet<_>>();
    let editor_by_pairing_key = editor_pairing_keys
        .iter()
        .cloned()
        .enumerate()
        .map(|(index, key)| (key, index))
        .collect::<HashMap<_, _>>();
    for (studio_index, key) in studio_pairing_keys.iter().enumerate() {
        if let Some(editor_index) = editor_by_pairing_key.get(key).copied()
            && editor.instances[editor_index].class_name
                != studio.instances[studio_index].class_name
        {
            let at = names[1].path(editor, editor_index);
            let [files, live] = [
                &editor.instances[editor_index],
                &studio.instances[studio_index],
            ]
            .map(|instance| json!(instance.class_name));
            conflicts.settle(
                Conflict::new(
                    ConflictKind::Pairing,
                    path,
                    values_sentence(
                        &format!("{shown} has different classes for {at}"),
                        None,
                        Some(&files),
                        Some(&live),
                    ),
                )
                .instance(&editor.instances[editor_index].settings_id, at)
                .field("ClassName")
                .values(None, Some(&files), Some(&live))
                .undecidable(),
            );
        }
    }
    let editor_key_by_id = editor
        .instances
        .iter()
        .zip(&editor_keys)
        .map(|(instance, key)| (instance.settings_id.clone(), key))
        .collect::<HashMap<_, _>>();
    let service = store_service(studio).map(str::to_string);
    // A persistent identity proves which instance moved; its pair's parent
    // and name are then fields like any other, each its own conflict below.
    // Only twins the pairing could not prove stay undecided here.
    for (index, (instance, key)) in studio.instances.iter().zip(&studio_keys).enumerate() {
        // The preliminary ID aligner can choose another equivalent twin. A
        // validated assignment supersedes that guess even when it kept the
        // original ordinal.
        if !resolved.proven[index]
            && editor_key_by_id
                .get(&instance.settings_id)
                .is_some_and(|editor_key| *editor_key != key)
        {
            let at = names[2].path(studio, index);
            let service = service.as_deref().unwrap_or("SERVICE");
            conflicts.settle(
                Conflict::new(
                    ConflictKind::Pairing,
                    path,
                    format!(
                        "{shown} has the same instance identity at different paths: {at}; one side's whole service settles it: `rbx lof`, then `rbx pl -s {service} --replace-local` (Studio's) or `rbx ps -s {service} --replace-studio` (the files'), then `rbx lon`"
                    ),
                )
                .instance(&instance.settings_id, at.clone())
                .discriminated("moved")
                .values(
                    None,
                    editor_key_by_id
                        .get(&instance.settings_id)
                        .map(|key| json!(names[1].path(editor, editor_by_key[*key])))
                        .as_ref(),
                    Some(&json!(at)),
                )
                .undecidable(),
            );
        }
    }

    let id_remap = first_pairing_id_remap(editor, studio, &resolved.partners);
    for instance in &mut studio.instances {
        if let Some(id) = id_remap.get(&instance.settings_id) {
            instance.settings_id.clone_from(id);
        }
        remap_record_reference_ids(&mut instance.properties, &id_remap, service.as_deref());
        remap_record_reference_ids(&mut instance.attributes, &id_remap, service.as_deref());
    }
    resolved.align_references(studio);
    crate::settings::equivalence::inherit_workspace_viewport_reference(editor, studio);
    align_reconciliation_protected_workspace_cameras(editor, studio);
    align_equivalent_values(editor, studio);
    protect_package_links(path, None, editor, studio, names, conflicts);

    for (key, editor_index) in &editor_by_key {
        let Some(studio_index) = studio_by_key.get(key).copied() else {
            continue;
        };
        if store_instances_equal(
            service.as_deref(),
            editor,
            *editor_index,
            studio,
            studio_index,
        ) {
            continue;
        }
        let node = structural_interner.node(*key);
        let duplicate_slot = if node.part.ordinal > 1 {
            true
        } else {
            let mut second = node.part.clone();
            second.ordinal = 2;
            structural_interner
                .find(node.parent, &second)
                .is_some_and(|second| {
                    editor_by_key.contains_key(&second) || studio_by_key.contains_key(&second)
                })
        };
        if duplicate_slot && !stable_pairs.contains(key) {
            let at = names[1].path(editor, *editor_index);
            conflicts.settle(
                Conflict::new(
                    ConflictKind::Pairing,
                    path,
                    format!("{shown} has ambiguous duplicate instances at {at}"),
                )
                .instance(&editor.instances[*editor_index].settings_id, at)
                .discriminated("duplicate")
                .undecidable(),
            );
            continue;
        }
        settle_first_pairing_values(
            path,
            (&mut *editor, *editor_index),
            (&mut *studio, studio_index),
            names,
            conflicts,
            &mut alignment,
        );
    }
    alignment
}

/// Settles what two records a first pairing matched hold differently, one
/// conflict per field. Where every field takes one side the whole record
/// does; otherwise each field takes its own side. A name and a parent are left
/// to the merge that follows, which meets the same conflict: settled here, a
/// name would give what stands below it other paths, and its conflicts other
/// ids.
fn settle_first_pairing_values(
    path: &Path,
    editor: (&mut SettingsBytecode, usize),
    studio: (&mut SettingsBytecode, usize),
    names: &[InstanceNames<'_>; 3],
    conflicts: &mut ConflictLog,
    alignment: &mut FirstPairingAlignment,
) {
    let (editor, editor_index) = editor;
    let (studio, studio_index) = studio;
    let at = names[1].path(editor, editor_index);
    let id = editor.instances[editor_index].settings_id.clone();
    let mut differences =
        instance_differences((editor, editor_index), (studio, studio_index), names);
    for difference in &mut differences {
        names[1].place(editor, difference.files.as_mut(), |id| {
            names[1].row(editor, id)
        });
        names[2].place(studio, difference.studio.as_mut(), |id| {
            names[2].row(studio, id)
        });
    }
    let on_both = place_on_both(&at, Some(&names[2].path(studio, studio_index)));
    let mut records = differences
        .iter()
        .map(|difference| {
            let subject = match difference.kind {
                ConflictKind::Property => format!("{on_both}: property {}", difference.field),
                ConflictKind::Attribute => format!("{on_both}: attribute {}", difference.field),
                other => format!("{on_both}: {}", other.name()),
            };
            let conflict = Conflict::new(
                difference.kind,
                path,
                values_sentence(
                    &subject,
                    None,
                    difference.files.as_ref(),
                    difference.studio.as_ref(),
                ),
            )
            .instance(&id, at.clone())
            .values(None, difference.files.as_ref(), difference.studio.as_ref());
            match difference.kind {
                ConflictKind::Property | ConflictKind::Attribute => {
                    conflict.field(&difference.field)
                }
                _ => conflict,
            }
        })
        .collect::<Vec<_>>();
    if records.is_empty() {
        records.push(
            Conflict::new(
                ConflictKind::Pairing,
                path,
                format!(
                    "{} has different values for {on_both}{}",
                    conflict_path(path),
                    describe_unlisted_difference(editor, editor_index, studio, studio_index)
                ),
            )
            .instance(&id, at.clone()),
        );
    }
    let mut sides = Vec::with_capacity(records.len());
    let mut open = Vec::new();
    for mut record in records {
        match conflicts.consult(&mut record, None) {
            Some(side) => sides.push(side),
            None => open.push(record),
        }
    }
    if !open.is_empty() {
        for record in open {
            conflicts.record(record);
        }
        return;
    }
    let toward =
        |side: ConflictSide, alignment: &mut FirstPairingAlignment, studio: &SettingsBytecode| {
            match side {
                ConflictSide::Editor if alignment.studio_before.is_none() => {
                    alignment.studio_before = Some(studio.clone());
                }
                ConflictSide::Studio => alignment.editor_overwritten = true,
                ConflictSide::Editor => {}
            }
        };
    if differences.is_empty() || sides.iter().all(|side| *side == sides[0]) {
        toward(sides[0], alignment, studio);
        match sides[0] {
            ConflictSide::Editor => {
                copy_settings_instance(editor, editor_index, studio, studio_index);
            }
            ConflictSide::Studio => {
                copy_settings_instance(studio, studio_index, editor, editor_index);
            }
        }
        return;
    }
    for (difference, side) in differences.iter().zip(sides) {
        toward(side, alignment, studio);
        match side {
            ConflictSide::Editor => {
                copy_field(difference, editor, editor_index, studio, studio_index)
            }
            ConflictSide::Studio => {
                copy_field(difference, studio, studio_index, editor, editor_index)
            }
        }
    }
}

/// Gives the target record the source's value of one field.
fn copy_field(
    difference: &FieldDifference,
    source: &SettingsBytecode,
    source_index: usize,
    target: &mut SettingsBytecode,
    target_index: usize,
) {
    let source = &source.instances[source_index];
    let target = &mut target.instances[target_index];
    let (from, to) = match difference.kind {
        ConflictKind::Class => {
            target.class_name.clone_from(&source.class_name);
            return;
        }
        ConflictKind::Property => (&source.properties, &mut target.properties),
        ConflictKind::Attribute => (&source.attributes, &mut target.attributes),
        _ => return,
    };
    match from.get(&difference.field) {
        Some(value) => {
            to.insert(difference.field.clone(), value.clone());
        }
        None => {
            to.remove(&difference.field);
        }
    }
}

pub(crate) fn protect_package_links(
    path: &Path,
    base: Option<&SettingsBytecode>,
    editor: &mut SettingsBytecode,
    studio: &mut SettingsBytecode,
    names: &[InstanceNames<'_>; 3],
    conflicts: &mut ConflictLog,
) {
    let shown = conflict_path(path);
    let mut refuse = |id: &str, at: String, detail: String| {
        conflicts.settle(
            Conflict::new(ConflictKind::Package, path, detail)
                .instance(id, at)
                .undecidable(),
        );
    };
    let base_by_id = base
        .into_iter()
        .flat_map(|document| document.instances.iter().enumerate())
        .filter(|(_, instance)| instance.class_name == "PackageLink")
        .map(|(index, instance)| (instance.settings_id.clone(), (index, instance)))
        .collect::<HashMap<_, _>>();
    let studio_by_id = studio
        .instances
        .iter()
        .enumerate()
        .filter(|(_, instance)| instance.class_name == "PackageLink")
        .map(|(index, instance)| (instance.settings_id.clone(), index))
        .collect::<HashMap<_, _>>();
    let editor_by_id = editor
        .instances
        .iter()
        .enumerate()
        .filter(|(_, instance)| instance.class_name == "PackageLink")
        .map(|(index, instance)| (instance.settings_id.clone(), index))
        .collect::<HashMap<_, _>>();

    let base_path =
        |index: usize| base.map_or_else(String::new, |document| names[0].path(document, index));
    for (id, (base_index, base_instance)) in &base_by_id {
        // A PackageLink gone from both sides (unlinked in Studio by `upl` and
        // stripped from the files by a shared link) is agreement, not a
        // removal the merge would have to carry into Studio.
        if !studio_by_id.contains_key(id)
            && editor_by_id.contains_key(id)
            && !base
                .is_some_and(|document| package_parent_is_missing(document, *base_index, studio))
        {
            let parent = base
                .and_then(|document| settings_parent_id(document, *base_index))
                .unwrap_or("unknown");
            refuse(
                id,
                base_path(*base_index),
                format!(
                    "{shown} removes PackageLink {} ({id}) directly while parent {parent} remains in Studio",
                    base_instance.name
                ),
            );
        }
        if !editor_by_id.contains_key(id)
            && studio_by_id.contains_key(id)
            && !base
                .is_some_and(|document| package_parent_is_missing(document, *base_index, editor))
        {
            refuse(
                id,
                base_path(*base_index),
                format!(
                    "{shown} omits PackageLink {}; ordinary sync preserves package relationships",
                    base_instance.name
                ),
            );
        }
    }

    for (id, editor_index) in editor_by_id {
        let Some(studio_index) = studio_by_id.get(&id).copied() else {
            if !base_by_id.contains_key(&id) {
                refuse(
                    &id,
                    names[1].path(editor, editor_index),
                    super::staging::unmade_package_link(&crate::bytecode::target::place_text(
                        editor,
                        path,
                        editor.instances[editor_index]
                            .parent_index
                            .unwrap_or_default(),
                    )),
                );
            }
            continue;
        };
        let editor_parent = settings_parent_id(editor, editor_index).map(str::to_string);
        let studio_parent = settings_parent_id(studio, studio_index).map(str::to_string);
        let editor_instance = &editor.instances[editor_index];
        let studio_instance = &studio.instances[studio_index];
        if editor_instance.name != studio_instance.name
            || editor_instance.class_name != studio_instance.class_name
            || editor_parent != studio_parent
        {
            refuse(
                &id,
                names[2].path(studio, studio_index),
                format!(
                    "{shown} directly renames or reparents PackageLink {}",
                    studio_instance.name
                ),
            );
            continue;
        }
        editor.instances[editor_index]
            .properties
            .clone_from(&studio_instance.properties);
        editor.instances[editor_index]
            .attributes
            .clone_from(&studio_instance.attributes);
    }
}

pub(crate) fn settings_parent_id(document: &SettingsBytecode, index: usize) -> Option<&str> {
    document.instances[index]
        .parent_index
        .and_then(|parent| document.instances.get(parent))
        .map(|parent| parent.settings_id.as_str())
}

pub(crate) fn package_parent_is_missing(
    source: &SettingsBytecode,
    package_link_index: usize,
    target: &SettingsBytecode,
) -> bool {
    settings_parent_id(source, package_link_index).is_some_and(|parent_id| {
        !target
            .instances
            .iter()
            .any(|instance| instance.settings_id == parent_id)
    })
}

pub(crate) fn settings_instances_equal(
    left: &SettingsBytecode,
    left_index: usize,
    right: &SettingsBytecode,
    right_index: usize,
) -> bool {
    store_instances_equal(None, left, left_index, right, right_index)
}

/// `settings_instances_equal` for two copies of the store of `service`, where
/// a reference without a path names an instance of that store.
pub(crate) fn store_instances_equal(
    service: Option<&str>,
    left: &SettingsBytecode,
    left_index: usize,
    right: &SettingsBytecode,
    right_index: usize,
) -> bool {
    let left_instance = &left.instances[left_index];
    let right_instance = &right.instances[right_index];
    // An instance that stands for its unchanged counterpart holds what
    // the counterpart holds.
    if crate::settings::held::stands_unchanged(&left_instance.properties)
        || crate::settings::held::stands_unchanged(&right_instance.properties)
    {
        return true;
    }
    left_instance.name == right_instance.name
        && settings_parent_id(left, left_index) == settings_parent_id(right, right_index)
        && instance_values_equal(service, left_instance, right_instance)
}

/// Whether two instances are of one class and hold the same, wherever they
/// stand.
pub(crate) fn instance_values_equal(
    service: Option<&str>,
    left: &SettingsBytecodeInstance,
    right: &SettingsBytecodeInstance,
) -> bool {
    left.class_name == right.class_name
        && reconciliation_store_maps_equal(
            service,
            &left.class_name,
            &comparison_properties(left),
            &comparison_properties(right),
        )
        && reconciliation_store_values_map_equal(service, &left.attributes, &right.attributes)
}

/// The properties the first comparison judges: a collision hull whose
/// fidelity can be read stands in as that fidelity, because its bytes are
/// the engine's and differ from one cook to the next while the merge still
/// keeps whichever bytes Studio has.
fn comparison_properties(
    instance: &SettingsBytecodeInstance,
) -> std::borrow::Cow<'_, Map<String, Value>> {
    let hull = crate::rbx::encode::COLLISION_HULL_PROPERTY;
    let hull_code = instance
        .properties
        .get(hull)
        .and_then(crate::settings::equivalence::hull_fidelity_code);
    let has_externally_managed = instance.parent_index.is_none()
        && instance.properties.keys().any(|property| {
            is_externally_managed_editor_property(
                &instance.name,
                &instance.class_name,
                std::slice::from_ref(&instance.name),
                property,
            )
        });
    if hull_code.is_none() && !has_externally_managed {
        return std::borrow::Cow::Borrowed(&instance.properties);
    }
    let mut properties = instance.properties.clone();
    if let Some(code) = hull_code {
        properties.insert(
            hull.to_string(),
            json!({"_type": "CollisionHullFidelity", "code": code}),
        );
    }
    if has_externally_managed {
        properties.retain(|property, _| {
            !is_externally_managed_editor_property(
                &instance.name,
                &instance.class_name,
                std::slice::from_ref(&instance.name),
                property,
            )
        });
    }
    std::borrow::Cow::Owned(properties)
}

/// One field two records of an instance hold differently: `field` names a
/// property or attribute, or `Name`, `ClassName`, `Parent`.
pub(crate) struct FieldDifference {
    pub(crate) kind: ConflictKind,
    pub(crate) field: String,
    pub(crate) studio: Option<Value>,
    pub(crate) files: Option<Value>,
}

/// What differs between the two records of one instance, field by field,
/// under the rules the comparison applies. A parent differs by its id and
/// is shown by its path, as the merge that follows shows it.
pub(crate) fn instance_differences(
    (editor, editor_index): (&SettingsBytecode, usize),
    (studio, studio_index): (&SettingsBytecode, usize),
    names: &[InstanceNames<'_>; 3],
) -> Vec<FieldDifference> {
    let files = &editor.instances[editor_index];
    let live = &studio.instances[studio_index];
    let database = rbx_reflection_database::get().ok();
    let mut differences = Vec::new();
    let mut push =
        |kind: ConflictKind, field: &str, studio: Option<&Value>, files: Option<&Value>| {
            differences.push(FieldDifference {
                kind,
                field: field.to_string(),
                studio: studio.cloned(),
                files: files.cloned(),
            });
        };
    if live.name != files.name {
        push(
            ConflictKind::Name,
            "Name",
            Some(&json!(live.name)),
            Some(&json!(files.name)),
        );
    }
    if live.class_name != files.class_name {
        push(
            ConflictKind::Class,
            "ClassName",
            Some(&json!(live.class_name)),
            Some(&json!(files.class_name)),
        );
    }
    let (live_parent, files_parent) = (
        settings_parent_id(studio, studio_index),
        settings_parent_id(editor, editor_index),
    );
    if live_parent != files_parent {
        push(
            ConflictKind::Parent,
            "Parent",
            names[2].parent(studio, studio_index).as_ref(),
            names[1].parent(editor, editor_index).as_ref(),
        );
    }
    let (live_properties, files_properties) =
        (comparison_properties(live), comparison_properties(files));
    let mut names = live_properties
        .keys()
        .chain(files_properties.keys())
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    for name in names {
        let (left, right) = (live_properties.get(name), files_properties.get(name));
        // The same rules the comparison applies: a member at its default on one
        // side, a tag order, an asset spelling or a hull at the same fidelity
        // is not a difference and must not be listed as one.
        if crate::settings::equivalence::reconciliation_property_values_equal(
            &live.class_name,
            name,
            left,
            right,
        ) {
            continue;
        }
        if !crate::settings::equivalence::reconciliation_property_compares(
            database,
            &live.class_name,
            name,
            left.or(right).unwrap_or(&Value::Null),
            left.is_some(),
            right.is_some(),
        ) {
            continue;
        }
        push(ConflictKind::Property, name, left, right);
    }
    let mut attributes = live
        .attributes
        .keys()
        .chain(files.attributes.keys())
        .collect::<Vec<_>>();
    attributes.sort();
    attributes.dedup();
    for name in attributes {
        let (left, right) = (live.attributes.get(name), files.attributes.get(name));
        if crate::settings::equivalence::is_engine_managed_attribute(name)
            || left.zip(right).is_some_and(|(left, right)| {
                crate::settings::equivalence::reconciliation_values_equal(left, right, false)
            })
        {
            continue;
        }
        push(ConflictKind::Attribute, name, left, right);
    }
    differences
}

/// Why two records that differ in no field the comparison lists still
/// differ: the keys only one of them holds.
fn describe_unlisted_difference(
    editor: &SettingsBytecode,
    editor_index: usize,
    studio: &SettingsBytecode,
    studio_index: usize,
) -> String {
    let files = &editor.instances[editor_index];
    let live = &studio.instances[studio_index];
    let only = |a: &Map<String, Value>, b: &Map<String, Value>| {
        a.keys()
            .filter(|name| !b.contains_key(*name))
            .cloned()
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        ": records differ; keys only in studio [{}], only in files [{}], attributes only in studio [{}], only in files [{}]",
        only(&live.properties, &files.properties),
        only(&files.properties, &live.properties),
        only(&live.attributes, &files.attributes),
        only(&files.attributes, &live.attributes)
    )
}

pub(crate) fn copy_settings_instance(
    source: &SettingsBytecode,
    source_index: usize,
    target: &mut SettingsBytecode,
    target_index: usize,
) {
    let source = &source.instances[source_index];
    let target = &mut target.instances[target_index];
    target.class_name.clone_from(&source.class_name);
    target.properties.clone_from(&source.properties);
    target.attributes.clone_from(&source.attributes);
}

pub(crate) fn render_structural_key(interner: &PathInterner<StructuralPart>, id: PathId) -> String {
    let above = std::iter::successors(Some(interner.node(id)), |node| {
        node.parent.map(|parent| interner.node(parent))
    });
    let named = |part: &StructuralPart| match part.ordinal {
        1 => part.name.clone(),
        ordinal => format!("{}[{ordinal}]", part.name),
    };
    let mut parts = above.map(|node| named(&node.part)).collect::<Vec<_>>();
    parts.reverse();
    parts.join(".")
}

pub(crate) fn align_transient_script_guids(
    base: &mut SettingsBytecode,
    editor: &mut SettingsBytecode,
    studio: &mut SettingsBytecode,
) {
    let editor_by_id = editor
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.clone(), index))
        .collect::<HashMap<_, _>>();
    let studio_by_id = studio
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.clone(), index))
        .collect::<HashMap<_, _>>();
    for base_instance in &mut base.instances {
        let Some(editor_index) = editor_by_id.get(&base_instance.settings_id).copied() else {
            continue;
        };
        let Some(studio_index) = studio_by_id.get(&base_instance.settings_id).copied() else {
            continue;
        };
        let value = editor.instances[editor_index]
            .properties
            .get("ScriptGuid")
            .cloned()
            .or_else(|| {
                studio.instances[studio_index]
                    .properties
                    .get("ScriptGuid")
                    .cloned()
            });
        let Some(value) = value else {
            continue;
        };
        // One that became something else on a side has none there.
        let sides = [
            base_instance,
            &mut editor.instances[editor_index],
            &mut studio.instances[studio_index],
        ];
        for instance in sides {
            if is_lua_source_class(&instance.class_name) {
                let guid = ("ScriptGuid".to_string(), value.clone());
                instance.properties.extend([guid]);
            }
        }
    }
}

#[test]
fn records_without_a_listed_difference_name_what_only_one_has() {
    let one = |property: &str, attribute: &str| {
        let mut held = SettingsBytecodeInstance::new("a".into(), "A".into(), "Part".into(), None);
        held.properties.insert("Anchored".into(), json!(true));
        held.properties.insert(property.into(), json!(1));
        held.attributes.insert(attribute.into(), json!(1));
        let version = SETTINGS_BINARY_VERSION;
        SettingsBytecode {
            version,
            instances: vec![held],
        }
    };
    assert_eq!(
        describe_unlisted_difference(&one("X", "x"), 0, &one("Y", "y"), 0),
        ": records differ; keys only in studio [Y], only in files [X], attributes only in studio [y], only in files [x]"
    );
}
