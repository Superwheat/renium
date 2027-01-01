//! One process/document lookup and hierarchy index for a group of property targets.
//! Targets are still validated by the existing engine task on every operation.
use super::*;
use field_batch::{BoundFields, NativeField, Targets};
use std::rc::Rc;

#[derive(Clone, Copy)]
struct Binding {
    descriptor: usize,
    table: usize,
    getter: usize,
    setter: usize,
    identity: usize,
    identity_getter: usize,
}

pub(crate) struct NativePropertyBatch {
    memory: Rc<ProcessMemory>,
    studio: ModuleEntry,
    layout: PackageLayout,
    model: ActiveDataModel,
    targets: Targets<SharedEntry>,
    common: Vec<u8>,
    package_flag: bool,
    entrypoint: usize,
    classes: HashMap<usize, String>,
    identities: HashMap<usize, (usize, usize)>,
    bindings: HashMap<(usize, String), Binding>,
}

/// What each call of a batch for `model` passes.
fn common_parameters(
    memory: &ProcessMemory,
    studio: &ModuleEntry,
    layout: &PackageLayout,
    model: &ActiveDataModel,
) -> Result<Vec<u8>> {
    // These positions belong to Renium's PropertyReadParams ABI, not Studio.
    // The Studio offsets and entrypoints are discovered and validated before.
    let mut common = vec![0; SIZE];
    for (offset, value) in [
        (0, data_model_task_context(memory, studio, layout, model)?),
        (8, studio.base + layout.tasks.submit),
        (32, model.owner),
        (72, model.layout.class_descriptor),
        (131488, parent_offset(memory, model)?),
        (132024, model.layout.self_pointer),
    ] {
        put_u64(&mut common, offset, value);
    }
    Ok(common)
}

impl NativePropertyBatch {
    pub(crate) fn new(
        pid: u32,
        title: &str,
        paths: &[NativePropertyPath<'_>],
        timeout: Duration,
    ) -> Result<Self> {
        Self::in_model(pid, title, paths, timeout, None)
    }

    /// `model_path` picks the DataModel that has it, instead of the place's.
    pub(super) fn in_model(
        pid: u32,
        title: &str,
        paths: &[NativePropertyPath<'_>],
        timeout: Duration,
        model_path: Option<&[String]>,
    ) -> Result<Self> {
        let started = Instant::now();
        let deadline = started + timeout;
        let memory = Rc::new(ProcessMemory::open(pid)?);
        let search = memory.search();
        memory.authorize(NativeOperation::DescriptorBinding, title)?;
        let current = memory.modules()?;
        let studio = studio_module(&current)?;
        let layout = package_layout(&studio.path)?;
        verify_loaded_image(&memory, studio, layout.image_stamp)?;
        let model = active_data_model_for_path(pid, &memory, studio, &layout, title, model_path)?;
        let targets = resolve_paths(&memory, &model, paths, deadline)?;
        // Of what the search has read, which would be read again after it.
        let common = common_parameters(&memory, studio, &layout, &model)?;
        drop(search);
        let found = (layout, model, targets, common);
        let batch = Self::prepared(memory, &current, studio, found, deadline)?;
        crate::app::profile::record_between(
            "native property batch target preparation",
            started,
            Instant::now(),
        );
        crate::app::output::log_global(
            5,
            format_args!(
                "[renium] native property batch: targets={} preparation_ms={:.3}",
                paths.len(),
                started.elapsed().as_secs_f64() * 1000.0
            ),
        );
        Ok(batch)
    }

    /// For instances of `model` that were just read, each behind the one whose
    /// place it comes with.
    pub(in super::super) fn of_tree(
        memory: Rc<ProcessMemory>,
        studio: &ModuleEntry,
        layout: &PackageLayout,
        model: ActiveDataModel,
        tree: &[(Option<usize>, SharedEntry)],
    ) -> Result<Self> {
        let mut targets = Targets::default();
        for (above, entry) in tree {
            targets.add(*above, *entry);
        }
        let current = memory.modules()?;
        let deadline = Instant::now() + field_batch::NATIVE_LIMIT;
        let search = memory.search();
        let common = common_parameters(&memory, studio, layout, &model)?;
        drop(search);
        let found = (layout.clone(), model, targets, common);
        Self::prepared(memory, &current, studio, found, deadline)
    }

    fn prepared(
        memory: Rc<ProcessMemory>,
        current: &[ModuleEntry],
        studio: &ModuleEntry,
        (layout, model, targets, common): (
            PackageLayout,
            ActiveDataModel,
            Targets<SharedEntry>,
            Vec<u8>,
        ),
        deadline: Instant,
    ) -> Result<Self> {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .context("Native target preparation exceeded its deadline; retry the push")?;
        let helper = ensure_helper_loaded_with_timeout(
            &memory,
            current,
            remaining.as_millis().max(1) as u32,
        )?;
        let entrypoint = helper.export("ReniumReadProperty")?;
        Ok(Self {
            memory,
            studio: studio.clone(),
            layout,
            model,
            targets,
            common,
            package_flag: false,
            entrypoint,
            classes: HashMap::new(),
            identities: HashMap::new(),
            bindings: HashMap::new(),
        })
    }

    fn binding(&mut self, instance: usize, class: usize, property: &str) -> Result<Binding> {
        let key = (class, property.to_owned());
        if let Some(binding) = self.bindings.get(&key) {
            return Ok(*binding);
        }
        let descriptor =
            find_class_member_descriptor(&self.memory, instance, self.model.layout, property)?;
        let (getter, setter) =
            reflection_functions(&self.memory, &self.studio, &self.layout, descriptor)?;
        let (identity, identity_getter) = match self.identities.get(&class) {
            Some(binding) => *binding,
            None => {
                let found = identity_binding(
                    &self.memory,
                    &self.studio,
                    &self.layout,
                    &self.model,
                    instance,
                )?;
                self.identities.insert(class, found);
                found
            }
        };
        let binding = Binding {
            descriptor,
            table: self.memory.read_u64(descriptor)? as usize,
            getter,
            setter,
            identity,
            identity_getter,
        };
        self.bindings.insert(key, binding);
        Ok(binding)
    }

    pub(crate) fn prepare(
        &mut self,
        index: usize,
        property: &str,
        timeout: Duration,
    ) -> Result<NativeProperty> {
        let started = Instant::now();
        let mut prepared = self.bind(index, property, timeout, None)?;
        prepared.invoke(if self.package_flag { 10 } else { 0 })?;
        let identity: [u8; 16] = prepared.parameters[IDENTITY..IDENTITY + 16].try_into()?;
        anyhow::ensure!(
            self.package_flag
                && self.targets.lineage(index)?[0].instance
                    == self.model.outer + self.model.layout.data_model_instance
                || identity != [0; 16],
            "Studio target has no stable instance identity; retry after Studio settles"
        );
        prepared.instance_id = identity.iter().map(|byte| format!("{byte:02x}")).collect();
        prepared.parameters[EXPECTED_IDENTITY..EXPECTED_IDENTITY + 16].copy_from_slice(&identity);
        crate::app::profile::record_between(
            "native property binding and identity preparation",
            started,
            Instant::now(),
        );
        Ok(prepared)
    }

    pub(crate) fn prepare_terrain(
        &mut self,
        index: usize,
        title: &str,
        timeout: Duration,
    ) -> Result<NativeTerrain> {
        let property = self.prepare(index, "Name", timeout)?;
        terrain::from_prepared(property, &self.studio, &self.layout, &self.model, title)
    }

    pub(crate) fn register_history_token(
        &mut self,
        pid: u32,
        title: &str,
        token: &str,
        terrain: bool,
    ) -> Result<bool> {
        let _profile = crate::app::profile::span("native transaction history registration");
        if crate::studio::native::serializer::history_token_registered(pid, token) {
            return Ok(true);
        }
        let history = service_root(&self.memory, &self.model, "ChangeHistoryService")?;
        let index = self.targets.add(None, history);
        let mut prepared = self.prepare(index, "Name", field_batch::NATIVE_LIMIT)?;
        let result = register_history_prepared(&mut prepared, pid, title, token);
        crate::studio::native::serializer::finish_register_history(pid, token, terrain, result)
    }

    /// Reads or sets as many of the first `fields` as fit in one engine task.
    /// Once `recording` is cancelled, Studio sets back what they held.
    pub(crate) fn run_fields(
        &mut self,
        fields: &[NativeField<'_>],
        recording: Option<&str>,
        timeout: Duration,
    ) -> Result<Vec<Result<NativeFieldValue>>> {
        let entries = self.targets.ends().collect::<Vec<_>>();
        let memory = Rc::clone(&self.memory);
        let search = memory.search();
        let bound = BoundFields::bind(fields, recording, |field| {
            let entry = entries
                .get(field.target)
                .context("Native target is absent from the prepared batch; retry the push")?;
            let class = self.class(entry.instance, Some(field.class))?.0;
            let binding = self.binding(entry.instance, class, field.property)?;
            Ok([
                class as u64,
                binding.descriptor as u64,
                binding.table as u64,
                binding.getter as u64,
                binding.setter as u64,
                0,
                0,
            ])
        })?;
        drop(search);
        bound.answered(|fields, bindings| {
            let first = fields[0];
            let mut task = self.bind(
                first.target,
                first.property,
                Duration::ZERO,
                Some(first.class),
            )?;
            let words = |entry: SharedEntry| [entry.instance as u64, entry.owner as u64];
            let request = self.targets.request(fields, bindings, recording, words)?;
            task.parameters.extend_from_slice(&request);
            task.run_fields(timeout)
        })
    }

    fn class(&mut self, instance: usize, expected: Option<&str>) -> Result<(usize, String)> {
        let class = (self.memory).read_u64(instance + self.model.layout.class_descriptor)? as usize;
        let name = match self.classes.entry(class) {
            std::collections::hash_map::Entry::Occupied(name) => name.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => slot.insert(
                read_instance_class(&self.memory, instance, self.model.layout)
                    .context("Property target class is unavailable; retry the push")?,
            ),
        };
        anyhow::ensure!(
            expected.is_none_or(|expected| name == expected),
            "Native target changed class"
        );
        Ok((class, name.clone()))
    }

    fn bind(
        &mut self,
        index: usize,
        property: &str,
        timeout: Duration,
        read_class: Option<&str>,
    ) -> Result<NativeProperty> {
        let started = Instant::now();
        let ancestors = self.targets.lineage(index)?;
        let entry = ancestors[0];
        let (class, class_name) = self.class(entry.instance, read_class)?;
        let binding = self.binding(entry.instance, class, property)?;
        let mut parameters = self.common.clone();
        for (offset, value) in [
            (16, entry.instance),
            (24, entry.owner),
            (40, binding.descriptor),
            (48, binding.getter),
            (56, class),
            (64, binding.table),
            (65888, binding.identity),
            (65896, binding.identity_getter),
            (65904, binding.setter),
        ] {
            put_u64(&mut parameters, offset, value);
        }
        let root = self.package_flag
            && entry.instance == self.model.outer + self.model.layout.data_model_instance;
        put_u32(
            &mut parameters,
            131496,
            ancestors.len() as u32 + u32::from(!root),
        );
        for (index, ancestor) in ancestors.iter().enumerate() {
            put_u64(&mut parameters, 131504 + index * 8, ancestor.instance);
        }
        put_u64(
            &mut parameters,
            131504 + ancestors.len() * 8,
            self.model.outer + self.model.layout.data_model_instance,
        );
        Ok(NativeProperty {
            class_name,
            property: property.into(),
            instance_id: String::new(),
            memory: Rc::clone(&self.memory),
            parameters,
            entrypoint: self.entrypoint,
            deadline: started + timeout,
        })
    }
}

fn resolve_paths(
    memory: &ProcessMemory,
    model: &ActiveDataModel,
    paths: &[NativePropertyPath<'_>],
    deadline: Instant,
) -> Result<Targets<SharedEntry>> {
    let _search = memory.search();
    Targets::resolve(
        paths,
        deadline,
        |name| matching_roots(memory, model, name),
        |parents| {
            let children = |parent: &SharedEntry| {
                read_children(memory, parent.instance, model.layout)
                    .context("Native target hierarchy changed during lookup; retry the push")?
                    .into_iter()
                    .map(|entry| {
                        let name = read_instance_name(memory, entry.instance, model.layout)
                            .context(
                                "Native target child name became unavailable; retry the push",
                            )?;
                        Ok((name, entry))
                    })
                    .collect()
            };
            parents.iter().map(children).collect()
        },
    )
}

pub(in super::super) fn prepare_package_flag(pid: u32) -> Result<NativeProperty> {
    prepare_model_function(
        pid,
        "GetFastFlag",
        super::super::super::functions::package_flag_input(),
    )
}

/// Prepares `DataModel.HttpPostAsync` with the request `input`.
pub(super) fn prepare_post(
    pid: u32,
    input: super::super::super::functions::FunctionInput,
) -> Result<NativeProperty> {
    prepare_model_function(pid, "HttpPostAsync", input)
}

/// Prepares the member `name` of the DataModel the Studio `pid` shows.
fn prepare_model_function(
    pid: u32,
    name: &str,
    input: super::super::super::functions::FunctionInput,
) -> Result<NativeProperty> {
    let title = crate::studio::input::studio_window_title(pid)?;
    let mut batch = NativePropertyBatch::new(pid, &title, &[], Duration::from_secs(30))?;
    batch.package_flag = true;
    let target = batch.targets.add(
        None,
        SharedEntry {
            instance: batch
                .model
                .outer
                .checked_add(batch.model.layout.data_model_instance)
                .context("DataModel address overflowed")?,
            owner: batch.model.owner,
        },
    );
    let mut prepared = batch.prepare(target, "Name", Duration::from_secs(30))?;
    anyhow::ensure!(
        prepared.class_name == "DataModel",
        "Function target is not DataModel"
    );
    prepared.prepare_reflected_function(pid, &title, name, input)?;
    Ok(prepared)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn root_lookup_ignores_unreadable_unrelated_labels() -> Result<()> {
        // Synthetic objects in this test process exercise the real memory
        // readers and resolve_paths. No Studio process or installed layout.
        let string = |text: &str| {
            let mut bytes = Box::new([0u8; 32]);
            bytes[..text.len()].copy_from_slice(text.as_bytes());
            bytes[16..24].copy_from_slice(&(text.len() as u64).to_le_bytes());
            bytes[24..32].copy_from_slice(&15u64.to_le_bytes());
            bytes
        };
        let class = string("Workspace");
        let label = string("ordinary");
        let descriptor = Box::new([0usize, class.as_ptr() as usize]);
        let service = Box::new([descriptor.as_ptr() as usize, 0]);
        let ordinary = Box::new([0usize, label.as_ptr() as usize]);
        let unreadable = Box::new([0usize; 2]);
        let model = ActiveDataModel {
            outer: 0,
            owner: 0,
            roots: [&unreadable, &service, &ordinary]
                .into_iter()
                .map(|row| SharedEntry {
                    instance: row.as_ptr() as usize,
                    owner: 0,
                })
                .collect(),
            classes: Arc::default(),
            layout: InstanceLayout {
                class_descriptor: 0,
                name: 8,
                data_model_instance: 0,
                self_pointer: 0,
                children: 0,
            },
        };
        let memory = ProcessMemory::open_read_only(std::process::id())?;
        for (name, expected) in [
            ("Workspace", service.as_ptr() as usize),
            ("ordinary", ordinary.as_ptr() as usize),
        ] {
            let names = vec![name.to_string()];
            let found = resolve_paths(
                &memory,
                &model,
                &[NativePropertyPath {
                    segments: &names,
                    ordinals: &[1],
                }],
                Instant::now() + Duration::from_secs(1),
            )?;
            assert_eq!(found.lineage(0)?[0].instance, expected);
        }
        assert!(
            resolve_paths(
                &memory,
                &model,
                &[NativePropertyPath {
                    segments: &["missing".into()],
                    ordinals: &[1]
                }],
                Instant::now() + Duration::from_secs(1)
            )
            .is_err()
        );
        Ok(())
    }
}
