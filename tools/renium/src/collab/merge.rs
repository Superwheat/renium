//! What two versions of a file made apart from each other end as.
use std::collections::HashSet;
use std::path::Path;

use super::document::{self, Base, Content, MergeLabels};
use crate::project::version_control::{VcMergeConflict, VcResolve, merge_store_bytes};
use crate::snapshot::export::is_store_path;

pub(crate) struct Merged {
    pub(crate) content: Option<Content>,
    /// What the room's version won, in words; the other one goes to the
    /// history.
    pub(crate) overruled: Vec<String>,
}

/// Where both sides gave one value, the one everybody has stands.
#[derive(Default)]
struct RoomFirst {
    overruled: Vec<String>,
}

impl VcResolve for RoomFirst {
    fn resolve(&mut self, conflict: &VcMergeConflict) -> Option<bool> {
        if conflict.decidable {
            let words = conflict.words();
            // The merge by rows may give way to one of the whole stores.
            if !self.overruled.contains(&words) {
                self.overruled.push(words);
            }
        }
        conflict.decidable.then_some(false)
    }
}

/// A base that was made up can have a line twice, of which each side takes away
/// another one.
fn keeps_shared_lines(merged: &str, ours: &str, room: &str) -> bool {
    let merged = merged.lines().collect::<HashSet<_>>();
    let ours = ours.lines().collect::<HashSet<_>>();
    (room.lines()).all(|line| merged.contains(line) || !ours.contains(line))
}

/// Merges `mine` and `theirs`, which is what the room holds. `base` is what
/// both were made from, `None` where nobody knows it. A change outlives a
/// deletion that did not know of it.
pub(crate) fn merge(
    path: &Path,
    base: Option<&Option<Content>>,
    mine: Option<&Content>,
    theirs: Option<&Content>,
    labels: &MergeLabels<'_>,
) -> Merged {
    let done = |content: Option<&Content>| Merged {
        content: content.cloned(),
        overruled: Vec::new(),
    };
    let unchanged = |side| base.is_some_and(|base| base.as_ref() == side);
    if mine == theirs || unchanged(mine) {
        return done(theirs);
    }
    if unchanged(theirs) {
        return done(mine);
    }
    let (Some(ours), Some(room)) = (mine, theirs) else {
        return done(mine.or(theirs));
    };
    let base = base.and_then(Option::as_ref);
    if let (Content::Text(ours), Content::Text(room)) = (ours, room) {
        let ours = &document::with_line_endings_of(ours.clone(), room);
        let merged = match base {
            Some(Content::Text(base)) => {
                let base = document::with_line_endings_of(base.clone(), room);
                let merged = document::merge_lines(&base, ours, room, labels);
                match labels.base == Base::Common || keeps_shared_lines(&merged, ours, room) {
                    true => merged,
                    false => document::merge_unrelated(ours, room, labels),
                }
            }
            _ => document::merge_unrelated(ours, room, labels),
        };
        return done(Some(&Content::Text(merged)));
    }
    if is_store_path(path)
        && let Some(base) = base
    {
        let mut resolver = RoomFirst::default();
        let merged = merge_store_bytes(&base.bytes(), &ours.bytes(), &room.bytes(), &mut resolver);
        if let Ok(Ok(bytes)) = merged {
            return Merged {
                content: Some(Content::from_bytes(path, bytes)),
                overruled: resolver.overruled,
            };
        }
    }
    Merged {
        content: theirs.cloned(),
        overruled: vec!["both changed the whole file".to_string()],
    }
}
