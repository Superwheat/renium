//! What stands in Workspace beside the ground, as a world is judged and filled
//! by it: parts as their boxes, and the things they make up.

use std::collections::HashSet;
use std::path::PathBuf;

use anyhow::{Context, Result};
use rbx_reflection::ReflectionDatabase;
use serde_json::Value;

use crate::bytecode::edit::container_place;
use crate::bytecode::resolve_bytecode_read_input;
use crate::bytecode::target::{Target, path_text};
use crate::project::package_links::{LinkCFrame, instance_link_cframe};
use crate::rbx::decode::rbx_reflection_class_is_a;
use crate::rbx::encode::json_numbers;
use crate::settings::bytecode::{SettingsBytecode, SettingsBytecodeInstance};
use crate::settings::tree::settings_children_by_parent;

/// A model wider than this is a place that holds things, not one of them.
const ONE_THING: f64 = 80.;

pub(super) struct Part {
    pub(super) row: usize,
    pub(super) place: LinkCFrame,
    pub(super) half: [f64; 3],
    /// It fills its box; of a mesh only the top of the box is known.
    pub(super) block: bool,
    pub(super) solid: bool,
    /// None if it is not seen.
    pub(super) color: Option<[u8; 3]>,
}

/// An upright box around parts.
#[derive(Clone, Copy)]
pub(super) struct Bounds {
    pub(super) low: [f64; 3],
    pub(super) high: [f64; 3],
}

/// Something a player sees as one: a loose part or a whole model.
#[derive(Clone, Copy)]
pub(super) struct Thing {
    pub(super) row: usize,
    pub(super) bounds: Bounds,
    pub(super) seen: bool,
}

impl Bounds {
    fn with(&self, other: &Self) -> Self {
        Self {
            low: std::array::from_fn(|i| self.low[i].min(other.low[i])),
            high: std::array::from_fn(|i| self.high[i].max(other.high[i])),
        }
    }

    fn around(parts: &[&Part]) -> Option<Self> {
        let (first, rest) = parts.split_first()?;
        let rest = rest.iter().map(|part| part.bounds());
        Some(rest.fold(first.bounds(), |all, own| all.with(&own)))
    }

    pub(super) fn middle(&self) -> [f64; 3] {
        std::array::from_fn(|i| (self.low[i] + self.high[i]) / 2.)
    }
}

impl Part {
    pub(super) fn bounds(&self) -> Bounds {
        let reach: [f64; 3] = std::array::from_fn(|axis| {
            (0..3)
                .map(|side| self.place.rotation[axis][side].abs() * self.half[side])
                .sum()
        });
        Bounds {
            low: std::array::from_fn(|i| self.place.position[i] - reach[i]),
            high: std::array::from_fn(|i| self.place.position[i] + reach[i]),
        }
    }

    /// Where an upright line goes into its box and out of it.
    pub(super) fn upright(&self, x: f64, z: f64) -> Option<[f64; 2]> {
        let from = [x - self.place.position[0], z - self.place.position[2]];
        let (mut low, mut high) = (f64::NEG_INFINITY, f64::INFINITY);
        for side in 0..3 {
            let axis = |row: usize| self.place.rotation[row][side];
            let start = axis(0) * from[0] + axis(2) * from[1];
            let way = axis(1);
            if way.abs() < 1e-6 {
                if start.abs() > self.half[side] {
                    return None;
                }
                continue;
            }
            let ends = [-1., 1.].map(|end| (end * self.half[side] - start) / way);
            low = low.max(ends[0].min(ends[1]));
            high = high.min(ends[0].max(ends[1]));
        }
        (low < high).then(|| [low, high].map(|y| y + self.place.position[1]))
    }
}

pub(super) struct Store {
    pub(super) file: PathBuf,
    pub(super) document: SettingsBytecode,
    pub(super) children: Vec<Vec<usize>>,
    /// The parts, in the order of their rows.
    pub(super) parts: Vec<Part>,
}

/// Something to copy or to move: where its pivot is, the box around it and how
/// far what it stands on reaches from its middle.
pub(super) struct Model {
    pub(super) pivot: LinkCFrame,
    pub(super) bounds: Bounds,
    pub(super) foot: f64,
}

fn vector(instance: &SettingsBytecodeInstance, name: &str) -> Option<[f64; 3]> {
    json_numbers(instance.properties.get(name)?, "Vector3", ["x", "y", "z"])
}

impl Store {
    pub(super) fn open(service: &str) -> Result<Self> {
        let (file, document, _, _) = resolve_bytecode_read_input(None, Some(service), None)?;
        drop(document);
        let document = SettingsBytecode::read_file(&file)?;
        let database = rbx_reflection_database::get()?;
        let parts = (document.instances.iter().enumerate())
            .filter(|(_, instance)| {
                instance.class_name != "Terrain"
                    && rbx_reflection_class_is_a(database, &instance.class_name, "BasePart")
            })
            .map(|(row, instance)| part(database, row, instance))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            children: settings_children_by_parent(&document),
            file,
            document,
            parts,
        })
    }

    pub(super) fn find(&self, path: &str) -> Result<usize> {
        Target::path(path).find(&self.document, &self.file)
    }

    pub(super) fn path(&self, row: usize) -> String {
        path_text(&self.document, row)
    }

    pub(super) fn children(&self, row: usize) -> &[usize] {
        &self.children[row]
    }

    /// Forgets the parts of what stands at these rows and below them.
    pub(super) fn leave_out(&mut self, rows: &[usize]) {
        let below = rows.iter().flat_map(|row| self.rows_below(*row));
        let below = below.collect::<HashSet<_>>();
        self.parts.retain(|part| !below.contains(&part.row));
    }

    fn rows_below(&self, row: usize) -> Vec<usize> {
        let mut rows = vec![row];
        let mut next = 0;
        while let Some(row) = rows.get(next) {
            rows.extend(&self.children[*row]);
            next += 1;
        }
        rows
    }

    fn parts_below(&self, row: usize) -> Vec<&Part> {
        let mut rows = self.rows_below(row);
        rows.sort_unstable();
        let parts = self.parts.iter();
        parts
            .filter(|part| rows.binary_search(&part.row).is_ok())
            .collect()
    }

    pub(super) fn model(&self, row: usize) -> Result<Model> {
        let path = self.path(row);
        let parts = self.parts_below(row);
        let bounds = Bounds::around(&parts).with_context(|| format!("{path} holds no part"))?;
        let place = container_place(&self.document, &self.rows_below(row))?;
        let pivot = place.and_then(|place| LinkCFrame::from_json(&place.pivot));
        let middle = bounds.middle();
        let feet = parts
            .iter()
            .map(|part| part.bounds())
            .filter(|own| own.low[1] < bounds.low[1] + 1.);
        let foot = feet
            .flat_map(|own| [0, 2].map(|i| (own.high[i] - middle[i]).max(middle[i] - own.low[i])))
            .fold(0., f64::max);
        Ok(Model {
            pivot: pivot.with_context(|| format!("{path} has no place"))?,
            bounds,
            foot,
        })
    }

    pub(super) fn of_class<'a>(&'a self, class: &'a str) -> impl Iterator<Item = usize> + 'a {
        let instances = self.document.instances.iter().enumerate();
        instances
            .filter(move |(_, own)| own.class_name == class)
            .map(|(row, _)| row)
    }

    /// The things of the world, loose parts and the outermost models that are
    /// no whole place, and the number of the thing each part belongs to.
    pub(super) fn things(&self) -> (Vec<Thing>, Vec<usize>) {
        let mut around: Vec<Option<Thing>> = vec![None; self.document.instances.len()];
        for part in &self.parts {
            let bounds = part.bounds();
            let mut next = Some(part.row);
            while let Some(row) = next {
                let seen = part.color.is_some();
                let thing = around[row].get_or_insert(Thing { row, bounds, seen });
                thing.bounds = thing.bounds.with(&bounds);
                thing.seen |= seen;
                next = self.document.instances[row].parent_index;
            }
        }
        let mut things = Vec::new();
        let mut of_row = vec![0; around.len()];
        let mut open = self.children.first().cloned().unwrap_or_default();
        while let Some(row) = open.pop() {
            let Some(thing) = around[row] else { continue };
            let class = self.document.instances[row].class_name.as_str();
            let Bounds { low, high } = thing.bounds;
            let wide = (0..3).any(|i| high[i] - low[i] > ONE_THING);
            if class == "Folder" || class == "Model" && wide {
                open.extend(&self.children[row]);
            } else {
                let rows = self.rows_below(row);
                rows.into_iter().for_each(|row| of_row[row] = things.len());
                things.push(thing);
            }
        }
        let of_parts = self.parts.iter().map(|part| of_row[part.row]);
        let of_parts = of_parts.collect();
        (things, of_parts)
    }
}

fn part(
    database: &ReflectionDatabase<'_>,
    row: usize,
    instance: &SettingsBytecodeInstance,
) -> Result<Part> {
    let value = |name: &str| instance.properties.get(name);
    let size = vector(instance, "Size").unwrap_or([4., 1.2, 2.]);
    let clear = value("Transparency").and_then(Value::as_f64).unwrap_or(0.);
    let color = value("Color").and_then(|color| json_numbers(color, "Color3", ["r", "g", "b"]));
    let shape = value("Shape").and_then(|shape| shape.get("name").or(Some(shape))?.as_str());
    let block = rbx_reflection_class_is_a(database, &instance.class_name, "FormFactorPart")
        && shape.is_none_or(|shape| shape == "Block");
    Ok(Part {
        row,
        place: instance_link_cframe(instance)?.unwrap_or(LinkCFrame::IDENTITY),
        half: size.map(|side| side / 2.),
        block,
        solid: value("CanCollide") != Some(&Value::Bool(false)),
        color: (clear < 0.95).then(|| {
            let color = color.unwrap_or([0.64, 0.64, 0.65]);
            color.map(|share| (share * 255.) as u8)
        }),
    })
}
