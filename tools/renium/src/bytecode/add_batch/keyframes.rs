use super::limbs::{Joint, Joints, Spot, across, chain, character, reach, sampled};
use super::*;
use crate::bytecode::edit::{place_of, rotation_rows, seat_joint};
use crate::bytecode::explorer::numbered_name;
use crate::project::package_links::{LinkCFrame, orthonormalized};
use crate::rbx::encode::json_number_list;
use crate::settings::bytecode::settings_reference_index;

const TICKS: f64 = 10_000.0;

/// The values of a pose or of a marker, by its name.
type Named = BTreeMap<String, Map<String, Value>>;

/// What an op gives for one time of a KeyframeSequence.
#[derive(Clone, Default)]
struct Frame {
    poses: Named,
    markers: Named,
    /// Where the ends of limbs are.
    spots: BTreeMap<String, Spot>,
}

/// The keyframes an op gives a KeyframeSequence.
pub(super) struct Motion {
    /// By their time in `TICKS`.
    frames: BTreeMap<i64, Frame>,
    rig: Option<String>,
}

/// A KeyframeSequence the running op animates, with its keyframes by their
/// time in `TICKS`.
struct Sequence {
    at: Place,
    joints: Joints,
    frames: BTreeMap<i64, usize>,
}

fn stored(class_name: &str, props: Map<String, Value>) -> Result<Map<String, Value>> {
    let mut refused = Vec::new();
    let values = prepare_new_instance_values(class_name, None, props, Map::new(), &mut refused)?;
    refused.pop().map_or(Ok(values.properties), Err)
}

/// The move in studs and the turn in degrees of `[rx,ry,rz]` or
/// `[x,y,z,rx,ry,rz]`; None for a CFrame in another form.
fn move_and_turn(given: &Value) -> Result<Option<Spot>> {
    match json_number_list(given).as_deref() {
        Some(&[rx, ry, rz]) => Ok(Some([0.0, 0.0, 0.0, rx, ry, rz])),
        Some(&[x, y, z, rx, ry, rz]) => Ok(Some([x, y, z, rx, ry, rz])),
        Some(list) if list.len() != 12 => bail!(
            "{given} is no pose; give the turn in degrees as [30,0,0], or [x,y,z,30,0,0] to move the joint too"
        ),
        _ => Ok(None),
    }
}

/// `{"at":[x,y,z]}`, or with the turn of the part behind it.
fn spot(at: &Value) -> Result<Spot> {
    match json_number_list(at).as_deref() {
        Some(&[x, y, z]) => Ok([x, y, z, 0.0, 0.0, 0.0]),
        Some(&[x, y, z, rx, ry, rz]) => Ok([x, y, z, rx, ry, rz]),
        _ => bail!(
            "{at} is no place; give the studs from where it rests as [x,y,z], with -z ahead, or [x,y,z,rx,ry,rz] to turn it too"
        ),
    }
}

fn pose(given: Value) -> Result<Map<String, Value>> {
    let mut props = match given {
        Value::Null => Map::from_iter([("Weight".to_string(), json!(0))]),
        Value::Object(props) if !props.contains_key("_type") => props,
        given => Map::from_iter([("CFrame".to_string(), given)]),
    };
    props.entry("Weight").or_insert(json!(1));
    if let Some(cframe) = props.get_mut("CFrame")
        && let Some([x, y, z, rx, ry, rz]) = move_and_turn(cframe)?
    {
        let rotation = rotation_rows([rx, ry, rz], [0, 1, 2]);
        let position = [x, y, z];
        *cframe = LinkCFrame { position, rotation }.to_json(false);
    }
    stored("Pose", props)
}

fn mirrored(props: &Map<String, Value>) -> Map<String, Value> {
    let mut props = props.clone();
    if let Some(cframe) = props.get_mut("CFrame")
        && let Some(LinkCFrame {
            mut position,
            mut rotation,
        }) = LinkCFrame::from_json(cframe)
    {
        position[0] = -position[0];
        for (row, column) in [(0, 1), (0, 2), (1, 0), (2, 0)] {
            rotation[row][column] = -rotation[row][column];
        }
        *cframe = LinkCFrame { position, rotation }.to_json(false);
    }
    props
}

/// How `to` lies from `from`: the move, and the axis it turns around.
fn way(from: LinkCFrame, to: LinkCFrame) -> [f64; 6] {
    let by = from.inverse().then(to);
    let ([x, y, z], turn) = (by.position, by.rotation);
    [
        x,
        y,
        z,
        turn[2][1] - turn[1][2],
        turn[0][2] - turn[2][0],
        turn[1][0] - turn[0][1],
    ]
}

/// How far a pose with the easing of `props` is on its way to the next one.
fn eased(props: &Map<String, Value>, t: f64) -> f64 {
    let named = |name: &str| props.get(name).and_then(|value| value["name"].as_str());
    let quick = 1.0 - (1.0 - t).powi(3);
    match (named("EasingStyle"), named("EasingDirection")) {
        (Some("Constant"), _) => 0.0,
        (Some("Cubic" | "CubicV2"), Some("InOut")) if t < 0.5 => 4.0 * t.powi(3),
        (Some("Cubic" | "CubicV2"), Some("InOut")) => 1.0 - 4.0 * (1.0 - t).powi(3),
        (Some("CubicV2"), Some("Out")) | (Some("Cubic"), Some("In") | None) => quick,
        (Some("CubicV2" | "Cubic"), _) => t.powi(3),
        _ => t,
    }
}

#[test]
fn a_pose_goes_on_its_way_as_its_easing_says() {
    let at = |style: &str, direction: &str| {
        let props =
            json!({ "EasingStyle": { "name": style }, "EasingDirection": { "name": direction } });
        [0.25, 0.5, 0.75].map(|t| eased(props.as_object().unwrap(), t))
    };
    let (slow, quick) = ([0.015625, 0.125, 0.421875], [0.578125, 0.875, 0.984375]);
    for (style, direction, way) in [
        ("Linear", "In", [0.25, 0.5, 0.75]),
        ("Constant", "In", [0.0; 3]),
        ("CubicV2", "In", slow),
        ("CubicV2", "Out", quick),
        ("CubicV2", "InOut", [0.0625, 0.5, 0.9375]),
        // The older one has its directions the wrong way round.
        ("Cubic", "In", quick),
        ("Cubic", "Out", slow),
    ] {
        assert_eq!(at(style, direction), way, "{style} {direction}");
    }
}

impl BatchAddItem {
    /// The path of the rig, for one that is no character's name.
    pub(super) fn rig_path(&self) -> Option<&str> {
        (self.rig.as_deref()).filter(|rig| character(rig).is_none())
    }

    /// Takes the keyframes out of the op, with the second half of a stride of
    /// `mirror` seconds made from its first.
    pub(super) fn take_motion(&mut self) -> Result<Option<Motion>> {
        let given = std::mem::take(&mut self.keyframes);
        let (rig, mirror) = (self.rig.take(), self.mirror.take());
        if given.is_empty() {
            return Ok(None);
        }
        if self.class != "KeyframeSequence" {
            bail!(
                "keyframes make a KeyframeSequence, not a {}: give \"class\":\"KeyframeSequence\"",
                self.class
            );
        }
        let mut frames = BTreeMap::<i64, Frame>::new();
        for (time, given) in given {
            let at = (time.parse::<f64>().ok())
                .filter(|at| (0.0..1e6).contains(at))
                .with_context(|| {
                    format!("keyframes go by their time in seconds, as \"0.25\", not {time:?}")
                })?;
            let frame = frames.entry((at * TICKS).round() as i64).or_default();
            for (name, value) in given {
                let wrong = || format!("{name} at {time}");
                match value {
                    Value::Object(given) if name == "markers" => {
                        frame.markers.extend(given.into_iter().map(|(name, value)| {
                            (name, Map::from_iter([("Value".to_string(), value)]))
                        }));
                    }
                    Value::Object(given) if given.contains_key("at") => {
                        let spot = spot(&given["at"]).with_context(wrong)?;
                        frame.spots.insert(name, spot);
                    }
                    value => {
                        let pose = pose(value).with_context(wrong)?;
                        frame.poses.insert(name, pose);
                    }
                }
            }
        }
        if let Some(length) = mirror {
            let length = (length * TICKS).round() as i64;
            for (at, given) in frames.clone().range(..length / 2) {
                let half = frames.entry(at + length / 2).or_default();
                for (name, props) in &given.poses {
                    (half.poses.entry(across(name))).or_insert_with(|| mirrored(props));
                }
                for (name, [x, y, z, rx, ry, rz]) in &given.spots {
                    let spot = [-x, *y, *z, *rx, -ry, -rz];
                    half.spots.entry(across(name)).or_insert(spot);
                }
                for (name, props) in &given.markers {
                    let value = props["Value"]
                        .as_str()
                        .map_or(props["Value"].clone(), |side| json!(across(side)));
                    let props = Map::from_iter([("Value".to_string(), value)]);
                    half.markers.entry(across(name)).or_insert(props);
                }
            }
            let first = frames.get(&0).cloned().unwrap_or_default();
            let last = frames.entry(length).or_default();
            for (name, props) in first.poses {
                last.poses.entry(name).or_insert(props);
            }
            for (name, spot) in first.spots {
                last.spots.entry(name).or_insert(spot);
            }
        }
        Ok(Some(Motion { frames, rig }))
    }
}

impl BatchState<'_> {
    /// Gives the sequence at `at` the keyframes of `motion`: a pose for each
    /// joint they name, below the ones it hangs from.
    pub(super) fn animate(&mut self, at: Place, motion: Motion) -> Result<()> {
        self.seat_joints()?;
        let Motion { frames, rig } = motion;
        let named = |of: fn(&Frame) -> Vec<&String>| {
            let named = frames.values().flat_map(of).cloned();
            named.collect::<BTreeSet<_>>()
        };
        let turned = named(|frame| frame.poses.keys().collect());
        let placed = named(|frame| frame.spots.keys().collect());
        let (store, sequence) = at;
        let state = &mut self.stores[store];
        state.touched = true;
        let rows = state.index.subtree(sequence);
        state.read_values(&rows)?;
        let named = turned.union(&placed).collect::<Vec<_>>();
        let named = (named.as_slice(), !placed.is_empty());
        let Some(joints) = self.joint_tree(rig.as_deref(), (store, &rows), named)? else {
            return Ok(());
        };
        let instances = &self.stores[store].document.instances;
        let standing = rows.into_iter().filter_map(|row| {
            let instance = Some(&instances[row]).filter(|one| one.class_name == "Keyframe")?;
            let time = instance.properties.get("Time").and_then(Value::as_f64);
            Some(((time.unwrap_or(0.0) * TICKS).round() as i64, row))
        });
        let mut sequence = Sequence {
            at,
            joints,
            frames: standing.collect(),
        };
        let mut shaped = HashSet::new();
        let mut paths = BTreeMap::<String, Vec<(i64, Spot)>>::new();
        for (time, frame) in frames {
            for (joint, props) in frame.poses {
                let given = props.contains_key("EasingStyle");
                let row = self.set_pose(&mut sequence, time, &joint, props)?;
                shaped.extend(given.then_some(row));
            }
            for (name, props) in frame.markers {
                let frame = self.keyframe(&mut sequence, time)?;
                self.put((store, frame), &name, "KeyframeMarker", props)?;
            }
            for (name, spot) in frame.spots {
                paths.entry(name).or_default().push((time, spot));
            }
        }
        for joint in &turned {
            self.ease(&sequence, joint, &shaped)?;
        }
        let mut short = Vec::new();
        for (end, path) in paths {
            short.extend(self.lead(&mut sequence, &end, &path)?);
        }
        if let Some(receipt) = self.receipts.iter_mut().rfind(|receipt| receipt.at == at) {
            let count = json!(sequence.frames.len());
            receipt.fields.insert("keyframes".to_string(), count);
            if !short.is_empty() {
                receipt
                    .fields
                    .insert("outOfReach".to_string(), json!(short));
            }
        }
        Ok(())
    }

    fn keyframe(&mut self, sequence: &mut Sequence, time: i64) -> Result<usize> {
        if let Some(row) = sequence.frames.get(&time) {
            return Ok(*row);
        }
        let (store, parent) = sequence.at;
        let at = Map::from_iter([("Time".to_string(), json!(time as f64 / TICKS))]);
        let row = self.make((store, parent), "Keyframe", "Keyframe", at)?;
        sequence.frames.insert(time, row);
        Ok(row)
    }

    /// Gives `joint` a pose at `time`, below idle ones for what it hangs from.
    fn set_pose(
        &mut self,
        sequence: &mut Sequence,
        time: i64,
        joint: &str,
        props: Map<String, Value>,
    ) -> Result<usize> {
        let store = sequence.at.0;
        let mut parent = self.keyframe(sequence, time)?;
        for above in chain(&sequence.joints, joint) {
            parent = match self.stores[store].child(parent, &above, "Pose") {
                Some(row) => row,
                None => {
                    let idle = Map::from_iter([("Weight".to_string(), json!(0))]);
                    self.make((store, parent), &above, "Pose", idle)?
                }
            };
        }
        self.put((store, parent), joint, "Pose", props)
    }

    /// The row of the instance `name` below `parent`, with `props` set.
    fn put(
        &mut self,
        (store, parent): Place,
        name: &str,
        class_name: &str,
        props: Map<String, Value>,
    ) -> Result<usize> {
        let Some(row) = self.stores[store].child(parent, name, class_name) else {
            return self.make((store, parent), name, class_name, props);
        };
        self.set_values((store, row), props, Map::new())?;
        Ok(row)
    }

    fn make(
        &mut self,
        (store, parent): Place,
        name: &str,
        class_name: &str,
        props: Map<String, Value>,
    ) -> Result<usize> {
        self.stores[store].add(AddInstanceSpec {
            properties: stored(class_name, props)?,
            ..AddInstanceSpec::new(None, name.to_string(), class_name.to_string(), Some(parent))
        })
    }

    /// The joints of the first rig that has all of `named`: the one given, or
    /// what the sequence has poses for, or a character; `placed` for joints
    /// that are put at places.
    fn joint_tree(
        &mut self,
        rig: Option<&str>,
        (store, rows): (usize, &[usize]),
        (named, placed): (&[&String], bool),
    ) -> Result<Option<Joints>> {
        let given = match rig.map(|rig| (rig, character(rig))) {
            Some((_, Some(joints))) => joints,
            Some((rig, None)) => {
                let Some((store, row)) = self.resolve(rig, None, "rig", false)? else {
                    return Ok(None);
                };
                let state = &mut self.stores[store];
                let rows = state.index.subtree(row);
                state.read_values(&rows)?;
                self.joints_of(store, &rows)?
            }
            // Its poses know no lengths, which a place takes.
            None if placed => Joints::new(),
            None => self.joints_of(store, rows)?,
        };
        let lacking = |joints: &Joints| named.iter().find(|name| !joints.contains_key(**name));
        let Some(unknown) = lacking(&given) else {
            return Ok(Some(given));
        };
        let of = |joints: Joints| joints.into_keys().collect::<Vec<_>>().join(", ");
        match rig {
            Some(rig) if given.is_empty() => bail!(
                "{rig} has no Motor6D, AnimationConstraint or Bone, so no animation moves it; add its joints first"
            ),
            Some(rig) => bail!("{rig} has no joint {unknown}; it has {}", of(given)),
            None => {}
        }
        let mut characters = ["R15", "R6"].into_iter().filter_map(character);
        let known = characters.find(|joints| lacking(joints).is_none());
        known.map(Some).with_context(|| {
            format!(
                "{unknown} is no joint of an R15 or R6 character; add \"rig\" with the path of the model it belongs to, or use {}",
                of(character("R15").unwrap_or_default())
            )
        })
    }

    /// The joints among `rows`: what a Motor6D or an AnimationConstraint turns,
    /// a bone, or a pose of a sequence.
    fn joints_of(&mut self, store: usize, rows: &[usize]) -> Result<Joints> {
        let mut joints = Joints::new();
        for &row in rows {
            let instance = &self.stores[store].document.instances[row];
            let sides = match instance.class_name.as_str() {
                "Motor6D" => ["Part0", "Part1"],
                "AnimationConstraint" => ["Attachment0", "Attachment1"],
                "Bone" | "Pose" => {
                    let c0 = place_of(instance);
                    let (name, parent) = (instance.name.clone(), instance.parent_index);
                    let parent = parent.map(|row| &self.stores[store].document.instances[row]);
                    if let Some(parent) = parent.filter(|parent| parent.class_name != "Keyframe") {
                        let (from, c1) = (parent.name.clone(), LinkCFrame::IDENTITY);
                        joints.insert(name, Joint { from, c0, c1 });
                    }
                    continue;
                }
                _ => continue,
            };
            let offsets = ["C0", "C1"].map(|name| {
                let offset = instance
                    .properties
                    .get(name)
                    .and_then(LinkCFrame::from_json);
                offset.unwrap_or(LinkCFrame::IDENTITY)
            });
            let mut ends = Vec::new();
            for (side, offset) in sides.into_iter().zip(offsets) {
                let Some((store, part)) = self.joined((store, row), side)? else {
                    break;
                };
                let instances = &self.stores[store].document.instances;
                let part = &instances[part];
                ends.push(match part.class_name.as_str() {
                    "Attachment" => {
                        let on = part.parent_index.map_or("", |row| &instances[row].name);
                        (on.to_string(), place_of(part))
                    }
                    _ => (part.name.clone(), offset),
                });
            }
            if let Ok([(from, c0), (to, c1)]) = <[_; 2]>::try_from(ends) {
                joints.insert(to, Joint { from, c0, c1 });
            }
        }
        Ok(joints)
    }

    /// The instance the reference `property` of a joint leads to, its values
    /// read: a stored reference has its row, one an op wrote has its path.
    fn joined(&mut self, (store, row): Place, property: &str) -> Result<Option<Place>> {
        let properties = &self.stores[store].document.instances[row].properties;
        let Some(reference) = properties.get(property) else {
            return Ok(None);
        };
        let list = |name: &str| reference[name].as_array().cloned().map(Value::Array);
        let names = list("pathSegments").and_then(|names| serde_json::from_value(names).ok());
        let place = match names {
            None => settings_reference_index(&reference["instanceIndex"]).map(|row| (store, row)),
            Some(names) => {
                let names: Vec<String> = names;
                let numbers = list("pathOrdinals");
                let numbers = numbers.and_then(|numbers| serde_json::from_value(numbers).ok());
                let numbers: Vec<usize> = numbers.unwrap_or_default();
                let numbered = names.iter().enumerate().map(|(level, name)| {
                    let number = numbers.get(level).filter(|_| level > 0);
                    numbered_name((name, number.copied()))
                });
                let path = numbered.collect::<Vec<_>>().join(".");
                match self.find(&path, None, "part", false)? {
                    Some((store, Located::At(row))) => Some((store, row)),
                    _ => None,
                }
            }
        };
        if let Some((store, row)) = place {
            self.stores[store].read_values(&[row])?;
        }
        Ok(place)
    }

    /// The poses of `joint` that count, by their time.
    fn track(&mut self, sequence: &Sequence, joint: &str) -> Vec<(i64, usize, LinkCFrame)> {
        let state = &mut self.stores[sequence.at.0];
        let mut parts = chain(&sequence.joints, joint);
        parts.push(joint.to_string());
        let poses = sequence.frames.iter().filter_map(|(time, frame)| {
            let row = (parts.iter())
                .try_fold(*frame, |parent, name| state.child(parent, name, "Pose"))?;
            let pose = &state.document.instances[row];
            let weight = pose.properties.get("Weight").and_then(Value::as_f64);
            (weight != Some(0.0)).then(|| (*time, row, place_of(pose)))
        });
        poses.collect()
    }

    fn is_looped(&self, (store, row): Place) -> bool {
        let sequence = &self.stores[store].document.instances[row];
        sequence.properties.get("Loop") != Some(&json!(false))
    }

    /// Lets `joint` speed up and slow down where it turns around, and pass a
    /// key between two such ones without a stop. Poses `shaped` have the easing
    /// the op gave them, and dense keys carry their own.
    fn ease(&mut self, sequence: &Sequence, joint: &str, shaped: &HashSet<usize>) -> Result<()> {
        let track = self.track(sequence, joint);
        let looped = self.is_looped(sequence.at);
        let ways = (track.windows(2))
            .map(|pair| way(pair[0].2, pair[1].2))
            .collect::<Vec<_>>();
        let turns = |before: Option<&[f64; 6]>, after: Option<&[f64; 6]>| {
            let along = before
                .zip(after)
                .map(|(before, after)| before.iter().zip(after).map(|(a, b)| a * b).sum::<f64>());
            along.is_none_or(|along| along <= 1e-9)
        };
        let ends = turns(ways.last().filter(|_| looped), ways.first());
        let turns = (0..track.len())
            .map(|key| match key == 0 || key == ways.len() {
                true => ends,
                false => turns(ways.get(key - 1), ways.get(key)),
            })
            .collect::<Vec<_>>();
        for key in 0..ways.len() {
            let row = track[key].1;
            if shaped.contains(&row) {
                continue;
            }
            let next = (key + 2) % ways.len();
            let previous = (key + ways.len() - 1) % ways.len();
            let (style, direction) = match (turns[key], turns[key + 1]) {
                (true, true) => ("CubicV2", "InOut"),
                (true, false) if turns[next] => ("CubicV2", "In"),
                (false, true) if turns[previous] => ("CubicV2", "Out"),
                _ => ("Linear", "In"),
            };
            let props = [("EasingStyle", style), ("EasingDirection", direction)];
            let props = props.map(|(name, value)| (name.to_string(), json!(value)));
            self.set_values((sequence.at.0, row), Map::from_iter(props), Map::new())?;
        }
        Ok(())
    }

    /// Turns the joints of the limb that ends in `end` so that it follows
    /// `path`, whatever poses they had, and tells where it falls short most.
    fn lead(
        &mut self,
        sequence: &mut Sequence,
        end: &str,
        path: &[(i64, Spot)],
    ) -> Result<Option<String>> {
        let store = sequence.at.0;
        let mut tracks = HashMap::new();
        for above in chain(&sequence.joints, end) {
            let track = self.track(sequence, &above);
            tracks.insert(above, track);
        }
        let instances = &self.stores[store].document.instances;
        let turned = |joint: &str, time: i64| {
            let track = tracks.get(joint).map_or(&[][..], Vec::as_slice);
            let next = track.partition_point(|(at, ..)| *at <= time);
            let at = |key: usize| track.get(key).map(|(_, _, place)| *place);
            let (Some(from), Some(to)) = (next.checked_sub(1).and_then(at), at(next)) else {
                return at(next.saturating_sub(1)).unwrap_or(LinkCFrame::IDENTITY);
            };
            let (start, row, _) = track[next - 1];
            let t = (time - start) as f64 / (track[next].0 - start) as f64;
            let t = eased(&instances[row].properties, t);
            let mix = |a: [f64; 3], b: [f64; 3]| [0, 1, 2].map(|n| a[n] + t * (b[n] - a[n]));
            LinkCFrame {
                position: mix(from.position, to.position),
                rotation: orthonormalized(
                    [0, 1, 2].map(|row| mix(from.rotation[row], to.rotation[row])),
                ),
            }
        };
        let mut poses = Vec::new();
        let mut shortest = (0.0, 0);
        for (time, spot) in sampled(path, self.is_looped(sequence.at), TICKS) {
            let reached = reach(&sequence.joints, end, &|joint| turned(joint, time), spot);
            let (turns, short) = reached.with_context(|| {
                format!(
                    "{end} hangs from too few joints to be put at a place; turn it, as [30,0,0]"
                )
            })?;
            if short > shortest.0 {
                shortest = (short, time);
            }
            poses.push((time, turns));
        }
        let limb = poses
            .first()
            .map(|(_, turns)| turns.iter().map(|turn| turn.0.clone()));
        for joint in limb.into_iter().flatten().collect::<Vec<_>>() {
            for (_, row, _) in self.track(sequence, &joint) {
                let idle = Map::from_iter([("Weight".to_string(), json!(0))]);
                self.set_values((store, row), idle, Map::new())?;
            }
        }
        for (time, turns) in poses {
            for (joint, turn) in turns {
                let props = [
                    ("CFrame", turn.to_json(false)),
                    ("Weight", json!(1)),
                    ("EasingStyle", json!("Linear")),
                ];
                let props = props.map(|(name, value)| (name.to_string(), value));
                self.set_pose(
                    sequence,
                    time,
                    &joint,
                    stored("Pose", Map::from_iter(props))?,
                )?;
            }
        }
        let (short, time) = shortest;
        Ok((short > 0.02).then(|| {
            let time = time as f64 / TICKS;
            format!("{end} by {short:.2} studs at {time} s")
        }))
    }

    /// Gives the joints the ops added without a C0 or a C1 the one that leaves
    /// their parts where they stand, as far as the parts are there by now.
    pub(super) fn seat_joints(&mut self) -> Result<()> {
        for at in std::mem::take(&mut self.new_joints) {
            let mut places = Vec::new();
            for side in ["Part0", "Part1"] {
                let part = self.joined(at, side)?;
                places.extend(
                    part.map(|(store, row)| place_of(&self.stores[store].document.instances[row])),
                );
            }
            match places[..] {
                [part0, part1] => {
                    let joint = &mut self.stores[at.0].document.instances[at.1];
                    seat_joint(joint, part0, part1);
                }
                _ => self.new_joints.push(at),
            }
        }
        Ok(())
    }
}
