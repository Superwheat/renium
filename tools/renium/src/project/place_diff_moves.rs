//! Pairs what one place holds under another name or parent than the other. A
//! place file and the files of a project name an instance by its place alone.
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use super::*;

/// How many pairs of instances that differ are weighed against each other.
const MOST_WEIGHED: usize = 2_500;
/// How many instances that hold the same are looked at for one.
const MOST_ALIKE: usize = 50;

struct Side<'a> {
    document: &'a SettingsBytecode,
    children: Vec<Vec<usize>>,
    /// The rows the other place lacks, and those of them without a pair yet.
    lacking: Vec<bool>,
    alone: Vec<bool>,
    /// What each of those holds, without its name.
    own: Vec<u64>,
    /// The same with everything under it.
    whole: Vec<u64>,
}

impl<'a> Side<'a> {
    fn of(document: &'a SettingsBytecode, other: &SettingsBytecode) -> Self {
        let other = (other.instances.iter())
            .map(|instance| instance.settings_id.as_str())
            .collect::<AHashSet<_>>();
        let alone = |instance: &SettingsBytecodeInstance| {
            instance.parent_index.is_some() && !other.contains(instance.settings_id.as_str())
        };
        let alone = document.instances.iter().map(alone).collect::<Vec<_>>();
        let own = (document.instances.par_iter().zip(&alone))
            .map(|(instance, alone)| if *alone { held(instance) } else { 0 })
            .collect::<Vec<_>>();
        Self {
            document,
            children: settings_children_by_parent(document),
            lacking: alone.clone(),
            alone,
            whole: own.clone(),
            own,
        }
    }

    fn add_what_is_inside(&mut self) {
        for row in (0..self.alone.len()).rev().filter(|row| self.alone[*row]) {
            let mut inside = (self.children[row].iter())
                .filter(|child| self.alone[**child])
                .map(|child| (&self.document.instances[*child].name, self.whole[*child]))
                .collect::<Vec<_>>();
            if inside.is_empty() {
                continue;
            }
            inside.sort_unstable();
            let mut hash = DefaultHasher::new();
            (self.own[row], inside).hash(&mut hash);
            self.whole[row] = hash.finish();
        }
    }

    fn instance(&self, row: usize) -> &'a SettingsBytecodeInstance {
        &self.document.instances[row]
    }

    /// The rows without a pair whose parent has one, but for scripts, which
    /// `pair_moved_scripts` weighs by their texts.
    fn roots(&self) -> Vec<usize> {
        let parent = |row: usize| self.instance(row).parent_index;
        (0..self.alone.len())
            .filter(|row| self.alone[*row] && parent(*row).is_none_or(|at| !self.alone[at]))
            .filter(|row| !is_lua_source_class(&self.instance(*row).class_name))
            .collect()
    }

    /// What everything under a row holds, each with its name, and how much it
    /// is.
    fn inside(&self, row: usize) -> Inside<'a> {
        let mut inside = AHashMap::<_, usize>::new();
        let mut open = self.children[row].clone();
        while let Some(row) = open.pop() {
            if self.lacking[row] {
                *(inside.entry((self.instance(row).name.as_str(), self.own[row]))).or_default() +=
                    1;
                open.extend(&self.children[row]);
            }
        }
        let count = inside.values().sum();
        (inside, count)
    }
}

type Inside<'a> = (AHashMap<(&'a str, u64), usize>, usize);

/// What an instance holds, but for its name and what it refers to.
fn held(instance: &SettingsBytecodeInstance) -> u64 {
    let mut hash = DefaultHasher::new();
    instance.class_name.hash(&mut hash);
    for fields in [&instance.properties, &instance.attributes] {
        let mut fields = (fields.iter())
            .filter(|(_, value)| !reconciliation_value_contains_reference(value))
            .map(|(name, value)| (name, value.to_string()))
            .collect::<Vec<_>>();
        fields.sort_unstable();
        fields.hash(&mut hash);
    }
    hash.finish()
}

struct Moves<'a> {
    sides: [Side<'a>; 2],
    /// The row of the first each row of the second is.
    pairs: Vec<Option<usize>>,
}

impl Moves<'_> {
    fn id(&self, side: usize, row: usize) -> &str {
        let [first, second] = &self.sides;
        match self.pairs.get(row).copied().flatten() {
            Some(at) if side == 1 => &first.instance(at).settings_id,
            _ if side == 1 => &second.instance(row).settings_id,
            _ => &first.instance(row).settings_id,
        }
    }

    /// How many of its name and its parent an instance of the second kept, or
    /// `None` where it is of another class or kept neither.
    fn kept(&self, [one, other]: [usize; 2]) -> Option<usize> {
        let (before, after) = (self.sides[0].instance(one), self.sides[1].instance(other));
        let parent = |side: usize, at: Option<usize>| at.map(|at| self.id(side, at));
        let named = before.name == after.name;
        let beside = parent(0, before.parent_index) == parent(1, after.parent_index);
        let kept = usize::from(named) + usize::from(beside);
        (before.class_name == after.class_name && kept > 0).then_some(kept)
    }

    /// Pairs two rows and what stands at the same place under them, first what
    /// holds the same there.
    fn pair(&mut self, one: usize, other: usize) {
        let mut open = vec![(one, other)];
        while let Some((one, other)) = open.pop() {
            self.pairs[other] = Some(one);
            self.sides[0].alone[one] = false;
            self.sides[1].alone[other] = false;
            for same in [true, false] {
                let key = |side: &Side, row: usize| {
                    let whole = if same { side.whole[row] } else { 0 };
                    let instance = side.instance(row);
                    (whole, instance.name.clone(), instance.class_name.clone())
                };
                let [first, second] = &self.sides;
                let mut under = AHashMap::<_, VecDeque<usize>>::new();
                for row in first.children[one].iter().filter(|row| first.alone[**row]) {
                    under.entry(key(first, *row)).or_default().push_back(*row);
                }
                let rows = second.children[other].iter().copied();
                let found = rows.filter(|row| second.alone[*row]).filter_map(|row| {
                    let one = under.get_mut(&key(second, row))?.pop_front()?;
                    Some((one, row))
                });
                let found = found.collect::<Vec<_>>();
                for (one, other) in &found {
                    self.sides[0].alone[*one] = false;
                    self.sides[1].alone[*other] = false;
                }
                open.extend(found);
            }
        }
    }

    /// Pairs what holds the same, from the top down.
    fn pair_same(&mut self) {
        let mut same = AHashMap::<u64, VecDeque<usize>>::new();
        let first = &self.sides[0];
        for row in (0..first.alone.len()).filter(|row| first.alone[*row]) {
            same.entry(first.whole[row]).or_default().push_back(row);
        }
        for other in 0..self.pairs.len() {
            if !self.sides[1].alone[other] {
                continue;
            }
            let Some(rows) = same.get_mut(&self.sides[1].whole[other]) else {
                continue;
            };
            while (rows.front()).is_some_and(|row| !self.sides[0].alone[*row]) {
                rows.pop_front();
            }
            let best = (rows.iter().take(MOST_ALIKE))
                .filter(|row| self.sides[0].alone[**row])
                .filter_map(|row| Some((self.kept([*row, other])?, std::cmp::Reverse(*row))))
                .max();
            if let Some((_, std::cmp::Reverse(one))) = best {
                self.pair(one, other);
            }
        }
    }

    /// Pairs what holds mostly the same. False where nothing does.
    fn pair_like(&mut self) -> bool {
        let [gone, new] = self.sides.each_ref().map(Side::roots);
        if gone.is_empty() || gone.len() * new.len() > MOST_WEIGHED {
            return false;
        }
        let with_inside = |side: usize, rows: Vec<usize>| {
            let rows = rows.into_iter();
            let rows = rows.map(|row| (row, self.sides[side].inside(row)));
            rows.collect::<Vec<_>>()
        };
        let (gone, new) = (with_inside(0, gone), with_inside(1, new));
        let mut found = Vec::new();
        for (one, inside) in &gone {
            for (other, there) in &new {
                let (one, other) = (*one, *other);
                if let Some(kept) = self.kept([one, other]) {
                    let likeness = self.likeness([one, other], [inside, there]);
                    if likeness > 0.0 {
                        found.push((likeness + kept as f32, one, other));
                    }
                }
            }
        }
        found.sort_by(|one, other| other.0.total_cmp(&one.0));
        let any = !found.is_empty();
        for (_, one, other) in found {
            if self.sides[0].alone[one] && self.sides[1].alone[other] {
                self.pair(one, other);
            }
        }
        any
    }

    /// The part of two instances and what is under them that is the same, or 0
    /// where they are rather two.
    fn likeness(&self, [one, other]: [usize; 2], [inside, there]: [&Inside; 2]) -> f32 {
        let most = inside.1.max(there.1);
        if inside.1.min(there.1) + 1 < most.div_ceil(2) {
            return 0.0;
        }
        let [first, second] = &self.sides;
        let (before, after) = (first.instance(one), second.instance(other));
        let fields = |instance: &SettingsBytecodeInstance| {
            instance.properties.len() + instance.attributes.len()
        };
        let changed = changed_fields_of(
            Some(&before.class_name),
            &before.properties,
            &after.properties,
            false,
        )
        .len()
            + changed_fields(&before.attributes, &after.attributes, false).len();
        let all = fields(before).max(fields(after)).max(changed).max(1);
        let own = 1.0 - changed as f32 / all as f32;
        if most == 0 {
            return if own >= 0.75 { own } else { 0.0 };
        }
        let same = (inside.0.iter())
            .map(|(key, count)| there.0.get(key).copied().unwrap_or(0).min(*count))
            .sum::<usize>();
        let part = (own + same as f32) / (1 + most) as f32;
        if part >= 0.5 { part } else { 0.0 }
    }
}

/// Gives each instance only `after` holds the identity of the one only
/// `before` holds that it was: of its class, under the same name or parent,
/// with the same values or most of them.
pub(super) fn pair_moved(before: &SettingsBytecode, after: &mut SettingsBytecode) {
    let mut sides = [Side::of(before, after), Side::of(after, before)];
    if sides.iter().any(|side| !side.alone.contains(&true)) {
        return;
    }
    sides.iter_mut().for_each(Side::add_what_is_inside);
    let pairs = vec![None; after.instances.len()];
    let mut moves = Moves { sides, pairs };
    moves.pair_same();
    // A pair opens what is under it.
    for _ in 0..4 {
        if !moves.pair_like() {
            break;
        }
    }
    let ids = (0..moves.pairs.len()).map(|row| moves.id(1, row).to_string());
    let ids = ids.collect();
    take_settings_ids(after, ids);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store of rows, each with its id, name, class and parent, and the
    /// values it has.
    type Rows<'a> = [(&'a str, &'a str, &'a str, usize, &'a str)];

    fn store(rows: &Rows) -> SettingsBytecode {
        let row =
            |(at, (id, name, class, parent, value)): (usize, &(&str, &str, &str, usize, &str))| {
                let parent = (at > 0).then_some(*parent);
                let mut row = SettingsBytecodeInstance::new(
                    (*id).into(),
                    (*name).into(),
                    (*class).into(),
                    parent,
                );
                for (at, value) in value.split_whitespace().enumerate() {
                    row.attributes.insert(format!("Kind{at}"), json!(value));
                }
                row
            };
        SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: rows.iter().enumerate().map(row).collect(),
        }
    }

    /// The ids that the second place has once its rows are paired.
    fn paired(before: &Rows, after: &Rows) -> Vec<String> {
        let mut after = store(after);
        pair_moved(&store(before), &mut after);
        let rows = after.instances.into_iter();
        rows.map(|row| row.settings_id).collect()
    }

    const ROOT: (&str, &str, &str, usize, &str) = ("root", "Workspace", "Workspace", 0, "");

    #[test]
    fn renamed_folders_are_told_apart_by_what_is_inside() {
        let before = [
            ROOT,
            ("red", "A", "Folder", 0, ""),
            ("red seat", "Seat", "Part", 1, "red"),
            ("blue", "B", "Folder", 0, ""),
            ("blue seat", "Seat", "Part", 3, "blue"),
        ];
        let after = [
            ROOT,
            ("1", "C", "Folder", 0, ""),
            ("2", "Seat", "Part", 1, "blue"),
            ("3", "D", "Folder", 0, ""),
            ("4", "Seat", "Part", 3, "red"),
        ];
        let wanted = ["root", "blue", "blue seat", "red", "red seat"];
        assert_eq!(paired(&before, &after), wanted);
    }

    #[test]
    fn what_was_renamed_once_is_one_of_its_copies() {
        let before = [ROOT, ("old", "Old", "Part", 0, "red")];
        let after = [
            ROOT,
            ("1", "New", "Part", 0, "red"),
            ("2", "Copy", "Part", 0, "red"),
        ];
        assert_eq!(paired(&before, &after), ["root", "old", "2"]);

        let before = [
            ROOT,
            ("folder", "Old", "Folder", 0, ""),
            ("seat", "Seat", "Part", 1, "red"),
        ];
        let after = [
            ROOT,
            ("1", "New", "Folder", 0, ""),
            ("2", "Seat", "Part", 1, "blue"),
            ("3", "Seat", "Part", 1, "red"),
        ];
        assert_eq!(paired(&before, &after), ["root", "folder", "2", "seat"]);

        let before = [
            ROOT,
            ("folder", "Old", "Folder", 0, ""),
            ("seat", "Seat", "Part", 1, "red"),
            ("other", "Seat", "Part", 1, "green"),
        ];
        let after = [
            ROOT,
            ("1", "New", "Folder", 0, ""),
            ("2", "Seat", "Part", 1, "red"),
            ("3", "Seat", "Part", 1, "blue"),
        ];
        let wanted = ["root", "folder", "seat", "other"];
        assert_eq!(paired(&before, &after), wanted);
    }

    #[test]
    fn each_in_a_renamed_folder_is_one_of_those_that_were_in_it() {
        // More that look the same were deleted than are looked at for one.
        let others = (0..MOST_ALIKE).map(|_| ("other", "Other", "Part", 0, "red"));
        let mut before = vec![ROOT];
        before.extend(others);
        let folder = before.len();
        before.extend([
            ("folder", "Old", "Folder", 0, ""),
            ("seat", "Seat", "Part", folder, "red"),
            ("painted", "Seat", "Part", folder, "green"),
        ]);
        let after = [
            ROOT,
            ("1", "New", "Folder", 0, ""),
            ("2", "Seat", "Part", 1, "red"),
            ("3", "Seat", "Part", 1, "blue"),
        ];
        let wanted = ["root", "folder", "seat", "painted"];
        assert_eq!(paired(&before, &after), wanted);

        // One of them stands elsewhere now, and a copy of the other is new.
        let before = [
            ROOT,
            ("folder", "Old", "Folder", 0, ""),
            ("one", "Seat", "Part", 1, "red"),
            ("two", "Seat", "Part", 1, "red"),
        ];
        let after = [
            ROOT,
            ("1", "Seat", "Part", 0, "red"),
            ("2", "New", "Folder", 0, ""),
            ("3", "Seat", "Part", 2, "red"),
            ("4", "Seat", "Part", 2, "red"),
        ];
        let wanted = ["root", "one", "folder", "two", "4"];
        assert_eq!(paired(&before, &after), wanted);
    }

    #[test]
    fn a_service_is_nothing_that_moved() {
        let before = [ROOT, ("old", "Old", "Part", 0, "red")];
        let other = ("other", "Workspace", "Workspace", 0, "");
        let after = [other, ("1", "Old", "Part", 0, "red")];
        assert_eq!(paired(&before, &after), ["other", "old"]);
    }

    #[test]
    fn what_moved_with_its_folder_is_no_other_of_its_name() {
        let before = [
            ROOT,
            ("folder", "Old", "Folder", 0, ""),
            ("seat", "Seat", "Part", 1, "red"),
            ("deleted", "Seat", "Part", 0, "red"),
        ];
        let after = [
            ROOT,
            ("1", "New", "Folder", 0, ""),
            ("2", "Seat", "Part", 1, "red"),
        ];
        assert_eq!(paired(&before, &after), ["root", "folder", "seat"]);
    }

    #[test]
    fn a_folder_with_another_name_and_value_is_known_by_what_it_holds() {
        let seats = |class| [("Seat", class), ("Door", class), ("Lamp", class)];
        let folder = |name, value, class| {
            let inside = seats(class).map(|(name, class)| (name, name, class, 1, ""));
            let mut rows = vec![ROOT, (name, name, "Folder", 0, value)];
            rows.extend(inside);
            rows
        };
        let mut before = folder("Old", "red", "Part");
        let mut after = folder("New", "blue", "Part");
        after.iter_mut().skip(1).for_each(|row| row.0 = "new");
        assert_eq!(paired(&before, &after)[1], "Old");

        // Of another class it is another thing, also under the same name.
        before.truncate(3);
        after.truncate(3);
        assert_eq!(paired(&before, &after)[1], "Old");
        after[2].2 = "Model";
        assert_eq!(paired(&before, &after)[1], "new");
    }

    #[test]
    fn what_was_renamed_in_a_renamed_folder_is_known_once_the_folder_is() {
        let before = [
            ROOT,
            ("folder", "Old", "Folder", 0, ""),
            ("seat", "Seat", "Part", 1, ""),
            ("door", "Door", "Part", 1, ""),
            ("lamp", "Lamp", "Part", 1, "a b c d"),
        ];
        let mut after = [
            ROOT,
            ("1", "New", "Folder", 0, ""),
            ("2", "Seat", "Part", 1, ""),
            ("3", "Door", "Part", 1, ""),
            ("4", "Light", "Part", 1, "a b c x"),
        ];
        let wanted = ["root", "folder", "seat", "door", "lamp"];
        assert_eq!(paired(&before, &after), wanted);
        // With half of its values it is rather another one.
        after[4].4 = "a b x y";
        assert_eq!(paired(&before, &after)[4], "4");
    }

    #[test]
    fn what_has_another_name_place_or_inside_is_new() {
        // Another name and another parent.
        let before = [
            ROOT,
            ("box", "Box", "Folder", 0, ""),
            ("old", "Old", "Part", 0, "a"),
        ];
        let after = [
            ROOT,
            ("box", "Box", "Folder", 0, ""),
            ("1", "New", "Part", 1, "a"),
        ];
        assert_eq!(paired(&before, &after)[2], "1");

        // Folders with nothing alike in them.
        let before = [
            ROOT,
            ("folder", "Old", "Folder", 0, ""),
            ("seat", "Seat", "Part", 1, ""),
            ("door", "Door", "Part", 1, ""),
        ];
        let after = [
            ROOT,
            ("1", "New", "Folder", 0, ""),
            ("2", "Tree", "Model", 1, ""),
            ("3", "Bush", "Model", 1, ""),
        ];
        assert_eq!(paired(&before, &after), ["root", "1", "2", "3"]);

        // What lies in two different things is not looked at by itself.
        let before = [
            ROOT,
            ("folder", "Old", "Folder", 0, ""),
            ("seat", "Seat", "Part", 1, "a b c d"),
        ];
        let after = [
            ROOT,
            ("1", "New", "Model", 0, ""),
            ("2", "Seat", "Part", 1, "a b c x"),
        ];
        assert_eq!(paired(&before, &after), ["root", "1", "2"]);
    }

    #[test]
    fn no_instance_is_two_others() {
        // The seat moved out of its folder, which got another one.
        let before = [
            ROOT,
            ("folder", "Old", "Folder", 0, ""),
            ("seat", "Seat", "Part", 1, "red"),
            ("door", "Door", "Part", 1, ""),
            ("lamp", "Lamp", "Part", 1, ""),
        ];
        let after = [
            ROOT,
            ("1", "New", "Folder", 0, ""),
            ("2", "Seat", "Part", 1, "blue"),
            ("3", "Door", "Part", 1, ""),
            ("4", "Lamp", "Part", 1, ""),
            ("5", "Seat", "Part", 0, "red"),
        ];
        let wanted = ["root", "folder", "2", "door", "lamp", "seat"];
        assert_eq!(paired(&before, &after), wanted);

        // Of two that are like the new one it is the one more like it.
        let before = [
            ROOT,
            ("far", "Far", "Part", 0, "a b c d x x x x"),
            ("near", "Near", "Part", 0, "a b c d e f g x"),
            ("other", "Other", "Part", 0, "a b c d e f x x"),
        ];
        let after = [ROOT, ("1", "New", "Part", 0, "a b c d e f g h")];
        assert_eq!(paired(&before, &after), ["root", "near"]);
    }

    #[test]
    fn a_script_that_something_moved_out_of_is_still_that_script() {
        let before = [
            ROOT,
            ("script", "Old", "ModuleScript", 0, "a"),
            ("seat", "Seat", "Part", 1, ""),
        ];
        let after = [
            ROOT,
            ("1", "New", "ModuleScript", 0, "a"),
            ("seat", "Seat", "Part", 0, ""),
        ];
        assert_eq!(paired(&before, &after), ["root", "script", "seat"]);
    }

    #[test]
    fn too_many_changed_instances_are_not_weighed() {
        let ids = (0..=50).map(|at| format!("{at}")).collect::<Vec<_>>();
        let rows = |name, value| {
            let mut rows = vec![ROOT];
            rows.extend(ids.iter().map(|id| (id.as_str(), name, "Part", 0, value)));
            rows
        };
        let before = rows("Old", "a b c d");
        let mut after = rows("New", "a b c x");
        let new = ids.iter().map(|id| format!("new {id}")).collect::<Vec<_>>();
        (after.iter_mut().skip(1).zip(&new)).for_each(|(row, id)| row.0 = id);
        assert_eq!(paired(&before, &after)[1..], new);
        assert_ne!(paired(&before[..40], &after[..40])[1..], new[..39]);
    }
}
