//! `rbx perf scene`: what each thing of a client's view takes of a frame, and
//! `rbx perf changing`: what each that changes by itself makes all others take.
//! The chunk hides things for some frames; here is which, how often, and how
//! sure the difference is.
use super::*;
use crate::bytecode::{parse_path_segments, split_inline_ordinals};
use crate::system::files::atomic_write_file;
use std::collections::VecDeque;
use std::ops::{Range, RangeInclusive};

mod moment;

pub(super) const SCENE: &str = include_str!("scene.luau");
pub(super) const MOMENT: &str = include_str!("moment.luau");
const RUNNER: &str = "perf-scene";
/// How long a look at the largest things takes without `--all`, how much of it
/// finds them, and how often each is measured at least.
const LOOK_SECONDS: f64 = 15.0;
const FINDING: f64 = 0.6;
/// Into so many parts a list is taken apart to find what takes most, and so many
/// things are looked at one by one, which takes no more looks.
const PARTS: usize = 8;
const ONE_BY_ONE: usize = 32;
const LOOK_TURNS: usize = 2;
/// A recording ends by itself after 120 s, so another begins before a request
/// that could last longer than this.
const PART_SECONDS: f64 = 105.0;
/// How long one request to Studio measures: each begins with a look at
/// everything, but little is to be lost with one.
const BATCH_SECONDS: f64 = 6.0;
/// How long one thing is thought to take before any was measured.
const FIRST_TURN_SECONDS: f64 = 0.6;
/// The same where the processor draws, and how long the largest of a list are
/// looked for there: a frame can take a third of a second.
const DRAWN_BATCH_SECONDS: f64 = 15.0;
const DRAWN_FINDING_SECONDS: f64 = 60.0;
/// The kinds that are nothing without shadows. Frames without any are drawn much
/// sooner there, and are enough for all else.
const LIT: [&str; 3] = ["lights", "shadows of lights", "shadows of the sun"];
/// The same for things that change: each waits until the lamps rest again.
const CHANGING_SECONDS: f64 = 30.0;
/// How long it is watched what changes by itself.
const WATCH_SECONDS: f64 = 2.0;
/// The share of what is drawn that is worth a look, and that a thing is taken
/// apart for.
const SMALL: f64 = 0.02;
const LARGE: f64 = 0.1;
/// The share for which a short look goes into what holds others.
const HOLDS_MUCH: f64 = 0.2;
/// Every thing is measured until its noise is this share of a frame or of its
/// own time, or so many times.
const PRECISE: f64 = 0.01;
const OF_ITSELF: f64 = 0.1;
const TURNS: RangeInclusive<usize> = 3..=15;
/// Every turn of a thing that changes is a longer look.
const CHANGING_TURNS: RangeInclusive<usize> = 3..=6;
/// How often nothing is hidden each time that all others are.
const CONTROLS: usize = 6;
/// 99% of the errors are within so many standard deviations. Where hundreds are
/// measured, one in twenty would often be wrong.
const CERTAIN: f64 = 2.58;
/// The middle of some values strays so much more than their mean.
const OF_MIDDLE: f64 = 1.25;
/// The spread of values by the middle of how far each is from the next.
const SPREAD_OF_STEPS: f64 = 1.4826 / std::f64::consts::SQRT_2;

/// What a frame takes the CPU and the GPU, in milliseconds, its draw calls and
/// triangles, and the draw calls of its shadows.
type Amounts = [f64; 5];
const CPU: usize = 0;
const GPU: usize = 1;
const DRAWS: usize = 2;
const TRIANGLES: usize = 3;
const SHADOWS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum List {
    Things,
    Looks,
    Kinds,
    Changing,
}

/// Something that is hidden as one.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Thing {
    list: List,
    name: String,
    things: u64,
    /// What of it changes, and how often.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    beside: String,
    /// What each time without it took less.
    turns: Vec<Amounts>,
    #[serde(skip)]
    numbers: Vec<usize>,
    #[serde(skip)]
    holds: bool,
    #[serde(skip)]
    opened: bool,
    /// What it holds, where that was told with it.
    #[serde(skip)]
    inner: Vec<Thing>,
    /// The share of a frame it was found to take, by one look.
    #[serde(skip)]
    found: Option<f64>,
    /// Whether that look has to do, for others take more: it tells what is drawn
    /// but no time.
    #[serde(skip)]
    counted: bool,
}

impl Thing {
    /// What it takes of `what`, with how far that can be wrong.
    fn cost(&self, what: usize, spread: &Amounts) -> (f64, f64) {
        let values = Vec::from_iter(self.turns.iter().map(|turn| turn[what]));
        let count = values.len() as f64;
        if values.is_empty() {
            return (0.0, f64::INFINITY);
        }
        // One that flickers strays more than the others do.
        let own = match values.len() {
            6.. => spread_of(steps(&values)),
            _ => 0.0,
        };
        let noise = CERTAIN * OF_MIDDLE * spread[what].max(own) / count.sqrt();
        (middle(values), noise.max(self.gap(what)))
    }

    /// How far the two values in the middle are from what is between them: with
    /// two turns, of which something else disturbed one, that is much.
    fn gap(&self, what: usize) -> f64 {
        let mut values = Vec::from_iter(self.turns.iter().map(|turn| turn[what]));
        values.sort_by(f64::total_cmp);
        match values.len() {
            0 => 0.0,
            count => (values[count / 2] - values[(count - 1) / 2]) / 2.0,
        }
    }

    /// The most it surely takes of a frame, on the CPU or the GPU.
    fn surely(&self, spread: &Amounts) -> f64 {
        [CPU, GPU]
            .map(|what| {
                let (cost, noise) = self.cost(what, spread);
                cost - noise
            })
            .into_iter()
            .fold(f64::MIN, f64::max)
    }

    fn drawn(&self, what: usize) -> f64 {
        middle(self.turns.iter().map(|turn| turn[what]).collect()).max(0.0)
    }
}

fn middle(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    match values.len() {
        0 => 0.0,
        count => f64::midpoint(values[(count - 1) / 2], values[count / 2]),
    }
}

/// How far each value is from the one before.
fn steps(values: &[f64]) -> Vec<f64> {
    values
        .windows(2)
        .map(|two| (two[1] - two[0]).abs())
        .collect()
}

fn spread_of(steps: Vec<f64>) -> f64 {
    middle(steps) * SPREAD_OF_STEPS
}

/// Where the things are and are hidden.
trait Stage {
    /// The things that a thing holds.
    fn open(&mut self, number: usize) -> Result<Vec<Thing>>;
    /// What frames without each of these take less, or what they take more when
    /// of all that changes only these do.
    /// A `short` look is enough for what is drawn, and for large times.
    fn without(&mut self, sets: &[Vec<usize>], short: bool) -> Result<Vec<Amounts>>;
    /// What a frame took with everything until now.
    fn whole(&self) -> Amounts;
    /// The seconds since it began.
    fn seconds(&self) -> f64;
    /// How many can be measured in one request.
    fn at_once(&self) -> usize;
    /// Keeps what is known by now, should this end early.
    fn keep(&mut self, survey: &Survey);
}

/// All that was measured, by thing.
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Survey {
    /// The paths that were asked for.
    paths: Vec<String>,
    /// What a frame takes with everything.
    whole: Amounts,
    /// The same frames with nothing hidden, told apart like those of a thing.
    nothing: Vec<Amounts>,
    /// Whether a graphics card drew: without one only what is drawn counts.
    timed: bool,
    /// What each script took of a frame, the most first.
    scripts: Vec<String>,
    things: Vec<Thing>,
    /// What an earlier run that ended early had measured.
    #[serde(skip)]
    before: Vec<Thing>,
}

impl Survey {
    /// How far a single value strays, by the values of one thing after another.
    fn spread(&self) -> Amounts {
        [CPU, GPU, DRAWS, TRIANGLES, SHADOWS].map(|what| {
            let of = |turns: &[Amounts]| {
                let values = Vec::from_iter(turns.iter().map(|turn| turn[what]));
                steps(&values)
            };
            let things = self.things.iter().flat_map(|thing| of(&thing.turns));
            spread_of(of(&self.nothing).into_iter().chain(things).collect())
        })
    }

    fn frame(&self) -> f64 {
        self.whole[CPU].max(self.whole[GPU])
    }

    /// What share of a frame this is, by its time or by what it draws.
    fn share(&self, cost: &Amounts, noise: f64) -> f64 {
        let calls = |of: &Amounts| of[DRAWS] + of[SHADOWS];
        let drawn = calls(cost) / calls(&self.whole).max(1.0);
        let triangles = cost[TRIANGLES] / self.whole[TRIANGLES].max(1.0);
        let time = match self.timed {
            true => (cost[CPU].max(cost[GPU]) - noise) / self.frame().max(0.1),
            false => 0.0,
        };
        drawn.max(triangles).max(time)
    }

    /// How often a thing is measured. What is drawn is known after one look.
    fn turns(&self, list: List) -> RangeInclusive<usize> {
        match list {
            _ if !self.timed => 1..=1,
            List::Changing => CHANGING_TURNS,
            _ => TURNS,
        }
    }

    fn is_known(&self, thing: &Thing, spread: &Amounts) -> bool {
        let precise = self.frame() * PRECISE;
        let known = |what: &usize| {
            let (cost, noise) = thing.cost(*what, spread);
            noise <= precise.max(cost * OF_ITSELF)
        };
        let turns = self.turns(thing.list);
        thing.turns.len() >= *turns.end()
            || thing.turns.len() >= *turns.start() && [CPU, GPU].iter().all(known)
    }

    fn add(&mut self, things: Vec<Thing>) -> Range<usize> {
        let from = self.things.len();
        for mut thing in things {
            let same = |old: &Thing| (old.list, &old.name) == (thing.list, &thing.name);
            if let Some(at) = self.before.iter().position(same) {
                thing.turns = self.before.swap_remove(at).turns;
            }
            self.things.push(thing);
        }
        from..self.things.len()
    }

    /// Hides nothing for as long as others are hidden: what that seems to take
    /// is the noise.
    fn control(&mut self, stage: &mut impl Stage, among: usize) -> Result<()> {
        if !self.timed {
            return Ok(());
        }
        let count = match self.things.first().map(|thing| thing.list) {
            Some(List::Changing) => 1,
            _ => CONTROLS.min(1 + among / 8),
        };
        let turns = stage.without(&vec![Vec::new(); count], false)?;
        self.nothing.extend(turns);
        self.whole = stage.whole();
        Ok(())
    }

    /// Measures these things once more each.
    fn turn(&mut self, stage: &mut impl Stage, due: &[usize], short: bool) -> Result<()> {
        for due in due.chunks(stage.at_once()) {
            let sets = Vec::from_iter(due.iter().map(|at| self.things[*at].numbers.clone()));
            for (at, turn) in due.iter().zip(stage.without(&sets, short)?) {
                self.things[*at].turns.push(turn);
            }
            self.whole = stage.whole();
            stage.keep(self);
        }
        Ok(())
    }

    /// What a thing holds, as things of their own.
    fn open(&mut self, stage: &mut impl Stage, at: usize) -> Result<Range<usize>> {
        self.things[at].opened = true;
        let told = std::mem::take(&mut self.things[at].inner);
        if !told.is_empty() {
            return Ok(self.add(told));
        }
        let inner = match self.things[at].numbers[..] {
            [number] if self.things[at].list == List::Things => stage.open(number)?,
            _ => Vec::new(),
        };
        Ok(self.add(inner))
    }

    /// Measures every thing until it is known: what only holds others with all
    /// that it holds, and what takes much piece by piece too.
    fn every(&mut self, stage: &mut impl Stage, until: f64) -> Result<()> {
        let mut at = 0;
        while at < self.things.len() {
            if self.things[at].holds {
                self.open(stage, at)?;
            }
            at += 1;
        }
        let mut backwards = false;
        loop {
            let spread = self.spread();
            let mut due = Vec::from_iter(
                (0..self.things.len()).filter(|at| !self.is_known(&self.things[*at], &spread)),
            );
            if stage.seconds() > until || due.is_empty() && until.is_infinite() {
                return Ok(());
            }
            // All are sure, and there is time to make them surer.
            if due.is_empty() {
                due.extend(0..self.things.len());
            }
            // Backwards every second time, so what grows meanwhile evens out.
            if backwards {
                due.reverse();
            }
            backwards = !backwards;
            self.control(stage, due.len())?;
            self.turn(stage, &due, false)?;
            let spread = self.spread();
            for at in 0..self.things.len() {
                let thing = &self.things[at];
                let large = match self.timed {
                    true => thing.surely(&spread) > self.frame() * LARGE,
                    false => self.share(&thing.turns[0], 0.0) > LARGE,
                };
                let large = large && thing.turns.len() >= *self.turns(thing.list).start();
                if large && !thing.opened {
                    self.open(stage, at)?;
                }
            }
        }
    }
    /// Finds what takes most of the models and looks: parts of a list are hidden
    /// first, which lead to the things that matter. The others of a list are
    /// measured together.
    fn largest(&mut self, stage: &mut impl Stage, until: f64) -> Result<()> {
        const LISTS: [List; 2] = [List::Things, List::Looks];
        let split = |set: Vec<usize>| {
            let size = match set.len() {
                ..=ONE_BY_ONE => 1,
                count => count.div_ceil(PARTS),
            };
            let parts = set.chunks(size);
            Vec::from_iter(parts.map(<[usize]>::to_vec))
        };
        // What holds all there is needs no look.
        let mut first = [const { Vec::new() }; 2];
        for at in 0..self.things.len() {
            let Some(list) = LISTS.iter().position(|list| *list == self.things[at].list) else {
                continue;
            };
            let inner = match self.things[at].holds {
                true => self.open(stage, at)?,
                false => 0..0,
            };
            match inner.is_empty() {
                true => first[list].push(at),
                false => first[list].extend(inner),
            }
        }
        let mut sets = VecDeque::from_iter(first.into_iter().flat_map(split));
        let mut small = Vec::new();
        while !sets.is_empty() && stage.seconds() < until {
            let now = Vec::from_iter(sets.drain(..sets.len().min(stage.at_once())));
            let numbers = |set: &Vec<usize>| {
                let numbers = set.iter().flat_map(|at| &self.things[*at].numbers);
                numbers.copied().collect()
            };
            let hidden = Vec::from_iter(now.iter().map(numbers));
            let costs = stage.without(&hidden, true)?;
            self.whole = stage.whole();
            let spread = self.spread();
            // An eighth as many frames stray three times as much.
            let noise = 3.0 * CERTAIN * spread[CPU].max(spread[GPU]);
            for (set, cost) in now.into_iter().zip(costs) {
                let share = self.share(&cost, noise);
                if share < SMALL {
                    small.extend(set);
                } else if set.len() > 1 {
                    sets.extend(split(set));
                } else {
                    let at = set[0];
                    let inner = match self.things[at].holds && share > HOLDS_MUCH {
                        true => self.open(stage, at)?,
                        false => 0..0,
                    };
                    match inner.is_empty() {
                        true => {
                            self.things[at].found = Some(share);
                            self.things[at].turns.push(cost);
                        }
                        false => sets.extend(split(inner.collect())),
                    }
                }
            }
        }
        let late = Vec::from_iter(sets.into_iter().flatten());
        let lumps = [
            ("smaller ones together", small),
            ("more together, for which the time was too short", late),
        ];
        for ((which, all), list) in lumps.iter().flat_map(|lump| LISTS.map(|list| (lump, list))) {
            let of_list = |at: &&usize| self.things[**at].list == list;
            let rest = Vec::from_iter(all.iter().filter(of_list));
            let numbers = |at: &&usize| self.things[**at].numbers.clone();
            let things = rest.iter().map(|at| self.things[**at].things).sum();
            if !rest.is_empty() {
                self.things.push(Thing {
                    list,
                    name: format!("{} {which}", rest.len()),
                    things,
                    beside: String::new(),
                    turns: Vec::new(),
                    numbers: rest.iter().flat_map(numbers).collect(),
                    holds: false,
                    opened: true,
                    inner: Vec::new(),
                    found: Some(0.0),
                    counted: false,
                });
            }
        }
        Ok(())
    }

    /// Measures what was found to take most, again and again until the time is
    /// up.
    fn look(&mut self, stage: &mut impl Stage, seconds: f64, top: usize) -> Result<()> {
        self.control(stage, 16)?;
        let finding = match self.timed {
            true => seconds * FINDING,
            false => DRAWN_FINDING_SECONDS,
        };
        self.largest(stage, stage.seconds() + finding)?;
        self.things
            .retain(|thing| thing.list == List::Kinds || thing.found.is_some());
        self.things
            .sort_by(|a, b| b.found.unwrap_or(1.0).total_cmp(&a.found.unwrap_or(1.0)));
        let mut listed = [0; 2];
        let timed = self.timed;
        self.things.retain_mut(|thing| {
            if thing.found.is_none_or(|share| share <= 0.0) {
                return true;
            }
            thing.counted = timed && listed.iter().sum::<usize>() >= top;
            if timed && !thing.counted {
                thing.turns.clear();
            }
            let listed = &mut listed[usize::from(thing.list == List::Looks)];
            *listed += 1;
            *listed <= top
        });
        let mut backwards = false;
        loop {
            let spread = self.spread();
            let few = |thing: &Thing| {
                let turns = *self.turns(thing.list).start();
                let disturbed = |what: &usize| {
                    let (_, noise) = thing.cost(*what, &spread);
                    noise > 0.0 && noise <= thing.gap(*what)
                };
                thing.turns.len() < LOOK_TURNS.min(turns)
                    || thing.turns.len() < turns && [CPU, GPU].iter().any(disturbed)
            };
            let goes_on = self.timed && stage.seconds() < seconds;
            let mut due = Vec::from_iter(0..self.things.len());
            due.retain(|at| !self.things[*at].counted);
            if !goes_on {
                due.retain(|at| few(&self.things[*at]));
            }
            if due.is_empty() {
                break;
            }
            if backwards {
                due.reverse();
            }
            backwards = !backwards;
            self.control(stage, due.len())?;
            let unlit = |at: &usize| !self.timed && !LIT.contains(&self.things[*at].name.as_str());
            let (unlit, lit): (Vec<_>, Vec<_>) = due.into_iter().partition(unlit);
            self.turn(stage, &unlit, true)?;
            self.turn(stage, &lit, false)?;
        }
        Ok(())
    }
}

/// What a chunk of the scene answered.
fn read<T: serde::de::DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).context("Studio told the things of the scene in another form")
}

/// The things of a list as the chunk tells them.
fn things(told: Value, list: List) -> Result<Vec<Thing>> {
    #[derive(Deserialize)]
    struct Told {
        number: usize,
        name: String,
        things: u64,
        holds: bool,
        #[serde(default)]
        beside: String,
        #[serde(default)]
        inner: Value,
    }
    // An empty table of Luau is told as an object.
    if told.is_null() || told.as_object().is_some_and(Map::is_empty) {
        return Ok(Vec::new());
    }
    let told: Vec<Told> = read(told)?;
    let thing = |told: Told| -> Result<Thing> {
        Ok(Thing {
            list,
            inner: things(told.inner, list)?,
            name: told.name,
            things: told.things,
            beside: told.beside,
            turns: Vec::new(),
            numbers: vec![told.number],
            holds: told.holds,
            opened: false,
            found: None,
            counted: false,
        })
    };
    told.into_iter().map(thing).collect()
}

/// The client of a Play.
struct Client<'a> {
    args: &'a MonitorArgs,
    began: Instant,
    changing: bool,
    /// Whether lamps and particles are out until shadows are counted.
    dark: bool,
    /// What changes and is nothing that could be hidden.
    others: Value,
    /// What a frame takes as the game runs by itself.
    running: Amounts,
    /// How long one thing took to measure.
    turn_seconds: f64,
    whole: Amounts,
    /// How many looks each amount of the whole comes from.
    wholes: Amounts,
    moved: f64,
    held: Value,
    scripts: Scripts,
    file: Option<&'a Path>,
    kept: Instant,
}

impl<'a> Client<'a> {
    fn new(args: &'a MonitorArgs, file: Option<&'a Path>) -> Self {
        let changing = args.action == "changing";
        Self {
            args,
            began: Instant::now(),
            changing,
            dark: false,
            others: Value::Null,
            running: [0.0; 5],
            turn_seconds: if changing {
                CHANGING_SECONDS
            } else {
                FIRST_TURN_SECONDS
            },
            whole: [0.0; 5],
            wholes: [0.0; 5],
            moved: 0.0,
            held: Value::Null,
            scripts: Scripts::default(),
            file,
            kept: Instant::now(),
        }
    }

    /// Runs what looks at the scene, which answers until `collect` stops it.
    fn enter(&mut self, dark: bool, before: &str, after: &str) -> Result<()> {
        let timed = !self.scripts.undrawn;
        let code = format!("local TIMED, DARK = {timed}, {dark} {before} {SCENE} {after}");
        run_with(
            self.args,
            false,
            json!({"code": code, "detach": RUNNER, "lifetime": MAX_RUN_SECONDS}),
        )?;
        self.dark = dark;
        Ok(())
    }

    fn leave(&mut self) -> Result<()> {
        let ended = self.scripts.end(self.args);
        let _ = run_with(self.args, false, json!({"collect": RUNNER, "stop": true}));
        ended
    }

    fn ask(&mut self, action: &str, given: &str, lasts: f64) -> Result<Value> {
        self.scripts.keep_on(self.args, lasts)?;
        let code = format!("return shared.reniumScene:Invoke({action:?}, {given})");
        let run = run(self.args, false, &code, 118.0)?;
        if run["held"].is_string() {
            self.held = run["held"].clone();
        }
        Ok(returned_value(&run))
    }
}

impl Stage for Client<'_> {
    fn open(&mut self, number: usize) -> Result<Vec<Thing>> {
        let mut told = self.ask("open", &number.to_string(), 1.0)?;
        things(told["things"].take(), List::Things)
    }

    fn without(&mut self, sets: &[Vec<usize>], short: bool) -> Result<Vec<Amounts>> {
        #[derive(Deserialize)]
        struct Told {
            less: Vec<Amounts>,
            whole: Amounts,
            moved: f64,
            seconds: f64,
        }
        let given = format!("{}, {short}", luau_literal(&json!(sets)));
        let action = if self.changing { "alone" } else { "without" };
        let told: Told = read(self.ask(action, &given, sets.len() as f64 * self.turn_seconds)?)?;
        self.dark &= short;
        let count = sets.len() as f64;
        self.turn_seconds = told.seconds / count;
        self.moved = self.moved.max(told.moved);
        // Shadows are off in a short look at what the processor draws.
        let known = if short && self.scripts.undrawn {
            SHADOWS
        } else {
            told.whole.len()
        };
        for (what, now) in told.whole.into_iter().enumerate().take(known) {
            self.wholes[what] += count;
            self.whole[what] += (now - self.whole[what]) * count / self.wholes[what];
        }
        Ok(told.less)
    }

    fn whole(&self) -> Amounts {
        self.whole
    }

    fn seconds(&self) -> f64 {
        self.began.elapsed().as_secs_f64()
    }

    fn at_once(&self) -> usize {
        let seconds = match self.changing {
            true => CHANGING_SECONDS,
            false if self.scripts.undrawn => DRAWN_BATCH_SECONDS,
            false => BATCH_SECONDS,
        };
        ((seconds / self.turn_seconds) as usize).clamp(1, 200)
    }

    fn keep(&mut self, survey: &Survey) {
        const EVERY: Duration = Duration::from_secs(5);
        if let Some(file) = self.file
            && self.kept.elapsed() > EVERY
        {
            let _ = survey.save(file);
            self.kept = Instant::now();
        }
    }
}

impl Survey {
    fn save(&self, file: &Path) -> Result<()> {
        atomic_write_file(file, &serde_json::to_vec(self)?)
    }
}

/// What the scripts take meanwhile, by Studio's own profile of them, which adds
/// little to a frame.
#[derive(Default)]
struct Scripts {
    since: Option<Instant>,
    /// Whether nothing is drawn here by a graphics card.
    undrawn: bool,
    /// How many frames were measured, and what each script took of them.
    frames: f64,
    took: BTreeMap<String, f64>,
    /// What else can explain the numbers.
    beside: Map<String, Value>,
}

impl Scripts {
    /// One recording takes two minutes at most, so another goes on after it.
    fn keep_on(&mut self, args: &MonitorArgs, lasts: f64) -> Result<()> {
        let goes_on = |since: Instant| since.elapsed().as_secs_f64() + lasts < PART_SECONDS;
        if self.since.is_some_and(goes_on) {
            return Ok(());
        }
        self.end(args)?;
        let start = Parameters {
            ready: self.undrawn,
            ..recorded(args, false, "start")
        };
        let answer = ask(&args.bridge, &start)?;
        if !self.undrawn && !answer["undrawn"].is_null() {
            // Nothing is drawn yet: the next request begins that.
            self.undrawn = true;
            return Ok(());
        }
        // Frames that the processor draws take several times as long while the
        // server is recorded, and no script is told there.
        if !self.undrawn {
            ask(&args.bridge, &recorded(args, true, "start"))?;
        }
        self.since = Some(Instant::now());
        Ok(())
    }

    fn end(&mut self, args: &MonitorArgs) -> Result<()> {
        if self.since.take().is_none() {
            return Ok(());
        }
        let stop = |server| ask(&args.bridge, &recorded(args, server, "stop"));
        let client = stop(false);
        let server = match self.undrawn {
            true => Ok(Value::Null),
            false => stop(true),
        };
        let (client, server) = (client?, server?);
        let number = |value: &Value| value.as_f64().unwrap_or(0.0);
        let frames = number(&client["heartbeat"]["fps"]) * number(&client["seconds"]);
        self.frames += frames;
        // A server in a process of its own takes nothing of this one's frames.
        let shared = Some((&server, "server: ")).filter(|_| server["shared"] == true);
        for (side, before) in [(&client, "")].into_iter().chain(shared) {
            for script in side["scripts"].as_array().into_iter().flatten() {
                let name = script["script"].as_str().unwrap_or_default();
                if name.contains("__Renium") {
                    continue;
                }
                let took = self.took.entry(format!("{before}{name}")).or_default();
                *took += number(&script["ms"]) * frames;
            }
        }
        for key in ["viewport", "others", "errors", "scriptsMissing"] {
            if client[key].is_string() {
                self.beside.insert(key.into(), client[key].clone());
            }
        }
        Ok(())
    }

    /// Each script with its time in a frame. The profile looks once in a
    /// millisecond, so what it saw a script do is as sure as any count.
    fn lines(&self) -> Vec<String> {
        let line = |(name, took): (&String, &f64)| {
            let [ms, noise] = [*took, CERTAIN * took.sqrt()].map(|all| all / self.frames.max(1.0));
            (*took, format!("{name}: CPU {}", with_noise(ms, noise)))
        };
        let mut lines = Vec::from_iter(self.took.iter().map(line));
        lines.sort_by(|a, b| b.0.total_cmp(&a.0));
        lines.into_iter().map(|(_, line)| line).collect()
    }
}

fn recorded(args: &MonitorArgs, server: bool, action: &str) -> Parameters {
    Parameters {
        action: action.into(),
        seconds: (action == "start").then_some(120.0),
        player: args.player.clone().filter(|_| !server),
        server,
        draw: Some(!server),
        scripts_only: action == "start",
        stopped_by: (action == "start").then(std::process::id),
        size: (args.drawn_size().ok().flatten()).filter(|_| action == "start" && !server),
        ..Default::default()
    }
}

/// Milliseconds with how far they can be wrong, or that they are too few to
/// tell from none.
fn with_noise(ms: f64, noise: f64) -> String {
    let rounded = |ms: f64| (ms * 100.0).round() / 100.0;
    match ms > noise {
        true => format!("{} ±{} ms", rounded(ms), rounded(noise).max(0.01)),
        false => format!("under {} ms", rounded(ms.max(0.0) + noise).max(0.01)),
    }
}

impl Survey {
    /// The things of a list, the largest surely first, with what each takes.
    fn lines(&self, list: List, top: usize) -> Vec<String> {
        let spread = self.spread();
        let mut things = Vec::from_iter(
            (self.things.iter()).filter(|thing| thing.list == list && !thing.turns.is_empty()),
        );
        things.sort_by(|a, b| {
            let size = |thing: &Thing| {
                let first = match self.timed {
                    // After all that were timed.
                    true if thing.counted => f64::MIN,
                    true => thing.surely(&spread),
                    false => self.share(&thing.turns[0], 0.0),
                };
                (first, thing.drawn(DRAWS))
            };
            let ((a, a_draws), (b, b_draws)) = (size(a), size(b));
            b.total_cmp(&a).then(b_draws.total_cmp(&a_draws))
        });
        let line = |thing: &&Thing| {
            let [gpu, cpu] = [GPU, CPU].map(|what| {
                let (cost, noise) = thing.cost(what, &spread);
                with_noise(cost, noise)
            });
            let [draws, triangles, shadows] =
                [DRAWS, TRIANGLES, SHADOWS].map(|what| thing.drawn(what).round());
            let mut line = format!("{}: ", thing.name);
            if self.timed && !thing.counted {
                line += &format!("GPU {gpu}, CPU {cpu}, ");
            }
            line += &format!("{draws} draw calls, {triangles} triangles");
            if shadows >= 1.0 {
                line += &format!(", {shadows} draw calls of shadows");
            }
            let count = (thing.things != 1).then(|| format!("{} things", thing.things));
            let beside = Some(&thing.beside).filter(|beside| !beside.is_empty());
            let counted = thing.counted.then(|| "not timed".into());
            let more = Vec::from_iter(count.into_iter().chain(beside.cloned()).chain(counted));
            match more.is_empty() {
                true => line,
                false => format!("{line} ({})", more.join("; ")),
            }
        };
        things.iter().take(top).map(line).collect()
    }

    /// What a frame takes with everything, and what hiding nothing seems to
    /// take, which shows how far the other numbers can be trusted.
    fn view(&self, whole: &Amounts) -> String {
        let amount = |all: &Amounts| {
            let [draws, triangles, shadows] =
                [DRAWS, TRIANGLES, SHADOWS].map(|what| all[what].round());
            format!("{draws} draw calls, {triangles} triangles, {shadows} draw calls of shadows")
        };
        let ms = |ms: f64| (ms * 100.0).round() / 100.0;
        match self.timed {
            true => format!(
                "GPU {} ms, CPU {} ms a frame, {}",
                ms(whole[GPU]),
                ms(whole[CPU]),
                amount(whole)
            ),
            false => amount(whole),
        }
    }

    fn check(&self) -> String {
        let nothing = Thing {
            list: List::Kinds,
            name: String::new(),
            things: 0,
            beside: String::new(),
            turns: self.nothing.clone(),
            numbers: Vec::new(),
            holds: false,
            opened: true,
            inner: Vec::new(),
            found: None,
            counted: false,
        };
        let spread = self.spread();
        let [gpu, cpu] = [GPU, CPU].map(|what| {
            let (cost, noise) = nothing.cost(what, &spread);
            let [cost, noise] = [cost, noise].map(|ms| (ms * 100.0).round() / 100.0 + 0.0);
            format!("{cost} ±{noise} ms")
        });
        format!(
            "hiding nothing, {} times: GPU {gpu}, CPU {cpu}",
            self.nothing.len()
        )
    }
}

/// The paths that were given, or that come from another command with `-`.
fn paths(given: &[PathBuf]) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    for path in given {
        match path.to_str().context("A path of the game is text")? {
            "-" => {
                let lines = crate::app::context::read_stdin_to_string()?;
                let lines = lines.lines().map(str::trim).filter(|line| !line.is_empty());
                paths.extend(lines.map(str::to_owned));
            }
            path => paths.push(path.to_owned()),
        }
    }
    Ok(paths)
}

/// The names on a path and which of several siblings each is, for the chunk.
fn path(text: &String) -> Result<Value> {
    let mut names = parse_path_segments(text)?;
    if names.first().is_some_and(|first| first == "game") {
        names.remove(0);
    }
    let (names, numbers) = split_inline_ordinals(names);
    Ok(json!({"text": text, "names": names, "numbers": numbers}))
}

pub(super) fn command(args: &MonitorArgs) -> Result<Value> {
    if let Some(since) = &args.since {
        return moment::command(args, since);
    }
    let changing = args.action == "changing";
    let mut survey = Survey::default();
    let given = paths(&args.files)?;
    if let Some(file) = &args.resume {
        let read = || -> Result<Survey> { Ok(serde_json::from_slice(&fs::read(file)?)?) };
        survey = read().with_context(|| {
            format!("{} is no list that `rbx perf scene` saved", file.display())
        })?;
        survey.before = std::mem::take(&mut survey.things);
    } else {
        survey.paths = given;
    }
    let every = changing || args.every_thing || !survey.paths.is_empty() || args.resume.is_some();
    let seconds = args.seconds.unwrap_or(match every {
        true => f64::INFINITY,
        false => LOOK_SECONDS,
    });
    ensure!(seconds >= 1.0, "scene takes --seconds from 1 on");
    let top = args.top.unwrap_or(if every { 30 } else { 10 });
    let file = match (&args.out, &args.resume) {
        (Some(file), _) | (None, Some(file)) => Some(std::path::absolute(file)?),
        (None, None) if every && !changing => Some(captures::new_file("scene", "json")?),
        _ => None,
    };
    let mut client = Client::new(args, file.as_deref());
    let measured = client.survey(&mut survey, every.then_some(seconds), seconds, top);
    if client.dark {
        let _ = client.ask("light", "nil", 0.0);
    }
    let ended = client.leave();
    if let Err(error) = &measured
        && survey.things.iter().all(|thing| thing.turns.is_empty())
    {
        return Err(anyhow!("{error:#}"));
    }
    survey.scripts = client.scripts.lines();
    if let Some(file) = &file {
        survey.save(file)?;
    }
    let mut told = json!({"view": survey.view(&survey.whole)});
    if changing {
        told = json!({
            "view": survey.view(&client.running),
            "still": survey.view(&survey.whole),
        });
    }
    if survey.timed {
        told["check"] = json!(survey.check());
    } else {
        told["times"] = json!(format!("left out: {NO_CARD}"));
        if !every {
            told["shadows"] =
                json!("counted for the kinds only: `--all` counts them for each thing");
        }
    }
    for (key, list) in [
        ("models", List::Things),
        ("looks", List::Looks),
        ("kinds", List::Kinds),
        ("changing", List::Changing),
    ] {
        let lines = survey.lines(list, top);
        if !lines.is_empty() {
            told[key] = json!(lines);
        }
    }
    let scripts = Vec::from_iter(survey.scripts.iter().take(top));
    if !scripts.is_empty() {
        told["scripts"] = json!(scripts);
    }
    if client
        .others
        .as_array()
        .is_some_and(|others| !others.is_empty())
    {
        told["alsoChanging"] = client.others.take();
    }
    if let (Some(file), true) = (&file, every) {
        let spread = survey.spread();
        let done = (survey.things.iter()).filter(|thing| survey.is_known(thing, &spread));
        let (done, all) = (done.count(), survey.things.len());
        told["measured"] = json!(match done == all {
            true => format!("all {all} things"),
            false =>
                format!("{done} of {all} things surely: `rbx perf scene --resume FILE` goes on"),
        });
        told["file"] = json!(file);
    }
    if let Err(error) = measured.and(ended) {
        told["stopped"] = json!(format!("{error:#}"));
    }
    if client.moved > 0.1 {
        told["moved"] = json!(format!(
            "The camera moved {:.1} studs meanwhile, so the frames do not show one view; let the game hold it still",
            client.moved
        ));
    }
    add_held(&mut told, &client.held);
    for (key, value) in client.scripts.beside {
        told[key] = value;
    }
    Ok(told)
}

impl Client<'_> {
    fn survey(
        &mut self,
        survey: &mut Survey,
        every: Option<f64>,
        seconds: f64,
        top: usize,
    ) -> Result<()> {
        self.scripts.keep_on(self.args, 0.0)?;
        survey.timed = !self.scripts.undrawn;
        let dark = !survey.timed && !self.changing && every.is_none();
        self.enter(dark, "", "")?;
        let mut told = if self.changing {
            self.ask("changes", &WATCH_SECONDS.to_string(), WATCH_SECONDS)?
        } else {
            let paths: Result<Vec<_>> = survey.paths.iter().map(path).collect();
            self.ask("list", &luau_literal(&json!(paths?)), 5.0)?
        };
        self.running = read(told["now"].take())?;
        survey.whole = self.running;
        if self.changing {
            self.others = told["others"].take();
            survey.add(things(told["things"].take(), List::Changing)?);
            return survey.every(self, every.unwrap_or(seconds));
        }
        let mut listed = Vec::new();
        for (key, list) in [
            ("things", List::Things),
            ("looks", List::Looks),
            ("kinds", List::Kinds),
        ] {
            listed.extend(things(told[key].take(), list)?);
        }
        // One path is looked at with all that is in it.
        if let ([_], [one]) = (&survey.paths[..], &mut listed[..]) {
            one.holds = true;
        }
        survey.add(listed);
        match every {
            Some(until) => survey.every(self, until),
            None => survey.look(self, seconds, top),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name, its own time on the CPU and GPU, its draw calls and what holds it.
    type Known = (&'static str, f64, f64, f64, Option<usize>);

    /// A game with things of known times: what it measures strays by up to
    /// `noise` as a real one does, now and then by much more.
    struct Game {
        all: Vec<Known>,
        noise: f64,
        random: u64,
        requests: usize,
        ends_after: usize,
        kept: usize,
        /// The first thing of each set that was hidden, by request.
        hidden: Vec<Vec<usize>>,
    }

    impl Game {
        fn stray(&mut self) -> f64 {
            self.random = self
                .random
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let share = (self.random >> 40) as f64 / (1u64 << 24) as f64;
            let spike = if self.random >> 58 == 0 { 40.0 } else { 1.0 };
            (share * 2.0 - 1.0) * self.noise * spike
        }

        fn is_in(&self, mut thing: usize, sets: &[usize]) -> bool {
            loop {
                if sets.contains(&thing) {
                    return true;
                }
                match self.all[thing].4 {
                    Some(holder) => thing = holder,
                    None => return false,
                }
            }
        }

        fn thing(&self, number: usize) -> Thing {
            let inner = self.all.iter().filter(|thing| thing.4 == Some(number));
            Thing {
                list: List::Things,
                name: self.all[number].0.into(),
                things: 1,
                beside: String::new(),
                turns: Vec::new(),
                numbers: vec![number],
                holds: inner.count() > 2,
                opened: false,
                inner: Vec::new(),
                found: None,
                counted: false,
            }
        }
    }

    impl Stage for Game {
        fn open(&mut self, number: usize) -> Result<Vec<Thing>> {
            let held = |at: &usize| self.all[*at].4 == Some(number);
            Ok((0..self.all.len())
                .filter(held)
                .map(|at| self.thing(at))
                .collect())
        }

        fn without(&mut self, sets: &[Vec<usize>], _: bool) -> Result<Vec<Amounts>> {
            self.requests += 1;
            ensure!(self.requests <= self.ends_after, "the Play is over");
            let first = sets.iter().filter_map(|set| set.first());
            self.hidden.push(first.copied().collect());
            let less = |set: &Vec<usize>| {
                let mut less = [0.0; 5];
                for at in 0..self.all.len() {
                    if self.is_in(at, set) {
                        less[CPU] += self.all[at].1;
                        less[GPU] += self.all[at].2;
                        less[DRAWS] += self.all[at].3;
                    }
                }
                less
            };
            let mut all = Vec::from_iter(sets.iter().map(less));
            for less in &mut all {
                less[CPU] += self.stray();
                less[GPU] += self.stray();
            }
            Ok(all)
        }

        fn whole(&self) -> Amounts {
            let mut whole = [2.0, 1.0, 50.0, 0.0, 0.0];
            for (_, cpu, gpu, draws, _) in &self.all {
                whole[CPU] += cpu;
                whole[GPU] += gpu;
                whole[DRAWS] += draws;
            }
            whole
        }

        fn seconds(&self) -> f64 {
            self.requests as f64
        }

        fn at_once(&self) -> usize {
            20
        }

        fn keep(&mut self, _: &Survey) {
            self.kept += 1;
        }
    }

    fn game(ends_after: usize) -> Game {
        let mut all = vec![
            ("Workspace", 0.0, 0.0, 0.0, None),
            ("Workspace.Hall", 0.0, 0.0, 0.0, Some(0)),
            ("Workspace.Hall.Wall", 0.4, 2.0, 1.0, Some(1)),
            ("Workspace.Hall.Lamps", 1.5, 0.3, 0.0, Some(0)),
            ("Workspace.Dust", 0.0, 0.0, 300.0, Some(0)),
        ];
        all.extend((0..200).map(|_| ("Workspace.Small", 0.002, 0.001, 0.1, Some(0))));
        Game {
            all,
            noise: 0.06,
            random: 7,
            requests: 0,
            ends_after,
            kept: 0,
            hidden: Vec::new(),
        }
    }

    fn survey(game: &Game) -> Survey {
        let mut survey = Survey {
            timed: true,
            whole: game.whole(),
            ..Default::default()
        };
        survey.add(vec![game.thing(0)]);
        survey
    }

    #[test]
    fn every_thing_is_measured_and_its_noise_holds_what_it_really_takes() {
        let mut game = game(usize::MAX);
        let mut all = survey(&game);
        all.every(&mut game, f64::INFINITY).unwrap();
        assert_eq!(
            all.things.len(),
            game.all.len(),
            "also what a large one holds"
        );
        assert!(game.kept > 0);
        let spread = all.spread();
        let mut wrong = 0;
        for thing in &all.things {
            assert!(all.is_known(thing, &spread));
            let number = thing.numbers[0];
            let own = |value: fn(&Known) -> f64| {
                let inside = (0..game.all.len()).filter(|at| game.is_in(*at, &[number]));
                inside.map(|at| value(&game.all[at])).sum::<f64>()
            };
            for (what, real) in [(CPU, own(|thing| thing.1)), (GPU, own(|thing| thing.2))] {
                let (cost, noise) = thing.cost(what, &spread);
                wrong += usize::from((cost - real).abs() > noise);
            }
        }
        assert!(
            wrong <= 8,
            "{wrong} of {} are further off than they say",
            all.things.len() * 2
        );
        let lines = all.lines(List::Things, 4);
        assert!(lines[0].starts_with("Workspace: "), "{lines:?}");
        let hall = |line: &String| line.starts_with("Workspace.Hall");
        assert!(lines[1..3].iter().all(hall), "{lines:?}");
        assert!(lines[3].starts_with("Workspace.Hall.Lamps: "), "{lines:?}");
        assert!(
            all.check().starts_with("hiding nothing, "),
            "{}",
            all.check()
        );
        assert!(!all.nothing.is_empty(), "its own noise is measured too");
    }

    #[test]
    fn what_takes_little_stays_whole_and_every_second_turn_goes_backwards() {
        let mut game = game(usize::MAX);
        game.noise = 0.0;
        game.all = vec![
            ("Workspace", 0.0, 0.0, 0.0, None),
            ("Workspace.Hall", 5.0, 3.0, 0.0, Some(0)),
            ("Workspace.Hall.Wall", 1.0, 2.0, 0.0, Some(1)),
            ("Workspace.Hut", 0.0, 0.0, 0.0, Some(0)),
            ("Workspace.Hut.Door", 0.01, 0.01, 0.0, Some(3)),
            ("Workspace.Rock", 0.01, 0.01, 0.0, Some(0)),
        ];
        let mut all = survey(&game);
        all.whole = [0.0; 5];
        all.turn(&mut game, &[0], false).unwrap();
        assert_eq!(all.whole, game.whole(), "what a frame takes by now");
        (all.whole, all.things[0].turns) = ([0.0; 5], Vec::new());
        all.control(&mut game, 1).unwrap();
        assert_eq!(all.whole, game.whole());
        game.hidden.clear();
        all.every(&mut game, f64::INFINITY).unwrap();
        let named = |name: &str| all.things.iter().any(|thing| thing.name == name);
        assert!(named("Workspace.Hall.Wall") && !named("Workspace.Hut.Door"));
        let turns = Vec::from_iter(game.hidden.iter().filter(|turn| turn.len() > 1));
        let mut second = turns[1].clone();
        second.retain(|at| turns[0].contains(at));
        second.reverse();
        assert_eq!(second, *turns[0]);
    }

    #[test]
    fn the_scripts_of_a_game_are_told_by_what_they_take_of_a_frame() {
        let took = [("Pets", 400.0), ("server: Shop", 900.0), ("Quiet", 0.5)];
        let scripts = Scripts {
            frames: 100.0,
            took: took.map(|(name, took)| (name.to_owned(), took)).into(),
            ..Default::default()
        };
        assert_eq!(
            scripts.lines(),
            [
                "server: Shop: CPU 9 \u{b1}0.77 ms",
                "Pets: CPU 4 \u{b1}0.52 ms",
                "Quiet: CPU under 0.02 ms",
            ]
        );
    }

    #[test]
    fn a_list_that_was_interrupted_goes_on_where_it_was() {
        let mut first = game(9);
        let mut all = survey(&first);
        let ended = all.every(&mut first, f64::INFINITY).unwrap_err();
        assert_eq!(ended.to_string(), "the Play is over");
        let measured: usize = all.things.iter().map(|thing| thing.turns.len()).sum();
        assert!(measured > 0);
        let saved = serde_json::to_vec(&all).unwrap();
        let mut again: Survey = serde_json::from_slice(&saved).unwrap();
        again.before = std::mem::take(&mut again.things);
        let mut second = game(usize::MAX);
        again.add(vec![second.thing(0)]);
        assert_eq!(again.things[0].turns.len(), all.things[0].turns.len());
        again.every(&mut second, f64::INFINITY).unwrap();
        let mut whole = game(usize::MAX);
        survey(&whole).every(&mut whole, f64::INFINITY).unwrap();
        assert!(
            second.requests < whole.requests,
            "{} {}",
            second.requests,
            whole.requests
        );
    }

    #[test]
    fn a_short_look_finds_what_takes_most_and_measures_the_rest_together() {
        // Something else can disturb the one look at a large thing, so that it goes
        // under: that has to stay rare.
        let mut missed = 0;
        for seed in 1..=200u64 {
            let mut game = game(usize::MAX);
            game.random = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut all = survey(&game);
            all.look(&mut game, 60.0, 5).unwrap();
            let named = |name: &str| all.things.iter().any(|thing| thing.name.ends_with(name));
            assert!(named("Workspace.Dust") && named("smaller ones together"));
            missed += usize::from(!named("Workspace.Hall") || !named("Workspace.Hall.Lamps"));
            assert!(
                all.things
                    .iter()
                    .all(|thing| thing.turns.len() >= LOOK_TURNS)
            );
        }
        assert!(missed < 60, "{missed} of 200");
    }

    #[test]
    fn without_a_graphics_card_one_look_at_each_thing_is_enough() {
        for every in [true, false] {
            let mut game = game(usize::MAX);
            let mut all = survey(&game);
            all.timed = false;
            match every {
                true => all.every(&mut game, f64::INFINITY).unwrap(),
                false => all.look(&mut game, 60.0, 5).unwrap(),
            }
            assert!(all.nothing.is_empty() && all.things.len() > 1);
            assert!(all.things.iter().all(|thing| thing.turns.len() == 1));
            assert!(game.requests < 30, "{}", game.requests);
        }
    }

    #[test]
    fn as_many_looks_as_models_are_told_and_only_the_largest_are_timed() {
        for timed in [true, false] {
            let mut game = game(usize::MAX);
            let mut all = survey(&game);
            all.timed = timed;
            all.add(vec![Thing {
                list: List::Looks,
                ..game.thing(4)
            }]);
            all.look(&mut game, 60.0, 1).unwrap();
            for list in [List::Things, List::Looks] {
                let of_list = |thing: &&Thing| thing.list == list && thing.found > Some(0.0);
                let found = Vec::from_iter(all.things.iter().filter(of_list));
                assert!(found.len() == 1 && found[0].name == "Workspace.Dust");
            }
            let dust = [List::Things, List::Looks].map(|list| all.lines(list, 5).concat());
            let counted = dust
                .iter()
                .filter(|line| line.contains("Dust: 300 draw calls"));
            assert_eq!(counted.count(), if timed { 1 } else { 2 }, "{dust:?}");
            assert_eq!(dust.concat().contains("not timed"), timed);
        }
    }

    #[test]
    fn without_a_graphics_card_times_say_nothing_of_what_is_large() {
        let all = Survey {
            whole: [300.0, 0.0, 434.0, 17500.0, 308.0],
            ..Default::default()
        };
        let [fans, board] = [[90.0, 0.0, 0.0, 0.0, 0.0], [0.0, 0.0, 118.0, 800.0, 0.0]];
        assert!(all.share(&fans, 0.0) == 0.0 && all.share(&board, 0.0) > LARGE);
    }

    #[test]
    fn what_changes_is_told_with_what_changed_and_the_shadows_it_draws_anew() {
        let told = json!([{
            "number": 1, "name": "Workspace.Fans.Fan", "things": 4, "holds": false,
            "beside": "CFrame 240 a second",
        }]);
        let mut all = Survey {
            timed: true,
            ..Default::default()
        };
        all.add(things(told, List::Changing).unwrap());
        assert!(!all.is_known(&all.things[0], &all.spread()));
        all.things[0].turns = vec![[0.5, 0.9, 4.0, 100.0, 62.0]; 3];
        assert!(all.is_known(&all.things[0], &all.spread()));
        assert_eq!(
            all.lines(List::Changing, 5),
            [
                "Workspace.Fans.Fan: GPU 0.9 ±0.01 ms, CPU 0.5 ±0.01 ms, 4 draw calls, 100 triangles, 62 draw calls of shadows (4 things; CFrame 240 a second)"
            ]
        );
    }

    #[test]
    fn one_disturbed_turn_of_two_makes_a_cost_unsure() {
        let mut thing = game(1).thing(2);
        thing.turns = vec![[11.0, 2.0, 0.0, 0.0, 0.0], [0.0, 2.0, 0.0, 0.0, 0.0]];
        let spread = [0.1; 5];
        assert_eq!(thing.cost(CPU, &spread), (5.5, 5.5));
        assert!(thing.surely(&spread) > 1.0 && thing.cost(GPU, &spread).1 < 0.3);
        thing.turns.push([0.1, 2.0, 0.0, 0.0, 0.0]);
        let (cost, noise) = thing.cost(CPU, &spread);
        assert!(cost < 0.2 && noise < 0.2, "{cost} ±{noise}");

        let all = Survey {
            timed: true,
            whole: [20.0, 5.0, 0.0, 0.0, 0.0],
            ..Default::default()
        };
        assert!(all.is_known(&thing, &[0.01; 5]));
        assert!(!all.is_known(&thing, &[1.0; 5]), "it strays");
        thing.turns.truncate(1);
        assert!(!all.is_known(&thing, &[0.01; 5]), "one turn proves nothing");
    }

    #[test]
    fn a_time_that_is_no_more_than_its_noise_is_told_as_such() {
        assert_eq!(with_noise(1.234, 0.1), "1.23 ±0.1 ms");
        assert_eq!(with_noise(0.02, 0.05), "under 0.07 ms");
        assert_eq!(with_noise(-0.3, 0.05), "under 0.05 ms");
        let named = path(&"game.Workspace.Room[2].Lamp".to_owned()).unwrap();
        assert_eq!(named["names"], json!(["Workspace", "Room", "Lamp"]));
        assert_eq!(named["numbers"], json!([1, 2, 1]));
    }
}
