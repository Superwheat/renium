//! One lookup of a place for the properties of many of its instances.
use super::*;
use field_batch::{BoundFields, NativeField, Targets};

pub(crate) struct NativePropertyBatch {
    title: String,
    memory: Memory,
    targets: Targets<(u64, u64)>,
    /// The class of the instance at the end of each path.
    classes: Vec<u64>,
    names: HashMap<u64, String>,
    accessors: HashMap<(u64, String), Accessor>,
}

impl NativePropertyBatch {
    pub(crate) fn new(
        pid: u32,
        title: &str,
        paths: &[NativePropertyPath<'_>],
        timeout: Duration,
    ) -> Result<Self> {
        let _profile = crate::app::profile::span("native property batch target preparation");
        let deadline = Instant::now() + timeout;
        probe_descriptor(pid, title, timeout)?;
        let mut memory = Memory::for_process(pid, timeout)?;
        memory.deadline = deadline;
        memory.place = memory.selected_place(title)?;
        let targets = resolve_paths(&memory, paths)?;
        Self::prepared(memory, title, targets)
    }

    /// For instances of the place in `memory` that were just read, each behind
    /// the one whose place it comes with.
    pub(super) fn of_tree(
        memory: Memory,
        title: &str,
        tree: &[(Option<usize>, (u64, u64))],
    ) -> Result<Self> {
        let mut targets = Targets::default();
        for (above, entry) in tree {
            targets.add(*above, *entry);
        }
        Self::prepared(memory, title, targets)
    }

    fn prepared(memory: Memory, title: &str, targets: Targets<(u64, u64)>) -> Result<Self> {
        let classes = targets.ends().map(|(at, _)| (at + memory.place.class, 8));
        let classes = memory.read_each(&classes.collect::<Vec<_>>())?;
        let classes = classes.iter().map(|class| read_u64(class, 0).unwrap());
        Ok(Self {
            title: title.into(),
            classes: classes.collect(),
            names: HashMap::new(),
            accessors: HashMap::new(),
            targets,
            memory,
        })
    }

    /// A package and, as the second target, the link it holds.
    pub(super) fn package(
        pid: u32,
        title: &str,
        path: NativePropertyPath<'_>,
        timeout: Duration,
    ) -> Result<Self> {
        let name = path.segments.join(".");
        // Only this way leads to a package, so it waits for a busy Studio.
        prepare_task_context(pid, title, timeout)?;
        let mut batch = Self::new(pid, title, &[path], timeout)?;
        let root = batch.targets.ends().collect::<Vec<_>>();
        let children = batch.memory.children(&root)?.remove(0);
        let classes = batch.memory.instance_classes(&children)?;
        let links = children.into_iter().zip(classes);
        let links = links.filter(|(_, class)| class == "PackageLink");
        let [(link, _)] = links.collect::<Vec<_>>()[..] else {
            bail!("Package root {name} has no PackageLink of its own, or several");
        };
        let class = (batch.memory).pointer(link.0 + batch.memory.place.class)?;
        batch.targets.add(Some(0), link);
        batch.classes.push(class);
        Ok(batch)
    }

    /// Reads or sets as many of the first `fields` as fit in one engine task.
    /// Once `recording` is cancelled, Studio sets back what they held.
    pub(crate) fn run_fields(
        &mut self,
        fields: &[NativeField<'_>],
        recording: Option<&str>,
        timeout: Duration,
    ) -> Result<Vec<Result<NativeFieldValue>>> {
        self.memory.deadline = Instant::now() + timeout;
        let instances = self.targets.ends().collect::<Vec<_>>();
        let bound = BoundFields::bind(fields, recording, |field| {
            let (Some((instance, _)), Some(class)) =
                (instances.get(field.target), self.classes.get(field.target))
            else {
                bail!("Native target is absent from the prepared batch; retry the push");
            };
            if let Entry::Vacant(name) = self.names.entry(*class) {
                name.insert((self.memory).name(self.memory.pointer(class + 8)?)?);
            }
            anyhow::ensure!(
                self.names[class] == field.class,
                "Native target changed class"
            );
            let accessor = match (self.accessors).entry((*class, field.property.to_owned())) {
                Entry::Occupied(accessor) => *accessor.get(),
                Entry::Vacant(slot) => {
                    *slot.insert(accessor(&self.memory, *instance, field.property)?)
                }
            };
            let [descriptor, table, get, set, get_slot, set_slot] = accessor;
            Ok([*class, descriptor, table, get, set, get_slot, set_slot])
        })?;
        bound.answered(|fields, bindings| {
            let first = fields[0];
            let [class, accessor @ ..] = bindings[0];
            let lineage = self.targets.lineage(first.target)?;
            let mut parameters = task_parameters(&self.memory, &lineage, class, &accessor)?;
            parameters.extend((self.targets).request(
                fields,
                bindings,
                recording,
                |(at, owner)| [at, owner],
            )?);
            NativeProperty {
                class_name: first.class.into(),
                instance_id: String::new(),
                property: first.property.into(),
                title: self.title.clone(),
                memory: self.memory.clone(),
                parameters,
                writable: accessor[3] != 0,
            }
            .run_fields()
        })
    }
}

pub(super) fn resolve_paths(
    memory: &Memory,
    paths: &[NativePropertyPath<'_>],
) -> Result<Targets<(u64, u64)>> {
    Targets::resolve(
        paths,
        memory.deadline,
        |name| {
            // Service paths use class identity throughout the bridge. Their mutable
            // display names must not break native access or select a namesake folder.
            let service = (rbx_reflection_database::get()?.classes.get(name))
                .is_some_and(|class| class.tags.contains(&rbx_reflection::ClassTag::Service));
            let children = memory.children(&[(memory.place.root, 0)])?.remove(0);
            let names = if service {
                memory.instance_classes(&children)?
            } else {
                memory.instance_names(&children, memory.place.name)?
            };
            let named = children.into_iter().zip(names);
            Ok(named
                .filter_map(|(entry, found)| (found == name).then_some(entry))
                .collect())
        },
        |parents| {
            let children = memory.children(parents)?;
            let names = memory.instance_names(&children.concat(), memory.place.name)?;
            let mut names = names.into_iter();
            Ok(children
                .into_iter()
                .map(|children| names.by_ref().zip(children).collect())
                .collect())
        },
    )
}
