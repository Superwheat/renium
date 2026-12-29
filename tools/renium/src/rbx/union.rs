//! The triangles that Studio keeps in a union.
use crate::system::vector::{Vector, plus};

const NOISE: [u8; 31] = [
    86, 46, 110, 88, 49, 32, 48, 4, 52, 105, 12, 119, 12, 1, 94, 0, 26, 96, 55, 105, 29, 82, 43, 7,
    79, 36, 89, 101, 83, 4, 122,
];
/// What is before the corners in the older two forms: a hash.
const HASH: usize = 32;
const CORNER: usize = 84;

/// The corners and faces of a union, and the color of its corners from 0 to 255.
pub(crate) struct Union {
    pub(crate) corners: Vec<Vector>,
    pub(crate) faces: Vec<[u32; 3]>,
    pub(crate) color: Vector,
}

/// Reads one number after the other, each where the one before it ends.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn short(&mut self) -> Option<usize> {
        let bytes = self.take(2)?.try_into().ok()?;
        Some(usize::from(u16::from_le_bytes(bytes)))
    }

    fn long(&mut self) -> Option<usize> {
        let bytes = self.take(4)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes) as usize)
    }

    fn count(&mut self) -> Option<usize> {
        let bytes = self.take(8)?.try_into().ok()?;
        usize::try_from(u64::from_le_bytes(bytes)).ok()
    }

    fn longs(&mut self, count: usize) -> Option<Vec<u32>> {
        let words = self.take(count.checked_mul(4)?)?.chunks_exact(4);
        Some(
            words
                .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
                .collect(),
        )
    }
}

fn point(bytes: &[u8]) -> Option<Vector> {
    let at = Reader(bytes).longs(3)?;
    Some([0, 1, 2].map(|axis| f64::from(f32::from_bits(at[axis]))))
}

fn mean(colors: impl ExactSizeIterator<Item = [u8; 3]>) -> Vector {
    let count = colors.len().max(1) as f64;
    colors.fold([0.; 3], |sum, color| {
        [0, 1, 2].map(|part| sum[part] + f64::from(color[part]) / count)
    })
}

/// Each index as its distance to the one before, in one byte or in three.
fn indices(data: &[u8], count: usize) -> Option<Vec<u32>> {
    if count > data.len() {
        return None;
    }
    let (mut data, mut index) = (Reader(data), 0_u32);
    (0..count)
        .map(|_| {
            let first = data.take(1)?[0];
            let step = match first {
                0..64 => i32::from(first),
                64..128 => i32::from(first) - 128,
                _ => {
                    let rest = data.take(2)?;
                    i32::from_le_bytes([rest[1], rest[0], first - 128, 0])
                }
            };
            index = index.wrapping_add_signed(step) & 0x007F_FFFF;
            Some(index)
        })
        .collect()
}

/// Lists of points, directions, places in a picture and colors, and then for each
/// of them which one a corner of a face has.
fn solid(data: &[u8]) -> Option<Union> {
    let mut data = Reader(data);
    if data.take(14)?[..2] != [3, 1] || data.take(9)? != b"SolidMesh" || data.long()? != 0 {
        return None;
    }
    let mut lists = [12, 12, 8, 12].map(|size| {
        let count = data.count()?;
        Some(data.take(count.checked_mul(size)?)?.chunks_exact(size))
    });
    let corners = lists[0].take()?.map(point).collect::<Option<Vec<_>>>()?;
    let colors = lists[3].take()?.map(point).collect::<Option<Vec<_>>>()?;
    let count = data.count()?;
    let own = indices(data.0, count)?;
    let color = colors.iter().fold([0.; 3], |sum, color| {
        plus(sum, *color, 255. / colors.len() as f64)
    });
    faces(corners, &own, color)
}

fn faces(corners: Vec<Vector>, indices: &[u32], color: Vector) -> Option<Union> {
    let faces = indices
        .chunks_exact(3)
        .map(|face| [face[0], face[1], face[2]]);
    let faces = faces.collect::<Vec<_>>();
    let known = |face: &[u32; 3]| face.iter().all(|at| (*at as usize) < corners.len());
    (!faces.is_empty() && faces.iter().all(known)).then_some(Union {
        corners,
        faces,
        color,
    })
}

/// Reads the `SolidMeshHolder` of a union or, in older files, its `MeshData`.
/// Gives nothing where Studio keeps it in a form that is not known here.
pub(crate) fn read(data: &[u8]) -> Option<Union> {
    if let Some(union) = solid(data) {
        return Some(union);
    }
    let clear = |(index, byte): (usize, &u8)| byte ^ NOISE[index % NOISE.len()];
    let start = data.iter().enumerate().take(10).map(clear);
    let version = match start.collect::<Vec<_>>().as_slice() {
        [b'C', b'S', b'G', b'M', b'D', b'L', version, 0, 0, 0] => *version,
        _ => return None,
    };
    let (corners, color, indices, ends);
    if version == 5 {
        let mut data = Reader(&data[10..]);
        let count = data.short()?;
        corners =
            (data.take(count * 12)?.chunks_exact(12).map(point)).collect::<Option<Vec<_>>>()?;
        let skip = |data: &mut Reader| {
            data.short()?;
            let length = data.long()?;
            data.take(length).map(drop)
        };
        skip(&mut data)?;
        let count = data.short()?;
        let colors = data.take(count * 4)?.chunks_exact(4);
        color = mean(colors.map(|color| [color[0], color[1], color[2]]));
        for size in [1, 8] {
            let count = data.short()?;
            data.take(count * size)?;
        }
        skip(&mut data)?;
        let (count, length) = (data.long()?, data.long()?);
        indices = self::indices(data.take(length)?, count)?;
        let count = data.take(1)?[0];
        ends = data.longs(count.into())?;
    } else if version == 2 || version == 4 {
        let data = data.iter().enumerate().map(clear).collect::<Vec<_>>();
        let mut data = Reader(data.get(10 + HASH..)?);
        let count = data.long()?;
        if data.long()? != CORNER {
            return None;
        }
        let bytes = data.take(count.checked_mul(CORNER)?)?.chunks_exact(CORNER);
        corners = bytes.clone().map(point).collect::<Option<Vec<_>>>()?;
        color = mean(bytes.map(|corner| [corner[24], corner[25], corner[26]]));
        let count = data.long()?;
        indices = data.longs(count)?;
        let count = data.long().unwrap_or(0);
        ends = data.longs(count).unwrap_or_default();
    } else {
        return None;
    }
    // Simpler forms of the same shape for far away follow the first one.
    let own = match ends.as_slice() {
        [start, end, ..] => indices.get(*start as usize..*end as usize)?,
        _ => &indices,
    };
    faces(corners, own, color)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // The first face and two more, for far away.
    const STEPS: [u8; 13] = [0, 2, 127, 128, 1, 43, 255, 254, 214, 127, 126, 1, 1];

    fn start(version: u8) -> Vec<u8> {
        let clear = [b'C', b'S', b'G', b'M', b'D', b'L', version, 0, 0, 0];
        clear
            .iter()
            .zip(NOISE)
            .map(|(one, two)| one ^ two)
            .collect()
    }

    fn corners(data: &mut Vec<u8>, rest: &[u8]) {
        for at in [[0_f32, 0., 0.], [1., 0., 0.], [0., 2., 0.], [0., 0., 3.]] {
            data.extend(at.iter().flat_map(|axis| axis.to_le_bytes()));
            data.extend(rest);
        }
    }

    /// Four corners in one color and one face of them.
    pub(crate) fn small() -> Vec<u8> {
        let mut data = start(5);
        data.extend(4_u16.to_le_bytes());
        corners(&mut data, &[]);
        data.extend([4, 0, 24, 0, 0, 0]);
        data.extend([0; 24]);
        data.extend([4, 0]);
        data.extend([200, 100, 0, 255].repeat(4));
        data.extend([0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        data.extend(9_u32.to_le_bytes());
        data.extend((STEPS.len() as u32).to_le_bytes());
        data.extend(STEPS);
        data.push(3);
        data.extend([0_u32, 3, 9].iter().flat_map(|end| end.to_le_bytes()));
        data
    }

    #[test]
    fn a_solid_mesh_is_read() {
        let mut data = vec![3, 1];
        data.extend([0; 12]);
        data.extend(b"SolidMesh");
        data.extend([0; 4]);
        data.extend(4_u64.to_le_bytes());
        corners(&mut data, &[]);
        data.extend([0; 16]);
        data.extend(2_u64.to_le_bytes());
        for color in [[1_f32, 0., 0.2], [0., 0., 0.2]] {
            data.extend(color.iter().flat_map(|part| part.to_le_bytes()));
        }
        data.extend(6_u64.to_le_bytes());
        data.extend([0, 1, 1, 127, 2, 126]);
        let short = data.len() - 1;
        data.extend([0; 24]);
        let union = read(&data).unwrap();
        assert_eq!(union.corners[1], [1., 0., 0.]);
        assert_eq!(union.faces, [[0, 1, 2], [1, 3, 1]]);
        let [red, green, blue] = union.color.map(f64::round);
        assert_eq!([red, green, blue], [128., 0., 51.]);
        assert!(read(&data[..short]).is_none());
    }

    #[test]
    fn a_compressed_union_is_read() {
        let data = small();
        let union = read(&data).unwrap();
        assert_eq!(union.corners[3], [0., 0., 3.]);
        assert_eq!(union.faces, [[0, 2, 1]]);
        assert_eq!(union.color, [200., 100., 0.]);
        assert_eq!(indices(&STEPS, 5).unwrap(), [0, 2, 1, 300, 2]);
        assert!(read(&data[..data.len() - 14]).is_none());
    }

    #[test]
    fn an_older_union_is_read() {
        for version in [2, 4] {
            let mut data = start(version);
            let mut rest = vec![0; HASH];
            rest.extend(4_u32.to_le_bytes());
            rest.extend((CORNER as u32).to_le_bytes());
            let mut more = [0; CORNER - 12];
            more[12..15].copy_from_slice(&[10, 20, 30]);
            corners(&mut rest, &more);
            rest.extend([3_u32, 1, 2, 3].iter().flat_map(|at| at.to_le_bytes()));
            data.extend(
                rest.iter()
                    .enumerate()
                    .map(|(index, byte)| byte ^ NOISE[(index + 10) % NOISE.len()]),
            );
            let union = read(&data).unwrap();
            assert_eq!(union.corners[2], [0., 2., 0.]);
            assert_eq!(union.faces, [[1, 2, 3]]);
            assert!((union.color[1] - 20.).abs() < 1e-9);
        }
        assert!(read(&start(6)).is_none());
        assert!(read(b"CSG").is_none());
    }
}
