//! Finds the panels of Studio's own widgets on the Mac, as `windows_drawn.rs`
//! does on Windows.
use super::super::super::drawn::{DrawnPanel, fill, walk};
use super::super::super::target_name;
use super::*;

/// What holds the panels of Studio's own plugins, and those of others.
const SERVICES: [&str; 2] = ["RobloxPluginGuiService", "PluginGuiService"];
/// How much of a panel is searched for the name of its widget.
const SEARCHED: usize = 0x1000;
const PIECE: usize = 0x100;
/// The size of a std::string.
const NAME: usize = 24;
/// Studio draws anew while it is read.
const TRIES: usize = 6;
const LIMIT: Duration = Duration::from_secs(10);

/// What was found in each Studio.
#[derive(Clone, Default)]
struct Known {
    /// The DataModels with panels.
    models: Vec<Place>,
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

struct Found {
    model: Place,
    service: (u64, u64),
    /// The panel of each widget that is wanted, by the place of that.
    panels: Vec<(usize, (u64, u64))>,
}

pub(crate) fn platform_studio_drawn(pid: u32, widgets: &[String]) -> Result<Vec<DrawnPanel>> {
    let title = target_name(pid, "")?;
    probe_descriptor(pid, &title, LIMIT)?;
    let mut tries = 1;
    loop {
        let memory = Memory::for_process(pid, LIMIT)?;
        match read(memory, &title, widgets) {
            Err(_) if tries < TRIES => tries += 1,
            read => return read,
        }
    }
}

fn read(mut memory: Memory, title: &str, widgets: &[String]) -> Result<Vec<DrawnPanel>> {
    let mut drawn = Vec::new();
    for found in find(&mut memory, title, widgets)? {
        memory.place = found.model;
        let panels: Vec<_> = found.panels.iter().map(|(_, panel)| *panel).collect();
        let classes = memory.instance_classes(&panels)?;
        let mut entries = vec![(None, found.service)];
        let mut read = Vec::new();
        for ((widget, panel), class) in found.panels.into_iter().zip(classes) {
            let first = entries.len();
            entries.push((Some(0), panel));
            let panel = DrawnPanel {
                widget: widgets[widget].clone(),
                size: [0.0; 2],
                objects: walk(&mut entries, |parents| below(&memory, parents))?,
            };
            read.push((first, class, panel));
        }
        let mut batch = NativePropertyBatch::of_tree(memory.clone(), title, &entries)?;
        for (first, class, mut panel) in read {
            fill(&mut batch, first, &class, &mut panel)?;
            drawn.push(panel);
        }
    }
    Ok(drawn)
}

type Child = ((u64, u64), String, String);

/// The children of each of these with their classes and names.
fn below(memory: &Memory, parents: &[(u64, u64)]) -> Result<Vec<Vec<Child>>> {
    let children = memory.children(parents)?;
    let all = children.concat();
    let classes = memory.instance_classes(&all)?;
    let names = memory.instance_names(&all, memory.place.name)?;
    let mut known = classes.into_iter().zip(names);
    let with = |child: (u64, u64)| {
        let (class, name) = known.next().expect("one for each child");
        (child, class, name)
    };
    let mut with = with;
    Ok(children
        .into_iter()
        .map(|children| children.into_iter().map(&mut with).collect())
        .collect())
}

/// Where the panels of the widgets are. Studio opens and closes places, so
/// everything is searched where the known DataModels lack one.
fn find(memory: &mut Memory, title: &str, widgets: &[String]) -> Result<Vec<Found>> {
    let known = KNOWN.lock_recover().get(&memory.pid).cloned();
    let mut known = known.unwrap_or_default();
    let mut found = panels(memory, &known.models, widgets, &mut known.field, false);
    let count = found.iter().map(|found| found.panels.len()).sum::<usize>();
    if count < widgets.len() && known.may_search() {
        let all = memory.request(5, &[0], title)?;
        known.models = all.chunks(64).map(Place::parse).collect::<Result<_>>()?;
        found = panels(memory, &known.models, widgets, &mut known.field, true);
    }
    let mut all = KNOWN.lock_recover();
    all.retain(|pid, _| crate::daemon::is_process_alive(*pid));
    all.insert(memory.pid, known);
    Ok(found)
}

/// The panels of the widgets in these DataModels. Without the `field` of the
/// name, or if it is to search anew, it goes through all of a panel for one, and
/// gives it.
fn panels(
    memory: &mut Memory,
    models: &[Place],
    widgets: &[String],
    field: &mut Option<usize>,
    anew: bool,
) -> Vec<Found> {
    let searched = field.filter(|_| !anew);
    let (mut found, mut names) = (Vec::new(), Vec::new());
    for model in models {
        memory.place = *model;
        // One that has closed since then cannot be read.
        for (service, named) in named_panels(memory, widgets, searched).unwrap_or_default() {
            let place = found.len();
            names.extend(named.into_iter().map(|named| (place, named)));
            found.push(Found {
                model: *model,
                service,
                panels: Vec::new(),
            });
        }
    }
    // One of another kind than the panel can stand right behind it, too: its name
    // is found further in.
    *field = names.iter().map(|(_, (at, ..))| *at).chain(*field).min();
    for (place, (at, widget, panel)) in names {
        if Some(at) == *field {
            found[place].panels.push((widget, panel));
        }
    }
    found.retain(|found| !found.panels.is_empty());
    found
}

/// Where a panel names one of the widgets, which that is, and the panel.
type Named = (usize, usize, (u64, u64));

/// The services of a DataModel with these panels, and every name of a widget in
/// them.
fn named_panels(
    memory: &Memory,
    widgets: &[String],
    field: Option<usize>,
) -> Result<Vec<((u64, u64), Vec<Named>)>> {
    let roots = memory.children(&[(memory.place.root, 0)])?.remove(0);
    let classes = memory.instance_classes(&roots)?;
    let services = roots.into_iter().zip(classes);
    let services = services.filter(|(_, class)| SERVICES.contains(&class.as_str()));
    services
        .map(|(service, _)| Ok((service, named_in(memory, service, widgets, field)?)))
        .collect()
}

/// Every name of a widget in the panels of a service.
fn named_in(
    memory: &Memory,
    service: (u64, u64),
    widgets: &[String],
    field: Option<usize>,
) -> Result<Vec<Named>> {
    let panels = memory.children(&[service])?.remove(0);
    // From where, how much at once and how often.
    let (from, size, count) = field.map_or((0, PIECE, SEARCHED / PIECE), |at| (at, NAME, 1));
    let pieces = (panels.iter())
        .flat_map(|(at, _)| (0..count).map(move |piece| (at + (from + piece * size) as u64, size)))
        .collect::<Vec<_>>();
    let pieces = memory.read_many(&pieces)?;
    let (mut named, mut pending) = (Vec::new(), Vec::new());
    for (panel, pieces) in panels.iter().zip(pieces.chunks(count)) {
        let held: Vec<u8> = (pieces.iter())
            .flat_map(|piece| piece.clone().unwrap_or_else(|| vec![0; size]))
            .collect();
        // The next panel can stand right behind one.
        let class = held[..8].to_vec();
        let own = (held.chunks(8).skip(1)).position(|word| field.is_none() && word == class);
        let own = own.map_or(held.len(), |words| (words + 1) * 8);
        let names = held[..own].windows(NAME).enumerate().step_by(8);
        for (at, name) in names.map(|(at, name)| (from + at, name)) {
            match string_source(name) {
                Some(StringSource::Inline(name)) => {
                    let same = |widget: &String| widget.as_bytes() == name;
                    let widget = widgets.iter().position(same);
                    named.extend(widget.map(|widget| (at, widget, *panel)));
                }
                Some(StringSource::Indirect(name, size))
                    if size > 0 && widgets.iter().any(|widget| widget.len() == size) =>
                {
                    pending.push(((name, size), at, *panel));
                }
                _ => {}
            }
        }
    }
    let names: Vec<_> = pending.iter().map(|(name, ..)| *name).collect();
    for ((_, at, panel), name) in pending.into_iter().zip(memory.read_many(&names)?) {
        let same = |widget: &String| Some(widget.as_bytes()) == name.as_deref();
        let widget = widgets.iter().position(same);
        named.extend(widget.map(|widget| (at, widget, panel)));
    }
    Ok(named)
}
