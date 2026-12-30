use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use clap::Args;
use rayon::prelude::*;
use serde_json::{Value, json};

use super::rehearse::{self, Manner, answer_argument};
use crate::app::mcp::checks::quoted;
use crate::app::output::{ReportedFailure, print_json_output};
use crate::automation::luau_names::{Globals, globals};
use crate::automation::luau_types::{Analysis, Comparison, LastCommit};
use crate::automation::requires::{astray_sources, note_astray};
use crate::project::config::{self, LoadedProject};
use crate::studio::automation::trial::{Changed, changed_by};
use crate::studio::automation::validate_luau_syntax;
use crate::system::files::canonical_path;
use crate::system::listing::{Kind, is_folder};
use crate::system::tools::{ONLY_REPOSITORIES, child_command};

#[derive(Args)]
pub(crate) struct CheckArgs {
    /// Script files, folders, scripts' unique names (HonkHandler) or instance paths (ReplicatedStorage.Shared) to parse (- reads stdin); with no paths, the Luau files git reports as changed in the project, or every one where nothing changed or there is no git
    #[arg(value_name = "PATH")]
    files: Vec<PathBuf>,
    /// Also find type errors as Studio's Script Analysis does, and the old names of Roblox's API with the newer ones (the first use downloads the type checker, 6 MB)
    #[arg(long)]
    types: bool,
    /// Find the type errors each script would have under --!strict
    #[arg(long)]
    strict: bool,
    /// With --types or --strict: list every type error and warning, also those the last commit has too, or with --with the project
    #[arg(long)]
    all: bool,
    /// Check changed copies of scripts as part of the project, which stays as it is: a folder laid out like it, or one script, as in Shop=try/Shop.luau; Shop= checks the project without it. Only what the project itself does not have is told: with --types the type errors the change adds, also in the scripts that use what changed. Repeatable
    #[arg(long, value_name = "FOLDER|SCRIPT=FILE", conflicts_with = "files")]
    with: Vec<String>,
    /// In a rehearsal: what the commands with these words answer, for a script that looks into it. Repeatable
    #[arg(long, value_name = "WORDS=ANSWER", requires = "command", value_parser = answer_argument)]
    say: Vec<(String, String)>,
    /// Check a command before you have Studio: for one of rbx its options, its Luau and what that names; with --types also how it uses the modules. Any other program, such as `bash turn.sh`, runs with every rbx in it only checked: nothing reaches Studio or changes a file through them, and sleep takes no time
    #[arg(last = true, value_name = "COMMAND", conflicts_with = "files")]
    command: Vec<OsString>,
}

pub(crate) fn run(args: CheckArgs, project: Option<&Path>) -> Result<()> {
    if !args.command.is_empty() {
        let manner = Manner {
            with: args.with,
            folder: current_folder()?,
            types: args.types,
            project: project.map(std::path::absolute).transpose()?,
            say: args.say,
        };
        return rehearse::command(&args.command, &manner);
    }
    let mut whole_project = None;
    let named = args.files.clone();
    let of_project = args.types || args.strict;
    if !args.with.is_empty() {
        let loaded = config::load_project(project, None)?;
        return compare(
            &args,
            &loaded,
            changed_by(&args.with, &loaded, &current_folder()?)?,
        );
    }
    if of_project && let Some((loaded, changed)) = copies_of_scripts(&named, project)? {
        return compare(&args, &loaded, changed);
    }
    if of_project && named.iter().any(|file| file == Path::new("-")) {
        bail!(
            "Types come from the whole project, so --types and --strict take no stdin: write the script into the project (rbx se FILE --new) and give its path"
        );
    }
    let checked = if args.files.is_empty() {
        let (changed, every) = changed_luau_files_or_every(project)?;
        let in_git = changed.is_some();
        let changed = changed.filter(|files| !files.is_empty());
        whole_project = match (in_git, &changed) {
            (true, Some(_)) => None,
            (true, None) => Some("nothing changed since the last commit"),
            (false, _) => Some("no git repository here"),
        };
        let checked = match changed {
            Some(files) => files.into_par_iter().map(Checked::read).collect(),
            None if in_git && config::try_resolve_project_path(project, None)?.is_none() => {
                Vec::new()
            }
            None => every?,
        };
        if checked.is_empty() {
            let unbuilt = match config::try_load_project(project, None)? {
                None => None,
                Some(loaded) => {
                    let stage = config::stage_project_cached(&loaded, &[])?;
                    config::unbuilt_sources_note(&loaded, &stage)?
                }
            };
            let note = unbuilt.as_deref().unwrap_or("no .luau or .lua files here");
            return print_json_output(&json!({"ok": true, "checked": 0, "note": note}), false);
        }
        checked
    } else {
        let files = expand_folders(named_scripts(args.files, project)?)?;
        crate::app::context::with_stdin_reader(|stdin| check(files, stdin))?
    };
    let mut result = syntax_of(&checked);
    let read = checked.iter().filter_map(|script| {
        let source = script.source.as_deref().ok()?;
        Some((&*script.file, source, script.globals.as_ref()))
    });
    note_astray(&mut result, astray_sources(&read.collect::<Vec<_>>()));
    if of_project {
        let files = checked
            .iter()
            .map(|script| std::path::absolute(&script.file));
        let files = files.collect::<std::io::Result<Vec<_>>>()?;
        let folder = files.first().and_then(|file| file.parent());
        let loaded = config::load_project(project, folder)
            .context("--types and --strict check the scripts of a project")?;
        let analysis = Analysis::of(&loaded, &files, args.strict)?;
        let is_changed = || match named.is_empty() {
            true => whole_project.is_none(),
            false => changed_luau_files(&loaded.root).is_some_and(|files| !files.is_empty()),
        };
        let last = (!args.all && analysis.is_long() && is_changed())
            .then(|| LastCommit::of(&loaded, args.strict));
        let asked = match named.is_empty() {
            true if whole_project.is_some() => Some(vec![loaded.project.source_root.clone()]),
            true => None,
            false => Some(named),
        };
        let shown = |path: PathBuf| path.display().to_string();
        let asked = asked.map(|asked| asked.into_iter().map(shown).collect());
        analysis.tell(&mut result, asked, last.flatten().as_ref());
    }
    if let Some(why) = whole_project {
        result["note"] = json!(format!("{why}: checked every script of the project"));
    }
    answer(result)
}

fn syntax_of(checked: &[Checked]) -> Value {
    let told = checked.iter().map(|script| match &script.error {
        None => json!({"file": script.file.to_string_lossy(), "ok": true}),
        Some(error) => json!({"file": script.file.to_string_lossy(), "ok": false, "error": error}),
    });
    let ok = checked.iter().all(|script| script.error.is_none());
    json!({"ok": ok, "files": told.collect::<Vec<_>>()})
}

fn answer(mut result: Value) -> Result<()> {
    if crate::app::output::compact_text_output() {
        compact_check_result(&mut result);
    }
    print_json_output(&result, false)?;
    if result["ok"] == false {
        return Err(ReportedFailure.into());
    }
    Ok(())
}

fn current_folder() -> Result<PathBuf> {
    std::env::current_dir().context("Failed to read the current directory")
}

/// The scripts that copies change in a project, and which those are.
type Copies = (Vec<Changed>, String);

/// The project that the files and folders `named` hold changed copies of the
/// scripts of: the one of this folder, where they lie in none themselves.
fn copies_of_scripts(
    named: &[PathBuf],
    project: Option<&Path>,
) -> Result<Option<(LoadedProject, Copies)>> {
    let files = named.iter().filter(|path| path.exists());
    let files = files.map(|path| canonical_path(path).unwrap_or_else(|_| path.clone()));
    let files = files.collect::<Vec<_>>();
    if files.is_empty() || files.len() < named.len() {
        return Ok(None);
    }
    let with = || {
        let with = named.iter().map(|path| path.to_string_lossy().into_owned());
        with.collect::<Vec<_>>()
    };
    let Some(loaded) = config::try_load_project(project, None)? else {
        let folder = files[0].parent();
        if config::try_resolve_project_path(None, folder)?.is_some() {
            return Ok(None);
        }
        let with = files.iter().map(|path| path.display().to_string());
        let with = with.map(|path| format!(" --with {}", quoted(&path)));
        bail!(
            "{} is in no project, and types come from all of a project's scripts. For copies of its scripts: `rbx -r PROJECT ck --types{}`",
            named[0].display(),
            with.collect::<String>()
        );
    };
    let root = canonical_path(&loaded.root)?;
    let is_script = |file: &PathBuf| {
        let source = root.join(&loaded.project.source_root);
        file.starts_with(&source)
            || source.starts_with(file)
            || config::project_source_to_staged_relatives(&loaded, file)
                .is_ok_and(|places| !places.is_empty())
    };
    if files.iter().any(is_script) {
        return Ok(None);
    }
    if files.iter().all(|file| !file.starts_with(&root)) {
        let own = |file: &PathBuf| {
            let folder = if file.is_dir() {
                Some(&**file)
            } else {
                file.parent()
            };
            config::try_resolve_project_path(None, folder)
        };
        if project.is_none() && own(&files[0])?.is_some() {
            return Ok(None);
        }
        let changed = changed_by(&with(), &loaded, &current_folder()?)?;
        return Ok(Some((loaded, changed)));
    }
    let changed = changed_by(&with(), &loaded, &current_folder()?).ok();
    Ok(changed.map(|changed| (loaded, changed)))
}

/// Checks changed copies of scripts as part of their project.
fn compare(args: &CheckArgs, loaded: &LoadedProject, (changed, said): Copies) -> Result<()> {
    let tried = changed.iter().filter_map(|script| {
        let (file, now) = (script.from.clone()?, script.now.clone()?);
        Some(Checked::of(file, Ok(now)))
    });
    let mut result = syntax_of(&tried.collect::<Vec<_>>());
    result["with"] = json!(said);
    if !changed.is_empty() {
        let of_types = args.types || args.strict;
        let parses = result["ok"] == true;
        let strict = (of_types && parses).then_some(args.strict);
        Comparison::of(loaded, &changed, strict)?.tell(&mut result, args.all);
        if of_types && !parses {
            result["types"] = json!("not compared before every script parses");
        }
    }
    answer(result)
}

/// Something that is no file or folder here becomes the scripts it names in
/// the project (`HonkHandler`, `ReplicatedStorage.Shared`). `-` stays as it is,
/// and so does a missing script file that no project can be asked for.
fn named_scripts(files: Vec<PathBuf>, project: Option<&Path>) -> Result<Vec<PathBuf>> {
    let in_project = config::try_resolve_project_path(project, None)?.is_some();
    let mut named = Vec::new();
    for file in files {
        let name = file.to_str().unwrap_or("-");
        let of_no_project = is_luau_source(&file) && (file.is_absolute() || !in_project);
        if name == "-" || file.exists() || of_no_project {
            named.push(file);
        } else {
            named.extend(crate::automation::tools::project_scripts_named(
                project, name,
            )?);
        }
    }
    Ok(named)
}

pub(crate) fn is_luau_source(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("luau") || extension.eq_ignore_ascii_case("lua")
        })
}

/// Whether a file or folder of this name below a folder of scripts is not one
/// that Wally or npm put there, nor a hidden one.
fn is_of_the_project(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    !name.starts_with('.') && !["_Index", "node_modules"].contains(&&*name)
}

/// What `of` gives for each Luau file below a folder, but those Wally and npm
/// put there, in no order: a file is taken while the folders are still read,
/// until this is `left`.
fn scripts_below<T: Send>(
    folder: &Path,
    left: &AtomicBool,
    of: &(impl Fn(PathBuf) -> T + Sync),
) -> Vec<T> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let entries = entries.filter(|entry| is_of_the_project(&entry.file_name()));
    let entries = entries.filter_map(|entry| {
        let path = entry.path();
        let kind = Kind::at(&path, entry.file_type().ok()?)?;
        Some((path, kind))
    });
    let entries = entries.collect::<Vec<_>>().into_par_iter();
    let found = entries.map(|(path, kind)| match kind {
        _ if left.load(Ordering::Relaxed) => Vec::new(),
        Kind::Folder => scripts_below(&path, left, of),
        Kind::File if is_luau_source(&path) => vec![of(path)],
        _ => Vec::new(),
    });
    found.flatten_iter().collect()
}

fn expand_folders(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for path in paths {
        if !path.is_dir() {
            files.push(path);
            continue;
        }
        let mut found = scripts_below(&path, &AtomicBool::new(false), &|file| file);
        if found.is_empty() {
            bail!("No .luau or .lua files under {}", path.display());
        }
        found.sort();
        files.extend(found);
    }
    Ok(files)
}

/// The Luau files git reports as changed, none where there is no git, and
/// every script of the project, which is checked while git looks and left
/// where it finds one. Git is waited for in any case, so half the workers
/// leave it their cores until it has looked.
#[allow(clippy::type_complexity)]
fn changed_luau_files_or_every(
    project: Option<&Path>,
) -> Result<(Option<Vec<PathBuf>>, Result<Vec<Checked>>)> {
    let scope = match config::try_resolve_project_path(project, None)? {
        Some(project) => project
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
        None => std::env::current_dir().context("Failed to read the current directory")?,
    };
    let left = AtomicBool::new(false);
    let looking = Mutex::new(());
    std::thread::scope(|threads| {
        let looks = looking.lock();
        let every = threads.spawn(|| {
            let mut every = rayon::scope(|workers| {
                for _ in 0..rayon::current_num_threads() / 2 {
                    workers.spawn(|_| drop(looking.lock()));
                }
                project_scripts(project, &scope, &left, &Checked::read)
            })?;
            every.sort_unstable_by(|one, other| one.file.cmp(&other.file));
            every.dedup_by(|one, other| one.file == other.file);
            Ok(every)
        });
        let changed = changed_luau_files(&scope);
        let needed = changed.as_ref().is_none_or(Vec::is_empty);
        left.store(!needed, Ordering::Relaxed);
        drop(looks);
        let every = every.join().expect("the scripts are checked");
        Ok((changed, every))
    })
}

fn changed_luau_files(scope: &Path) -> Option<Vec<PathBuf>> {
    let top = config::find_ancestor_with(&canonical_path(scope).ok()?, ".git")?;
    let status = [
        "status",
        "--porcelain",
        "-z",
        "--untracked-files=all",
        "--",
        ".",
    ];
    let looked = child_command("git")
        .args(ONLY_REPOSITORIES)
        .args(status)
        .current_dir(scope)
        .output();
    let looked = looked.ok().filter(|looked| looked.status.success())?;
    Some(changed_luau_paths(&looked.stdout, &top))
}

/// Every Luau file of a project, in the order of their paths.
pub(crate) fn project_luau_files(project: Option<&Path>, scope: &Path) -> Result<Vec<PathBuf>> {
    let mut files = project_scripts(project, scope, &AtomicBool::new(false), &|file| file)?;
    files.sort_unstable();
    files.dedup();
    Ok(files)
}

/// Without git nothing says which files changed, so the whole project is
/// checked: every Luau file under its source folder, the paths its tree
/// names and its mounts, as `scripts_below` gives them. A file that two of
/// those have is there twice.
fn project_scripts<T: Send>(
    project: Option<&Path>,
    scope: &Path,
    left: &AtomicBool,
    of: &(impl Fn(PathBuf) -> T + Sync),
) -> Result<Vec<T>> {
    let Some(loaded) = config::try_load_project(project, None)? else {
        bail!(
            "{} is not in a git repository and has no Renium project file; pass the files or folders to check",
            scope.display()
        );
    };
    let source_root = loaded.root.join(&loaded.project.source_root);
    let is_among = |root: &Path| {
        let below = root.strip_prefix(&source_root);
        let mut above = root.ancestors().take_while(|at| *at != source_root);
        below.is_ok_and(|below| below.iter().all(is_of_the_project))
            && above.all(|at| !at.is_symlink() || is_folder(at))
    };
    let nodes = config::project_tree_nodes(&loaded.project.tree);
    let nodes = nodes.into_iter().filter_map(|(_, node)| node.path);
    let mounts = (loaded.project.mounts.iter()).map(|mount| mount.source.clone());
    let roots = nodes.chain(mounts).map(|source| loaded.root.join(source));
    let mut roots = roots.filter(|root| !is_among(root)).collect::<Vec<_>>();
    roots.push(source_root.clone());
    let found = roots.into_par_iter().map(|root| match root.is_file() {
        true if is_luau_source(&root) => vec![of(root)],
        true => Vec::new(),
        false => scripts_below(&root, left, of),
    });
    Ok(found.flatten_iter().collect())
}

fn changed_luau_paths(listing: &[u8], top: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut entries = listing.split(|byte| *byte == 0);
    while let Some(entry) = entries.next() {
        let (Some(status), Some(path)) = (entry.get(..2), entry.get(3..)) else {
            continue;
        };
        if status.iter().any(|code| matches!(code, b'R' | b'C')) {
            entries.next();
        }
        let path = top.join(String::from_utf8_lossy(path).as_ref());
        if !status.contains(&b'D') && status != b"!!" && is_luau_source(&path) {
            files.push(path);
        }
    }
    files
}

/// What the offline check finds wrong with a script.
pub(crate) struct SyntaxFailure {
    /// The message `rbx ck` prints.
    pub(crate) message: String,
    /// The line the compiler names, when it names one.
    pub(crate) line: Option<usize>,
    /// The compiler's text after that line, or the whole message without one.
    pub(crate) reason: String,
}

/// The syntax error of Luau source as `rbx ck` reports it, or None when the
/// source parses.
pub(crate) fn syntax_failure(source: &str) -> Option<SyntaxFailure> {
    let error = validate_luau_syntax(source).err()?;
    let message = format!("{error:#}");
    let located = error.chain().find_map(|cause| {
        let mlua::Error::SyntaxError { message, .. } = cause.downcast_ref::<mlua::Error>()? else {
            return None;
        };
        let (line, reason) = message.split_once(':')?;
        Some((line.trim().parse().ok()?, reason.trim().to_string()))
    });
    Some(match located {
        Some((line, reason)) => SyntaxFailure {
            message,
            line: Some(line),
            reason,
        },
        None => SyntaxFailure {
            reason: message.clone(),
            message,
            line: None,
        },
    })
}

/// The script files a push names are checked as `rbx ck` checks them, so a
/// script that does not parse stops the push before Studio is asked. A
/// leading byte order mark is not part of the text that is checked; the file
/// keeps it.
pub(crate) fn ensure_script_files_parse(paths: &[PathBuf]) -> Result<()> {
    for path in paths {
        if !is_luau_source(path) || !path.is_file() {
            continue;
        }
        let source = fs::read_to_string(path)
            .with_context(|| format!("Cannot read {} as UTF-8 text", path.display()))?;
        if let Some(failure) = syntax_failure(source.trim_start_matches('\u{feff}')) {
            bail!(
                "{}: {}; nothing was pushed (--no-check pushes a script that holds other text)",
                path.display(),
                failure.message
            );
        }
    }
    Ok(())
}

/// A script file with the error a check of it finds, and its globals where
/// they are known.
struct Checked {
    file: PathBuf,
    source: Result<String>,
    error: Option<String>,
    globals: Option<Globals>,
}

impl Checked {
    fn read(file: PathBuf) -> Self {
        let source = crate::system::files::check_utf8_name(&file).and_then(|()| {
            fs::read_to_string(&file)
                .with_context(|| format!("Cannot read {} as UTF-8 text", file.display()))
        });
        Self::of(file, source)
    }

    fn of(file: PathBuf, source: Result<String>) -> Self {
        let globals = match &source {
            Ok(source) if !source.starts_with('\u{feff}') => globals(source),
            _ => None,
        };
        let error = match &source {
            Err(error) => Some(format!("{error:#}")),
            Ok(_) if globals.is_some() => None,
            Ok(source) => (validate_luau_syntax(source).err()).map(|error| format!("{error:#}")),
        };
        Self {
            file,
            source,
            error,
            globals,
        }
    }
}

/// Checks the files given, of which one may be `-`, the text of `stdin`.
fn check(files: Vec<PathBuf>, stdin: &mut (impl Read + ?Sized)) -> Result<Vec<Checked>> {
    let mut given = (0..files.len()).filter(|at| files[*at] == Path::new("-"));
    let (given, more) = (given.next(), given.next());
    if more.is_some() {
        bail!("Use - only once to read source from stdin");
    }
    let mut checked = (files.into_par_iter().map(Checked::read)).collect::<Vec<_>>();
    if let Some(given) = given {
        let source = crate::app::context::read_given_text(stdin)
            .map(|source| source.trim_start_matches('\u{feff}').to_string())
            .map_err(anyhow::Error::from);
        checked[given] = Checked::of("-".into(), source);
    }
    Ok(checked)
}

/// Text mode counts the files that passed and lists only the failing ones.
fn compact_check_result(result: &mut Value) {
    let Some(files) = result.get("files").and_then(Value::as_array).cloned() else {
        return;
    };
    let failing = files
        .iter()
        .filter(|file| file["ok"] != true)
        .cloned()
        .collect::<Vec<_>>();
    result["checked"] = json!(files.len());
    if failing.is_empty() {
        result.as_object_mut().map(|map| map.remove("files"));
    } else {
        result["files"] = json!(failing);
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn every_script_of_a_project_is_found_once() {
        let root = crate::tests::support::temp_dir("project-scripts");
        let project = root.join("renium.project.jsonc");
        let sources = ["src/own", "src/_Index/kit", "lib", "one.luau"];
        let mounts = sources.map(|source| {
            let name = source.rsplit('/').next().unwrap().replace('.', "");
            serde_json::json!({"source": source, "target": format!("Lighting.{name}")})
        });
        let text = serde_json::json!({"schemaVersion": 1, "mounts": mounts});
        for (file, text) in [
            ("renium.project.jsonc", text.to_string().as_str()),
            ("lib/.git/a.luau", ""),
            ("lib/b.lua", ""),
            ("one.luau", ""),
            ("src/.hidden/a.luau", ""),
            ("src/Lighting/c.luau", ""),
            ("src/Lighting/c.txt", ""),
            ("src/_Index/kit/d.luau", ""),
            ("src/_Index/other/a.luau", ""),
            ("src/own/node_modules/a.luau", ""),
            ("src/own/sub/e.luau", ""),
        ] {
            let file = root.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        let found = super::project_luau_files(Some(&project), &root).unwrap();
        let expected = [
            "lib/b.lua",
            "one.luau",
            "src/Lighting/c.luau",
            "src/_Index/kit/d.luau",
            "src/own/sub/e.luau",
        ];
        assert_eq!(found, expected.map(|file| root.join(file)));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_native_luau_statement_ambiguity_without_execution() {
        let invalid = "error('must not execute')\n(target :: any).Value = 1";
        let check_given = |source: &str| {
            let checked = check(vec!["-".into()], &mut source.as_bytes());
            checked.unwrap().remove(0).error
        };
        assert!(check_given(invalid).unwrap().contains("Ambiguous syntax"));
        let valid = "error('must not execute');\n(target :: any).Value = 1";
        assert_eq!(check_given(valid), None);
    }
}
