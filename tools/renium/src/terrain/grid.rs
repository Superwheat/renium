//! The voxels of `Terrain.SmoothGrid`: cells of 4 studs in chunks of 32 a side.
//! A run of equal cells is a tag, the occupancy where it is not full and how
//! often the cell repeats; a cell that holds both ground and water has its
//! water level after a repeat of zero.

use std::collections::BTreeMap;

pub(super) const SIDE: usize = 32;
const CELLS: usize = SIDE * SIDE * SIDE;
pub(super) const CHUNK_STUDS: f32 = SIDE as f32 * STUDS;
pub(super) const STUDS: f32 = 4.;
const WATER: u8 = 1;

/// The names of the terrain materials by their number in a cell.
pub(super) const MATERIALS: [&str; 23] = [
    "Air",
    "Water",
    "Grass",
    "Slate",
    "Concrete",
    "Brick",
    "Sand",
    "WoodPlanks",
    "Rock",
    "Glacier",
    "Snow",
    "Sandstone",
    "Mud",
    "Basalt",
    "Ground",
    "CrackedLava",
    "Asphalt",
    "Cobblestone",
    "Ice",
    "LeafyGrass",
    "Salt",
    "Limestone",
    "Pavement",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Cell {
    pub(super) material: u8,
    /// How full of `material` it is, up to 255.
    pub(super) solid: u8,
    pub(super) water: u8,
}

impl Cell {
    fn read(bytes: &mut std::slice::Iter<u8>) -> (Self, usize) {
        let mut next = || bytes.next().copied().unwrap_or_default();
        let tag = next();
        let full = match tag & 64 {
            0 => 255,
            _ => next().saturating_add(1),
        };
        let (repeat, water) = match tag & 128 {
            0 => (0, 0),
            _ => match next() {
                0 => (0, next()),
                repeat => (usize::from(repeat), 0),
            },
        };
        let cell = match tag & 63 {
            0 => Self::default(),
            WATER => Self {
                water: full,
                ..Self::default()
            },
            material => Self {
                material,
                solid: full,
                water,
            },
        };
        (cell, 1 + repeat)
    }

    fn write(self, count: usize, out: &mut Vec<u8>) {
        let (tag, full) = match self {
            Self {
                solid: 0, water: 0, ..
            } => (0, 255),
            Self {
                solid: 0, water, ..
            } => (WATER, water),
            Self {
                material, solid, ..
            } => (material, solid),
        };
        let both = self.solid > 0 && self.solid < 255 && self.water > 0;
        let partial = if full < 255 { 64 } else { 0 };
        let more = if count > 1 || both { 128 } else { 0 };
        out.push(tag | partial | more);
        if full < 255 {
            out.push(full - 1);
        }
        if both {
            out.extend([0, self.water]);
        } else if count > 1 {
            out.push((count - 1) as u8);
        }
    }
}

pub(super) fn index(x: usize, y: usize, z: usize) -> usize {
    (y * SIDE + z) * SIDE + x
}

pub(super) fn air() -> Vec<Cell> {
    vec![Cell::default(); CELLS]
}

pub(super) fn decode(raw: &[u8]) -> Vec<Cell> {
    let mut cells = Vec::with_capacity(CELLS);
    let mut bytes = raw.iter();
    while cells.len() < CELLS {
        let (cell, count) = Cell::read(&mut bytes);
        cells.resize(cells.len() + count, cell);
    }
    cells
}

/// The one cell a chunk is made of, where it is.
pub(super) fn uniform(raw: &[u8]) -> Option<Cell> {
    let mut bytes = raw.iter();
    let (first, _) = Cell::read(&mut bytes);
    while bytes.len() > 0 {
        if Cell::read(&mut bytes).0 != first {
            return None;
        }
    }
    Some(first)
}

/// The chunk as Studio writes it, `None` where it is all air.
pub(super) fn encode(cells: &[Cell]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for run in cells.chunk_by(|a, b| a == b) {
        let both = run[0].solid > 0 && run[0].solid < 255 && run[0].water > 0;
        for part in run.chunks(if both { 1 } else { 256 }) {
            run[0].write(part.len(), &mut out);
        }
    }
    cells
        .iter()
        .any(|cell| cell.solid > 0 || cell.water > 0)
        .then_some(out)
}

/// The value of `SmoothGrid` with these chunks.
pub(super) fn join<'a>(chunks: &BTreeMap<[i32; 3], std::borrow::Cow<'a, [u8]>>) -> Vec<u8> {
    let mut out = vec![1, 5];
    let mut before = [0i32; 3];
    for (at, raw) in chunks {
        let delta: [[u8; 4]; 3] =
            std::array::from_fn(|axis| (at[axis] - before[axis]).to_be_bytes());
        for byte in 0..4 {
            out.extend(delta.map(|number| number[byte]));
        }
        out.extend_from_slice(raw);
        before = *at;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::native_roots::smooth_grid_chunks;

    #[test]
    fn a_chunk_is_written_as_studio_writes_it() {
        let cell = |material, solid, water| Cell {
            material,
            solid,
            water,
        };
        let mut cells = air();
        cells[..8].copy_from_slice(&[
            cell(2, 255, 0),
            cell(2, 127, 0),
            cell(0, 0, 255),
            cell(0, 0, 127),
            cell(8, 127, 255),
            cell(8, 127, 127),
            cell(8, 63, 191),
            cell(8, 255, 0),
        ]);
        let raw = encode(&cells).unwrap();
        assert_eq!(
            raw[..21],
            [
                2, 66, 126, 1, 65, 126, 200, 126, 0, 255, 200, 126, 0, 127, 200, 62, 0, 191, 8,
                128, 255
            ]
        );
        assert_eq!(decode(&raw), cells);
        assert_eq!((uniform(&raw), encode(&air())), (None, None));
        let full = vec![cell(8, 255, 0); CELLS];
        assert_eq!(uniform(&encode(&full).unwrap()), Some(full[0]));

        let chunks = [[-1, 0, 3], [-1, 1, -2], [4, 0, 0]].map(|at| (at, raw.clone().into()));
        let joined = join(&chunks.clone().into());
        assert!(joined.starts_with(&[1, 5]));
        let read = smooth_grid_chunks(&joined).unwrap();
        assert!(read.iter().map(|(at, raw)| (*at, (*raw).into())).eq(chunks));
    }
}
