//! `rbx se`: replaces text in script files, checks the result as `rbx ck`
//! does and pushes the changed files, in one call. Nothing is written unless
//! every replacement of every file applies and every changed file parses.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::{Value, json};

use super::DaemonFailure;
use super::block_move::{Side, move_block};
use super::luau_types::{Analysis, Head, modern, scripts_of, told_olds};
use super::requires::{Written, astray, circle_with, stands_at};
use super::tools::{
    ScriptMapping, has_script_extension, read_script, relative, resolve_read_target,
    scripts_of_folder, split_target,
};
use crate::app::mcp::checks::quoted;
use crate::app::output::{ReportedFailure, emit_global_output};
use crate::bytecode::apply_file_mutations;
use crate::bytecode::edit::{ScriptFileEntry, register_script_file};
use crate::cli::syntax::syntax_failure;
use crate::cli::{BridgeConnectionArgs, ProjectSourceArgs, PushEditorChangesArgs};
use crate::cloud::assets::named::script_faults;
use crate::project::config::{self, LoadedProject};
use crate::project::experience::project_path;
use crate::project::package_links::{instances_of_script, refuse_read_only_copy};
use crate::roblox::services::{DEFAULT_SYNC_SERVICES, without_game};
use crate::system::files::write_utf8_file;

/// Lines of the file printed with a refusal, across all of its places.
const SHOWN_LINES: usize = 40;
/// Line numbers listed for an OLD that occurs several times.
const LISTED_OCCURRENCES: usize = 20;
/// The scripts an answer names of those a call edited.
const LISTED_FILES: usize = 20;
/// The share of an OLD's text a place must hold to be named as the closest.
const CLOSE_ENOUGH: f64 = 0.6;

#[derive(Args)]
pub(crate) struct ScriptEditArgs {
    #[arg(
        help = "Script file, instance path (ServerScriptService.Main) or a name only one script has; a folder or a pattern (src/**/*Service.luau) stands for all of its scripts",
        value_name = "FILE"
    )]
    file: String,
    #[arg(
        help = "Text to find and its replacement, in pairs applied in order: OLD must occur exactly once in the file as the earlier pairs left it, an empty NEW deletes it. Or blocks of <<<<<<< SEARCH, OLD, =======, NEW, >>>>>>> REPLACE, given as one text or piped in for -",
        value_name = "OLD NEW",
        num_args = 0..,
        trailing_var_arg = true,
        allow_hyphen_values = true
    )]
    edits: Vec<String>,
    #[arg(
        help = "After a file's pairs: go on with the pairs of another file (rbx se FILE OLD NEW -f FILE OLD NEW)",
        short = 'f',
        long = "file",
        value_name = "FILE"
    )]
    more_files: Vec<String>,
    #[arg(
        help = "Replace every occurrence of each OLD (at least one) instead of exactly one, in a folder those of all its scripts",
        long
    )]
    all: bool,
    #[arg(
        help = "Read each OLD as a regular expression, in which ^ and $ are the ends of a line; NEW takes $1 for what its first group matched",
        short = 'E',
        long
    )]
    regex: bool,
    #[arg(
        help = "Find whole words only: -w wait leaves waitForMap and await alone",
        short = 'w',
        long = "word-regexp",
        alias = "word"
    )]
    word: bool,
    #[arg(
        help = "Write the newer name of Roblox's API for every old one that is certain to do the same (wait -> task.wait, :connect -> :Connect of a known signal) in the script or folder, and list the others; takes no OLD NEW",
        long,
        conflicts_with_all = ["new", "to", "strict"]
    )]
    modernize: bool,
    #[arg(
        help = "Begin with --!strict every script of the script or folder that was checked and has no type error under it; takes no OLD NEW",
        long,
        conflicts_with_all = ["new", "to"]
    )]
    strict: bool,
    #[arg(help = "Write the files and push nothing", long)]
    no_push: bool,
    /// It pushes anyway; the other editing commands need the word.
    #[arg(long = "push", hide = true)]
    _push: bool,
    #[arg(
        help = "Create FILE as a new script from the source in the file named next (rbx se FILE --new DRAFT) or on stdin, with its store entry and folders for parents that neither the project nor Studio has (the class comes from the file name: .server.luau Script, .client.luau LocalScript, .luau ModuleScript)",
        long,
        conflicts_with = "all"
    )]
    new: bool,
    #[arg(
        help = "Move the lines or the parts named after FILE (rbx se Shop:120-310 --to ShopPrices, rbx se Shop:Buy,Sell --to src/ServerScriptService/Lib/Trade) into this module, a new one beside FILE where no script has the name: what only they use goes along, requires and services they need are made there too, and FILE keeps aliases of what it or others still call",
        long,
        value_name = "MODULE",
        conflicts_with_all = ["all", "new"]
    )]
    to: Option<String>,
}

impl ScriptEditArgs {
    /// Whether it writes files and pushes nothing.
    pub(crate) fn stays_local(self) -> bool {
        self.no_push || edit_request(self).is_ok_and(|request| request.no_push)
    }
}

struct Pair {
    old: String,
    new: String,
    /// What OLD means where it is not taken as text.
    pattern: Option<Regex>,
}

/// What a call does to scripts without a text of its own.
#[derive(Clone, Copy, PartialEq)]
enum Rewrite {
    Modernize,
    Strict,
}

struct Target {
    file: String,
    pairs: Vec<Pair>,
}

struct Request {
    targets: Vec<Target>,
    /// The first target is a script to create, from the text of `draft` or
    /// of stdin.
    new: bool,
    draft: Option<String>,
    rewrite: Option<Rewrite>,
    /// The module the parts named after the first target move into.
    to: Option<String>,
    all: bool,
    no_push: bool,
    place: Option<String>,
    project: Option<PathBuf>,
}

impl Pair {
    /// Reads OLD as a regular expression, or as text that is a whole word, and
    /// NEW as what replaces it: `$1` or `\1` for a group.
    fn read_as_pattern(&mut self, regex: bool, word: bool) -> Result<()> {
        static GROUP: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"[$\\](\d+)").expect("a pattern of this file"));
        let old = lf(&self.old).into_owned();
        let text = match regex {
            true => old,
            false => regex::escape(&old),
        };
        let text = match word {
            true => format!(r"\b{{start-half}}(?:{text})\b{{end-half}}"),
            false => text,
        };
        let read = RegexBuilder::new(&text).multi_line(true).build();
        let read = read.map_err(|error| {
            let reason = super::script_query::refusal(&self.old, &error.to_string());
            anyhow!(reason.replace("use rbx sg -E", "use -E"))
        })?;
        self.new = match regex {
            true => GROUP.replace_all(&self.new, "$${$1}").into_owned(),
            false => self.new.replace('$', "$$"),
        };
        self.pattern = Some(read);
        Ok(())
    }
}

/// The option a value is, as `--no-push` or `--place=NAME`.
fn option_named(value: &str) -> Option<&str> {
    let name = value.split_once('=').map_or(value, |(name, _)| name);
    let commands = crate::cli::commands_for(&["se".into()]);
    let own = commands.find_subcommand("se")?;
    (own.get_arguments().chain(commands.get_arguments()))
        .any(|option| crate::cli::respell::is_typed(option, name))
        .then_some(name)
}

/// A value that reads like an option where an OLD was expected.
fn option_hint(value: &str) -> &'static str {
    if value.starts_with('-') && !value.contains(char::is_whitespace) {
        "; `rbx se --help` lists the options, and this is none of them"
    } else {
        ""
    }
}

const BLOCK: [&str; 3] = ["<<<<<<< SEARCH", "=======", ">>>>>>> REPLACE"];

/// The pairs of a text that marks each off by the lines of `BLOCK`. A block
/// without NEW takes the lines of its OLD out.
fn block_pairs(text: &str, file: &str) -> Result<Vec<Pair>> {
    let mut pairs = Vec::new();
    let mut lines = text.lines();
    while let Some(first) = lines.find(|line| !line.trim().is_empty()) {
        let mut until = |mark: &str| {
            let mut part = Vec::new();
            loop {
                match lines.next()? {
                    line if line.trim_end() == mark => return Some(part.join("\n")),
                    line => part.push(line),
                }
            }
        };
        let read = (first.trim() == BLOCK[0])
            .then(|| until(BLOCK[1]).zip(until(BLOCK[2])))
            .flatten();
        let Some((old, new)) = read else {
            bail!(
                "Block {} of {file} is not {}, OLD, {}, NEW, {}, each mark on a line of its own",
                pairs.len() + 1,
                BLOCK[0],
                BLOCK[1],
                BLOCK[2]
            );
        };
        if old.is_empty() {
            bail!("Pair {} of {file} has an empty OLD", pairs.len() + 1);
        }
        pairs.push(marked_pair(old, new));
    }
    Ok(pairs)
}

fn marked_pair(mut old: String, new: String) -> Pair {
    if new.is_empty() {
        old.push('\n');
    }
    Pair {
        old,
        new,
        pattern: None,
    }
}

/// The pair of a text that has only the mark between OLD and NEW. Where no
/// line is the whole mark, one of at least three `=` is.
fn halves(text: &str) -> Option<Pair> {
    let lines = text.lines().map(str::trim_end).collect::<Vec<_>>();
    let is_whole = lines.contains(&BLOCK[1]);
    let is_mark = |line: &&str| match is_whole {
        true => *line == BLOCK[1],
        false => line.len() >= 3 && line.bytes().all(|byte| byte == b'='),
    };
    let lines = text.lines().collect::<Vec<_>>();
    let mut parts = lines
        .split(|line| is_mark(&line.trim_end()))
        .map(|part| part.join("\n"));
    let (old, new) = parts.next().zip(parts.next())?;
    (parts.next().is_none() && !old.is_empty()).then(|| marked_pair(old, new))
}

/// Puts the blocks piped in for a lone `-` in its place.
fn read_blocks(args: &mut ScriptEditArgs, stdin: &mut dyn Read) -> Result<()> {
    // `se FILE -f -` means the same.
    if args.edits.is_empty() && args.more_files == ["-"] {
        args.edits.append(&mut args.more_files);
    }
    let mut edits = args.edits.iter();
    let lone = edits.next().is_some_and(|value| value == "-")
        && edits.next().is_none_or(|next| option_named(next).is_some());
    if lone && !args.new {
        args.edits[0] = crate::app::context::read_given_text(stdin)?;
    }
    Ok(())
}

/// The files and pairs of a command line. Everything after the first OLD
/// reaches this as plain values, so `-f FILE`, `--all`, `--no-push` and
/// `--place` are read here, and only where an OLD would start: a NEW may be
/// any text.
fn edit_request(mut args: ScriptEditArgs) -> Result<Request> {
    if args.more_files.len() == 1 {
        // `se -f FILE OLD NEW`: the first OLD was read as FILE.
        let first_old = std::mem::replace(&mut args.file, args.more_files.remove(0));
        args.edits.insert(0, first_old);
    } else if !args.more_files.is_empty() {
        bail!(
            "-f FILE comes after the pairs of the file before it (rbx se FILE OLD NEW -f FILE OLD NEW)"
        );
    }
    let asks = |given: bool, flag: &str| given || args.edits.iter().any(|value| value == flag);
    let mut request = Request {
        targets: Vec::new(),
        new: args.new,
        draft: None,
        rewrite: match (
            asks(args.modernize, "--modernize"),
            asks(args.strict, "--strict"),
        ) {
            (true, _) => Some(Rewrite::Modernize),
            (_, true) => Some(Rewrite::Strict),
            _ => None,
        },
        to: args.to,
        all: args.all,
        no_push: args.no_push,
        place: None,
        project: None,
    };
    let mut target = Target {
        file: args.file,
        pairs: Vec::new(),
    };
    let mut values = args.edits.into_iter().peekable();
    while let Some(value) = values.next() {
        match value.as_str() {
            "--all" => request.all = true,
            "--no-push" => request.no_push = true,
            "--push" => {}
            "-E" | "--regex" => args.regex = true,
            "-w" | "--word-regexp" => args.word = true,
            "-Ew" | "-wE" => (args.regex, args.word) = (true, true),
            "--modernize" | "--strict" => {}
            "--to" if request.to.is_none() && target.pairs.is_empty() => {
                request.to = Some(values.next().context("--to needs a MODULE after it")?);
            }
            "--place" => {
                request.place = Some(values.next().context("--place needs a value after it")?);
            }
            "--project" => {
                request.project = Some(PathBuf::from(
                    values.next().context("--project needs a path after it")?,
                ));
            }
            _ if value.starts_with("--place=") => {
                request.place = Some(value["--place=".len()..].to_string());
            }
            _ if value.starts_with("--project=") => {
                request.project = Some(PathBuf::from(&value["--project=".len()..]));
            }
            _ if request.new && request.draft.is_none() && !value.starts_with('-') => {
                request.draft = Some(value);
            }
            "-" if request.new => {}
            _ if request.new => bail!(
                "--new takes one FILE and its source, from a file or stdin (rbx se FILE --new DRAFT), no OLD NEW pairs"
            ),
            "-f" | "--file" => {
                let file = values.next().context("-f needs a FILE after it")?;
                let finished = std::mem::replace(
                    &mut target,
                    Target {
                        file,
                        pairs: Vec::new(),
                    },
                );
                request.targets.push(finished);
            }
            _ if request.rewrite.is_some() => {
                let file = std::mem::replace(&mut target.file, value);
                let pairs = Vec::new();
                request.targets.push(Target { file, pairs });
            }
            _ if request.to.is_some() => bail!(
                "--to takes one FILE with its lines or parts and the module they go to (rbx se Shop:120-310 --to ShopPrices), no OLD NEW pairs"
            ),
            _ if value.trim_start().starts_with(BLOCK[0]) => {
                target.pairs.extend(block_pairs(&value, &target.file)?);
            }
            "" => bail!(
                "Pair {} of {} has an empty OLD",
                target.pairs.len() + 1,
                target.file
            ),
            _ => {
                let Some(new) = values.next_if(|new| option_named(new).is_none()) else {
                    if let Some(pair) = halves(&value) {
                        target.pairs.push(pair);
                        continue;
                    }
                    bail!(
                        "Pair {} of {} has no NEW: values come in OLD NEW pairs, and an empty NEW (\"\") deletes OLD{}",
                        target.pairs.len() + 1,
                        target.file,
                        option_hint(&value)
                    );
                };
                target.pairs.push(Pair {
                    old: value,
                    new,
                    pattern: None,
                });
            }
        }
    }
    request.targets.push(target);
    if args.regex || args.word {
        let targets = request.targets.iter_mut();
        for pair in targets.flat_map(|target| &mut target.pairs) {
            pair.read_as_pattern(args.regex, args.word)?;
        }
    }
    let mut targets = request.targets.iter();
    let takes_pairs = !request.new && request.to.is_none() && request.rewrite.is_none();
    if let Some(empty) = targets.find(|target| takes_pairs && target.pairs.is_empty()) {
        bail!(
            "{} has no OLD NEW pair (rbx se FILE OLD NEW; rbx se FILE --new DRAFT creates a script)",
            empty.file
        );
    }
    Ok(request)
}

/// A script's text with every CRLF read as LF, and where each CR was left
/// out, so text is found whichever line ending the file or the pair uses.
struct LfView<'a> {
    text: Cow<'a, str>,
    dropped: Vec<usize>,
}

impl<'a> LfView<'a> {
    fn new(text: &'a str) -> Self {
        if !text.contains("\r\n") {
            return Self {
                text: Cow::Borrowed(text),
                dropped: Vec::new(),
            };
        }
        let mut lf = String::with_capacity(text.len());
        let mut dropped = Vec::new();
        let mut rest = text;
        while let Some(at) = rest.find("\r\n") {
            lf.push_str(&rest[..at]);
            dropped.push(lf.len());
            lf.push('\n');
            rest = &rest[at + 2..];
        }
        lf.push_str(rest);
        Self {
            text: Cow::Owned(lf),
            dropped,
        }
    }

    /// The offset in the script's own text of an offset in the LF text; the
    /// start of a line break is its CR.
    fn original(&self, offset: usize) -> usize {
        offset + self.dropped.partition_point(|&at| at < offset)
    }
}

fn lf(text: &str) -> Cow<'_, str> {
    if text.contains("\r\n") {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

/// The 1-based line of a byte offset; an offset after the last line counts
/// as that line.
struct Lines {
    starts: Vec<usize>,
}

impl Lines {
    fn of(text: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
        if starts.len() > 1 && starts.last() == Some(&text.len()) {
            starts.pop();
        }
        Self { starts }
    }

    fn at(&self, offset: usize) -> usize {
        self.starts.partition_point(|&start| start <= offset).max(1)
    }

    fn count(&self) -> usize {
        self.starts.len()
    }
}

struct Replaced {
    text: String,
    /// What the replacement took out, as ranges of the text before it.
    removed: Vec<Range<usize>>,
    /// Where what went in at each of them lies in the text after it.
    spans: Vec<Range<usize>>,
}

enum Miss {
    Absent,
    /// The lines the occurrences start on.
    Several(Vec<usize>),
}

/// `new`, given with LF line breaks, as it replaces `range` of `text`: a line
/// that stays keeps its bytes, a changed one its line break, and an added one
/// takes that of the line before it.
fn with_line_breaks(text: &str, range: &Range<usize>, new: &str) -> String {
    let old = (text[range.clone()].split_inclusive('\n')).collect::<Vec<_>>();
    let old_lines = old.iter().map(|line| lf(line)).collect::<Vec<_>>();
    let new_lines = new.split_inclusive('\n').collect::<Vec<_>>();
    let line_break = (text[range.start..].find('\n'))
        .map(|at| range.start + at)
        .or_else(|| text[..range.start].rfind('\n'));
    let mut crlf = line_break.is_some_and(|at| text[..at].ends_with('\r'));
    let mut out = String::with_capacity(new.len());
    let old_lines = old_lines.iter().map(|line| &**line).collect::<Vec<_>>();
    for change in similar::capture_diff_slices(similar::Algorithm::Myers, &old_lines, &new_lines) {
        let replaced = &old[change.old_range()];
        for (index, line) in new_lines[change.new_range()].iter().enumerate() {
            if let Some(line) = replaced.get(index).filter(|line| line.ends_with('\n')) {
                crlf = line.ends_with("\r\n");
            }
            match line.strip_suffix('\n') {
                Some(line) if crlf => out.extend([line, "\r\n"]),
                _ => out.push_str(line),
            }
        }
    }
    out
}

/// Replaces the OLD of a pair in `text` by its NEW: its one occurrence, or
/// every one with `all`. The lines that stay and the text
/// around a replacement are kept byte for byte (`with_line_breaks`). An OLD
/// that ends in a line break also means the last line of a file that has none
/// there.
fn replace(text: &str, pair: &Pair, all: bool) -> Result<Replaced, Miss> {
    let view = LfView::new(text);
    let (old, new) = (lf(&pair.old), lf(&pair.new));
    let mut found = match &pair.pattern {
        Some(pattern) => {
            let found = pattern.captures_iter(&view.text).map(|groups| {
                let mut written = String::new();
                groups.expand(&new, &mut written);
                (groups.get_match().range(), Cow::Owned(written))
            });
            found.collect::<Vec<_>>()
        }
        None => {
            let found = view.text.match_indices(&*old);
            let found = found.map(|(at, old)| (at..at + old.len(), Cow::Borrowed(&*new)));
            found.collect()
        }
    };
    if found.is_empty() {
        let last = old.strip_suffix('\n').filter(|last| !last.is_empty());
        let last = last.filter(|last| pair.pattern.is_none() && view.text.ends_with(last));
        let Some(last) = last else {
            return Err(Miss::Absent);
        };
        let place = view.text.len() - last.len()..view.text.len();
        found.push((place, Cow::Borrowed(new.strip_suffix('\n').unwrap_or(&new))));
    }
    if found.len() > 1 && !all {
        let lines = Lines::of(&view.text);
        return Err(Miss::Several(
            found.iter().map(|(at, _)| lines.at(at.start)).collect(),
        ));
    }
    let mut out = String::with_capacity(text.len() + new.len() * found.len());
    let mut removed = Vec::with_capacity(found.len());
    let mut spans = Vec::with_capacity(found.len());
    let mut cursor = 0;
    for (place, new) in found {
        let range = view.original(place.start)..view.original(place.end);
        out.push_str(&text[cursor..range.start]);
        let inserted = with_line_breaks(text, &range, &new);
        spans.push(out.len()..out.len() + inserted.len());
        out.push_str(&inserted);
        cursor = range.end;
        removed.push(range);
    }
    out.push_str(&text[cursor..]);
    Ok(Replaced {
        text: out,
        removed,
        spans,
    })
}

/// Where an offset of the text before a replacement lies after it. An offset
/// inside a removed range goes to the start of what replaced it, or to its
/// end when the offset ends a span.
fn moved(offset: usize, replaced: &Replaced, end: bool) -> usize {
    let mut shift = 0isize;
    for (range, span) in replaced.removed.iter().zip(&replaced.spans) {
        if range.end <= offset {
            shift += span.len() as isize - range.len() as isize;
        } else if range.start < offset {
            return if end { span.end } else { span.start };
        } else {
            break;
        }
    }
    offset.saturating_add_signed(shift)
}

/// The line ranges the spans cover in `text`, in line order, with ranges
/// that touch joined. A span without text (a deletion) is the line it was
/// taken from.
fn line_ranges(text: &str, spans: &[Range<usize>]) -> Vec<(usize, usize)> {
    let lines = Lines::of(text);
    let mut ranges = spans
        .iter()
        .map(|span| {
            let first = lines.at(span.start);
            let last = if span.is_empty() {
                first
            } else {
                lines.at(span.end - 1)
            };
            (first, last)
        })
        .collect::<Vec<_>>();
    ranges.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (first, last) in ranges {
        match joined.last_mut() {
            Some(previous) if first <= previous.1 + 1 => previous.1 = previous.1.max(last),
            _ => joined.push((first, last)),
        }
    }
    joined
}

fn span_text(first: usize, last: usize) -> String {
    if first == last {
        first.to_string()
    } else {
        format!("{first}-{last}")
    }
}

/// Line ranges as `line 12` or `lines 120-134, 201`.
fn lines_text(ranges: &[(usize, usize)]) -> String {
    let listed = ranges
        .iter()
        .map(|&(first, last)| span_text(first, last))
        .collect::<Vec<_>>()
        .join(", ");
    let one_line = matches!(ranges, [(first, last)] if first == last);
    format!("{} {listed}", if one_line { "line" } else { "lines" })
}

/// Where a line of an OLD stands in it: a first line may start inside a
/// line of the file and a last one may end inside one.
#[derive(Clone, Copy)]
enum Edge {
    Only,
    First,
    Middle,
    Last,
}

impl Edge {
    fn of(index: usize, count: usize) -> Self {
        match (index, count) {
            (_, 1) => Self::Only,
            (0, _) => Self::First,
            (index, count) if index + 1 == count => Self::Last,
            _ => Self::Middle,
        }
    }

    fn fits(self, old: &str, line: &str) -> bool {
        match self {
            Self::Only => line.contains(old),
            Self::First => line.ends_with(old),
            Self::Middle => line == old,
            Self::Last => line.starts_with(old),
        }
    }
}

/// How much of a line of an OLD a line of the file holds, both without the
/// space around them: 1 when it fits, else the share that their common start
/// and common end cover.
fn likeness(edge: Edge, old: &str, line: &str) -> f64 {
    if edge.fits(old, line) {
        return 1.0;
    }
    if old.is_empty() || line.is_empty() {
        return 0.0;
    }
    let shorter = old.len().min(line.len());
    let start = old
        .bytes()
        .zip(line.bytes())
        .take_while(|(old, line)| old == line)
        .count();
    let end = old
        .bytes()
        .rev()
        .zip(line.bytes().rev())
        .take(shorter - start)
        .take_while(|(old, line)| old == line)
        .count();
    (start + end) as f64 / old.len().max(line.len()) as f64
}

/// The place of a file closest to an OLD that does not occur in it.
struct Closest {
    first: usize,
    last: usize,
    /// Every line fits once the space at the ends of the lines is left out.
    spacing_only: bool,
    matched: usize,
    of: usize,
    /// The runs of lines whose text is not the OLD's.
    differing: Vec<(usize, usize)>,
}

/// Finds the lines of `text` that an absent `old` most likely meant, both
/// with LF line breaks: the window of lines that holds most of the OLD's
/// text when lines are compared without the space around them. None when no
/// window holds enough of it.
fn closest_place(text: &str, old: &str) -> Option<Closest> {
    let file = text.lines().collect::<Vec<_>>();
    let mut wanted = old.split('\n').collect::<Vec<_>>();
    while wanted.last().is_some_and(|line| line.trim().is_empty()) {
        wanted.pop();
    }
    let blank = wanted
        .iter()
        .take_while(|line| line.trim().is_empty())
        .count();
    let wanted = &wanted[blank..];
    if wanted.is_empty() || file.is_empty() {
        return None;
    }
    let count = wanted.len();
    let bare_file = file.iter().map(|line| line.trim()).collect::<Vec<_>>();
    let bare_wanted = wanted.iter().map(|line| line.trim()).collect::<Vec<_>>();
    let weight = |index: usize| (bare_wanted[index].len() + 1) as f64;
    let total = (0..count).map(weight).sum::<f64>();
    let in_file = |start: isize, index: usize| {
        usize::try_from(start + index as isize)
            .ok()
            .filter(|line| *line < file.len())
    };
    let mut best = (0.0, 0isize);
    for start in 1 - count as isize..file.len() as isize {
        let score = (0..count)
            .filter_map(|index| Some((index, in_file(start, index)?)))
            .map(|(index, line)| {
                weight(index)
                    * likeness(Edge::of(index, count), bare_wanted[index], bare_file[line])
            })
            .sum::<f64>();
        if score > best.0 {
            best = (score, start);
        }
    }
    let (score, start) = best;
    if score < CLOSE_ENOUGH * total {
        return None;
    }
    let window = (0..count)
        .filter_map(|index| Some((index, in_file(start, index)?)))
        .collect::<Vec<_>>();
    let matched = window
        .iter()
        .filter(|(index, line)| Edge::of(*index, count).fits(bare_wanted[*index], bare_file[*line]))
        .count();
    let mut differing: Vec<(usize, usize)> = Vec::new();
    for &(index, line) in &window {
        if Edge::of(index, count).fits(wanted[index], file[line]) {
            continue;
        }
        match differing.last_mut() {
            Some(run) if run.1 == line => run.1 = line + 1,
            _ => differing.push((line + 1, line + 1)),
        }
    }
    let (first, last) = (window.first()?.1 + 1, window.last()?.1 + 1);
    if differing.is_empty() {
        differing.push((first, last));
    }
    Some(Closest {
        first,
        last,
        spacing_only: matched == count,
        matched,
        of: count,
        differing,
    })
}

/// A run of the file's lines as a refusal prints it.
struct Shown {
    first: usize,
    last: usize,
    text: String,
}

/// The text of the runs, `SHOWN_LINES` lines at most, and how many lines of
/// them that left out.
fn shown_runs(text: &str, runs: &[(usize, usize)]) -> (Vec<Shown>, usize) {
    let lines = text.lines().collect::<Vec<_>>();
    let mut shown = Vec::new();
    let mut left = SHOWN_LINES;
    let mut hidden = 0;
    for &(first, last) in runs {
        let length = last + 1 - first;
        let taken = length.min(left);
        left -= taken;
        hidden += length - taken;
        if taken > 0 {
            shown.push(Shown {
                first,
                last: first + taken - 1,
                text: lines[first - 1..first - 1 + taken].join("\n"),
            });
        }
    }
    (shown, hidden)
}

/// Why nothing was written.
enum Refusal {
    Absent {
        file: String,
        pair: usize,
        /// The file held the OLD until an earlier pair of the call changed it.
        taken_by_earlier_pair: bool,
        closest: Option<(Closest, Vec<Shown>, usize)>,
        /// Earlier pairs moved the lines, so the numbers are not the file's.
        renumbered: bool,
        hint: &'static str,
    },
    Several {
        file: String,
        pair: usize,
        lines: Vec<usize>,
        renumbered: bool,
    },
    /// The OLD of a folder's pair that none of its scripts has, or several do.
    InFolder {
        folder: String,
        pair: usize,
        scripts: usize,
        places: Vec<(String, usize)>,
    },
    Syntax {
        file: String,
        edited: bool,
        line: Option<usize>,
        reason: String,
        text: Option<String>,
        /// The file's own syntax error, when it did not parse before either.
        before: Option<String>,
    },
}

const RENUMBERED: &str = " (line numbers as the earlier pairs leave them)";

impl Refusal {
    fn text(&self) -> String {
        match self {
            Self::Absent {
                file,
                pair,
                taken_by_earlier_pair,
                closest,
                renumbered,
                hint,
            } => {
                let mut text = format!("{file} pair {pair}: OLD not found");
                if *taken_by_earlier_pair {
                    text.push_str("; an earlier pair of this call changed that text, and pairs apply in order");
                    return text;
                }
                let Some((closest, shown, hidden)) = closest else {
                    text.push_str(&format!("; nothing in the file is close to it{hint}"));
                    return text;
                };
                let place = lines_text(&[(closest.first, closest.last)]);
                let how = if closest.spacing_only {
                    " (only indentation or trailing space differs)".to_string()
                } else if closest.of > 1 {
                    format!(" ({} of OLD's {} lines match)", closest.matched, closest.of)
                } else {
                    String::new()
                };
                let note = if *renumbered { RENUMBERED } else { "" };
                text.push_str(&format!("; closest is {place}{how}{note}. The file has:"));
                for run in shown {
                    text.push_str(&format!(
                        "\n{}:\n{}",
                        span_text(run.first, run.last),
                        run.text
                    ));
                }
                if *hidden > 0 {
                    text.push_str(&format!("\n{hidden} more lines differ"));
                }
                text
            }
            Self::Several {
                file,
                pair,
                lines,
                renumbered,
            } => {
                let listed = lines
                    .iter()
                    .take(LISTED_OCCURRENCES)
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                let more = match lines.len().saturating_sub(LISTED_OCCURRENCES) {
                    0 => String::new(),
                    more => format!(" and {more} more"),
                };
                let note = if *renumbered { RENUMBERED } else { "" };
                format!(
                    "{file} pair {pair}: OLD occurs {} times, at lines {listed}{more}{note}; give more of the text around the one you mean, or --all for every one",
                    lines.len()
                )
            }
            Self::InFolder {
                folder,
                pair,
                scripts,
                places,
            } => {
                if places.is_empty() {
                    return format!(
                        "{folder} pair {pair}: none of its {scripts} scripts has OLD; `rbx sg OLD --in {folder}` searches them"
                    );
                }
                let found = places.iter().map(|(_, found)| found).sum::<usize>();
                let shown = places.iter().take(LISTED_OCCURRENCES);
                let mut listed = shown
                    .map(|(file, found)| format!("{file} {found}"))
                    .collect::<Vec<_>>();
                if places.len() > LISTED_OCCURRENCES {
                    listed.push(format!("{} more", places.len() - LISTED_OCCURRENCES));
                }
                format!(
                    "{folder} pair {pair}: OLD occurs {found} times ({}); --all replaces every one",
                    listed.join(", ")
                )
            }
            Self::Syntax {
                file,
                edited,
                line,
                reason,
                text,
                before,
            } => {
                let when = if *edited { " after the edits" } else { "" };
                let mut message = match line {
                    Some(line) => format!("{file}: syntax error{when}, line {line}: {reason}"),
                    None => format!("{file}{when}: {reason}"),
                };
                if let Some(before) = before {
                    message.push_str(&format!(
                        " (the file did not parse before either: {before})"
                    ));
                }
                if let (Some(line), Some(text)) = (line, text) {
                    message.push_str(&format!("\n{line}:\n{text}"));
                }
                message
            }
        }
    }

    fn json(&self) -> Value {
        match self {
            Self::Absent {
                file,
                pair,
                taken_by_earlier_pair,
                closest,
                renumbered,
                ..
            } => {
                let mut value = json!({ "file": file, "pair": pair, "error": "OLD not found" });
                if *taken_by_earlier_pair {
                    value["changedByEarlierPair"] = json!(true);
                }
                if let Some((closest, shown, _)) = closest {
                    value["closest"] = json!({
                        "lines": [closest.first, closest.last],
                        "spacingOnly": closest.spacing_only,
                        "matched": closest.matched,
                        "of": closest.of,
                        "fileText": shown
                            .iter()
                            .map(|run| json!({ "lines": [run.first, run.last], "text": run.text }))
                            .collect::<Vec<_>>(),
                    });
                    if *renumbered {
                        value["linesAfterEarlierPairs"] = json!(true);
                    }
                }
                value
            }
            Self::Several {
                file,
                pair,
                lines,
                renumbered,
            } => {
                let mut value = json!({
                    "file": file,
                    "pair": pair,
                    "error": format!("OLD occurs {} times", lines.len()),
                    "lines": lines,
                });
                if *renumbered {
                    value["linesAfterEarlierPairs"] = json!(true);
                }
                value
            }
            Self::InFolder {
                folder,
                pair,
                places,
                ..
            } => {
                let found = places.iter().map(|(_, found)| found).sum::<usize>();
                let error = match found {
                    0 => "OLD not found".to_string(),
                    _ => format!("OLD occurs {found} times"),
                };
                let files = places.iter().map(|(file, _)| file).collect::<Vec<_>>();
                json!({ "folder": folder, "pair": pair, "error": error, "files": files })
            }
            Self::Syntax {
                file,
                line,
                reason,
                before,
                ..
            } => {
                let mut value = json!({ "file": file, "error": reason });
                if let Some(line) = line {
                    value["line"] = json!(line);
                }
                if let Some(before) = before {
                    value["errorBefore"] = json!(before);
                }
                value
            }
        }
    }
}

/// Prints why nothing was written and fails the command.
fn refuse(refusals: &[Refusal]) -> Result<()> {
    let mut text = refusals
        .iter()
        .map(Refusal::text)
        .collect::<Vec<_>>()
        .join("\n");
    text.push_str("\nnothing written");
    let value = json!({
        "ok": false,
        "written": false,
        "failures": refusals.iter().map(Refusal::json).collect::<Vec<_>>(),
    });
    emit_global_output(&value, &text)?;
    Err(ReportedFailure.into())
}

fn syntax_refusal(file: &str, source: &str, original: Option<&str>) -> Option<Refusal> {
    let failure = syntax_failure(source)?;
    let text = failure
        .line
        .and_then(|line| source.lines().nth(line.checked_sub(1)?))
        .map(str::to_string);
    let before = original
        .and_then(syntax_failure)
        .map(|failure| match failure.line {
            Some(line) => format!("line {line}: {}", failure.reason),
            None => failure.reason,
        });
    Some(Refusal::Syntax {
        file: file.to_string(),
        edited: original.is_some(),
        line: failure.line,
        reason: failure.reason,
        text,
        before,
    })
}

/// Why pair `pair` of `file` did not apply to `current`, the file's text as
/// the earlier pairs left it.
fn miss_refusal(
    file: &str,
    pair: usize,
    original: &str,
    current: &str,
    asked: &Pair,
    miss: Miss,
) -> Refusal {
    let old = &*lf(&asked.old);
    let view = LfView::new(current);
    let renumbered = Lines::of(&view.text).count() != Lines::of(&lf(original)).count();
    if let Miss::Several(lines) = miss {
        return Refusal::Several {
            file: file.to_string(),
            pair,
            lines,
            renumbered,
        };
    }
    let taken_by_earlier_pair = current != original && lf(original).contains(old);
    let closest = match asked.pattern {
        Some(_) => None,
        None => closest_place(&view.text, old),
    };
    let closest = closest.map(|closest| {
        let (shown, hidden) = shown_runs(&view.text, &closest.differing);
        (closest, shown, hidden)
    });
    Refusal::Absent {
        file: file.to_string(),
        pair,
        taken_by_earlier_pair,
        closest,
        renumbered,
        hint: option_hint(old),
    }
}

struct Edited {
    text: String,
    edits: usize,
    lines: Vec<(usize, usize)>,
    /// How often each pair's OLD was there.
    found: Vec<usize>,
}

/// A pair and, where its target is a folder, which of the targets that is.
type Asked<'a> = (&'a Pair, Option<usize>);

/// Applies a file's pairs in order to its text and checks the result's
/// syntax. A pair that does not apply or a result that does not parse is
/// added to `refusals`, and the pairs after a failed one are still tried so
/// one call reports every miss. How often the OLD of a folder's pair may
/// occur is not for one of its files to say.
fn edit_text(
    file: &str,
    original: &str,
    pairs: &[Asked],
    all: bool,
    refusals: &mut Vec<Refusal>,
) -> Option<Edited> {
    let refused_before = refusals.len();
    let mut text = original.to_string();
    let mut spans: Vec<Range<usize>> = Vec::new();
    let mut found = vec![0; pairs.len()];
    for (index, (pair, folder)) in pairs.iter().enumerate() {
        match replace(&text, pair, all || folder.is_some()) {
            Ok(replaced) => {
                found[index] = replaced.spans.len();
                for span in &mut spans {
                    *span = moved(span.start, &replaced, false)..moved(span.end, &replaced, true);
                }
                spans.extend(replaced.spans.iter().cloned());
                text = replaced.text;
            }
            Err(Miss::Absent) if folder.is_some() => {}
            Err(miss) => {
                refusals.push(miss_refusal(file, index + 1, original, &text, pair, miss));
            }
        }
    }
    if refusals.len() > refused_before {
        return None;
    }
    if text != original
        && let Some(refusal) = syntax_refusal(file, &text, Some(original))
    {
        refusals.push(refusal);
        return None;
    }
    Some(Edited {
        lines: line_ranges(&text, &spans),
        edits: spans.len(),
        text,
        found,
    })
}

struct Change {
    path: PathBuf,
    file: String,
    original: String,
    edited: Edited,
}

impl Change {
    fn changed(&self) -> bool {
        self.edited.text != self.original
    }

    fn text(&self) -> String {
        if !self.changed() {
            return format!("{}: unchanged", self.file);
        }
        let edits = if self.edited.edits == 1 {
            "edit"
        } else {
            "edits"
        };
        format!(
            "{}: {} {edits}, {}",
            self.file,
            self.edited.edits,
            lines_text(&self.edited.lines)
        )
    }

    fn json(&self) -> Value {
        let mut value = json!({ "file": self.file, "edits": self.edited.edits });
        if self.changed() {
            value["lines"] = json!(self.edited.lines);
        } else {
            value["unchanged"] = json!(true);
        }
        value
    }
}

fn failed(failure: crate::automation::Failure) -> anyhow::Error {
    anyhow!(failure.0.m)
}

/// The scripts a target names, and whether it is a folder or a pattern.
fn scripts_asked(mapping: &ScriptMapping, target: &str) -> Result<(Vec<PathBuf>, bool)> {
    let failure = match resolve_read_target(mapping, target) {
        Ok(path) => return Ok((vec![path], false)),
        Err(failure) => failure,
    };
    let paths = scripts_of_folder(mapping, target).map_err(failed)?;
    if paths.is_empty() {
        return Err(failed(failure));
    }
    Ok((paths, true))
}

/// The scripts of the request that `--modernize` or `--strict` changes, and
/// what is left to do by hand.
fn rewritten(
    loaded: &LoadedProject,
    request: &Request,
    rewrite: Rewrite,
) -> Result<(Vec<Change>, Faults)> {
    let root = loaded.root.as_path();
    let source = root.join(&loaded.project.source_root);
    let mapping = ScriptMapping::new(root, &source);
    let mut files = BTreeSet::new();
    for target in &request.targets {
        files.extend(scripts_asked(&mapping, &target.file)?.0);
    }
    files.retain(|file| refuse_read_only_copy(loaded, file).is_ok());
    let files = Vec::from_iter(files);
    let analysis = Analysis::of(loaded, &files, true)?;
    let mistyped = analysis.mistyped();
    let mut changes = Vec::new();
    let mut left = Vec::new();
    for (index, (path, script)) in files.into_iter().zip(&analysis.scripts).enumerate() {
        let original = &script.text;
        const STRICT: &str = "--!strict";
        let (text, spans) = match rewrite {
            Rewrite::Modernize => {
                let olds = analysis.olds.iter().filter(|old| old.script == index);
                modern(original, olds)
            }
            Rewrite::Strict if mistyped.contains(&index) => continue,
            Rewrite::Strict if analysis.unchecked.contains(&index) => {
                left.push(format!("{} could not be checked", script.name));
                continue;
            }
            Rewrite::Strict => {
                let Head { mode, start, .. } = Head::of(original);
                let line = match original.contains("\r\n") {
                    true => format!("{STRICT}\r\n"),
                    false => format!("{STRICT}\n"),
                };
                let (at, written) = match mode {
                    Some(mode) => (mode, STRICT),
                    None => (start..start, &*line),
                };
                let mut text = original.clone();
                let span = at.start..at.start + STRICT.len();
                text.replace_range(at, written);
                (text, vec![span])
            }
        };
        if text == *original {
            continue;
        }
        let file = relative(root, &path);
        if let Some(refusal) = syntax_refusal(&file, &text, Some(original)) {
            left.push(refusal.text());
            continue;
        }
        changes.push(Change {
            path,
            file,
            original: original.clone(),
            edited: Edited {
                lines: line_ranges(&text, &spans),
                edits: spans.len(),
                text,
                found: Vec::new(),
            },
        });
    }
    if rewrite == Rewrite::Modernize {
        let by_hand = analysis.olds.iter().filter(|old| old.edit.is_none());
        left.extend(told_olds(by_hand, &analysis.scripts));
        return Ok((changes, vec![("oldApi", left)]));
    }
    if !mistyped.is_empty() {
        let names = request.targets.iter().map(|target| quoted(&target.file));
        left.push(format!(
            "left in {}; `rbx ck --strict {}` lists them",
            scripts_of(mistyped.len()),
            names.collect::<Vec<_>>().join(" ")
        ));
    }
    Ok((changes, vec![("typeErrors", left)]))
}

/// Every file of the request with its pairs applied, or every reason one of
/// them cannot be. A file named twice gets its pairs in the order given.
fn plan(loaded: &LoadedProject, request: &Request) -> Result<Result<Vec<Change>, Vec<Refusal>>> {
    let root = loaded.root.as_path();
    let source = root.join(&loaded.project.source_root);
    let mapping = ScriptMapping::new(root, &source);
    let mut files: Vec<(PathBuf, Vec<Asked>)> = Vec::new();
    let mut folders = BTreeMap::new();
    for (position, target) in request.targets.iter().enumerate() {
        let (paths, is_folder) = scripts_asked(&mapping, &target.file)?;
        let folder = is_folder.then_some(position);
        if is_folder {
            folders.insert(position, paths.len());
        }
        for path in paths {
            let pairs = target.pairs.iter().map(|pair| (pair, folder));
            match files.iter_mut().find(|(known, _)| *known == path) {
                Some((_, asked)) => asked.extend(pairs),
                None => files.push((path, pairs.collect())),
            }
        }
    }
    let mut changes = Vec::new();
    let mut refusals = Vec::new();
    // Where the pairs of a folder apply: the file and how often.
    let mut places = BTreeMap::<(usize, &str), Vec<(String, usize)>>::new();
    for (path, pairs) in files {
        let file = relative(root, &path);
        let original = read_script(&path, "script-edit").map_err(failed)?;
        let edited = edit_text(&file, &original, &pairs, request.all, &mut refusals);
        let Some(edited) = edited else {
            continue;
        };
        let mut is_edited = false;
        for ((pair, folder), found) in pairs.iter().zip(&edited.found) {
            is_edited |= folder.is_none() || *found > 0;
            if let Some(folder) = folder.filter(|_| *found > 0) {
                let places = places.entry((folder, &pair.old)).or_default();
                places.push((file.clone(), *found));
            }
        }
        if is_edited {
            refuse_read_only_copy(loaded, &path)?;
            changes.push(Change {
                path,
                file,
                original,
                edited,
            });
        }
    }
    for (folder, scripts) in folders {
        let target = &request.targets[folder];
        for (index, pair) in target.pairs.iter().enumerate() {
            let places = places.remove(&(folder, &*pair.old)).unwrap_or_default();
            let found = places.iter().map(|(_, found)| found).sum::<usize>();
            if found == 0 || found > 1 && !request.all {
                refusals.push(Refusal::InFolder {
                    folder: target.file.clone(),
                    pair: index + 1,
                    scripts,
                    places,
                });
            }
        }
    }
    Ok(if refusals.is_empty() {
        Ok(changes)
    } else {
        Err(refusals)
    })
}

/// Takes out the changes of scripts that were changed or taken away since they
/// were read, and names those.
fn outdated(changes: &mut Vec<Change>) -> Vec<String> {
    let changed = changes.extract_if(.., |change| {
        let now = std::fs::read(&change.path);
        now.map_or(true, |now| now != change.original.as_bytes())
    });
    changed.map(|change| change.file).collect()
}

/// Writes every changed file or none.
fn write_changes(changes: &[Change]) -> Result<Vec<PathBuf>> {
    let writes = changes
        .iter()
        .filter(|change| change.changed())
        .map(|change| (change.path.clone(), change.edited.text.clone().into_bytes()))
        .collect::<BTreeMap<_, _>>();
    apply_file_mutations(&writes, &[]).context("No script was changed")?;
    Ok(writes.into_keys().collect())
}

/// The packages of other owners a push was refused for: their paths, and how
/// each is told.
fn foreign_packages(pushed: &Result<Value>) -> Vec<(PathBuf, String)> {
    let failures = pushed
        .as_ref()
        .err()
        .into_iter()
        .flat_map(|error| error.chain());
    let mut failures = failures.filter_map(|cause| cause.downcast_ref::<DaemonFailure>());
    let packages = failures.find_map(|failure| failure.detail.as_ref()?.get("foreignPackages"));
    let packages = packages.map(<Vec<(Vec<String>, String)>>::deserialize);
    let packages = packages.and_then(Result::ok).unwrap_or_default();
    let packages = packages.into_iter();
    packages
        .map(|(path, name)| (path.iter().collect(), name))
        .collect()
}

/// Pushes the scripts `written`. Those in a package of another owner get their
/// text back, and `theirs` tells of them; the others go in without them.
fn push_own(
    loaded: &LoadedProject,
    changes: &[Change],
    written: &mut Vec<PathBuf>,
    theirs: &mut Vec<String>,
    push: Push,
) -> Result<Value> {
    let pushed = push(&loaded.root, &PushTarget::Files(written));
    let mut given_back = BTreeMap::new();
    for (package, name) in foreign_packages(&pushed) {
        let before = given_back.len();
        for change in changes
            .iter()
            .filter(|change| written.contains(&change.path))
        {
            let instances = instances_of_script(loaded, &change.path)?;
            if instances
                .iter()
                .any(|instance| instance.starts_with(&package))
            {
                given_back.insert(change.path.clone(), change.original.clone().into_bytes());
            }
        }
        let scripts = scripts_of(given_back.len() - before);
        theirs.push(format!(
            "{name}: {scripts} left as before, only its owner can change them"
        ));
    }
    if given_back.is_empty() {
        theirs.clear();
        return push_outcome(pushed);
    }
    apply_file_mutations(&given_back, &[])?;
    written.retain(|file| !given_back.contains_key(file));
    if written.is_empty() {
        bail!(
            "No script was changed. {}; unlink the package in Studio (right-click its root, Unlink from Package) to change your copy",
            theirs.join("; ")
        );
    }
    push_outcome(push(&loaded.root, &PushTarget::Files(written)))
}

/// What a push carries: script files by path, or a new script by its store
/// instance, with the new folders that hold it.
pub(crate) enum PushTarget<'a> {
    Files(&'a [PathBuf]),
    Stored {
        settings_file: &'a Path,
        settings_ids: &'a [String],
    },
}

/// Sends the target to Studio for the project at `root` and returns the push
/// summary.
pub(crate) type Push<'a> = &'a dyn Fn(&Path, &PushTarget) -> Result<Value>;

/// The push `rbx ps FILES` sends for named script files (no large-push hold,
/// sources read back), or the scoped push `rbx ba --push` sends for a new
/// instance; a Live Sync that is writing is left to deliver the files.
fn push_to_studio(root: &Path, target: &PushTarget) -> Result<Value> {
    let mut args = match target {
        PushTarget::Files(paths) => {
            let mut args = PushEditorChangesArgs::new(
                ProjectSourceArgs::current(),
                BridgeConnectionArgs::default_connection(),
            );
            args.paths = paths.to_vec();
            args
        }
        PushTarget::Stored {
            settings_file,
            settings_ids,
        } => crate::bytecode::edit::stored_instances_push(
            settings_file.to_path_buf(),
            None,
            settings_ids.to_vec(),
            Vec::new(),
        ),
    };
    args.project.project_root = root.to_path_buf();
    args.defer_to_live_sync = live_sync_watches(root, target);
    crate::editor::sync::push_editor_changes_result(args)
}

/// Pushes script files another command wrote, and tells what became of it.
pub(crate) fn push_files(root: &Path, files: &[PathBuf]) -> Result<Value> {
    push_outcome(push_to_studio(root, &PushTarget::Files(files)))
}

/// Whether Live Sync watches every file of the push, so a running session
/// can be left to deliver it; a file outside the watched folders would wait
/// for a session that never sees it.
fn live_sync_watches(root: &Path, target: &PushTarget) -> bool {
    let PushTarget::Files(paths) = target else {
        return true;
    };
    let Ok(inputs) = config::load_project(Some(root), None)
        .and_then(|loaded| config::project_watch_inputs(&loaded))
    else {
        return false;
    };
    paths.iter().all(|path| {
        inputs.files.contains(path)
            || inputs
                .directories
                .iter()
                .any(|directory| path.starts_with(directory))
    })
}

pub(crate) fn no_studio(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}").to_lowercase();
    [
        "studio did not connect",
        "no connected",
        "no plugin bridge",
        "is not open in studio",
        "studio is not running",
    ]
    .iter()
    .any(|sign| text.contains(sign))
}

/// Why the push of an edit the files have asked no Studio: the place is not
/// open, or its Studio did not connect. Nothing for a push that failed.
pub(crate) fn why_not_asked(error: &anyhow::Error) -> Option<String> {
    let text = format!("{error:#}");
    if text.contains(crate::studio::diagnosis::NOT_CONNECTED) {
        return Some(text);
    }
    let closed = [crate::studio::diagnosis::NOT_OPEN, "Studio is not running"];
    let closed = closed.iter().any(|sign| text.contains(sign));
    closed.then(|| "the place is not open in Studio; `rbx ps` opens it and pushes".to_string())
}

/// What became of the push, as the result's `push`: `pushed` with the push
/// summary, or the `reason` nothing was pushed. Without a Studio the files
/// stay written and the command succeeds; any other push failure fails it, and
/// so do conflicts with what Studio holds, of which the summary tells.
fn push_outcome(pushed: Result<Value>) -> Result<Value> {
    let pushed = pushed.and_then(|summary| {
        if summary["ok"] != json!(false) {
            return Ok(summary);
        }
        let conflicts = summary["conflicts"].as_array().into_iter().flatten();
        let conflicts = conflicts.filter_map(|told| told.as_str().or(told["conflict"].as_str()));
        let text = |key: &str| summary[key].as_str().unwrap_or_default();
        bail!(
            "{}: {}. {}",
            text("error"),
            conflicts.collect::<Vec<_>>().join("; "),
            text("next")
        )
    });
    let summary = match pushed {
        Ok(summary) => summary,
        Err(error) => {
            if let Some(why) = why_not_asked(&error) {
                return Ok(json!({ "pushed": false, "reason": "noStudio", "why": why }));
            }
            return Err(error.context(
                "The files were written but the push failed; `rbx ps FILES` pushes them",
            ));
        }
    };
    if summary["liveSync"] == json!(true) {
        return Ok(json!({ "pushed": false, "reason": "liveSync" }));
    }
    if ["unchanged", crate::automation::reconcile::NOTHING_SENT]
        .iter()
        .any(|key| summary[key] == json!(true))
    {
        return Ok(json!({ "pushed": false, "reason": "unchanged" }));
    }
    let mut outcome = json!({ "pushed": true, "verified": summary["verified"] == json!(true) });
    for (key, value) in summary.as_object().into_iter().flatten() {
        if !matches!(key.as_str(), "ok" | "verified") {
            outcome[key] = value.clone();
        }
    }
    Ok(outcome)
}

fn push_text(push: &Value) -> String {
    if push["pushed"] != json!(true) {
        return match push["reason"].as_str() {
            Some("liveSync") => "not pushed: Live Sync delivers it".to_string(),
            Some("noStudio") => format!("not pushed: {}", push["why"].as_str().unwrap_or_default()),
            Some("unchanged") => "not pushed: Studio already has this text".to_string(),
            Some("noChange") => "nothing to push".to_string(),
            _ => "not pushed (--no-push)".to_string(),
        };
    }
    let mut text = if push["verified"] == json!(true) {
        "pushed, verified".to_string()
    } else {
        "pushed, not verified".to_string()
    };
    if let Some(packages) = push.get("autoDesyncedPackages") {
        text.push_str(&format!("; autoDesyncedPackages: {packages}"));
    }
    if let Some(note) = push["note"].as_str() {
        text.push_str(&format!("\n{note}"));
    }
    text
}

fn finish(files: Vec<(String, Value)>, push: Value, faults: Faults) -> Result<()> {
    let (mut lines, records): (Vec<String>, Vec<Value>) = files.into_iter().unzip();
    if lines.len() > LISTED_FILES {
        let edits = records.iter().filter_map(|record| record["edits"].as_u64());
        let (scripts, edits) = (lines.len(), edits.sum::<u64>());
        lines.truncate(LISTED_FILES);
        lines.push(format!("{edits} edits in {scripts} scripts in all"));
    }
    lines.push(push_text(&push));
    let mut record = json!({ "ok": true, "files": records, "push": push });
    for (key, faults) in faults.into_iter().filter(|(_, faults)| !faults.is_empty()) {
        record[key] = json!(faults);
        let is_asset = key == "assets";
        let told = faults.into_iter().map(|fault| match is_asset {
            true => fault,
            false => format!("{key}: {fault}"),
        });
        lines.extend(told);
    }
    emit_global_output(&record, &lines.join("\n"))
}

/// The path of a script that does not exist yet. One that starts with a
/// service lies under the source folder, unless the project reads it where it
/// says.
fn new_script_path(loaded: &LoadedProject, requested: &str) -> Result<PathBuf> {
    let root = loaded.root.as_path();
    let given = PathBuf::from(requested);
    if !has_script_extension(&given) {
        let file = without_game(requested).replace('.', "/");
        let service = file.split('/').next().unwrap_or_default();
        let folder = match DEFAULT_SYNC_SERVICES.contains(&service) {
            true => format!("{}/", loaded.project.source_root.display()),
            false => String::new(),
        };
        bail!(
            "--new takes the path of a script file, whose ending says its class: {folder}{file}.luau for a ModuleScript, {folder}{file}.server.luau for a Script"
        );
    }
    if given
        .components()
        .any(|component| component == Component::ParentDir)
    {
        bail!("{requested}: give the path without `..`");
    }
    let given = project_path(root, requested);
    let mut path = root.join(&given);
    let first = given.split('/').next().unwrap_or_default();
    if DEFAULT_SYNC_SERVICES.contains(&first)
        && config::project_source_to_staged_relatives(loaded, &path)?.is_empty()
    {
        path = root.join(&loaded.project.source_root).join(&given);
    }
    if path.exists() {
        bail!("{requested} already exists; `rbx se FILE OLD NEW` edits it");
    }
    crate::system::files::ensure_existing_ancestor_inside(root, &path, "A new script")?;
    Ok(path)
}

struct Created {
    path: PathBuf,
    class: &'static str,
    /// The store file and the ids of the new folders and script; None for a
    /// script that a tree mapping or mount of the project reads from its file
    /// alone.
    stored: Option<(PathBuf, Vec<String>)>,
    new_folder: Option<String>,
}

/// Writes a new script: under the plain source folder with its store
/// instance, both written together by the code `rbx ba` adds a script with,
/// elsewhere as the file the project's mapping reads.
fn add_script(loaded: &LoadedProject, path: &Path, source: &str, pushes: bool) -> Result<Created> {
    let file = relative(&loaded.root, path);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .with_context(|| format!("{file} has no file name"))?;
    config::cache_script_naming(&loaded.root, loaded);
    let naming = config::project_script_naming(&loaded.project);
    let Some((class, stem, _)) = crate::editor::paths::infer_source_script(file_name, &naming)
    else {
        bail!("{file_name} is not a script file name this project reads");
    };
    let source_root = loaded.root.join(&loaded.project.source_root);
    let staged = config::project_source_to_staged_relatives(loaded, path)?;
    if staged.is_empty() {
        bail!(
            "{file} is not under a source folder of the project; give a path such as {}/ServerScriptService/{file_name}",
            loaded.project.source_root.display()
        );
    }
    let plain = path.strip_prefix(&source_root).ok();
    if plain.is_none_or(|plain| staged != [plain.to_path_buf()]) {
        write_utf8_file(path, source)?;
        return Ok(Created {
            path: path.to_path_buf(),
            class,
            stored: None,
            new_folder: None,
        });
    }
    if stem.is_none() {
        bail!(
            "{file_name} names its parent instance; create that instance with `rbx ba` and its class"
        );
    }
    let spec = crate::editor::paths::service_from_changed_path(&source_root, path)
        .and_then(|service| {
            crate::editor::paths::infer_editor_source_path_spec(&source_root, &service, path)
        })
        .with_context(|| {
            format!("{file} is not inside a service folder (src/ServerScriptService/Name.luau)")
        })?;
    let added = register_script_file(
        loaded,
        ScriptFileEntry {
            segments: &spec.path_segments,
            file_name,
            source: Some(source),
            pushes,
        },
    )?
    .with_context(|| format!("{file} names no instance below a service"))?;
    let text = |key: &str| added.get(key).and_then(Value::as_str);
    let texts = |key: &str| {
        let items = added[key].as_array().into_iter().flatten();
        items.filter_map(Value::as_str).map(str::to_string)
    };
    let written = texts("sourceWrites")
        .map(PathBuf::from)
        .find(|written| has_script_extension(written));
    let mut ids = texts("createdFolders").collect::<Vec<_>>();
    let stands = texts("pathSegments").collect::<Vec<_>>();
    let new_folder = (!ids.is_empty()).then(|| stands[..stands.len() - ids.len()].join("."));
    ids.extend(text("settingsId").map(str::to_string));
    Ok(Created {
        path: written.unwrap_or_else(|| path.to_path_buf()),
        class,
        stored: text("settingsFile").map(|file| (PathBuf::from(file), ids)),
        new_folder,
    })
}

fn new_source(request: &Request, stdin: &mut dyn Read) -> Result<String> {
    let mut source = String::new();
    let from = request.draft.as_deref().unwrap_or("stdin");
    match &request.draft {
        Some(draft) => {
            std::fs::File::open(draft).and_then(|mut draft| draft.read_to_string(&mut source))
        }
        None => stdin.read_to_string(&mut source),
    }
    .with_context(|| format!("Could not read the new script's source from {from} as UTF-8 text"))?;
    if source.starts_with('\u{feff}') {
        source.remove(0);
    }
    if source.trim().is_empty() {
        bail!(
            "The new script's source from {from} is empty; name the file that holds it (rbx se FILE --new DRAFT)"
        );
    }
    Ok(source)
}

pub(crate) fn check(mut args: ScriptEditArgs) -> Result<()> {
    crate::app::context::with_stdin_reader(|stdin| read_blocks(&mut args, stdin))?;
    let request = edit_request(args)?;
    if !request.new {
        return Ok(());
    }
    let source = crate::app::context::with_stdin_reader(|stdin| new_source(&request, stdin))?;
    match syntax_refusal(&request.targets[0].file, &source, None) {
        Some(refusal) => refuse(&[refusal]),
        None => Ok(()),
    }
}

/// What is wrong with the written texts, by the key an answer lists it under.
type Faults = Vec<(&'static str, Vec<String>)>;

/// Runs `push` while Roblox is asked for the assets the written texts name and
/// the project for what else they do, and gives what is wrong with them too.
fn push_and_faults(
    loaded: &LoadedProject,
    texts: &[Written],
    push: impl FnOnce() -> Result<Value>,
) -> Result<(Value, Faults)> {
    std::thread::scope(|scope| {
        let assets = texts
            .iter()
            .map(|text| (text.before.unwrap_or_default(), text.now));
        let assets = assets.collect::<Vec<_>>();
        let assets = scope.spawn(move || script_faults(&assets));
        let names = scope.spawn(|| astray(loaded, texts));
        let outcome = push()?;
        let mut faults = names.join().unwrap_or_default();
        faults.push(("assets", assets.join().unwrap_or_default()));
        Ok((outcome, faults))
    })
}

fn create(
    loaded: &LoadedProject,
    request: &Request,
    stdin: &mut dyn Read,
    push: Push,
) -> Result<()> {
    let source = new_source(request, stdin)?;
    let path = new_script_path(loaded, &request.targets[0].file)?;
    if let Some(refusal) = syntax_refusal(&relative(&loaded.root, &path), &source, None) {
        return refuse(&[refusal]);
    }
    let created = add_script(loaded, &path, &source, !request.no_push)?;
    let text = Written {
        file: &created.path,
        before: None,
        now: &source,
        globals: None,
    };
    let (outcome, faults) = push_and_faults(loaded, &[text], || {
        if request.no_push {
            return Ok(json!({ "pushed": false, "reason": "noPush" }));
        }
        let files = [created.path.clone()];
        let target = match &created.stored {
            Some((settings_file, settings_ids)) => PushTarget::Stored {
                settings_file,
                settings_ids,
            },
            None => PushTarget::Files(&files),
        };
        push_outcome(push(&loaded.root, &target))
    })?;
    let file = relative(&loaded.root, &created.path);
    let lines = source.lines().count();
    let unit = if lines == 1 { "line" } else { "lines" };
    let mut text = format!("{file}: new {}, {lines} {unit}", created.class);
    let mut record = json!({
        "file": file,
        "created": true,
        "class": created.class,
        "lineCount": lines,
    });
    if let Some(folder) = created.new_folder {
        text.push_str(&format!(", in the new folder {folder}"));
        record["newFolder"] = json!(folder);
    }
    finish(vec![(text, record)], outcome, faults)
}

/// The file of the module `--to` names: a script there is, or else the path of
/// a new one, beside the script `from` where only a name is given.
fn module_file(
    loaded: &LoadedProject,
    mapping: &ScriptMapping,
    from: &Path,
    module: &str,
) -> Result<(PathBuf, bool)> {
    let refusal = match resolve_read_target(mapping, module) {
        Ok(path) => return Ok((path, false)),
        Err(failure) => failed(failure),
    };
    if !mapping.scripts_named(module).is_empty() {
        return Err(refusal);
    }
    let file = without_game(module);
    let file = match file {
        _ if has_script_extension(Path::new(file)) => file.to_string(),
        _ if file.contains('/') => format!("{file}.luau"),
        _ if file.contains('.') => format!("{}.luau", file.replace('.', "/")),
        _ => {
            let beside = from.with_file_name(format!("{file}.luau"));
            relative(&loaded.root, &beside)
        }
    };
    if [".server.", ".client."]
        .iter()
        .any(|role| file.contains(role))
    {
        bail!("--to {module}: the lines go into a ModuleScript, whose file is named Name.luau");
    }
    Ok((new_script_path(loaded, &file)?, true))
}

/// `rbx se SCRIPT:LINES --to MODULE`.
fn move_to_module(
    loaded: &LoadedProject,
    request: &Request,
    module: &str,
    push: Push,
) -> Result<()> {
    let typed = &request.targets[0].file;
    let (script, ranges, asked) = split_target(typed);
    if ranges.is_empty() && asked.is_empty() {
        bail!(
            "Say which lines or parts of {script} go: `rbx se {script}:120-310 --to {module}` or `rbx se {script}:Buy,Sell --to {module}`"
        );
    }
    let ranges = ranges.into_iter();
    let ranges = ranges.map(|(first, last)| (first, last.unwrap_or(usize::MAX)));
    let ranges = ranges.collect::<Vec<_>>();
    let editing = crate::system::project_access::edit_scripts(&loaded.root)?;
    let source_root = loaded.root.join(&loaded.project.source_root);
    let mapping = ScriptMapping::new(&loaded.root, &source_root);
    let from = resolve_read_target(&mapping, script).map_err(failed)?;
    refuse_read_only_copy(loaded, &from)?;
    let (to, is_new) = module_file(loaded, &mapping, &from, module)?;
    if to == from {
        bail!("{script} and --to {module} are the same script");
    }
    let place = |file: &Path| {
        crate::editor::paths::service_from_changed_path(&source_root, file)
            .and_then(|service| {
                crate::editor::paths::infer_editor_source_path_spec(&source_root, &service, file)
            })
            .map(|spec| spec.path_segments)
            .with_context(|| {
                format!(
                    "{} is not in a service's folder",
                    relative(&loaded.root, file)
                )
            })
    };
    let (from_place, to_place) = (place(&from)?, place(&to)?);
    let before = read_script(&from, "script-edit").map_err(failed)?;
    let there = match is_new {
        true => String::new(),
        false => {
            refuse_read_only_copy(loaded, &to)?;
            read_script(&to, "script-edit").map_err(failed)?
        }
    };
    let map = mapping.built().map_err(failed)?;
    let moved = move_block(
        &Side {
            name: script,
            path: &from_place,
            source: &lf(&before),
        },
        (&ranges, &asked),
        &Side {
            name: module,
            path: &to_place,
            source: &lf(&there),
        },
        &|path| stands_at(map, path),
    )
    .map_err(|refusal| anyhow!(refusal))?;
    let texts = [(&*from_place, &*moved.from), (&*to_place, &*moved.to)];
    if !is_new && let Some(circle) = circle_with(&loaded.root, map, &to_place, texts) {
        bail!("{module} would require itself in a circle: {circle}; nothing was moved");
    }
    let with_breaks = |text: String, like: &str| match like.contains("\r\n") {
        true => text.replace('\n', "\r\n"),
        false => text,
    };
    let left = with_breaks(moved.from, &before);
    let given = with_breaks(moved.to, if is_new { &before } else { &there });
    let mut writes = BTreeMap::from([(from.clone(), left.clone().into_bytes())]);
    let created = if is_new {
        drop(editing);
        let created = add_script(loaded, &to, &given, !request.no_push)?;
        apply_file_mutations(&writes, &[])?;
        Some(created)
    } else {
        writes.insert(to.clone(), given.clone().into_bytes());
        apply_file_mutations(&writes, &[])?;
        None
    };
    let texts = [(&from, &before, &left), (&to, &there, &given)];
    let texts = texts.map(|(file, before, now)| Written {
        file,
        before: Some(before),
        now,
        globals: None,
    });
    let (outcome, faults) = push_and_faults(loaded, &texts, || {
        if request.no_push {
            return Ok(json!({ "pushed": false, "reason": "noPush" }));
        }
        if let Some((settings_file, settings_ids)) =
            created.as_ref().and_then(|created| created.stored.as_ref())
        {
            let target = PushTarget::Stored {
                settings_file,
                settings_ids,
            };
            let outcome = push_outcome(push(&loaded.root, &target))?;
            if outcome["pushed"] != true && outcome["reason"] != "unchanged" {
                return Ok(outcome);
            }
        }
        push_outcome(push(
            &loaded.root,
            &PushTarget::Files(&[to.clone(), from.clone()]),
        ))
    })?;
    let (from, to) = (relative(&loaded.root, &from), relative(&loaded.root, &to));
    let lines = given.lines().count();
    let what = match created {
        Some(_) => format!("{to}: new ModuleScript, {lines} lines"),
        None => format!("{to}: {lines} lines now"),
    };
    let told = moved.told.iter().map(|told| format!("\n{told}"));
    let went = format!(
        "{from}: {} moved there{}",
        lines_text(&moved.lines),
        told.collect::<String>()
    );
    let files = vec![
        (
            what,
            json!({ "file": to, "created": is_new, "lineCount": lines }),
        ),
        (
            went,
            json!({ "file": from, "lines": moved.lines, "notes": moved.told }),
        ),
    ];
    finish(files, outcome, faults)
}

pub(crate) fn script_edit_command(args: ScriptEditArgs, project: Option<&Path>) -> Result<()> {
    crate::app::context::with_stdin_reader(|stdin| run(args, project, stdin, &push_to_studio))
}

/// `script_edit_command` with the stdin a new script's source is read from
/// and the push to Studio given by the caller.
pub(crate) fn run(
    mut args: ScriptEditArgs,
    project: Option<&Path>,
    stdin: &mut dyn Read,
    push: Push,
) -> Result<()> {
    read_blocks(&mut args, stdin)?;
    let request = edit_request(args)?;
    if let Some(place) = &request.place {
        crate::studio::target::choose_place(place, request.project.as_deref().or(project))?;
    }
    let loaded = config::load_project(request.project.as_deref().or(project), None)?;
    if request.new {
        return create(&loaded, &request, stdin, push);
    }
    if let Some(module) = &request.to {
        return move_to_module(&loaded, &request, module, push);
    }
    let edit = || crate::system::project_access::edit_scripts(&loaded.root);
    let (editing, changes, left) = match request.rewrite {
        Some(rewrite) => {
            // Its analysis takes too long to keep other edits waiting.
            let (mut changes, mut left) = rewritten(&loaded, &request, rewrite)?;
            let editing = edit()?;
            left.push(("changedMeanwhile", outdated(&mut changes)));
            (editing, changes, left)
        }
        None => {
            let editing = edit()?;
            match plan(&loaded, &request)? {
                Ok(changes) => (editing, changes, Vec::new()),
                Err(refusals) => return refuse(&refusals),
            }
        }
    };
    let mut written = write_changes(&changes)?;
    drop(editing);
    let mut theirs = Vec::new();
    let texts = changes.iter().map(|change| Written {
        file: &change.path,
        before: Some(&change.original),
        now: &change.edited.text,
        globals: None,
    });
    let texts = texts.collect::<Vec<_>>();
    let (outcome, mut faults) = push_and_faults(&loaded, &texts, || {
        if written.is_empty() {
            Ok(json!({ "pushed": false, "reason": "noChange" }))
        } else if request.no_push {
            Ok(json!({ "pushed": false, "reason": "noPush" }))
        } else {
            push_own(&loaded, &changes, &mut written, &mut theirs, push)
        }
    })?;
    let files = changes
        .iter()
        .filter(|change| !change.changed() || written.contains(&change.path))
        .map(|change| (change.text(), change.json()))
        .collect();
    faults.extend(left);
    faults.push(("foreignPackages", theirs));
    finish(files, outcome, faults)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;

    use clap::Parser;

    use super::*;
    use crate::app::output::{CaptureMode, capture_output};
    use crate::cli::{Cli, Commands};

    const SHOP: &str = "local Shop = {}\nfunction Shop.buy(player, id)\n\tlocal price = 5\n\treturn price\nend\nfunction Shop.sell(player)\n\treturn 5\nend\nreturn Shop\n";

    /// One file's pairs applied to `original`: the new text and its edits
    /// and lines as the result line prints them, or the refusals' text.
    fn edited(
        original: &str,
        pairs: &[(&str, &str)],
        all: bool,
    ) -> Result<(String, String), String> {
        let pairs = pairs
            .iter()
            .map(|(old, new)| Pair {
                old: (*old).to_string(),
                new: (*new).to_string(),
                pattern: None,
            })
            .collect::<Vec<_>>();
        let mut refusals = Vec::new();
        let pairs = pairs.iter().map(|pair| (pair, None)).collect::<Vec<_>>();
        match edit_text("src/A.luau", original, &pairs, all, &mut refusals) {
            Some(edited) => {
                let summary = format!("{} {}", edited.edits, lines_text(&edited.lines));
                Ok((edited.text, summary))
            }
            None => Err(refusals
                .iter()
                .map(Refusal::text)
                .collect::<Vec<_>>()
                .join("\n")),
        }
    }

    #[test]
    fn line_endings_do_not_matter_for_a_match_and_the_file_keeps_its_own() {
        let crlf = "local a = 1\r\nlocal b = 2\r\nreturn a + b\r\n";
        assert_eq!(
            edited(
                crlf,
                &[(
                    "local a = 1\nlocal b = 2",
                    "local a = 3\nlocal b = 4\nlocal c = 5"
                )],
                false
            ),
            Ok((
                "local a = 3\r\nlocal b = 4\r\nlocal c = 5\r\nreturn a + b\r\n".to_string(),
                "1 lines 1-3".to_string()
            ))
        );
        assert_eq!(
            edited(crlf, &[("local b = 2\n", "")], false),
            Ok((
                "local a = 1\r\nreturn a + b\r\n".to_string(),
                "1 line 2".to_string()
            ))
        );
        assert_eq!(
            edited(
                "local a = 1\nreturn a\n",
                &[("local a = 1\r\nreturn a", "local a = 2\r\nreturn a")],
                false
            ),
            Ok((
                "local a = 2\nreturn a\n".to_string(),
                "1 lines 1-2".to_string()
            ))
        );
        let mixed = "local one = 1\r\nlocal two = 2\nlocal three = 3\nreturn one\n";
        assert_eq!(
            edited(
                mixed,
                &[("local three = 3", "local three = 4\nlocal four = 4")],
                false
            ),
            Ok((
                "local one = 1\r\nlocal two = 2\nlocal three = 4\nlocal four = 4\nreturn one\n"
                    .to_string(),
                "1 lines 3-4".to_string()
            ))
        );
        let mostly_crlf = "local a = 1\nlocal b = 2\nlocal c = 3\r\nlocal d = 4\r\nreturn a\r\n";
        for (old, new, text) in [
            (
                "local a = 1\nlocal b = 2\nlocal c = 3\n",
                "local a = 1\nlocal z = 0\nlocal b = 5\nlocal c = 3\nlocal e = 6\n",
                "local a = 1\nlocal z = 0\nlocal b = 5\nlocal c = 3\r\nlocal e = 6\r\nlocal d = 4\r\nreturn a\r\n",
            ),
            (
                "local b = 2",
                "local b = 2\nlocal z = 0",
                "local a = 1\nlocal b = 2\nlocal z = 0\nlocal c = 3\r\nlocal d = 4\r\nreturn a\r\n",
            ),
        ] {
            let (edited, _) = edited(mostly_crlf, &[(old, new)], false).unwrap();
            assert_eq!(edited, text);
        }
        for (old, new, text) in [
            ("return a\n", "return b\n", "local a = 1\r\nreturn b"),
            (
                "return a\n",
                "\n\nreturn b\n",
                "local a = 1\r\n\r\n\r\nreturn b",
            ),
            ("return a\n", "", "local a = 1\r\n"),
        ] {
            let last = edited("local a = 1\r\nreturn a", &[(old, new)], false);
            assert_eq!(
                last.unwrap().0,
                text,
                "{new:?} for a last line without a break"
            );
        }
        assert_eq!(
            edited(crlf, &[("    local b = 2\nreturn a + b", "x")], false),
            Err("src/A.luau pair 1: OLD not found; closest is lines 2-3 (only indentation or trailing space differs). The file has:\n2:\nlocal b = 2".to_string())
        );
    }

    #[test]
    fn a_result_that_does_not_parse_is_refused_with_its_line() {
        assert_eq!(
            edited(SHOP, &[("\treturn price\nend", "\treturn price")], false),
            Err("src/A.luau: syntax error after the edits, line 5: Expected 'end' (to close 'function' at line 2), got 'function'\n5:\nfunction Shop.sell(player)".to_string())
        );
        let broken = "local a = 1\nlocal b =\n";
        assert_eq!(
            edited(broken, &[("local a = 1", "local a = 2")], false),
            Err("src/A.luau: syntax error after the edits, line 3: Expected identifier when parsing expression, got <eof> (the file did not parse before either: line 3: Expected identifier when parsing expression, got <eof>)".to_string())
        );
        assert_eq!(
            edited(broken, &[("local b =", "local b = 2")], false),
            Ok((
                "local a = 1\nlocal b = 2\n".to_string(),
                "1 line 2".to_string()
            ))
        );
    }

    fn parsed(args: &[&str]) -> Result<ScriptEditArgs, String> {
        let cli = Cli::try_parse_from(["rbx", "se"].into_iter().chain(args.iter().copied()))
            .map_err(|error| error.to_string())?;
        match cli.command {
            Commands::ScriptEdit(args) => Ok(args),
            _ => Err("not the se command".to_string()),
        }
    }

    /// A project folder with script files under `src`.
    struct Project {
        root: PathBuf,
    }

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    struct Ran {
        error: Option<String>,
        value: Value,
        stdout: String,
        /// The file names of each push, in order.
        pushes: Vec<Vec<String>>,
    }

    impl Project {
        fn new(tag: &str, files: &[(&str, &str)]) -> Self {
            let root = crate::tests::support::temp_dir(tag);
            fs::write(
                root.join("renium.project.jsonc"),
                "{\n  \"schemaVersion\": 1\n}\n",
            )
            .unwrap();
            for (name, text) in files {
                let file = root.join("src").join(name);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            Self { root }
        }

        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.root.join("src").join(name)).unwrap()
        }

        /// Runs `rbx se` in the project with `pushed` standing in for what
        /// the push to Studio returns.
        fn run(&self, mode: CaptureMode, args: &[&str], pushed: &dyn Fn() -> Result<Value>) -> Ran {
            let pushes = RefCell::new(Vec::new());
            let push = |_: &Path, target: &PushTarget| {
                let PushTarget::Files(paths) = target else {
                    bail!("an edit pushes files");
                };
                pushes.borrow_mut().push(
                    paths
                        .iter()
                        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
                        .collect(),
                );
                pushed()
            };
            let project = self.root.join("renium.project.jsonc");
            let args = parsed(args).unwrap();
            let (result, value, stdout) = capture_output(mode, || {
                run(args, Some(&project), &mut std::io::empty(), &push)
            });
            Ran {
                error: result.err().map(|error| format!("{error:#}")),
                value: value.unwrap_or(Value::Null),
                stdout,
                pushes: pushes.into_inner(),
            }
        }

        fn text(&self, args: &[&str]) -> Ran {
            self.run(CaptureMode::Text, args, &|| {
                Ok(json!({ "ok": true, "sourceVerified": 1, "verified": true }))
            })
        }
    }

    const A: &str = "local a = 1\nreturn a\n";
    const B: &str = "local b = 1\nlocal c = 1\nreturn b + c\n";

    #[test]
    fn blocks_of_search_and_replace_are_pairs() {
        const BLOCKS: &str = "<<<<<<< SEARCH\nlocal b = 1\n=======\nlocal b = 2\nlocal d = 3\n>>>>>>> REPLACE\n\n<<<<<<< SEARCH\nlocal c = 1\n=======\n>>>>>>> REPLACE\n";
        let project = Project::new("se-blocks", &[("A.luau", A), ("B.luau", B)]);
        let ran = project.text(&[
            "src/B.luau",
            BLOCKS,
            "return b + c",
            "return b + d",
            "-f",
            "src/A.luau",
            "a = 1",
            "a = 2",
        ]);
        assert_eq!(ran.error, None, "{}", ran.stdout);
        assert_eq!(
            project.read("B.luau"),
            "local b = 2\nlocal d = 3\nreturn b + d\n"
        );
        assert_eq!(project.read("A.luau"), "local a = 2\nreturn a\n");

        for given in [
            &["src/B.luau", "-", "--no-push"][..],
            &["src/B.luau", "--no-push", "-f", "-"],
        ] {
            let mut piped = parsed(given).unwrap();
            read_blocks(&mut piped, &mut BLOCKS.as_bytes()).unwrap();
            let request = edit_request(piped).unwrap();
            assert!(request.no_push);
            assert_eq!(request.targets.len(), 1);
            assert_eq!(request.targets[0].file, "src/B.luau");
            assert_eq!(request.targets[0].pairs.len(), 2);
        }

        let project = Project::new("se-halves", &[("A.luau", A), ("B.luau", B)]);
        let ran = project.text(&[
            "src/B.luau",
            "local b = 1\nlocal c = 1\n=======\nlocal b, c = 1, 2",
            "-f",
            "src/A.luau",
            "local a = 1\n===\n",
        ]);
        assert_eq!(ran.error, None, "{}", ran.stdout);
        assert_eq!(project.read("B.luau"), "local b, c = 1, 2\nreturn b + c\n");
        assert_eq!(project.read("A.luau"), "return a\n");

        for (text, told) in [
            ("=======\nb", "Pair 1 of src/B.luau has no NEW"),
            ("a\n==\nb", "Pair 1 of src/B.luau has no NEW"),
            ("a\n===\nb\n===\nc", "Pair 1 of src/B.luau has no NEW"),
            (
                "a\n=======\nb\n=======\nc",
                "Pair 1 of src/B.luau has no NEW",
            ),
            (
                "<<<<<<< SEARCH\na\n>>>>>>> REPLACE",
                "Block 1 of src/B.luau is not <<<<<<< SEARCH, OLD,",
            ),
            (
                "<<<<<<< SEARCH\na\n=======\nb\n>>>>>>> REPLACE\nlocal c",
                "Block 2 of src/B.luau is not",
            ),
            (
                "<<<<<<< SEARCH\n=======\nb\n>>>>>>> REPLACE",
                "Pair 1 of src/B.luau has an empty OLD",
            ),
        ] {
            let refused = edit_request(parsed(&["src/B.luau", text]).unwrap());
            let refused = refused.err().unwrap().to_string();
            assert!(refused.starts_with(told), "{refused}");
        }
    }

    #[test]
    fn one_pair_that_does_not_apply_leaves_every_file_as_it_was() {
        let project = Project::new("se-nothing", &[("A.luau", A), ("B.luau", B)]);
        let ran = project.text(&[
            "src/A.luau",
            "local a = 1",
            "local a = 2",
            "-f",
            "src/B.luau",
            "local d = 1",
            "local d = 2",
        ]);
        assert_eq!(
            ran.error.as_deref(),
            Some("command reported a structured failure")
        );
        assert_eq!(
            ran.stdout,
            "src/B.luau pair 1: OLD not found; closest is line 1. The file has:\n1:\nlocal b = 1\nnothing written\n"
        );
        assert!(ran.pushes.is_empty());
        assert_eq!(project.read("A.luau"), A);
        assert_eq!(project.read("B.luau"), B);

        let ran = project.run(
            CaptureMode::Json,
            &[
                "src/A.luau",
                "return a",
                "return a +",
                "-f",
                "src/B.luau",
                "local",
                "x",
            ],
            &|| bail!("nothing is pushed"),
        );
        assert_eq!(
            ran.value,
            json!({
                "ok": false,
                "written": false,
                "failures": [
                    {
                        "file": "src/A.luau",
                        "line": 3,
                        "error": "Expected identifier when parsing expression, got <eof>",
                    },
                    {
                        "file": "src/B.luau",
                        "pair": 1,
                        "error": "OLD occurs 2 times",
                        "lines": [1, 2],
                    },
                ],
            })
        );
        assert!(ran.pushes.is_empty());
        assert_eq!(project.read("A.luau"), A);
        assert_eq!(project.read("B.luau"), B);

        let coin = "return 'rbxassetid://901'";
        let coin = project.text(&["src/B.luau", "return b + c", coin]).stdout;
        assert!(coin.ends_with("its image is rbxassetid://911\n"), "{coin}");

        let missing = project.text(&[
            "src/A.luau",
            "local a = 1",
            "local a = 2",
            "-f",
            "src/C.luau",
            "a",
            "b",
        ]);
        assert!(
            missing
                .error
                .as_deref()
                .is_some_and(|error| error.starts_with("No script file is at src/C.luau")),
            "{:?}",
            missing.error
        );
        assert_eq!(project.read("A.luau"), A);

        for option in [
            "--no-push",
            "--push",
            "--place=Other",
            "--output-mode",
            "-f",
        ] {
            let ran = project.text(&["src/A.luau", "local a = 1", option, "return a", "return 1"]);
            let error = ran.error.unwrap_or_default();
            let told = "Pair 1 of src/A.luau has no NEW";
            assert!(error.starts_with(told), "{option}: {error}");
            assert_eq!(project.read("A.luau"), A);
        }
    }

    #[test]
    fn a_folder_stands_for_all_of_its_scripts() {
        let project = Project::new("se-folder", &[("Kit/A.luau", A), ("Kit/B.luau", B)]);
        for (args, told, a, b) in [
            (
                &["src/Kit", "= 1", "= 2"][..],
                "src/Kit pair 1: OLD occurs 3 times (src/Kit/A.luau 1, src/Kit/B.luau 2); --all replaces every one\nnothing written\n",
                A,
                B,
            ),
            (
                &["src/Kit", "= 7", "= 2", "--all"],
                "src/Kit pair 1: none of its 2 scripts has OLD; `rbx sg OLD --in src/Kit` searches them\nnothing written\n",
                A,
                B,
            ),
        ] {
            let ran = project.text(args);
            assert_eq!(ran.stdout, told);
            assert_eq!(
                (project.read("Kit/A.luau"), project.read("Kit/B.luau")),
                (a.into(), b.into())
            );
        }
        let ran = project.text(&["src/Kit", "= 1", "= gone", "--all"]);
        assert_eq!(
            ran.stdout,
            "src/Kit/A.luau: 1 edit, line 1\nsrc/Kit/B.luau: 2 edits, lines 1-2\npushed, verified\nundefinedNames: src/Kit/A.luau:1: gone\nundefinedNames: src/Kit/B.luau:1,2: gone\n"
        );
        assert_eq!(project.read("Kit/B.luau"), B.replace("= 1", "= gone"));
        assert_eq!(ran.pushes.len(), 1);
        project.text(&["src/Kit", "-E", "(\\w+)ne$", "$1al\\1", "--all"]);
        assert_eq!(project.read("Kit/B.luau"), B.replace("= 1", "= goalgo"));
        project.text(&["src/Kit/A.luau", "-w", "goal", "1"]);
        assert_eq!(project.read("Kit/A.luau"), A.replace("= 1", "= goalgo"));
        project.text(&["src/Kit", "goalgo", "1", "-w", "--all"]);
        assert_eq!(project.read("Kit/A.luau"), A);

        let files = [("Workspace/Kit/A.luau", A), ("Workspace/Own/B.luau", B)];
        let project = Project::new("se-foreign", &files);
        let sent = std::cell::Cell::new(0);
        let pushed = || {
            sent.set(sent.get() + 1);
            if sent.get() == 2 {
                return Ok(json!({ "ok": true, "verified": true }));
            }
            let packages = json!([[
                ["Workspace", "Kit"],
                "Workspace.Kit (package 'Kit' by user Ann)"
            ]]);
            Err(anyhow::Error::from(DaemonFailure {
                code: "internal".to_string(),
                message: "not owned".into(),
                detail: Some(json!({ "foreignPackages": packages })),
            }))
        };
        let ran = project.run(CaptureMode::Text, &["src", "= 1", "= 2", "--all"], &pushed);
        assert_eq!(
            ran.stdout,
            "src/Workspace/Own/B.luau: 2 edits, lines 1-2\npushed, verified\nforeignPackages: Workspace.Kit (package 'Kit' by user Ann): 1 script left as before, only its owner can change them\n"
        );
        assert_eq!(ran.pushes, [vec!["A.luau", "B.luau"], vec!["B.luau"]]);
        assert_eq!(
            project.read("Workspace/Own/B.luau"),
            B.replace("= 1", "= 2")
        );
        let ran = project.run(CaptureMode::Text, &["A", "= 1", "= 2"], &pushed);
        let error = ran.error.unwrap();
        assert!(
            error.starts_with("No script was changed. Workspace.Kit (package"),
            "{error}"
        );
        assert_eq!(project.read("Workspace/Kit/A.luau"), A);

        let project = Project::new(
            "se-block",
            &[
                (
                    "ReplicatedStorage/Kit.luau",
                    "local Kit = {}\nfunction Kit.Add(a, b)\n\treturn a + b\nend\nfunction Kit.Sub(a, b)\n\treturn a - b\nend\nreturn Kit\n",
                ),
                (
                    "ReplicatedStorage/Sums.luau",
                    "local Sums = {}\n\nreturn Sums\n",
                ),
            ],
        );
        let ran = project.text(&["Kit:Add", "--to", "Sums"]);
        assert_eq!(
            ran.stdout,
            "src/ReplicatedStorage/Sums.luau: 7 lines now\nsrc/ReplicatedStorage/Kit.luau: lines 2-4 moved there\nstill in Kit, as aliases: Kit.Add\npushed, verified\n"
        );
        assert_eq!(
            project.read("ReplicatedStorage/Sums.luau"),
            "local Sums = {}\n\nfunction Sums.Add(a, b)\n\treturn a + b\nend\n\nreturn Sums\n"
        );
        assert_eq!(
            project.read("ReplicatedStorage/Kit.luau"),
            "local Kit = {}\nlocal Sums = require(script.Parent.Sums)\nKit.Add = Sums.Add\nfunction Kit.Sub(a, b)\n\treturn a - b\nend\nreturn Kit\n"
        );
    }

    #[test]
    fn the_first_file_may_follow_the_file_option_too() {
        let project = Project::new("se-file-first", &[("A.luau", A), ("B.luau", B)]);
        let files = ["--push", "-f", "src/A.luau", "local a = 1", "local a = 2"];
        let more = ["-f", "src/B.luau", "local b = 1", "local b = 2"];
        let ran = project.text(&[&files[..], &more].concat());
        assert_eq!(ran.error, None);
        assert_eq!(project.read("A.luau"), A.replace("= 1", "= 2"));
        assert_eq!(project.read("B.luau"), B.replace("b = 1", "b = 2"));

        let edit = ["src/A.luau", "a = 2", "a = 3", "--push"];
        let ran = project.run(CaptureMode::Text, &edit, &|| {
            Ok(json!({
                "ok": false,
                "unchanged": true,
                "error": "Nothing was sent",
                "conflicts": ["1f src/A.luau changed on both sides"],
                "next": "Decide it",
            }))
        });
        let error = ran.error.unwrap_or_default();
        let told = "Nothing was sent: 1f src/A.luau changed on both sides. Decide it";
        assert!(error.ends_with(told), "{error}");
    }

    #[test]
    fn a_failed_write_gives_the_earlier_files_their_text_back() {
        let root = crate::tests::support::temp_dir("se-rollback");
        let first = root.join("A.luau");
        fs::write(
            &first,
            "return 1
",
        )
        .unwrap();
        let blocked = root.join("B.luau");
        fs::create_dir_all(&blocked).unwrap();
        let change = |path: &Path, file: &str| Change {
            path: path.to_path_buf(),
            file: file.to_string(),
            original: "return 1
"
            .to_string(),
            edited: Edited {
                text: "return 2
"
                .to_string(),
                edits: 1,
                lines: vec![(1, 1)],
                found: vec![1],
            },
        };
        let error =
            write_changes(&[change(&first, "A.luau"), change(&blocked, "B.luau")]).unwrap_err();
        let error = format!("{error:#}");
        assert!(error.starts_with("No script was changed: ") && error.contains("B.luau"));
        assert_eq!(
            fs::read_to_string(&first).unwrap(),
            "return 1
"
        );
        let saved = root.join("C.luau");
        fs::write(&saved, "return 3\n").unwrap();
        let mut changes = vec![change(&first, "A.luau"), change(&saved, "C.luau")];
        assert_eq!(outdated(&mut changes), ["C.luau"]);
        assert_eq!(write_changes(&changes).unwrap(), [first]);
    }
}
