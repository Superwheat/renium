//! What a comparison by rows leaves out before it pairs its rows: most of two
//! places stands at the same place in both and holds the same.
use std::ops::Range;

use super::*;

/// One of the two DOMs, with what `Alike` finds of each of its rows.
struct Side<'a> {
    kept: &'a RowsKept,
    ends: Vec<usize>,
    /// The row of the other DOM that stands at its place.
    beside: Vec<Option<usize>>,
    /// The rows its references name, and the rows that name it, each by the
    /// first of the two.
    names: Vec<(usize, usize)>,
    named_by: Vec<(usize, usize)>,
    /// The rows under each parent, by their names.
    namesakes: AHashMap<Option<usize>, AHashMap<&'a str, Vec<usize>>>,
    /// Whether the comparison has to pair it anew or find what it holds.
    open: Vec<bool>,
    /// Whether another row may be its counterpart than the one at its place.
    loose: Vec<bool>,
    /// Whether the rows beside it and above it were weighed.
    weighed: Vec<bool>,
    stays: Vec<bool>,
}

impl<'a> Side<'a> {
    fn of(kept: &'a RowsKept) -> Self {
        let count = kept.rows.len();
        let names = (kept.rows.par_iter().enumerate())
            .flat_map_iter(|(row, kept)| {
                let mut named = Vec::new();
                for value in kept.properties.values().chain(kept.attributes.values()) {
                    rows_named(value, &mut named);
                }
                named.into_iter().map(move |other| (row, other))
            })
            .collect::<Vec<_>>();
        let mut named_by = (names.iter())
            .map(|(row, other)| (*other, *row))
            .collect::<Vec<_>>();
        named_by.sort_unstable();
        Self {
            kept,
            ends: subtree_ends(&kept.document),
            beside: vec![None; count],
            names,
            named_by,
            namesakes: AHashMap::new(),
            open: vec![false; count],
            loose: vec![false; count],
            weighed: vec![false; count],
            stays: vec![false; count],
        }
    }

    fn instance(&self, row: usize) -> &'a SettingsBytecodeInstance {
        &self.kept.document.instances[row]
    }

    fn siblings(&self, rows: Range<usize>) -> impl Iterator<Item = usize> {
        std::iter::successors(Some(rows.start), |row| self.ends.get(*row).copied())
            .take_while(move |row| *row < rows.end)
    }

    fn namesakes(&mut self, parent: Option<usize>, name: &str) -> Vec<usize> {
        if !self.namesakes.contains_key(&parent) {
            let under = parent.map_or(0..self.ends.len(), |row| row + 1..self.ends[row]);
            let mut by_name = AHashMap::<_, Vec<_>>::new();
            for row in self.siblings(under) {
                let name = self.instance(row).name.as_str();
                by_name.entry(name).or_default().push(row);
            }
            self.namesakes.insert(parent, by_name);
        }
        (self.namesakes[&parent].get(name)).map_or_else(Vec::new, Clone::clone)
    }

    /// The viewport camera, which is paired before every other row.
    fn camera(&self) -> Option<usize> {
        let mut services = self.kept.services.iter().map(|(_, record)| record);
        let workspace = services.find(|record| record.class_name == "Workspace")?;
        let mut named = Vec::new();
        rows_named(workspace.properties.get("CurrentCamera")?, &mut named);
        named.first().copied()
    }
}

/// Adds the rows the references of a value name.
fn rows_named(value: &Value, named: &mut Vec<usize>) {
    match value {
        Value::Array(values) => values.iter().for_each(|value| rows_named(value, named)),
        Value::Object(fields) => {
            let row = fields.get("instanceIndex").and_then(Value::as_u64);
            named.extend(row.and_then(|row| (row as usize).checked_sub(1)));
            fields.values().for_each(|value| rows_named(value, named));
        }
        _ => {}
    }
}

/// The second of each pair of `pairs`, which are in order, whose first is
/// `row`.
fn seconds(pairs: &[(usize, usize)], row: usize) -> impl Iterator<Item = usize> {
    let from = pairs.partition_point(|(first, _)| *first < row);
    (pairs[from..].iter())
        .take_while(move |(first, _)| *first == row)
        .map(|(_, second)| *second)
}

/// Whether two values are the same but for the rows their references name,
/// each of which `paired` takes for the other.
fn same_but_rows(one: &Value, other: &Value, paired: &impl Fn(usize, usize) -> bool) -> bool {
    match (one, other) {
        (Value::Array(one), Value::Array(other)) => {
            one.len() == other.len()
                && (one.iter().zip(other)).all(|(one, other)| same_but_rows(one, other, paired))
        }
        (Value::Object(one), Value::Object(other)) => {
            one.len() == other.len()
                && one.iter().all(|(name, one)| match other.get(name) {
                    Some(other) if name == "instanceIndex" => {
                        match (one.as_u64(), other.as_u64()) {
                            (Some(one), Some(other)) if one > 0 && other > 0 => {
                                paired(one as usize - 1, other as usize - 1)
                            }
                            _ => one == other,
                        }
                    }
                    Some(other) => same_but_rows(one, other, paired),
                    None => false,
                })
        }
        _ => one == other,
    }
}

/// Finds which row of the second DOM stands at the place of each row of the
/// first: under rows that do, the siblings of the same names and classes,
/// counted from the first and from the last. A row whose UniqueId the other
/// DOM holds elsewhere stands at no place, nor does the viewport camera but
/// at that of the other. False where a DOM holds a UniqueId twice.
fn stand_beside(sides: &mut [Side<'_>; 2]) -> bool {
    fn unique(kept: &RowsKept) -> Option<AHashSet<&str>> {
        let ids = kept.ids.iter().map(String::as_str);
        let ids = ids.filter(|id| id.starts_with("uid:")).collect::<Vec<_>>();
        let held = ids.iter().copied().collect::<AHashSet<_>>();
        (held.len() == ids.len()).then_some(held)
    }
    let kept = [sides[0].kept, sides[1].kept];
    let (Some(one), Some(other)) = rayon::join(|| unique(kept[0]), || unique(kept[1])) else {
        return false;
    };
    let cameras = [sides[0].camera(), sides[1].camera()];
    let same = |at: usize, row: usize| {
        let (first, second) = (
            &kept[0].document.instances[at],
            &kept[1].document.instances[row],
        );
        let ids = [kept[0].ids[at].as_str(), kept[1].ids[row].as_str()];
        first.name == second.name
            && first.class_name == second.class_name
            && (ids[0] == ids[1] || !other.contains(ids[0]) && !one.contains(ids[1]))
            && (cameras[0] == Some(at)) == (cameras[1] == Some(row))
    };
    let mut pending = vec![[0..kept[0].ids.len(), 0..kept[1].ids.len()]];
    while let Some([mut first, mut second]) = pending.pop() {
        let mut pairs = Vec::new();
        while !first.is_empty() && !second.is_empty() && same(first.start, second.start) {
            pairs.push((first.start, second.start));
            first.start = sides[0].ends[first.start];
            second.start = sides[1].ends[second.start];
        }
        if !first.is_empty() && !second.is_empty() {
            let first = sides[0].siblings(first).collect::<Vec<_>>();
            let second = sides[1].siblings(second).collect::<Vec<_>>();
            let from_last = first.into_iter().rev().zip(second.into_iter().rev());
            pairs.extend(from_last.take_while(|(at, row)| same(*at, *row)));
        }
        for (at, row) in pairs {
            sides[0].beside[at] = Some(row);
            sides[1].beside[row] = Some(at);
            pending.push([at + 1..sides[0].ends[at], row + 1..sides[1].ends[row]]);
        }
    }
    true
}

/// The two DOMs while their rows are told apart.
struct Alike<'a> {
    sides: [Side<'a>; 2],
    pending: Vec<(usize, usize)>,
}

impl Alike<'_> {
    fn open(&mut self, side: usize, row: usize) {
        let beside = self.sides[side].beside[row].map(|beside| (1 - side, beside));
        for (side, row) in [Some((side, row)), beside].into_iter().flatten() {
            if !std::mem::replace(&mut self.sides[side].open[row], true) {
                self.pending.push((side, row));
            }
        }
    }

    /// Keeps a row, the rows above it and the namesakes of each, which number
    /// them in the answer. Namesakes of one class are paired by what they and
    /// the rows under them hold, name and are named by, so all of those are
    /// open where a row among them is or one that is open names it.
    fn weigh(&mut self, side: usize, row: usize) {
        let mut above = Some(row);
        while let Some(row) = above.filter(|row| !self.sides[side].weighed[*row]) {
            let instance = self.sides[side].instance(row);
            above = instance.parent_index;
            let mut parents = [None; 2];
            parents[side] = Some(above);
            parents[1 - side] = above.map_or(Some(None), |parent| {
                self.sides[side].beside[parent].map(Some)
            });
            let twins = [0, 1].map(|side| {
                let of_side = &mut self.sides[side];
                let mut twins = parents[side]
                    .map_or_else(Vec::new, |parent| of_side.namesakes(parent, &instance.name));
                twins.iter().for_each(|row| of_side.stays[*row] = true);
                twins.retain(|row| of_side.instance(*row).class_name == instance.class_name);
                twins.iter().for_each(|row| of_side.weighed[*row] = true);
                twins
            });
            if twins.iter().all(|twins| twins.len() < 2) {
                continue;
            }
            for (side, twins) in twins.into_iter().enumerate() {
                let under = |row: usize| row..self.sides[side].ends[row];
                let under = twins.into_iter().map(under).collect::<Vec<_>>();
                for row in under.into_iter().flatten() {
                    if !std::mem::replace(&mut self.sides[side].loose[row], true) {
                        self.open(side, row);
                        let naming = seconds(&self.sides[side].named_by, row).collect::<Vec<_>>();
                        naming.into_iter().for_each(|row| self.open(side, row));
                    }
                }
            }
        }
    }
}

/// Leaves out of what is kept of two DOMs the rows that stand at the same
/// place in both and hold the same, wherever the comparison surely pairs
/// each with the one at its place: those neither add to the answer nor weigh
/// on what it says of the others. What stays of them takes the ids of the
/// first DOM. `asked` keeps the count of the pairs left out.
pub(super) fn leave_out_alike(
    first: &mut RowsKept,
    second: &mut RowsKept,
    one_sided: &OneSided,
    asked: &mut Asked,
) {
    let (one, other) = rayon::join(|| Side::of(first), || Side::of(second));
    let mut sides = [one, other];
    if !stand_beside(&mut sides) {
        for kept in [first, second] {
            kept.leave_out(&vec![true; kept.ids.len()]);
        }
        return;
    }
    let beside = |row: usize| sides[1].beside[row];
    let same_fields = |class: &str, one: &Map<String, Value>, other: &Map<String, Value>| {
        let own = |side: usize, name: &str| {
            let of_class = one_sided.members[side].get(class);
            of_class.is_none_or(|names| !names.iter().any(|one| one == name))
        };
        other.keys().filter(|name| own(1, name)).count()
            == one.keys().filter(|name| own(0, name)).count()
            && (one.iter().filter(|(name, _)| own(0, name))).all(|(name, one)| {
                other.get(name).is_some_and(|other| {
                    same_but_rows(one, other, &|at, row| beside(row) == Some(at))
                })
            })
    };
    let alike = (second.rows.par_iter().enumerate())
        .map(|(row, other)| {
            beside(row).is_some_and(|at| {
                let (one, class) = (&first.rows[at], &second.document.instances[row].class_name);
                one.values == other.values
                    && one.rest == other.rest
                    && asked.selected[0][at] == asked.selected[1][row]
                    && same_fields(class, &one.properties, &other.properties)
                    && same_fields("", &one.attributes, &other.attributes)
            })
        })
        .collect::<Vec<_>>();
    let mut all = Alike {
        sides,
        pending: Vec::new(),
    };
    for row in 0..first.rows.len() {
        if all.sides[0].beside[row].is_none() {
            all.open(0, row);
        }
    }
    for row in (0..alike.len()).filter(|row| !alike[*row]) {
        all.open(1, row);
    }
    while let Some((side, row)) = all.pending.pop() {
        all.weigh(side, row);
        for named in seconds(&all.sides[side].names, row).collect::<Vec<_>>() {
            all.weigh(side, named);
        }
    }
    let [one, mut other] = all.sides;
    let [mut stays, open] = [one.stays, std::mem::take(&mut other.open)];
    let (mut others, beside) = (other.stays, other.beside);
    for (stays, kept) in [(&mut stays, &*first), (&mut others, &*second)] {
        kept.services.iter().for_each(|(row, _)| stays[*row] = true);
    }
    let class = |row: usize| &second.document.instances[row].class_name;
    let classes = asked.classes.as_ref();
    let lacked = || (0..others.len()).filter(|row| !others[*row]);
    asked.lacked = lacked().count();
    asked.unchanged = lacked()
        .filter(|row| {
            asked.selected[1][*row] && classes.is_none_or(|classes| classes.contains(class(*row)))
        })
        .count();
    let ids = second.ids.par_iter_mut().zip(open).zip(beside);
    ids.for_each(|((id, open), beside)| {
        if let Some(at) = beside.filter(|_| !open) {
            id.clone_from(&first.ids[at]);
        }
    });
    for (side, (kept, stays)) in [(first, stays), (second, others)].into_iter().enumerate() {
        kept.leave_out(&stays);
        asked.selected[side] = (kept.origin.iter())
            .map(|row| asked.selected[side][*row])
            .collect();
    }
}
