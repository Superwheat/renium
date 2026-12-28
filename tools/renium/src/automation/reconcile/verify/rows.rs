//! Verification of a pushed store a range of rows at a time. Neither copy of
//! the store is whole in memory: each is read as its encoded columns, and a
//! few thousand instances of both are decoded, compared and dropped.
use super::*;
use crate::editor::review::EditorReferenceIds;
use crate::settings::bytecode::property_edit::{RetainedRowColumns, decode_for_row_chunks};
use crate::settings::equivalence::{
    canonicalize_instances, holds_unread_instances, instance_places, remap_rows, stabilize_rows,
    workspace_current_camera_index,
};
use std::collections::BTreeMap;

/// The instances of each copy that are decoded at one time.
const ROWS_AT_A_TIME: usize = if cfg!(test) { 3 } else { 8_192 };

/// A store with fewer instances is verified from its whole documents, which
/// are small.
pub(in crate::automation::reconcile) const MIN_ROWS: usize = if cfg!(test) { 2 } else { 16_384 };

/// The stores verified without a copy from before the push.
#[cfg(test)]
pub(crate) static UNPREPARED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// The instances a settle writes otherwise than Studio's capture holds them,
/// by their place in it.
type Settled = BTreeMap<usize, SettingsBytecodeInstance>;

enum Verdict {
    /// Studio holds what the push asked, with the store a settle publishes.
    Held(Option<Vec<u8>>),
    Mismatch(String),
    /// The places that paired Studio's instances with the files' do not tell
    /// them: they are paired again by what tells each apart.
    Untold,
    /// The stores are verified from their whole documents.
    Whole,
}

/// One copy of a store read by its rows: every instance without its values,
/// and the columns that give them.
struct Rows {
    document: SettingsBytecode,
    columns: RetainedRowColumns,
    /// The ids the store gives its instances, which its references name.
    ids: Vec<String>,
    /// The ids those take once the instances have their counterparts' ids.
    remap: HashMap<String, String>,
}

impl Rows {
    fn open(bytes: &[u8]) -> Option<(SettingsBytecode, RetainedRowColumns)> {
        (decode_for_row_chunks(bytes).ok()).filter(|(_, columns)| columns.block_store().is_some())
    }

    /// Reads what tells the instances apart before any row is read: every
    /// `UniqueId`, and the camera a root names.
    fn project((mut document, columns): (SettingsBytecode, RetainedRowColumns)) -> Option<Self> {
        let stands = |name: &str| name == "UniqueId" || name == "CurrentCamera";
        let of_place = |instance: &SettingsBytecodeInstance, name: &str, value: Value| {
            (name == "UniqueId" || instance.parent_index.is_none()).then_some(value)
        };
        (columns.project_properties(&mut document, stands, of_place)).ok()?;
        let ids = (document.instances.iter())
            .map(|instance| instance.settings_id.clone())
            .collect::<Vec<_>>();
        for root in roots(&document) {
            stabilize_rows(&mut document, root..root + 1, &ids);
        }
        Some(Self {
            document,
            columns,
            ids,
            remap: HashMap::new(),
        })
    }

    /// Drops the `UniqueId` of every instance under a root and answers them.
    fn clear(&mut self) -> Vec<Option<Value>> {
        (self.document.instances.iter_mut())
            .map(|instance| {
                (instance.parent_index.is_some())
                    .then(|| std::mem::take(&mut instance.properties).remove("UniqueId"))
                    .flatten()
            })
            .collect()
    }

    /// Gives the instances the ids of their counterparts in a store of
    /// `service`, and the references of the roots those ids.
    fn take_ids(&mut self, ids: &[String], service: &str) {
        self.clear();
        self.remap = self.ids.iter().cloned().zip(ids.iter().cloned()).collect();
        for (instance, id) in self.document.instances.iter_mut().zip(ids) {
            instance.settings_id.clone_from(id);
        }
        for root in roots(&self.document) {
            remap_rows(&mut self.document, root..root + 1, &self.remap, service);
        }
    }

    /// Gives `rows` their values as a whole document compares them.
    fn read(&mut self, rows: &[usize], service: &str) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut wanted = vec![false; self.document.instances.len()];
        for &row in rows {
            wanted[row] = true;
        }
        (self.columns).materialize_selected_in_place(&mut self.document, &wanted)?;
        for &row in rows {
            stabilize_rows(&mut self.document, row..row + 1, &self.ids);
            if !self.remap.is_empty() {
                remap_rows(&mut self.document, row..row + 1, &self.remap, service);
            }
            canonicalize_instances(&mut self.document.instances[row..row + 1])?;
        }
        Ok(())
    }

    /// Frees the values of `rows`. The roots keep theirs: they say which
    /// camera is the viewport's.
    fn release(&mut self, rows: &[usize]) {
        let mut freed = Vec::with_capacity(rows.len());
        for &row in rows {
            let instance = &mut self.document.instances[row];
            if instance.parent_index.is_some() {
                freed.push((
                    std::mem::take(&mut instance.properties),
                    std::mem::take(&mut instance.attributes),
                ));
            }
        }
        if freed.len() >= 1_024 {
            rayon::spawn(move || freed.into_par_iter().for_each(drop));
        }
    }
}

fn by_id(document: &SettingsBytecode) -> AHashMap<&str, usize> {
    let mut by_id = AHashMap::with_capacity(document.instances.len());
    for (index, instance) in document.instances.iter().enumerate() {
        by_id.insert(instance.settings_id.as_str(), index);
    }
    by_id
}

fn roots(document: &SettingsBytecode) -> Vec<usize> {
    (0..document.instances.len())
        .filter(|&index| document.instances[index].parent_index.is_none())
        .collect()
}

/// The files' id for each instance of `observed`: told by ids, `UniqueId`s
/// and places alone where they tell every one, and by what the rows hold
/// where they do not.
fn aligned(
    reference: (&SettingsBytecode, &RetainedRowColumns),
    observed: (&SettingsBytecode, &RetainedRowColumns),
) -> Result<Option<Vec<String>>> {
    if observed.0.instances.is_empty() {
        return Ok(Some(Vec::new()));
    }
    if let Some((ids, _)) =
        crate::settings::equivalence::settings_ids_told_alone(reference.0, observed.0)
    {
        return Ok(Some(ids));
    }
    let (Some(reference), Some(observed)) = (reference.1.block_store(), observed.1.block_store())
    else {
        return Ok(None);
    };
    let matched =
        crate::settings::equivalence::match_opened_block_stores_compact(reference, observed)?;
    Ok(matched.map(|(ids, _)| ids))
}

/// The copy from before the push: the one the push prepared, under the
/// files' ids, or the store it held, which is opened and given those ids
/// when a row is first asked of it.
enum Before<'a> {
    Absent,
    Prepared(&'a SettingsBytecode, AHashMap<&'a str, usize>),
    Stored(&'a [u8], Option<Box<(Rows, AHashMap<String, usize>)>>),
}

impl<'a> Before<'a> {
    fn of(document: Option<&'a SettingsBytecode>, bytes: Option<&'a [u8]>) -> Self {
        match (document, bytes) {
            (Some(document), _) => Self::Prepared(document, by_id(document)),
            (None, Some(bytes)) => Self::Stored(bytes, None),
            (None, None) => Self::Absent,
        }
    }

    fn document(&self) -> Option<&SettingsBytecode> {
        match self {
            Self::Prepared(document, _) => Some(document),
            Self::Stored(_, Some(opened)) => Some(&opened.0.document),
            _ => None,
        }
    }

    fn index(&self, id: &str) -> Option<usize> {
        match self {
            Self::Prepared(_, by_id) => by_id.get(id).copied(),
            Self::Stored(_, Some(opened)) => opened.1.get(id).copied(),
            _ => None,
        }
    }

    /// Opens the stored copy beside the files', whose instances held `uids`.
    /// Answers false where it is not read by its rows.
    fn open(
        &mut self,
        path: &Path,
        service: &str,
        desired: &Rows,
        uids: &[Option<Value>],
    ) -> Result<bool> {
        let Self::Stored(bytes, opened @ None) = self else {
            return Ok(true);
        };
        let Some(mut rows) = Rows::open(bytes).and_then(Rows::project) else {
            return Ok(false);
        };
        let mut reference = SettingsBytecode {
            version: desired.document.version,
            instances: Vec::with_capacity(uids.len()),
        };
        for (instance, uid) in desired.document.instances.iter().zip(uids) {
            let mut copy = SettingsBytecodeInstance::new(
                instance.settings_id.clone(),
                instance.name.clone(),
                instance.class_name.clone(),
                instance.parent_index,
            );
            if instance.parent_index.is_none() {
                copy.properties.clone_from(&instance.properties);
            } else if let Some(uid) = uid {
                copy.properties.insert("UniqueId".into(), uid.clone());
            }
            reference.instances.push(copy);
        }
        let Some(ids) = aligned(
            (&reference, &desired.columns),
            (&rows.document, &rows.columns),
        )?
        else {
            bail!(
                "Could not align the previous identities in {}",
                path.display()
            );
        };
        rows.take_ids(&ids, service);
        let by_id = (rows.document.instances.iter().enumerate())
            .map(|(index, instance)| (instance.settings_id.clone(), index))
            .collect();
        *opened = Some(Box::new((rows, by_id)));
        Ok(true)
    }

    fn stored(&mut self) -> Option<&mut Rows> {
        match self {
            Self::Stored(_, Some(opened)) => Some(&mut opened.0),
            _ => None,
        }
    }
}

/// What a comparison of rows needs beside the copies themselves.
struct Pass<'a> {
    path: &'a Path,
    service: &'a str,
    policy: Verification<'a>,
    pending: Option<(&'a PendingFields<'a>, &'a EditorReferenceIds<'a>)>,
    /// The files' row and Studio's of the viewport camera, where a settle
    /// gives Studio's the values the files hold for it
    /// (`keep_reference_viewport_camera`).
    camera: Option<(usize, usize)>,
    /// The viewport camera Studio holds, which is never compared.
    protected: Option<usize>,
    /// The files' rows that only their order among namesakes tells.
    by_order: &'a [bool],
    /// The `UniqueId`s of the files' rows, which a stored copy from before
    /// the push is aligned by.
    uids: &'a [Option<Value>],
    /// Whether the push left a store from before it.
    stored_before: bool,
}

fn keeps_camera(
    desired: &SettingsBytecode,
    place: impl Fn(usize) -> Option<usize>,
    protected: Option<usize>,
) -> bool {
    (desired.instances.iter())
        .find(|instance| instance.parent_index.is_none() && instance.class_name == "Workspace")
        .is_some_and(|root| {
            !root.properties.contains_key("CurrentCamera")
                || workspace_current_camera_index(desired).and_then(place) == protected
        })
}

fn apply_viewport_camera_override(
    desired: &SettingsBytecode,
    observed: &mut SettingsBytecode,
    cam_d: usize,
    cam_o: usize,
) -> bool {
    let saved = &desired.instances[cam_d];
    let held = &mut observed.instances[cam_o];
    if saved.class_name == "Camera"
        && (held.properties != saved.properties || held.attributes != saved.attributes)
    {
        held.properties.clone_from(&saved.properties);
        held.attributes.clone_from(&saved.attributes);
        return true;
    }
    false
}

/// Whether Studio's row holds what the files' does and nothing more, which
/// is all that makes an instance its order among namesakes tells the files'
/// own.
fn holds_in_full(
    pass: &Pass<'_>,
    desired: &SettingsBytecode,
    observed: &mut SettingsBytecode,
    (index, place): (usize, usize),
) -> bool {
    let (wanted, held) = (&desired.instances[index], &observed.instances[place]);
    let database = rbx_reflection_database::get().ok();
    let extra_property = held.properties.iter().any(|(name, value)| {
        name != "UniqueId"
            && !wanted.properties.contains_key(name)
            && !crate::settings::equivalence::reconciliation_property_is_unknown_when_absent(
                database,
                &wanted.class_name,
                name,
            )
            && !crate::settings::equivalence::reconciliation_property_values_equal(
                &wanted.class_name,
                name,
                None,
                Some(value),
            )
    });
    let extra_attribute = held
        .attributes
        .keys()
        .any(|name| !wanted.attributes.contains_key(name));
    let deferred_physics = pass.stored_before
        && wanted.class_name == "Terrain"
        && wanted.properties.get("PhysicsGrid") != held.properties.get("PhysicsGrid");
    if deferred_physics || extra_property || extra_attribute {
        return false;
    }
    added_instance_mismatch(desired, index, observed, place).is_none()
        || pass.policy.new_instance_values.is_some_and(|values| {
            (values.mismatch(None, (desired, index), (observed, place))).is_none()
        })
}

/// Whether Studio's row and the files' are one in everything the
/// verification compares, so that Studio holds what the push asked whatever
/// the copy from before it says.
fn holds_the_same(
    desired: &SettingsBytecode,
    observed: &SettingsBytecode,
    (index, place): (usize, usize),
) -> bool {
    let (wanted, held) = (&desired.instances[index], &observed.instances[place]);
    let same = |values: [&Map<String, Value>; 2], skipped: &dyn Fn(&str) -> bool| {
        (values[0].keys().chain(values[1].keys()))
            .all(|name| values[0].get(name) == values[1].get(name) || skipped(name))
    };
    wanted.name == held.name
        && wanted.class_name == held.class_name
        && settings_parent_id(desired, index) == settings_parent_id(observed, place)
        && same([&wanted.properties, &held.properties], &|name| {
            verification_skips_property(wanted, name, &wanted.properties)
        })
        && same(
            [&wanted.attributes, &held.attributes],
            &crate::settings::equivalence::is_engine_managed_attribute,
        )
}

/// The first of `pairs`, in the order of the copy from before the push and
/// then of the files, that does not hold what the push asked of it.
fn first_mismatch(
    before: &Before<'_>,
    desired: &SettingsBytecode,
    observed: &mut SettingsBytecode,
    pairs: &[(usize, usize)],
    policy: Verification<'_>,
) -> Option<String> {
    let document = before.document();
    let fresh = document.map_or(0, |document| document.instances.len());
    let previous = (pairs.iter())
        .map(|pair| before.index(&desired.instances[pair.0].settings_id))
        .collect::<Vec<_>>();
    let mut unlike = {
        let observed = &*observed;
        (pairs.par_iter().zip(&previous))
            .filter_map(|(&(index, place), &was)| {
                let detail = match document.zip(was) {
                    Some((document, was))
                        if document.instances[was].class_name == "PackageLink"
                            && desired.instances[index].class_name == "PackageLink" =>
                    {
                        None
                    }
                    Some((document, was)) => {
                        changed_instance_mismatch(document, was, desired, index, observed, place)
                    }
                    None => added_instance_mismatch(desired, index, observed, place),
                }?;
                Some((was.unwrap_or(fresh + index), was, index, place, detail))
            })
            .collect::<Vec<_>>()
    };
    unlike.sort_unstable_by_key(|found| found.0);
    unlike
        .into_iter()
        .find_map(|(_, was, index, place, detail)| {
            let detail = match policy.new_instance_values {
                Some(values) => {
                    values.mismatch(document.zip(was), (desired, index), (observed, place))?
                }
                None => detail,
            };
            Some(format!("{}.{detail}", desired.instances[index].name))
        })
}

/// What the rows of `chunk`, read in both copies, say of the push.
fn unlike(
    pass: &Pass<'_>,
    before: &mut Before<'_>,
    desired: &Rows,
    observed: &mut Rows,
    chunk: &[(usize, usize)],
) -> Result<Verdict> {
    let mut plain = Vec::with_capacity(chunk.len());
    for &pair in chunk.iter().filter(|pair| pass.protected != Some(pair.1)) {
        if !pass.by_order.get(pair.0).is_some_and(|by_order| *by_order) {
            plain.push(pair);
        } else if !holds_in_full(pass, &desired.document, &mut observed.document, pair) {
            return Ok(Verdict::Untold);
        }
    }
    if !matches!(before, Before::Stored(_, Some(_))) {
        plain.retain(|pair| !holds_the_same(&desired.document, &observed.document, *pair));
    }
    if plain.is_empty() {
        return Ok(Verdict::Held(None));
    }
    if !before.open(pass.path, pass.service, desired, pass.uids)? {
        return Ok(Verdict::Whole);
    }
    let previous = (plain.iter())
        .filter_map(|pair| before.index(&desired.document.instances[pair.0].settings_id))
        .collect::<Vec<_>>();
    if let Some(stored) = before.stored() {
        stored.read(&previous, pass.service)?;
    }
    let mismatch = first_mismatch(
        before,
        &desired.document,
        &mut observed.document,
        &plain,
        pass.policy,
    );
    if let Some(stored) = before.stored() {
        stored.release(&previous);
    }
    Ok(mismatch.map_or(Verdict::Held(None), Verdict::Mismatch))
}

/// Reads `pairs` of the files' rows and Studio's a range at a time and
/// answers what the first range that does not hold the push says. The rows a
/// settle writes otherwise than captured go to `settled`.
fn compare(
    pass: &Pass<'_>,
    before: &mut Before<'_>,
    (desired, observed): (&mut Rows, &mut Rows),
    pairs: &[(usize, usize)],
    settled: &mut Settled,
) -> Result<Verdict> {
    for chunk in pairs.chunks(ROWS_AT_A_TIME) {
        let wanted = chunk.iter().map(|pair| pair.0).collect::<Vec<_>>();
        let held = chunk.iter().map(|pair| pair.1).collect::<Vec<_>>();
        let (read_desired, read_observed) = rayon::join(
            || desired.read(&wanted, pass.service),
            || observed.read(&held, pass.service),
        );
        read_desired?;
        read_observed?;
        if let Some((pending, references)) = pass.pending {
            let places = chunk.iter().copied().collect::<AHashMap<_, _>>();
            for (index, row) in &pending.rows {
                if let Some(&place) = places.get(index)
                    && mask_pending_fields(
                        &pending.paths,
                        references,
                        row,
                        &desired.document.instances[*index],
                        &mut observed.document.instances[place],
                    )
                {
                    settled.insert(place, observed.document.instances[place].clone());
                }
            }
        }
        if let Some((index, place)) = pass.camera
            && chunk.contains(&(index, place))
            && !settled.contains_key(&place)
            && apply_viewport_camera_override(
                &desired.document,
                &mut observed.document,
                index,
                place,
            )
        {
            settled.insert(place, observed.document.instances[place].clone());
        }
        let found = unlike(pass, before, desired, observed, chunk)?;
        desired.release(&wanted);
        observed.release(&held);
        if !matches!(found, Verdict::Held(_)) {
            return Ok(found);
        }
    }
    Ok(Verdict::Held(None))
}

/// The store a settle publishes: Studio's copy as it was captured, each
/// instance under the files' id for its place, and the instances of
/// `settled` as the verification left them (the files' value of a field the
/// push left pending, the viewport camera). A reference names its instance
/// by its place, whatever id that instance has. Every other value stays as
/// captured, in Studio's spelling, so that the next capture of an instance
/// nobody changed digests as its stored row.
fn accepted(
    observed: Rows,
    ids: &[String],
    settled: &Settled,
    settle: bool,
) -> Result<Option<Vec<u8>>> {
    if !settle {
        return Ok(None);
    }
    let _step = crate::app::profile::span("row verification: settled store written");
    let records = (observed.document.instances.iter().zip(&observed.ids))
        .map(|(instance, id)| {
            SettingsBytecodeInstance::new(
                id.clone(),
                instance.name.clone(),
                instance.class_name.clone(),
                instance.parent_index,
            )
        })
        .collect();
    let Some(store) = observed.columns.into_block_store() else {
        bail!("A captured store changed while it was verified; retry the sync");
    };
    store.settle_ids_and_rows(records, ids, settled).map(Some)
}

/// Takes the differing instances that only their order among namesakes
/// tells for the ones at their places where, of each group of namesakes one
/// of them or an instance above it stands in, no other member holds a
/// differing instance: every other member is Studio's in full, which leaves
/// one counterpart. The answer counts the groups that hold more.
fn told_by_the_rest(
    desired: &SettingsBytecode,
    differing: &[bool],
    by_order: &mut [bool],
) -> usize {
    let rows = || (0..differing.len()).filter(|&index| differing[index]);
    if !rows().any(|index| by_order[index]) {
        return 0;
    }
    let group = |index: usize| {
        let instance = &desired.instances[index];
        (
            instance.parent_index,
            instance.name.as_str(),
            instance.class_name.as_str(),
        )
    };
    let mut members = AHashMap::<_, usize>::with_capacity(desired.instances.len());
    for index in 0..desired.instances.len() {
        *members.entry(group(index)).or_default() += 1;
    }
    let mut holders = AHashMap::new();
    let mut shared = ahash::AHashSet::new();
    for row in rows() {
        let mut at = Some(row);
        let mut steps = 0;
        while let Some(index) = at.filter(|_| steps <= desired.instances.len()) {
            let key = group(index);
            if members[&key] > 1 && *holders.entry(key).or_insert(index) != index {
                shared.insert(key);
            }
            at = desired.instances[index].parent_index;
            steps += 1;
        }
    }
    if shared.is_empty() {
        for row in rows() {
            by_order[row] = false;
        }
    }
    shared.len()
}

/// Verifies two copies that hold the same instances at places that tell
/// them (`instance_places`). Only the rows whose encoded values differ are
/// read, or, beside a copy from before the push read by its changed
/// instances, the rows that copy says the push changed.
fn by_places(
    path: &Path,
    (prepared, before_bytes): (Option<&SettingsBytecode>, Option<&[u8]>),
    (mut desired, mut observed): (Rows, Rows),
    (places, mut by_order): (Vec<usize>, Vec<bool>),
    policy: Verification<'_>,
) -> Result<Verdict> {
    let count = places.len();
    let step = crate::app::profile::span("row verification: placed ids");
    let mut origins = vec![0; count];
    for (index, place) in places.iter().enumerate() {
        origins[*place] = index;
    }
    let service = settings_service_name(path, &desired.document, &observed.document)?;
    let ids = (origins.iter())
        .map(|origin| desired.ids[*origin].clone())
        .collect::<Vec<_>>();
    let (uids, ()) = rayon::join(|| desired.clear(), || observed.take_ids(&ids, &service));
    drop(step);
    let pending = pending_fields(&service, &desired.document, policy.pending);
    let reference_ids = pending.as_ref().map(|_| desired.ids.clone());
    let references = reference_ids
        .as_ref()
        .map(|ids| EditorReferenceIds::new(ids.iter().map(String::as_str)).in_service(&service));
    let mut before = Before::of(prepared, before_bytes);
    let protected = workspace_current_camera_index(&observed.document);
    let camera = (policy.settle
        && keeps_camera(&desired.document, |camera| Some(places[camera]), protected))
    .then(|| protected.map(|place| (origins[place], place)))
    .flatten();
    let sparse = prepared.filter(|document| holds_unread_instances(document));
    let (rows, told) = if let Some(held) = sparse {
        let in_place = places
            .iter()
            .enumerate()
            .all(|(index, place)| index == *place);
        let rows = (0..count)
            .filter(|&index| {
                (before.index(&desired.document.instances[index].settings_id)).is_none_or(|was| {
                    !crate::settings::held::stands_unchanged(&held.instances[was].properties)
                }) || (policy.settle && by_order[index])
                    || camera.is_some_and(|pair| pair.0 == index)
            })
            .collect::<Vec<_>>();
        // What this reading of the push's copy does not answer is asked of
        // the store the push held, read whole.
        if pending.is_some() || (policy.settle && (!in_place || rows.len() > ROWS_AT_A_TIME)) {
            return Ok(Verdict::Untold);
        }
        (rows, true)
    } else {
        let step = crate::app::profile::span("row verification: column hashes");
        let pending_rows = (pending.iter())
            .flat_map(|pending| pending.rows.iter().map(|row| row.0))
            .collect::<Vec<_>>();
        let (Some(wanted), Some(held)) = (
            desired.columns.block_store(),
            observed.columns.block_store(),
        ) else {
            return Ok(Verdict::Whole);
        };
        let matching =
            crate::settings::bytecode::blocks::bulk_diff::matching_rows_by_column_hash_stores(
                (wanted, held),
                (&desired.document.instances, &observed.document.instances),
                (&places, &origins, &by_order),
                protected,
                &pending_rows,
            )?;
        drop(step);
        let differing = matching.map_or_else(
            || vec![true; count],
            |matched| matched.iter().map(|matched| !matched).collect(),
        );
        let ordered = (0..count).any(|index| differing[index] && by_order[index]);
        let told = told_by_the_rest(&desired.document, &differing, &mut by_order) == 0 && ordered;
        let rows = (0..count)
            .filter(|&index| differing[index])
            .collect::<Vec<_>>();
        log_global(
            5,
            format_args!(
                "[renium] columnar row verification ({service}): {} of {count} rows materialized",
                rows.len()
            ),
        );
        (rows, told)
    };
    let pairs = (rows.iter())
        .map(|&index| (index, places[index]))
        .collect::<Vec<_>>();
    let pass = Pass {
        path,
        service: &service,
        policy,
        pending: pending.as_ref().zip(references.as_ref()),
        camera,
        protected,
        by_order: &by_order,
        uids: &uids,
        stored_before: before_bytes.is_some(),
    };
    let mut settled = Settled::new();
    let step = crate::app::profile::span("row verification: differing rows compared");
    let found = compare(
        &pass,
        &mut before,
        (&mut desired, &mut observed),
        &pairs,
        &mut settled,
    )?;
    drop(step);
    Ok(match found {
        Verdict::Held(_) => {
            #[cfg(test)]
            if prepared.is_none() {
                UNPREPARED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let accepted = accepted(observed, &ids, &settled, policy.settle)?;
            rayon::spawn(move || drop(desired));
            Verdict::Held(accepted)
        }
        Verdict::Mismatch(_) if told => Verdict::Untold,
        found => found,
    })
}

/// Verifies two copies whose instances are paired by what tells each apart,
/// as the whole documents are (`align_settings_ids_to_reference`): they hold
/// another count of instances, or their places do not tell them.
fn by_ids(
    path: &Path,
    (prepared, before_bytes): (Option<&SettingsBytecode>, Option<&[u8]>),
    (mut desired, mut observed): (Rows, Rows),
    policy: Verification<'_>,
) -> Result<Verdict> {
    let service = settings_service_name(path, &desired.document, &observed.document)?;
    let Some(ids) = aligned(
        (&desired.document, &desired.columns),
        (&observed.document, &observed.columns),
    )?
    else {
        bail!(
            "Could not align the Studio identities in {}",
            path.display()
        );
    };
    let uids = desired.clear();
    let mut before = Before::of(prepared, before_bytes);
    if !before.open(path, &service, &desired, &uids)? {
        return Ok(Verdict::Whole);
    }
    observed.take_ids(&ids, &service);
    let protected = workspace_current_camera_index(&observed.document);
    let (camera, pairs, missing) = {
        let (wanted, held) = (by_id(&desired.document), by_id(&observed.document));
        fn id(document: &SettingsBytecode, index: usize) -> &str {
            document.instances[index].settings_id.as_str()
        }
        let camera = (policy.settle
            && keeps_camera(
                &desired.document,
                |camera| held.get(id(&desired.document, camera)).copied(),
                protected,
            ))
        .then(|| {
            let place = protected?;
            Some((*wanted.get(id(&observed.document, place))?, place))
        })
        .flatten();
        let previous = before.document();
        let ordered = (previous.iter())
            .flat_map(|document| document.instances.iter())
            .chain(
                (desired.document.instances.iter())
                    .filter(|instance| before.index(&instance.settings_id).is_none()),
            )
            .map(|instance| instance.settings_id.as_str());
        let mut pairs = camera.into_iter().collect::<Vec<_>>();
        let mut missing = None;
        for id in ordered {
            let was = before.index(id).zip(previous);
            let at = (wanted.get(id).copied(), held.get(id).copied());
            if at.1.is_some_and(|place| {
                is_reconciliation_protected_workspace_camera(&observed.document, place)
            }) || matches!((was, at.0), (Some((was, previous)), Some(index))
                if previous.instances[was].class_name == "PackageLink"
                    && desired.document.instances[index].class_name == "PackageLink")
            {
                continue;
            }
            let name = (at.0.map(|index| &desired.document.instances[index]))
                .or(was.map(|(was, previous)| &previous.instances[was]))
                .map_or(id, |instance| instance.name.as_str());
            missing = match (was, at) {
                (Some((was, previous)), (None, Some(place))) => {
                    let (gone, kept) = (
                        &previous.instances[was],
                        &observed.document.instances[place],
                    );
                    // A removed store deletes its contents, not the engine's
                    // service object or a container the engine owns.
                    let stays = gone.class_name == kept.class_name
                        && (gone.parent_index.is_none()
                            && kept.parent_index.is_none()
                            && gone.name == kept.name
                            || is_protected_engine_container(previous, was)
                                && is_protected_engine_container(&observed.document, place));
                    (!stays).then(|| format!("{name} was not deleted from Studio"))
                }
                (None, (Some(_), None)) => Some(format!("{name} was not created in Studio")),
                (Some(_), (Some(_), None)) => Some(format!("{name} disappeared from Studio")),
                (_, (Some(index), Some(place))) => {
                    pairs.push((index, place));
                    None
                }
                _ => None,
            };
            if missing.is_some() {
                break;
            }
        }
        (camera, pairs, missing)
    };
    let pending = pending_fields(&service, &desired.document, policy.pending);
    let reference_ids = pending.as_ref().map(|_| desired.ids.clone());
    let references = reference_ids
        .as_ref()
        .map(|ids| EditorReferenceIds::new(ids.iter().map(String::as_str)).in_service(&service));
    let pass = Pass {
        path,
        service: &service,
        policy,
        pending: pending.as_ref().zip(references.as_ref()),
        camera,
        protected,
        by_order: &[],
        uids: &uids,
        stored_before: before_bytes.is_some(),
    };
    let mut settled = Settled::new();
    let found = compare(
        &pass,
        &mut before,
        (&mut desired, &mut observed),
        &pairs,
        &mut settled,
    )?;
    Ok(match (found, missing) {
        (Verdict::Held(_), Some(missing)) => Verdict::Mismatch(missing),
        (Verdict::Held(_), None) => {
            Verdict::Held(accepted(observed, &ids, &settled, policy.settle)?)
        }
        (found, _) => found,
    })
}

/// Verifies a large store (`>= MIN_ROWS`) a range of rows at a time without
/// decoding whole documents side by side, settling Studio's spelling on a
/// verified store. Returns `None` for a small store, for one in a format
/// older than v12, and where a store cannot be opened by its rows: those are
/// verified from their whole documents.
pub(super) fn verified_by_rows(
    path: &Path,
    before: Option<&SettingsBytecode>,
    before_bytes: Option<&[u8]>,
    desired_bytes: &[u8],
    observed_bytes: &[u8],
    policy: Verification<'_>,
) -> Result<Option<SettingsVerification>> {
    let open = || {
        let step = crate::app::profile::span("row verification: stores opened");
        let (desired, observed) =
            rayon::join(|| Rows::open(desired_bytes), || Rows::open(observed_bytes));
        drop(step);
        let copies = desired
            .zip(observed)
            .filter(|(desired, _)| desired.0.instances.len() >= MIN_ROWS)?;
        let _step = crate::app::profile::span("row verification: ids and roots read");
        let (desired, observed) =
            rayon::join(|| Rows::project(copies.0), || Rows::project(copies.1));
        desired.zip(observed)
    };
    let Some((desired, observed)) = open() else {
        return Ok(None);
    };
    let count = desired.document.instances.len();
    let step = crate::app::profile::span("row verification: instance places");
    let placed = (observed.document.instances.len() == count)
        .then(|| instance_places(&desired.document, &observed.document))
        .flatten();
    drop(step);
    let sparse = before.is_some_and(holds_unread_instances);
    let mut found = match placed {
        Some(placed) => by_places(
            path,
            (before, before_bytes),
            (desired, observed),
            placed,
            policy,
        )?,
        None => by_ids(path, (before, before_bytes), (desired, observed), policy)?,
    };
    if matches!(found, Verdict::Untold) && (!sparse || before_bytes.is_some()) {
        found = match open() {
            Some(copies) => by_ids(
                path,
                (before.filter(|_| !sparse), before_bytes),
                copies,
                policy,
            )?,
            None => Verdict::Whole,
        };
    }
    Ok(match found {
        Verdict::Held(accepted) => Some(SettingsVerification {
            mismatch: None,
            accepted,
        }),
        Verdict::Mismatch(mismatch) => Some(SettingsVerification {
            mismatch: Some(mismatch),
            accepted: None,
        }),
        Verdict::Untold | Verdict::Whole => {
            log_global(
                4,
                format_args!(
                    "[renium] a store of {count} instances is verified from its whole documents"
                ),
            );
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_differing_namesake_is_told_by_the_others_matching() {
        let instances = [
            ("Model", None),
            ("Wall", Some(0)),
            ("Wall", Some(0)),
            ("Wall", Some(0)),
            ("Door", Some(2)),
            ("Door", Some(3)),
        ];
        let desired = SettingsBytecode {
            version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
            instances: instances
                .iter()
                .enumerate()
                .map(|(index, (name, parent))| SettingsBytecodeInstance {
                    settings_id: index.to_string(),
                    name: (*name).into(),
                    class_name: "Part".into(),
                    parent_index: *parent,
                    properties: Default::default(),
                    attributes: Default::default(),
                })
                .collect(),
        };
        let ordered = vec![false, true, true, true, true, true];
        let told = |differing: &[usize]| {
            let mut mask = vec![false; instances.len()];
            for &index in differing {
                mask[index] = true;
            }
            let mut by_order = ordered.clone();
            let shared = told_by_the_rest(&desired, &mask, &mut by_order);
            (shared, by_order)
        };
        assert_eq!(told(&[]), (0, ordered.clone()));
        assert_eq!(told(&[2]), (0, vec![false, true, false, true, true, true]));
        assert_eq!(
            told(&[2, 4]),
            (0, vec![false, true, false, true, false, true])
        );
        assert_eq!(told(&[1, 3]), (1, ordered.clone()));
        assert_eq!(told(&[4, 5]), (1, ordered.clone()));
    }

    #[test]
    fn by_order_namesake_rows_matching_after_canonicalization_verify_in_columnar_path() {
        use crate::settings::bytecode::encode_settings_bytecode;
        let copy = |prefix: &str, transparency: f64| {
            let mut instances = vec![SettingsBytecodeInstance::new(
                format!("{prefix}-root"),
                "Workspace".into(),
                "Workspace".into(),
                None,
            )];
            for index in 0..4 {
                let mut twin = SettingsBytecodeInstance::new(
                    format!("{prefix}-{index}"),
                    "Twin".into(),
                    "Part".into(),
                    Some(0),
                );
                (twin.properties).insert("Transparency".into(), json!(transparency));
                instances.push(twin);
            }
            encode_settings_bytecode(&SettingsBytecode {
                version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
                instances,
            })
            .expect("encode")
        };
        // Distinct float spellings (-0.0 and 0.0) make the encoded columns
        // differ while the canonical rows are the same.
        let policy = Verification {
            pending: &[],
            new_instance_values: None,
            settle: true,
            whole_documents: false,
        };
        let verified = verified_by_rows(
            Path::new("instances/Workspace.renium"),
            None,
            None,
            &copy("d", -0.0),
            &copy("o", 0.0),
            policy,
        )
        .expect("verify by rows")
        .expect("handled by rows");
        assert_eq!(verified.mismatch, None);
        assert!(verified.accepted.is_some());
    }

    #[test]
    fn a_row_studio_holds_as_the_files_needs_no_copy_from_before() {
        use crate::settings::bytecode::encode_settings_bytecode;
        let copy = |prefix: &str, values: &[(&str, Value)]| {
            let row = |id: &str, name: &str, class: &str, parent| {
                SettingsBytecodeInstance::new(
                    format!("{prefix}-{id}"),
                    name.into(),
                    class.into(),
                    parent,
                )
            };
            let mut instances = vec![
                row("root", "Workspace", "Workspace", None),
                row("one", "One", "Part", Some(0)),
                row("two", "Two", "Part", Some(0)),
            ];
            for (name, value) in values {
                (instances[2].properties).insert((*name).into(), value.clone());
            }
            encode_settings_bytecode(&SettingsBytecode {
                version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
                instances,
            })
            .expect("encode")
        };
        let desired = copy("d", &[("Transparency", json!(0.25))]);
        let verified = |before: &[u8], observed: &[(&str, Value)]| {
            verified_by_rows(
                Path::new("instances/Workspace.renium"),
                None,
                Some(before),
                &desired,
                &copy("o", observed),
                Verification::default(),
            )
            .expect("verify by rows")
            .map(|verified| verified.mismatch)
        };
        let (transparency, guid) = (
            ("Transparency", json!(0.25)),
            ("HistoryId", json!("00000000000000000000000000000001")),
        );
        let reflectance = ("Reflectance", json!(0.5));
        assert_eq!(
            verified(b"unread", &[transparency.clone(), guid.clone()]),
            Some(None)
        );
        assert_eq!(
            verified(
                b"unread",
                &[transparency.clone(), guid.clone(), reflectance.clone()]
            ),
            None,
            "a value the files lack is told by the copy from before"
        );
        let before = copy("b", &[transparency.clone(), reflectance.clone()]);
        let kept = verified(&before, &[transparency, guid, reflectance]);
        assert!(
            (kept.flatten()).is_some_and(|mismatch| mismatch.contains("Reflectance")),
            "Studio still holds what the push removed"
        );
    }

    #[test]
    fn columnar_verify_accepts_studio_unique_id_and_default_fidelity_but_catches_wrong_values() {
        use crate::settings::bytecode::encode_settings_bytecode;
        let encode = |instances: Vec<SettingsBytecodeInstance>| {
            encode_settings_bytecode(&SettingsBytecode {
                version: crate::settings::bytecode::SETTINGS_BINARY_VERSION,
                instances,
            })
            .expect("encode")
        };
        let make = |prefix: &str,
                    extra: Option<(&str, Value)>,
                    transparency: f64,
                    unique_ids: bool,
                    other_first: bool| {
            let mut instances = vec![SettingsBytecodeInstance::new(
                format!("{prefix}-root"),
                "Workspace".into(),
                "Workspace".into(),
                None,
            )];
            let other = || {
                SettingsBytecodeInstance::new(
                    format!("{prefix}-other"),
                    "Other".into(),
                    "Folder".into(),
                    Some(0),
                )
            };
            if other_first {
                instances.push(other());
            }
            for index in 0..4 {
                let mut twin = SettingsBytecodeInstance::new(
                    format!("{prefix}-{index}"),
                    "Twin".into(),
                    "MeshPart".into(),
                    Some(0),
                );
                twin.properties
                    .insert("Transparency".into(), json!(transparency));
                if unique_ids {
                    twin.properties.insert(
                        "UniqueId".into(),
                        json!({"_type": "UniqueId", "value": format!("0000000000000000000000000000000{index}")}),
                    );
                }
                if let Some((k, v)) = &extra {
                    twin.properties.insert((*k).into(), v.clone());
                }
                instances.push(twin);
            }
            if !other_first {
                instances.push(other());
            }
            encode(instances)
        };
        let policy = Verification {
            pending: &[],
            new_instance_values: None,
            settle: true,
            whole_documents: false,
        };
        let default_cf = json!({
            "_type": "EnumItem",
            "enumType": "Enum.CollisionFidelity",
            "name": "Default",
            "value": 0
        });
        let desired = make("d", None, 0.25, false, false);
        let observed_ok = make("o", Some(("CastShadow", json!(true))), 0.25, true, true);
        let run_places = |observed_bytes: &[u8]| {
            let d = Rows::project(Rows::open(&desired).expect("d open")).expect("d project");
            let o = Rows::project(Rows::open(observed_bytes).expect("o open")).expect("o project");
            let placed = instance_places(&d.document, &o.document).expect("placed");
            assert!(placed.1[1..5].iter().all(|&b| b));
            by_places(
                Path::new("instances/Workspace.renium"),
                (None, None),
                (d, o),
                placed,
                policy,
            )
            .expect("by_places")
        };

        assert!(matches!(run_places(&observed_ok), Verdict::Held(Some(_))));

        let observed_extra = make("o", Some(("CastShadow", json!(false))), 0.25, true, true);
        assert!(
            matches!(run_places(&observed_extra), Verdict::Untold),
            "non-default extra property must not pass holds_in_full"
        );

        let observed_wrong = make("o", None, 0.75, true, true);
        let wrong = verified_by_rows(
            Path::new("instances/Workspace.renium"),
            None,
            None,
            &desired,
            &observed_wrong,
            policy,
        )
        .expect("verify wrong")
        .expect("handled by rows");
        assert!(
            wrong.mismatch.is_some(),
            "wrong Transparency in Studio must be reported"
        );

        let check_matched = |desired_bytes: &[u8], observed_bytes: &[u8]| {
            let (d_doc, d_cols) = Rows::open(desired_bytes).expect("d open");
            let (o_doc, o_cols) = Rows::open(observed_bytes).expect("o open");
            let places = [0, 2, 3, 4, 5, 1];
            let origins = [0, 5, 1, 2, 3, 4];
            crate::settings::bytecode::blocks::bulk_diff::matching_rows_by_column_hash_stores(
                (
                    d_cols.block_store().expect("d store"),
                    o_cols.block_store().expect("o store"),
                ),
                (&d_doc.instances, &o_doc.instances),
                (&places, &origins, &[false, true, true, true, true, false]),
                None,
                &[],
            )
            .expect("column hash")
            .expect("matched mask")
        };
        assert!(
            check_matched(&desired, &observed_ok)[1..5]
                .iter()
                .all(|&m| m),
            "default CastShadow + Studio UniqueId should match without materializing"
        );
        assert!(
            !check_matched(&desired, &observed_extra)[1],
            "non-default CastShadow=false must not match absent"
        );
        let desired_cf = make(
            "d",
            Some(("CollisionFidelity", default_cf)),
            0.25,
            false,
            false,
        );
        let hull_cf = json!({
            "_type": "EnumItem",
            "enumType": "Enum.CollisionFidelity",
            "name": "Hull",
            "value": 1
        });
        let observed_hull = make("o", Some(("CollisionFidelity", hull_cf)), 0.25, true, true);
        assert!(
            !check_matched(&desired_cf, &observed_hull)[1],
            "wrong CollisionFidelity=Hull must be flagged when desired states Default"
        );
        let wrong_cf = verified_by_rows(
            Path::new("instances/Workspace.renium"),
            None,
            None,
            &desired_cf,
            &observed_hull,
            policy,
        )
        .expect("verify cf")
        .expect("handled by rows");
        assert!(
            wrong_cf.mismatch.is_some(),
            "wrong CollisionFidelity in Studio must be reported"
        );
    }
}
