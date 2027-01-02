//! Edits of several files that did not get to their end: the process was
//! killed, or the computer went off, between two of them. While a command puts
//! the files of an edit in their places, a note names its entry in the
//! history, held locked. A note nobody holds is of an edit that stopped, and
//! the next command takes back what that one had written. Only a note this
//! user's Renium signed for this very folder counts: a downloaded project can
//! bring any other, and what a note names is moved and deleted.
use super::*;
use crate::automation::authorization::{is_own_note, sign_note};
use crate::system::files::{exchange, retry_denied, write_bytes_if_changed};

const UNFINISHED: &str = ".renium/unfinished";
/// The length of the signature a note begins with.
const SIGNED: usize = 64;

#[derive(Serialize, Deserialize)]
enum Note {
    Edit(EditNote),
    Swaps(Swaps),
}

#[derive(Default, Serialize, Deserialize)]
struct EditNote {
    /// The entry in the history.
    entry: String,
    /// What earlier steps of the command left in the files this step writes.
    earlier: BTreeMap<PathBuf, Option<Held>>,
    /// The folders the edit makes, each before those in it.
    folders: Vec<PathBuf>,
    /// Whether the command goes on after this step, which alone is nothing.
    goes_on: bool,
    /// The entries it takes back, which are to be marked so.
    undoes: Vec<String>,
}

/// The paths that change places with those of a stage.
#[derive(Serialize, Deserialize)]
pub(crate) struct Swaps {
    command: String,
    container: PathBuf,
    /// Where the stage has them, and where what they replace is kept.
    staged: PathBuf,
    backups: PathBuf,
    paths: Vec<SwappedPath>,
}

#[derive(Serialize, Deserialize)]
struct SwappedPath {
    relative: PathBuf,
    destination: PathBuf,
    replaces: bool,
    /// Tells what comes from the one it replaces, where both can have the
    /// same place.
    comes: Option<(u64, u64)>,
}

impl Swaps {
    pub(crate) fn of(
        container: &Path,
        [staged, backups]: [&Path; 2],
        paths: impl Iterator<Item = (PathBuf, PathBuf)>,
    ) -> Self {
        let paths = paths.map(|(relative, destination)| SwappedPath {
            comes: file_number(&staged.join(&relative)),
            replaces: fs::symlink_metadata(&destination).is_ok(),
            relative,
            destination,
        });
        Self {
            command: context::running_command(),
            container: container.to_path_buf(),
            staged: staged.to_path_buf(),
            backups: backups.to_path_buf(),
            paths: paths.collect(),
        }
    }
}

/// None on Windows, where nothing changes places in one step.
fn file_number(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let file = fs::symlink_metadata(path).ok()?;
        Some((file.dev(), file.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// The note of an edit, until all its files are in their places.
pub(crate) struct Unfinished {
    path: PathBuf,
    /// The lock goes with the process, however that ends.
    file: File,
}

impl Unfinished {
    /// None where this user can keep no key, in a sandbox for one: the edit
    /// then goes without a note.
    fn begin(root: &Path, name: &str, note: &Note) -> Result<Option<Self>> {
        let note = rmp_serde::to_vec_named(note)?;
        let Ok(signature) = sign_note(&reach(root, |at| fs::canonicalize(at))?, &note) else {
            return Ok(None);
        };
        let bytes = [signature.as_slice(), &note].concat();
        let folder = root.join(UNFINISHED);
        make_folder(&folder)?;
        let mut number = 0;
        let (path, mut file) = loop {
            let path = folder.join(format!("{name}.{number}"));
            let new = File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path);
            match new {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => number += 1,
                file => {
                    let named = || format!("Could not write {}", path.display());
                    break (path.clone(), file.with_context(named)?);
                }
            }
        };
        let written = file.lock().and_then(|()| file.write_all(&bytes));
        let note = Self { path, file };
        match written {
            Ok(()) => Ok(Some(note)),
            Err(error) => {
                note.done();
                Err(error.into())
            }
        }
    }

    /// Its note, where the process that wrote it is gone. `root` is the
    /// project's folder by its real path.
    fn left(root: &Path, path: PathBuf) -> Option<(Self, Note)> {
        if !fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        let mut file = File::options().read(true).write(true).open(&path).ok()?;
        file.try_lock().ok()?;
        // Through this handle, as Windows keeps every other from what is locked.
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        let left = Self { path, file };
        let (signature, note) = bytes.split_at(SIGNED.min(bytes.len()));
        let read = rmp_serde::from_slice(note);
        if let Ok(note_read) = read {
            return is_own_note(root, note, signature).then_some((left, note_read));
        }
        // One that was not written to its end is of an edit that had not begun.
        let folder = fs::canonicalize(left.path.parent()?).ok()?;
        if folder == root.join(".renium").join("unfinished") {
            left.done();
        }
        None
    }

    /// A note that somebody holds is emptied, which has it say nothing: left
    /// as it was, the next command would take the finished edit back.
    pub(crate) fn done(self) {
        if retry_denied(|| crate::system::files::remove_file(&self.path)).is_err() {
            let _ = self.file.set_len(0);
        }
    }
}

/// The steps of a command that are one edit as a whole.
struct Steps {
    notes: Vec<Unfinished>,
    goes_on: bool,
    undoes: Vec<String>,
}

thread_local! {
    static STEPS: RefCell<Option<Steps>> = const { RefCell::new(None) };
}

/// Says that the `files` files of `kept` change from here on, for which the
/// edit makes the `folders`. A single file changes in one step.
pub(crate) fn begin_writes(
    kept: &[KeptFiles],
    files: usize,
    folders: &[PathBuf],
) -> Result<Vec<Unfinished>> {
    let steps = STEPS.with_borrow(|steps| {
        let steps = steps.as_ref()?;
        Some((steps.goes_on, steps.undoes.clone()))
    });
    if files < 2 && steps.is_none() {
        return Ok(Vec::new());
    }
    let (goes_on, undoes) = steps.unwrap_or_default();
    let begin = |kept: &KeptFiles| {
        let inside = |folder: &PathBuf| folder.strip_prefix(&kept.root).ok().map(Path::to_path_buf);
        let earlier = kept.earlier.iter().flat_map(|earlier| &earlier.files);
        let entry = entry_id(&kept.history.directory);
        let note = EditNote {
            entry: entry.clone(),
            earlier: (earlier.map(|(path, [_, after])| (path.clone(), after.clone()))).collect(),
            folders: folders.iter().filter_map(inside).collect(),
            goes_on,
            undoes: undoes.clone(),
        };
        Unfinished::begin(&kept.root, &entry, &Note::Edit(note))
    };
    let begun = kept.iter().map(begin);
    let begun: Result<Vec<_>> = begun.filter_map(Result::transpose).collect();
    begun.context("No file was changed: the edit could not be noted")
}

/// Says that the files of an edit are in their places, or as they were.
pub(crate) fn end_writes(notes: Vec<Unfinished>) {
    let done = STEPS.with_borrow_mut(|steps| match steps {
        Some(steps) => {
            steps.notes.extend(notes);
            Vec::new()
        }
        None => notes,
    });
    done.into_iter().for_each(Unfinished::done);
}

/// Says that the `swaps` begin. The import of a push has a journal of its own.
pub(crate) fn begin_swaps(root: &Path, swaps: Swaps) -> Result<Option<Unfinished>> {
    if super::super::import_settle::active() {
        return Ok(None);
    }
    let name = swaps.container.file_name().unwrap_or_default();
    let name = name.to_string_lossy().into_owned();
    Unfinished::begin(root, &name, &Note::Swaps(swaps))
        .context("No file was changed: the new files could not be noted")
}

fn as_steps<T>(goes_on: bool, undoes: &[String], steps: impl FnOnce() -> Result<T>) -> Result<T> {
    STEPS.set(Some(Steps {
        notes: Vec::new(),
        goes_on,
        undoes: undoes.to_vec(),
    }));
    // Also where a step panics, which ends the command and not the process.
    let _ended = OnDrop::new(|| drop(STEPS.take()));
    let outcome = steps();
    let steps = STEPS.take();
    if outcome.is_ok() {
        end_writes(steps.map(|steps| steps.notes).unwrap_or_default());
    }
    outcome
}

/// Runs the steps of a command that are one edit in the project at `root`:
/// where one fails, or the process ends before the last, all are taken back.
pub(crate) fn as_one_edit<T>(root: &Path, steps: impl FnOnce() -> Result<T>) -> Result<T> {
    as_steps(true, &[], steps).map_err(|error| {
        context::set_running_entry(root, None);
        match take_back_unfinished(root) {
            Ok(_) => error,
            Err(left) => error.context(format!("{left:#}")),
        }
    })
}

/// Runs an undo of the entries `undoes`, which marks them so once the files
/// are back. Where it stops between the two, the next command marks them.
pub(super) fn as_undo<T>(undoes: &[String], undo: impl FnOnce() -> Result<T>) -> Result<T> {
    as_steps(false, undoes, undo)
}

/// Takes back what edits had written whose process ended before their last
/// file, and names their commands.
pub(crate) fn take_back_unfinished(root: &Path) -> Result<Vec<String>> {
    let Ok(notes) = fs::read_dir(root.join(UNFINISHED)) else {
        return Ok(Vec::new());
    };
    let place = reach(root, |at| fs::canonicalize(at))?;
    let mut edits = BTreeMap::<String, (EditNote, Vec<Unfinished>)>::new();
    let mut swapped = Vec::new();
    for (held, note) in notes
        .flatten()
        .filter_map(|note| Unfinished::left(&place, note.path()))
    {
        match note {
            Note::Swaps(swaps) => swapped.push((held, swaps)),
            Note::Edit(note) => {
                let (all, notes) = edits.entry(note.entry.clone()).or_default();
                all.entry = note.entry;
                all.goes_on |= note.goes_on;
                all.undoes = note.undoes;
                all.earlier.extend(note.earlier);
                all.folders.extend(note.folders);
                notes.push(held);
            }
        }
    }
    if edits.is_empty() && swapped.is_empty() {
        return Ok(Vec::new());
    }
    let _locks = lock_project(root)?;
    let failed = |command: &str| {
        format!(
            "`rbx {command}` was stopped before it had written all its files, and what it wrote cannot be taken back yet"
        )
    };
    let mut commands = Vec::new();
    for (note, held) in edits.into_values().rev() {
        if let Ok(entry) = SyncHistory::of_id(root, &note.entry) {
            let command = entry.record.operation.clone();
            let taken_back = take_back(root, entry, &note).with_context(|| failed(&command))?;
            commands.extend(taken_back.then_some(command));
        }
        held.into_iter().for_each(Unfinished::done);
    }
    for (held, swaps) in swapped {
        let since = held.file.metadata()?.modified()?;
        let taken_back = swap_back(&swaps, since).with_context(|| failed(&swaps.command))?;
        commands.extend(taken_back.then_some(swaps.command));
        held.done();
    }
    crate::system::listing::list_again();
    Ok(commands)
}

/// Puts back what the `swaps` moved aside. What somebody wrote after they
/// began, at `since`, stays, and what it replaced is then left in the stage.
fn swap_back(swaps: &Swaps, since: std::time::SystemTime) -> Result<bool> {
    let (mut begun, mut kept) = (false, false);
    for path in swaps.paths.iter().rev() {
        let destination = &path.destination;
        let staged = swaps.staged.join(&path.relative);
        let backup = swaps.backups.join(&path.relative);
        let is_there = fs::symlink_metadata(destination).is_ok();
        // A new file is linked into its place before its old name goes.
        let is_linked = is_there && same_file::is_same_file(&staged, destination).unwrap_or(false);
        let has_swapped = if path.replaces {
            fs::symlink_metadata(&backup).is_ok()
                && (path.comes.is_none() || file_number(&backup) != path.comes)
        } else {
            is_there && (is_linked || fs::symlink_metadata(&staged).is_err())
        };
        if !has_swapped {
            continue;
        }
        if is_there && written_after(destination, since)? {
            kept = true;
            continue;
        }
        begun = true;
        if path.replaces && is_there && exchange(destination, &backup).is_ok() {
            continue;
        }
        if is_there {
            let take = || match is_linked {
                true => fs::remove_file(destination),
                false => fs::rename(destination, &staged),
            };
            retry_denied(take)
                .with_context(|| format!("Failed to take {} back", destination.display()))?;
        }
        if path.replaces {
            retry_denied(|| fs::rename(&backup, destination))
                .with_context(|| format!("Failed to put {} back", destination.display()))?;
        }
    }
    if !kept {
        crate::system::files::discard_directory(&swaps.container);
    }
    Ok(begun)
}

/// Whether a file at or under `path` was written after `since`.
fn written_after(path: &Path, since: std::time::SystemTime) -> Result<bool> {
    let about = reach(path, |at| fs::symlink_metadata(at))?;
    if !about.is_dir() {
        return Ok(about.modified()? > since);
    }
    for entry in reach(path, |at| fs::read_dir(at))? {
        if written_after(&entry?.path(), since)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The files that an edit named in another letter case, on a disk that takes
/// both names for one: each by its name after it and before it.
fn recased<'a>(root: &Path, files: &'a BTreeMap<PathBuf, Sides>) -> Vec<[&'a PathBuf; 2]> {
    let named = files.iter().filter(|(_, [before, _])| before.is_none());
    let pair = |(path, _): (&'a PathBuf, _)| {
        let key = case_folded_path_key(path);
        let mut others = files.iter().filter(|(_, [before, _])| before.is_some());
        let (was, _) = others.find(|(other, _)| {
            case_folded_path_key(other) == key
                && crate::bytecode::same_file(&root.join(other), &root.join(path))
        })?;
        Some([path, was])
    };
    named.filter_map(pair).collect()
}

/// Whether the disk spells `path` below `root` this way.
fn is_spelled(root: &Path, path: &Path) -> Result<bool> {
    let mut folder = root.to_path_buf();
    for name in path {
        let names = reach(&folder, |at| fs::read_dir(at))?.map(|entry| Ok(entry?.file_name()));
        if !names
            .collect::<io::Result<Vec<_>>>()?
            .iter()
            .any(|it| it == name)
        {
            return Ok(false);
        }
        folder.push(name);
    }
    Ok(true)
}

/// Gives the files of an edit what they held before it. One that somebody
/// wrote since stays as it is. False where the edit had come to its end, or
/// had not begun.
fn take_back(root: &Path, mut entry: SyncHistory, note: &EditNote) -> Result<bool> {
    let files = &entry.record.files;
    let (mut writes, mut removals) = (Vec::new(), Vec::new());
    let (mut begun, mut ended, mut kept) = (false, true, false);
    let whole = |path: &Path, before: &Held, now: Option<&[u8]>| {
        let whole = KeptPieces::of(std::slice::from_ref(&entry)).whole(before, now);
        whole.with_context(|| format!("The history no longer has what {} held", path.display()))
    };
    let (recased, mut renames) = (recased(root, files), Vec::new());
    for [path, was] in &recased {
        if is_spelled(root, was)? {
            ended = false;
            continue;
        }
        begun = true;
        let place = root.join(path);
        let bytes = reach(&place, |at| fs::read(at))?;
        let now = Some(held(&bytes).0);
        let ([before, _], [_, after]) = (&files[*was], &files[*path]);
        if now != *before && now != *after && note.earlier.get(*path) != Some(&now) {
            kept = true;
        } else if let Some(before) = before {
            let whole = whole(was, before, Some(&bytes))?;
            renames.push((place, root.join(was), whole));
        }
    }
    for (path, [before, after]) in files.iter().filter(|(_, [before, after])| before != after) {
        if recased.iter().flatten().any(|recased| *recased == path) {
            continue;
        }
        let place = root.join(path);
        if place.is_symlink() || matches!(before, Some(Held::Link(_))) {
            continue;
        }
        let bytes = read_file_if_present(&place)?;
        let now = bytes.as_deref().map(|bytes| held(bytes).0);
        if now == *before {
            ended = false;
            continue;
        }
        begun = true;
        if now != *after && note.earlier.get(path) != Some(&now) {
            kept = true;
            continue;
        }
        match before {
            None => removals.push(place),
            Some(before) => writes.push((place, whole(path, before, bytes.as_deref())?)),
        }
    }
    let remove_folders = || {
        for folder in note.folders.iter().rev() {
            let _ = fs::remove_dir(root.join(folder));
        }
    };
    if !begun {
        remove_folders();
        entry.withdraw();
        return Ok(false);
    }
    if ended && !note.goes_on {
        if !note.undoes.is_empty() {
            entry.record.undid.clone_from(&note.undoes);
            entry.save()?;
            let mut entries = committed_entries(root)?;
            for id in &note.undoes {
                mark_undone(&mut entries, id, true)?;
            }
        }
        return Ok(false);
    }
    for (path, was, bytes) in renames {
        retry_denied(|| fs::rename(&path, &was))?;
        writes.push((was, bytes));
    }
    for (path, bytes) in &writes {
        write_bytes_if_changed(path, bytes)?;
    }
    for path in &removals {
        crate::system::files::set_path_readonly(path, false)?;
        reach(path, crate::system::files::remove_file)?;
    }
    remove_folders();
    if !kept {
        entry.withdraw();
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::project_dir;

    const FILES: [(&str, Option<&str>, Option<&str>); 3] = [
        ("src/ServerScriptService/Moved.luau", Some("moved"), None),
        ("src/ReplicatedStorage/New/Moved.luau", None, Some("moved")),
        ("src/ReplicatedStorage/User.luau", Some("old"), Some("new")),
    ];

    fn project(name: &str) -> Result<(PathBuf, impl Drop)> {
        let root = project_dir(name);
        let removed = root.clone();
        let cleanup = OnDrop::new(move || drop(fs::remove_dir_all(removed)));
        fs::create_dir_all(root.join(".renium"))?;
        fs::write(root.join(".renium/.gitignore"), "*")?;
        for (path, before, _) in FILES {
            put(&root.join(path), before)?;
        }
        Ok((root, cleanup))
    }

    fn put(path: &Path, text: Option<&str>) -> Result<()> {
        match text {
            Some(text) => {
                fs::create_dir_all(path.parent().unwrap())?;
                fs::write(path, text)?;
            }
            None if path.exists() => fs::remove_file(path)?,
            None => {}
        }
        Ok(())
    }

    /// Leaves the notes as the end of their process does, which removes none. A
    /// program that another test starts has the files open too until it runs, so
    /// closing them alone would not end the locks.
    fn stop(notes: impl IntoIterator<Item = Unfinished>) {
        for note in notes {
            note.file.unlock().unwrap();
        }
    }

    /// An edit of `FILES` that got to the first `written` of them.
    fn begun(root: &Path, written: usize) -> Result<Vec<Unfinished>> {
        let paths = FILES.map(|(path, before, after)| (root.join(path), before, after));
        let kept = keep_files(paths.iter().map(|(path, before, after)| {
            (
                path.as_path(),
                [before, after].map(|side| side.map(str::as_bytes)),
            )
        }))?;
        let folders = ["src/ReplicatedStorage/New"].map(|folder| root.join(folder));
        let notes = begin_writes(&kept, paths.len(), &folders)?;
        fs::create_dir_all(&folders[0])?;
        for (path, _, after) in &paths[..written] {
            put(path, *after)?;
        }
        Ok(notes)
    }

    fn holds(root: &Path, after: bool) -> bool {
        FILES.iter().all(|(path, before, wrote)| {
            let held = fs::read_to_string(root.join(path)).ok();
            held.as_deref() == if after { *wrote } else { *before }
        })
    }

    #[test]
    fn the_next_command_takes_back_an_edit_that_stopped_between_its_files() -> Result<()> {
        for written in 0..=FILES.len() {
            let (root, _cleanup) = project("unfinished-edit")?;
            let running = begun(&root, written)?;
            assert!(take_back_unfinished(&root)?.is_empty(), "it still runs");
            assert!(written < FILES.len() || holds(&root, true));
            stop(running);
            let named = take_back_unfinished(&root)?;
            assert_eq!(
                named.len(),
                usize::from((1..FILES.len()).contains(&written))
            );
            assert!(holds(&root, written == FILES.len()), "{written} written");
            assert_eq!(
                root.join("src/ReplicatedStorage/New").exists(),
                written == 3
            );
            assert_eq!(fs::read_dir(root.join(UNFINISHED))?.count(), 0);
            assert_eq!(committed_entries(&root)?.len(), usize::from(written == 3));
        }
        Ok(())
    }

    /// A virus scan of the note may keep Windows from removing it.
    #[cfg(windows)]
    #[test]
    fn a_finished_edit_whose_note_is_held_is_not_taken_back() -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ_AND_WRITE: u32 = 3;
        let (root, _cleanup) = project("unfinished-held")?;
        let notes = begun(&root, FILES.len())?;
        let mut look = File::options();
        look.read(true).share_mode(SHARE_READ_AND_WRITE);
        let held = (notes.iter().map(|note| look.open(&note.path))).collect::<io::Result<Vec<_>>>();
        let held = held?;
        assert!(!held.is_empty());
        end_writes(notes);
        // As the user has it from here on.
        let (path, before, _) = FILES[2];
        put(&root.join(path), before)?;
        assert!(take_back_unfinished(&root)?.is_empty());
        for (path, _, after) in &FILES[..2] {
            assert_eq!(fs::read_to_string(root.join(path)).ok().as_deref(), *after);
        }
        drop(held);
        assert!(take_back_unfinished(&root)?.is_empty());
        assert_eq!(fs::read_dir(root.join(UNFINISHED))?.count(), 0);
        Ok(())
    }

    #[test]
    fn what_was_written_since_an_edit_stopped_stays() -> Result<()> {
        let (root, _cleanup) = project("unfinished-since")?;
        stop(begun(&root, 2)?);
        let edited = root.join(FILES[1].0);
        fs::write(&edited, "moved, and edited")?;
        take_back_unfinished(&root)?;
        assert_eq!(fs::read_to_string(edited)?, "moved, and edited");
        assert_eq!(fs::read_to_string(root.join(FILES[0].0))?, "moved");
        Ok(())
    }

    #[test]
    fn an_undo_that_stopped_before_it_was_noted_is_not_done_twice() -> Result<()> {
        let (root, _cleanup) = project("unfinished-undo")?;
        begun(&root, 3)?.into_iter().for_each(Unfinished::done);
        let undone = entry_id(&committed_entries(&root)?[0].directory);
        let back = FILES.map(|(path, before, after)| (root.join(path), [after, before]));
        STEPS.set(Some(Steps {
            notes: Vec::new(),
            goes_on: false,
            undoes: vec![undone.clone()],
        }));
        let kept = keep_files(
            (back.iter())
                .map(|(path, sides)| (path.as_path(), sides.map(|side| side.map(str::as_bytes)))),
        )?;
        let notes = begin_writes(&kept, back.len(), &[])?;
        STEPS.take();
        for (path, [_, before]) in &back {
            put(path, *before)?;
        }
        stop(notes);
        assert!(take_back_unfinished(&root)?.is_empty());
        assert!(holds(&root, false));
        let entries = committed_entries(&root)?;
        let marked = entries
            .iter()
            .find(|entry| entry_id(&entry.directory) == undone);
        assert!(marked.unwrap().record.undone);
        Ok(())
    }

    /// What a note names is moved and deleted, so one that came with a
    /// downloaded project counts for nothing, wherever it points.
    #[test]
    fn a_note_that_this_renium_did_not_write_here_moves_and_deletes_nothing() -> Result<()> {
        let (root, _cleanup) = project("unfinished-foreign")?;
        let (elsewhere, _cleanup_elsewhere) = project("unfinished-elsewhere")?;
        let (mine, _cleanup_mine) = project("unfinished-mine")?;
        let taken = mine.join(FILES[2].0);
        let folder = mine.join("folder");
        put(&folder.join("other.txt"), Some("kept"))?;
        let swaps = || {
            let moved = [(PathBuf::from("other.txt"), taken.clone())];
            Swaps::of(&folder, [&root, &folder], moved.into_iter())
        };
        let note = rmp_serde::to_vec_named(&Note::Swaps(swaps()))?;
        let notes = root.join(UNFINISHED);
        fs::create_dir_all(&notes)?;
        // Signed by another key, signed for another folder, not signed.
        let foreign = <ed25519_dalek::SigningKey as From<[u8; 32]>>::from([7; 32]);
        let foreign = ed25519_dalek::Signer::sign(&foreign, &note).to_bytes();
        fs::write(notes.join("a.0"), [foreign.as_slice(), &note].concat())?;
        let own = begin_swaps(&elsewhere, swaps())?.unwrap();
        let path = own.path.clone();
        stop([own]);
        fs::rename(path, notes.join("b.0"))?;
        fs::write(notes.join("c.0"), &note)?;
        assert!(take_back_unfinished(&root)?.is_empty());
        crate::system::files::wait_for_discards();
        assert_eq!(fs::read_to_string(&taken)?, "old");
        assert_eq!(fs::read_to_string(folder.join("other.txt"))?, "kept");
        // Where it was written it does count.
        let own = begin_swaps(&mine, swaps())?.unwrap();
        stop([own]);
        assert_eq!(take_back_unfinished(&mine)?.len(), 1);
        assert_eq!(fs::read_to_string(&taken)?, "kept");
        assert!(!folder.exists());
        Ok(())
    }

    #[test]
    fn the_next_command_puts_back_what_a_stopped_pull_moved_aside() -> Result<()> {
        let stops = [(0, false), (1, false), (2, false), (2, true)].map(|stop| (stop, false));
        for ((swapped, edited), linked) in stops.into_iter().chain([((2, false), true)]) {
            let (root, _cleanup) = project("unfinished-pull")?;
            let container = root.join(".renium/export-1-1-0");
            let [staged, backups] = ["project", "previous"].map(|name| container.join(name));
            for (path, _, after) in &FILES[1..] {
                put(&staged.join(path), *after)?;
            }
            let paths = [FILES[2].0, FILES[1].0].map(PathBuf::from);
            let swaps = paths.iter().map(|path| (path.clone(), root.join(path)));
            let swaps = Swaps::of(&container, [&staged, &backups], swaps);
            let running = begin_swaps(&root, swaps)?.unwrap();
            assert!(take_back_unfinished(&root)?.is_empty(), "it still runs");
            for path in &paths[..swapped] {
                if root.join(path).exists() {
                    fs::create_dir_all(backups.join(path).parent().unwrap())?;
                    fs::rename(root.join(path), backups.join(path))?;
                }
                fs::create_dir_all(root.join(path).parent().unwrap())?;
                fs::rename(staged.join(path), root.join(path))?;
            }
            if linked {
                fs::hard_link(root.join(&paths[1]), staged.join(&paths[1]))?;
            }
            if edited {
                std::thread::sleep(std::time::Duration::from_millis(20));
                fs::write(root.join(&paths[0]), "mine")?;
            }
            stop([running]);
            assert_eq!(take_back_unfinished(&root)?.len(), usize::from(swapped > 0));
            let user = fs::read_to_string(root.join(&paths[0]))?;
            assert_eq!(user, if edited { "mine" } else { "old" });
            assert!(!root.join(&paths[1]).exists());
            assert_eq!(fs::read_dir(root.join(UNFINISHED))?.count(), 0);
            // What a newer edit replaces is kept where it was.
            crate::system::files::wait_for_discards();
            assert_eq!(container.exists(), edited);
        }
        Ok(())
    }

    /// On a disk that ignores letter case both names of such a rename are one file.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_rename_in_letter_case_that_stopped_is_taken_back() -> Result<()> {
        const OTHER: &str = "src/ServerStorage/User.luau";
        for after in ["one", "two"] {
            for (written, since) in (0..=3).map(|at| (at, None)).chain([(2, Some("mine"))]) {
                let what = format!("{after}, {written} written, since {since:?}");
                let (root, _cleanup) = project("unfinished-case")?;
                let folder = root.join("src/ReplicatedStorage");
                let (was, now) = (folder.join("Door.luau"), folder.join("door.luau"));
                put(&was, Some("one"))?;
                put(&root.join(OTHER), Some("old"))?;
                let other = root.join(OTHER);
                let sides = [
                    (&was, [Some("one"), None]),
                    (&now, [None, Some(after)]),
                    (&other, [Some("old"), Some("new")]),
                ];
                let sides = sides.iter().map(|(path, sides)| {
                    (path.as_path(), sides.map(|side| side.map(str::as_bytes)))
                });
                let notes = begin_writes(&keep_files(sides)?, 2, &[])?;
                if written > 0 {
                    fs::rename(&was, &now)?;
                }
                if written > 1 {
                    fs::write(&now, since.unwrap_or(after))?;
                }
                if written > 2 {
                    fs::write(&other, "new")?;
                }
                stop(notes);
                let named = take_back_unfinished(&root)?;
                assert_eq!(
                    named.len(),
                    usize::from((1..3).contains(&written)),
                    "{what}"
                );
                let names = fs::read_dir(&folder)?.map(|entry| Ok(entry?.file_name()));
                let names = names.collect::<io::Result<Vec<_>>>()?;
                let (name, text) = match (written, since) {
                    (3, _) => ("door.luau", after),
                    (_, Some(since)) => ("door.luau", since),
                    _ => ("Door.luau", "one"),
                };
                assert!(names.contains(&name.into()), "{what}: {names:?}");
                assert_eq!(fs::read_to_string(&was)?, text, "{what}");
                let stands = if written == 3 { "new" } else { "old" };
                assert_eq!(fs::read_to_string(&other)?, stands, "{what}");
            }
        }
        Ok(())
    }
}
