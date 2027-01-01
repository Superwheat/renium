//! What Git holds of a store in place of its file: its text
//! (`settings::text`). `rbx vci` names this program as the filter of the
//! stores; Git then starts it once for a command and hands it each store that
//! goes into the repository or comes out of it. The files of the project stay
//! the binary ones, so nothing Renium itself does reads or writes the text.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Output, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;

use crate::settings::bytecode::blocks::BlockStore;
use crate::settings::text::{
    data_in_text, differ_by_ids_alone, is_text_store, says_the_same, store_of_text, text_of_store,
};
use crate::system::files::{atomic_write_file, strip_extended_prefix};
use crate::system::tools::{after_other_gits, git_command, run_git_bytes, run_git_checked};
use crate::system::{LockRecover, project_access};

/// A larger store stays the binary one in Git: its text would make each `git
/// add`, checkout and `rbx cmp HEAD` wait. Its changes show all the same
/// wherever Git asks Renium for them.
const MOST_INSTANCES: usize = 50_000;
const LARGEST_STORE: usize = 8 << 20;
/// GitHub takes no file of more than 100 MiB.
const LONGEST_TEXT: usize = 104_000_000;
/// The longest line of Git's protocol, without its length.
const PACKET: usize = 65_516;
/// The folder of the project whose files Git writes to another one: the paths
/// it names there start at that folder.
pub(crate) const PROJECT_FOLDER: &str = "RENIUM_FILTERED_PROJECT";

pub(crate) const STORES: &str = "*.renium -text filter=renium diff=renium merge=renium";
pub(crate) const ATTRIBUTES: [&str; 2] = [STORES, "*.rbxm binary diff=renium"];
const FILTERED: &str = "filter=renium";
/// The attributes of 0.7.8 have this too.
const MERGED: &str = "merge=renium";
/// What a clone says of the files of links and places. Named in the clone and
/// not in the project: the Renium of a teammate from before 0.8.0 has no merge
/// for them, and Git merges their lines there.
const LINK_FILES: [&str; 3] = [
    "renium-link.json merge=renium-links",
    "link.lock.json merge=renium-links",
    "renium.experience.json merge=renium-links",
];

fn is_too_large(bytes: &[u8]) -> bool {
    let count = BlockStore::instance_count(bytes).unwrap_or_default();
    bytes.len() > LARGEST_STORE || count > MOST_INSTANCES
}

/// The form of a store file Git holds.
pub(crate) fn stored(bytes: Vec<u8>) -> Vec<u8> {
    if is_too_large(&bytes) {
        return bytes;
    }
    match text_of_store(&bytes) {
        Ok(text) if text.len() <= LONGEST_TEXT => text.into_bytes(),
        _ => bytes,
    }
}

/// What Git is to hold of a file of the working tree. Where the file says what
/// Git holds already, that stays as it is, to the byte: a merge of lines
/// leaves a text this program would write otherwise, and a store that nobody
/// changed since `rbx vci` is still a binary one. Told otherwise, Git would
/// take every such file for a change of the user, and refuse to pull. The ids
/// that Studio gives what a push makes are no change either: Git gets them with
/// the next one. The stores of a branch that names no filter stay the files
/// they are.
fn cleaned(bytes: Vec<u8>, path: &str, top: &Path, index: &mut HeldFiles) -> Vec<u8> {
    let folder = top.join(path);
    if !is_filtered(folder.parent().unwrap_or(top), top)
        && repository(top).is_some_and(|(shared, _)| is_named_in_clone(&shared))
    {
        return bytes;
    }
    let (held, text) = rayon::join(|| index.file(top, path), || stored(bytes.clone()));
    let Some(held) = held else {
        return text;
    };
    if held == bytes {
        return held;
    }
    let file = top.join(path);
    let find = |keys: &[&str]| data_in_history(keys, &file.to_string_lossy(), "HEAD");
    match held != text && says_the_same(&held, &bytes, &find) {
        true => held,
        false => text,
    }
}

/// The files Git holds in the index, from one process of Git for as long as
/// the index stays the same.
#[derive(Default)]
struct HeldFiles {
    asked: Option<(Child, BufReader<ChildStdout>)>,
    index: Option<(SystemTime, u64)>,
}

impl HeldFiles {
    fn file(&mut self, top: &Path, path: &str) -> Option<Vec<u8>> {
        let named = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let index = named("GIT_INDEX_FILE").or_else(|| {
            let folder = named("GIT_DIR").or_else(|| super::version_control::git_folder(top))?;
            Some(folder.join("index"))
        });
        let index = match index {
            Some(index) => {
                let about = fs::metadata(top.join(index)).ok()?;
                Some((about.modified().ok()?, about.len()))
            }
            None => None,
        };
        if self.asked.is_none() || self.index != index || index.is_none() {
            self.end();
            let mut git = git_command("git");
            let git = git.args(["cat-file", "--batch"]).current_dir(top);
            let git = git.stdin(Stdio::piped()).stdout(Stdio::piped());
            let mut git = git.stderr(Stdio::null()).spawn().ok()?;
            let told = BufReader::with_capacity(1 << 16, git.stdout.take()?);
            self.asked = Some((git, told));
            self.index = index;
        }
        let (git, told) = self.asked.as_mut()?;
        writeln!(git.stdin.as_mut()?, ":{path}").ok()?;
        let mut head = String::new();
        told.read_line(&mut head).ok()?;
        let length = head.trim_end().split_once(" blob ")?.1.parse().ok()?;
        let mut file = vec![0; length];
        told.read_exact(&mut file).ok()?;
        told.read_exact(&mut [0]).ok()?;
        Some(file)
    }

    fn end(&mut self) {
        if let Some((mut git, _)) = self.asked.take() {
            drop(git.stdin.take());
            let _ = git.wait();
        }
    }
}

impl Drop for HeldFiles {
    fn drop(&mut self) {
        self.end();
    }
}

/// The file of a store Git holds as text. One that cannot be read stays text,
/// and whatever reads it then says why.
fn checked_out(bytes: Vec<u8>, path: &str, commit: &str) -> Vec<u8> {
    if !is_text_store(&bytes) {
        return bytes;
    }
    let mut notes = Vec::new();
    let store = store_of_text(
        &bytes,
        &|keys| data_in_history(keys, path, commit),
        &mut notes,
    );
    for note in notes {
        eprintln!("[renium] {path}: {note}");
    }
    store.unwrap_or_else(|error| {
        eprintln!("[renium] {path} stays text: {error:#}");
        bytes
    })
}

/// Runs a command of Git that reads `input` and says nothing but what went
/// wrong.
pub(crate) fn feed(command: &mut Command, input: &[u8]) -> Result<()> {
    let command = command.stdin(Stdio::piped()).stderr(Stdio::piped());
    ended(after_other_gits(|| {
        let mut child = command.spawn()?;
        // Where Git ends early, its own words say why.
        let _ = child.stdin.take().map(|mut to| to.write_all(input));
        child.wait_with_output()
    }))
}

pub(crate) fn ended(output: io::Result<Output>) -> Result<()> {
    let output = output.context("Could not run git")?;
    let told = String::from_utf8_lossy(&output.stderr);
    ensure!(output.status.success(), "{}", told.trim());
    Ok(())
}

/// The payloads that a text at `path` names and lost, from the commits before
/// it, the newest first.
fn data_in_history(keys: &[&str], path: &str, commit: &str) -> Vec<Option<String>> {
    let mut found = vec![None; keys.len()];
    let project = std::env::var_os(PROJECT_FOLDER).map(PathBuf::from);
    let file = project.as_deref().unwrap_or(Path::new(".")).join(path);
    let (Some(folder), Some(name)) = (file.parent(), file.file_name()) else {
        return found;
    };
    let name = name.to_string_lossy();
    let ask = |arguments: &[&str]| {
        let mut command = git_command("git");
        command.args(arguments).current_dir(folder);
        if project.is_some() {
            for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
                command.env_remove(name);
            }
        }
        let output = command.output().ok()?;
        let text = output.status.success().then_some(output.stdout)?;
        String::from_utf8(text).ok()
    };
    let list = [
        "log",
        "--format=%H",
        "--full-history",
        commit,
        "--all",
        "--",
        &name,
    ];
    for commit in ask(&list).unwrap_or_default().lines() {
        let text = ask(&["cat-file", "blob", &format!("{commit}:./{name}")]);
        let text = text.unwrap_or_default();
        for (key, found) in keys.iter().zip(&mut found) {
            if found.is_none() {
                *found = data_in_text(&text, key);
            }
        }
        if found.iter().all(Option::is_some) {
            break;
        }
    }
    found
}

/// A list of lines or a content, up to the packet that ends it. `None` where
/// Git has closed the pipe.
fn read_packets(from: &mut impl Read) -> Result<Option<Vec<u8>>> {
    let mut all = Vec::new();
    loop {
        let mut length = [0; 4];
        match from.read_exact(&mut length) {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof && all.is_empty() => {
                return Ok(None);
            }
            read => read?,
        }
        let length = usize::from_str_radix(std::str::from_utf8(&length)?, 16)?;
        if length == 0 {
            return Ok(Some(all));
        }
        let length = length.checked_sub(4).context("Git sent a broken packet")?;
        let start = all.len();
        all.resize(start + length, 0);
        from.read_exact(&mut all[start..])?;
    }
}

fn write_packets<'a>(
    to: &mut impl Write,
    packets: impl IntoIterator<Item = &'a [u8]>,
) -> Result<()> {
    for packet in packets {
        write!(to, "{:04x}", packet.len() + 4)?;
        to.write_all(packet)?;
    }
    Ok(to.write_all(b"0000")?)
}

/// Answers Git's long-running filter protocol until Git is through.
pub(crate) fn serve() -> Result<()> {
    serve_on(
        &mut BufReader::with_capacity(1 << 16, io::stdin().lock()),
        &mut BufWriter::with_capacity(1 << 16, io::stdout().lock()),
    )
}

fn serve_on(from: &mut impl Read, to: &mut impl Write) -> Result<()> {
    let hello = read_packets(from)?.context("`rbx vcf` is started by Git; `rbx vci` sets it up")?;
    ensure!(
        hello.starts_with(b"git-filter-client\n")
            && memchr::memmem::find(&hello, b"version=2\n").is_some(),
        "Git speaks another version of the filter protocol"
    );
    write_packets(to, [&b"git-filter-server\n"[..], b"version=2\n"])?;
    to.flush()?;
    read_packets(from)?.context("Git ended before it named what it can do")?;
    write_packets(to, [&b"capability=clean\n"[..], b"capability=smudge\n"])?;
    to.flush()?;
    // A comparison asks for the same file twice.
    let mut last = None::<(String, Vec<u8>, Vec<u8>)>;
    let mut index = HeldFiles::default();
    while let Some(request) = read_packets(from)? {
        let request = String::from_utf8_lossy(&request).into_owned();
        let told = |key: &str| {
            let mut lines = request.lines();
            lines.find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
        };
        let content = read_packets(from)?.context("Git ended before the content of a file")?;
        let path = told("pathname").unwrap_or_default();
        let content = match told("command") {
            Some("clean") => {
                let kept = last.take();
                let kept = kept.filter(|(at, file, _)| at == path && *file == content);
                let (_, _, text) = last.insert(kept.unwrap_or_else(|| {
                    let text = cleaned(content.clone(), path, Path::new("."), &mut index);
                    (path.to_string(), content, text)
                }));
                Cow::Borrowed(&*text)
            }
            Some("smudge") => {
                let commit = told("treeish").or_else(|| told("ref")).unwrap_or("HEAD");
                Cow::Owned(checked_out(content, path, commit))
            }
            other => bail!("Git asks the filter for {other:?}"),
        };
        write_packets(to, [&b"status=success\n"[..]])?;
        write_packets(to, content.chunks(PACKET))?;
        write_packets(to, [])?;
        to.flush()?;
    }
    Ok(())
}

/// What Git is told of the stores of a repository, as `git config` takes it.
pub(crate) fn settings() -> Vec<(&'static str, String)> {
    let program = std::env::current_exe().ok().map(strip_extended_prefix);
    let program = program.and_then(|path| path.to_str().map(str::to_string));
    let program = program
        .unwrap_or_else(|| "renium".to_string())
        .replace('\\', "/");
    // Git hands the command to a shell.
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"/._-:+".contains(&byte);
    let program = match program.bytes().all(plain) {
        true => program,
        false => format!("\"{}\"", program.replace('$', "\\$").replace('`', "\\`")),
    };
    let merge = format!("{program} vc-merge \"%O\" \"%A\" \"%B\" --path %P");
    vec![
        ("filter.renium.process", format!("{program} vc-filter")),
        ("diff.renium.textconv", format!("{program} vc-textconv")),
        // The head of each hunk names the instance its lines belong to.
        ("diff.renium.xfuncname", "^([^ #].*)$".to_string()),
        (
            "merge.renium.name",
            "Renium settings store merge".to_string(),
        ),
        ("merge.renium.driver", merge.clone()),
        ("merge.renium-links.name", "Renium link merge".to_string()),
        ("merge.renium-links.driver", merge),
    ]
}

/// The folder of a repository's config, which its worktrees share, and the
/// top of the working tree `root` is in.
fn repository(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let top = root
        .ancestors()
        .find(|folder| folder.join(".git").exists())?;
    let folder = super::version_control::git_folder(root)?;
    let folder = top.join(folder);
    let shared = fs::read_to_string(folder.join("commondir")).ok();
    let shared = shared.map(|shared| folder.join(shared.trim()));
    Some((shared.unwrap_or(folder), top.to_path_buf()))
}

/// Whether the config names a filter for the stores that is still there.
fn is_set_up(config: &str) -> bool {
    let section = config.split("[filter \"renium\"]").nth(1);
    let command = section.and_then(|section| {
        let lines = section
            .lines()
            .skip(1)
            .take_while(|line| !line.starts_with('['));
        let mut commands = lines.filter_map(|line| line.trim().strip_prefix("process = "));
        commands.next()
    });
    let command = command.map(|command| command.replace(['"', '\\'], ""));
    let program = (command.as_deref()).and_then(|command| command.strip_suffix(" vc-filter"));
    program.is_some_and(|program| program == "renium" || Path::new(program).is_file())
}

/// Whether the attributes of the repository at `top` give the stores of the
/// project at `root` to the filter.
pub(crate) fn is_filtered(root: &Path, top: &Path) -> bool {
    attributes_name(root, top, FILTERED)
}

fn attributes_name(root: &Path, top: &Path, attribute: &str) -> bool {
    let mut folders = root
        .ancestors()
        .take_while(|folder| folder.starts_with(top));
    folders.any(|folder| {
        let text = fs::read_to_string(folder.join(".gitattributes"));
        text.is_ok_and(|text| text.contains(attribute))
    })
}

fn own_attributes(shared: &Path) -> PathBuf {
    shared.join("info").join("attributes")
}

/// Has Git merge the links that two branches added, in the clone alone.
fn merge_links_in_clone(git: &str, root: &Path) -> Result<()> {
    let Some((shared, top)) = repository(root) else {
        return Ok(());
    };
    let own = own_attributes(&shared);
    let text = fs::read_to_string(&own).unwrap_or_default();
    if !attributes_name(root, &top, MERGED) || LINK_FILES.iter().all(|line| text.contains(line)) {
        return Ok(());
    }
    for (key, value) in settings() {
        if key.starts_with("merge.renium-links.") {
            run_git_checked(git, &["config".to_string(), key.to_string(), value], root)?;
        }
    }
    super::version_control::append_missing_lines(&own, None, LINK_FILES).map(drop)
}

fn is_named_in_clone(shared: &Path) -> bool {
    let text = fs::read_to_string(own_attributes(shared));
    text.is_ok_and(|text| text.lines().any(|line| line == STORES))
}

/// Names the filter in the attributes of the clone too, which hold for every
/// branch. A rebase with an older Git, such as 2.34, goes by those of the
/// branch it began on: it wrote the texts of the other one as they are and
/// then took them for changes of the user. `cleaned` leaves the stores of a
/// branch that has no filter as they are.
fn name_in_clone(git: &str, root: &Path) -> Result<()> {
    let Some((shared, top)) = repository(root) else {
        return Ok(());
    };
    if !is_filtered(root, &top) {
        return leave_to_others(root);
    }
    let others = ["ls-files", "--", ":(top,attr:filter=lfs)*.renium"].map(str::to_string);
    if !is_named_in_clone(&shared) && run_git_checked(git, &others, root)?.is_empty() {
        super::version_control::append_missing_lines(&own_attributes(&shared), None, [STORES])?;
    }
    Ok(())
}

/// Takes the filter out of the attributes of the clone again where those of
/// the project name another one, such as Git LFS: the clone's would win.
fn leave_to_others(root: &Path) -> Result<()> {
    let Some((shared, top)) = repository(root) else {
        return Ok(());
    };
    if !is_named_in_clone(&shared)
        || is_filtered(root, &top)
        || !attributes_name(root, &top, "filter=")
    {
        return Ok(());
    }
    let own = own_attributes(&shared);
    let text = fs::read_to_string(&own)?;
    let lines = text.lines().filter(|line| *line != STORES);
    let kept = lines.map(|line| format!("{line}\n")).collect::<String>();
    atomic_write_file(&own, kept.as_bytes())
}

/// Whether a project begun at `root` is in a repository that says nothing of
/// its stores yet. One that does is a team's, which changes that together with
/// `rbx vci`.
pub(crate) fn to_be_shown(root: &Path) -> bool {
    let Some((_, top)) = repository(root) else {
        return false;
    };
    let mut folders = root.ancestors().take_while(|at| at.starts_with(&top));
    let named = folders.any(|folder| {
        let text = fs::read_to_string(folder.join(".gitattributes"));
        text.is_ok_and(|text| text.contains(".renium"))
    });
    // Where Git holds stores already, the team decides with `rbx vci`.
    let held = ["ls-files", "--", "*.renium"].map(str::to_string);
    let held = run_git_checked("git", &held, root).is_ok_and(|stores| !stores.is_empty());
    !named && !held && other_filter("git", root).is_none()
}

/// The filter that keeps the stores of a project already, such as Git LFS.
pub(crate) fn other_filter(git: &str, root: &Path) -> Option<String> {
    tell_failure(leave_to_others(root));
    let store = "instances/Workspace.renium";
    let asked = ["check-attr", "-z", "filter", "--", store].map(str::to_string);
    let told = run_git_checked(git, &asked, root).ok()?;
    let filter = told.split('\0').nth(2)?;
    let none = ["unspecified", "unset", "set", "", "renium"].contains(&filter);
    (!none).then(|| filter.to_string())
}

/// The stores of the project at `root` in Git's index.
struct Index<'a> {
    git: &'a str,
    top: PathBuf,
    /// The mode, id and path of each, from the top of the working tree.
    stores: Vec<[String; 3]>,
}

impl<'a> Index<'a> {
    fn of(git: &'a str, root: &Path) -> Result<Self> {
        let asked = ["ls-files", "-s", "-z", "--full-name", "--", "*.renium"];
        let listed = run_git_bytes(git, &asked.map(str::to_string), root)?;
        let top = ["rev-parse", "--show-toplevel"].map(str::to_string);
        let mut stores = Vec::new();
        for entry in listed.split(|byte| *byte == 0).filter(|it| !it.is_empty()) {
            let entry = std::str::from_utf8(entry)?;
            let (about, path) = entry.split_once('\t').context("Git lists no path")?;
            // One in a conflict has other stages.
            if let [mode, id, "0"] = about.split(' ').collect::<Vec<_>>()[..] {
                stores.push([mode, id, path].map(str::to_string));
            }
        }
        Ok(Self {
            git,
            top: PathBuf::from(run_git_checked(git, &top, root)?),
            stores,
        })
    }

    fn held(&self, id: &str) -> Result<Vec<u8>> {
        run_git_bytes(
            self.git,
            &["cat-file", "blob", id].map(str::to_string),
            &self.top,
        )
    }

    /// The paths whose files say something else than Git holds there.
    fn changed(&self) -> Result<HashSet<String>> {
        let asked = "-c diff.relative=false diff --no-ext-diff --name-only -z -- :/*.renium";
        let asked = asked.split(' ').map(str::to_string).collect::<Vec<_>>();
        let listed = String::from_utf8(run_git_bytes(self.git, &asked, &self.top)?)?;
        Ok(listed.split_terminator('\0').map(str::to_string).collect())
    }

    /// Has Git hold the object `id` at each path, and read the file there
    /// again before it calls it changed: it would go by the size alone
    /// otherwise.
    fn set(&self, entries: &[[&str; 3]]) -> Result<()> {
        let lines = entries
            .iter()
            .map(|[mode, id, path]| format!("{mode} {id}\t{path}\0"));
        let mut update = git_command(self.git);
        update.args(["update-index", "-z", "--index-info"]);
        feed(
            update.current_dir(&self.top),
            lines.collect::<String>().as_bytes(),
        )
    }
}

/// Has Git read those of the `stores` of the project at `root` again that a
/// pull gave other ids alone; `before` has them as they were. Git would go by
/// their size otherwise, without a word to the filter, and refuse to put a
/// stash back over them.
pub(crate) fn look_again(root: &Path, before: &Path, stores: &[PathBuf]) -> Result<()> {
    let is_filtered = || repository(root).is_some_and(|(_, top)| is_filtered(root, &top));
    if stores.is_empty() || !is_filtered() {
        return Ok(());
    }
    let mut anew = stores.to_vec();
    anew.retain(|store| {
        let files = [before, root].map(|folder| fs::read(folder.join(store)));
        matches!(files, [Ok(was), Ok(is)] if differ_by_ids_alone(&was, &is).unwrap_or(false))
    });
    if anew.is_empty() {
        return Ok(());
    }
    let index = Index::of("git", root)?;
    let named = (index.stores.iter())
        .filter(|[_, _, path]| anew.iter().any(|store| Path::new(path).ends_with(store)))
        .map(|store| store.each_ref().map(String::as_str));
    index.set(&named.collect::<Vec<_>>())
}

/// Has Git hold the stores it holds as binary files as text from the next
/// commit on, all at once and as they were committed, and tells how many
/// those are and which are too large. What the user changed in them is left to
/// the user.
pub(crate) fn turn_to_text(git: &str, root: &Path) -> Result<(usize, Vec<String>)> {
    let index = Index::of(git, root)?;
    // The id of each new text, or none for a store that is too large.
    let turn = |(at, [_, id, _]): (usize, &[String; 3])| -> Result<Option<Option<String>>> {
        let bytes = index.held(id)?;
        if is_text_store(&bytes) {
            return Ok(None);
        }
        let text = stored(bytes);
        if !is_text_store(&text) {
            return Ok(Some(None));
        }
        let name = format!("renium-store-{}-{at}", std::process::id());
        let file = std::env::temp_dir().join(name);
        fs::write(&file, text)?;
        let write = ["hash-object", "-w", "--no-filters", "--"].map(str::to_string);
        let write = [&write[..], &[file.to_string_lossy().into_owned()]].concat();
        let id = run_git_checked(git, &write, &index.top);
        let _ = fs::remove_file(&file);
        Ok(Some(Some(id?)))
    };
    let ids = index.stores.par_iter().enumerate().map(turn);
    let ids = ids.collect::<Result<Vec<_>>>()?;
    let mut turned = Vec::new();
    let mut large = Vec::new();
    for ([mode, _, path], id) in index.stores.iter().zip(&ids) {
        match id {
            Some(Some(id)) => turned.push([mode, id, path].map(String::as_str)),
            Some(None) => large.push(path.clone()),
            None => {}
        }
    }
    index.set(&turned)?;
    // Git will take those it does not hold yet in the same form.
    let new = [
        "ls-files",
        "-o",
        "--exclude-standard",
        "-z",
        "--full-name",
        "--",
        "*.renium",
    ];
    let new = run_git_bytes(git, &new.map(str::to_string), root)?;
    for path in String::from_utf8_lossy(&new).split_terminator('\0') {
        if fs::read(index.top.join(path)).is_ok_and(|store| is_too_large(&store)) {
            large.push(path.to_string());
        }
    }
    Ok((turned.len(), large))
}

/// Has the repository `root` is in show what changes in the project's stores,
/// and leaves its other files alone.
pub(crate) fn show_stores(root: &Path) {
    let attributes = root.join(".gitattributes");
    let written = super::version_control::append_missing_lines(&attributes, None, ATTRIBUTES);
    let written = written.and_then(|_| {
        // A Rojo project has its own say about the sourcemap.
        if !root.join("default.project.json").exists() {
            let ignored = root.join(".gitignore");
            super::version_control::append_missing_lines(&ignored, None, ["sourcemap.json"])?;
        }
        configure("git", root)
    });
    tell_failure(written);
}

fn tell_failure(result: Result<()>) {
    if let Err(error) = result {
        eprintln!(
            "[renium] Git is not set up for the stores yet, the next command tries it again: {error:#}"
        );
    }
}

/// Tells Git of a clone what `rbx vci` told that of the project's first one:
/// the attributes of the stores come with the repository, the program they
/// name does not. The stores of such a clone are still text. Those of a
/// project from before Renium 0.7.9 are not, and stay as they are: `rbx vci`
/// would turn them into text, which a teammate's 0.7.8 cannot read.
///
/// Looked at again once the attributes or the config are others: they may come
/// with a pull while a background process runs.
pub(crate) fn keep_set_up(root: &Path) {
    type Stamp = Vec<Option<(SystemTime, u64)>>;
    static SEEN: LazyLock<Mutex<HashMap<PathBuf, Stamp>>> = LazyLock::new(Default::default);
    let Some((shared, top)) = repository(root) else {
        return;
    };
    let config = shared.join("config");
    let folders = root.ancestors().take_while(|at| at.starts_with(&top));
    let stamp = (folders.map(|folder| folder.join(".gitattributes")))
        .chain([config.clone()])
        .map(|file| {
            let about = fs::metadata(file).ok()?;
            Some((about.modified().ok()?, about.len()))
        })
        .collect::<Stamp>();
    if SEEN.lock_recover().get(root) == Some(&stamp) {
        return;
    }
    let config = fs::read_to_string(config).unwrap_or_default();
    if attributes_name(root, &top, MERGED) && !is_set_up(&config) {
        // Somebody writes the files now: the next command does it.
        let Ok(Some(_access)) = project_access::try_acquire(root) else {
            return;
        };
        // Git is told last, so that a failure before it is made good by the
        // next command.
        tell_failure(write_stores(root).and_then(|()| configure("git", root)));
    } else {
        tell_failure(name_in_clone("git", root).and_then(|()| merge_links_in_clone("git", root)));
    }
    SEEN.lock_recover().insert(root.to_path_buf(), stamp);
}

pub(crate) fn configure(git: &str, root: &Path) -> Result<()> {
    for (key, value) in settings() {
        run_git_checked(git, &["config".to_string(), key.to_string(), value], root)?;
    }
    name_in_clone(git, root)?;
    merge_links_in_clone(git, root)
}

/// Writes the stores a clone without the filter holds as text in their own
/// form, which is no change of them.
pub(super) fn write_stores(root: &Path) -> Result<()> {
    let index = Index::of("git", root)?;
    let stores = index.stores.par_iter().filter_map(|entry| {
        let file = index.top.join(&entry[2]);
        let text = fs::read(&file).ok().filter(|bytes| is_text_store(bytes))?;
        let store = checked_out(text, &file.to_string_lossy(), "HEAD");
        (!is_text_store(&store)).then(|| (entry.each_ref().map(String::as_str), file, store))
    });
    let stores = stores.collect::<Vec<_>>();
    if stores.is_empty() {
        return Ok(());
    }
    let changed = index.changed()?;
    let held = stores.iter().map(|(entry, ..)| *entry);
    let held = held.filter(|[.., path]| !changed.contains(*path));
    index.set(&held.collect::<Vec<_>>())?;
    let write = |(_, file, store): &(_, PathBuf, Vec<u8>)| atomic_write_file(file, store);
    stores.par_iter().try_for_each(write)
}

/// Writes a store that is text in its own form, where that can be read. `path`
/// is where the project has it.
pub(super) fn write_store(file: &Path, path: &str) -> Result<()> {
    let Ok(bytes) = fs::read(file) else {
        return Ok(());
    };
    if is_text_store(&bytes) {
        let store = checked_out(bytes, path, "HEAD");
        if !is_text_store(&store) {
            atomic_write_file(file, &store)?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "git_filter_tests.rs"]
mod tests;
