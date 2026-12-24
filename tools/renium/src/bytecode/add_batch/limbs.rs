use std::collections::BTreeMap;

use crate::bytecode::edit::rotation_rows;
use crate::project::package_links::LinkCFrame;

/// The joints of the left side and the middle of an R15 character, by the part
/// each turns, with the part it hangs from and where it is on both.
const R15: [(&str, &str, [f64; 2], [f64; 2]); 9] = [
    ("LowerTorso", "HumanoidRootPart", [0.0, -1.0], [0.0, -0.2]),
    ("UpperTorso", "LowerTorso", [0.0, 0.2], [0.0, -0.849]),
    ("Head", "UpperTorso", [0.0, 0.849], [0.0, -0.576]),
    (
        "LeftUpperArm",
        "UpperTorso",
        [-0.972, 0.598],
        [0.501, 0.419],
    ),
    ("LeftLowerArm", "LeftUpperArm", [0.0, -0.355], [0.0, 0.275]),
    ("LeftHand", "LeftLowerArm", [0.0, -0.532], [0.0, 0.132]),
    ("LeftUpperLeg", "LowerTorso", [-0.498, -0.2], [0.0, 0.471]),
    ("LeftLowerLeg", "LeftUpperLeg", [0.0, -0.449], [0.0, 0.413]),
    ("LeftFoot", "LeftLowerLeg", [0.0, -0.596], [0.0, 0.106]),
];
const R6: [(&str, &str, [f64; 2], [f64; 2]); 4] = [
    ("Torso", "HumanoidRootPart", [0.0, 0.0], [0.0, 0.0]),
    ("Head", "Torso", [0.0, 1.0], [0.0, -0.5]),
    ("Left Arm", "Torso", [-1.0, 0.5], [0.5, 0.5]),
    ("Left Leg", "Torso", [-1.0, -1.0], [-0.5, 1.0]),
];
/// The longest time between two poses of a limb that follows a path.
const STEP: f64 = 1.0 / 15.0;

/// What a part hangs from, and where the joint is on that one and on itself.
#[derive(Clone)]
pub(super) struct Joint {
    pub(super) from: String,
    pub(super) c0: LinkCFrame,
    pub(super) c1: LinkCFrame,
}

/// The joints of a rig by the part each turns.
pub(super) type Joints = BTreeMap<String, Joint>;

/// How far the end of a limb is from where it rests: studs along the axes of
/// the root and degrees around them.
pub(super) type Spot = [f64; 6];

/// `name` for the other side of the body.
pub(super) fn across(name: &str) -> String {
    let sides = name.replace("Left", "\0").replace("Right", "Left");
    sides.replace('\0', "Right")
}

/// The joints of the characters Roblox makes, by the name of their rig.
pub(super) fn character(rig: &str) -> Option<Joints> {
    let joints = match rig {
        "R15" => &R15[..],
        "R6" => &R6[..],
        _ => return None,
    };
    let sided = |side: f64| {
        joints.iter().map(move |&(name, from, c0, c1)| {
            let named = |name: &str| {
                if side < 0.0 {
                    across(name)
                } else {
                    name.into()
                }
            };
            let at = |[x, y]: [f64; 2]| LinkCFrame {
                position: [side * x, y, 0.0],
                ..LinkCFrame::IDENTITY
            };
            let (from, c0, c1) = (named(from), at(c0), at(c1));
            (named(name), Joint { from, c0, c1 })
        })
    };
    Some(sided(-1.0).chain(sided(1.0)).collect())
}

/// What `joint` hangs from, the root first.
pub(super) fn chain(joints: &Joints, joint: &str) -> Vec<String> {
    let above = |name: &String| joints.get(name).map(|joint| joint.from.clone());
    let mut above = std::iter::successors(above(&joint.to_string()), above)
        .take(joints.len())
        .collect::<Vec<_>>();
    above.reverse();
    above
}

/// Where `part` is from the root when each joint is turned as `turned` says.
fn place(joints: &Joints, part: &str, turned: &dyn Fn(&str) -> LinkCFrame) -> LinkCFrame {
    let mut at = LinkCFrame::IDENTITY;
    let parts = chain(joints, part);
    for part in parts.iter().map(String::as_str).chain([part]) {
        if let Some(joint) = joints.get(part) {
            at = at
                .then(joint.c0)
                .then(turned(part))
                .then(joint.c1.inverse());
        }
    }
    at
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// `a` with `by` times `b` added.
fn plus(a: [f64; 3], b: [f64; 3], by: f64) -> [f64; 3] {
    [0, 1, 2].map(|axis| a[axis] + by * b[axis])
}

fn length(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

fn unit(a: [f64; 3]) -> [f64; 3] {
    a.map(|part| part / length(a).max(1e-9))
}

/// What is left of `a` square to the unit `along`.
fn beside(a: [f64; 3], along: [f64; 3]) -> [f64; 3] {
    plus(a, along, -dot(a, along))
}

fn turn_of(columns: [[f64; 3]; 3]) -> LinkCFrame {
    LinkCFrame {
        position: [0.0; 3],
        rotation: [0, 1, 2].map(|row| columns.map(|column| column[row])),
    }
}

/// The turn whose first axis is `along` and whose second is near `side`.
fn facing(along: [f64; 3], side: [f64; 3]) -> LinkCFrame {
    let x = unit(along);
    let sides = [side, [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]].map(|side| beside(side, x));
    let y = sides.into_iter().find(|side| length(*side) > 1e-3);
    let y = unit(y.unwrap_or_default());
    turn_of([x, y, cross(x, y)])
}

/// `a` turned by `angle` around the unit `axis`.
fn around(axis: [f64; 3], angle: f64, a: [f64; 3]) -> [f64; 3] {
    let along = plus([0.0; 3], axis, dot(a, axis));
    let turned = plus(along, beside(a, axis), angle.cos());
    plus(turned, cross(axis, a), angle.sin())
}

/// The turns of the joints of the limb that ends in `end` with `end` at `spot`,
/// and how many studs it falls short. The two parts above `end` bend and it keeps
/// its own turn; where only one leads to it, the tip of `end` is at `spot`.
/// None for a part that hangs from the body.
pub(super) fn reach(
    joints: &Joints,
    end: &str,
    turned: &dyn Fn(&str) -> LinkCFrame,
    spot: Spot,
) -> Option<(Vec<(String, LinkCFrame)>, f64)> {
    let carried = |part: &str| joints.values().filter(|joint| joint.from == part).count();
    let parts = chain(joints, end);
    let limb = (parts.iter().rev().map(String::as_str))
        .take_while(|part| joints.contains_key(*part) && carried(part) == 1)
        .take(2)
        .collect::<Vec<_>>();
    let (upper, lower) = match limb[..] {
        [lower, upper] => (upper, lower),
        [upper] => (upper, end),
        _ => return None,
    };
    let rest = |part: &str| place(joints, part, &|_| LinkCFrame::IDENTITY);
    let own = |part: &str| rest(part).then(joints[part].c1).position;
    let tip = match lower == end {
        true => LinkCFrame {
            position: joints[end].c1.position.map(|at| -at),
            ..LinkCFrame::IDENTITY
        },
        false => joints[end].c1,
    };
    let [x, y, z, rx, ry, rz] = spot;
    let turn = LinkCFrame {
        position: [0.0; 3],
        rotation: rotation_rows([rx, ry, rz], [0, 1, 2]),
    };
    let still = rest(end);
    let ended = LinkCFrame {
        position: plus(still.position, [x, y, z], 1.0),
        rotation: turn.then(still).rotation,
    };
    let base = place(joints, &joints[upper].from, turned);
    let hip = base.then(joints[upper].c0).position;
    let goal = plus(ended.then(tip).position, hip, -1.0);
    let thigh = plus(own(lower), own(upper), -1.0);
    let shin = plus(still.then(tip).position, own(lower), -1.0);

    // A limb that hangs down bends around X, a knee ahead and an elbow back
    // where none is bent at rest. One that stands out bends as it is bent at
    // rest, or else upward.
    let straight = unit(plus(thigh, shin, 1.0));
    let bent = beside(thigh, straight);
    let least = 0.02 * length(plus(thigh, shin, 1.0));
    let hinge = if straight[1].abs() > 0.8 {
        let elbow = end.contains("Hand") || end.contains("Arm");
        let back = if bent[2].abs() > least {
            bent[2] > 0.0
        } else {
            elbow
        };
        [if back { 1.0 } else { -1.0 }, 0.0, 0.0]
    } else {
        let side = if length(bent) > least {
            bent
        } else {
            [0.0, 1.0, 0.0]
        };
        unit(cross(straight, side))
    };
    // How the span from hip to tip goes with the angle of the hinge:
    // fixed + swing * cos(angle - lead) is the product of thigh and shin.
    let fixed = dot(thigh, hinge) * dot(shin, hinge);
    let (level, tilt) = (dot(thigh, shin) - fixed, dot(thigh, cross(hinge, shin)));
    let (swing, lead) = (level.hypot(tilt), tilt.atan2(level));
    let whole = dot(thigh, thigh) + dot(shin, shin);
    let wanted = (dot(goal, goal) - whole) / 2.0 - fixed;
    let angle = lead + (wanted / swing.max(1e-9)).clamp(-1.0, 1.0).acos();
    let short = length(goal) - (whole + 2.0 * (fixed + swing)).sqrt();

    let bend = turn_of(
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(|axis| around(hinge, angle, axis)),
    );
    let from = facing(plus(thigh, around(hinge, angle, shin), 1.0), hinge);
    let body = base.then(rest(&joints[upper].from).inverse()).rotation;
    let hinge = body.map(|row| dot(row, hinge));
    let swung = facing(goal, hinge).then(from.inverse());
    let upper_now = swung.then(rest(upper));
    let lower_now = swung.then(bend).then(rest(lower));
    let joint = |parent: LinkCFrame, part: &str, now: LinkCFrame| {
        let joint = &joints[part];
        let turn = parent.then(joint.c0).inverse().then(now.then(joint.c1));
        let position = [0.0; 3];
        (part.to_string(), LinkCFrame { position, ..turn })
    };
    let mut turns = vec![
        joint(base, upper, upper_now),
        joint(upper_now, lower, lower_now),
    ];
    if lower != end {
        turns.push(joint(lower_now, end, ended));
    }
    Some((turns, short.max(0.0)))
}

/// The spots on the way through `track`, by their time in `ticks` a second. On
/// the ground, at the height it rests at, the end of a limb keeps an even pace;
/// in the air it slows down only where it turns around.
pub(super) fn sampled(track: &[(i64, Spot)], looped: bool, ticks: f64) -> Vec<(i64, Spot)> {
    let slope = |segment: usize, axis: usize| {
        let ((from, a), (to, b)) = (track[segment], track[segment + 1]);
        (b[axis] - a[axis]) / (to - from) as f64
    };
    let last = track.len() - 1;
    let grounded = |segment: usize| {
        [segment, segment + 1]
            .iter()
            .all(|key| track[*key].1[1] == 0.0)
    };
    let closed = looped && last > 0 && track[0].1 == track[last].1;
    let pace = |key: usize, axis: usize| {
        let before = if key > 0 {
            Some(key - 1)
        } else {
            closed.then(|| last - 1)
        };
        let after = if key < last {
            Some(key)
        } else {
            closed.then_some(0)
        };
        let (Some(before), Some(after)) = (before, after) else {
            return 0.0;
        };
        match (grounded(before), grounded(after)) {
            (true, false) => slope(before, axis),
            (false, true) => slope(after, axis),
            _ => {
                let (a, b) = (slope(before, axis), slope(after, axis));
                if a * b <= 0.0 {
                    0.0
                } else {
                    2.0 * a * b / (a + b)
                }
            }
        }
    };
    let mut spots = Vec::new();
    for key in 0..last {
        let ((from, a), (to, b)) = (track[key], track[key + 1]);
        let time = (to - from) as f64;
        let steps = (time / ticks / STEP - 1e-6).ceil().max(1.0) as i64;
        for step in 0..steps {
            let t = step as f64 / steps as f64;
            let spot = std::array::from_fn(|axis| {
                if grounded(key) {
                    return a[axis] + t * (b[axis] - a[axis]);
                }
                let (out, into) = (pace(key, axis) * time, pace(key + 1, axis) * time);
                let (t2, t3) = (t * t, t * t * t);
                (2.0 * t3 - 3.0 * t2 + 1.0) * a[axis]
                    + (t3 - 2.0 * t2 + t) * out
                    + (3.0 * t2 - 2.0 * t3) * b[axis]
                    + (t3 - t2) * into
            });
            spots.push((from + (to - from) * step / steps, spot));
        }
    }
    spots.push(track[last]);
    spots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limb_reaches_the_places_of_its_path() {
        let joints = character("R15").unwrap();
        let torso = LinkCFrame {
            position: [0.0, -0.3, 0.1],
            rotation: rotation_rows([5.0, 20.0, -4.0], [0, 1, 2]),
        };
        for (end, bend, spot) in [
            ("LeftFoot", -1.0, [0.0, 0.0, -0.6, 10.0, 0.0, 0.0]),
            ("RightFoot", -1.0, [0.2, 0.7, 0.3, -30.0, 15.0, 0.0]),
            ("LeftHand", 1.0, [0.3, 1.1, -0.9, 90.0, 0.0, 20.0]),
        ] {
            let bent = |part: &str| match part {
                "LowerTorso" => torso,
                _ => LinkCFrame::IDENTITY,
            };
            let (turns, short) = reach(&joints, end, &bent, spot).unwrap();
            assert_eq!(short, 0.0, "{end}");
            let turned = |part: &str| {
                let turn = turns.iter().find(|(name, _)| name == part);
                turn.map_or_else(|| bent(part), |(_, turn)| *turn)
            };
            let still = place(&joints, end, &|_| LinkCFrame::IDENTITY);
            let there = place(&joints, end, &turned);
            let by = still.inverse().then(there);
            let turn = rotation_rows([spot[3], spot[4], spot[5]], [0, 1, 2]);
            for axis in 0..3 {
                assert!(
                    (by.position[axis] - spot[axis]).abs() < 1e-3,
                    "{end}: {by:?}"
                );
                assert!(
                    (by.rotation[axis][0] - turn[axis][0]).abs() < 1e-3,
                    "{end}: {by:?}"
                );
            }
            let knee = turns[1].1.rotation;
            assert!(
                bend * knee[2][1] > 0.1 && knee[0][1].abs() < 1e-6,
                "{end}: {knee:?}"
            );
        }
        let far = [0.0, 0.0, -2.0, 0.0, 0.0, 0.0];
        let (_, short) = reach(&joints, "LeftFoot", &|_| LinkCFrame::IDENTITY, far).unwrap();
        assert!((short - 0.85).abs() < 0.01, "{short}");
        assert!(reach(&joints, "Head", &|_| LinkCFrame::IDENTITY, far).is_none());

        let at = |z: f64, y: f64| [0.0, y, z, 0.0, 0.0, 0.0];
        let stride = [
            (0, at(-0.8, 0.0)),
            (500, at(0.8, 0.0)),
            (750, at(0.0, 0.5)),
            (1000, at(-0.8, 0.0)),
        ];
        let way = sampled(&stride, true, 1000.0);
        let steps = way
            .windows(2)
            .map(|pair| (pair[0].0, pair[1].1[2] - pair[0].1[2], pair[0].1[1]));
        for (time, step, height) in steps {
            match time < 500 {
                true => assert!((step - 0.2).abs() < 1e-9 && height == 0.0, "{time}: {step}"),
                false => assert!(time == 500 || height > 0.0, "{time}: {height}"),
            }
        }
    }
}
