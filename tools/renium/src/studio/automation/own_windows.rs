//! Studio's own windows, panels and bars for `rbx sp`: what they show, and mouse
//! and keyboard for them. Qt tells what it shows itself, and an engine draws the
//! rest.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

use super::input::panel_commands;
use super::plugins::{Item, plain};
use crate::studio::native::serializer::{self, DrawnPanel};
use crate::studio::{film, input};
use crate::system::{captures, picture};

const APPEARS: Duration = Duration::from_secs(5);
/// Studio takes input with its frames.
const FRAME: Duration = Duration::from_millis(40);
const POLL: Duration = Duration::from_millis(100);
const SETTLES: Duration = Duration::from_secs(3);
const LOADS: Duration = Duration::from_secs(30);
const STAYS: Duration = Duration::from_millis(1500);
/// Studio takes no press for a menu for a second after it closed.
const MENU_RESTS: Duration = Duration::from_millis(1200);
/// When a menu closed in each Studio, until its main window is pressed.
static MENU_CLOSED: Mutex<BTreeMap<u32, Instant>> = Mutex::new(BTreeMap::new());
/// How long a list may still show the rows from before after the letters for
/// its search came: three times what the Explorer takes for 100,000 instances.
const SEARCHES: Duration = Duration::from_millis(300);
/// What was typed last in each Studio, and when.
static TYPED: Mutex<BTreeMap<u32, (String, Instant)>> = Mutex::new(BTreeMap::new());
const MOST_LINES: usize = 200;
const MOST_NAMED: usize = 15;
const TEXT_CHARS: usize = 300;
/// A longer text is no name.
const CAPTION_CHARS: usize = 40;
/// How many texts one row of a list has at most.
const MOST_IN_ROW: usize = 3;
/// How far one step of the mouse wheel goes.
const NOTCH: i64 = 120;
const MOST_STEPS: usize = 80;
/// What Qt calls the part of a list that shows its rows.
const VIEWPORT: &str = "qt_scrollarea_viewport";
/// How many pixels of a thing have to be in view for a press on it.
const IN_VIEW: f64 = 12.0;
/// The key held down for commands, as in Control+A.
const COMMAND: &str = if cfg!(target_os = "macos") {
    "LeftMeta"
} else {
    "LeftControl"
};

/// Left, top, width and height on the screen.
type Place = [f64; 4];

fn shared(one: Place, other: Place) -> Place {
    let start = |at: usize| one[at].max(other[at]);
    let end = |at: usize| (one[at] + one[at + 2]).min(other[at] + other[at + 2]);
    let (left, top) = (start(0), start(1));
    [left, top, end(0) - left, end(1) - top]
}

fn has_room(place: Place) -> bool {
    place[2] >= 1.0 && place[3] >= 1.0
}

fn holds([left, top, width, height]: Place, [x, y]: [f64; 2]) -> bool {
    (left..left + width).contains(&x) && (top..top + height).contains(&y)
}

fn middle([left, top, width, height]: Place) -> [f64; 2] {
    [left + width / 2.0, top + height / 2.0]
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Main,
    Window,
    Menu,
    /// A menu that the user has open.
    Theirs,
    Panel,
    Page,
    Bar,
}

/// What the window with the menus and the ribbon is called.
pub(super) const MAIN: &str = "Studio";

/// A window of Studio, or a part of one with a name of its own.
#[derive(Clone, Debug, Deserialize)]
pub(super) struct Window {
    id: String,
    kind: Kind,
    /// Whether it is in front of the others it shares its place with.
    pub(super) shown: bool,
    title: String,
    name: String,
    at: Place,
}

impl PartialEq for Window {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.shown == other.shown
    }
}

impl Window {
    pub(super) fn called(&self) -> String {
        let title = match plain(&self.title) {
            _ if self.is_main() => MAIN.to_owned(),
            title if title.is_empty() => title_of(&self.name),
            title => title,
        };
        match title {
            title if title.is_empty() && self.is_menu() => "menu".to_owned(),
            title => title,
        }
    }

    /// Whether it is a menu or a dialog that stands in front of the others.
    pub(super) fn is_in_front(&self) -> bool {
        matches!(self.kind, Kind::Window | Kind::Menu | Kind::Theirs)
    }

    pub(super) fn is_menu(&self) -> bool {
        matches!(self.kind, Kind::Menu | Kind::Theirs)
    }

    pub(super) fn is_main(&self) -> bool {
        self.kind == Kind::Main
    }

    fn is_panel(&self) -> bool {
        self.kind == Kind::Panel
    }

    pub(super) fn is(&self, id: &str) -> bool {
        self.id == id
    }

    pub(super) fn is_same(&self, other: &Self) -> bool {
        self.id == other.id
    }

    /// The titles of some panels go on with what they show, as in
    /// `Explorer / Client` or `Properties - Part "Wall"`.
    pub(super) fn is_called(&self, name: &str) -> bool {
        let letters = |text: &str| {
            let letters = text.chars().filter(|letter| letter.is_alphanumeric());
            letters.flat_map(char::to_lowercase).collect::<String>()
        };
        let called = self.called();
        let name = letters(name);
        let mut shorter = [" / ", " - "]
            .iter()
            .filter_map(|more| Some(called.split_once(more)?.0));
        letters(&called) == name
            || self.kind == Kind::Panel && shorter.any(|part| letters(part) == name)
    }
}

/// What a widget without a title is called, as `propertiesWidgetPanel` or
/// `rplg_sabuiltin_Ribbon.rbxm_SystemMenu`.
pub(super) fn title_of(widget: &str) -> String {
    let own = widget.split(['/', '{']).next().unwrap_or_default();
    let own = own.rsplit([':', '_']).next().unwrap_or_default();
    let own = own.strip_suffix("WidgetPanel").unwrap_or(own);
    let mut title = String::new();
    for letter in own.chars() {
        if title.is_empty() {
            title.extend(letter.to_uppercase());
            continue;
        }
        if letter.is_uppercase() {
            title.push(' ');
        }
        title.push(letter);
    }
    title
}

/// What Qt tells of one thing in a window.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Told {
    up: usize,
    role: i32,
    state: u64,
    at: Place,
    name: String,
    text: String,
    about: String,
    value: String,
    hint: String,
    line: bool,
    drawn: bool,
}

const DISABLED: u64 = 1;
const SELECTED: u64 = 1 << 1;
const CHECKED: u64 = 1 << 6;
const EXPANDED: u64 = 1 << 11;
const EXPANDABLE: u64 = 1 << 14;

const HEADER: i32 = 25;
const CELL: i32 = 29;
const TREE_ITEM: i32 = 36;

impl Told {
    /// Whether it only holds others and has a title at most: a window, its
    /// parts, a toolbar or all the tabs of a place.
    fn is_only_around(&self) -> bool {
        matches!(self.role, 9 | 10 | 22 | 60)
    }

    /// What kind of thing takes input by this role.
    fn kind(&self) -> &'static str {
        match self.role {
            12 => "menu item",
            29 | 34 | 36 => "item",
            30 => "link",
            37 => "tab",
            42 | 50 | 52 => "box",
            43 | 56..=58 => "button",
            44 => "checkbox",
            45 => "option",
            46 => "list",
            49 | 51 => "slider",
            _ => "",
        }
    }
}

/// One thing in a window.
#[derive(Debug, Default)]
struct Thing {
    /// The place plus one of the one it is in.
    up: usize,
    name: String,
    /// What kind of input it takes, and nothing for what only says something.
    kind: &'static str,
    text: String,
    /// What else it says, as the keys of a menu item.
    more: String,
    /// The file of the picture on a button.
    icon: String,
    hint: String,
    on: bool,
    /// Whether it holds others that it shows only once it is opened.
    closed: bool,
    disabled: bool,
    at: Place,
    /// The part of the screen in which it can be seen.
    around: Place,
    /// And in which what it holds can be.
    within: Place,
    /// Whether text takes the place of what a box says.
    line: bool,
    /// Whether names begin below it.
    root: bool,
    /// Whether what it says changes, so that it is called by its name alone.
    varies: bool,
    /// Whether the others in its row tell what it says with their names.
    told: bool,
    /// Whether it holds a whole row, which has the name of what comes first.
    row: bool,
}

impl Thing {
    fn seen(&self) -> Place {
        shared(self.at, self.around)
    }

    fn takes(&self) -> bool {
        !self.kind.is_empty()
    }

    fn matters(&self) -> bool {
        has_room(self.at) && !self.root && (self.takes() || !self.text.is_empty())
    }

    /// What a person calls it.
    fn caption(&self) -> Option<&str> {
        let is_short = |text: &str| !text.is_empty() && text.chars().count() <= CAPTION_CHARS;
        (!self.varies && is_short(&self.text)).then_some(&self.text)
    }
}

/// What a window shows.
#[derive(Default)]
pub(super) struct Shows {
    things: Vec<Thing>,
    /// Those that say something or take input as they stand there, with what
    /// they are called.
    named: Vec<(usize, String)>,
    /// Whether it has more than was read.
    cut: bool,
}

impl Shows {
    fn of(told: Vec<Told>, drawn: &[DrawnPanel], cut: bool) -> Self {
        let mut things = Vec::<Thing>::with_capacity(told.len());
        // Those of an engine come right behind it, and move the others.
        let mut moved = vec![0_usize; told.len() + 1];
        let mut rows = Rows::default();
        for (index, told) in told.into_iter().enumerate() {
            let up = moved[told.up];
            let around = things.get(up.wrapping_sub(1));
            let around = around.map_or(told.at, |above| above.within);
            let kind = told.kind();
            let varies = matches!(kind, "box" | "list");
            let said = match kind {
                _ if told.is_only_around() => [""; 3],
                "box" | "list" if told.value.is_empty() => [&told.text, "", ""],
                "box" | "list" => [&told.value, "", ""],
                _ => [&told.text, &told.about, &told.value].map(String::as_str),
            };
            let said = said.into_iter().find(|text| !text.is_empty());
            let mut thing = Thing {
                up,
                kind,
                text: plain(said.unwrap_or_default()),
                hint: told.hint,
                on: told.state & (CHECKED | SELECTED) != 0,
                closed: told.state & (EXPANDABLE | EXPANDED) == EXPANDABLE,
                disabled: told.state & DISABLED != 0,
                at: told.at,
                around,
                within: shared(told.at, around),
                line: told.line,
                root: told.up == 0,
                varies,
                name: told.name,
                ..Thing::default()
            };
            match told.role {
                HEADER => {
                    let [left, _, width, _] = thing.at;
                    (rows.headers).push(([left, left + width], thing.text.clone()));
                }
                CELL | TREE_ITEM => rows.add(&mut things, &mut thing),
                _ => rows.put(&mut things, &mut thing),
            }
            things.push(thing);
            moved[index + 1] = things.len();
            let engine = things.len() - 1;
            let panel = (drawn.iter())
                .filter(|panel| told.drawn && panel.widget == things[engine].name)
                // One that has closed can have the same name for a while.
                .max_by_key(|panel| panel.objects.len());
            if let Some(panel) = panel {
                things[engine].root = true;
                add_drawn(&mut things, engine, panel);
            }
        }
        rows.clip(&mut things);
        let mut shows = Self {
            things,
            named: Vec::new(),
            cut,
        };
        shows.name();
        shows
    }

    /// Places in `around` to turn the wheel at, for a list or a slider under the
    /// mouse would take another value.
    fn free(&self, [left, top, width, height]: Place) -> Vec<[f64; 2]> {
        let takes = |thing: &Thing| match thing.kind {
            "list" | "slider" => true,
            "box" => !thing.line,
            _ => false,
        };
        let shares = [
            [0.5, 0.5],
            [0.5, 0.25],
            [0.5, 0.75],
            [0.25, 0.5],
            [0.75, 0.5],
        ];
        let mut places = shares
            .map(|[across, down]| [left + width * across, top + height * down])
            .to_vec();
        places.retain(|place| {
            let mut there = self
                .things
                .iter()
                .filter(|thing| holds(thing.seen(), *place));
            !there.any(takes)
        });
        places
    }

    /// All things as they stand there, from the top left, each behind the one
    /// it is in.
    fn in_order(&self) -> Vec<usize> {
        let mut below = vec![Vec::new(); self.things.len() + 1];
        for (at, thing) in self.things.iter().enumerate() {
            below[thing.up].push(at);
        }
        let place = |at: &usize| self.things[*at].at;
        for beside in &mut below {
            beside.sort_by(|one, other| place(one)[1].total_cmp(&place(other)[1]));
            let mut left = beside.as_mut_slice();
            while let Some(first) = left.first() {
                let [_, top, _, height] = place(first);
                let in_row = |at: &usize| {
                    let [_, other, _, high] = place(at);
                    let both = (top + height).min(other + high) - other;
                    both * 2.0 >= height.max(high)
                };
                let row = left.iter().take_while(|at| in_row(at)).count().max(1);
                let (row, rest) = left.split_at_mut(row);
                row.sort_by(|one, other| place(one)[0].total_cmp(&place(other)[0]));
                left = rest;
            }
        }
        let mut order = Vec::with_capacity(self.things.len());
        let mut next: Vec<_> = below[0].iter().rev().copied().collect();
        while let Some(at) = next.pop() {
            order.push(at);
            next.extend(below[at + 1].iter().rev());
        }
        order
    }

    /// What tells each thing from others beside it: what a person reads on it or
    /// alone in it, or its name.
    fn captions(&self) -> Vec<&str> {
        #[derive(Clone, Copy, PartialEq)]
        enum Says<'a> {
            Nothing,
            One(&'a str),
            Several,
        }
        let mut says = vec![Says::Nothing; self.things.len()];
        for (at, thing) in self.things.iter().enumerate().rev() {
            if let Some(caption) = thing.caption().filter(|_| has_room(thing.at)) {
                says[at] = Says::One(caption);
            }
            if let (Some(above), said) = (thing.up.checked_sub(1), says[at]) {
                says[above] = match (says[above], said) {
                    (_, Says::One(said)) if self.things[above].row => Says::One(said),
                    (Says::Nothing, said) => said,
                    (above, said) if said == above || said == Says::Nothing => above,
                    _ => Says::Several,
                };
            }
        }
        let mut captions = Vec::with_capacity(says.len());
        for (thing, says) in self.things.iter().zip(says) {
            captions.push(match says {
                Says::One(caption) => caption,
                _ => &thing.name,
            });
        }
        captions
    }

    /// Calls each thing that matters what a person would, with as many of those
    /// around it as tell it from the others.
    fn name(&mut self) {
        let captions = self.captions();
        let order = self.in_order().into_iter();
        let order: Vec<_> = order.filter(|at| self.things[*at].matters()).collect();
        let mut own = HashMap::<(bool, &str), usize>::new();
        for at in &order {
            let thing = &self.things[*at];
            *own.entry((thing.takes(), &thing.name)).or_default() += 1;
        }
        let first = |at: usize| {
            let thing = &self.things[at];
            let is_own = own[&(thing.takes(), thing.name.as_str())] == 1;
            match thing.caption() {
                Some(caption) => caption,
                None if !thing.name.is_empty() && (is_own || thing.icon.is_empty()) => &thing.name,
                None if !thing.icon.is_empty() => &thing.icon,
                None if !thing.hint.is_empty() => &thing.hint,
                None if !thing.takes() => &thing.text,
                None => thing.kind,
            }
        };
        let mut named: Vec<_> = order
            .into_iter()
            .map(|at| (at, first(at).to_owned(), self.things[at].up))
            .collect();
        let alike = |named: &[(usize, String, usize)], pending: &[usize]| {
            let mut alike = HashMap::<(bool, String), Vec<usize>>::new();
            for at in pending {
                let (thing, name, _) = &named[*at];
                let key = (self.things[*thing].takes(), name.clone());
                alike.entry(key).or_default().push(*at);
            }
            alike.retain(|_, alike| alike.len() > 1);
            alike.into_values().collect::<Vec<_>>()
        };
        let mut pending: Vec<usize> = (0..named.len()).collect();
        while !pending.is_empty() {
            let mut next = Vec::new();
            for mut alike in alike(&named, &pending) {
                let count = alike.len();
                alike.retain(|at| {
                    let up = named[*at].2;
                    up > 0 && !self.things[up - 1].root
                });
                let caption = |at: &usize| captions[named[*at].2 - 1];
                let differ =
                    alike.len() < count || alike.iter().any(|at| caption(at) != caption(&alike[0]));
                for at in &alike {
                    let (_, name, up) = &mut named[*at];
                    let caption = captions[*up - 1];
                    if differ && !caption.is_empty() && caption != name {
                        *name = format!("{caption}.{name}");
                    }
                    *up = self.things[*up - 1].up;
                }
                next.extend(alike);
            }
            pending = next;
        }
        let all: Vec<_> = (0..named.len()).collect();
        for alike in alike(&named, &all) {
            for (count, at) in alike.into_iter().enumerate() {
                named[at].1.push_str(&format!("[{}]", count + 1));
            }
        }
        self.named = named.into_iter().map(|(at, name, _)| (at, name)).collect();
    }

    /// Its lines, and how many more are out of view.
    pub(super) fn lines(&self, all: bool) -> (Vec<String>, usize) {
        let named = (self.named.iter()).filter(|(at, _)| !self.things[*at].told);
        let (shown, away): (Vec<_>, Vec<_>) =
            named.partition(|(at, _)| all || has_room(self.things[*at].seen()));
        let shown = shown.iter().map(|(at, name)| self.line(*at, name));
        (shown.take(MOST_LINES).collect(), away.len())
    }

    fn line(&self, at: usize, name: &str) -> String {
        let thing = &self.things[at];
        let is_named = thing.takes() || name != thing.text;
        let mut line = if is_named {
            name.to_owned()
        } else {
            String::new()
        };
        if thing.takes() {
            line.push_str(" [");
            line.push_str(thing.kind);
            line.push_str(if thing.on { ", on" } else { "" });
            line.push_str(if thing.closed { ", closed" } else { "" });
            line.push_str(if thing.disabled { ", disabled" } else { "" });
            line.push(']');
        }
        let lines = thing.text.lines().map(str::trim);
        let mut text = lines.collect::<Vec<_>>().join(" / ");
        if let Some((end, _)) = text.char_indices().nth(TEXT_CHARS) {
            text.truncate(end);
            text.push_str("...");
        }
        if !is_named {
            return text;
        }
        if thing.caption().is_none() && (!text.is_empty() || thing.kind == "box") {
            line.push_str(&format!(" \"{text}\""));
        }
        if !thing.more.is_empty() {
            line.push_str(&format!(" \"{}\"", thing.more));
        }
        if text.is_empty() && !thing.hint.is_empty() && name != thing.hint {
            line.push_str(&format!(" placeholder \"{}\"", thing.hint));
        }
        if text.is_empty() && !thing.icon.is_empty() && !name.ends_with(&thing.icon) {
            line.push_str(&format!(" icon \"{}\"", thing.icon));
        }
        line
    }

    fn path(&self, at: usize) -> String {
        let mut parts = Vec::new();
        let mut next = at + 1;
        while next > 0 && !self.things[next - 1].root {
            parts.push(self.things[next - 1].name.as_str());
            next = self.things[next - 1].up;
        }
        parts.reverse();
        parts.join(".")
    }

    /// The thing that has the name or the text `wanted`: one that takes input
    /// before one that only says it.
    fn find(&self, wanted: &str) -> Result<Option<usize>> {
        let same: [fn(&str, &str) -> bool; 2] = [|a, b| a == b, |a, b| a.eq_ignore_ascii_case(b)];
        for same in same {
            for takes in [true, false] {
                let mut named = self.named.iter();
                let is_it = |(at, name): &&(usize, String)| {
                    same(name, wanted) && self.things[*at].takes() == takes
                };
                if let Some((at, _)) = named.find(is_it) {
                    return Ok(Some(*at));
                }
                let says = |at: usize| {
                    let thing = &self.things[at];
                    [&thing.text, &thing.name, &thing.icon, &thing.hint]
                        .iter()
                        .any(|said| same(said, wanted))
                        && thing.takes() == takes
                };
                let mut saying: Vec<_> = self.named.iter().filter(|(at, _)| says(*at)).collect();
                let in_view = |at: usize| has_room(self.things[at].seen());
                if saying.iter().any(|(at, _)| in_view(*at)) {
                    saying.retain(|(at, _)| in_view(*at));
                }
                match saying.as_slice() {
                    [] => {}
                    [(at, _)] => return Ok(Some(*at)),
                    several => {
                        let names = several.iter().map(|(_, name)| name.as_str());
                        bail!(
                            "{} are called \"{wanted}\"; name one: {}",
                            several.len(),
                            names.take(MOST_NAMED).collect::<Vec<_>>().join(", ")
                        );
                    }
                }
            }
        }
        let ends = format!(".{wanted}");
        let mut found = (0..self.things.len()).filter(|at| {
            let path = self.path(*at);
            path == wanted || path.ends_with(&ends)
        });
        let first = found.next();
        Ok(first.filter(|_| found.next().is_none()))
    }

    /// Whether `condition` holds: what is there, with `not`, `and` and `|`.
    fn holds(&self, condition: &str) -> bool {
        let there = |wanted: &str| !matches!(self.find(wanted), Ok(None));
        there(condition)
            || condition.split('|').any(|all| {
                all.split(" and ")
                    .all(|part| match part.trim().strip_prefix("not ") {
                        Some(gone) => !there(gone.trim()),
                        None => there(part.trim()),
                    })
            })
    }

    /// Names of what takes input, first those with a word of `wanted`.
    fn taking(&self, wanted: &str) -> String {
        let taking = self.named.iter().filter(|(at, _)| self.things[*at].takes());
        let mut names: Vec<_> = taking.map(|(_, name)| name.as_str()).collect();
        let wanted = wanted.to_lowercase();
        let words: Vec<_> = wanted.split_whitespace().collect();
        names.sort_by_key(|name| {
            let name = name.to_lowercase();
            !words.iter().any(|word| name.contains(word))
        });
        names.truncate(MOST_NAMED);
        names.join(", ")
    }

    /// Whether something here takes input by this name.
    pub(super) fn takes(&self, name: &str) -> Result<bool> {
        Ok((self.find(name)?).is_some_and(|at| self.things[at].takes()))
    }

    /// What a question says, and the answers it takes with the names of these.
    pub(super) fn asked(&self) -> (Vec<String>, Vec<(String, &str)>) {
        let (mut texts, mut answers) = (Vec::new(), Vec::new());
        for (at, name) in &self.named {
            let thing = &self.things[*at];
            match thing.kind {
                "" => texts.push(thing.text.clone()),
                _ if thing.disabled || thing.text.is_empty() => {}
                _ => answers.push((thing.text.clone(), name.as_str())),
            }
        }
        (texts, answers)
    }
}

/// The rows of a table or a tree while they are read cell by cell.
#[derive(Default)]
struct Rows {
    /// Where the columns begin and end, and what they are called.
    headers: Vec<([f64; 2], String)>,
    /// What holds the last row.
    holder: usize,
    /// The first cells of the last row and of those it is under.
    above: Vec<usize>,
    /// All cells, with what holds them.
    cells: Vec<(usize, usize)>,
}

impl Rows {
    /// Puts a cell under the first one of its row, and that under the row it
    /// belongs to, which Qt shows only by how far it stands to the right.
    fn add(&mut self, things: &mut [Thing], cell: &mut Thing) {
        if self.holder != cell.up {
            self.holder = cell.up;
            self.above.clear();
        }
        self.cells.push((cell.up, things.len()));
        let [left, top, ..] = cell.at;
        if let Some(first) = self.above.last().copied()
            && things[first].at[1] == top
        {
            if cell.at == things[first].at && cell.text.is_empty() {
                // A title that goes over the whole row.
                cell.kind = "";
                return;
            }
            // Qt leaves out of a header's place how far the rows are scrolled.
            let [begins, _, width, _] = things[first].at;
            let scrolled = (self.headers.first()).map_or(0.0, |([_, end], _)| end - begins - width);
            let mut headers = self.headers.iter().rev();
            let header = headers.find(|([at, _], _)| *at == left + scrolled);
            cell.name = header.map_or_else(String::new, |(_, header)| header.clone());
            cell.varies = true;
            cell.up = first + 1;
            things[first].told = true;
            return;
        }
        while (self.above.last()).is_some_and(|above| things[*above].at[0] >= left) {
            self.above.pop();
        }
        if let Some(above) = self.above.last() {
            cell.up = above + 1;
        }
        cell.row = true;
        self.above.push(things.len());
    }

    /// Puts what stands in a list as a widget of its own into the cell under it.
    fn put(&self, things: &mut [Thing], held: &mut Thing) {
        let Some(view) = held.up.checked_sub(1).filter(|_| !self.cells.is_empty()) else {
            return;
        };
        let holder = things[view].up;
        let [x, y] = middle(held.at);
        let mut cells = self.cells.iter().filter(|(up, _)| *up == holder);
        let under = cells.find(|(_, cell)| holds(things[*cell].at, [x, y]));
        if let Some((_, cell)) = under.filter(|_| things[view].name == VIEWPORT) {
            held.up = cell + 1;
            if things[*cell].text.is_empty() {
                things[*cell].kind = "";
            }
        }
    }

    /// Leaves out what headers and scroll bars cover of the cells.
    fn clip(&self, things: &mut [Thing]) {
        for view in 0..things.len() {
            if things[view].name != VIEWPORT {
                continue;
            }
            let (holder, shown) = (things[view].up, things[view].seen());
            for (_, cell) in self.cells.iter().filter(|(up, _)| *up == holder) {
                let cell = &mut things[*cell];
                cell.around = shared(cell.around, shown);
                cell.within = shared(cell.within, shown);
            }
        }
    }
}

/// Adds what an engine draws, in the coordinates of its widget, which has the
/// place `engine` among the things.
fn add_drawn(things: &mut Vec<Thing>, engine: usize, panel: &DrawnPanel) {
    let first = things.len();
    let [left, top, width, height] = things[engine].at;
    let scale = [
        width / panel.size[0].max(1.0),
        height / panel.size[1].max(1.0),
    ];
    let mut away = HashSet::new();
    for object in &panel.objects {
        let up = match object.up {
            0 => engine + 1,
            up => first + up,
        };
        let around = things[up - 1].within;
        let [x, y, mut wide, mut high] = object.at.unwrap_or_default();
        // Studio draws a text also where its label is only as high or wide as nothing.
        if !object.text.is_empty() && wide.max(high) >= 1.0 {
            (wide, high) = (wide.max(1.0), high.max(1.0));
        }
        let place = [
            left + x * scale[0],
            top + y * scale[1],
            wide * scale[0],
            high * scale[1],
        ];
        let kind = match object.class.as_str() {
            "TextButton" | "ImageButton" => "button",
            "TextBox" => "box",
            _ => "",
        };
        let said = object.text.split_whitespace().collect::<Vec<_>>().join(" ");
        // Studio measures some things far off, where nobody can scroll to.
        let is_away = away.contains(&up)
            || around == things[engine].within && !has_room(shared(place, around));
        if is_away && object.at.is_some() {
            away.insert(things.len() + 1);
        }
        // Studio has a font whose words are pictures.
        let is_icon = kind.is_empty() && is_picture(&said, wide, high);
        let (text, icon) = match is_icon {
            true => (String::new(), said),
            false => (said, icon_name(&object.image)),
        };
        things.push(Thing {
            up,
            name: object.name.clone(),
            kind,
            text,
            icon,
            hint: object.hint.clone(),
            at: if is_away { Place::default() } else { place },
            around,
            within: match object.at {
                Some(_) if object.clips => shared(place, around),
                _ => around,
            },
            line: kind == "box",
            varies: kind == "box",
            ..Thing::default()
        });
    }
    name_buttons(things, first, [width, height]);
}

/// Gives the buttons from the place `first` on, all of a widget with this size,
/// what a person reads on them.
fn name_buttons(things: &mut [Thing], first: usize, [width, height]: [f64; 2]) {
    let above = |things: &[Thing], at: usize, wanted: fn(&Thing) -> bool| {
        let mut above = things[at].up;
        while above > first && !wanted(&things[above - 1]) {
            above = things[above - 1].up;
        }
        (above > first).then(|| above - 1)
    };
    let is_button: fn(&Thing) -> bool = |thing| thing.kind == "button";
    // What is behind all the others only takes the focus from them.
    for at in first..things.len() {
        let behind = above(things, at, is_button).filter(|_| things[at].takes());
        let behind = behind.filter(|behind| {
            let [_, _, wide, high] = things[*behind].at;
            wide >= width * 0.9 && high >= height * 0.9
        });
        if let Some(behind) = behind {
            things[behind].kind = "";
        }
    }
    // What a button says stands in the labels in it, and first what matters most.
    let mut inside: Vec<_> = (first..things.len())
        .filter(|at| !things[*at].takes())
        .collect();
    let place = |things: &[Thing], at: usize| [things[at].at[1], things[at].at[0]];
    inside.sort_by(|one, other| {
        place(things, *one)
            .partial_cmp(&place(things, *other))
            .unwrap()
    });
    for at in inside {
        let Some(button) = above(things, at, is_button) else {
            continue;
        };
        let (text, icon) = (
            std::mem::take(&mut things[at].text),
            std::mem::take(&mut things[at].icon),
        );
        let button = &mut things[button];
        if button.text.is_empty() {
            button.text = text;
        } else if !text.is_empty() {
            let comma = if button.more.is_empty() { "" } else { ", " };
            button.more.push_str(&format!("{comma}{text}"));
        }
        if button.icon.is_empty() {
            button.icon = icon;
        }
    }
    // Of a button that fills another one, only that with the text counts.
    for at in first..things.len() {
        let Some(around) = above(things, at, is_button).filter(|_| is_button(&things[at])) else {
            continue;
        };
        if !holds(things[at].at, middle(things[around].at)) {
            continue;
        }
        let unused = match things[at].text.is_empty() {
            true => at,
            false if things[around].text.is_empty() => around,
            false => continue,
        };
        things[unused].kind = "";
        let icon = std::mem::take(&mut things[unused].icon);
        let used = if unused == at { around } else { at };
        if things[used].icon.is_empty() {
            things[used].icon = icon;
        }
    }
    // A row of a list can have a button of its own that is over its text.
    for at in first..things.len() {
        let button = &things[at];
        if !is_button(button) || !button.text.is_empty() || !button.icon.is_empty() {
            continue;
        }
        let says = |other: &Thing| {
            !other.takes() && !other.text.is_empty() && !other.told && has_room(other.seen())
        };
        let under = (first..things.len())
            .filter(|other| says(&things[*other]) && holds(button.at, middle(things[*other].at)));
        let under: Vec<_> = under.take(MOST_IN_ROW + 1).collect();
        if !(1..=MOST_IN_ROW).contains(&under.len()) {
            continue;
        }
        let mut texts = under.iter().map(|other| things[*other].text.clone());
        let text = texts.next().unwrap_or_default();
        let more = texts.collect::<Vec<_>>().join(", ");
        (things[at].text, things[at].more) = (text, more);
        for other in under {
            things[other].told = true;
        }
    }
    for thing in &mut things[first..] {
        if thing.text.is_empty() && thing.icon.is_empty() && thing.name.starts_with("Separator") {
            thing.kind = "";
        }
    }
}

/// Whether a text is the name of a picture that stands there for it, as
/// `chevron-small-right`: a small square has no room for a word.
fn is_picture(text: &str, wide: f64, high: f64) -> bool {
    let is_sign =
        |sign: char| sign.is_ascii_lowercase() || sign.is_ascii_digit() || "-_".contains(sign);
    (wide - high).abs() < 1.0 && wide <= 40.0 && text.len() > 2 && text.chars().all(is_sign)
}

/// The name of the file a picture comes from, which tells what a button without
/// a text is for.
fn icon_name(picture: &str) -> String {
    let file = picture.rsplit('/').next().unwrap_or_default();
    let name = file.split(['.', '@']).next().unwrap_or_default();
    let is_name = name.starts_with(char::is_alphabetic)
        && !name.starts_with("img_set")
        && !name.contains(['=', '&', ':']);
    if is_name {
        name.to_owned()
    } else {
        String::new()
    }
}

/// The Studio that `rbx sp` works in.
#[derive(Clone, Copy)]
pub(super) struct Studio {
    pub(super) pid: u32,
}

impl Studio {
    fn ask(&self, request: &str) -> Result<String> {
        serializer::studio_plugins(self.pid, request)
    }

    pub(super) fn windows(&self) -> Result<Vec<Window>> {
        #[derive(Deserialize)]
        struct Answer {
            /// Whether Studio still loads panels, as it does once somebody uses
            /// a window of a test.
            coming: bool,
            windows: Vec<Window>,
        }
        let started = Instant::now();
        let until = started + LOADS;
        // Once they are loaded the panels still open, close and get their titles,
        // which takes a busy computer longer.
        let mut last = None::<(Vec<String>, Instant)>;
        loop {
            let answer: Answer = serde_json::from_str(&self.ask("windows")?)?;
            if last.is_none() && !answer.coming {
                return Ok(answer.windows);
            }
            let titles: Vec<_> = answer.windows.iter().map(Window::called).collect();
            match &last {
                _ if Instant::now() >= until => return Ok(answer.windows),
                Some((was, since)) if !answer.coming && *was == titles => {
                    let stays = STAYS.max(started.elapsed() / 3);
                    let is_there = answer.windows.iter().any(Window::is_panel);
                    if is_there && since.elapsed() >= stays {
                        return Ok(answer.windows);
                    }
                }
                _ => last = Some((titles, Instant::now())),
            }
            thread::sleep(POLL);
        }
    }

    /// Studio's own commands, as of its menus.
    pub(super) fn commands(&self) -> Result<Vec<Item>> {
        let mut commands: Vec<Item> = serde_json::from_str(&self.ask("commands")?)?;
        commands.iter_mut().for_each(Item::make_plain);
        let mut seen = HashSet::new();
        commands.retain(|command| seen.insert(command.id.clone()));
        Ok(commands)
    }

    /// The menus of the menu bar, which the Mac keeps out of Studio's window.
    pub(super) fn menus(&self) -> Result<Vec<Item>> {
        let mut menus: Vec<Item> = serde_json::from_str(&self.ask("menus")?)?;
        menus.iter_mut().for_each(Item::make_plain);
        Ok(menus)
    }

    pub(super) fn trigger(&self, command: &Item) -> Result<()> {
        self.ask(&format!("trigger\n{}", command.id)).map(drop)
    }

    pub(super) fn close(&self, window: &Window) -> Result<()> {
        self.ask(&format!("close\n{}", window.id))?;
        if window.is_menu() {
            let mut closed = MENU_CLOSED.lock().unwrap();
            closed.insert(self.pid, Instant::now());
        }
        Ok(())
    }

    /// Goes on once none of the `windows` is an open menu any more, for a press
    /// beside one closes it, and under Wine also reaches an item in it. The user
    /// closes their own.
    pub(super) fn close_menus(&self, windows: Vec<Window>) -> Result<()> {
        let until = Instant::now() + SETTLES;
        let mut windows = windows;
        while windows.iter().any(Window::is_menu) && Instant::now() < until {
            if let Some(menu) = windows.iter().find(|window| window.kind == Kind::Menu) {
                self.ask(&format!("close\n{}", menu.id))?;
            }
            thread::sleep(POLL);
            windows = self.windows()?;
        }
        Ok(())
    }

    pub(super) fn read(&self, window: &Window) -> Result<Shows> {
        self.read_widget(&window.id)
    }

    pub(super) fn read_widget(&self, id: &str) -> Result<Shows> {
        #[derive(Deserialize)]
        struct Answer {
            items: Vec<Told>,
            cut: bool,
        }
        let answer: Answer = serde_json::from_str(&self.ask(&format!("read\n{id}"))?)?;
        let engines = answer.items.iter().filter(|told| told.drawn);
        // The 3D view has only the name of its class.
        let engines = engines.filter(|told| told.name.contains('_'));
        let engines: Vec<_> = engines.map(|told| told.name.clone()).collect();
        let drawn = serializer::studio_drawn(self.pid, &engines)?;
        Ok(Shows::of(answer.items, &drawn, answer.cut))
    }

    /// What a window shows once it shows something and that stays.
    pub(super) fn settled(&self, window: &Window) -> Result<Shows> {
        let until = Instant::now() + SETTLES;
        let mut last = self.read(window)?;
        loop {
            thread::sleep(POLL);
            let now = self.read(window)?;
            let (was, is) = (last.lines(true).0, now.lines(true).0);
            if (was == is && !is.is_empty()) || Instant::now() >= until {
                return Ok(now);
            }
            last = now;
        }
    }

    /// The answer to a look at a window, as that at a panel of a plugin.
    pub(super) fn told(&self, window: &Window, shows: &Shows, all: bool) -> Value {
        let (lines, away) = shows.lines(all);
        let [_, _, width, height] = window.at;
        let mut told = json!({
            "ok": true,
            "panel": window.called(),
            "width": width,
            "height": height,
            "shows": lines,
            "away": away,
        });
        if shows.cut {
            told["note"] = json!("It has more than can be listed");
        }
        told
    }

    /// Does `actions` in a window that just showed `shows`.
    pub(super) fn act(&self, window: &Window, shows: Shows, actions: &[Value]) -> Result<()> {
        let commands = panel_commands(actions, || Ok(window.at[2]))?;
        let mut hand = Hand {
            studio: *self,
            window,
            shows: Some(shows),
            at: None,
            buttons: 0,
            keys: 0,
            clicked: false,
            last: None,
        };
        let done = commands.iter().try_for_each(|command| {
            let step = command["step"].as_u64().unwrap_or_default();
            hand.does(command).with_context(|| match actions.len() {
                1 => format!("\"{}\"", window.called()),
                _ => format!("Action {step} in \"{}\"", window.called()),
            })
        });
        // What the mouse was over stays lit otherwise, and in a menu it holds
        // the one beside it open.
        let left = match window.is_menu() {
            true => Ok(()),
            false => hand.send(&["leave".to_owned()]),
        };
        self.give_back();
        done.and(left)
    }

    fn give_back(&self) {
        drop(self.ask("done"));
    }

    /// Whoever had the focus in Studio has it again once the answer is dropped.
    pub(super) fn lent(self) -> impl Drop {
        crate::system::files::OnDrop::new(move || self.give_back())
    }

    /// Puts a picture of a window into `file`, also of one that others cover or
    /// that is out of sight. It names the parts that Studio did not draw.
    pub(super) fn picture(&self, window: &Window, file: &Path) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Engine {
            view: i64,
            name: String,
            at: Place,
        }
        #[derive(Deserialize)]
        struct Answer {
            width: f64,
            height: f64,
            engines: Vec<Engine>,
        }
        let own = captures::new_file("shot", "png")?;
        let _gone = crate::system::files::OnDrop::new(|| drop(std::fs::remove_file(&own)));
        let named = crate::studio::headless::engine_path(&own);
        let answer = self.ask(&format!("picture\n{}\n{named}", window.id))?;
        let answer: Answer = serde_json::from_str(&answer)?;
        let (mut pixels, (width, height)) = picture::rgba(&std::fs::read(&own)?)?;
        let scale = [
            width as f64 / answer.width.max(1.0),
            height as f64 / answer.height.max(1.0),
        ];
        let mut blank = Vec::new();
        for engine in answer.engines {
            if !has_room(engine.at) {
                continue;
            }
            let [left, top, wide, high] = engine.at;
            let size = (
                (wide * scale[0]).round() as i32,
                (high * scale[1]).round() as i32,
            );
            let place = input::Place {
                view: engine.view,
                window: 0,
                size,
                scale: scale[0],
                shown: (0, 0, size.0, size.1),
            };
            let Ok((across, down, mut drawn)) = film::whole(self.pid, &place) else {
                blank.push(title_of(&engine.name));
                continue;
            };
            input::swap_red_and_blue(&mut drawn);
            let corner = [(left * scale[0]) as i32, (top * scale[1]) as i32];
            for y in 0..size.1 {
                let row = y as usize * down as usize / size.1 as usize * across as usize;
                for x in 0..size.0 {
                    let (to_x, to_y) = (corner[0] + x, corner[1] + y);
                    let inside =
                        (0..width as i32).contains(&to_x) && (0..height as i32).contains(&to_y);
                    if inside {
                        let from = (row + x as usize * across as usize / size.0 as usize) * 4;
                        let to = (to_y as usize * width + to_x as usize) * 4;
                        pixels[to..to + 4].copy_from_slice(&drawn[from..from + 4]);
                    }
                }
            }
        }
        input::write_png(file, width as u32, height as u32, &pixels, None)?;
        Ok(blank)
    }

    pub(super) fn click(&self, window: &Window, name: &str) -> Result<()> {
        let click = json!({ "action": "click", "path": name });
        self.act(window, self.read(window)?, &[click])
    }

    /// Presses the thing with this name in the window with this ID.
    pub(super) fn press(&self, id: &str, name: &str) -> Result<()> {
        let window = Window {
            id: id.to_owned(),
            kind: Kind::Window,
            shown: true,
            title: String::new(),
            name: String::new(),
            at: Place::default(),
        };
        self.click(&window, name)
    }
}

/// The mouse and the keyboard for one window.
struct Hand<'a> {
    studio: Studio,
    window: &'a Window,
    /// What it showed before the first action.
    shows: Option<Shows>,
    /// Where the mouse is.
    at: Option<[f64; 2]>,
    buttons: u32,
    keys: u32,
    /// Whether the last action was a click on a box of one line.
    clicked: bool,
    /// The last action, where it was a click.
    last: Option<&'a Value>,
}

impl<'a> Hand<'a> {
    fn send(&self, events: &[String]) -> Result<()> {
        let request = format!("input\n{}\n{}", self.window.id, events.join("\n"));
        self.studio.ask(&request).map(drop)
    }

    fn mouse(&self, event: u32, button: u32) -> Result<()> {
        let [x, y] = self.at.context("Say where: a name it shows, or X,Y")?;
        let held = self.buttons;
        let keys = self.keys;
        self.send(&[format!("mouse {x} {y} {held} {event} {button} {keys}")])
    }

    fn hold(&mut self, button: &str, down: bool) -> Result<()> {
        if self.window.is_main() {
            let closed = MENU_CLOSED.lock().unwrap().remove(&self.studio.pid);
            let rests = closed.map(|closed| MENU_RESTS.saturating_sub(closed.elapsed()));
            thread::sleep(rests.unwrap_or_default());
        }
        let button = if button == "right" { 2 } else { 1 };
        self.buttons = if down {
            self.buttons | button
        } else {
            self.buttons & !button
        };
        self.mouse(if down { 2 } else { 3 }, button)
    }

    fn look(&mut self) -> Result<Shows> {
        match self.shows.take() {
            Some(shows) => Ok(shows),
            None => self.studio.read(self.window),
        }
    }

    fn wait_for(&mut self, wanted: &str, limit: Duration) -> Result<(Shows, usize)> {
        let until = Instant::now() + limit;
        loop {
            let shows = self.look()?;
            if let Some(at) = shows.find(wanted)? {
                return Ok((shows, at));
            }
            ensure!(
                Instant::now() < until,
                "It shows no \"{wanted}\". It takes input at: {}",
                shows.taking(wanted)
            );
            thread::sleep(POLL);
        }
    }

    /// Turns the wheel until the thing called `wanted` is in view.
    fn bring(&mut self, wanted: &str) -> Result<(Shows, usize)> {
        let (mut shows, mut at) = self.wait_for(wanted, APPEARS)?;
        let (mut last, mut stuck) = (None, 0);
        for _ in 0..MOST_STEPS {
            let thing = &shows.things[at];
            let (place, around, seen) = (thing.at, thing.around, thing.seen());
            let toward = |axis: usize| {
                let half = place[axis + 2] / 2.0;
                if seen[axis + 2] >= half.min(around[axis + 2]).min(IN_VIEW) {
                    0
                } else if place[axis] + half < around[axis] {
                    NOTCH
                } else {
                    -NOTCH
                }
            };
            let (across, down) = (toward(0), toward(1));
            if (across, down) == (0, 0) || !has_room(around) {
                break;
            }
            stuck = if last == Some(place) { stuck + 1 } else { 0 };
            last = Some(place);
            let free = shows.free(around);
            // What scrolls by itself at one place leaves the others alone.
            let Some([x, y]) = free.get(stuck / 3) else {
                break;
            };
            self.send(&[
                format!("mouse {x} {y} 0 5 0 0"),
                format!("wheel {x} {y} 0 {across} {down}"),
            ])?;
            thread::sleep(FRAME);
            (shows, at) = self.wait_for(wanted, APPEARS)?;
        }
        ensure!(
            has_room(shows.things[at].seen()),
            "\"{wanted}\" is there but not in view"
        );
        Ok((shows, at))
    }

    /// What was typed may search the list `wanted` is in, which moves it.
    fn let_it_search(&mut self, wanted: &str) {
        let typed = TYPED.lock().unwrap().get(&self.studio.pid).cloned();
        if let Some((text, at)) = typed
            && let rests = SEARCHES.saturating_sub(at.elapsed())
            && !rests.is_zero()
            && wanted.to_lowercase().contains(&text)
        {
            thread::sleep(rests);
            self.shows = None;
        }
    }

    fn point(&mut self, command: &Value, [path, x, y]: [&str; 3]) -> Result<bool> {
        if let Some(wanted) = command[path].as_str() {
            self.let_it_search(wanted);
            let (shows, at) = self.bring(wanted)?;
            let thing = &shows.things[at];
            ensure!(!thing.disabled, "\"{wanted}\" is disabled right now");
            let place = middle(thing.seen());
            self.at = Some(place);
            // Some lists have a box of one line in them.
            let mut there = (shows.things.iter()).filter(|thing| holds(thing.seen(), place));
            return Ok(there.any(|thing| thing.line));
        }
        if let (Some(x), Some(y)) = (command[x].as_f64(), command[y].as_f64()) {
            self.at = Some([self.window.at[0] + x, self.window.at[1] + y]);
        }
        Ok(false)
    }

    fn does(&mut self, command: &'a Value) -> Result<()> {
        const HERE: [&str; 3] = ["path", "x", "y"];
        let kind = command["type"].as_str().unwrap_or_default();
        let button = command["button"].as_str().unwrap_or("left");
        let time = Duration::from_millis(command["ms"].as_u64().unwrap_or_default());
        let mut clicked = false;
        let last = self.last.take();
        match kind {
            "click" | "right-click" => {
                // The second click of a double click comes at once.
                let second = last.is_some_and(|last| {
                    ["type", "button", "path", "x", "y"]
                        .iter()
                        .all(|key| last[key] == command[key])
                });
                if !second
                    && command["optional"] == true
                    && let Some(path) = command["path"].as_str()
                    && self.look()?.find(path)?.is_none()
                {
                    return Ok(());
                }
                let button = if kind == "right-click" {
                    "right"
                } else {
                    button
                };
                self.last = Some(command);
                if second {
                    clicked = self.clicked;
                } else {
                    clicked = self.point(command, HERE)?;
                    self.mouse(5, 0)?;
                    thread::sleep(FRAME);
                }
                self.hold(button, true)?;
                let held = Duration::from_millis(command["holdMs"].as_u64().unwrap_or_default());
                thread::sleep(held.max(FRAME));
                self.hold(button, false)?;
                thread::sleep(FRAME);
            }
            "move" => {
                self.point(command, HERE)?;
                self.mouse(5, 0)?;
            }
            "button" => {
                self.point(command, HERE)?;
                self.mouse(5, 0)?;
                self.hold(button, command["down"] == true)?;
                thread::sleep(FRAME);
            }
            "scroll" => {
                self.point(command, HERE)?;
                self.mouse(5, 0)?;
                let [x, y] = self.at.context("Say where: a name it shows, or X,Y")?;
                let turned = command["delta"].as_i64().unwrap_or_default() * NOTCH;
                self.send(&[format!("wheel {x} {y} {} 0 {turned}", self.keys)])?;
                thread::sleep(FRAME);
            }
            "drag" => {
                self.point(command, HERE)?;
                self.mouse(5, 0)?;
                let from = self.at.context("Say where to drag from")?;
                self.hold(button, true)?;
                self.point(command, ["toPath", "toX", "toY"])?;
                let to = self.at.context("Say where to drag to")?;
                let begun = Instant::now();
                loop {
                    let share = begun.elapsed().as_secs_f64() / time.as_secs_f64().max(0.001);
                    let share = share.min(1.0);
                    let on_the_way = |at: usize| from[at] + (to[at] - from[at]) * share;
                    self.at = Some([on_the_way(0), on_the_way(1)]);
                    self.mouse(5, 0)?;
                    if share >= 1.0 {
                        break;
                    }
                    thread::sleep(Duration::from_millis(15));
                }
                self.hold(button, false)?;
                thread::sleep(FRAME);
            }
            "wait" => {
                thread::sleep(time);
                clicked = self.clicked;
            }
            "wait-for" => {
                let wanted = command["path"].as_str().unwrap_or_default();
                let until = Instant::now() + time;
                loop {
                    let shows = self.look()?;
                    if shows.holds(wanted) {
                        break;
                    }
                    ensure!(
                        Instant::now() < until,
                        "Waited {} s for {wanted}. It shows: {}",
                        time.as_secs_f64(),
                        shows.lines(false).0.join(", ")
                    );
                    thread::sleep(POLL);
                }
            }
            "key" => {
                let name = command["key"].as_str().unwrap_or_default();
                let event = self.key(name, command["down"] == true)?;
                self.send(&[event])?;
                thread::sleep(FRAME);
            }
            "text" => {
                let text = command["text"].as_str().unwrap_or_default();
                let mut events = Vec::new();
                if self.clicked {
                    for (key, down) in
                        [(COMMAND, true), ("A", true), ("A", false), (COMMAND, false)]
                    {
                        events.push(self.key(key, down)?);
                    }
                    if text.is_empty() {
                        events.push(self.key("Backspace", true)?);
                        events.push(self.key("Backspace", false)?);
                    }
                }
                for letter in text.chars() {
                    if letter == '\n' {
                        events.push(self.key("Return", true)?);
                        events.push(self.key("Return", false)?);
                        continue;
                    }
                    let key = u32::from(letter.to_ascii_uppercase());
                    let said = letter.to_string();
                    events.extend([6, 7].map(|event| typed(event, (key, None), 0, &said)));
                }
                self.send(&events)?;
                let typed = (text.trim().to_lowercase(), Instant::now());
                TYPED.lock().unwrap().insert(self.studio.pid, typed);
                thread::sleep(FRAME);
            }
            _ => bail!("Studio's own windows take mouse and keyboard, not `{kind}`"),
        }
        self.clicked = clicked;
        self.shows = None;
        Ok(())
    }

    /// The line for a key that goes down or up.
    fn key(&mut self, name: &str, down: bool) -> Result<String> {
        let (key, held) = qt_key(name).with_context(|| format!("Qt has no key {name}"))?;
        let system = input::resolve_key(name)?;
        self.keys = if down {
            self.keys | held
        } else {
            self.keys & !held
        };
        let said = match (name, char::from_u32(key)) {
            ("Tab", _) => "\t".to_owned(),
            (_, Some(letter)) if key < 0x7f && self.keys & !SHIFT == 0 => match self.keys {
                0 => letter.to_ascii_lowercase().to_string(),
                _ => letter.to_string(),
            },
            _ => String::new(),
        };
        let event = if down { 6 } else { 7 };
        Ok(typed(event, (key, Some(&system)), self.keys, &said))
    }
}

const SHIFT: u32 = 0x0200_0000;
const CONTROL: u32 = 0x0400_0000;
const ALT: u32 = 0x0800_0000;
const META: u32 = 0x1000_0000;

/// A key by Qt's name and the system's, with what is held down and what it types.
fn typed(
    event: u32,
    (key, system): (u32, Option<&input::KeySpec>),
    held: u32,
    said: &str,
) -> String {
    let (code, extended) = system.map_or((0, 0), |system| {
        (system.platform_code, u8::from(system.is_extended()))
    });
    format!("key {event} {key} {code} {extended} {held} {said}")
}

/// What Qt calls a key of `Enum.KeyCode`, and what it holds down for others. On
/// the Mac Qt's Control is the Command key.
fn qt_key(name: &str) -> Option<(u32, u32)> {
    const DIGITS: [&str; 10] = [
        "Zero", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine",
    ];
    const SIGNS: [(&str, char); 11] = [
        ("Space", ' '),
        ("Minus", '-'),
        ("Equals", '='),
        ("LeftBracket", '['),
        ("RightBracket", ']'),
        ("BackSlash", '\\'),
        ("Semicolon", ';'),
        ("Quote", '\''),
        ("Comma", ','),
        ("Period", '.'),
        ("Slash", '/'),
    ];
    if let [letter @ b'A'..=b'Z'] = name.as_bytes() {
        return Some((u32::from(*letter), 0));
    }
    if let Some(digit) = DIGITS.iter().position(|digit| *digit == name) {
        return Some((48 + digit as u32, 0));
    }
    if let Some((_, sign)) = SIGNS.iter().find(|(sign, _)| *sign == name) {
        return Some((u32::from(*sign), 0));
    }
    if let Some(number) = name
        .strip_prefix('F')
        .and_then(|number| number.parse().ok())
    {
        let number: u32 = number;
        return Some((0x0100_002f + number, 0));
    }
    let meta = if cfg!(target_os = "macos") {
        CONTROL
    } else {
        META
    };
    Some(match name {
        "Backquote" => (u32::from('`'), 0),
        "Escape" => (0x0100_0000, 0),
        "Tab" => (0x0100_0001, 0),
        "Backspace" => (0x0100_0003, 0),
        "Return" => (0x0100_0004, 0),
        "Insert" => (0x0100_0006, 0),
        "Delete" => (0x0100_0007, 0),
        "Pause" => (0x0100_0008, 0),
        "Print" => (0x0100_0009, 0),
        "Clear" => (0x0100_000b, 0),
        "Home" => (0x0100_0010, 0),
        "End" => (0x0100_0011, 0),
        "Left" => (0x0100_0012, 0),
        "Up" => (0x0100_0013, 0),
        "Right" => (0x0100_0014, 0),
        "Down" => (0x0100_0015, 0),
        "PageUp" => (0x0100_0016, 0),
        "PageDown" => (0x0100_0017, 0),
        "LeftShift" | "RightShift" => (0x0100_0020, SHIFT),
        "LeftControl" | "RightControl" => (0x0100_0021, CONTROL),
        "LeftMeta" | "RightMeta" => (0x0100_0022, meta),
        "LeftAlt" | "RightAlt" => (0x0100_0023, ALT),
        "CapsLock" => (0x0100_0024, 0),
        "NumLock" => (0x0100_0025, 0),
        "ScrollLock" => (0x0100_0026, 0),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn told(items: Value) -> Vec<Told> {
        serde_json::from_value(items).unwrap()
    }

    #[test]
    fn a_window_a_person_waits_for_does_not_stay_out_of_sight() {
        let told = crate::tests::support::native_test("renium-opened-windows-test")
            .output()
            .expect("the native test runs");
        assert!(told.status.success(), "{told:?}");
    }

    fn drawn(
        widget: &str,
        size: [f64; 2],
        objects: &[(usize, &str, &str, [f64; 4], &str)],
    ) -> DrawnPanel {
        let objects = objects.iter().map(|(up, class, name, at, says)| {
            let is_image = class.starts_with("Image");
            serde_json::from_value(json!({
                "up": up, "class": class, "name": name, "at": at, "clips": *class == "ScrollingFrame", "hint": "",
                "text": if is_image { "" } else { says }, "image": if is_image { says } else { &"" },
            }))
        });
        DrawnPanel {
            widget: widget.to_owned(),
            size,
            objects: objects.collect::<Result<_, _>>().unwrap(),
        }
    }

    fn engine(panel: &DrawnPanel, at: Place) -> Shows {
        let items = json!([
            { "up": 0, "role": 10, "at": at },
            { "up": 1, "role": 10, "at": at, "name": panel.widget, "drawn": true },
        ]);
        Shows::of(told(items), std::slice::from_ref(panel), false)
    }

    #[test]
    fn buttons_are_called_what_a_person_reads_on_them() {
        let ribbon = drawn(
            "plugin_Ribbon",
            [400.0, 50.0],
            &[
                (0, "Frame", "Buttons", [0.0, 0.0, 400.0, 50.0], ""),
                (
                    1,
                    "ImageButton",
                    "SplitButton 11",
                    [100.0, 0.0, 48.0, 48.0],
                    "",
                ),
                (2, "ImageButton", "RibbonTool", [102.0, 0.0, 32.0, 32.0], ""),
                (
                    3,
                    "ImageLabel",
                    "Icon",
                    [102.0, 0.0, 24.0, 24.0],
                    "rbxtemp://175",
                ),
                (
                    2,
                    "ImageButton",
                    "ArrowButton",
                    [134.0, 0.0, 12.0, 32.0],
                    "",
                ),
                (
                    5,
                    "ImageLabel",
                    "Icon",
                    [134.0, 0.0, 6.0, 4.0],
                    "rbxasset://img_set_1x_1.png",
                ),
                (2, "TextLabel", "Text", [100.0, 32.0, 48.0, 16.0], "Part"),
                (1, "TextButton", "Separator 7", [90.0, 0.0, 9.0, 50.0], ""),
                (1, "ImageButton", "Trigger", [0.0, 0.0, 48.0, 48.0], ""),
                (9, "ImageButton", "Button", [0.0, 0.0, 48.0, 48.0], ""),
                (10, "TextLabel", "Text", [0.0, 0.0, 48.0, 48.0], "File"),
                (
                    1,
                    "ImageButton",
                    "SettingsButton",
                    [200.0, 0.0, 20.0, 20.0],
                    "a/threeDots.png",
                ),
                (
                    1,
                    "ImageButton",
                    "SplitButton 12",
                    [300.0, 0.0, 48.0, 48.0],
                    "",
                ),
                (
                    13,
                    "ImageButton",
                    "ArrowButton",
                    [334.0, 0.0, 12.0, 32.0],
                    "",
                ),
                (13, "TextLabel", "Text", [300.0, 32.0, 48.0, 16.0], "Color"),
            ],
        );
        let shows = engine(&ribbon, [1000.0, 20.0, 800.0, 100.0]);
        let (lines, away) = shows.lines(false);
        let wanted = [
            "File [button]",
            "Part [button]",
            "Part.ArrowButton [button]",
            "SettingsButton [button] icon \"threeDots\"",
            "Color [button]",
            "Color.ArrowButton [button]",
        ];
        assert_eq!((lines, away), (wanted.map(str::to_owned).to_vec(), 0));
        let at = shows.find("part.arrowbutton").unwrap().unwrap();
        assert_eq!(shows.things[at].at, [1268.0, 20.0, 24.0, 64.0]);
        assert!(shows.holds("File and not Edit"));
        assert!(shows.find("Edit").unwrap().is_none());
        let several = shows.find("ArrowButton").unwrap_err().to_string();
        assert!(
            several.contains("Part.ArrowButton, Color.ArrowButton"),
            "{several}"
        );
    }

    #[test]
    fn the_rows_of_a_list_take_the_texts_under_their_buttons() {
        let mut objects = vec![
            (0, "TextButton", "Session", [0.0, 0.0, 170.0, 300.0], ""),
            (1, "TextBox", "TextBox", [0.0, 0.0, 110.0, 20.0], ""),
            (1, "Frame", "Rows", [0.0, 30.0, 170.0, 40.0], ""),
            (1, "Frame", "Over", [0.0, 30.0, 170.0, 40.0], ""),
        ];
        for (row, name) in ["Workspace", "Players"].into_iter().enumerate() {
            let (top, up) = (30.0 + 20.0 * row as f64, objects.len());
            objects.push((3, "Frame", "Row", [0.0, top, 170.0, 20.0], ""));
            objects.push((up + 1, "TextButton", "Expand", [0.0, top, 20.0, 20.0], ""));
            objects.push((up + 1, "TextLabel", "Name", [40.0, top, 60.0, 20.0], name));
        }
        objects.push((4, "TextButton", "2", [0.0, 50.0, 170.0, 20.0], ""));
        objects.push((4, "TextButton", "1", [0.0, 30.0, 170.0, 20.0], ""));
        let shows = engine(
            &drawn("a_Explorer", [170.0, 300.0], &objects),
            [0.0, 0.0, 170.0, 300.0],
        );
        let wanted = [
            "TextBox [box] \"\"",
            "Workspace.Expand [button]",
            "Players.Expand [button]",
            "Workspace [button]",
            "Players [button]",
        ];
        assert_eq!(shows.lines(false).0, wanted);
    }

    /// The main window takes no press for about a second after a menu closed.
    #[test]
    fn a_press_in_the_main_window_alone_waits_after_a_menu_closed() {
        let studio = Studio { pid: 4_200_000_001 };
        let pressed = Arc::new(Mutex::new(Instant::now()));
        let press = Arc::clone(&pressed);
        serializer::stand_in::put(studio.pid, move |request| {
            if request.contains(" 1 2 1 ") {
                *press.lock().unwrap() = Instant::now();
            }
            Ok("{}".to_owned())
        });
        let window = |kind| Window {
            id: "7".to_owned(),
            kind,
            shown: true,
            title: String::new(),
            name: String::new(),
            at: [0.0, 0.0, 200.0, 100.0],
        };
        let waits = |kind| {
            let items = json!([
                { "up": 0, "role": 10, "at": [0, 0, 200, 100] },
                { "up": 1, "role": 43, "at": [10, 10, 80, 20], "text": "Run" },
            ]);
            let shows = Shows::of(told(items), &[], false);
            let click = json!({ "action": "click", "path": "Run" });
            let closed = Instant::now();
            studio.close(&window(Kind::Menu)).unwrap();
            studio.act(&window(kind), shows, &[click]).unwrap();
            pressed.lock().unwrap().duration_since(closed)
        };
        assert!(waits(Kind::Main) >= MENU_RESTS);
        // A busy computer can take as long by itself, but not each time.
        assert!((0..20).any(|_| waits(Kind::Panel) < MENU_RESTS));
    }

    /// A search shows the rows from before for a moment, and the one it is for
    /// is often among them already.
    #[test]
    fn a_click_after_a_search_lands_where_the_row_goes() {
        let studio = Studio { pid: 4_200_000_002 };
        let typed = Arc::new(Mutex::new(None::<Instant>));
        let pressed = Arc::new(Mutex::new(Vec::new()));
        let (since, presses) = (Arc::clone(&typed), Arc::clone(&pressed));
        serializer::stand_in::put(studio.pid, move |request| {
            let mut typed = since.lock().unwrap();
            if request.contains("\nkey ") {
                *typed = Some(Instant::now());
            }
            if request.contains(" 1 2 1 ") {
                presses.lock().unwrap().push(request.to_owned());
            }
            let found = typed.is_some_and(|typed| typed.elapsed() >= SEARCHES * 4 / 5);
            let top = if found { 40 } else { 140 };
            let items = json!([
                { "up": 0, "role": 10, "at": [0, 0, 200, 300] },
                { "up": 1, "role": 42, "at": [0, 0, 200, 20], "name": "Search" },
                { "up": 1, "role": 43, "at": [0, top, 200, 20], "text": "Shop" },
            ]);
            Ok(json!({ "items": items, "cut": false }).to_string())
        });
        let window = Window {
            id: "7".to_owned(),
            kind: Kind::Panel,
            shown: true,
            title: String::new(),
            name: String::new(),
            at: [0.0, 0.0, 200.0, 300.0],
        };
        let act = |actions: Value| {
            let shows = studio.read(&window).unwrap();
            let begun = Instant::now();
            studio
                .act(&window, shows, actions.as_array().unwrap())
                .unwrap();
            begun.elapsed()
        };
        let text = json!({ "action": "text", "text": "sho" });
        let click = json!({ "action": "click", "path": "Shop" });
        let aimed = || pressed.lock().unwrap().pop().unwrap();
        act(json!([text, click]));
        assert!(aimed().contains("mouse 100 50 "));
        // The next command does not know better.
        act(json!([text]));
        act(json!([click]));
        assert!(aimed().contains("mouse 100 50 "));
        // Nothing else waits for it.
        let beside = json!([text, { "action": "click", "path": "Search" }]);
        assert!((0..20).any(|_| act(beside.clone()) < SEARCHES));
    }

    #[test]
    fn a_text_counts_where_its_label_has_no_height() {
        let dialog = drawn(
            "a_GameSettings",
            [960.0, 600.0],
            &[(0, "TextLabel", "Use", [-9520.0, 70.0, 20000.0, 0.0], "Save")],
        );
        let shows = engine(&dialog, [0.0, 0.0, 960.0, 600.0]);
        assert_eq!(shows.lines(false).0, ["Save"]);
    }

    #[test]
    fn a_line_tells_what_state_a_thing_is_in() {
        let items = json!([
            { "up": 0, "role": 10, "at": [0, 0, 400, 300], "name": "dialog" },
            { "up": 1, "role": 43, "at": [0, 0, 80, 20], "text": "OK", "state": DISABLED },
            { "up": 1, "role": 43, "at": [100, 0, 80, 20], "text": "OK" },
            { "up": 1, "role": 42, "at": [0, 40, 200, 20], "name": "Filter", "value": "Wall", "hint": "Search" },
            { "up": 1, "role": 42, "at": [0, 80, 200, 20], "name": "Tag", "hint": "Search" },
        ]);
        let wanted = [
            "OK[1] [button, disabled]",
            "OK[2] [button]",
            "Filter [box] \"Wall\"",
            "Tag [box] \"\" placeholder \"Search\"",
        ];
        assert_eq!(Shows::of(told(items), &[], false).lines(false).0, wanted);
    }

    #[test]
    fn a_button_has_the_picture_that_stands_in_it() {
        let objects = [
            (0, "Frame", "Bar", [0.0, 0.0, 400.0, 100.0], ""),
            (1, "ImageButton", "Set", [0.0, 0.0, 100.0, 40.0], ""),
            (
                2,
                "ImageLabel",
                "Icon",
                [0.0, 0.0, 20.0, 20.0],
                "a/gear.png",
            ),
            (1, "ImageButton", "Around", [110.0, 0.0, 40.0, 40.0], ""),
            (
                4,
                "ImageButton",
                "In",
                [110.0, 0.0, 40.0, 40.0],
                "a/close.png",
            ),
            (
                1,
                "ImageButton",
                "Tile",
                [160.0, 0.0, 100.0, 40.0],
                "a/sun.png",
            ),
            (6, "TextButton", "Over", [160.0, 0.0, 100.0, 40.0], "Light"),
            (1, "TextButton", "Flat", [270.0, 0.0, 100.0, 0.0], ""),
            (1, "TextLabel", "Word", [0.0, 60.0, 38.0, 14.0], "apply"),
            (0, "ScrollingFrame", "List", [0.0, 100.0, 400.0, 50.0], ""),
            (10, "TextButton", "Go", [0.0, 100.0, 100.0, 20.0], "One"),
            (10, "TextButton", "Go", [0.0, 180.0, 100.0, 20.0], "Two"),
        ];
        let shows = engine(
            &drawn("a_Tools", [400.0, 200.0], &objects),
            [0.0, 0.0, 400.0, 200.0],
        );
        let wanted = [
            "Set [button] icon \"gear\"",
            "Around [button] icon \"close\"",
            "Light [button]",
            "apply",
            "One [button]",
        ];
        assert_eq!(
            shows.lines(false),
            (wanted.map(str::to_owned).to_vec(), 1),
            "what has no height is not there, and Two is out of view"
        );
        let found = |name: &str| shows.find(name).unwrap();
        assert_eq!(found("sun"), found("Light"));
        assert_eq!(found("Bar.Word"), found("apply"));
        assert_eq!(found("Go"), found("One"), "the one in view");
    }

    #[test]
    fn a_menu_item_is_called_without_its_keys() {
        let menu = drawn(
            "a_Popovers",
            [200.0, 40.0],
            &[
                (0, "TextButton", "Item", [0.0, 0.0, 200.0, 20.0], ""),
                (1, "TextLabel", "Keys", [150.0, 4.0, 40.0, 12.0], "Ctrl+N"),
                (1, "TextLabel", "Text", [10.0, 4.0, 80.0, 12.0], "New"),
                (
                    1,
                    "TextLabel",
                    "Children",
                    [130.0, 2.0, 16.0, 16.0],
                    "chevron-small-right",
                ),
                (0, "TextButton", "Item", [0.0, 20.0, 200.0, 20.0], ""),
                (5, "TextLabel", "Text", [10.0, 24.0, 80.0, 12.0], "Recent"),
                (
                    0,
                    "Frame",
                    "Measured",
                    [-10000.0, -10000.0, 200.0, 20.0],
                    "",
                ),
                (
                    7,
                    "ScrollingFrame",
                    "Scroller",
                    [-10000.0, -10000.0, 200.0, 20.0],
                    "",
                ),
                (
                    8,
                    "TextButton",
                    "Item",
                    [-10000.0, -10000.0, 200.0, 20.0],
                    "Measured",
                ),
            ],
        );
        let shows = engine(&menu, [0.0, 0.0, 200.0, 40.0]);
        assert_eq!(
            shows.lines(false).0,
            ["New [button] \"Ctrl+N\"", "Recent [button]"]
        );
        assert!(shows.takes("new").unwrap() && !shows.takes("Ctrl+N").unwrap());
        assert_eq!(shows.asked().1[0].0, "New");
        assert!(shows.taking("a recent place").starts_with("Recent"));
    }

    #[test]
    fn switches_in_a_table_have_the_name_of_their_row() {
        let mut items = vec![
            json!({ "up": 0, "role": 18, "at": [0, 0, 300, 100], "name": "features" }),
            json!({ "up": 1, "role": 24, "at": [0, 0, 300, 100] }),
            json!({ "up": 2, "role": 25, "at": [50, 0, 100, 20], "text": "Name" }),
        ];
        for row in 0..2 {
            for left in [0, 50, 150] {
                items.push(json!({ "up": 2, "role": 29, "at": [left, 20 + 40 * row, 50, 40] }));
            }
        }
        items.push(json!({ "up": 2, "role": 10, "at": [0, 20, 300, 80], "name": "qt_scrollarea_viewport" }));
        let viewport = items.len();
        for (row, name) in ["Party", "Video"].into_iter().enumerate() {
            let top = 30 + 40 * row;
            items.push(json!({ "up": viewport, "role": 44, "at": [10, top, 20, 20], "state": CHECKED * row as u64 }));
            items
                .push(json!({ "up": viewport, "role": 41, "at": [50, top, 40, 20], "text": name }));
            items.push(
                json!({ "up": viewport, "role": 41, "at": [150, top, 40, 20], "text": "A test." }),
            );
        }
        let shows = Shows::of(told(json!(items)), &[], false);
        let wanted = [
            "Name",
            "Party.checkbox [checkbox]",
            "Party",
            "Party.A test.",
            "Video.checkbox [checkbox, on]",
            "Video",
            "Video.A test.",
        ];
        assert_eq!(shows.lines(false).0, wanted);
    }

    #[test]
    fn values_are_called_by_their_row_and_column() {
        called_by_row_and_column(0);
        // The header does not tell that the rows are scrolled to the side.
        called_by_row_and_column(15);
    }

    fn called_by_row_and_column(scrolled: i32) {
        let row = |y: i32, state: u64, text: &str| json!({ "up": 2, "role": 36, "state": state, "at": [0, y, 120, 20], "text": text });
        let cell = |x: i32, y: i32, state: u64, text: &str| {
            let width = if x < 60 { 60 - x } else { 60 };
            json!({ "up": 2, "role": 36, "state": state, "at": [x - scrolled, y, width, 20], "text": text })
        };
        let items = json!([
            { "up": 0, "role": 10, "at": [0, 0, 200, 100], "name": "propertiesWidgetPanel" },
            { "up": 1, "role": 35, "at": [0, 0, 200, 100] },
            { "up": 2, "role": 25, "at": [0, 0, 60, 0], "text": "Property" },
            { "up": 2, "role": 25, "at": [60, 0, 60, 0], "text": "Value" },
            row(0, EXPANDABLE | EXPANDED, "Transform"),
            row(0, EXPANDABLE, ""),
            cell(20, 20, 0, "Size"),
            cell(60, 20, 0, "4, 1, 2"),
            cell(20, 40, EXPANDABLE | EXPANDED, "CFrame"),
            cell(60, 40, 0, ""),
            cell(40, 60, 0, "Position"),
            cell(60, 60, 0, "0, 0, 0"),
            cell(20, 80, EXPANDABLE | EXPANDED, "Origin"),
            cell(60, 80, 0, ""),
            cell(40, 100, 0, "Position"),
            cell(60, 100, 0, "0, 0, 0"),
            row(120, EXPANDABLE, "Data"),
            // A scroll bar covers what stands below that.
            { "up": 2, "role": 10, "at": [0, 0, 200, 80], "name": VIEWPORT },
        ]);
        let shows = Shows::of(told(items), &[], false);
        let (lines, away) = shows.lines(false);
        let wanted = [
            "Transform [item]",
            "Size.Value [item] \"4, 1, 2\"",
            "CFrame.Value [item]",
            "CFrame.Position.Value [item] \"0, 0, 0\"",
        ];
        assert_eq!((lines, away), (wanted.map(str::to_owned).to_vec(), 3));
        let last = shows.lines(true).0.pop();
        assert_eq!(last.as_deref(), Some("Data [item, closed]"));
        let size = shows.find("Size").unwrap().unwrap();
        let left = f64::from(20 - scrolled);
        assert_eq!(shows.things[size].at, [left, 20.0, 40.0, 20.0]);
    }

    #[test]
    fn the_wheel_turns_beside_a_list() {
        let items = json!([
            { "up": 0, "role": 10, "at": [0, 0, 200, 100] },
            { "up": 1, "role": 46, "at": [50, 40, 150, 20], "value": "Plastic" },
            { "up": 1, "role": 42, "at": [0, 60, 200, 40], "line": true },
        ]);
        let shows = Shows::of(told(items), &[], false);
        let free = shows.free([0.0, 0.0, 200.0, 100.0]);
        assert_eq!(free, [[100.0, 25.0], [100.0, 75.0]]);
    }

    #[test]
    fn widgets_without_a_title_are_called_by_their_name() {
        assert_eq!(title_of("propertiesWidgetPanel"), "Properties");
        assert_eq!(
            title_of("rplg_sabuiltin_Ribbon.rbxm_SystemMenu"),
            "System Menu"
        );
        let mut window = Window {
            id: "7".to_owned(),
            kind: Kind::Panel,
            shown: true,
            title: "Properties - Part \"Wall\"".to_owned(),
            name: "propertiesWidgetPanel".to_owned(),
            at: Place::default(),
        };
        assert!(window.is_called("properties") && window.is_called("Properties - Part \"Wall\""));
        assert!(!window.is_called("Part"));
        window.title = "Properties / Client - Part \"Wall\"".to_owned();
        assert!(window.is_called("Properties") && window.is_called("Properties / Client"));
        window.kind = Kind::Main;
        assert!(window.is_called("Studio"));
    }

    #[test]
    fn keys_have_the_names_of_qt() {
        assert_eq!(qt_key("A"), Some((65, 0)));
        assert_eq!(qt_key("Seven"), Some((55, 0)));
        assert_eq!(qt_key("F5"), Some((0x0100_0034, 0)));
        assert_eq!(qt_key("Comma"), Some((44, 0)));
        assert_eq!(qt_key("LeftControl").map(|(_, held)| held), Some(CONTROL));
        assert_eq!(qt_key("ButtonA"), None);
    }
}
