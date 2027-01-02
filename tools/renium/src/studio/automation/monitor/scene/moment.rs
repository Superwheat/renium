//! `rbx perf changing --since`: which things make lamps draw their shadows again
//! in a moment of the game, and how much is left without each.
use super::*;

/// How long the time after `--since` is looked at, and the most of it.
const SECONDS: f64 = 10.0;
const MOST_SECONDS: f64 = 50.0;
/// So many things are named for each step.
const NAMED: usize = 5;
/// Stopping more things is told until so little of the draw calls is left.
const LITTLE: f64 = 0.05;

/// Some frames, by their mean.
#[derive(Deserialize)]
struct Step {
    from: f64,
    /// The draw calls of shadows.
    shadows: f64,
    /// The sides of lamps in view.
    sides: f64,
    /// How many of them draw anew, by the things that make them, each alone.
    sets: Vec<(Vec<usize>, f64)>,
}

impl Step {
    fn due(&self, by: impl Fn(&[usize]) -> bool) -> f64 {
        let sets = self.sets.iter().filter(|(causes, _)| by(causes));
        sets.map(|(_, sides)| sides).fold(0.0, |all, one| all + one)
    }

    /// The draw calls that are left when only things that are `kept` change.
    fn left(&self, kept: &[bool]) -> f64 {
        match self.due(|_| true) {
            0.0 => self.shadows,
            all => self.shadows * self.due(|causes| causes.iter().any(|one| kept[*one])) / all,
        }
    }
}

/// The things in the order in which stopping them helps most, each with the draw
/// calls of a frame that are left then. Several often reach the same lamps, so
/// what adds least beside none is taken back first.
fn order(steps: &[Step], count: usize) -> Vec<(usize, f64)> {
    let left = |kept: &[bool]| {
        let all: f64 = steps.iter().map(|step| step.left(kept)).sum();
        all / steps.len().max(1) as f64
    };
    let mut kept = vec![false; count];
    let mut order = Vec::new();
    while kept.contains(&false) {
        let before = left(&kept);
        let with = |one: usize| {
            let mut kept = kept.clone();
            kept[one] = true;
            left(&kept)
        };
        let free = (0..count).filter(|one| !kept[*one]);
        let (_, least) = free
            .map(|one| (with(one), one))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .expect("one is free");
        kept[least] = true;
        order.push((least, before));
    }
    order.reverse();
    order
}

fn told(steps: &[Step], names: &[(String, String)]) -> Value {
    let whole = steps.iter().map(|step| step.shadows).sum::<f64>() / steps.len().max(1) as f64;
    let line = |step: &Step| {
        let due = step.due(|_| true);
        let mut things = Vec::from_iter((0..names.len()).filter_map(|one| {
            let all = step.due(|causes| causes.contains(&one));
            let alone = step.due(|causes| causes == [one]);
            (all > 0.0).then_some((all, alone, one))
        }));
        things.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.total_cmp(&a.1)));
        let more = things.len().saturating_sub(NAMED);
        let things = things.iter().take(NAMED).map(|(all, alone, one)| {
            format!("{} {all:.0} ({alone:.0} by it alone)", names[*one].0)
        });
        let mut line = format!(
            "{:.1} s: {:.0} draw calls of shadows, {due:.0} of {:.0} sides of lamps drawn again",
            step.from, step.shadows, step.sides
        );
        if due > 0.0 {
            line += &format!(": {}", Vec::from_iter(things).join(", "));
        }
        if more > 0 {
            line += &format!(" and {more} more");
        }
        line
    };
    let mut stopping = Vec::new();
    for (one, left) in order(steps, names.len()) {
        let (name, how) = &names[one];
        stopping.push(format!("{name}: leaves about {left:.0} ({how})"));
        if left <= whole * LITTLE {
            break;
        }
    }
    json!({
        "shadows": format!("{whole:.0} draw calls of shadows in a frame"),
        "steps": Vec::from_iter(steps.iter().map(line)),
        "stopInThisOrder": stopping,
    })
}

pub(super) fn command(args: &MonitorArgs, since: &str) -> Result<Value> {
    #[derive(Deserialize)]
    struct Told {
        steps: Vec<Step>,
        names: Vec<(String, String)>,
    }
    let seconds = args.seconds.unwrap_or(SECONDS);
    ensure!(
        (0.1..=MOST_SECONDS).contains(&seconds) && args.step > 0.0,
        "changing --since takes --seconds 0.1–{MOST_SECONDS}, and a --step above 0"
    );
    let mut client = Client::new(args, None);
    let measured = (|| -> Result<Told> {
        client.scripts.keep_on(args, 0.0)?;
        client.enter(
            false,
            &format!("local function SINCE() {since}\nend"),
            MOMENT,
        )?;
        read(client.ask("moment", &format!("{seconds}, {}", args.step), 0.0)?)
    })();
    let ended = client.leave();
    let mut measured = measured?;
    ended?;
    measured.steps.retain(|step| step.shadows.is_finite());
    let mut told = told(&measured.steps, &measured.names);
    add_held(&mut told, &client.held);
    told.as_object_mut()
        .expect("an object")
        .extend(client.scripts.beside);
    Ok(told)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_covers_the_same_lamps_is_told_in_the_order_that_helps() {
        // A door and a fan reach the same twelve sides, a flag six more.
        let step = |from, sets: &[(&[usize], f64)]| Step {
            from,
            shadows: 180.0,
            sides: 24.0,
            sets: sets
                .iter()
                .map(|(set, sides)| (set.to_vec(), *sides))
                .collect(),
        };
        let steps = [
            step(0.0, &[(&[0, 1], 12.0), (&[2], 6.0)]),
            step(0.5, &[(&[0, 1], 12.0), (&[2], 6.0)]),
        ];
        let names =
            ["Door", "Fan", "Flag"].map(|name| (name.to_owned(), "CFrame 60 a second".to_owned()));
        let told = told(&steps, &names);
        assert_eq!(
            told["steps"][1],
            "0.5 s: 180 draw calls of shadows, 18 of 24 sides of lamps drawn again: Door 12 (0 by it alone), Fan 12 (0 by it alone), Flag 6 (6 by it alone)"
        );
        let stopping = told["stopInThisOrder"].as_array().unwrap();
        assert_eq!(stopping.len(), 3);
        assert!(
            stopping[2].as_str().unwrap().contains(": leaves about 0 ("),
            "{told}"
        );
        // Neither the door nor the fan helps without the other.
        let of = |name: &str| {
            let has = |line: &Value| line.as_str().unwrap().starts_with(name);
            stopping.iter().position(has).unwrap()
        };
        assert_eq!(of("Door").abs_diff(of("Fan")), 1, "{told}");
        assert_eq!(order(&[], 0), []);

        // Each has lamps of its own; the door's are too few to tell of it.
        let alone = [(&[0][..], 1.0), (&[1], 100.0), (&[2], 50.0)];
        let told = super::told(&[step(0.0, &alone)], &names);
        let line = told["steps"][0].as_str().unwrap();
        assert!(
            line.ends_with(
                ": Fan 100 (100 by it alone), Flag 50 (50 by it alone), Door 1 (1 by it alone)"
            ),
            "{line}"
        );
        assert_eq!(
            told["stopInThisOrder"],
            json!([
                "Fan: leaves about 61 (CFrame 60 a second)",
                "Flag: leaves about 1 (CFrame 60 a second)"
            ])
        );
    }
}
