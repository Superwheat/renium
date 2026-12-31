//! Finds the panels of Studio's own widgets. Each is in one of Studio's
//! DataModels, which gives plugins no way to it, and keeps the name of its
//! widget.
use super::super::drawn::{DrawnPanel, fill, walk};
use super::*;

/// What holds the panels of Studio's own plugins, and those of others.
const SERVICES: [&str; 2] = ["RobloxPluginGuiService", "PluginGuiService"];
/// How much of a panel is searched for the name of its widget.
const SEARCHED: usize = 0x1000;
/// Studio draws anew while it is read.
const TRIES: usize = 6;

/// What was found in each Studio.
#[derive(Clone, Default)]
struct Known {
    /// The DataModels with panels.
    models: Vec<ActiveDataModel>,
    /// How far into a panel the name of its widget stands.
    field: Option<usize>,
    /// When all of Studio was last searched.
    searched: Option<Instant>,
}
static KNOWN: Mutex<BTreeMap<u32, Known>> = Mutex::new(BTreeMap::new());

impl Known {
    /// A panel can be gone, or not there yet, and a search takes long.
    fn may_search(&mut self) -> bool {
        const AGAIN: Duration = Duration::from_secs(2);
        let may = self.searched.is_none_or(|last| last.elapsed() >= AGAIN);
        if may {
            self.searched = Some(Instant::now());
        }
        may
    }
}

struct Studio {
    pid: u32,
    memory: Rc<ProcessMemory>,
    module: ModuleEntry,
    layout: PackageLayout,
}

struct Found {
    model: ActiveDataModel,
    service: SharedEntry,
    /// The panel of each widget that is wanted, by the place of that.
    panels: Vec<(usize, SharedEntry)>,
}

pub(in super::super) fn platform_studio_drawn(
    pid: u32,
    widgets: &[String],
) -> Result<Vec<DrawnPanel>> {
    let title = title_now(pid);
    let memory = Rc::new(ProcessMemory::open(pid)?);
    memory.authorize(NativeOperation::DescriptorBinding, &title)?;
    let modules = memory.modules()?;
    let module = studio_module(&modules)?.clone();
    let layout = package_layout(&module.path)?;
    verify_loaded_image(&memory, &module, layout.image_stamp)?;
    let studio = Studio {
        pid,
        memory,
        module,
        layout,
    };
    let mut tries = 1;
    loop {
        match studio.read(widgets) {
            Err(_) if tries < TRIES => tries += 1,
            read => return read,
        }
    }
}

impl Studio {
    fn read(&self, widgets: &[String]) -> Result<Vec<DrawnPanel>> {
        let mut drawn = Vec::new();
        for found in self.find(widgets)? {
            let mut entries = vec![(None, found.service)];
            let mut panels = Vec::new();
            let search = self.memory.search();
            for (widget, panel) in &found.panels {
                let first = entries.len();
                let class = read_instance_class(&self.memory, panel.instance, found.model.layout)
                    .context("A panel of Studio closed")?;
                entries.push((Some(0), *panel));
                let below = |parents: &[SharedEntry]| {
                    let below = parents
                        .iter()
                        .map(|parent| self.below(&found.model, *parent));
                    below
                        .collect::<Option<Vec<_>>>()
                        .context("A panel of Studio changed")
                };
                let panel = DrawnPanel {
                    widget: widgets[*widget].clone(),
                    size: [0.0; 2],
                    objects: walk(&mut entries, below)?,
                };
                panels.push((first, class, panel));
            }
            drop(search);
            let mut batch = NativePropertyBatch::of_tree(
                Rc::clone(&self.memory),
                &self.module,
                &self.layout,
                found.model,
                &entries,
            )?;
            for (first, class, mut panel) in panels {
                fill(&mut batch, first, &class, &mut panel)?;
                drawn.push(panel);
            }
        }
        Ok(drawn)
    }

    /// The children of an instance with their classes and names.
    fn below(
        &self,
        model: &ActiveDataModel,
        parent: SharedEntry,
    ) -> Option<Vec<(SharedEntry, String, String)>> {
        let children = read_children(&self.memory, parent.instance, model.layout)?.into_iter();
        let known = |child: SharedEntry| {
            let class = read_instance_class(&self.memory, child.instance, model.layout)?;
            let name = read_instance_name(&self.memory, child.instance, model.layout)?;
            Some((child, class, name))
        };
        children.map(known).collect()
    }

    /// Where the panels of the widgets are. Studio opens and closes places, so
    /// everything is searched where the known DataModels lack one.
    fn find(&self, widgets: &[String]) -> Result<Vec<Found>> {
        let known = KNOWN.lock_recover().get(&self.pid).cloned();
        let mut known = known.unwrap_or_default();
        let refreshed = (known.models.iter())
            .filter_map(|model| refreshed_data_model(&self.memory, &self.module, model));
        known.models = refreshed.collect();
        let mut found = self.panels(&known.models, widgets, &mut known.field, false);
        let lacks = |found: &[Found]| {
            found.iter().map(|found| found.panels.len()).sum::<usize>() < widgets.len()
        };
        if lacks(&found) && known.may_search() {
            for all in [false, true] {
                if lacks(&found) {
                    self.search(all, &mut known.models)?;
                    found = self.panels(&known.models, widgets, &mut known.field, true);
                }
            }
        }
        let mut all = KNOWN.lock_recover();
        all.retain(|pid, _| crate::daemon::is_process_alive(*pid));
        all.insert(self.pid, known);
        Ok(found)
    }

    fn search(&self, all: bool, models: &mut Vec<ActiveDataModel>) -> Result<()> {
        let _search = self.memory.search();
        let pointers = DataPointers::read(&self.memory, &self.module, self.layout.data)?;
        let vtable = (self.layout.data_model_vtable).map(|rva| self.module.base + rva);
        let looked: Vec<_> = match all {
            true => pointers.to.clone(),
            false => pointers.known().map(|at| pointers.to[at]).collect(),
        };
        let mut seen: HashSet<_> = models.iter().map(|model| model.outer).collect();
        for outer in looked {
            if !seen.insert(outer)
                || !is_data_model_pointer(&self.memory, &self.module, vtable, outer)
            {
                continue;
            }
            for (layout, _, roots) in discover_instance_layout(&self.memory, &self.module, outer) {
                let owner = data_model_owner(&self.memory, &self.module, outer, layout);
                let classes = root_classes(&self.memory, &roots, layout);
                let has_panels = classes.values().any(|class| class == SERVICES[0]);
                if let Some(owner) = owner.filter(|_| has_panels) {
                    pointers.found(outer);
                    models.push(ActiveDataModel {
                        outer,
                        owner,
                        roots,
                        classes: classes.into(),
                        layout,
                    });
                }
            }
        }
        Ok(())
    }

    /// The panels of the widgets in these DataModels. Without the `field` of the
    /// name, or if it is to search anew, it goes through all of a panel for one,
    /// and gives it.
    fn panels(
        &self,
        models: &[ActiveDataModel],
        widgets: &[String],
        field: &mut Option<usize>,
        anew: bool,
    ) -> Vec<Found> {
        let _search = self.memory.search();
        let mut found = Vec::new();
        let mut names = Vec::new();
        let searched = field.filter(|_| !anew);
        let searched = searched.map_or(0..SEARCHED, |field| field..field + 1);
        let services = models
            .iter()
            .flat_map(|model| SERVICES.map(|service| (model, service)));
        for (model, service) in services {
            let Ok(service) = service_root(&self.memory, model, service) else {
                continue;
            };
            let panels = read_children(&self.memory, service.instance, model.layout);
            for panel in panels.unwrap_or_default() {
                let class = self.memory.read_u64(panel.instance).ok();
                for at in searched.clone().step_by(8) {
                    // The next panel can stand right behind one.
                    if at > 0 && self.memory.read_u64(panel.instance + at).ok() == class {
                        break;
                    }
                    let name = read_msvc_string(&self.memory, panel.instance + at);
                    let widget = widgets
                        .iter()
                        .position(|widget| Some(widget) == name.as_ref());
                    names.extend(widget.map(|widget| (at, found.len(), widget, panel)));
                }
            }
            found.push(Found {
                model: model.clone(),
                service,
                panels: Vec::new(),
            });
        }
        // One of another kind can stand there, too: its name is found further in.
        *field = names.iter().map(|(at, ..)| *at).chain(*field).min();
        for (at, model, widget, panel) in names {
            if Some(at) == *field {
                found[model].panels.push((widget, panel));
            }
        }
        found.retain(|found| !found.panels.is_empty());
        found
    }
}
