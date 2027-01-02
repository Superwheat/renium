//! A pull of the instances Studio changed values of alone: their rows are
//! captured and replaced in the held stores, and every doubt leaves the pull
//! to the capture of their services.

use std::borrow::Cow;

use super::kept_out::services_kept_back;
use super::structure_pull::{KnownIds, restructured_stores};
use super::*;
use crate::project::package_links::LinkCFrame;
use crate::rbx::encode::weld_stand;
use crate::settings::bytecode::blocks::UnlikeValues;
use crate::studio::native::editor::ChosenInstance;

/// The most stored instances a pull of chosen instances captures and compares
/// under all the touched ones of a store of `count`; past it a capture of the
/// service takes about as long.
pub(super) fn most_captured(count: usize) -> usize {
    (count / 4).max(4_096)
}

/// The most stored instances under a touched one that a capture takes with it;
/// past it the instance is read by itself.
pub(crate) const TAKEN_WITH: usize = if cfg!(test) { 8 } else { 1_024 };

/// The most touched instances one pull captures.
const MOST_ROOTS: usize = 2_048;

/// What the stores and files a pull of chosen instances does not write depend
/// on: an instance's place, its file and whether it is exported.
const INSTANCE_PULL_REFUSED: [&str; 6] = [
    "Name",
    "Parent",
    "ClassName",
    "Archivable",
    "Source",
    crate::editor::paths::SOURCE_PATH_CONTEXT_PROPERTY,
];

/// What `entry` names that a pull of instances does not take: a refused
/// property, unless it is the text of a script the pull `reads`, or anything
/// of the session lock's folder, whose attribute decides whether it is
/// exported.
pub(super) fn names_refused(entry: &TouchedInstance, reads: bool) -> Option<&str> {
    if entry
        .path_segments
        .iter()
        .any(|segment| segment == "__Renium_SessionLock")
    {
        return Some("the session lock");
    }
    let fields = entry.fields.as_ref()?;
    fields.properties.iter().map(String::as_str).find(|name| {
        !(reads && name.eq_ignore_ascii_case("Source"))
            && INSTANCE_PULL_REFUSED
                .iter()
                .any(|refused| refused.eq_ignore_ascii_case(name))
    })
}

fn names_text_alone(fields: &TouchedFields) -> bool {
    let is_text = |name: &String| name.eq_ignore_ascii_case("Source");
    !fields.properties.is_empty()
        && fields.properties.iter().all(is_text)
        && !fields.attributes
        && !fields.tags
}

fn path_of(entry: &TouchedInstance) -> EditorInstancePath {
    EditorInstancePath {
        path_segments: entry.path_segments.clone(),
        path_ordinals: (entry.path_ordinals.iter())
            .map(|ordinal| *ordinal as usize)
            .collect(),
        settings_id: None,
    }
}

/// One store's part of a pull of the instances Studio changed values of
/// alone: the store as held and the roots a capture takes.
pub(crate) struct StoreInstancePull {
    service: String,
    document: SettingsBytecode,
    retained: crate::settings::bytecode::property_edit::RetainedPropertyColumns,
    children: Vec<Vec<usize>>,
    /// Each touched instance: the rows its names lead to, what changed, and
    /// which of the roots it stands at or under.
    touched: Vec<(Vec<usize>, TouchedFields, usize)>,
    scripts: Vec<EditedScript>,
    pub(crate) roots: Vec<InstanceRoot>,
    /// The viewport camera's names where they lead to it alone.
    camera: Option<Vec<String>>,
}

/// A script Studio gave another text.
struct EditedScript {
    /// The rows its names lead to.
    rows: Vec<usize>,
    /// Which of the touched instances it is, unless its text alone changed and
    /// its names tell its row.
    touched: Option<usize>,
    path: EditorInstancePath,
}

/// A touched instance that a capture takes with its subtree, which no other
/// such one stands above, or `alone`.
pub(crate) struct InstanceRoot {
    pub(crate) segments: Vec<String>,
    pub(crate) ordinals: Vec<usize>,
    pub(crate) debug_id: String,
    pub(crate) alone: bool,
    pub(crate) touched: usize,
}

/// One captured instance: its place among the instances of its root's
/// capture, and its values as a capture of its service converts them.
pub(crate) struct CapturedInstance {
    pub(crate) name: String,
    pub(crate) class_name: String,
    pub(crate) parent: Option<usize>,
    pub(crate) values: CapturedValues,
}

pub(crate) struct CapturedValues {
    pub(crate) properties: Map<String, Value>,
    pub(crate) attributes: Map<String, Value>,
    /// The properties a capture of the service takes from the plugin's
    /// reading of the class in place of the native bytes.
    pub(crate) overlaid: Arc<HashSet<String>>,
}

/// How a capture of a service converts the instances of one class: with
/// the native filter of the class where the plugin's schema of it names a
/// property, and with what the plugin reads in place of the bytes.
pub(crate) struct ClassConversion {
    pub(crate) filter: Option<crate::rbx::decode::NativePropertyFilter>,
    pub(crate) overlaid: Arc<HashSet<String>>,
}

/// The conversion of each of `classes` by the plugin's schema `schemas` of
/// them, as `studio::native::editor` derives it for a capture of a service.
pub(crate) fn class_conversions<'c>(
    database: &rbx_reflection::ReflectionDatabase<'_>,
    schemas: &crate::roblox::schema::PropertySchemaMap,
    classes: impl IntoIterator<Item = &'c str>,
) -> HashMap<String, ClassConversion> {
    let classes = classes.into_iter().collect::<BTreeSet<_>>();
    let mut filters = (classes.iter())
        .filter(|class| schemas.contains_key(**class))
        .map(|class| {
            let filter = crate::rbx::decode::native_property_filter(database, class);
            (class.to_string(), filter)
        })
        .collect::<HashMap<_, _>>();
    let (overlay, ..) =
        crate::rbx::decode::native_overlay_property_schemas(database, schemas, &filters);
    (classes.into_iter())
        .map(|class| {
            let overlaid = (overlay.get(class).into_iter().flatten())
                .map(|entry| entry.name.clone())
                .collect();
            let conversion = ClassConversion {
                filter: filters.remove(class),
                overlaid: Arc::new(overlaid),
            };
            (class.to_string(), conversion)
        })
        .collect()
}

impl StoreInstancePull {
    /// Plans the pull of the touched instances `entries` over the held store
    /// `bytes` of the instance that the names `target` lead to from its service
    /// down, or says why there is none.
    pub(crate) fn plan(
        target: &[String],
        bytes: &[u8],
        entries: &[TouchedInstance],
    ) -> std::result::Result<Self, String> {
        let (service, above) = (&target[0], target.len() - 1);
        if service == crate::roblox::schema::MATERIAL_SERVICE_CLASS {
            return Err("MaterialService keeps a stored value no capture holds".into());
        }
        let (mut document, mut retained) =
            crate::settings::bytecode::property_edit::decode_for_property_edit(bytes)
                .map_err(|_| "the store does not decode")?;
        let count = document.instances.len();
        let children = children_of(&document)?;
        let viewport = crate::settings::equivalence::workspace_current_camera_index(&document);
        let camera = viewport.and_then(|row| camera_names(&document, &children, row));
        let mut touched = Vec::<(&TouchedInstance, Vec<usize>, TouchedFields)>::new();
        let mut places = HashSet::new();
        let mut scripts = Vec::new();
        for entry in entries {
            let fields = entry
                .fields
                .as_ref()
                .ok_or("an instance changed that Studio named nothing of")?;
            let is_top = entry.path_segments.len() <= target.len();
            // A mapped folder is an instance like any other, a service is not.
            if !entry.path_segments.starts_with(target)
                || is_top && (above == 0 || names_refused(entry, false).is_some())
            {
                return Err("the instance of a store itself changed".into());
            }
            let rows = leading_to(&document, &children, &entry.path_segments[above..]);
            let is_script = !rows.is_empty()
                && (rows.iter())
                    .all(|row| is_lua_source_class(&document.instances[*row].class_name));
            if let Some(name) = names_refused(entry, is_script) {
                return Err(format!("{name} changed"));
            }
            if camera.as_ref() == Some(&entry.path_segments) {
                continue;
            }
            if rows.is_empty() {
                return Err("a touched instance is none the store holds".into());
            }
            if names_refused(entry, false).is_some() {
                let alone = rows.len() == 1 && names_text_alone(fields);
                scripts.push(EditedScript {
                    rows: rows.clone(),
                    touched: (!alone).then_some(touched.len()),
                    path: path_of(entry),
                });
                if alone {
                    continue;
                }
            }
            if !places.insert((&entry.path_segments, &entry.path_ordinals)) {
                return Err("two touched instances stand at one path".into());
            }
            touched.push((entry, rows, fields.clone()));
        }
        let alone = (touched.iter())
            .map(|(_, rows, _)| matches!(rows[..], [row] if holds_more(&children, row, TAKEN_WITH)))
            .collect::<Vec<_>>();
        let with_all = (touched.iter().zip(&alone))
            .filter(|((_, rows, _), alone)| {
                !**alone && rows.iter().any(|row| !children[*row].is_empty())
            })
            .map(|((entry, ..), _)| *entry)
            .collect::<Vec<_>>();
        let roots = (touched.iter().enumerate())
            .filter(|(_, (entry, ..))| !with_all.iter().any(|outer| stands_within(entry, outer)))
            .map(|(at, (entry, _, fields))| {
                let path = path_of(entry);
                InstanceRoot {
                    segments: path.path_segments,
                    ordinals: path.path_ordinals,
                    debug_id: fields.debug_id.clone(),
                    alone: alone[at],
                    touched: at,
                }
            })
            .collect::<Vec<_>>();
        // The rows under each row the names of a root lead to, one of which
        // the capture takes.
        let mut under = vec![0; count];
        let mut most = 0;
        let mut namesakes = Vec::new();
        for root in &roots {
            let rows = &touched[root.touched].1;
            for &row in rows.iter() {
                if under[row] == 0 {
                    let subtree = if root.alone {
                        let links = (children[row].iter().copied())
                            .filter(|child| document.instances[*child].class_name == "PackageLink");
                        std::iter::once(row).chain(links).collect()
                    } else {
                        subtree(&children, row)
                    };
                    for &row in &subtree {
                        let class = document.instances[row].class_name.as_str();
                        if viewport == Some(row) || class == "PackageLink" {
                            return Err(format!("a {class} stands under a touched instance"));
                        }
                    }
                    under[row] = subtree.len();
                    if rows.len() > 1 {
                        namesakes.push(row);
                    }
                }
            }
            most += rows.iter().map(|row| under[*row]).max().unwrap_or(0);
        }
        let limit = most_captured(count);
        if most > limit {
            return Err(format!(
                "more than {limit} stored instances stand under the touched ones"
            ));
        }
        namesakes.sort_unstable();
        retained
            .give(&mut document, &namesakes, "UniqueId")
            .map_err(|_| "the store's instances do not read")?;
        let root_of = (touched.iter().enumerate())
            .map(|(at, (entry, ..))| {
                roots.iter().position(|root| {
                    root.touched == at
                        || !root.alone && stands_within(entry, touched[root.touched].0)
                })
            })
            .collect::<Option<Vec<_>>>()
            .ok_or("a touched instance stands under no root")?;
        let touched = (touched.into_iter().zip(root_of))
            .map(|((_, rows, fields), root)| (rows, fields, root))
            .collect();
        Ok(Self {
            service: service.clone(),
            document,
            retained,
            children,
            touched,
            scripts,
            roots,
            camera,
        })
    }

    /// The scripts whose text the pull reads.
    pub(crate) fn scripts(&self) -> impl Iterator<Item = (String, EditorInstancePath)> + '_ {
        (self.scripts.iter()).map(|script| (self.service.clone(), script.path.clone()))
    }

    fn script_at(&self, entry: &TouchedInstance) -> Option<&EditedScript> {
        let at = path_of(entry);
        self.scripts.iter().find(|script| {
            script.path.path_segments == at.path_segments
                && script.path.path_ordinals == at.path_ordinals
        })
    }

    /// The roots a capture takes by themselves.
    fn alone(&self) -> impl Iterator<Item = &InstanceRoot> {
        self.roots.iter().filter(|root| root.alone)
    }

    /// The class of each of them.
    fn classes_alone(&self) -> impl Iterator<Item = &str> {
        self.alone().map(|root| {
            let row = self.touched[root.touched].0[0];
            self.document.instances[row].class_name.as_str()
        })
    }

    /// The root `entry` stands at or under, by its names and ordinals.
    fn root_of(&self, entry: &TouchedInstance) -> Option<usize> {
        self.roots.iter().position(|root| {
            entry.path_segments.starts_with(&root.segments)
                && !(root.alone && entry.path_segments.len() > root.segments.len())
                && entry.path_ordinals.len() >= root.ordinals.len()
                && (entry.path_ordinals.iter())
                    .zip(&root.ordinals)
                    .all(|(entry, root)| *entry as usize == *root)
        })
    }

    /// Whether a change Studio reports since the pull's proof leaves its
    /// capture what a whole pull would capture: values it names of a
    /// captured instance or one under it, or of the viewport camera.
    fn holds(&self, entry: &TouchedInstance) -> bool {
        let read = self.script_at(entry).is_some();
        entry.kind == "values"
            && (entry.fields.as_ref()).is_some_and(|fields| {
                names_refused(entry, read).is_none()
                    && (self.camera.as_ref() == Some(&entry.path_segments)
                        || read && names_text_alone(fields)
                        || self.root_of(entry).is_some())
            })
    }

    /// The same of a change in `service`.
    fn takes(&self, service: &str, entry: &TouchedInstance) -> bool {
        self.service == service && self.holds(entry)
    }

    /// Takes what Studio names of the captured instances in `entries`, its
    /// changes since the pull's proof, for named as well: the capture came
    /// after the proof and may hold any of them.
    pub(crate) fn name_since(
        &mut self,
        entries: &[TouchedInstance],
    ) -> std::result::Result<(), String> {
        for entry in entries {
            if self.camera.as_ref() == Some(&entry.path_segments)
                || self.script_at(entry).is_some()
                    && entry.fields.as_ref().is_some_and(names_text_alone)
            {
                continue;
            }
            let (Some(fields), Some(at)) = (&entry.fields, self.root_of(entry)) else {
                return Err("a change since the proof is of no captured instance".into());
            };
            let root = &self.roots[at];
            let mut rows = self.touched[root.touched].0.clone();
            for name in &entry.path_segments[root.segments.len()..] {
                rows = (rows.iter().flat_map(|row| &self.children[*row]).copied())
                    .filter(|row| self.document.instances[*row].name == *name)
                    .collect();
            }
            self.touched.push((rows, fields.clone(), at));
        }
        Ok(())
    }

    /// The store with each touched instance's row as `captured` (the
    /// instances of each root's capture, the root first) holds it; `None`
    /// where a pull counts that as no change. Says why where the capture holds
    /// anything Studio did not name, or does not hold a value it named or one
    /// a push `sent`.
    pub(crate) fn apply(
        &mut self,
        captured: &[Vec<CapturedInstance>],
        sent: &UnlikeValues,
    ) -> std::result::Result<Option<Vec<u8>>, String> {
        let database = rbx_reflection_database::get().map_err(|_| "no reflection database")?;
        if captured.len() != self.roots.len() {
            return Err("the capture holds other roots than asked".into());
        }
        let tops = (self.roots.iter().zip(captured))
            .map(|(root, instances)| {
                (instances.first())
                    .filter(|top| top.parent.is_none())
                    .and_then(|top| paired_row(&self.document, &self.touched[root.touched].0, top))
                    .ok_or("a captured root is none of the stored instances at its path")
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut read = (tops.iter().zip(&self.roots))
            .flat_map(|(top, root)| match root.alone {
                true => vec![*top],
                false => subtree(&self.children, *top),
            })
            .collect::<Vec<_>>();
        read.sort_unstable();
        read.dedup();
        (self.retained)
            .materialize(&mut self.document, &read)
            .map_err(|_| "the store's instances do not read")?;
        let mut paired = HashMap::<usize, (usize, usize)>::new();
        for (index, (top, instances)) in tops.into_iter().zip(captured).enumerate() {
            let mut below = vec![Vec::new(); instances.len()];
            for (at, instance) in instances.iter().enumerate().skip(1) {
                let parent = (instance.parent)
                    .filter(|parent| *parent < at)
                    .ok_or("the capture holds an instance without its parent")?;
                below[parent].push(at);
            }
            let mut pending = vec![(0, top)];
            while let Some((at, row)) = pending.pop() {
                if paired.insert(row, (index, at)).is_some() {
                    return Err("two captured instances are one stored instance".into());
                }
                if self.roots[index].alone {
                    continue;
                }
                if below[at].len() != self.children[row].len() {
                    return Err("a captured instance holds other children than stored".into());
                }
                for child in &below[at] {
                    let held = paired_row(&self.document, &self.children[row], &instances[*child])
                        .ok_or("a captured instance is none of the stored ones at its place")?;
                    pending.push((*child, held));
                }
            }
        }
        if !sent.keys().all(|row| paired.contains_key(row)) {
            return Err(SENT_ELSEWHERE.into());
        }
        let mut named = HashMap::<usize, TouchedFields>::new();
        for (rows, fields, root) in &mut self.touched {
            rows.retain(|row| paired.get(row).is_some_and(|(index, _)| index == root));
            let [row] = rows.as_slice() else {
                return Err("a touched instance is not told from its namesakes".into());
            };
            match named.get_mut(row) {
                Some(merged) => {
                    merged.properties.extend(fields.properties.iter().cloned());
                    merged.attributes |= fields.attributes;
                    merged.tags |= fields.tags;
                }
                None => {
                    named.insert(*row, fields.clone());
                }
            }
        }
        let mut rows = paired.into_iter().collect::<Vec<_>>();
        rows.sort_unstable();
        let mut changed = Vec::new();
        for (row, (index, at)) in rows {
            let held = &self.document.instances[row];
            let fields = (named.get(&row), sent.get(&row));
            let values = &captured[index][at].values;
            let now = accepted_row((database, &self.service), held, values, fields)?;
            if now != *held {
                changed.push((row, now));
            }
        }
        if changed.is_empty() {
            return Ok(None);
        }
        // A pull that counts every change as none leaves the store alone.
        let (mut as_held, mut as_named) = (true, true);
        for (row, now) in &changed {
            let held = &self.document.instances[*row];
            match crate::settings::equivalence::pulled_instance_values_unchanged(
                held,
                now,
                Some(&self.service),
            ) {
                Ok(Some((same_held, same_named))) => {
                    as_held &= same_held;
                    as_named &= same_named;
                }
                _ => return Err("an enum item of a changed instance gains its type".into()),
            }
        }
        if as_held || as_named {
            return Ok(None);
        }
        let changed_rows = changed.len();
        for (row, now) in changed {
            self.document.instances[row] = now;
        }
        log_global(
            5,
            format_args!(
                "[renium] baseline: instance pull of {}: {changed_rows} rows changed of {} captured",
                self.service,
                captured.iter().map(Vec::len).sum::<usize>()
            ),
        );
        (self.retained.encode(&self.document))
            .map(Some)
            .map_err(|_| "the store does not encode".into())
    }

    /// The files of `held`, the store at `store` and those of its scripts, that
    /// hold something else than Studio does: `captured` and `sent` as `apply`
    /// takes them, and the `texts` of `scripts`, whose files `told` takes.
    pub(crate) fn files(
        &mut self,
        (held, store): (&ProjectSnapshot, &Path),
        (captured, texts): (&[Vec<CapturedInstance>], Vec<Option<String>>),
        (sent, told): (&UnlikeValues, &mut BTreeSet<PathBuf>),
    ) -> std::result::Result<Vec<TouchedStore>, String> {
        let mut files = (self.apply(captured, sent)?.into_iter())
            .map(|now| (store.to_path_buf(), now))
            .collect::<Vec<_>>();
        let texts = (self.scripts.iter().zip(texts))
            .map(|(script, text)| {
                let rows = (script.touched).map_or(&script.rows, |at| &self.touched[at].0);
                Ok((rows[0], text.ok_or("the text of a script did not read")?))
            })
            .collect::<std::result::Result<Vec<_>, String>>()?;
        let mut rows = texts.iter().map(|(row, _)| *row).collect::<Vec<_>>();
        rows.sort_unstable();
        let context = crate::editor::paths::SOURCE_PATH_CONTEXT_PROPERTY;
        (self.retained.give(&mut self.document, &rows, context))
            .map_err(|_| "the store's instances do not read")?;
        let scripts = files_of_texts(&self.document, (held, store), texts)?;
        told.extend(scripts.iter().map(|(path, _)| path.clone()));
        files.extend((scripts.into_iter()).filter_map(|(path, text)| Some((path, text?))));
        Ok((files.into_iter())
            .map(|(path, now)| TouchedStore {
                service: self.service.clone(),
                path,
                now: Some(now.into()),
                restructured: None,
                // `accepted_row` takes no reference.
                refers_out: false,
            })
            .collect())
    }
}

/// Script files, each with its text in Studio where it holds another.
pub(super) type FilesOfTexts = Vec<(PathBuf, Option<Vec<u8>>)>;

/// The files of `held` that hold the scripts at some rows of `document`, the
/// store at `store`, whose text in Studio `texts` says.
pub(super) fn files_of_texts(
    document: &SettingsBytecode,
    (held, store): (&ProjectSnapshot, &Path),
    texts: Vec<(usize, String)>,
) -> std::result::Result<FilesOfTexts, String> {
    let rows = texts.iter().map(|(row, _)| *row).collect::<Vec<_>>();
    let paths = super::merge::source_paths_of_rows(document, store, &rows)
        .map_err(|error| format!("{error:#}"))?;
    let mut files = Vec::new();
    for (path, (_, text)) in paths.into_iter().zip(texts) {
        let (path, was) = (path.into_iter())
            .flat_map(|path| [Some(path.clone()), other_file_form(&path)])
            .flatten()
            .find_map(|path| match held.entries.get(&path)? {
                SnapshotEntry::File(was) => Some((path, was)),
                _ => None,
            })
            .ok_or("a script has no file")?;
        let alike = same_text(was, &text);
        files.push((path, (!alike).then(|| text.into_bytes())));
    }
    Ok(files)
}

/// Whether the file of a script holds its text, whatever ends the lines.
pub(super) fn same_text(file: &[u8], text: &str) -> bool {
    use crate::system::text::normalized_source_bytes as normalized;
    normalized(file).eq(normalized(text.as_bytes()))
}

/// Whether more than `most` rows stand under `top`.
pub(super) fn holds_more(children: &[Vec<usize>], top: usize, most: usize) -> bool {
    let mut rows = vec![top];
    let mut at = 0;
    while let Some(&row) = rows.get(at).filter(|_| rows.len() <= most + 1) {
        rows.extend(&children[row]);
        at += 1;
    }
    rows.len() > most + 1
}

/// The rows right below each row.
pub(super) fn children_of(
    document: &SettingsBytecode,
) -> std::result::Result<Vec<Vec<usize>>, String> {
    let mut children = vec![Vec::new(); document.instances.len()];
    for (row, instance) in document.instances.iter().enumerate() {
        if let Some(parent) = instance.parent_index {
            (children.get_mut(parent))
                .ok_or("the store names a parent it does not hold")?
                .push(row);
        }
    }
    Ok(children)
}

/// The rows the names of `path` lead to.
fn leading_to(document: &SettingsBytecode, children: &[Vec<usize>], path: &[String]) -> Vec<usize> {
    let mut rows = (0..children.len())
        .filter(|row| document.instances[*row].parent_index.is_none())
        .collect::<Vec<_>>();
    for (depth, name) in path.iter().enumerate() {
        if depth > 0 {
            rows = rows
                .iter()
                .flat_map(|row| &children[*row])
                .copied()
                .collect();
        }
        rows.retain(|row| document.instances[*row].name == *name);
    }
    rows
}

/// The names that lead to the viewport camera at `row` alone. A pull keeps
/// the stored one whatever Studio holds.
pub(super) fn camera_names(
    document: &SettingsBytecode,
    children: &[Vec<usize>],
    row: usize,
) -> Option<Vec<String>> {
    let mut path = vec![document.instances[row].name.clone()];
    let mut above = document.instances[row].parent_index;
    while let Some(parent) = above.filter(|_| path.len() <= children.len()) {
        path.insert(0, document.instances[parent].name.clone());
        above = document.instances[parent].parent_index;
    }
    (leading_to(document, children, &path) == [row]).then_some(path)
}

/// Whether `inner` stands below `outer`, by where Studio says they stand.
pub(super) fn stands_within(inner: &TouchedInstance, outer: &TouchedInstance) -> bool {
    outer.path_segments.len() < inner.path_segments.len()
        && inner.path_segments.starts_with(&outer.path_segments)
        && inner.path_ordinals.starts_with(&outer.path_ordinals)
}

/// `top` and every row below it.
pub(super) fn subtree(children: &[Vec<usize>], top: usize) -> Vec<usize> {
    let mut rows = vec![top];
    let mut at = 0;
    while let Some(&row) = rows.get(at) {
        rows.extend(&children[row]);
        at += 1;
    }
    rows
}

/// The stored row among `rows` that `captured` is: the one of its name and
/// class, told by its UniqueId among several.
fn paired_row(
    document: &SettingsBytecode,
    rows: &[usize],
    captured: &CapturedInstance,
) -> Option<usize> {
    let alike = (rows.iter().copied())
        .filter(|row| {
            let held = &document.instances[*row];
            held.name == captured.name && held.class_name == captured.class_name
        })
        .collect::<Vec<_>>();
    if let [row] = alike.as_slice() {
        return Some(*row);
    }
    let id = captured.values.properties.get("UniqueId")?;
    let mut told = alike.into_iter().filter(|row| {
        (document.instances[*row].properties.get("UniqueId"))
            .is_some_and(|held| crate::settings::held::same(held, id))
    });
    let row = told.next()?;
    told.next().is_none().then_some(row)
}

/// `held` with what Studio named of it taken from `captured`, or why the two
/// differ otherwise. A value the capture does not carry (Archivable, one the
/// plugin's reading supplies, a reference) stays as held, where Studio did not
/// name it and no push `sent` it.
pub(super) fn accepted_row(
    (database, service): (&rbx_reflection::ReflectionDatabase<'_>, &str),
    held: &SettingsBytecodeInstance,
    captured: &CapturedValues,
    (fields, sent): (Option<&TouchedFields>, Option<&BTreeSet<String>>),
) -> std::result::Result<SettingsBytecodeInstance, String> {
    use crate::settings::equivalence::{
        pull_leaves_value, reconciliation_property_is_always_engine_state as is_engine_state,
        reconciliation_store_values_map_equal, reconciliation_value_contains_reference as refers,
    };
    let class = held.class_name.as_str();
    let named =
        |name: &str| fields.is_some_and(|fields| names_property(database, class, fields, name));
    if let Some(name) = (captured.overlaid.iter()).find(|name| fields.is_some() && named(name)) {
        return Err(format!("{name} changed, which the capture does not hold"));
    }
    let mut row = held.clone();
    let names = (held.properties.keys())
        .chain(captured.properties.keys())
        .collect::<BTreeSet<_>>();
    for name in names {
        let (was, now) = (held.properties.get(name), captured.properties.get(name));
        if was
            .zip(now)
            .is_some_and(|(was, now)| crate::settings::held::same(was, now))
        {
            continue;
        }
        let named = named(name);
        let carried = !name.eq_ignore_ascii_case("Source")
            && name != "Archivable"
            && !was.is_some_and(refers)
            && !now.is_some_and(refers)
            && !captured.overlaid.contains(name.as_str());
        let is_id = name == "UniqueId" && !captured.overlaid.contains(name.as_str());
        if is_id || carried && !named {
            if !is_id && pull_leaves_value(Some(service), class, name, (was, now)) {
                continue;
            }
            // Studio keeps some values up to date itself, such as the bounds
            // of the meshes in a model that moved, and says nothing of them.
            if is_id || now.is_none() || !is_engine_state(Some(database), class, name) {
                return Err(format!("{name} differs where Studio named no change"));
            }
        }
        if !carried {
            // The file of a script holds its text.
            let in_file = name.eq_ignore_ascii_case("Source") && is_lua_source_class(class);
            if named && !in_file {
                return Err(format!("{name} changed, which the capture does not hold"));
            }
            if sent.is_some_and(|sent| sent.contains(name)) {
                return Err(format!(
                    "the capture does not hold {name}, and a push sent it"
                ));
            }
            continue;
        }
        match now {
            Some(now) => row.properties.insert(name.clone(), now.clone()),
            None => row.properties.remove(name),
        };
    }
    let (was, now) = (&held.attributes, &captured.attributes);
    if !fields.is_some_and(|fields| fields.attributes) {
        if !reconciliation_store_values_map_equal(Some(service), was, now) {
            return Err("attributes differ where Studio named no change".into());
        }
    } else if was != now {
        if was.values().chain(now.values()).any(refers) {
            return Err("a changed attribute holds a reference".into());
        }
        row.attributes.clone_from(now);
    }
    Ok(row)
}

/// Whether Studio, naming `fields`, said the property a store holds as
/// `name` changed: under its name, its logical one or the one a file alone
/// gives it, as the content its named id became, as the mirror of a Decal's
/// named texture, or as the shapes Studio makes of a Terrain's named voxels.
fn names_property(
    database: &rbx_reflection::ReflectionDatabase<'_>,
    class: &str,
    fields: &TouchedFields,
    name: &str,
) -> bool {
    use crate::rbx::encode::rbx_logical_property_name as logical;
    use crate::settings::equivalence::serialized_only_logical_name as file_only;
    let held = logical(database, class, name).unwrap_or(name);
    let [voxels, shapes] = crate::editor::types::TERRAIN_GRIDS;
    name == "Tags" && fields.tags
        || name == shapes && fields.properties.iter().any(|named| named == voxels)
        || fields.properties.iter().any(|named| {
            let named = match file_only(database, class, named) {
                Some(logical) => logical,
                None => logical(database, class, named).unwrap_or(named),
            };
            let successor = crate::bytecode::content_successor(class, named);
            [Some(named), successor.as_deref()]
                .into_iter()
                .flatten()
                .any(|named| {
                    named.eq_ignore_ascii_case(held)
                        || crate::bytecode::decal_texture_mirror(class, named)
                            .is_some_and(|mirror| mirror.eq_ignore_ascii_case(held))
                })
        })
}

/// Whether nothing moved in Studio, as `scope` says, but what a push made of
/// the `stores`, each as it was and as it is, and texts of scripts.
pub(crate) fn is_of_push(
    scope: &ProofScope,
    stores: &[(PathBuf, [SnapshotEntry; 2])],
) -> Result<bool> {
    let ProofScope::Services {
        services, touched, ..
    } = scope
    else {
        return Ok(false);
    };
    let mut named = Vec::new();
    for service in services {
        let Some(Some(entries)) = touched.get(service) else {
            return Ok(false);
        };
        for entry in entries {
            match &entry.fields {
                Some(fields) if entry.kind == "values" => {
                    if !names_text_alone(fields) {
                        named.push((entry, fields));
                    }
                }
                _ => return Ok(false),
            }
        }
    }
    if named.is_empty() {
        return Ok(true);
    }
    let mut sent = Vec::new();
    for (path, sides) in stores {
        let (Some(target), [SnapshotEntry::File(was), SnapshotEntry::File(now)]) =
            (crate::project::storage::store_target(path), sides)
        else {
            return Ok(false);
        };
        sent.extend(values_sent(&target, [was, now])?);
    }
    let database = rbx_reflection_database::get()?;
    Ok(named.into_iter().all(|(entry, fields)| {
        sent.iter().any(|sent| {
            let gave = |property: &String| {
                let one = TouchedFields {
                    debug_id: String::new(),
                    properties: vec![property.clone()],
                    attributes: false,
                    tags: false,
                };
                let mut names = sent.properties.iter();
                names.any(|name| names_property(database, &sent.class, &one, name))
            };
            sent.path == entry.path_segments
                && (sent.attributes || !fields.attributes)
                && (sent.properties.contains("Tags") || !fields.tags)
                && fields.properties.iter().all(gave)
        })
    }))
}

/// The values of an instance that a push sent.
struct SentValues {
    path: Vec<String>,
    class: String,
    properties: BTreeSet<String>,
    attributes: bool,
}

/// Those of each instance that no other has the path of, where the push left
/// all others of the store at `target` where they were.
fn values_sent(target: &[String], [was, now]: [&FileBytes; 2]) -> Result<Vec<SentValues>> {
    use crate::settings::bytecode::blocks::{decode_rows_with_structure, values_unlike};
    let Some(unlike) = values_unlike(was, now)? else {
        return Ok(Vec::new());
    };
    let structure = SettingsBytecode::held_structure(now)?;
    let instances = &structure.instances;
    let rows = unlike.keys().copied().collect::<Vec<_>>();
    if rows.len() > MOST_ROOTS {
        return Ok(Vec::new());
    }
    let read = |side: &FileBytes| decode_rows_with_structure(side, instances, &rows);
    let (stood, stands) = (read(was)?, read(now)?);
    let above = |row: usize| std::iter::successors(Some(row), |row| instances[*row].parent_index);
    let mut namesakes = (rows.iter().copied().flat_map(above))
        .map(|row| {
            (
                (instances[row].parent_index, instances[row].name.as_str()),
                0,
            )
        })
        .collect::<HashMap<_, usize>>();
    let parents = (namesakes.keys().map(|(parent, _)| *parent)).collect::<HashSet<_>>();
    for instance in instances
        .iter()
        .filter(|row| parents.contains(&row.parent_index))
    {
        if let Some(count) = namesakes.get_mut(&(instance.parent_index, instance.name.as_str())) {
            *count += 1;
        }
    }
    let sides = stood.into_iter().zip(stands);
    let sent = (unlike.into_iter().zip(sides)).filter_map(|((row, properties), (was, now))| {
        let mut path = target[..target.len() - 1].to_vec();
        let own = path.len();
        for row in above(row) {
            let instance = &instances[row];
            let is_told = namesakes[&(instance.parent_index, instance.name.as_str())] == 1;
            path.push(is_told.then(|| instance.name.clone())?);
        }
        path[own..].reverse();
        Some(SentValues {
            path,
            class: now.class_name,
            properties,
            attributes: was.attributes != now.attributes,
        })
    });
    Ok(sent.collect())
}

/// The premise of a pull of chosen instances once Studio moved as `now`
/// says since its proof: inside where it changed only what `pulls` capture.
pub(crate) fn instance_premise(now: &ProofScope, pulls: &[&StoreInstancePull]) -> ScopedPremise {
    let ProofScope::Services {
        services, touched, ..
    } = now
    else {
        return ScopedPremise::False;
    };
    let inside = services.iter().all(|service| {
        let Some(Some(entries)) = touched.get(service) else {
            return false;
        };
        (entries.iter()).all(|entry| pulls.iter().any(|pull| pull.takes(service, entry)))
            && pulls.iter().any(|pull| pull.service == *service)
    });
    if inside {
        ScopedPremise::Inside
    } else {
        ScopedPremise::False
    }
}

impl ScopedPull {
    /// What the touched instances alone make of the held stores, which are
    /// `studio` as a capture read them, and the services that have to be
    /// captured whole.
    pub(super) fn touched_stores(
        &self,
        (bridge, runtime): (&BridgeServer, &str),
        args: &crate::cli::PullArgs,
        (studio, sent): (&ProjectSnapshot, &Sent),
    ) -> Result<TouchedStores> {
        #[cfg(test)]
        {
            let files = match self.held.held_at_pull() {
                Some(_) => studio,
                None => &self.held.project,
            };
            let answer = super::push_flow_tests::touched(files, (studio, sent), &self.moved);
            if let Some(taken) = answer {
                return taken;
            }
        }
        touched_stores(
            (bridge, runtime),
            (studio, sent),
            ((!self.live).then_some(&self.proof), true),
            (&self.moved.clone().mapped_whole(&args.project_root)?, true),
        )
    }
}

/// Writes the stores `written` as a pull of their services does; `None` where
/// that failed before it wrote any.
pub(super) fn pull_instance_stores(
    args: &crate::cli::PullArgs,
    files: &ProjectSnapshot,
    written: (&[TouchedStore], &BTreeSet<String>),
    bridge: &BridgeServer,
) -> Result<Option<crate::snapshot::export::PublishedProjectChanges>> {
    if written.0.is_empty() {
        crate::snapshot::export::note_sync_completion(bridge);
        return Ok(Some(Default::default()));
    }
    let mut reached = false;
    let check = || {
        reached = true;
        Ok(())
    };
    match publish_instance_stores(args, files, written, check, bridge) {
        Err(error) if !reached => {
            log_not_taken(&format!("nothing was written: {error:#}"));
            Ok(None)
        }
        published => published.map(Some),
    }
}

/// What pushes changed since the last pull.
#[derive(Default)]
pub(crate) struct Sent {
    /// The rows they gave other values, of each store.
    pub(crate) values: BTreeMap<PathBuf, UnlikeValues>,
    /// The stores they changed the instances of, as the files hold them.
    pub(crate) stores: BTreeMap<PathBuf, FileBytes>,
    /// The script files of each service they changed, made or removed, and the
    /// folders of those.
    pub(crate) scripts: BTreeMap<String, BTreeSet<PathBuf>>,
    /// The files that no instance tells.
    pub(crate) files: HashSet<PathBuf>,
    /// How Studio has the same-named siblings of these stores in another order
    /// than the files.
    pub(crate) order: BTreeMap<PathBuf, Apart>,
}

impl Sent {
    /// What makes `now` of the files that held `then` at the last pull.
    /// `studio` takes the stores they changed the instances of as that left
    /// them, and `service_of` tells whose a script file is.
    pub(crate) fn since<'h>(
        then: impl IntoIterator<Item = (&'h PathBuf, &'h Option<SnapshotEntry>)>,
        now: &ProjectSnapshot,
        studio: &mut HeldEntries,
        service_of: impl Fn(&Path) -> Option<String>,
    ) -> Result<Self> {
        let mut sent = Self::default();
        for (path, then) in then {
            let (Some(SnapshotEntry::File(before)), Some(SnapshotEntry::File(files)), Some(_)) =
                (then, now.entries.get(path), service_of_store(path))
            else {
                let of_scripts = [then.as_ref(), now.entries.get(path)]
                    .into_iter()
                    .flatten()
                    .all(|entry| match entry {
                        SnapshotEntry::Directory => true,
                        SnapshotEntry::File(_) => is_source_path(path),
                        SnapshotEntry::Symlink { .. } => false,
                    });
                match service_of(path).filter(|_| of_scripts) {
                    Some(service) => sent
                        .scripts
                        .entry(service)
                        .or_default()
                        .insert(path.clone()),
                    None => sent.files.insert(path.clone()),
                };
                continue;
            };
            match crate::settings::bytecode::blocks::values_unlike(before, files)? {
                Some(rows) => _ = sent.values.insert(path.clone(), rows),
                None => {
                    sent.stores.insert(path.clone(), files.clone());
                    studio.insert(path.clone(), then.clone());
                }
            }
        }
        Ok(sent)
    }

    /// The services they changed something of.
    fn services(&self) -> impl Iterator<Item = String> + '_ {
        let stores = self.values.keys().chain(self.stores.keys());
        (stores.filter_map(|store| service_of_store(store))).chain(self.scripts.keys().cloned())
    }

    /// Refuses a pull that read the scripts of the files `told` alone of
    /// `service` where pushes changed the file of another, or left a folder of
    /// `files` without a script, which a pull removes.
    pub(crate) fn scripts_told(
        &self,
        service: &str,
        told: &BTreeSet<PathBuf>,
        files: &ProjectSnapshot,
    ) -> std::result::Result<(), String> {
        for path in self.scripts.get(service).into_iter().flatten() {
            let is_told = match files.entries.get(path) {
                Some(SnapshotEntry::Directory) => holds_scripts(files, path, |_| true),
                None if !is_source_path(path) => true,
                _ => told.contains(path),
            };
            if !is_told {
                return Err(SENT_ELSEWHERE.into());
            }
        }
        Ok(())
    }
}

/// The `rows` of the store `files` by their numbers in `there`, which may hold
/// the same instances in other places; `None` where it lacks one.
pub(super) fn numbered_as_in(
    rows: &UnlikeValues,
    files: &FileBytes,
    there: &FileBytes,
) -> Result<Option<UnlikeValues>> {
    if crate::settings::bytecode::blocks::same_structure_frame(files, there) {
        return Ok(Some(rows.clone()));
    }
    let files = SettingsBytecode::held_structure(files)?;
    let there = SettingsBytecode::held_structure(there)?.rows_of_ids();
    let numbered = rows.iter().map(|(row, names)| {
        let id = &files.instances.get(*row)?.settings_id;
        Some((*there.get(id)?, names.clone()))
    });
    Ok(numbered.collect())
}

/// Whether a script file that `stays` stands under `folder` in `files`.
pub(super) fn holds_scripts(
    files: &ProjectSnapshot,
    folder: &Path,
    stays: impl Fn(&Path) -> bool,
) -> bool {
    (files.entries.at_and_below(folder)).any(|(path, entry)| {
        matches!(entry, SnapshotEntry::File(_)) && is_source_path(path) && stays(path)
    })
}

/// Why a pull of chosen instances does not take a store a push changed.
pub(crate) const SENT_ELSEWHERE: &str = "a push changed an instance Studio did not name";

fn log_not_taken(reason: &str) {
    log_global(
        5,
        format_args!("[renium] baseline: instance pull not taken: {reason}"),
    );
}

/// What Studio touched in each service; `None` where it moved as a whole.
pub(crate) type TouchedServices = BTreeMap<String, Option<Vec<TouchedInstance>>>;

/// Where Studio moved since a proof.
#[derive(Clone, Default)]
pub(crate) struct StudioMoved {
    pub(crate) services: BTreeSet<String>,
    pub(crate) touched: TouchedServices,
    /// Those where it may have moved what another store refers to.
    pub(crate) paths_moved: BTreeSet<String>,
    /// The services whose stores refer to that: a capture writes such a
    /// reference from where its target stands now.
    pub(crate) referring: BTreeSet<String>,
    /// Where something other than the stores of a service tells of instances.
    pub(crate) told: BTreeMap<String, Vec<config::ToldPlace>>,
    /// The filters that keep something of Studio's from the files.
    pub(crate) filters: Vec<config::FilterRule>,
    /// The services where it moved too that a pull of chosen ones leaves to a
    /// later one.
    pub(crate) beside: BTreeSet<String>,
}

impl StudioMoved {
    /// What of this a pull of the services `chosen` takes, or why only a
    /// capture of these tells it.
    pub(super) fn only_in(
        mut self,
        chosen: &BTreeSet<String>,
        held: &ProjectSnapshot,
    ) -> Result<std::result::Result<Self, &'static str>> {
        let mut others = self.clone();
        for (part, of_pull) in [(&mut self, true), (&mut others, false)] {
            let stays = |service: &String| chosen.contains(service) == of_pull;
            part.services.retain(stays);
            part.paths_moved.retain(stays);
            part.touched.retain(|service, _| stays(service));
        }
        self = self.referred_in(held)?;
        if others.services.is_empty() {
            return Ok(Ok(self));
        }
        let others = others.referred_in(held)?;
        Ok(if self.exchanges_with(&others) {
            Err("instances may have moved between its services and others")
        } else if !(others.referring.is_disjoint(chosen)
            && self.referring.is_disjoint(&others.services))
        {
            Err("a store refers to what moved in another service")
        } else {
            self.beside = others.services;
            Ok(self)
        })
    }

    /// Whether an instance may have moved between the services of this and those
    /// of `others`.
    fn exchanges_with(&self, others: &Self) -> bool {
        if self.paths_moved.is_empty() || others.paths_moved.is_empty() {
            return false;
        }
        let (Some([came, left]), Some([came_there, left_there])) =
            (self.came_and_left(), others.came_and_left())
        else {
            return true;
        };
        !(came.is_disjoint(&left_there) && left.is_disjoint(&came_there))
    }

    /// The debug ids of what came to its services and of what left them; `None`
    /// where Studio does not name them all.
    fn came_and_left(&self) -> Option<[HashSet<&str>; 2]> {
        let mut found = [HashSet::new(), HashSet::new()];
        for service in &self.paths_moved {
            for entry in self.touched.get(service)?.as_ref()? {
                let ids = entry.debug_ids.iter().map(String::as_str);
                match entry.kind.as_str() {
                    "came" => found[0].extend(ids),
                    "gone" => found[1].extend(ids),
                    "left" => return None,
                    _ => {}
                }
            }
        }
        Some(found)
    }

    /// Where it moved as `scope` says, or why it cannot say.
    pub(crate) fn of(scope: ProofScope) -> std::result::Result<Self, String> {
        match scope {
            ProofScope::Unknown(reason) => Err(reason),
            ProofScope::Services {
                services,
                touched,
                values_only,
            } => Ok(Self {
                paths_moved: paths_moved_in_with(&services, &touched, &values_only),
                services,
                touched,
                ..Default::default()
            }),
        }
    }

    /// With the services that the project at `root` maps something into
    /// captured whole, unless the stores of those tell in which of its files
    /// each change belongs.
    pub(crate) fn mapped_whole(mut self, root: &Path) -> Result<Self> {
        if let Some(loaded) = config::try_load_project(None, Some(root))? {
            let own = config::OwnFiles::of(&loaded)?;
            self.filters = config::filters_from_files(&loaded).cloned().collect();
            let touched = self.touched.iter_mut();
            let mapped = touched.filter(|(service, _)| !own.hold(service));
            for (service, touched) in mapped {
                if touched.is_some()
                    && let Some(places) = own.places_in(&loaded, service)?
                {
                    let told = |entry: &TouchedInstance| in_a_store(entry, &places);
                    *touched = touched.take().filter(|entries| entries.iter().all(told));
                    self.told.insert(service.clone(), places);
                } else {
                    *touched = None;
                }
            }
        }
        Ok(self)
    }

    /// Those of the stores `apart` between which something may go: something
    /// took another place in the service of one.
    pub(super) fn went_between(&self, apart: BTreeSet<[PathBuf; 2]>) -> Vec<[PathBuf; 2]> {
        let moved = |path: &PathBuf| {
            service_of_store(path).is_some_and(|service| self.paths_moved.contains(&service))
        };
        let apart = apart.into_iter();
        apart.filter(|stores| stores.iter().any(moved)).collect()
    }

    /// Has `service` be captured whole.
    pub(super) fn as_a_whole(&mut self, service: &str, paths_moved: bool) {
        self.services.insert(service.to_string());
        self.touched.insert(service.to_string(), None);
        if paths_moved {
            self.paths_moved.insert(service.to_string());
        }
    }

    /// With what the stores of `held` refer to.
    pub(crate) fn referred_in(mut self, held: &ProjectSnapshot) -> Result<Self> {
        let changes = structural_changes_from_touched(&self.paths_moved, &self.touched);
        self.referring = referring_services_for_changes(held, &changes)?;
        Ok(self)
    }

    /// Has the services be captured whole whose stores among the files `unsent`
    /// refer to what moved: Studio does not know these references yet.
    pub(crate) fn referred_in_unsent(
        &mut self,
        root: &Path,
        unsent: &BTreeSet<PathBuf>,
    ) -> Result<()> {
        let stores = unsent.iter().filter(|path| {
            is_store_path(path)
                && service_of_store(path).is_some_and(|service| !self.services.contains(&service))
        });
        let stores = stores.cloned().collect::<Vec<_>>();
        if stores.is_empty() || self.paths_moved.is_empty() {
            return Ok(());
        }
        let changes = structural_changes_from_touched(&self.paths_moved, &self.touched);
        let files = capture_snapshot(root, &stores)?;
        for service in referring_services_for_changes(&files, &changes)? {
            self.as_a_whole(&service, false);
        }
        Ok(())
    }

    /// The services a capture of whole services takes.
    pub(crate) fn captured(&self) -> BTreeSet<String> {
        self.services.union(&self.referring).cloned().collect()
    }

    /// `whole` with the services whose stores refer to what moved in them.
    fn with_referring(
        &self,
        mut whole: BTreeSet<String>,
        held: &ProjectSnapshot,
    ) -> Result<BTreeSet<String>> {
        let mut followed = BTreeSet::new();
        loop {
            let moved = (whole.intersection(&self.paths_moved))
                .filter(|service| !followed.contains(*service))
                .cloned()
                .collect::<BTreeSet<_>>();
            if moved.is_empty() {
                return Ok(whole);
            }
            followed.extend(moved.iter().cloned());
            whole.extend(if followed == self.paths_moved {
                self.referring.clone()
            } else {
                let changes = structural_changes_from_touched(&moved, &self.touched);
                referring_services_for_changes(held, &changes)?
            });
        }
    }
}

/// Whether what Studio says of `entry` belongs in one of the stores of its
/// service, where something else tells of `places`.
pub(crate) fn in_a_store(entry: &TouchedInstance, places: &[config::ToldPlace]) -> bool {
    let path = &entry.path_segments;
    !places.iter().any(|place| {
        place.with_below && path.starts_with(&place.target)
            || match entry.kind.as_str() {
                "values" => place.with_values && *path == place.target,
                kind => {
                    place.ignores_unknown || kind == "subtree" && place.target.starts_with(path)
                }
            }
    })
}

/// A store or the file of a script Studio moved.
pub(crate) struct TouchedStore {
    pub(crate) service: String,
    pub(crate) path: PathBuf,
    /// `None` for the file of a script that left it.
    pub(crate) now: Option<FileBytes>,
    /// What `now` holds, where the files are to take it and instances came,
    /// left or took another place or name.
    pub(crate) restructured: Option<SettingsBytecode>,
    /// Whether an instance it took from Studio may refer to one of another
    /// store. All others refer as the files have them.
    pub(crate) refers_out: bool,
}

/// The stores Studio moved, by what it touched of them.
pub(crate) struct TouchedStores {
    pub(crate) stores: Vec<TouchedStore>,
    pub(crate) premise: ScopedPremise,
    /// The proof they were captured under, where Studio keeps it since.
    pub(crate) kept: Option<KeptProof>,
    /// The services that takes a capture of the whole service to tell.
    pub(crate) whole: BTreeSet<String>,
}

impl TouchedStores {
    pub(crate) fn none(whole: BTreeSet<String>) -> Self {
        Self {
            stores: Vec::new(),
            premise: ScopedPremise::Held,
            kept: None,
            whole,
        }
    }

    /// With the service captured whole of a store that is not among these, where
    /// only it and one of those `read`, as `apart` tells, say together what
    /// stays.
    pub(crate) fn together(
        mut self,
        (apart, read): (&[[PathBuf; 2]], &[PathBuf]),
        (moved, held): (&StudioMoved, &ProjectSnapshot),
    ) -> Result<Self> {
        if self.stores.is_empty() && self.whole.is_empty() {
            return Ok(self);
        }
        let is_here = |path: &PathBuf| {
            self.is_whole(path) || self.stores.iter().any(|store| store.path == *path)
        };
        let beside = (apart.iter())
            .filter(|stores| (stores.iter()).any(|path| read.contains(path) || is_here(path)))
            .flatten()
            .filter(|path| !is_here(path))
            .filter_map(|path| service_of_store(path))
            .filter(|service| moved.services.contains(service))
            .collect::<Vec<_>>();
        if beside.is_empty() {
            return Ok(self);
        }
        if self.premise != ScopedPremise::Held {
            return Ok(Self::none(moved.captured()));
        }
        self.whole.extend(beside);
        self.whole = moved.with_referring(self.whole, held)?;
        (self.stores).retain(|store| !self.whole.contains(&store.service));
        Ok(self)
    }

    /// Whether the store at `path` is of a service captured whole.
    pub(crate) fn is_whole(&self, path: &Path) -> bool {
        service_of_store(path).is_some_and(|service| self.whole.contains(&service))
    }
}

/// Why the instances Studio touched do not tell what it holds: in one service,
/// or in none.
pub(crate) struct Refused {
    service: Option<String>,
    pub(crate) reason: String,
}

impl Refused {
    pub(crate) fn of(service: &str, reason: impl Into<String>) -> Self {
        Self {
            service: Some(service.to_string()),
            reason: reason.into(),
        }
    }
}

impl From<&str> for Refused {
    fn from(reason: &str) -> Self {
        Self::from(reason.to_string())
    }
}

impl From<String> for Refused {
    fn from(reason: String) -> Self {
        Self {
            service: None,
            reason,
        }
    }
}

type Taken = std::result::Result<TouchedStores, Refused>;

pub(super) fn refused<T>(reason: impl Into<Refused>) -> Result<std::result::Result<T, Refused>> {
    Ok(Err(reason.into()))
}

/// Whether one of the instances `told` of elsewhere, or one above it, stood in
/// `store` as it was `before` and stands there no more: what tells of it has to
/// follow.
fn loses_told(
    told: Option<&Vec<config::ToldPlace>>,
    before: &[u8],
    store: &TouchedStore,
) -> Result<bool> {
    let (Some(told), Some(now)) = (told, &store.restructured) else {
        return Ok(false);
    };
    let target = crate::project::storage::store_target(&store.path).unwrap_or_default();
    let above = target.len().saturating_sub(1);
    let depths = |document: &SettingsBytecode| -> Result<Vec<usize>> {
        let children = children_of(document).map_err(anyhow::Error::msg)?;
        let tops = leading_to(document, &children, &target[above..]);
        let depth = |place: &config::ToldPlace| {
            let mut rows = tops.clone();
            let names = place.target[target.len()..].iter();
            names
                .take_while(|name| {
                    rows = (rows.iter().flat_map(|row| &children[*row]).copied())
                        .filter(|row| document.instances[*row].name == **name)
                        .collect();
                    !rows.is_empty()
                })
                .count()
        };
        let inside = told.iter().filter(|told| told.target.starts_with(&target));
        Ok(inside.map(depth).collect())
    };
    let was = depths(&SettingsBytecode::held_rows(before)?.0)?;
    Ok(was.iter().zip(depths(now)?).any(|(was, now)| *was > now))
}

/// Names the State of the welds in `store` whose parts moved since `before`, as
/// a capture of the whole service does: see `name_state_of_apart_welds`. False
/// where only that capture tells the offset Studio has of one.
fn settles_weld_states(before: &[u8], store: &mut TouchedStore) -> Result<bool> {
    use crate::settings::bytecode::property_edit::decode_for_property_edit;
    if store.service == "Workspace" {
        return Ok(true);
    }
    let now = store.now.as_ref().context("A store has no file")?;
    let (mut document, mut retained) = decode_for_property_edit(now)?;
    let welds = (document.instances.iter().enumerate())
        .filter(|(_, instance)| instance.class_name == "WeldConstraint")
        .map(|(row, _)| row)
        .collect::<Vec<_>>();
    if welds.is_empty() {
        return Ok(true);
    }
    for name in ["Part0", "Part1", "CFrame0", "State"] {
        retained.give(&mut document, &welds, name)?;
    }
    let held = (welds.into_iter())
        .filter_map(|weld| {
            let values = &document.instances[weld].properties;
            let state = values.get("State").and_then(crate::rbx::encode::json_i64);
            let part = |name| {
                let part = values.get(name)?.get("instanceIndex")?;
                crate::settings::bytecode::settings_reference_index(part)
            };
            (state.unwrap_or(3) == 3).then_some((weld, [part("Part0")?, part("Part1")?]))
        })
        .collect::<Vec<_>>();
    let parts = held.iter().flat_map(|(_, parts)| *parts);
    retained.give(&mut document, &parts.collect::<Vec<_>>(), "CFrame")?;

    let (mut earlier, mut columns) = decode_for_property_edit(before)?;
    let id = |row: usize| document.instances[row].settings_id.as_str();
    let mut rows = (held.iter())
        .flat_map(|(weld, [part0, part1])| [*weld, *part0, *part1])
        .map(|row| (id(row), None))
        .collect::<HashMap<_, _>>();
    for (row, instance) in earlier.instances.iter().enumerate() {
        if let Some(found) = rows.get_mut(instance.settings_id.as_str()) {
            *found = Some(row);
        }
    }
    let found = rows.values().flatten().copied().collect::<Vec<_>>();
    columns.give(&mut earlier, &found, "CFrame")?;

    let mut changed = Vec::new();
    for (weld, parts) in held {
        let was = |row: usize| Some(&earlier.instances[rows[id(row)]?]);
        let place = |part: &SettingsBytecodeInstance| part.properties.get("CFrame").cloned();
        let now = parts.map(|part| Some(&document.instances[part]));
        if was(weld).is_none()
            || parts.map(was).map(|part| part.map(place)) == now.map(|part| part.map(place))
        {
            continue;
        }
        let values = &document.instances[weld].properties;
        let offset = values.get("CFrame0").and_then(LinkCFrame::from_json);
        let apart = |[part0, part1]: [Option<&SettingsBytecodeInstance>; 2]| {
            let place = |part| {
                place(part).map_or(Some(LinkCFrame::IDENTITY), |place| {
                    LinkCFrame::from_json(&place)
                })
            };
            Some(weld_stand(offset?, [place(part0?)?, place(part1?)?]).1)
        };
        let named = values.contains_key("State");
        match (apart(parts.map(was)), apart(now)) {
            (None, _) | (_, None) => return Ok(false),
            (Some(true), _) if !named => return Ok(false),
            (_, Some(apart)) if apart != named => changed.push((weld, apart)),
            _ => {}
        }
    }
    if changed.is_empty() {
        return Ok(true);
    }
    if store.restructured.is_some() {
        return Ok(false);
    }
    let rows = changed.iter().map(|(weld, _)| *weld).collect::<Vec<_>>();
    retained.materialize(&mut document, &rows)?;
    for (weld, apart) in changed {
        let values = &mut document.instances[weld].properties;
        if apart {
            values.insert("State".into(), json!(3));
        } else {
            values.remove("State");
        }
    }
    store.now = Some(retained.encode(&document)?.into());
    Ok(true)
}

/// The stores of `held` as Studio holds them now, where the instances it
/// touched, which are all that pushes `sent`, tell it to `take`; the rest of
/// what `moved` names is for a capture of whole services.
pub(crate) fn taken_in_parts(
    (held, sent): (&ProjectSnapshot, &Sent),
    moved: &StudioMoved,
    mut take: impl FnMut(&TouchedServices) -> Result<Taken>,
) -> Result<TouchedStores> {
    let is_named = |service: &str| {
        (moved.touched.get(service).and_then(Option::as_ref))
            .is_some_and(|entries| !entries.is_empty())
    };
    let mut whole = (moved.services.iter().cloned())
        .chain(sent.services())
        .filter(|service| !is_named(service))
        .collect::<BTreeSet<_>>();
    loop {
        whole = moved.with_referring(whole, held)?;
        let named = (moved.services.difference(&whole))
            .map(|service| (service.clone(), moved.touched[service].clone()))
            .collect::<TouchedServices>();
        if named.is_empty() {
            return Ok(TouchedStores::none(whole));
        }
        match take(&named)? {
            Ok(mut taken) => {
                whole.append(&mut taken.whole);
                let stores = (taken.stores.iter_mut()).filter(|store| is_store_path(&store.path));
                for store in stores {
                    let Some(SnapshotEntry::File(before)) = held.entries.get(&store.path) else {
                        continue;
                    };
                    let reason = if loses_told(moved.told.get(&store.service), before, store)? {
                        "an instance that a file tells of left"
                    } else if !settles_weld_states(before, store)? {
                        "the offset of a weld"
                    } else {
                        continue;
                    };
                    log_not_taken(&format!("{}: {reason}", store.service));
                    whole.insert(store.service.clone());
                }
                let kept = services_kept_back(&moved.filters, held, &taken.stores)?;
                for service in kept {
                    log_not_taken(&format!("{service}: a filter names what changed"));
                    whole.insert(service);
                }
                whole = moved.with_referring(whole, held)?;
                if !whole.is_empty() && taken.premise != ScopedPremise::Held {
                    return Ok(TouchedStores::none(moved.captured()));
                }
                (taken.stores).retain(|store| !whole.contains(&store.service));
                return Ok(TouchedStores { whole, ..taken });
            }
            Err(Refused { service, reason }) => {
                log_not_taken(&match &service {
                    Some(service) => format!("{service}: {reason}"),
                    None => reason,
                });
                let Some(service) = service else {
                    return Ok(TouchedStores::none(moved.captured()));
                };
                whole.insert(service);
            }
        }
    }
}

/// `taken_in_parts` of what Studio holds. Captures the instances it touched
/// and those under them alone, and checks after it that Studio moved nowhere
/// else since `proof`, the one `moved` leads up to; where it did that is
/// captured with the rest, if `once_more`; without a proof the caller's lease
/// tells what moves. Only `for_files` do instances that came or moved take the
/// rows a capture gives them.
pub(crate) fn touched_stores(
    studio: (&BridgeServer, &str),
    (held, sent): (&ProjectSnapshot, &Sent),
    proof: (Option<&Value>, bool),
    (moved, once_more): (&StudioMoved, bool),
) -> Result<TouchedStores> {
    #[cfg(test)]
    if let Some(taken) = super::push_flow_tests::touched(held, (held, sent), moved) {
        return taken;
    }
    taken_in_parts((held, sent), moved, |touched| {
        stores_of_touched(studio, (held, sent), proof, (touched, once_more))
    })
}

/// The service with the most of `roots`, which are too many for one capture.
pub(super) fn too_many<'s>(roots: impl Iterator<Item = (&'s str, usize)>) -> Option<Refused> {
    let roots = roots.collect::<Vec<_>>();
    let count = roots.iter().map(|(_, count)| count).sum::<usize>();
    let (service, _) = roots.iter().max_by_key(|(_, count)| count)?;
    (count > MOST_ROOTS).then(|| Refused::of(service, format!("{count} instances to capture")))
}

/// One of the stores of a service: the names from there down to the instance
/// it holds, its path and bytes, and the touched instances in it.
pub(super) type OfStore<'h> = (
    Vec<String>,
    &'h Path,
    &'h FileBytes,
    Cow<'h, [TouchedInstance]>,
);

/// The stores of `service` that hold one of `entries` or that pushes `sent`
/// something of, or why it is not told which ones these are. What came may
/// stand in any of them.
pub(super) fn by_stores<'h>(
    service: &str,
    stores: &[(String, &'h PathBuf, &'h SnapshotEntry)],
    (entries, sent): (&'h [TouchedInstance], &Sent),
    known: KnownIds<'_>,
) -> std::result::Result<Vec<OfStore<'h>>, String> {
    let none = "the baseline holds no store of it";
    let mut held = (stores.iter())
        .filter(|(name, ..)| name == service)
        .map(|(_, path, entry)| match entry {
            SnapshotEntry::File(bytes) => {
                let target = crate::project::storage::store_target(path)?;
                Some((target, path.as_path(), bytes))
            }
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .filter(|held| !held.is_empty())
        .ok_or(none)?;
    if held.len() == 1 {
        let (target, path, bytes) = held.remove(0);
        return Ok(vec![(target, path, bytes, Cow::Borrowed(entries))]);
    }
    let changed = |(_, path, _): &(_, &Path, _)| {
        sent.values.contains_key(*path) || sent.stores.contains_key(*path)
    };
    let mut of_stores = (0..held.len())
        .filter(|at| changed(&held[*at]))
        .map(|at| (at, Vec::new()))
        .collect::<BTreeMap<_, Vec<TouchedInstance>>>();
    let (of_service, named) =
        (entries.iter()).partition::<Vec<_>, _>(|entry| !entry.debug_ids.is_empty());
    for entry in named {
        // Neither names an instance.
        if matches!(entry.kind.as_str(), "children" | "left") {
            continue;
        }
        let at = (held.iter().enumerate())
            .filter(|(_, (target, ..))| entry.path_segments.starts_with(target))
            .max_by_key(|(_, (target, ..))| target.len());
        let (at, _) = at.ok_or(none)?;
        of_stores.entry(at).or_default().push(entry.clone());
    }
    let (came, left) =
        (of_service.into_iter()).partition::<Vec<_>, _>(|entry| entry.kind == "came");
    for entry in left {
        let bytes = held.iter().map(|(.., bytes)| &bytes[..]);
        let bytes = bytes.collect::<Vec<_>>();
        for (at, debug_ids) in super::structure_pull::holders(&bytes, &entry.debug_ids, known)? {
            let left = TouchedInstance {
                debug_ids,
                ..entry.clone()
            };
            of_stores.entry(at).or_default().push(left);
        }
    }
    for entries in of_stores.values_mut() {
        entries.extend(came.iter().copied().cloned());
    }
    for (inner, ..) in of_stores.keys().map(|at| &held[*at]) {
        for (outer, _, bytes) in &held {
            if inner.len() > outer.len()
                && inner.starts_with(outer)
                && holds_at(bytes, &inner[outer.len() - 1..])
                    .map_err(|_| "a store does not read")?
            {
                return Err("two stores hold an instance of one name".into());
            }
        }
    }
    let of_store = |(at, entries): (usize, Vec<TouchedInstance>)| {
        let (target, path, bytes) = held[at].clone();
        (target, path, bytes, Cow::Owned(entries))
    };
    Ok(of_stores.into_iter().map(of_store).collect())
}

/// Whether the names `path` lead to an instance of the store `bytes`.
fn holds_at(bytes: &FileBytes, path: &[String]) -> Result<bool> {
    let (document, _) = SettingsBytecode::held_rows(bytes)?;
    let children = children_of(&document).map_err(anyhow::Error::msg)?;
    Ok(!leading_to(&document, &children, path).is_empty())
}

fn stores_of_touched(
    (bridge, runtime): (&BridgeServer, &str),
    (held, sent): (&ProjectSnapshot, &Sent),
    (proof, for_files): (Option<&Value>, bool),
    (touched, once_more): (&TouchedServices, bool),
) -> Result<Taken> {
    let restructured = (sent.stores.keys())
        .filter_map(|store| service_of_store(store))
        .any(|service| touched.contains_key(&service));
    if restructured || (touched.values().flatten().flatten()).any(|entry| entry.kind != "values") {
        return restructured_stores((bridge, runtime), (held, sent), (proof, for_files), touched);
    }
    let started = Instant::now();
    let stores = held_stores(held);
    let none = UnlikeValues::new();
    let mut plans = Vec::new();
    for (service, entries) in touched {
        let entries = entries.as_deref().unwrap_or_default();
        let unnamed = (entries.iter())
            .filter(|entry| entry.fields.is_none())
            .count();
        if unnamed > 0 {
            let of = entries.len();
            return refused(Refused::of(
                service,
                format!("{unnamed} of {of} touched instances are not values Studio named"),
            ));
        }
        let none_left = |_: &[u64]| Vec::new();
        let of_stores = by_stores(service, &stores, (entries, sent), &none_left);
        let of_stores = of_stores.and_then(|of_stores| {
            (of_stores.into_iter())
                .map(|(target, store, bytes, entries)| {
                    Ok((store, StoreInstancePull::plan(&target, bytes, &entries)?))
                })
                .collect::<std::result::Result<Vec<_>, String>>()
        });
        match of_stores {
            Ok(of_stores) => plans.extend(of_stores),
            Err(reason) => return refused(Refused::of(service, reason)),
        }
    }
    let roots = (plans.iter()).map(|(.., plan)| (plan.service.as_str(), plan.roots.len()));
    if let Some(too_many) = too_many(roots.clone()) {
        return refused(too_many);
    }
    let roots = roots.map(|(_, roots)| roots).sum::<usize>();
    let of_plans = plans.iter().map(|(.., plan)| plan).collect::<Vec<_>>();
    let Ok(subtrees) = capture_touched_instances(bridge, runtime, &of_plans) else {
        return refused("the capture failed");
    };
    let scripts = (of_plans.iter())
        .flat_map(|plan| plan.scripts())
        .collect::<Vec<_>>();
    let texts = match scripts.is_empty() {
        true => Ok(Vec::new()),
        false => crate::editor::sync::live_source_texts(bridge, scripts),
    };
    let Ok(texts) = texts else {
        return refused("the texts of the scripts did not read");
    };
    let captured_ms = elapsed_ms(started);
    let classes = (subtrees.iter().flatten().flatten())
        .map(|(instance, _)| instance.class.as_str())
        .chain(of_plans.iter().flat_map(|plan| plan.classes_alone()))
        .collect::<BTreeSet<_>>();
    let copies = (of_plans.iter())
        .flat_map(|plan| plan.alone())
        .map(|root| ChosenInstance {
            path_segments: root.segments.clone(),
            path_ordinals: root.ordinals.clone(),
            debug_id: root.debug_id.clone(),
        })
        .collect::<Vec<_>>();
    let mut look = KeptProof::request(proof);
    look["propertySchemaClasses"] = json!(classes);
    look["copies"] = json!((!copies.is_empty()).then_some(&copies));
    let Ok(state) = studio_change_state(bridge, runtime, look) else {
        return refused("Studio's state did not read");
    };
    let since = (proof.is_some() && state["pushProofMatches"] != true)
        .then(|| ProofScope::parse(&state["pushProofScope"]));
    let premise = match &since {
        None => ScopedPremise::Held,
        Some(now) => instance_premise(now, &of_plans),
    };
    if premise == ScopedPremise::False {
        let mut with_the_rest = touched.clone();
        let mut more = false;
        if let Some(ProofScope::Services { touched: since, .. }) = &since {
            for (service, all) in &mut with_the_rest {
                if let (Some(Some(since)), Some(all)) = (since.get(service), all) {
                    let known = all.len();
                    let held = |entry: &&TouchedInstance| {
                        !of_plans.iter().any(|plan| plan.takes(service, entry))
                    };
                    all.extend(since.iter().filter(held).cloned());
                    more |= all.len() > known;
                }
            }
        }
        if !more || !once_more {
            return refused("Studio moved outside the captured instances during the capture");
        }
        return stores_of_touched(
            (bridge, runtime),
            (held, sent),
            (proof, for_files),
            (&with_the_rest, false),
        );
    }
    let copied = conversions_in(&state, classes)
        .and_then(|conversions| Ok((copies_in(&state, &copies, &conversions)?, conversions)));
    let Ok((copied, conversions)) = copied else {
        return refused("the copies of the instances did not read");
    };
    let mut copied = copied.into_iter();
    let (mut written, mut told) = (Vec::new(), BTreeSet::new());
    let mut texts = texts.into_iter();
    for ((store, plan), subtrees) in plans.iter_mut().zip(&subtrees) {
        let service = plan.service.clone();
        if let Some(ProofScope::Services { touched, .. }) = &since
            && let Some(Some(entries)) = touched.get(&service)
        {
            let entries = (entries.iter()).filter(|entry| plan.holds(entry)).cloned();
            if let Err(reason) = plan.name_since(&entries.collect::<Vec<_>>()) {
                return refused(Refused::of(&service, reason));
            }
        }
        let captured = (plan.roots.iter().zip(subtrees))
            .map(|(root, subtree)| {
                if root.alone {
                    return Ok(vec![copied.next().context("An instance has no copy")?]);
                }
                captured_instances(&service, subtree, &conversions)
            })
            .collect::<Result<Vec<_>>>();
        let Ok(captured) = captured else {
            return refused(Refused::of(
                &service,
                "a captured instance does not convert",
            ));
        };
        let texts = (&mut texts).take(plan.scripts.len()).collect();
        let sent = sent.values.get(*store).unwrap_or(&none);
        match plan.files((held, store), (&captured, texts), (sent, &mut told)) {
            Ok(files) => written.extend(files),
            Err(reason) => return refused(Refused::of(&service, reason)),
        }
    }
    for service in touched.keys() {
        if let Err(reason) = sent.scripts_told(service, &told, held) {
            return refused(Refused::of(service, reason));
        }
    }
    log_global(
        5,
        format_args!(
            "[renium] baseline: {roots} instances captured in {captured_ms:.1}ms, {} files of {} services moved, {:.1}ms in all",
            written.len(),
            plans.len(),
            elapsed_ms(started)
        ),
    );
    Ok(Ok(TouchedStores {
        stores: written,
        premise,
        kept: KeptProof::told(&state, proof),
        whole: BTreeSet::new(),
    }))
}

/// Has `stage` publish the stores `written` with the rest of it in place of
/// those of `files`, and what the sourcemap says of their services. Of those
/// `edited`, whose files hold something else too, it takes all as Studio has it.
pub(super) fn stage_instance_stores(
    args: &crate::cli::PullArgs,
    files: &ProjectSnapshot,
    (written, edited): (&[TouchedStore], &BTreeSet<String>),
    stage: &mut ExportProjectStage,
) -> Result<()> {
    use crate::snapshot::export::collect_publish_hashes;
    let root = &args.project_root;
    let restructured = (written.iter())
        .filter_map(|store| Some((store.path.as_path(), store.restructured.as_ref()?)))
        .collect::<Vec<_>>();
    let mapping = crate::app::profile::span("sourcemap staged");
    let mapped = !restructured.is_empty()
        && crate::project::sourcemap::stage_restructured_stores(
            &restructured,
            root,
            &stage.project_root,
        )?;
    drop(mapping);
    let mut paths = (written.iter().map(|store| store.path.clone()))
        .chain(mapped.then(|| PathBuf::from("sourcemap.json")))
        .collect::<Vec<_>>();
    if !edited.is_empty() {
        let edited = edited.iter().cloned().collect::<Vec<_>>();
        let folders = crate::snapshot::export::service_publish_paths(root, &args.src_dir, &edited)?;
        let scope = ScopeSet::new(&folders);
        let held = files.entries.keys().filter(|path| scope.contains(path));
        apply_snapshot_paths(&stage.project_root, &held.cloned().collect(), files)?;
        paths.extend(folders);
    }
    let current = collect_publish_hashes(root, &paths)?;
    let _span = crate::app::profile::span("stores staged");
    for TouchedStore {
        service, path, now, ..
    } in written
    {
        let read = files.entries.get(path).map(entry_publish_state);
        anyhow::ensure!(
            edited.contains(service) || current.get(path) == read.as_ref(),
            "A file changed since the pull read it"
        );
        let staged = stage.project_root.join(path);
        let Some(now) = now else {
            crate::system::files::reach(&staged, |at| {
                unless_gone(crate::system::files::remove_file(at))
            })?;
            continue;
        };
        if let Some(parent) = staged.parent() {
            make_folder(parent)?;
        }
        reach(&staged, |at| fs::write(at, now))?;
    }
    stage.publish_beside(paths, current);
    stage.note_placed(written.iter().map(|store| &store.path));
    let within = |store: &&TouchedStore| !store.refers_out && !edited.contains(&store.service);
    let within = written.iter().filter(within);
    (stage.refer_within).extend(within.map(|store| store.path.clone()));
    Ok(())
}

/// Publishes the stores `written` as a pull publishes: staged, with `check`
/// before the files are written, its undo entry and its completion.
fn publish_instance_stores(
    args: &crate::cli::PullArgs,
    files: &ProjectSnapshot,
    written: (&[TouchedStore], &BTreeSet<String>),
    check: impl FnOnce() -> Result<()>,
    bridge: &BridgeServer,
) -> Result<crate::snapshot::export::PublishedProjectChanges> {
    let _span = crate::app::profile::span("stores of a pull written");
    let root = &args.project_root;
    let mut stage = ExportProjectStage::create_for_comparison(root, &args.src_dir, &[])?;
    stage.restrict_publish_paths(&HashSet::new());
    stage.pull_guard.clone_from(&args.guard);
    stage_instance_stores(args, files, written, &mut stage)?;
    let published = crate::snapshot::export::finish_export_publication(
        Some(stage),
        root,
        false,
        Some(&args.src_dir),
        check,
    )?;
    crate::snapshot::export::note_sync_completion(bridge);
    Ok(published)
}

impl CapturedInstance {
    /// Has it stand for the instance `name` it was copied from, whose ids it
    /// does not tell.
    pub(crate) fn is_copy_of(&mut self, name: &str) {
        self.name = name.to_string();
        let mut overlaid = (*self.values.overlaid).clone();
        for id in ["UniqueId", "HistoryId"] {
            self.values.properties.remove(id);
            overlaid.insert(id.to_string());
        }
        self.values.overlaid = Arc::new(overlaid);
    }
}

/// How a capture converts the instances of each of `classes`, by the schemas
/// in `state`.
pub(super) fn conversions_in(
    state: &Value,
    classes: BTreeSet<&str>,
) -> Result<HashMap<String, ClassConversion>> {
    let schemas = match classes.is_empty() {
        true => Default::default(),
        false => {
            let schemas = state.get("propertySchemaByClass");
            let schemas = schemas.context("Studio gave no property schemas")?;
            crate::roblox::schema::parse_property_schema_map(Some(schemas))?
        }
    };
    let database = rbx_reflection_database::get()?;
    Ok(class_conversions(database, &schemas, classes))
}

/// The copies `state` holds of the instances `asked`, as a capture of their
/// services converts these.
pub(super) fn copies_in(
    state: &Value,
    asked: &[ChosenInstance],
    conversions: &HashMap<String, ClassConversion>,
) -> Result<Vec<CapturedInstance>> {
    if asked.is_empty() {
        return Ok(Vec::new());
    }
    let bytes = base64::decode(state["copies"].as_str().context("Studio gave no copies")?)?;
    let mut copies = decoded_capture(&bytes)?.instances;
    copies.sort_by_key(|copy| copy.name.parse().unwrap_or(0));
    let numbered = (copies.iter().enumerate()).all(|(at, copy)| copy.name == (at + 1).to_string());
    anyhow::ensure!(
        numbered && copies.len() == asked.len(),
        "Studio gave other copies than asked"
    );
    (copies.into_iter().zip(asked))
        .map(|(copy, asked)| {
            let [service, .., name] = asked.path_segments.as_slice() else {
                bail!("A service has no copy");
            };
            let mut captured = captured_instances(service, &[(copy, None)], conversions)?;
            let mut copy = captured.pop().context("An instance has no copy")?;
            copy.is_copy_of(name);
            Ok(copy)
        })
        .collect()
}

/// The instances under each root of `plans` that is not `alone`, from native
/// captures of them, each root's breadth first.
fn capture_touched_instances(
    bridge: &BridgeServer,
    runtime: &str,
    plans: &[&StoreInstancePull],
) -> Result<Vec<Vec<CapturedSubtree>>> {
    use crate::studio::native::serializer;
    let nothing = |plan: &StoreInstancePull| plan.roots.iter().map(|_| Vec::new()).collect();
    let roots = (plans.iter())
        .flat_map(|plan| &plan.roots)
        .filter(|root| !root.alone)
        .collect::<Vec<_>>();
    if roots.is_empty() {
        return Ok(plans.iter().map(|plan| nothing(plan)).collect());
    }
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit)?;
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime)?;
    let title = serializer::target_name(pid, &info.place_name)?;
    let asked = (roots.iter())
        .map(|root| serializer::NativeCaptureRoot {
            segments: &root.segments,
            ordinals: &root.ordinals,
            expected_debug_id: &root.debug_id,
        })
        .collect::<Vec<_>>();
    let mut subtrees = Vec::with_capacity(asked.len());
    for asked in asked.chunks(serializer::ROOTS_PER_CAPTURE) {
        let timeout = Duration::from_secs(5);
        let capture = serializer::capture_live_instances(pid, &title, asked, timeout)?;
        subtrees.extend(captured_subtrees(capture)?);
    }
    let mut subtrees = subtrees.into_iter();
    Ok((plans.iter())
        .map(|plan| {
            let mut captured: Vec<CapturedSubtree> = nothing(plan);
            for (root, captured) in plan.roots.iter().zip(&mut captured) {
                if !root.alone {
                    *captured = subtrees.next().unwrap_or_default();
                }
            }
            captured
        })
        .collect())
}

/// The instances of one root's capture, breadth first, each with its parent
/// among them.
pub(crate) type CapturedSubtree = Vec<(rbx_binary::FlatInstance, Option<usize>)>;

/// `bytes` decoded as a capture of a service decodes them.
fn decoded_capture(bytes: &[u8]) -> Result<rbx_binary::FlatDom> {
    Ok(rbx_binary::Deserializer::new()
        .elide_defaults(true)
        .retain_defaults_for_properties(
            (crate::rbx::encode::RETAINED_DEFAULT_PROPERTIES.iter())
                .map(|name| name.to_string())
                .collect(),
        )
        .flat_property_filter(Arc::new(HashMap::new()))
        .deserialize_flat(std::io::Cursor::new(bytes))?)
}

/// The subtree each root of a native capture stands at the top of, each told
/// by its UniqueId.
pub(crate) fn captured_subtrees(
    capture: crate::studio::native::serializer::NativeInstances,
) -> Result<Vec<CapturedSubtree>> {
    use rbx_dom_weak::types::Variant;
    let mut flat = decoded_capture(&capture.bytes)?;
    crate::rbx::encode::name_state_of_apart_welds(&mut flat);
    let unique_id = |instance: &rbx_binary::FlatInstance| {
        instance
            .properties
            .iter()
            .find_map(|(name, value)| match value {
                Variant::UniqueId(id) if name.as_str() == "UniqueId" => Some(*id),
                _ => None,
            })
    };
    let mut children = vec![Vec::new(); flat.instances.len()];
    for (index, instance) in flat.instances.iter().enumerate() {
        if let Some(parent) = instance.parent_index {
            (children.get_mut(parent))
                .context("A captured instance names a parent the capture lacks")?
                .push(index);
        }
    }
    let orders = (capture.identities.into_iter().take(flat.root_indices.len()))
        .map(|(id, _)| {
            let mut found = (flat.root_indices.iter().copied())
                .filter(|index| unique_id(&flat.instances[*index]) == Some(id));
            let (Some(top), None) = (found.next(), found.next()) else {
                bail!("A captured root is not told by its UniqueId");
            };
            let mut order = vec![(top, None)];
            let mut at = 0;
            while let Some(&(index, _)) = order.get(at) {
                order.extend(children[index].iter().map(|child| (*child, Some(at))));
                at += 1;
            }
            Ok(order)
        })
        .collect::<Result<Vec<_>>>()?;
    let mut instances = (flat.instances.into_iter())
        .map(|mut instance| {
            // A service is captured by the plugin there, whose serializer
            // leaves these out.
            if cfg!(target_os = "macos") {
                instance
                    .properties
                    .retain(|(name, _)| name.as_str() != "HistoryId");
            }
            Some(instance)
        })
        .collect::<Vec<_>>();
    orders
        .into_iter()
        .map(|order| {
            (order.into_iter())
                .map(|(index, parent)| {
                    let instance = instances[index]
                        .take()
                        .context("Two captured roots share an instance")?;
                    Ok((instance, parent))
                })
                .collect()
        })
        .collect()
}

/// The captured instances of one store as a capture of its service converts
/// them, each class by its conversion in `conversions`.
pub(crate) fn captured_instances(
    service: &str,
    subtree: &[(rbx_binary::FlatInstance, Option<usize>)],
    conversions: &HashMap<String, ClassConversion>,
) -> Result<Vec<CapturedInstance>> {
    let conversion = |class: &str| {
        conversions
            .get(class)
            .context("A captured class has no conversion")
    };
    let rows = converted_rows(service, subtree, |class| {
        conversion(class)
            .ok()
            .and_then(|conversion| conversion.filter.as_ref())
    })?;
    (subtree.iter().zip(rows))
        .map(|((instance, parent), row)| {
            Ok(CapturedInstance {
                name: instance.name.clone(),
                class_name: instance.class.to_string(),
                parent: *parent,
                values: CapturedValues {
                    properties: row.properties,
                    attributes: row.attributes,
                    overlaid: conversion(instance.class.as_str())?.overlaid.clone(),
                },
            })
        })
        .collect()
}

/// The rows of a store of the captured instances alone under their
/// service's root, each converted with the native filter `filter` gives
/// its class as `studio::native::editor` converts a service's capture.
fn converted_rows<'f>(
    service: &str,
    subtree: &[(rbx_binary::FlatInstance, Option<usize>)],
    filter: impl Fn(&str) -> Option<&'f crate::rbx::decode::NativePropertyFilter>,
) -> Result<Vec<SettingsBytecodeInstance>> {
    use crate::snapshot::types::{
        ExportedSnapshotParts, NativeSettingsProperty, NativeSettingsValue, SnapshotInstance,
    };
    let database = rbx_reflection_database::get()?;
    let refs = crate::rbx::model::BytecodeModelImportRefs::default();
    let mut instances = vec![SnapshotInstance {
        name: service.to_string(),
        class_name: service.into(),
        instance_index: Some(1),
        ..Default::default()
    }];
    let mut natives = vec![Vec::new()];
    for (index, (instance, parent)) in subtree.iter().enumerate() {
        let class = instance.class.as_str();
        let native_filter = filter(class);
        let (mut native, mut properties, attributes, source) =
            crate::rbx::decode::rbx_properties_to_native_settings_records(
                class,
                instance
                    .properties
                    .iter()
                    .map(|(name, value)| (name, value)),
                database,
                &refs,
                native_filter,
            );
        if native_filter.is_some_and(|filter| filter.reconstruct_decal_color_map) {
            let value = (properties.get("TextureContent").cloned())
                .unwrap_or_else(|| Value::String(String::new()));
            properties.insert("ColorMapContent".to_string(), value);
        }
        if native_filter.is_some_and(|filter| filter.reconstruct_weld_enabled)
            && let Some(raw) = properties.remove("State")
        {
            let state = crate::rbx::encode::json_i64(&raw)
                .context("WeldConstraint.State was not an integer")?;
            native.push(NativeSettingsProperty {
                name: "State".into(),
                value: NativeSettingsValue::Int(state),
            });
            if state == 0 {
                properties.insert("Enabled".to_string(), Value::Bool(false));
            }
        }
        if let Some(source) = source {
            properties.insert("Source".to_string(), Value::String(source));
        }
        instances.push(SnapshotInstance {
            name: instance.name.clone(),
            class_name: instance.class,
            properties,
            attributes,
            instance_index: Some(index + 2),
            parent_index: Some(parent.map_or(1, |parent| parent + 2)),
            ..Default::default()
        });
        natives.push(native);
    }
    let state = crate::snapshot::export::exported_parts_to_service_state(
        service,
        ExportedSnapshotParts {
            class_defaults: Value::Object(Map::new()),
            instances,
            native_properties_by_instance: Some(natives),
            unread_root_fields: Vec::new(),
            open_root_fields: Vec::new(),
        },
        None,
    )?;
    anyhow::ensure!(
        crate::settings::bytecode::pulled_digest_from_service_state(&state)?
            .rows
            .encodes_as_its_document(),
        "A captured instance encodes otherwise than its document"
    );
    let document = crate::settings::bytecode::settings_bytecode_from_service_state(&state)?;
    anyhow::ensure!(
        document.instances.len() == subtree.len() + 1
            && (document.instances[1..].iter().zip(subtree)).all(|(row, (instance, parent))| {
                row.name == instance.name
                    && row.class_name == instance.class.as_str()
                    && row.parent_index == Some(parent.map_or(0, |parent| parent + 1))
            }),
        "The captured instances convert in another order"
    );
    Ok(document.instances.into_iter().skip(1).collect())
}

#[cfg(test)]
#[path = "instance_pull_tests.rs"]
mod instance_pull_tests;
