use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Args;
use rayon::prelude::*;
use serde_json::{Value, json};

use crate::app::output::{ReportedFailure, print_json_output};
use crate::automation::luau_names::{Globals, globals};
use crate::automation::luau_types::Analysis;
use crate::automation::requires::{astray_sources, note_astray};
use crate::project::config;
use crate::studio::automation::validate_luau_syntax;
use crate::system::tools::child_command;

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
}

pub(crate) fn run(args: CheckArgs, project: Option<&Path>) -> Result<()> {
    let mut whole_project = None;
    let named = args.files.clone();
    let of_project = args.types || args.strict;
    if of_project && named.iter().any(|file| file == Path::new("-")) {
        bail!(
            "Types come from the whole project, so --types and --strict take no stdin: write the script into the project (rbx se FILE --new) and give its path"
        );
    }
    let files = if args.files.is_empty() {
        let (mut files, in_git) = default_luau_files(project)?;
        let changed = !files.is_empty();
        if in_git && !changed && config::try_resolve_project_path(project, None)?.is_some() {
            files = project_luau_files(project, Path::new("."))?;
        }
        if files.is_empty() {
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
        whole_project = match (in_git, changed) {
            (true, true) => None,
            (true, false) => Some("nothing changed since the last commit"),
            (false, _) => Some("no git repository here"),
        };
        files
    } else {
        expand_folders(named_scripts(args.files, project)?)?
    };
    let sources = crate::app::context::with_stdin_reader(|stdin| read_sources(&files, stdin))?;
    let (mut result, globals) = check(&files, &sources);
    let read = files.iter().zip(&sources).zip(&globals);
    let read = read.filter_map(|((file, source), globals)| {
        Some((&**file, source.as_deref().ok()?, globals.as_ref()))
    });
    note_astray(&mut result, astray_sources(&read.collect::<Vec<_>>()));
    if of_project {
        let files = files.iter().map(std::path::absolute);
        let files = files.collect::<std::io::Result<Vec<_>>>()?;
        let folder = files.first().and_then(|file| file.parent());
        let loaded = config::load_project(project, folder)
            .context("--types and --strict check the scripts of a project")?;
        let analysis = Analysis::of(&loaded, &files, args.strict)?;
        let asked = match named.is_empty() {
            true if whole_project.is_some() => Some(vec![loaded.project.source_root.clone()]),
            true => None,
            false => Some(named),
        };
        let shown = |path: PathBuf| path.display().to_string();
        let asked = asked.map(|asked| asked.into_iter().map(shown).collect());
        analysis.tell(&mut result, asked);
    }
    let mut printed = result.clone();
    if crate::app::output::compact_text_output() {
        compact_check_result(&mut printed);
    }
    if let Some(why) = whole_project {
        printed["note"] = json!(format!("{why}: checked every script of the project"));
    }
    print_json_output(&printed, false)?;
    if result["ok"] == false {
        return Err(ReportedFailure.into());
    }
    Ok(())
}

/// Something that is no file or folder here becomes the scripts it names in
/// the project (`HonkHandler`, `ReplicatedStorage.Shared`). `-` stays as it is,
/// and so does a missing script file that no project can be asked for.
fn named_scripts(files: Vec<PathBuf>, project: Option<&Path>) -> Result<Vec<PathBuf>> {
    let in_project = crate::project::config::try_resolve_project_path(project, None)?.is_some();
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

/// The Luau files below a folder, but what Wally and npm put there.
fn scripts_below(folder: &Path) -> impl Iterator<Item = PathBuf> {
    walkdir::WalkDir::new(folder)
        .into_iter()
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            let of_others = ["_Index", "node_modules"].contains(&&*name);
            entry.depth() == 0 || !name.starts_with('.') && !of_others
        })
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file() && is_luau_source(entry.path()))
        .map(walkdir::DirEntry::into_path)
}

fn expand_folders(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for path in paths {
        if !path.is_dir() {
            files.push(path);
            continue;
        }
        let mut found = scripts_below(&path).collect::<Vec<_>>();
        if found.is_empty() {
            bail!("No .luau or .lua files under {}", path.display());
        }
        found.sort();
        files.extend(found);
    }
    Ok(files)
}

/// The files `rbx ck` checks when it is given none, and whether git chose
/// them: the changed Luau files in a git repository, every script of the
/// project where git has nothing to say.
fn default_luau_files(project: Option<&Path>) -> Result<(Vec<PathBuf>, bool)> {
    let scope = match crate::project::config::try_resolve_project_path(project, None)? {
        Some(project) => project
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
        None => std::env::current_dir().context("Failed to read the current directory")?,
    };
    let git = |args: &[&str]| {
        child_command("git")
            .args(args)
            .current_dir(&scope)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| output.stdout)
    };
    let status = [
        "status",
        "--porcelain",
        "-z",
        "--untracked-files=all",
        "--",
        ".",
    ];
    let (top, listing) = std::thread::scope(|scope| {
        let listing = scope.spawn(|| git(&status));
        let top = git(&["rev-parse", "--show-toplevel"]);
        (top, listing.join().unwrap_or_default())
    });
    let Some(top) = top else {
        return Ok((project_luau_files(project, &scope)?, false));
    };
    let top = PathBuf::from(String::from_utf8_lossy(&top).trim());
    let listing = listing.context("git status failed; pass the files or folders to check")?;
    Ok((changed_luau_paths(&listing, &top), true))
}

/// Without git nothing says which files changed, so the whole project is
/// checked: every Luau file under its source folder, the paths its tree
/// names and its mounts.
fn project_luau_files(project: Option<&Path>, scope: &Path) -> Result<Vec<PathBuf>> {
    use crate::project::config;
    let Some(loaded) = config::try_load_project(project, None)? else {
        bail!(
            "{} is not in a git repository and has no Renium project file; pass the files or folders to check",
            scope.display()
        );
    };
    let mut roots = vec![loaded.root.join(&loaded.project.source_root)];
    roots.extend(
        config::project_tree_nodes(&loaded.project.tree)
            .into_iter()
            .filter_map(|(_, node)| node.path.map(|path| loaded.root.join(path))),
    );
    roots.extend(
        loaded
            .project
            .mounts
            .iter()
            .map(|mount| loaded.root.join(&mount.source)),
    );
    let mut files = BTreeSet::new();
    for root in roots {
        if root.is_dir() {
            files.extend(scripts_below(&root));
        } else if root.is_file() && is_luau_source(&root) {
            files.insert(root);
        }
    }
    Ok(files.into_iter().collect())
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

fn read_sources(
    files: &[PathBuf],
    stdin: &mut (impl Read + ?Sized),
) -> Result<Vec<Result<String>>> {
    if files
        .iter()
        .filter(|file| file.as_path() == Path::new("-"))
        .count()
        > 1
    {
        bail!("Use - only once to read source from stdin");
    }
    let sources = files.par_iter().map(|file| {
        crate::system::files::check_utf8_name(file)?;
        fs::read_to_string(file)
            .with_context(|| format!("Cannot read {} as UTF-8 text", file.display()))
    });
    let mut sources = sources.collect::<Vec<_>>();
    if let Some(given) = files.iter().position(|file| file == Path::new("-")) {
        sources[given] = crate::app::context::read_given_text(stdin)
            .map(|source| source.trim_start_matches('\u{feff}').to_string())
            .map_err(anyhow::Error::from);
    }
    Ok(sources)
}

/// What a check of each file gives, and its globals where they are known.
fn check(files: &[PathBuf], sources: &[Result<String>]) -> (Value, Vec<Option<Globals>>) {
    let results = files.par_iter().zip(sources).map(|(file, source)| {
        let file = file.to_string_lossy();
        let globals = match source {
            Ok(source) if !source.starts_with('\u{feff}') => globals(source),
            _ => None,
        };
        let told = |error: &anyhow::Error| format!("{error:#}");
        let checked = match source {
            Err(error) => Err(told(error)),
            Ok(_) if globals.is_some() => Ok(()),
            Ok(source) => validate_luau_syntax(source).map_err(|error| told(&error)),
        };
        let result = match checked {
            Ok(()) => json!({"file": file, "ok": true}),
            Err(error) => json!({"file": file, "ok": false, "error": error}),
        };
        (result, globals)
    });
    let (results, globals) = results.unzip::<_, _, Vec<_>, Vec<_>>();
    let ok = results.iter().all(|item| item["ok"] == true);
    (json!({"ok": ok, "files": results}), globals)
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
    fn rejects_native_luau_statement_ambiguity_without_execution() {
        let invalid = "error('must not execute')\n(target :: any).Value = 1";
        let check_given = |source: &str| {
            let files = ["-".into()];
            let sources = read_sources(&files, &mut source.as_bytes()).unwrap();
            check(&files, &sources).0
        };
        let result = check_given(invalid);
        assert_eq!(result["ok"], false);
        assert!(
            result["files"][0]["error"]
                .as_str()
                .unwrap()
                .contains("Ambiguous syntax")
        );
        let valid = "error('must not execute');\n(target :: any).Value = 1";
        assert_eq!(check_given(valid)["ok"], true);
    }
}
