//! `rbx sg --remotes`: what clients may ask the server for, each remote with
//! its handler whole, who fires it and the functions the handler calls.
//! `rbx sg --unkept`: the connections made again and again that nobody keeps.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::OnceLock;

use rayon::prelude::*;
use serde_json::{Value, json};

use super::Failure;
use super::luau_names::{Call, Function, Names, names};
use super::requires::{Linked, linked, named_at};
use super::tools::{Scopes, ScriptMapping};
use crate::cli::ScriptGrepArgs;

/// The lines of source an answer prints; what comes after them is named only.
const PRINTED: usize = 1200;
/// How many of the places that fire a remote are named.
const FIRED: usize = 4;
/// How many of the connections that a caller decides about are listed.
const BY_CALLER: usize = 20;
const SERVER: [&str; 2] = ["ServerScriptService", "ServerStorage"];

struct Script {
    linked: Linked,
    names: OnceLock<Option<Names>>,
}

/// A function by its script and its place among the script's functions.
type Place = (usize, usize);

struct Project(Vec<Script>);

struct Handler {
    remote: String,
    script: usize,
    /// The lines of the connection.
    lines: (usize, usize),
    function: Option<Place>,
}

impl Script {
    fn names(&self) -> Option<&Names> {
        let names = self.names.get_or_init(|| names(&self.linked.text));
        names.as_ref()
    }

    fn text(&self, bytes: &Range<usize>) -> &str {
        &self.linked.text[bytes.clone()]
    }

    fn lines(&self, (first, last): (usize, usize)) -> String {
        let lines = self.linked.text.lines().skip(first - 1);
        lines.take(last + 1 - first).collect::<Vec<_>>().join("\n")
    }

    fn is_server(&self) -> bool {
        SERVER.contains(&self.linked.path[0].as_str())
    }

    /// The module the local of a use was given by `require`.
    fn module(&self, used: usize) -> Option<usize> {
        let names = self.names()?;
        let value = names.definitions[names.uses[used].definition?]
            .value
            .as_ref()?;
        let mut required = self.linked.required.iter();
        let found = required.find(|(at, _)| value.contains(at))?;
        Some(found.1)
    }

    /// What a remote goes by: the name the script gives it, or the last name
    /// of its path, or the text it was made with, or the words of the script.
    fn remote(&self, expression: Range<usize>) -> String {
        if let Some(names) = self.names() {
            let named = format!("{}.Name", self.text(&expression));
            let mut given = names.given.iter();
            let given = given.find(|given| self.text(&given.target) == named);
            if let Some(name) = given.and_then(|given| first_text(self.text(&given.value))) {
                return name;
            }
        }
        let path = named_at(&self.linked.text, &self.linked.path, &expression);
        if let Some(name) = path.as_ref().and_then(|path| path.last()) {
            return name.clone();
        }
        let text = self.text(&expression);
        let own = first_text(text).or_else(|| {
            let names = self.names()?;
            let used = names
                .uses
                .iter()
                .find(|used| used.start == expression.start)?;
            first_text(self.text(names.definitions[used.definition?].value.as_ref()?))
        });
        own.unwrap_or_else(|| text.to_string())
    }
}

impl Project {
    fn read(root: &Path, mapping: &ScriptMapping) -> Result<Self, Failure> {
        let scripts = linked(root, mapping.built()?).into_iter();
        let script = |linked| Script {
            linked,
            names: OnceLock::new(),
        };
        Ok(Self(scripts.map(script).collect()))
    }

    /// The function a value is: written there, or the one its name leads to.
    fn function(&self, at: usize, value: &Range<usize>) -> Option<Place> {
        let script = &self.0[at];
        let names = script.names()?;
        if let Some(function) = names.function_at(&script.linked.text, value) {
            return Some((at, function));
        }
        let used = names
            .uses
            .iter()
            .position(|used| used.start == value.start)?;
        let text = script.text(value);
        if text.ends_with([')', '}']) {
            let inside = |function: &Function| value.contains(&function.bytes.start);
            return Some((at, names.functions.iter().position(inside)?));
        }
        let (_, member) = text.split_once(['.', ':']).unwrap_or((text, ""));
        if member.is_empty() {
            let known = &names.definitions[names.uses[used].definition?];
            let start = known.value.as_ref().map(|value| value.start);
            let mut functions = names.functions.iter();
            let named = |function: &Function| {
                start == Some(function.bytes.start) || function.name.as_deref() == Some(text)
            };
            return Some((at, functions.position(named)?));
        }
        let own = text.replace(':', ".");
        let mut functions = names.functions.iter();
        if let Some(function) = functions.position(|known| known.name.as_ref() == Some(&own)) {
            return Some((at, function));
        }
        let module = script.module(used)?;
        let mut functions = self.0[module].names()?.functions.iter();
        let ends = |name: &String| {
            name.rsplit_once('.')
                .is_some_and(|(_, last)| last == member)
        };
        let function = functions.position(|known| known.name.as_ref().is_some_and(ends))?;
        Some((module, function))
    }

    /// The modules that hold one of `words`: the game's own wrappers.
    fn wrappers(&self, words: [&str; 2]) -> HashSet<usize> {
        let holds = |script: &Script| words.iter().any(|word| script.linked.text.contains(word));
        let modules = self.0.iter().enumerate();
        let modules = modules.filter(|(_, script)| script.linked.module && holds(script));
        modules.map(|(at, _)| at).collect()
    }

    /// The calls of a script with a text first that go through a module of
    /// `wrappers`, with that text: where there are `words`, those of functions
    /// that lead to one.
    fn wrapped<'a>(
        &'a self,
        at: usize,
        wrappers: &'a HashSet<usize>,
        words: &'a [&'a str],
    ) -> impl Iterator<Item = (&'a Call, String)> {
        let script = &self.0[at];
        let calls = script.names().map(|names| names.calls.iter());
        let holds = move |(script, function): Place| {
            let script = &self.0[script];
            let text = (script.names()).map(|names| script.text(&names.functions[function].bytes));
            text.is_some_and(|text| words.iter().any(|word| text.contains(word)))
        };
        let mut leads = HashMap::new();
        calls.into_iter().flatten().filter_map(move |call| {
            let first = script.text(call.arguments.first()?);
            let text = first
                .starts_with(['"', '\''])
                .then(|| first_text(first))??;
            let module = script.module(call.root?)?;
            let is_wrapper = module != at && wrappers.contains(&module);
            let function = is_wrapper.then(|| self.function(at, &call.callee))?;
            let leads = function
                .filter(|_| !words.is_empty())
                .is_none_or(|function| {
                    let leads = leads.entry(function);
                    *leads.or_insert_with(|| {
                        holds(function) || self.called(function).into_iter().any(holds)
                    })
                });
            leads.then_some((call, text))
        })
    }

    fn handlers(&self, scope: &Scopes) -> Vec<Handler> {
        const SIGNALS: [&str; 2] = ["OnServerEvent", "OnServerInvoke"];
        let wrappers = self.wrappers(SIGNALS);
        let found = self.0.par_iter().enumerate().flat_map_iter(|(at, script)| {
            let linked = &script.linked;
            let uses = (linked.required.iter()).any(|(_, module)| wrappers.contains(module));
            let holds = SIGNALS.iter().any(|signal| linked.text.contains(signal));
            let is_searched = scope.holds(&linked.file) && (holds || uses && script.is_server());
            let Some(names) = is_searched.then(|| script.names()).flatten() else {
                return Vec::new();
            };
            let handler = |remote, lines: (usize, usize), value| Handler {
                remote,
                script: at,
                lines,
                function: self.function(at, value),
            };
            let connected = names.calls.iter().filter_map(|call| {
                let (signal, method) = script.text(&call.callee).rsplit_once(':')?;
                let connects = ["Connect", "ConnectParallel", "Once"].contains(&method.trim());
                let signal = connects.then(|| signal.trim_end())?;
                let remote = signal.strip_suffix(".OnServerEvent")?;
                let remote = call.callee.start..call.callee.start + remote.len();
                Some(handler(
                    script.remote(remote),
                    call.lines,
                    call.arguments.first()?,
                ))
            });
            let given = names.given.iter().filter_map(|given| {
                let remote = script.text(&given.target).strip_suffix(".OnServerInvoke")?;
                let remote = given.target.start..given.target.start + remote.len();
                let lines = script.text(&given.value).matches('\n').count();
                let lines = (given.line, given.line + lines);
                Some(handler(script.remote(remote), lines, &given.value))
            });
            let wrapped = self.wrapped(at, &wrappers, &[]);
            let wrapped = wrapped.filter(|_| script.is_server());
            let wrapped = wrapped.filter_map(|(call, remote)| {
                let handler = handler(remote, call.lines, call.arguments.last()?);
                (call.arguments.len() > 1 && handler.function.is_some()).then_some(handler)
            });
            let mut found = connected.chain(given).chain(wrapped).collect::<Vec<_>>();
            found.sort_by_key(|handler| handler.lines);
            found
        });
        found.collect()
    }

    /// Where clients fire each remote: `Shop:45 (itemId)`.
    fn fired(&self) -> BTreeMap<String, Vec<String>> {
        const WAYS: [&str; 2] = ["FireServer", "InvokeServer"];
        let wrappers = self.wrappers(WAYS);
        let found = self.0.par_iter().enumerate().flat_map_iter(|(at, script)| {
            let linked = &script.linked;
            let uses = (linked.required.iter()).any(|(_, module)| wrappers.contains(module));
            let holds = WAYS.iter().any(|way| linked.text.contains(way));
            let Some(names) = (holds || uses).then(|| script.names()).flatten() else {
                return Vec::new();
            };
            let told = |call: &Call, from: usize| {
                let given = call.arguments[from..].iter();
                let given = given.map(|value| short(script.text(value)));
                let given = given.collect::<Vec<_>>().join(", ");
                let name = script.linked.path.last().map_or("", String::as_str);
                format!("{name}:{} ({given})", call.lines.0)
            };
            let direct = names.calls.iter().filter_map(|call| {
                let (remote, way) = script.text(&call.callee).rsplit_once(':')?;
                let remote = call.callee.start..call.callee.start + remote.len();
                WAYS.contains(&way.trim())
                    .then(|| (script.remote(remote), told(call, 0)))
            });
            // A call that is given a function listens.
            let fires = |call: &Call| {
                let last = call.arguments.last();
                last.is_some_and(|last| self.function(at, last).is_none())
            };
            let wrapped = self.wrapped(at, &wrappers, &WAYS);
            let wrapped = wrapped.filter(|(call, _)| !script.is_server() && fires(call));
            let wrapped = wrapped.map(|(call, remote)| (remote, told(call, 1)));
            direct.chain(wrapped).collect::<Vec<_>>()
        });
        let mut fired = BTreeMap::<String, Vec<String>>::new();
        for (remote, from) in found.collect::<Vec<_>>() {
            fired.entry(remote).or_default().push(from);
        }
        fired
    }

    /// The functions of the project a function calls.
    fn called(&self, (at, function): Place) -> Vec<Place> {
        let Some(names) = self.0[at].names() else {
            return Vec::new();
        };
        let bytes = &names.functions[function].bytes;
        let calls = names
            .calls
            .iter()
            .filter(|call| bytes.contains(&call.bytes.start));
        let mut called = Vec::new();
        for call in calls {
            let place = self.function(at, &call.callee);
            if let Some(place) = place.filter(|place| *place != (at, function)) {
                let inner = &self.0[place.0]
                    .names()
                    .map(|names| &names.functions[place.1].bytes);
                let is_own =
                    place.0 == at && inner.is_some_and(|inner| bytes.contains(&inner.start));
                if !is_own && !called.contains(&place) {
                    called.push(place);
                }
            }
        }
        called
    }
}

/// The first text in quotes.
fn first_text(source: &str) -> Option<String> {
    let start = source.find(['"', '\''])?;
    let quote = &source[start..=start];
    let text = source[start + 1..].split(quote).next()?;
    Some(text.to_string())
}

/// The start of a text on one line.
fn short(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(40) {
        Some((cut, _)) => format!("{}\u{2026}", &line[..cut]),
        None => line,
    }
}

/// `rbx sg --remotes`.
pub(super) fn remotes(root: &Path, source: &Path, args: &ScriptGrepArgs) -> Result<Value, Failure> {
    let mapping = ScriptMapping::new(root, source);
    let scope = args
        .scope
        .iter()
        .chain(&args.paths)
        .cloned()
        .collect::<Vec<_>>();
    let scope = Scopes::named(&mapping, &scope)?;
    let project = Project::read(root, &mapping)?;
    let (handlers, fired) = rayon::join(|| project.handlers(&scope), || project.fired());
    // What is printed, in this order: the handlers, and then what they call.
    let mut printed = Vec::<(usize, (usize, usize), String)>::new();
    let mut shown = HashSet::new();
    for handler in &handlers {
        let from = match fired.get(&handler.remote) {
            Some(from) if from.len() > FIRED => {
                let more = from.len() - FIRED;
                format!("fired by {} and {more} more", from[..FIRED].join(", "))
            }
            Some(from) => format!("fired by {}", from.join(", ")),
            None => "no script fires it".to_string(),
        };
        let mut told = format!("{}, {from}", handler.remote);
        let mut place = (handler.script, handler.lines);
        if let Some((script, function)) = handler.function
            && let Some(names) = project.0[script].names()
        {
            shown.insert((script, function));
            let lines = names.functions[function].lines;
            if script != handler.script || lines.0 > handler.lines.1 || lines.1 < handler.lines.0 {
                let connected = &project.0[handler.script].linked.file;
                told = match script == handler.script {
                    true => format!("{told}, connected on line {}", handler.lines.0),
                    false => format!("{told}, connected at {connected}:{}", handler.lines.0),
                };
                place = (script, lines);
            }
        }
        let mut printed_already = printed.iter_mut();
        match printed_already.find(|(script, lines, _)| (*script, *lines) == place) {
            Some((_, _, remotes)) => remotes.push_str(&format!("; {told}")),
            None => printed.push((place.0, place.1, told)),
        }
    }
    let of_handlers = printed.len();
    // How the game's own network module works is not what a handler does.
    let network = project.wrappers(["OnServerEvent", "OnServerInvoke"]);
    for handler in &handlers {
        for (script, function) in handler
            .function
            .map_or(Vec::new(), |place| project.called(place))
        {
            if let Some(names) = project.0[script].names()
                && (script == handler.script || !network.contains(&script))
                && shown.insert((script, function))
            {
                let function = &names.functions[function];
                let name = function.name.clone().unwrap_or_default();
                let told = format!("{name}, called for {}", handler.remote);
                printed.push((script, function.lines, told));
            }
        }
    }
    let limit = args.limit.unwrap_or(PRINTED);
    let mut lines = 0;
    let mut rows = Vec::<(usize, Vec<Value>)>::new();
    let mut unprinted = BTreeMap::<&str, Vec<String>>::new();
    for (index, (script, (first, last), told)) in printed.into_iter().enumerate() {
        lines += last + 1 - first;
        let text = &project.0[script];
        let mut function = json!({ "name": told, "startLine": first, "endLine": last });
        if lines <= limit {
            function["source"] = json!(text.lines((first, last)));
        } else if index >= of_handlers {
            let name = told.split(',').next().unwrap_or_default();
            let of_script = unprinted.entry(&text.linked.file).or_default();
            of_script.push(format!("{first}-{last} {name}"));
            continue;
        }
        match rows.iter_mut().find(|(known, _)| *known == script) {
            Some((_, functions)) => functions.push(function),
            None => rows.push((script, vec![function])),
        }
    }
    let results = rows.into_iter().map(|(script, mut functions)| {
        functions.sort_by_key(|function| function["startLine"].as_u64());
        json!({ "path": project.0[script].linked.file, "functions": functions })
    });
    let results = results.collect::<Vec<_>>();
    let mut notes = scope.unknown;
    if lines > limit {
        notes.push(format!(
            "{lines} lines in all, {limit} printed: --in FOLDER keeps to a part, -l {lines} prints everything"
        ));
    }
    if scope_is_open(args) {
        let handled = handlers
            .iter()
            .map(|handler| &handler.remote)
            .collect::<HashSet<_>>();
        let unhandled = fired.iter().filter(|(remote, _)| !handled.contains(remote));
        let unhandled = unhandled.map(|(remote, from)| format!("{remote} ({})", from[0]));
        let unhandled = unhandled.collect::<Vec<_>>();
        if !unhandled.is_empty() {
            notes.push(format!(
                "fired, but no handler was found: {}",
                unhandled.join(", ")
            ));
        }
    }
    let mut result = json!({ "results": results, "remotes": handlers.len() });
    if !unprinted.is_empty() {
        let unprinted = unprinted.iter();
        let unprinted = unprinted.map(|(file, parts)| format!("{file}: {}", parts.join(", ")));
        result["unprinted"] = json!(unprinted.collect::<Vec<_>>());
    }
    if !notes.is_empty() {
        result["note"] = json!(notes.join("\n"));
    }
    Ok(result)
}

fn scope_is_open(args: &ScriptGrepArgs) -> bool {
    args.scope.is_empty() && args.paths.is_empty()
}

/// How often a connection is made on what outlives the function around it.
enum Runs {
    Once,
    /// Again and again, for the reason given.
    Again(String),
    /// When a caller outside the script says so.
    Unknown,
    /// On something that ends with the function that made or was given it.
    Own,
}

/// What a value is found by: it was there before the call.
const FINDS: [&str; 8] = [
    "GetService",
    "WaitForChild",
    "FindFirstChild",
    "FindFirstChildOfClass",
    "FindFirstChildWhichIsA",
    "FindFirstAncestor",
    "GetPropertyChangedSignal",
    "GetAttributeChangedSignal",
];

impl Script {
    /// Whether an expression makes something new, as `Instance.new()`,
    /// `Button:Clone()` or the game's own functions do.
    fn makes(&self, names: &Names, value: &Range<usize>) -> bool {
        let mut calls = names.calls.iter();
        calls.any(|call| {
            let method = self.text(&call.callee).rsplit([':', '.']).next();
            call.bytes.start == value.start
                && call.bytes.end <= value.end
                && !method.is_some_and(|method| FINDS.contains(&method))
        })
    }

    /// The local an expression begins with, followed to the one that something
    /// was first kept in; None for what the game has, `Err` for what is new.
    fn origin(&self, names: &Names, value: &Range<usize>) -> Result<Option<usize>, ()> {
        let text = self.text(value);
        let is_new = text.starts_with(['{', '"', '`']) || text.starts_with("function");
        if is_new || self.makes(names, value) {
            return Err(());
        }
        let used = names.uses.iter().find(|used| used.start == value.start);
        let Some(definition) = used.and_then(|used| used.definition) else {
            return Ok(None);
        };
        let known = &names.definitions[definition];
        let mut uses = names.uses.iter();
        let is_given_later = uses.any(|used| used.writes && used.definition == Some(definition));
        let value = known.value.as_ref();
        match value.filter(|value| self.text(value) != "nil") {
            None if is_given_later => Err(()),
            Some(value) if value.start < known.start => Ok(Some(definition)),
            Some(value) if known.function.is_some() => self.origin(names, value),
            _ => Ok(Some(definition)),
        }
    }

    /// How often the connection `call` is made, on a signal that begins with
    /// the local `origin`.
    fn runs(&self, names: &Names, call: &Call, origin: Option<usize>) -> Runs {
        let origin = origin.map(|origin| &names.definitions[origin]);
        let signal = call.callee.clone();
        let mut at = call.bytes.start;
        let mut seen = HashSet::new();
        let mut why = String::new();
        loop {
            let function = names.holding(at);
            let from = function.map_or(0, |function| names.functions[function].bytes.start);
            // A signal of what the loop goes through is another each time.
            let of_loop = |held: &Range<usize>| {
                let uses = names
                    .uses
                    .iter()
                    .filter(|used| signal.contains(&used.start));
                let mut own = uses.filter_map(|used| names.definitions.get(used.definition?));
                own.any(|own| held.contains(&own.start))
            };
            let repeats = names
                .loops
                .iter()
                .any(|held| held.start >= from && held.contains(&at) && !of_loop(held));
            if repeats {
                return Runs::Again(format!("{why}in a loop"));
            }
            let Some(function) = function else {
                return Runs::Once;
            };
            let known = &names.functions[function];
            let is_own = origin.is_some_and(|origin| origin.function == Some(function));
            let name = known.name.as_deref().unwrap_or_default();
            let each = if name.ends_with(".OnServerInvoke") {
                Some(name.to_string())
            } else {
                match self.taker(names, function) {
                    Taker::Signal(signal) => Some(signal),
                    Taker::Now(call) => {
                        if is_own {
                            return Runs::Own;
                        }
                        at = call;
                        continue;
                    }
                    Taker::Nobody => None,
                }
            };
            if let Some(each) = each {
                // A new instance comes with each of these, the same player with
                // each call of a remote.
                let is_new = is_own && !each.contains("OnServer") && !each.starts_with(['"', '\'']);
                return match is_new {
                    true => Runs::Own,
                    false => Runs::Again(format!("{why}each {each}")),
                };
            }
            let last = name.rsplit('.').next().unwrap_or_default().to_lowercase();
            const BEGINS: [&str; 7] =
                ["init", "start", "setup", "main", "run", "onstart", "oninit"];
            if BEGINS.contains(&last.trim_start_matches('_')) {
                return Runs::Once;
            }
            let mut calls = names.calls.iter().filter(|call| {
                !name.is_empty() && self.text(&call.callee).trim().replace(':', ".") == name
            });
            let (first, more) = (calls.next(), calls.next());
            match (first, more) {
                _ if is_own && origin.is_some_and(|origin| origin.value.is_some()) => {
                    return Runs::Own;
                }
                (Some(call), None) if !is_own && seen.insert(function) && !name.contains('.') => {
                    let mut uses = names
                        .uses
                        .iter()
                        .filter(|used| signal.contains(&used.start));
                    // What the function was given makes it another signal.
                    if uses.any(|used| {
                        let known = used.definition.map(|known| &names.definitions[known]);
                        known.is_some_and(|known| known.function == Some(function))
                    }) {
                        return Runs::Own;
                    }
                    why = format!("{name}, {why}");
                    at = call.bytes.start;
                }
                _ if is_own => return Runs::Own,
                _ => return Runs::Unknown,
            }
        }
    }

    /// What takes a function where it is written or by its name.
    fn taker(&self, names: &Names, function: usize) -> Taker {
        let known = &names.functions[function];
        let name = known.name.as_deref().unwrap_or_default();
        let taken = names.calls.iter().filter(|call| {
            call.arguments.iter().any(|given| {
                given.contains(&known.bytes.start) && call.function == known.around
                    || !name.is_empty() && self.text(given) == name
            })
        });
        for call in taken {
            let callee = self.text(&call.callee);
            let (signal, method) = callee.rsplit_once([':', '.']).unwrap_or(("", callee));
            match method {
                "Connect" | "ConnectParallel" => return Taker::Signal(signal.to_string()),
                "spawn" | "defer" | "delay" | "pcall" | "xpcall" | "Once" | "wrap" => {
                    return Taker::Now(call.bytes.start);
                }
                _ => {}
            }
            let first = call.arguments.first().map(|first| self.text(first));
            if let Some(event) = first.filter(|first| first.starts_with(['"', '\''])) {
                return Taker::Signal(event.to_string());
            }
        }
        Taker::Nobody
    }
}

enum Taker {
    /// It runs each time this fires.
    Signal(String),
    /// It runs where the call at this byte is.
    Now(usize),
    Nobody,
}

/// `rbx sg --unkept`.
pub(super) fn unkept(root: &Path, source: &Path, args: &ScriptGrepArgs) -> Result<Value, Failure> {
    let mapping = ScriptMapping::new(root, source);
    let scope = args
        .scope
        .iter()
        .chain(&args.paths)
        .cloned()
        .collect::<Vec<_>>();
    let scope = Scopes::named(&mapping, &scope)?;
    let project = Project::read(root, &mapping)?;
    let found = project.0.par_iter().map(|script| {
        let linked = &script.linked;
        let mut found = (Vec::new(), Vec::new(), [0, 0]);
        let is_searched = scope.holds(&linked.file) && linked.text.contains(":Connect");
        let Some(names) = is_searched.then(|| script.names()).flatten() else {
            return found;
        };
        let lines = linked.text.lines().collect::<Vec<_>>();
        for call in names
            .calls
            .iter()
            .filter(|call| call.dropped && call.function.is_some())
        {
            let callee = script.text(&call.callee);
            if !callee.ends_with(":Connect") && !callee.ends_with(":ConnectParallel") {
                continue;
            }
            let (signal, _) = callee.rsplit_once(':').unwrap_or_default();
            let signal = call.callee.start..call.callee.start + signal.len();
            let runs = match script.origin(names, &signal) {
                Ok(origin) => script.runs(names, call, origin),
                Err(()) => Runs::Own,
            };
            let line = call.lines.0;
            let hit = |mark: String| json!({ "line": line, "text": lines[line - 1], "mark": mark });
            match runs {
                Runs::Again(why) => found.0.push(hit(why)),
                Runs::Once => found.2[0] += 1,
                Runs::Own => found.2[1] += 1,
                Runs::Unknown => {
                    let function = call.function.map(|function| &names.functions[function]);
                    found.1.push(hit(match function {
                        Some(Function {
                            name: Some(name), ..
                        }) if !name.is_empty() => {
                            format!("in {name}")
                        }
                        Some(function) => format!("in the function on line {}", function.lines.0),
                        None => String::new(),
                    }));
                }
            }
        }
        found
    });
    let found = found.collect::<Vec<_>>();
    let rows = |hits: Vec<&[Value]>, mut left: usize| {
        let rows = project.0.iter().zip(hits).filter_map(|(script, hits)| {
            let hits = &hits[..hits.len().min(left)];
            left -= hits.len();
            (!hits.is_empty()).then(|| json!({ "path": script.linked.file, "hits": hits }))
        });
        rows.collect::<Vec<_>>()
    };
    let total = found.iter().map(|found| found.0.len()).sum::<usize>();
    let of_callers = found.iter().map(|found| found.1.len()).sum::<usize>();
    let shown = args.limit.unwrap_or(BY_CALLER);
    let again = rows(found.iter().map(|found| &found.0[..]).collect(), total);
    let unknown = rows(found.iter().map(|found| &found.1[..]).collect(), shown);
    let count = |at: usize| found.iter().map(|found| found.2[at]).sum::<usize>();
    let mut notes = scope.unknown;
    if of_callers > shown {
        notes.push(format!(
            "{shown} of {of_callers} connections shown that a caller decides about: --in FOLDER keeps to a part, -l {of_callers} shows all"
        ));
    }
    if total == 0 {
        notes.push("no connection is made again and again and kept nowhere".to_string());
    }
    let mut result = json!({ "results": again, "totalMatches": total });
    if !unknown.is_empty() {
        result["byCaller"] = json!(unknown);
    }
    if count(0) + count(1) > 0 {
        result["harmless"] = json!({ "once": count(0), "ownInstance": count(1) });
    }
    if !notes.is_empty() {
        result["note"] = json!(notes.join("\n"));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_tells_what_handles_a_remote_and_which_connections_pile_up() {
        let root = crate::tests::support::temp_dir("remotes");
        for (file, source) in [
            (
                "renium.project.jsonc",
                r#"{"schemaVersion":1,"name":"remotes"}"#,
            ),
            (
                "src/ReplicatedStorage/Net.luau",
                r#"local Net = {}
function Net.On(name, handler)
	script[name].OnServerEvent:Connect(handler)
end
function Net.Fire(name, ...)
	script[name]:FireServer(...)
end
return Net"#,
            ),
            (
                "src/ServerScriptService/Shop.server.luau",
                r#"local Remotes = game.ReplicatedStorage.Remotes
local Net = require(game.ReplicatedStorage.Net)
local function pay(player, price)
	player.Coins.Value -= price
end
local function buy(player, item)
	pay(player, 5)
end
Remotes.Buy.OnServerEvent:Connect(buy)
Remotes:WaitForChild("Gift").OnServerEvent:Connect(buy)
Net.On("Sell", function(player)
	workspace.ChildAdded:Connect(print)
	player.CharacterAdded:Connect(print)
end)
Remotes.Ask.OnServerInvoke = function(player)
	return true
end
local part = workspace.Part
local function watch()
	part.Touched:Connect(print)
end
while true do
	watch()
	task.wait(1)
end"#,
            ),
            (
                "src/StarterPlayer/StarterPlayerScripts/Ui.client.luau",
                r#"local Remotes = game.ReplicatedStorage.Remotes
local Net = require(game.ReplicatedStorage.Net)
Remotes.Buy:FireServer(game.Items[1])
Net.Fire("Sell", 3)
Remotes.Lost:FireServer()
workspace.ChildAdded:Connect(function(child)
	child.Changed:Connect(print)
	game.Lighting.Changed:Connect(print)
end)"#,
            ),
        ] {
            let file = root.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, source).unwrap();
        }
        let source = root.join("src");
        let search = |line: &[&str]| {
            let line = ["rbx", "sg"].iter().chain(line);
            let mut matches = crate::cli::command().try_get_matches_from(line).unwrap();
            let (_, mut matches) = matches.remove_subcommand().unwrap();
            let args = <ScriptGrepArgs as clap::FromArgMatches>::from_arg_matches_mut(&mut matches);
            let args = args.unwrap();
            let search = if args.remotes { remotes } else { unkept };
            let value = search(&root, &source, &args).map_err(|failure| failure.0.m);
            super::super::tools::script_hits_text(&value.unwrap())
        };
        assert_eq!(
            search(&["--remotes", "--in", "ServerScriptService"]),
            "src/ServerScriptService/Shop.server.luau
3-5 pay, called for Buy
local function pay(player, price)
	player.Coins.Value -= price
end
6-8 Buy, fired by Ui:3 (game.Items[1]), connected on line 9; Gift, no script fires it, connected on line 10
local function buy(player, item)
	pay(player, 5)
end
11-14 Sell, fired by Ui:4 (3)
Net.On(\"Sell\", function(player)
	workspace.ChildAdded:Connect(print)
	player.CharacterAdded:Connect(print)
end)
15-17 Ask, no script fires it
Remotes.Ask.OnServerInvoke = function(player)
	return true
end"
        );
        assert_eq!(
            search(&["--unkept"]),
            "src/ServerScriptService/Shop.server.luau
12: workspace.ChildAdded:Connect(print) (each \"Sell\")
13: player.CharacterAdded:Connect(print) (each \"Sell\")
20: part.Touched:Connect(print) (watch, in a loop)
src/StarterPlayer/StarterPlayerScripts/Ui.client.luau
8: game.Lighting.Changed:Connect(print) (each workspace.ChildAdded)
made once for each call of a function that other scripts may call:
src/ReplicatedStorage/Net.luau
3: script[name].OnServerEvent:Connect(handler) (in Net.On)
left out: 1 on what the function around them made or was given, which ends with it"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
