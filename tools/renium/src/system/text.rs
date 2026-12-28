pub(crate) fn normalized_source_bytes(bytes: &[u8]) -> impl Iterator<Item = u8> + '_ {
    let mut index = 0;
    std::iter::from_fn(move || {
        let byte = *bytes.get(index)?;
        if byte == b'\r' {
            index += usize::from(bytes.get(index + 1) == Some(&b'\n'));
        }
        index += 1;
        Some(if byte == b'\r' { b'\n' } else { byte })
    })
}

/// Whether the lines of `bytes` end in more than one way.
pub(crate) fn has_mixed_line_ends(bytes: &[u8]) -> bool {
    bytes.contains(&b'\r') && {
        let count = |end: u8| bytes.iter().filter(|byte| **byte == end).count();
        let pairs = bytes.windows(2).filter(|pair| pair == b"\r\n").count();
        [count(b'\r'), count(b'\n')] != [pairs; 2]
    }
}

/// The first few of a list, and how many more it holds.
pub(crate) fn few(items: &[String]) -> String {
    const NAMED: usize = 4;
    match items.len().saturating_sub(NAMED) {
        0 => items.join(", "),
        more => format!("{} and {more} more", items[..NAMED].join(", ")),
    }
}
