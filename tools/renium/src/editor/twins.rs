//! The files of instances that share a name and a folder where Rojo reads the
//! project too: `Shop.luau`, `Shop.server.luau` and the folder `Shop` are an
//! instance each there.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ahash::{AHashMap, AHashSet};

use super::paths::{
    SourceContext, default_script_extension, infer_source_script, run_context_name, script_suffix,
    source_context,
};
use super::sync::is_lua_source_class;
use crate::project::config::{ProjectScriptNaming, ScriptExtensionPolicy, cached_script_naming};
use crate::settings::bytecode::SettingsBytecode;
use crate::settings::tree::{child_stems, editor_child_stems, settings_children_by_parent};
use crate::system::files::{normalized_child_stem_key, path_key, sanitize_name, unique_child_stem};

/// What tells the file of an instance from those of others of its name.
#[derive(Clone, Copy)]
pub(crate) struct Sibling<'a> {
    pub(crate) class: &'a str,
    /// None where the row does not say it.
    pub(crate) context: Option<SourceContext>,
    pub(crate) has_children: bool,
    /// Whether a script is below it.
    pub(crate) holds_scripts: bool,
}

impl<'a> Sibling<'a> {
    /// The instance at `row`, with whether it holds scripts where that is
    /// `asked` for, too.
    pub(crate) fn of(
        document: &'a SettingsBytecode,
        row: usize,
        children: &[Vec<usize>],
        context: Option<&str>,
        asked: bool,
    ) -> Self {
        let instance = &document.instances[row];
        let held = instance.properties.get("RunContext");
        let context = held.and_then(run_context_name).or(context);
        let below = |row: usize| children.get(row).map_or(&[][..], Vec::as_slice);
        let mut left = match asked {
            true => below(row).to_vec(),
            false => Vec::new(),
        };
        let mut holds_scripts = false;
        while let Some(row) = left.pop().filter(|_| !holds_scripts) {
            holds_scripts = is_lua_source_class(&document.instances[row].class_name);
            left.extend(below(row));
        }
        Self {
            class: &instance.class_name,
            context: context.map(|name| source_context(Some(name))),
            has_children: !below(row).is_empty(),
            holds_scripts,
        }
    }

    fn is_script(&self) -> bool {
        is_lua_source_class(self.class)
    }

    /// Whether it needs no folder.
    pub(crate) fn stands_alone(&self) -> bool {
        self.is_script() && !self.has_children
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Form {
    /// `Name.luau`
    Alone,
    /// `Name/init.luau`
    InFolder,
    /// The folder `Name` without a script of its own.
    Folder,
}

/// A file or folder that is an instance.
pub(crate) struct Standing {
    pub(crate) form: Form,
    pub(crate) class: String,
    pub(crate) context: SourceContext,
}

/// How far `file` is from being that of the instance, and whether it is one
/// that this has yet to take on, with another class or place than it had.
fn distance(row: &Sibling, file: &Standing, beside_folder: bool) -> Option<(u8, bool)> {
    let same_class = row.class == file.class;
    let same = same_class && (row.class != "Script" || row.context == Some(file.context));
    // The metadata of a script may give its context, not the name of its file.
    let near = same_class && (row.context.is_none() || file.context == SourceContext::Other);
    let off = match (same, near) {
        (true, _) => 0,
        (_, true) if row.context.is_none() && file.context == SourceContext::Other => 0,
        (_, true) => 1,
        _ => 2,
    };
    match (file.form, row.is_script()) {
        (Form::Alone, true) if !row.has_children => match off {
            2 => Some((6 + u8::from(!same_class), true)),
            _ => Some((off, false)),
        },
        (Form::Alone, true) if !beside_folder || !row.holds_scripts => {
            Some((8 + u8::from(!same_class), true))
        }
        (Form::InFolder, true) if row.has_children => match off {
            2 => Some((4, true)),
            _ => Some((off, false)),
        },
        (Form::InFolder, true) => match off {
            2 => Some((7, true)),
            _ => Some((5, false)),
        },
        (Form::InFolder, false) if row.holds_scripts => Some((3, true)),
        (Form::InFolder, false) if row.class == "Folder" => Some((9, true)),
        (Form::Folder, false) if row.holds_scripts => Some((0, false)),
        (Form::Folder, false) if row.has_children => Some((1, false)),
        (Form::Folder, false) => Some((5, false)),
        (Form::Folder, true) => Some((if row.holds_scripts { 4 } else { 9 }, true)),
        _ => None,
    }
}

/// Which of `rows`, all of one name, each of the `files` of that name is, the
/// closest first. `takes_on` where one may be the new file of a row that lost
/// its own.
pub(crate) fn pair(rows: &[Sibling], files: &[Standing], takes_on: bool) -> Vec<Option<usize>> {
    let mut found = vec![None; files.len()];
    let beside_folder = files.iter().any(|file| file.form != Form::Alone);
    // A script leaves its folder to an instance that needs one.
    let is_wanted = rows.iter().any(|row| !row.is_script() && row.holds_scripts);
    let mut pairs = Vec::new();
    for (at, row) in rows.iter().enumerate() {
        for (file_at, file) in files.iter().enumerate() {
            if let Some((far, is_new)) = distance(row, file, beside_folder)
                && (takes_on || !(is_new || is_wanted && far == 5 && row.is_script()))
            {
                pairs.push((far, at, file_at));
            }
        }
    }
    pairs.sort_unstable();
    let mut taken = vec![false; rows.len()];
    for (_, row, file) in pairs {
        if !taken[row] && found[file].is_none() {
            taken[row] = true;
            found[file] = Some(row);
        }
    }
    // Of scripts alike the first is that of the folder, as Rojo builds it.
    if let Some(folder) = files.iter().position(|file| file.form == Form::InFolder)
        && let Some(own) = found[folder]
    {
        let kind = |row: usize| {
            let row = &rows[row];
            (row.class, row.context, row.stands_alone())
        };
        let is_before = |file: &usize| {
            files[*file].form == Form::Alone
                && found[*file].is_some_and(|row| row < own && kind(row) == kind(own))
        };
        let mut before = (0..files.len()).filter(is_before).collect::<Vec<_>>();
        before.sort_by_key(|file| std::cmp::Reverse(found[*file]));
        for file in before {
            found.swap(folder, file);
        }
    }
    found
}

/// What says which files and folders there are.
#[derive(Clone, Copy)]
pub(crate) struct Disk<'a> {
    pub(crate) is_file: &'a dyn Fn(&Path) -> bool,
    pub(crate) is_dir: &'a dyn Fn(&Path) -> bool,
}

fn extensions(naming: &ProjectScriptNaming) -> &'static [&'static str] {
    match naming.extension {
        ScriptExtensionPolicy::Lua => &["lua"],
        ScriptExtensionPolicy::Luau => &["luau"],
        ScriptExtensionPolicy::Preserve => &["luau", "lua"],
    }
}

/// The files that a script beside `folder` with its name may have, each with its class.
pub(crate) fn scripts_named(
    naming: &ProjectScriptNaming,
    folder: &Path,
) -> impl Iterator<Item = (PathBuf, String)> {
    let stem = folder.file_name().and_then(OsStr::to_str);
    let files = script_files(naming, stem.unwrap_or_default()).into_iter();
    let alone = files.filter(|(_, standing)| standing.form == Form::Alone);
    alone.map(|(file, standing)| (folder.with_file_name(file), standing.class))
}

/// The files that the script of `file` may have under its name.
pub(crate) fn files_of_name(file: &Path) -> Option<Vec<PathBuf>> {
    let folder = file.parent()?;
    let naming = cached_script_naming(folder);
    let (_, name, _) = infer_source_script(file.file_name()?.to_str()?, &naming)?;
    let (folder, stem) = match &name {
        Some(name) => (folder, name.as_str()),
        None => (folder.parent()?, folder.file_name()?.to_str()?),
    };
    let files = script_files(&naming, stem).into_iter();
    Some(files.map(|(place, _)| folder.join(place)).collect())
}

/// The files a script called `stem` may have, from the folder it is in, each
/// with what it says of the script.
fn script_files(naming: &ProjectScriptNaming, stem: &str) -> Vec<(PathBuf, Standing)> {
    let suffixes = [
        &naming.module_suffix,
        &naming.server_suffix,
        &naming.client_suffix,
        &naming.client_run_context_suffix,
        &naming.plugin_suffix,
    ];
    let mut seen = HashSet::new();
    let suffixes = suffixes.into_iter().filter(|suffix| seen.insert(*suffix));
    let of_suffix = |suffix: &String| {
        let endings = extensions(naming).iter();
        let endings = endings.map(|extension| format!("{suffix}.{extension}"));
        endings.collect::<Vec<_>>()
    };
    let endings = suffixes.map(of_suffix).collect::<Vec<_>>();
    // `Shop.luau` goes before `Shop.lua`, as `luau_first` has it.
    let alone = endings.iter().rev().flatten();
    let alone = alone.map(|ending| (Form::Alone, ending));
    let in_folder = endings.iter().flatten();
    let in_folder = in_folder.map(|ending| (Form::InFolder, ending));
    let mut files = Vec::new();
    for (form, ending) in alone.chain(in_folder) {
        let name = match form {
            Form::Alone => format!("{stem}{ending}"),
            _ => format!("init{ending}"),
        };
        let Some((class, told, context)) = infer_source_script(&name, naming) else {
            continue;
        };
        // `Shop.server.luau` is the script `Shop`, not the module
        // `Shop.server`.
        let is_own = match form {
            Form::Alone => told.as_deref() == Some(stem),
            _ => told.is_none(),
        };
        if is_own {
            let place = match form {
                Form::Alone => PathBuf::from(name),
                _ => Path::new(stem).join(name),
            };
            let file = Standing {
                form,
                class: class.to_string(),
                context: source_context(context),
            };
            files.push((place, file));
        }
    }
    files
}

/// Puts `Shop.luau` before `Shop.lua` in `files`, which are in the order of
/// their names. Of two scripts alike the first has the first file (`pair`), and
/// one of which there was no other yet has `Shop.luau`.
pub(crate) fn luau_first<T>(files: &mut [T], place: impl Fn(&T) -> &Path) {
    for at in 1..files.len() {
        let (one, other) = (place(&files[at - 1]), place(&files[at]));
        let is = |file: &Path, extension| file.extension().is_some_and(|own| own == extension);
        if is(one, "lua") && is(other, "luau") && one.with_extension("luau") == other {
            files.swap(at - 1, at);
        }
    }
}

/// Which of the `init` files of a folder is its script: the first of them.
pub(crate) fn init_order(naming: &ProjectScriptNaming, file: &Path) -> Option<usize> {
    let files = script_files(naming, "");
    files.iter().position(|(place, standing)| {
        standing.form == Form::InFolder && place.file_name() == file.file_name()
    })
}

/// The files that can be the script of the folder of `file`, itself one of them,
/// the first first, and which it is; none but where each file of one name is an
/// instance.
pub(crate) fn init_files(file: &Path) -> (Vec<PathBuf>, usize) {
    let name = file.file_name().and_then(|name| name.to_str());
    if !name.is_some_and(|name| name.starts_with("init.")) {
        return (Vec::new(), 0);
    }
    let naming = cached_script_naming(file.parent().unwrap_or(file));
    if !naming.apart {
        return (Vec::new(), 0);
    }
    let files = script_files(&naming, "").into_iter();
    let files = files.filter(|(_, standing)| standing.form == Form::InFolder);
    let files = files.filter_map(|(place, _)| Some(file.with_file_name(place.file_name()?)));
    let files = files.collect::<Vec<_>>();
    match files.iter().position(|other| other == file) {
        Some(own) => (files, own),
        None => (Vec::new(), 0),
    }
}

/// Whether `file` is an `init` file that Rojo leaves out for another one.
pub(crate) fn is_unread(file: &Path) -> bool {
    let (files, own) = init_files(file);
    files[..own].iter().any(|file| file.is_file())
}

/// The class of the script that `folder` has by an `init` file.
pub(crate) fn script_of_folder(folder: &Path) -> Option<String> {
    let naming = cached_script_naming(folder);
    let mut files = script_files(&naming, "").into_iter();
    let own = files.find(|(place, standing)| {
        standing.form == Form::InFolder
            && place
                .file_name()
                .is_some_and(|name| folder.join(name).is_file())
    });
    own.map(|(_, standing)| standing.class)
}

/// The files and the folder in `folder` that are instances called `stem`, each
/// with its place there.
fn standing(
    naming: &ProjectScriptNaming,
    folder: &Path,
    stem: &str,
    disk: Disk,
) -> (Vec<PathBuf>, Vec<Standing>) {
    let there = script_files(naming, stem).into_iter();
    let there = there.filter(|(place, _)| (disk.is_file)(&folder.join(place)));
    let (mut places, mut files) = (Vec::new(), Vec::new());
    let mut own = false;
    for (place, file) in there {
        // A folder is one instance, whatever else it holds that is named so.
        if file.form == Form::InFolder && std::mem::replace(&mut own, true) {
            continue;
        }
        places.push(place);
        files.push(file);
    }
    if !own && (disk.is_dir)(&folder.join(stem)) {
        places.push(PathBuf::from(stem));
        files.push(Standing {
            form: Form::Folder,
            class: "Folder".to_string(),
            context: SourceContext::Other,
        });
    }
    (places, files)
}

fn own_ending(naming: &ProjectScriptNaming, row: &Sibling, extension: &str) -> Option<String> {
    let suffix = script_suffix(naming, row.class, row.context.unwrap_or_default())?;
    Some(format!("{suffix}.{extension}"))
}

/// Whether the files of the instance stand under `stem`, the name with a number
/// that tells it from others where each has its own.
fn stands_numbered(
    naming: &ProjectScriptNaming,
    folder: &Path,
    stem: &str,
    row: &Sibling,
    disk: Disk,
) -> bool {
    if !row.is_script() {
        return (disk.is_dir)(&folder.join(stem));
    }
    extensions(naming).iter().any(|extension| {
        let Some(ending) = own_ending(naming, row, extension) else {
            return false;
        };
        let in_folder = folder.join(stem).join(format!("init{ending}"));
        !row.has_children && (disk.is_file)(&folder.join(format!("{stem}{ending}")))
            || (disk.is_file)(&in_folder)
    })
}

/// The file of a script called `stem`, from the folder it is in.
pub(crate) fn script_place(
    naming: &ProjectScriptNaming,
    stem: &str,
    ending: &str,
    has_children: bool,
) -> PathBuf {
    let alone = format!("{stem}{ending}");
    let told = infer_source_script(&alone, naming).and_then(|(_, name, _)| name);
    match has_children || told.as_deref() != Some(stem) {
        true => Path::new(stem).join(format!("init{ending}")),
        false => PathBuf::from(alone),
    }
}

/// Where an instance has its files.
pub(crate) struct Named {
    /// The name of the folder of what is below it.
    pub(crate) stem: String,
    /// The file of a script, from the folder it is in.
    pub(crate) file: Option<PathBuf>,
}

/// Where those of the instances in `folder` have their files that share a name
/// or have one that a file cannot tell, by their number among `names`: the name
/// of each and the stem that a number tells from the others.
pub(crate) fn name_apart<'a>(
    naming: &ProjectScriptNaming,
    folder: &Path,
    names: &[(&str, &str)],
    sibling: impl Fn(usize) -> Sibling<'a>,
    disk: Disk,
) -> HashMap<usize, Named> {
    let mut groups = HashMap::<String, Vec<usize>>::new();
    for (at, (name, _)) in names.iter().enumerate() {
        let key = normalized_child_stem_key(&sanitize_name(name));
        groups.entry(key).or_default().push(at);
    }
    let mut named = HashMap::new();
    for group in groups.values() {
        let base = sanitize_name(names[group[0]].0);
        if group.len() == 1 && names[group[0]].1 == base && !base.contains('.') {
            continue;
        }
        let rows = group.iter().map(|at| (*at, sibling(*at)));
        let rows = rows.filter(|(at, row)| {
            let stem = names[*at].1;
            normalized_child_stem_key(stem) == normalized_child_stem_key(&base)
                || groups.contains_key(&normalized_child_stem_key(stem))
                || !stands_numbered(naming, folder, stem, row, disk)
        });
        let (at, rows): (Vec<_>, Vec<_>) = rows.unzip();
        let (places, files) = standing(naming, folder, &base, disk);
        let mut claimed = HashSet::new();
        let mut own = vec![None; rows.len()];
        for ((row, place), file) in pair(&rows, &files, false).iter().zip(places).zip(&files) {
            if let Some(row) = row {
                if file.form != Form::Alone {
                    claimed.insert(None);
                }
                claimed.insert(Some(path_key(&place)));
                own[*row] = Some(place);
            }
        }
        for ((at, row), own) in at.into_iter().zip(&rows).zip(own) {
            let stem = sanitize_name(names[at].0);
            let file = match own {
                Some(place) => row.is_script().then_some(place),
                None if !row.is_script() => {
                    if row.holds_scripts && !claimed.insert(None) {
                        continue;
                    }
                    None
                }
                None => {
                    let ending =
                        own_ending(naming, row, default_script_extension(naming.extension));
                    let Some(ending) = ending else {
                        continue;
                    };
                    // The module `Shop.server` needs a folder to be told.
                    let place = script_place(naming, &stem, &ending, row.has_children);
                    let is_free = !place.starts_with(&stem) || claimed.insert(None);
                    if !is_free || !claimed.insert(Some(path_key(&place))) {
                        continue;
                    }
                    Some(place)
                }
            };
            named.insert(at, Named { stem, file });
        }
    }
    named
}

/// The children of an instance whose folder is `folder`, by their names and
/// classes, each with where it has its files; `names` is asked for how files
/// are named once two of them share a name.
pub(crate) fn name_children<'a>(
    folder: &Path,
    children: impl Iterator<Item = (&'a str, &'a str)>,
    names: impl FnOnce() -> Arc<ProjectScriptNaming>,
    sibling: impl Fn(usize) -> Sibling<'a>,
    disk: Disk,
) -> Vec<Named> {
    let mut used = AHashSet::new();
    let mut next = AHashMap::new();
    let mut stems = Vec::new();
    let mut has_dots = false;
    for (name, class) in children {
        let stem = unique_child_stem(name, class, &mut used, &mut next);
        has_dots |= stem.contains('.') && is_lua_source_class(class);
        stems.push((name, stem));
    }
    let mut apart = HashMap::new();
    if !next.is_empty() || has_dots {
        let naming = names();
        if naming.apart {
            let names = stems.iter().map(|(name, stem)| (*name, stem.as_str()));
            apart = name_apart(&naming, folder, &names.collect::<Vec<_>>(), sibling, disk);
        }
    }
    let stems = stems.into_iter().enumerate();
    let named = stems.map(|(at, (_, stem))| {
        let own = apart.remove(&at);
        own.unwrap_or(Named { stem, file: None })
    });
    named.collect()
}

/// The children of an instance whose folder is `folder`, each with its stem,
/// its number among those of its name, and the file `name_apart` gives it.
pub(crate) fn child_files(
    document: &SettingsBytecode,
    child_indices: &[usize],
    naming: &ProjectScriptNaming,
    folder: &Path,
    children: &Children,
    is_file: &dyn Fn(&Path) -> bool,
) -> Vec<(usize, String, usize, Option<PathBuf>)> {
    let (stems, share_names) = child_stems(document, child_indices);
    let mut named = HashMap::new();
    // The folder of a package has the dots of its version.
    let is_script = |row: usize| is_lua_source_class(&document.instances[row].class_name);
    let has_dots = || (stems.iter()).any(|(row, stem, _)| stem.contains('.') && is_script(*row));
    if naming.apart && (share_names || has_dots()) {
        let names = (stems.iter())
            .map(|(row, stem, _)| (document.instances[*row].name.as_str(), stem.as_str()))
            .collect::<Vec<_>>();
        let children = children.of(document);
        let sibling = |at: usize| Sibling::of(document, stems[at].0, children, None, true);
        let disk = Disk {
            is_file,
            is_dir: &|path| path.is_dir(),
        };
        named = name_apart(naming, folder, &names, sibling, disk);
    }
    let stems = stems.into_iter().enumerate();
    let files = stems.map(|(at, (row, stem, ordinal))| match named.remove(&at) {
        Some(named) => (row, named.stem, ordinal, named.file),
        None => (row, stem, ordinal, None),
    });
    files.collect()
}

/// The rows of a store below one.
#[derive(Default)]
pub(crate) struct Namesakes {
    /// Those that share a name, each with its stem.
    named: AHashMap<String, Vec<(usize, String)>>,
    /// Those whose stem is not their name, by it.
    pub(crate) numbered: AHashMap<String, Vec<usize>>,
}

impl Namesakes {
    /// Those with the name that `key` is the key of.
    pub(crate) fn named(&self, key: &str) -> &[(usize, String)] {
        self.named.get(key).map_or(&[], Vec::as_slice)
    }
}

pub(crate) fn namesakes_of(document: &SettingsBytecode, children: &[usize]) -> Namesakes {
    let mut namesakes = Namesakes::default();
    for (row, stem, _) in editor_child_stems(document, children) {
        add_namesake(&mut namesakes, document, row, &stem);
    }
    namesakes
}

pub(crate) fn add_namesake(
    namesakes: &mut Namesakes,
    document: &SettingsBytecode,
    row: usize,
    stem: &str,
) {
    let name = normalized_child_stem_key(&sanitize_name(&document.instances[row].name));
    let key = normalized_child_stem_key(stem);
    if key != name {
        namesakes.numbered.entry(key).or_default().push(row);
    }
    let rows = namesakes.named.entry(name).or_default();
    rows.push((row, stem.to_string()));
}

/// What is asked for of a folder: the instance of a folder there, or that of a
/// script file.
#[derive(Clone, Copy)]
pub(crate) enum Asked<'a> {
    Folder,
    /// The name of the class, its context and whether the file is an `init`.
    Script(&'a str, Option<&'a str>, bool),
}

/// The instance called `stem` in `folder` that has what is `asked` for, which
/// is or is on the way to `file`, whether it still stands or not. `numbered` is
/// the one that has this stem by its number, if any.
pub(crate) fn row_of<'a>(
    naming: &ProjectScriptNaming,
    (folder, stem, file): (&Path, &str, &Path),
    asked: Asked,
    (namesakes, numbered): (&Namesakes, Option<usize>),
    sibling: &dyn Fn(usize, bool) -> Sibling<'a>,
    is_file: &dyn Fn(&Path) -> bool,
) -> Option<usize> {
    let is_file = |path: &Path| path == file || is_file(path);
    let is_dir = |path: &Path| file.starts_with(path) || path.is_dir();
    let disk = Disk {
        is_file: &is_file,
        is_dir: &is_dir,
    };
    let key = normalized_child_stem_key(stem);
    let is_numbered = |(row, own): &(usize, String)| {
        let own_key = normalized_child_stem_key(own);
        namesakes.named(&own_key).is_empty()
            && stands_numbered(naming, folder, own, &sibling(*row, false), disk)
    };
    let named = namesakes.named(&key);
    let rows = match named {
        [(row, own)] if normalized_child_stem_key(own) == key => vec![*row],
        _ => (named.iter())
            .filter(|named| normalized_child_stem_key(&named.1) == key || !is_numbered(named))
            .map(|(row, _)| *row)
            .collect::<Vec<_>>(),
    };
    if let [row] = rows[..] {
        let own = sibling(row, false);
        let is_own = match asked {
            Asked::Folder => {
                !own.is_script()
                    || has_file_of(naming, &folder.join(stem), "init", &own, &is_file)
                        && (own.has_children || !has_file_of(naming, folder, stem, &own, &is_file))
            }
            Asked::Script(class, context, is_init) => {
                own.class == class
                    && own.has_children == is_init
                    && (context.is_none()
                        || own.context.unwrap_or_default() == source_context(context))
                    && (is_init
                        || file
                            .extension()
                            .is_some_and(|extension| extension == "luau"))
            }
        };
        if is_own {
            return Some(row);
        }
    }
    let found = (!rows.is_empty()).then(|| {
        let siblings = rows
            .iter()
            .map(|row| sibling(*row, true))
            .collect::<Vec<_>>();
        let (places, files) = standing(naming, folder, stem, disk);
        let place = file.strip_prefix(folder).ok().map(path_key);
        let is_asked = |(place_of, file): (&PathBuf, &Standing)| match asked {
            Asked::Folder => file.form != Form::Alone,
            Asked::Script(..) => Some(path_key(place_of)) == place,
        };
        let at = places.iter().zip(&files).position(is_asked)?;
        Some(rows[pair(&siblings, &files, true)[at]?])
    });
    found.flatten().or_else(|| {
        let row = numbered?;
        let own = sibling(row, false);
        let is_kind = match asked {
            Asked::Folder => !own.is_script() || own.has_children,
            Asked::Script(class, ..) => own.class == class,
        };
        let is_other = !rows.contains(&row) && !named.iter().any(|(named, _)| *named == row);
        (is_kind && is_other && stands_numbered(naming, folder, stem, &own, disk)).then_some(row)
    })
}

/// The file that the instance at `row` goes on with where `file`, which called
/// it `stem` in `folder`, is gone.
pub(crate) fn heir_of<'a>(
    naming: &ProjectScriptNaming,
    (folder, stem, file): (&Path, &str, &Path),
    row: usize,
    namesakes: &Namesakes,
    sibling: &dyn Fn(usize, bool) -> Sibling<'a>,
    is_file: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let is_file = |path: &Path| path != file && is_file(path);
    let disk = Disk {
        is_file: &is_file,
        is_dir: &|path| path.is_dir(),
    };
    let (places, files) = standing(naming, folder, stem, disk);
    if files.iter().all(|file| file.form == Form::Folder) {
        return None;
    }
    let rows = namesakes.named(&normalized_child_stem_key(stem));
    let own = rows.iter().position(|(named, _)| *named == row)?;
    let siblings = rows.iter().map(|(row, _)| sibling(*row, true));
    let found = pair(&siblings.collect::<Vec<_>>(), &files, true);
    let at = found.iter().position(|row| *row == Some(own))?;
    (files[at].form != Form::Folder).then(|| folder.join(&places[at]))
}

/// Whether `folder` has a file called `stem` of the kind of the script `row`.
fn has_file_of(
    naming: &ProjectScriptNaming,
    folder: &Path,
    stem: &str,
    row: &Sibling,
    is_file: &dyn Fn(&Path) -> bool,
) -> bool {
    extensions(naming).iter().any(|extension| {
        own_ending(naming, row, extension)
            .is_some_and(|ending| is_file(&folder.join(format!("{stem}{ending}"))))
    })
}

/// The children of all rows of a document, read once they are asked for.
#[derive(Default)]
pub(crate) struct Children(OnceCell<Vec<Vec<usize>>>);

impl Children {
    pub(crate) fn of(&self, document: &SettingsBytecode) -> &[Vec<usize>] {
        self.0.get_or_init(|| settings_children_by_parent(document))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each instance with the file it has: a class, `/` where it has children
    /// and `*` where scripts are among these. One without a file of its name
    /// gets a free one, or a number.
    #[test]
    fn a_luau_file_goes_before_a_lua_file_of_its_name() {
        let mut files = ["T.client.lua", "T.client.luau", "T.lua", "T.luau", "Ts.lua"];
        luau_first(&mut files, |file| Path::new(file));
        let wanted = ["T.client.luau", "T.client.lua", "T.luau", "T.lua", "Ts.lua"];
        assert_eq!(files, wanted);
    }

    #[test]
    fn instances_of_one_name_find_their_files() {
        type Case<'a> = (&'a [(&'a str, &'a str)], &'a [&'a str]);
        let cases: [Case; 10] = [
            (
                &[
                    ("Script", "T.server.luau"),
                    ("ModuleScript*", "T/init.luau"),
                ],
                &["T/init.luau", "T.server.luau", "T/In.luau"],
            ),
            (
                &[("Folder*", ""), ("ModuleScript", "T.luau")],
                &["T.luau", "T/In.luau"],
            ),
            (
                &[("ModuleScript", "T.luau"), ("ModuleScript", "T.lua")],
                &["T.luau", "T.lua"],
            ),
            (
                &[("ModuleScript/", "T/init.luau"), ("StringValue", "")],
                &["T/init.lua", "T/init.luau"],
            ),
            (
                &[
                    ("ModuleScript", "T/init.luau"),
                    ("LocalScript", "T.client.lua"),
                ],
                &["T/init.luau", "T.client.lua"],
            ),
            // Rojo builds the script of the folder first.
            (
                &[("ModuleScript", "T/init.luau"), ("ModuleScript", "T.luau")],
                &["T.luau", "T/init.luau"],
            ),
            (
                &[
                    ("ModuleScript", "T/init.luau"),
                    ("LocalScript", "T.client.luau"),
                    ("ModuleScript", "T.luau"),
                ],
                &["T.client.luau", "T.luau", "T/init.luau"],
            ),
            // Studio alone has these yet.
            (
                &[("ModuleScript", "T.luau"), ("Script", "T.server.luau")],
                &[],
            ),
            (&[("ModuleScript", "T.luau"), ("ModuleScript", "T_2")], &[]),
            (
                &[("Script*", "T/init.server.luau"), ("Folder*", "T_2")],
                &[],
            ),
        ];
        let naming = Arc::new(ProjectScriptNaming {
            apart: true,
            ..Default::default()
        });
        let folder = Path::new("twins");
        for (rows, files) in cases {
            let is_there = |path: &Path| files.iter().any(|file| folder.join(file) == path);
            let is_dir = |path: &Path| {
                let mut files = files.iter().map(|file| folder.join(file));
                files.any(|file| file != path && file.starts_with(path))
            };
            let class = |at: usize| rows[at].0.trim_end_matches(['/', '*']);
            let sibling = |at: usize| Sibling {
                class: class(at),
                context: None,
                has_children: rows[at].0 != class(at),
                holds_scripts: rows[at].0.ends_with('*'),
            };
            let disk = Disk {
                is_file: &is_there,
                is_dir: &is_dir,
            };
            let children = (0..rows.len()).map(|at| ("T", class(at)));
            let named = name_children(folder, children, || naming.clone(), sibling, disk);
            let found = named.iter().map(|named| match &named.file {
                Some(file) => file.to_string_lossy().replace('\\', "/"),
                None if named.stem == "T" => String::new(),
                None => named.stem.clone(),
            });
            let wanted = rows.iter().map(|(_, file)| *file).collect::<Vec<_>>();
            assert_eq!(found.collect::<Vec<_>>(), wanted, "{rows:?} {files:?}");
        }
    }
}
