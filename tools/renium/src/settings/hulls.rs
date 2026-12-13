//! The v14 layout for CSGPHS 6/7 collision data. Each piece repeats a
//! transform, xyz words and triangle indices. Keep one transform and three
//! streams so zstd can match the topology independently of the coordinates.
//! Anything outside this layout can still use the v13 word encoding.

use super::{BytecodeReader, Result, unzigzag_i64, write_var_u64, zigzag_i64};

/// The file header is 50 or 51 bytes. Everything after it is word aligned.
fn prefix_len(len: usize) -> usize {
    48 + len % 4
}

pub(super) fn pack(bytes: &[u8]) -> Option<Vec<u8>> {
    let (prefix, mut rest) = bytes.split_at_checked(prefix_len(bytes.len()))?;
    let transform = rest.get(..40)?;
    let (mut faces, mut codes, mut bits) = (Vec::new(), Vec::new(), Vec::new());
    let mut seen = [(0u32, 0u32); 2048];
    let mut last = [0u32; 3];
    let (mut anchor, mut edge) = (0, 0);
    while !rest.is_empty() {
        let (info, tail) = rest.strip_prefix(transform)?.split_at_checked(8)?;
        let &[lo, hi, 0, 0, 4, 0, 0, 0] = info else {
            return None;
        };
        let coordinates = usize::from(u16::from_le_bytes([lo, hi]));
        let (vertices, tail) = tail.split_at_checked(coordinates * 4)?;
        let (count, tail) = tail.split_at_checked(4)?;
        let &[lo, hi, 0, 0] = count else { return None };
        let indices = usize::from(u16::from_le_bytes([lo, hi]));
        if !coordinates.is_multiple_of(3) || !indices.is_multiple_of(3) {
            return None;
        }
        let (triangles, tail) = tail.split_at_checked(indices * 4)?;
        rest = tail;
        faces.extend_from_slice(&info[..2]);
        faces.extend_from_slice(&count[..2]);

        // A triangle fan continues with (anchor, previous end, new end).
        // Zero escapes to three deltas, also covering degenerate triangles.
        for tri in triangles.as_chunks::<12>().0 {
            let &[a, 0, 0, 0, b, 0, 0, 0, c, 0, 0, 0] = tri else {
                return None;
            };
            let delta = c.wrapping_sub(b);
            if a == anchor && b == edge && delta != 0 {
                faces.push(delta);
            } else {
                faces.extend_from_slice(&[0, a.wrapping_sub(anchor), b.wrapping_sub(a), delta]);
            }
            (anchor, edge) = (a, c);
        }

        // Codes 1..=250 copy an earlier word. The others give the byte count
        // of a signed delta from the same axis. Operate on bits throughout.
        for (i, &word) in vertices.as_chunks::<4>().0.iter().enumerate() {
            let value = u32::from_le_bytes(word);
            let slot = (value.wrapping_mul(2_654_435_761) >> 21) as usize;
            let pos = codes.len() as u32 + 1;
            let (prev, at) = std::mem::replace(&mut seen[slot], (value, pos));
            let base = std::mem::replace(&mut last[i % 3], value);
            if at != 0 && value == prev && pos - at <= 250 {
                codes.push((pos - at) as u8);
            } else {
                let delta = value.wrapping_sub(base) as i32;
                let x = zigzag_i64(i64::from(delta)) as u32;
                let n = 4 - x.leading_zeros() as usize / 8;
                codes.push(251 + n as u8);
                bits.extend_from_slice(&x.to_le_bytes()[..n]);
            }
        }
    }
    let mut packed = Vec::with_capacity(prefix.len() + 50 + faces.len() + codes.len() + bits.len());
    packed.extend_from_slice(prefix);
    packed.extend_from_slice(transform);
    for stream in [faces, codes] {
        write_var_u64(&mut packed, stream.len() as u64).ok()?;
        packed.extend_from_slice(&stream);
    }
    packed.extend_from_slice(&bits);
    (packed.len() + 1 < bytes.len()).then_some(packed)
}

pub(super) fn unpack(reader: &mut BytecodeReader<'_>, len: usize) -> Result<Vec<u8>> {
    let prefix = reader.read_bytes(prefix_len(len))?;
    let transform = reader.read_bytes(40)?;
    let size = reader.read_len("triangle bytes")?;
    let mut faces = BytecodeReader::new(reader.read_bytes(size)?);
    let count = reader.read_len("coordinate count")?;
    let mut codes = BytecodeReader::new(reader.read_bytes(count)?);
    let mut bytes = Vec::with_capacity(len);
    bytes.extend_from_slice(prefix);
    let mut history = [0u32; 256];
    let (mut anchor, mut edge) = (0u8, 0u8);
    while bytes.len() < len {
        let coordinates = usize::from(u16::from_le_bytes(faces.read_bytes(2)?.try_into()?));
        let indices = usize::from(u16::from_le_bytes(faces.read_bytes(2)?.try_into()?));
        anyhow::ensure!(
            bytes.len() + 52 + 4 * (coordinates + indices) <= len
                && coordinates.is_multiple_of(3)
                && indices.is_multiple_of(3),
            "Invalid collision hull counts"
        );
        bytes.extend_from_slice(transform);
        bytes.extend_from_slice(&(coordinates as u32).to_le_bytes());
        bytes.extend_from_slice(&4u32.to_le_bytes());
        let start = codes.position();
        for (offset, &code) in codes.read_bytes(coordinates)?.iter().enumerate() {
            let i = start + offset;
            let value = if code < 251 {
                history[i.wrapping_sub(code as usize) & 255]
            } else {
                let n = (code - 251) as usize;
                let mut raw = [0; 4];
                raw[..n].copy_from_slice(reader.read_bytes(n)?);
                let delta = unzigzag_i64(u64::from(u32::from_le_bytes(raw)));
                history[i.wrapping_sub(3) & 255].wrapping_add(delta as u32)
            };
            history[i & 255] = value;
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&(indices as u32).to_le_bytes());
        for _ in 0..indices / 3 {
            let mut delta = faces.read_u8()?;
            if delta == 0 {
                anchor = anchor.wrapping_add(faces.read_u8()?);
                edge = anchor.wrapping_add(faces.read_u8()?);
                delta = faces.read_u8()?;
            }
            let b = edge;
            edge = edge.wrapping_add(delta);
            bytes.extend_from_slice(&[anchor, 0, 0, 0, b, 0, 0, 0, edge, 0, 0, 0]);
        }
    }
    faces.finish()?;
    codes.finish()?;
    anyhow::ensure!(bytes.len() == len, "Invalid collision hull length");
    Ok(bytes)
}
