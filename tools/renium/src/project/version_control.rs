use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde_json::{Map, Value, json};

use crate::app::output::{JsonParts, print_json_output, visible};
use crate::automation::reconcile::store_instances_equal;
use crate::bytecode::edit::{fresh_id_start, next_editor_settings_id_fast};
use crate::bytecode::stabilize_reference_output;
use crate::bytecode::value_text::{Place, value_text};
use crate::cli::args::{VcInitArgs, VcMergeArgs, VcTextconvArgs, ViewArgs};
use crate::editor::document::keep_fields_of;
use crate::editor::paths::{TreePaths, build_editor_source_paths_by_index};
use crate::editor::sync::is_lua_source_class;
use crate::project::config::PROJECT_FILE_NAME;
use crate::project::git_filter;
use crate::project::package_links::RENIUM_DIR_GITIGNORE;
pub(crate) use crate::project::place_diff_words::conflict_lines;
use crate::rbx::model::read_settings_model_document;
use crate::roblox::services::is_engine_managed_container;
use crate::settings::EXTERNAL_SOURCE_MARKER;
use crate::settings::bytecode::blocks::RowReader;
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SETTINGS_REFERENCE_SELECTOR_KEYS, SettingsBytecode,
    SettingsBytecodeInstance, decode_settings_bytecode, encode_settings_bytecode,
    for_each_reference, for_each_reference_mut, reference_leads_out_of,
    reindex_store_reference_indices,
};
use crate::settings::equivalence::{
    reconciliation_property_values_equal, reconciliation_store_property_values_equal,
};
use crate::settings::tree::settings_children_by_parent;
use crate::snapshot::refs::{
    InstanceNames, remap_store_reference_ids, stabilize_record_references, store_service,
};
use crate::system::files::{
    atomic_write_file, fnv1a_hex, read_if_there, resolve_link_project_root, write_bytes_if_changed,
    write_shared_file,
};
use crate::system::tools::{git_command, run_git_bytes, run_git_checked};

const VC_GITATTRIBUTES_TEMPLATE: &str = "\
# Renium project version-control policy (written by `renium vc-init`).
* text=auto
.gitattributes text eol=lf
.gitignore text eol=lf
.renium/.gitignore text eol=lf
*.lua text eol=lf
*.luau text eol=lf
*.json text eol=lf
*.jsonc text eol=lf
*.toml text eol=lf
*.md text eol=lf
*.rbxmx text eol=lf
*.rbxlx text eol=lf
*.renium -text filter=renium diff=renium merge=renium
*.rbxm binary diff=renium
*.rbxl binary diff=renium
*.png binary
*.jpg binary
*.jpeg binary
*.webp binary
*.mp4 binary
*.ico binary
*.mp3 binary
*.ogg binary
";

/// The GitHub workflow that tells on a pull request what changes in the game.
const GAME_CHANGES: &str = include_str!("game-changes.yml");

const VC_GITIGNORE_LINES: &[&str] = &[
    "/*.rbxl",
    "/*.rbxlx",
    "*.rbxl.lock",
    "*.rbxlx.lock",
    "*.renium.lock",
    "sourcemap.json",
    "/build/",
    "/places/*/*.rbxl",
    "/places/*/*.rbxlx",
    "/places/*/build/",
    "/snapshots/",
    "/snapshots-profile/",
    "/reports/",
    "/tmp/",
    // Many projects leave out every place file.
    "!other-services.rbxl",
];

fn vc_run_git(git_path: &str, args: &[&str], cwd: &Path) -> Result<String> {
    let owned = args
        .iter()
        .map(|&value| value.to_owned())
        .collect::<Vec<_>>();
    run_git_checked(git_path, &owned, cwd)
}

pub(super) fn append_missing_lines<'a>(
    path: &Path,
    heading: Option<&str>,
    required: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<&'a str>> {
    let existing = read_if_there(path)?.unwrap_or_default();
    let existing_lines = existing.lines().map(str::trim).collect::<HashSet<_>>();
    let missing = required
        .into_iter()
        .filter(|line| !existing_lines.contains(line.trim()))
        .collect::<Vec<_>>();
    if missing.is_empty() {
        return Ok(missing);
    }

    let mut output = existing;
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    if !output.is_empty() {
        output.push('\n');
    }
    if let Some(heading) = heading {
        output.push_str(heading);
        output.push('\n');
    }
    for line in &missing {
        output.push_str(line);
        output.push('\n');
    }
    write_shared_file(path, &output)?;
    Ok(missing)
}

pub(crate) fn ensure_renium_local_state_ignored(project_root: &Path) -> Result<()> {
    const LIMIT: Duration = Duration::from_millis(200);
    // On a busy computer the first can already take that long.
    const TRIES: u32 = 20;
    let renium_dir = project_root.join(".renium");
    let started = Instant::now();
    let mut tries = 0;
    loop {
        tries += 1;
        let written = fs::create_dir_all(&renium_dir)
            .with_context(|| format!("Failed to create {}", renium_dir.display()))
            .and_then(|()| {
                let lines = RENIUM_DIR_GITIGNORE.lines();
                append_missing_lines(&renium_dir.join(".gitignore"), None, lines)
            });
        // Who discards the last staged copy removes the folder while it is empty.
        if written.is_ok() || tries >= TRIES && started.elapsed() > LIMIT {
            return written.map(drop);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Where Git keeps what it does in the working tree `root` is in.
pub(crate) fn git_folder(root: &Path) -> Option<PathBuf> {
    let git = (root.ancestors())
        .map(|directory| directory.join(".git"))
        .find(|git| git.exists())?;
    Some(match fs::read_to_string(&git) {
        Ok(link) => git.with_file_name(link.trim().strip_prefix("gitdir:")?.trim()),
        Err(_) => git,
    })
}

/// What Git does with the files of a working tree, or left half done there
/// for a conflict, and how that ends.
pub(crate) fn git_work(folder: &Path) -> Option<String> {
    let lock = folder.join("index.lock");
    if lock.exists() {
        return Some(format!(
            "Live Sync waits for a Git command: {} exists. If no Git command runs, delete that file.",
            lock.display()
        ));
    }
    let (_, stopped) = [
        ("MERGE_HEAD", "merge"),
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
    ]
    .into_iter()
    .find(|(file, _)| folder.join(file).exists())?;
    Some(format!(
        "Live Sync waits for a stopped Git {stopped}: `git {stopped} --continue` or `git {stopped} --abort` ends it."
    ))
}

/// Waits while a Git command goes through the files of the project, so that it
/// finds none of several changes or all: its lock is empty until it has. An old
/// one was left behind.
pub(crate) fn wait_while_git_reads(root: &Path) {
    const LONGEST: Duration = Duration::from_secs(2);
    let Some(lock) = git_folder(root).map(|git| git.join("index.lock")) else {
        return;
    };
    let reads = || {
        let lock = fs::metadata(&lock).ok().filter(|lock| lock.len() == 0);
        let made = lock.and_then(|lock| lock.modified().ok()?.elapsed().ok());
        made.is_some_and(|age| age < LONGEST)
    };
    let started = Instant::now();
    while reads() && started.elapsed() < LONGEST {
        std::thread::sleep(Duration::from_millis(5));
    }
}

const TEXT_NEEDS_079: &str = "Commit this once everybody on the project has Renium 0.7.9: \
    older versions cannot read stores that are text in Git. \
    `git restore --staged --worktree .gitattributes` and `git restore --staged instances` undo it";

/// Keeps the map in `guides`, which Renium rewrites as the project changes,
/// out of Git.
pub(crate) fn ensure_project_map_ignored(guides: &Path, map: &str) -> Result<()> {
    append_missing_lines(&guides.join(".gitignore"), None, [map])?;
    Ok(())
}

pub(crate) fn vc_init(args: VcInitArgs) -> Result<()> {
    print_json_output(&set_up_git(&args)?, args.pretty)
}

pub(crate) fn set_up_git(args: &VcInitArgs) -> Result<Value> {
    let project_root = resolve_link_project_root(&args.project_root)?;

    // Before any file is written, as Git may refuse.
    let mut git_initialized = false;
    if !args.skip_git {
        let inside = vc_run_git(
            &args.git_path,
            &["rev-parse", "--is-inside-work-tree"],
            &project_root,
        )
        .is_ok_and(|out| out.trim() == "true");
        if !inside {
            vc_run_git(&args.git_path, &["init"], &project_root)?;
            git_initialized = true;
        }
    }

    // Stores that Git LFS keeps stay there.
    let other_filter = git_filter::other_filter(&args.git_path, &project_root);
    let attributes = (VC_GITATTRIBUTES_TEMPLATE.lines())
        .filter(|line| other_filter.is_none() || *line != git_filter::STORES);
    let attributes_path = project_root.join(".gitattributes");
    let wrote_gitattributes = !append_missing_lines(&attributes_path, None, attributes)?.is_empty();

    let ignore_path = project_root.join(".gitignore");
    let added_ignore_lines = append_missing_lines(
        &ignore_path,
        Some("# Renium version control (added by `renium vc-init`)"),
        VC_GITIGNORE_LINES.iter().copied(),
    )?;

    let renium_dir = project_root.join(".renium");
    fs::create_dir_all(&renium_dir)
        .with_context(|| format!("Failed to create {}", renium_dir.display()))?;
    let renium_ignore_path = renium_dir.join(".gitignore");
    let renium_ignore_updated =
        !append_missing_lines(&renium_ignore_path, None, RENIUM_DIR_GITIGNORE.lines())?.is_empty();

    let workflow = args
        .github
        .then(|| tell_changes_on_github(&args.git_path, &project_root))
        .transpose()?;

    let mut git_configured = false;
    let mut turned_to_text = 0;
    let mut kept_binary = Vec::new();
    let mut git_root = Value::Null;
    let mut remote = Value::Null;
    if !args.skip_git {
        if let Ok(top) = vc_run_git(
            &args.git_path,
            &["rev-parse", "--show-toplevel"],
            &project_root,
        ) {
            git_root = json!(top.trim());
        }
        git_filter::configure(&args.git_path, &project_root)?;
        git_configured = true;
        if other_filter.is_none() {
            git_filter::write_stores(&project_root)?;
            (turned_to_text, kept_binary) =
                git_filter::turn_to_text(&args.git_path, &project_root)?;
        }
        if turned_to_text > 0 {
            // The commit of the texts has to name their filter.
            let add = ["add", "--", ".gitattributes"];
            vc_run_git(&args.git_path, &add, &project_root)?;
        }
        if let Some(url) = &args.remote {
            let has_origin = vc_run_git(
                &args.git_path,
                &["remote", "get-url", "origin"],
                &project_root,
            )
            .is_ok();
            if has_origin {
                vc_run_git(
                    &args.git_path,
                    &["remote", "set-url", "origin", url],
                    &project_root,
                )?;
            } else {
                vc_run_git(
                    &args.git_path,
                    &["remote", "add", "origin", url],
                    &project_root,
                )?;
            }
            remote = json!(url);
        }
    }

    Ok(json!({
        "ok": true,
        "projectRoot": project_root,
        "wroteGitattributes": wrote_gitattributes,
        "gitignoreAddedLines": added_ignore_lines,
        "reniumIgnoreUpdated": renium_ignore_updated,
        "gitInitialized": git_initialized,
        "gitConfigured": git_configured,
        "storesStagedAsText": turned_to_text,
        "note": (turned_to_text > 0).then_some(TEXT_NEEDS_079),
        "storesKeptBinary": kept_binary,
        "storesKeptBy": other_filter,
        "gitRoot": git_root,
        "remote": remote,
        "workflow": workflow,
    }))
}

/// Writes the workflow into the repository `project_root` is in, or into that
/// folder where it is in none yet.
fn tell_changes_on_github(git_path: &str, project_root: &Path) -> Result<PathBuf> {
    let asked = |what: &str| vc_run_git(git_path, &["rev-parse", what], project_root);
    let repository = asked("--show-toplevel").map_or_else(
        |_| project_root.to_path_buf(),
        |top| PathBuf::from(top.trim()),
    );
    let folder = asked("--show-prefix").unwrap_or_default();
    let file = crate::project::config::own_project_file(project_root)?;
    let file = file.as_deref().and_then(Path::file_name);
    let file = file.map_or(PROJECT_FILE_NAME.into(), |file| file.to_string_lossy());
    let project = format!("{}{file}", folder.trim());
    let workflow = repository.join(".github/workflows/renium-game-changes.yml");
    let text = GAME_CHANGES
        .replace("\r\n", "\n")
        .replace("{version}", env!("CARGO_PKG_VERSION"))
        .replace("\"{project}\"", &serde_json::to_string(&project)?);
    fs::create_dir_all(workflow.parent().unwrap_or(&repository))?;
    atomic_write_file(&workflow, text.as_bytes())?;
    Ok(workflow)
}

/// Which part of a file `rbx v` prints: the instance at a path with what is
/// inside it or the whole file, as an outline where that is long and `all`
/// does not ask for every instance.
#[derive(Clone, Copy)]
pub(crate) struct ViewPart<'a> {
    pub(crate) path: Option<&'a str>,
    pub(crate) all: bool,
}

impl ViewPart<'_> {
    pub(crate) const WHOLE: Self = Self {
        path: None,
        all: true,
    };
}

/// The instances printed without being asked for with `--all`, and the
/// children an outline names.
const VIEW_UNASKED: usize = 200;
const OUTLINE_CHILDREN: usize = 60;

/// What `settings_doc_to_text` gives of a document before the lines of its
/// instances, and the instances in the order of their lines, each with its
/// path. None of it reads a value, so a store read by its rows has it whole.
struct TextLayout {
    head: String,
    paths: TreePaths,
    rows: Vec<(usize, String)>,
}

impl TextLayout {
    fn of(document: &SettingsBytecode) -> Self {
        let children = settings_children_by_parent(document);
        let head = format!(
            "# renium store v{}: {} instances\n",
            document.version,
            document.instances.len()
        );
        let roots = (0..document.instances.len())
            .filter(|index| document.instances[*index].parent_index.is_none())
            .collect::<Vec<_>>();
        let service = roots
            .first()
            .map_or("", |root| document.instances[*root].name.as_str());
        let mut pending = (roots.iter().rev())
            .map(|root| (*root, None))
            .collect::<Vec<(usize, Option<usize>)>>();
        let mut rows = Vec::<(usize, String)>::with_capacity(document.instances.len());
        while let Some((index, parent)) = pending.pop() {
            let name = visible(&document.instances[index].name);
            let path = match parent.map(|parent| rows[parent].1.as_str()) {
                Some(above) if !above.is_empty() => format!("{above}/{name}"),
                _ => name.into_owned(),
            };
            pending.extend((children[index].iter().rev()).map(|kid| (*kid, Some(rows.len()))));
            rows.push((index, path));
        }
        Self {
            head,
            paths: TreePaths::of(document, service, &children),
            rows,
        }
    }

    /// Keeps the rows of `part`, or gives their outline where it is too long
    /// to print unasked.
    fn narrow(&mut self, document: &SettingsBytecode, part: ViewPart) -> Result<Option<String>> {
        if let Some(path) = part.path {
            let total = self.rows.len();
            let wanted = path.replace('/', ".");
            let mut inside: Option<String> = None;
            self.rows.retain(|(_, path)| {
                if inside
                    .as_ref()
                    .is_some_and(|parent| path.starts_with(parent))
                {
                    return true;
                }
                let found = path.replace('/', ".") == wanted;
                inside = found.then(|| format!("{path}/"));
                found
            });
            if self.rows.is_empty() {
                bail!(
                    "The file holds no {path}; run `rbx v` with the file alone to see what it holds"
                );
            }
            self.head = format!("# {} of {total} instances\n", self.rows.len());
        }
        Ok((!part.all && self.rows.len() > VIEW_UNASKED).then(|| self.outline(document)))
    }

    /// The rows whose parent is not one of them.
    fn tops(&self, document: &SettingsBytecode) -> Vec<usize> {
        let held = self
            .rows
            .iter()
            .map(|(index, _)| *index)
            .collect::<HashSet<_>>();
        self.rows
            .iter()
            .map(|(index, _)| *index)
            .filter(|index| {
                document.instances[*index]
                    .parent_index
                    .is_none_or(|parent| !held.contains(&parent))
            })
            .collect()
    }

    /// The top instances and, of a single one, its children, each with the
    /// count of what is inside it.
    fn outline(&self, document: &SettingsBytecode) -> String {
        let mut inside = HashMap::<usize, usize>::new();
        for (index, _) in self.rows.iter().rev() {
            let count = inside.get(index).copied().unwrap_or(0) + 1;
            if let Some(parent) = document.instances[*index].parent_index {
                *inside.entry(parent).or_default() += count;
            }
        }
        let tops = self.tops(document);
        let children = match tops.as_slice() {
            [top] => self
                .rows
                .iter()
                .map(|(index, _)| *index)
                .filter(|index| document.instances[*index].parent_index == Some(*top))
                .collect(),
            _ => Vec::new(),
        };
        let shown = tops
            .iter()
            .take(OUTLINE_CHILDREN)
            .chain(children.iter().take(OUTLINE_CHILDREN))
            .copied()
            .collect::<HashSet<_>>();
        let mut out = self.head.clone();
        let mut example = None;
        for (index, path) in self.rows.iter().filter(|(index, _)| shown.contains(index)) {
            let count = inside.get(index).copied().unwrap_or(0);
            if count > 0 {
                example = Some(path);
            }
            let _ = writeln!(
                out,
                "= {path} [{}] {count} inside",
                visible(&document.instances[*index].class_name),
            );
        }
        let left_out = tops.len() + children.len() - shown.len();
        if left_out > 0 {
            let _ = writeln!(out, "and {left_out} more beside them");
        }
        let _ = writeln!(
            out,
            "# Outline. Add a path{} to print one part, or --all for every instance",
            example.map_or(String::new(), |path| format!(" such as `{path}`")),
        );
        out
    }

    /// The lines of `rows`, some of the layout's, which hold their values in
    /// `document`.
    fn render(&self, document: &SettingsBytecode, rows: &[(usize, String)]) -> String {
        use std::io::Write as _;

        let stabilize = |record: &mut Map<String, Value>| {
            stabilize_reference_output(
                document,
                |index| self.paths.path(document, index),
                &[],
                record,
            )
        };
        let mut out = Vec::new();
        let value_line = |out: &mut Vec<u8>, mark: &str, key: &str, value: &Value| {
            let _ = write!(out, "  {mark}{} = ", visible(key));
            let from = out.len();
            let _ = serde_json::to_writer(&mut *out, value);
            let written = std::str::from_utf8(&out[from..]).map(visible);
            if let Ok(Cow::Owned(escaped)) = written {
                out.truncate(from);
                out.extend(escaped.into_bytes());
            }
            out.push(b'\n');
        };
        for (index, path) in rows {
            let instance = &document.instances[*index];
            let _ = writeln!(
                out,
                "= {path} [{}] id={}",
                visible(&instance.class_name),
                visible(&instance.settings_id)
            );
            let property_record = text_record(&instance.properties, stabilize);
            let mut properties: Vec<(&String, &Value)> = property_record.iter().collect();
            properties.sort_by(|a, b| a.0.cmp(b.0));
            for (key, value) in properties {
                if key == "Source"
                    && let Some(text) = value.as_str()
                {
                    let _ = writeln!(
                        out,
                        "  Source = <{} lines, {} bytes, fnv1a={}>",
                        text.lines().count(),
                        text.len(),
                        fnv1a_hex(text.as_bytes())
                    );
                    continue;
                }
                value_line(&mut out, "", key, value);
            }
            let attribute_record = text_record(&instance.attributes, stabilize);
            let mut attributes: Vec<(&String, &Value)> = attribute_record.iter().collect();
            attributes.sort_by(|a, b| a.0.cmp(b.0));
            for (key, value) in attributes {
                value_line(&mut out, "@", key, value);
            }
        }
        String::from_utf8(out).expect("JSON and names are UTF-8")
    }

    /// `render` of `rows` in pieces that follow one another.
    fn pieces(&self, document: &SettingsBytecode, rows: &[(usize, String)]) -> Vec<String> {
        // Indexed chunks preserve the traversal order, regardless of worker order.
        let workers = rayon::current_num_threads();
        if rows.len() >= 2_048 && workers > 1 {
            (rows.par_chunks(rows.len().div_ceil(workers * 2).clamp(64, 512)))
                .map(|rows| self.render(document, rows))
                .collect()
        } else {
            vec![self.render(document, rows)]
        }
    }

    fn whole(self, document: &SettingsBytecode) -> String {
        let pieces = self.pieces(document, &self.rows);
        let mut out = self.head;
        out.reserve(pieces.iter().map(String::len).sum());
        for piece in pieces {
            out.push_str(&piece);
        }
        out
    }
}

#[cfg(test)]
pub(crate) fn settings_doc_to_text(document: &SettingsBytecode) -> String {
    TextLayout::of(document).whole(document)
}

/// The rows a view or a comparison reads at a time: those of eight blocks of
/// a store, which are decoded beside one another.
pub(super) const VIEW_ROWS_AT_ONCE: usize = 32_768;

/// What gives the rows of a document their values a turn at a time, as
/// `RowReader::walk_turns` does: the reader of a store, or the DOM of a place
/// file.
pub(super) trait RowTurns {
    fn turns(
        &self,
        document: &mut SettingsBytecode,
        rows: &[usize],
        at_once: usize,
        visit: impl FnMut(&SettingsBytecode, &[usize]) -> Result<()>,
    ) -> Result<()>;
}

impl RowTurns for RowReader {
    fn turns(
        &self,
        document: &mut SettingsBytecode,
        rows: &[usize],
        at_once: usize,
        visit: impl FnMut(&SettingsBytecode, &[usize]) -> Result<()>,
    ) -> Result<()> {
        self.walk_turns(document, rows, at_once, visit)
    }
}

impl RowTurns for super::place_diff::DomRows<'_> {
    fn turns(
        &self,
        document: &mut SettingsBytecode,
        rows: &[usize],
        at_once: usize,
        visit: impl FnMut(&SettingsBytecode, &[usize]) -> Result<()>,
    ) -> Result<()> {
        self.walk_turns(document, rows, at_once, visit)
    }
}

/// Gives `out`, piece after piece, the text of `part` of the document
/// `values` reads, whose instances `document` holds without their values:
/// `at_once` rows at a time in the order of their lines, so that neither the
/// document nor its text is ever whole in memory.
pub(super) fn text_by_rows(
    document: &mut SettingsBytecode,
    values: &impl RowTurns,
    part: ViewPart,
    at_once: usize,
    mut out: impl FnMut(String),
) -> Result<()> {
    let mut layout = TextLayout::of(document);
    if let Some(outline) = layout.narrow(document, part)? {
        out(outline);
        return Ok(());
    }
    out(std::mem::take(&mut layout.head));
    let order = (layout.rows.iter().map(|(index, _)| *index)).collect::<Vec<_>>();
    let mut given = 0;
    values.turns(document, &order, at_once, |document, turn| {
        let rows = &layout.rows[given..given + turn.len()];
        given += turn.len();
        (layout.pieces(document, rows).into_iter()).for_each(&mut out);
        Ok(())
    })
}

/// Gives `out` the text of `part` of a store: of the document whole, or of
/// the one its reader gives the values of some rows at a time.
fn store_text(
    (mut document, reader): (SettingsBytecode, Option<RowReader>),
    part: ViewPart,
    mut out: impl FnMut(String),
) -> Result<()> {
    let Some(reader) = reader else {
        let mut layout = TextLayout::of(&document);
        out(match layout.narrow(&document, part)? {
            Some(outline) => outline,
            None => layout.whole(&document),
        });
        return Ok(());
    };
    text_by_rows(&mut document, &reader, part, VIEW_ROWS_AT_ONCE, out)
}

/// Prints the text `write` gives in pieces.
fn print_pieces(write: impl FnOnce(&mut dyn FnMut(String)) -> Result<()>) -> Result<()> {
    // A process that serves automation prints each `print!` as a line.
    if crate::app::context::automation_stdio() {
        let mut text = String::new();
        write(&mut |piece| text.push_str(&piece))?;
        print!("{text}");
        return Ok(());
    }
    write(&mut |piece| print!("{piece}"))
}

/// Gives `out` `settings_doc_to_text` of the bytes of a store file, as
/// `print_store_text` prints it. A store its rows do not give is decoded
/// whole, which says why.
pub(crate) fn store_text_of(bytes: &[u8], out: impl FnMut(String)) -> Result<()> {
    let by_rows = if crate::app::context::automation_stdio() {
        None
    } else {
        SettingsBytecode::decode_whole_by_rows(bytes).ok()
    };
    let read = match by_rows {
        Some(read) => read,
        None => (decode_settings_bytecode(bytes)?, None),
    };
    store_text(read, ViewPart::WHOLE, out)
}

/// Gives `out` the text of `part` of the document of a place file, which
/// is read from the file's DOM `at_once` rows at a time. The DOM holds no
/// value of a binary file that is its reflection default: a row states those
/// again while its turn is converted.
pub(super) fn place_text(
    path: &Path,
    part: ViewPart,
    at_once: usize,
    out: impl FnMut(String),
) -> Result<()> {
    let place = super::place_file::sparse_place_dom(path, &|_| None)?;
    let mut rows = super::place_diff::dom_rows(&place.dom, "place", None, false)?;
    rows.plan.left_out = place.elided_defaults;
    text_by_rows(&mut rows.structure(), &rows, part, at_once, out)
}

fn text_record<'a>(
    record: &'a Map<String, Value>,
    stabilize: impl FnOnce(&mut Map<String, Value>),
) -> Cow<'a, Map<String, Value>> {
    // Stabilization visits only reference objects. Ordinary fields can be
    // rendered directly, including strings large enough to dominate copying.
    let has_reference = record.values().any(|value| {
        let mut found = false;
        for_each_reference(value, &mut |_| found = true);
        found
    });
    if has_reference {
        let mut record = record.clone();
        stabilize(&mut record);
        Cow::Owned(record)
    } else {
        Cow::Borrowed(record)
    }
}

/// The text of a file for `git diff`: a store as the repository holds it, but
/// for its binary payloads, which their keys stand for, and a model or place
/// as `rbx v` prints it. Git ends the whole diff where this fails, so a file
/// that is none of these is shown as it is, or told of in one line.
pub(crate) fn vc_textconv(args: VcTextconvArgs) -> Result<()> {
    let bytes =
        fs::read(&args.file).with_context(|| format!("Failed to read {}", args.file.display()))?;
    if bytes.is_empty() {
        println!("# renium store: empty file");
        return Ok(());
    }
    if bytes.starts_with(b"<roblox") {
        let shown =
            print_pieces(|out| place_text(&args.file, ViewPart::WHOLE, VIEW_ROWS_AT_ONCE, out));
        if let Err(error) = shown {
            println!("{}", cannot_be_read(&bytes, &error));
        }
        return Ok(());
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(bytes) => {
            let bytes = bytes.into_bytes();
            let shown = crate::settings::text::text_to_show(&bytes);
            shown.unwrap_or_else(|error| cannot_be_read(&bytes, &error) + "\n")
        }
    };
    print_pieces(|out| {
        out(crate::settings::text::without_data(&text).to_string());
        Ok(())
    })
}

fn cannot_be_read(bytes: &[u8], error: &anyhow::Error) -> String {
    format!(
        "# {} bytes that cannot be read, {}: {error:#}",
        bytes.len(),
        fnv1a_hex(bytes)
    )
}

/// What `settings_doc_to_json_tree` reads of a document beside the values of
/// its instances, which a store read by its rows has whole once each Script
/// holds its RunContext.
struct ViewTree {
    children_by_parent: Vec<Vec<usize>>,
    source_paths: Vec<Option<PathBuf>>,
    paths: TreePaths,
}

impl ViewTree {
    fn of(document: &SettingsBytecode, file: &Path) -> Self {
        let children_by_parent = settings_children_by_parent(document);
        let service = document
            .instances
            .iter()
            .find(|instance| instance.parent_index.is_none())
            .map(|instance| instance.name.clone())
            .unwrap_or_default();
        let source_paths = build_editor_source_paths_by_index(
            document,
            &service,
            &super::storage::source_directory(file),
        );
        Self {
            paths: TreePaths::of(document, &service, &children_by_parent),
            children_by_parent,
            source_paths,
        }
    }

    fn roots(document: &SettingsBytecode) -> impl Iterator<Item = usize> + '_ {
        (0..document.instances.len())
            .filter(|index| document.instances[*index].parent_index.is_none())
    }

    /// The node of an instance, which holds its values in `document`, without
    /// its children.
    fn node(&self, document: &SettingsBytecode, index: usize) -> Map<String, Value> {
        let instance = &document.instances[index];
        let mut node = Map::new();
        node.insert("name".into(), json!(instance.name));
        node.insert("className".into(), json!(instance.class_name));
        node.insert("settingsId".into(), json!(instance.settings_id));
        let stabilized = |mut record: Map<String, Value>| {
            stabilize_reference_output(
                document,
                |index| self.paths.path(document, index),
                &[],
                &mut record,
            );
            Value::Object(record)
        };
        let properties = (instance.properties.iter())
            .filter(|(key, _)| key.as_str() != "Source")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect::<Map<String, Value>>();
        if !properties.is_empty() {
            node.insert("properties".into(), stabilized(properties));
        }
        if !instance.attributes.is_empty() {
            node.insert("attributes".into(), stabilized(instance.attributes.clone()));
        }
        if is_lua_source_class(&instance.class_name) {
            if let Some(source) = instance.properties.get("Source").and_then(Value::as_str) {
                node.insert("source".into(), json!(source));
            } else if let Some(Some(path)) = self.source_paths.get(index)
                && let Ok(source) = fs::read_to_string(path)
            {
                node.insert("source".into(), json!(source));
            }
        }
        node
    }

    fn build(&self, document: &SettingsBytecode, index: usize) -> Value {
        let mut node = self.node(document, index);
        let children = (self.children_by_parent[index].iter())
            .map(|kid| self.build(document, *kid))
            .collect::<Vec<_>>();
        node.insert("childCount".into(), json!(children.len()));
        if !children.is_empty() {
            node.insert("children".into(), Value::Array(children));
        }
        Value::Object(node)
    }
}

pub(crate) fn settings_doc_to_json_tree(document: &SettingsBytecode, file: &Path) -> Value {
    json_tree_of(document, file, ViewTree::roots(document))
}

fn json_tree_of(
    document: &SettingsBytecode,
    file: &Path,
    roots: impl Iterator<Item = usize>,
) -> Value {
    let tree = ViewTree::of(document, file);
    let roots = roots
        .map(|root| tree.build(document, root))
        .collect::<Vec<_>>();
    json!({
        "version": document.version,
        "instanceCount": document.instances.len(),
        "roots": roots,
    })
}

/// The text of a JSON tree whose nodes are given one at a time, each before
/// its children: a node is the text before its children and the text after
/// them, at the depth its first line is indented to where the tree is pretty.
struct JsonTreeText {
    pretty: bool,
    /// The nodes whose children are not all given: the text after them, how
    /// many are to come, and the node's depth.
    open: Vec<(String, usize, usize)>,
    text: String,
}

impl JsonTreeText {
    fn line(&mut self, depth: usize) {
        if self.pretty {
            self.text.push('\n');
            self.text.extend(std::iter::repeat_n("  ", depth));
        }
    }

    fn put(&mut self, (before, after): (String, String), children: usize, depth: usize) {
        self.text.push_str(&before);
        if children > 0 {
            self.text.push('[');
            self.line(depth + 2);
            self.open.push((after, children, depth));
            return;
        }
        while let Some((_, left, depth)) = self.open.last_mut() {
            *left -= 1;
            let (left, depth) = (*left, *depth);
            if left > 0 {
                self.text.push(',');
                self.line(depth + 2);
                break;
            }
            self.line(depth + 1);
            self.text.push(']');
            let (after, ..) = self.open.pop().unwrap_or_default();
            self.text.push_str(&after);
        }
    }
}

/// Gives `out`, piece after piece, the line `parts` prints for
/// `settings_doc_to_json_tree` of the store `reader` reads, whose instances
/// `document` holds without their values but each Script's RunContext:
/// `at_once` rows at a time in the order of the tree, so that neither the
/// document nor the tree is ever whole in memory.
pub(super) fn store_json_by_rows(
    document: &mut SettingsBytecode,
    reader: &RowReader,
    file: &Path,
    parts: &JsonParts,
    at_once: usize,
    mut out: impl FnMut(String),
) -> Result<()> {
    let tree = ViewTree::of(document, file);
    let roots = ViewTree::roots(document).collect::<Vec<_>>();
    let mut order = Vec::with_capacity(document.instances.len());
    let mut pending = (roots.iter().rev().map(|root| (*root, 2))).collect::<Vec<_>>();
    while let Some((index, depth)) = pending.pop() {
        order.push((index, depth));
        let kids = tree.children_by_parent[index].iter().rev();
        pending.extend(kids.map(|kid| (*kid, depth + 2)));
    }
    // No value of a store holds this text, drawn anew by every process, so
    // it stands in a node's text only where its children go.
    let children = format!(
        "\u{1}children:{:016x}",
        ahash::RandomState::new().hash_one(0_u8)
    );
    let children_text = serde_json::to_string(&children)?;
    let halves = |node: Map<String, Value>, depth: usize| -> Result<(String, String)> {
        let mut text = parts.text(Value::Object(node))?;
        if parts.pretty && depth > 0 {
            text = text.replace('\n', &format!("\n{}", "  ".repeat(depth)));
        }
        Ok(match text.split_once(&children_text) {
            Some((before, after)) => (before.to_string(), after.to_string()),
            None => (text, String::new()),
        })
    };
    let mut top = Map::new();
    top.insert("version".into(), json!(document.version));
    top.insert("instanceCount".into(), json!(document.instances.len()));
    top.insert(
        "roots".into(),
        if roots.is_empty() {
            json!([])
        } else {
            json!(children)
        },
    );
    let mut written = JsonTreeText {
        pretty: parts.pretty,
        open: Vec::new(),
        text: String::new(),
    };
    written.put(halves(top, 0)?, roots.len(), 0);
    let rows = order.iter().map(|(index, _)| *index).collect::<Vec<_>>();
    let mut given = 0;
    reader.walk_turns(document, &rows, at_once, |document, turn| {
        let nodes = &order[given..given + turn.len()];
        given += turn.len();
        let texts = (nodes.par_iter())
            .map(|(index, depth)| {
                let kids = tree.children_by_parent[*index].len();
                let mut node = tree.node(document, *index);
                node.insert("childCount".into(), json!(kids));
                if kids > 0 {
                    node.insert("children".into(), json!(children));
                }
                halves(node, *depth)
            })
            .collect::<Result<Vec<_>>>()?;
        for ((index, depth), halves) in nodes.iter().zip(texts) {
            written.put(halves, tree.children_by_parent[*index].len(), *depth);
        }
        out(std::mem::take(&mut written.text));
        Ok(())
    })?;
    out(written.text + "\n");
    Ok(())
}

/// Prints `settings_doc_to_json_tree` of a store file as `print_json_output`
/// prints it.
fn print_store_json(path: &Path, pretty: bool) -> Result<()> {
    let parts = crate::app::output::json_parts(pretty);
    let (mut document, reader) = if parts.is_some() {
        crate::bytecode::with_run_contexts(SettingsBytecode::read_whole_by_rows(path)?)?
    } else {
        (SettingsBytecode::read_file(path)?, None)
    };
    let (Some(parts), Some(reader)) = (parts, reader) else {
        return print_json_output(&settings_doc_to_json_tree(&document, path), pretty);
    };
    store_json_by_rows(
        &mut document,
        &reader,
        path,
        &parts,
        VIEW_ROWS_AT_ONCE,
        |piece| print!("{piece}"),
    )
}

pub(crate) fn view_command(args: ViewArgs) -> Result<()> {
    let metadata = fs::metadata(&args.file)
        .with_context(|| format!("File not found: {}", args.file.display()))?;
    let extension = args
        .file
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    if metadata.len() == 0 && extension.as_deref() == Some("renium") {
        if args.json {
            return print_json_output(
                &json!({"version": 0, "instanceCount": 0, "roots": []}),
                args.pretty,
            );
        }
        println!("# renium store: empty file");
        return Ok(());
    }
    let part = ViewPart {
        path: args.path.as_deref(),
        all: args.all || args.json,
    };
    match extension.as_deref() {
        Some("renium") if args.json && part.path.is_none() => {
            return print_store_json(&args.file, args.pretty);
        }
        Some("renium") if !args.json => {
            let read = SettingsBytecode::read_whole_by_rows(&args.file)?;
            return print_pieces(|out| store_text(read, part, out));
        }
        Some("rbxl" | "rbxlx") if !args.json => {
            return print_pieces(|out| place_text(&args.file, part, VIEW_ROWS_AT_ONCE, out));
        }
        _ => {}
    }
    let document = match extension.as_deref() {
        Some("renium") => SettingsBytecode::read_file(&args.file)?,
        Some("rbxm" | "rbxmx") => read_settings_model_document(&args.file)?,
        Some("rbxl" | "rbxlx") => super::place_diff::document(
            &super::place_file::place_dom(&args.file)?,
            "place",
            None,
            false,
        )?,
        _ => bail!(
            "Unsupported file type for {}; expected .renium, .rbxm, .rbxmx, .rbxl, or .rbxlx",
            args.file.display()
        ),
    };
    if !args.json {
        return print_pieces(|out| store_text((document, None), part, out));
    }
    let mut layout = TextLayout::of(&document);
    layout.narrow(&document, part)?;
    let roots = layout.tops(&document);
    print_json_output(
        &json_tree_of(&document, &args.file, roots.into_iter()),
        args.pretty,
    )
}

/// What a conflict of a store merge is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VcConflictKind {
    Name,
    ClassName,
    Parent,
    Property,
    Attribute,
    /// One side changed an instance the other side removed.
    Removal,
    /// An instance one side put under a parent the other side removed.
    Orphan,
    /// Moves on both sides that put instances under each other.
    Cycle,
    /// A reference to an instance the other side removed.
    Reference,
}

/// What the base and each side hold where a conflict is about values;
/// `None` where that place lacks it.
#[derive(Clone)]
pub(crate) struct VcConflictValues {
    pub(crate) base: Option<Value>,
    pub(crate) ours: Option<Value>,
    pub(crate) theirs: Option<Value>,
}

/// One conflict of a store merge.
#[derive(Clone)]
pub(crate) struct VcMergeConflict {
    /// What happened, where the values do not say it.
    pub(crate) detail: String,
    pub(crate) kind: VcConflictKind,
    /// The instance's id, as the merge uses it.
    pub(crate) settings_id: String,
    /// The row each side holds the instance in, ours first.
    pub(crate) rows: [Option<usize>; 2],
    /// The property, attribute or referring field.
    pub(crate) field: Option<String>,
    pub(crate) values: Option<VcConflictValues>,
    /// The side (`true` ours) an earlier decision this conflict hangs on
    /// took.
    pub(crate) follows: Option<bool>,
    /// Whether choosing a side settles it.
    pub(crate) decidable: bool,
    /// Whether the instance is itself one side's removal, a conflict this
    /// one is part of: keeping the instance places it, removing it leaves
    /// nothing to place.
    pub(crate) part_of_removal: bool,
    /// For a conflict that hangs on another instance (a removed parent or
    /// target): what deciding ours, then theirs, does.
    pub(crate) effects: Option<[String; 2]>,
}

impl VcMergeConflict {
    /// The text `vc-merge` prints.
    pub(crate) fn words(&self) -> String {
        let (field, Some(values)) = (self.field.as_deref().unwrap_or_default(), &self.values)
        else {
            return self.detail.clone();
        };
        let label = match self.kind {
            VcConflictKind::Property => "property",
            VcConflictKind::Attribute => "attribute",
            _ => return self.detail.clone(),
        };
        format!(
            "{label} {field}: ours={} theirs={} (base={})",
            vc_render_short(values.ours.as_ref()),
            vc_render_short(values.theirs.as_ref()),
            vc_render_short(values.base.as_ref())
        )
    }
}

/// Settles the conflicts of a store merge as the merge meets them.
pub(crate) trait VcResolve {
    /// The side a conflict takes (`true` ours), or `None` to leave it open.
    fn resolve(&mut self, conflict: &VcMergeConflict) -> Option<bool>;

    /// Hears that the decision of `by` brought back an instance the merge
    /// had removed, which overrules a decision that removed it.
    fn restored(&mut self, _settings_id: &str, _by: &VcMergeConflict) {}
}

/// The two sides a merge takes records from, ours first, and their base.
struct MergeSides<'a> {
    documents: [&'a SettingsBytecode; 3],
    ids: [HashMap<&'a str, usize>; 3],
    names: [&'a InstanceNames<'a>; 3],
}

const BASE: usize = 2;

impl<'a> MergeSides<'a> {
    fn new(documents: [&'a SettingsBytecode; 3], names: [&'a InstanceNames<'a>; 3]) -> Self {
        Self {
            ids: documents.map(settings_ids_by_index),
            documents,
            names,
        }
    }

    fn document(&self, ours: bool) -> &'a SettingsBytecode {
        self.documents[usize::from(!ours)]
    }

    fn index(&self, ours: bool, id: &str) -> Option<usize> {
        self.ids[usize::from(!ours)].get(id).copied()
    }

    /// A side's record of an instance.
    fn record(&self, ours: bool, index: usize) -> VcMergedInstance {
        merged_instance_from(self.document(ours), index)
    }

    /// A side's parent of an instance.
    fn parent_of(&self, ours: bool, id: &str) -> Option<String> {
        settings_parent_id(self.document(ours), self.index(ours, id)?)
    }

    /// Where a side holds an instance.
    fn path_on(&self, ours: bool, id: &str) -> Option<String> {
        let names = &self.names[usize::from(!ours)];
        (self.index(ours, id)).map(|index| names.path(self.document(ours), index))
    }

    /// Where a side holds an instance's parent.
    fn parent_path(&self, ours: bool, index: usize) -> Option<Value> {
        self.names[usize::from(!ours)].parent(self.document(ours), index)
    }

    fn base_parent_path(&self, index: usize) -> Option<Value> {
        self.names[BASE].parent(self.documents[BASE], index)
    }

    /// Gives a reference of a document the path of its target there.
    fn place_in(&self, side: usize, value: Option<&mut Value>) {
        let ids = &self.ids[side];
        self.names[side].place(self.documents[side], value, |id| ids.get(id).copied());
    }

    fn rows(&self, id: &str) -> [Option<usize>; 2] {
        [true, false].map(|ours| self.index(ours, id))
    }

    /// Where the first side that has an instance holds it.
    fn place(&self, id: &str) -> String {
        (self.path_on(true, id).or_else(|| self.path_on(false, id))).unwrap_or_default()
    }

    /// Where each side holds an instance.
    fn paths(&self, id: &str) -> VcConflictValues {
        VcConflictValues {
            base: None,
            ours: self.path_on(true, id).map(Value::String),
            theirs: self.path_on(false, id).map(Value::String),
        }
    }
}

struct VcMergedInstance {
    settings_id: String,
    name: String,
    class_name: String,
    parent_id: Option<String>,
    properties: Map<String, Value>,
    attributes: Map<String, Value>,
}

fn settings_ids_by_index(document: &SettingsBytecode) -> HashMap<&str, usize> {
    let mut out = HashMap::with_capacity(document.instances.len());
    for (index, instance) in document.instances.iter().enumerate() {
        out.entry(instance.settings_id.as_str()).or_insert(index);
    }
    out
}

fn settings_parent_id(document: &SettingsBytecode, index: usize) -> Option<String> {
    document.instances[index]
        .parent_index
        .and_then(|parent| document.instances.get(parent))
        .map(|parent| parent.settings_id.clone())
}

// Two branches that pulled the same Studio-created instance carry the same id,
// name, class, parent and UniqueId; differing property edits merge like any
// other three-way change instead of producing a second copy. Studio's other ids
// count from the start of each session, so two sessions give the same one.
fn vc_instance_same_identity(
    a_doc: &SettingsBytecode,
    a: usize,
    b_doc: &SettingsBytecode,
    b: usize,
) -> bool {
    let ia = &a_doc.instances[a];
    let ib = &b_doc.instances[b];
    let unique = [ia, ib].map(|instance| instance.properties.get("UniqueId"));
    ia.name == ib.name
        && ia.class_name == ib.class_name
        && settings_parent_id(a_doc, a) == settings_parent_id(b_doc, b)
        && (unique.contains(&None) || unique[0] == unique[1])
}

fn vc_render_short(value: Option<&Value>) -> String {
    match value {
        None => "none".to_string(),
        Some(value) => {
            let text = value_text(&crate::settings::held::resolve(value), Place::Row);
            if text.len() > 80 {
                format!(
                    "{}... ({} bytes)",
                    text.chars().take(60).collect::<String>(),
                    text.len()
                )
            } else {
                text
            }
        }
    }
}

struct VcMergeContext<'a> {
    resolver: &'a mut dyn VcResolve,
    sides: &'a MergeSides<'a>,
    index: usize,
    service: &'a str,
    conflicts: &'a mut Vec<VcMergeConflict>,
}

impl<'a> VcMergeContext<'a> {
    /// Our record of the instance.
    fn instance(&self) -> &'a SettingsBytecodeInstance {
        &self.sides.document(true).instances[self.index]
    }

    fn property_is_engine_state(&self, name: &str, value: &Value) -> bool {
        crate::settings::equivalence::reconciliation_property_is_engine_state(
            rbx_reflection_database::get().ok(),
            &self.instance().class_name,
            name,
            value,
        )
    }

    fn conflict(
        &self,
        kind: VcConflictKind,
        field: Option<&str>,
        values: VcConflictValues,
        detail: String,
    ) -> VcMergeConflict {
        let settings_id = self.instance().settings_id.clone();
        VcMergeConflict {
            rows: self.sides.rows(&settings_id),
            detail,
            kind,
            settings_id,
            field: field.map(str::to_string),
            values: Some(values),
            follows: None,
            decidable: true,
            part_of_removal: false,
            effects: None,
        }
    }

    /// The side a conflict takes, or `None` after recording it.
    fn settle(&mut self, conflict: VcMergeConflict) -> Option<bool> {
        let side = self.resolver.resolve(&conflict);
        if side.is_none() {
            self.conflicts.push(conflict);
        }
        side
    }

    fn merge_scalar<T: Clone + PartialEq>(
        &mut self,
        base: Option<&T>,
        ours: &T,
        theirs: &T,
        conflict: impl FnOnce(&Self) -> VcMergeConflict,
    ) -> T {
        if ours == theirs {
            return ours.clone();
        }
        if Some(ours) == base {
            return theirs.clone();
        }
        if Some(theirs) == base {
            return ours.clone();
        }
        let conflict = conflict(self);
        match self.settle(conflict) {
            Some(false) => theirs.clone(),
            _ => ours.clone(),
        }
    }

    fn merge_maps(
        &mut self,
        base: Option<&Map<String, Value>>,
        ours: &Map<String, Value>,
        theirs: &Map<String, Value>,
        label: &str,
    ) -> Map<String, Value> {
        let (class_name, nothing) = (&self.instance().class_name, Map::new());
        let (known, base) = (base.is_some(), base.unwrap_or(&nothing));
        if ours == theirs || theirs == base {
            return ours.clone();
        }
        if ours == base {
            return theirs.clone();
        }
        let mut keys: Vec<&String> = base
            .keys()
            .chain(ours.keys())
            .chain(theirs.keys())
            .collect();
        keys.sort();
        keys.dedup();
        let mut out = Map::new();
        for key in keys {
            let b = base.get(key.as_str());
            let o = ours.get(key.as_str());
            let t = theirs.get(key.as_str());
            // An instance holds the default of its class where it says none.
            let same = |one, other| {
                label == "property"
                    && reconciliation_store_property_values_equal(
                        Some(self.service),
                        class_name,
                        key,
                        one,
                        other,
                    )
            };
            let merged = if o == t {
                o.cloned()
            } else if o == b {
                t.cloned()
            } else if t == b || same(o, t) || known && same(t, b) {
                o.cloned()
            } else if known && same(o, b) {
                t.cloned()
            } else if match label {
                "property" => self.property_is_engine_state(key, o.or(t).unwrap_or(&Value::Null)),
                _ => crate::settings::equivalence::is_engine_managed_attribute(key),
            } {
                // The engine writes these itself, so a difference is not
                // an authored change on either side.
                o.cloned()
            } else {
                let kind = if label == "property" {
                    VcConflictKind::Property
                } else {
                    VcConflictKind::Attribute
                };
                let held = |value: Option<&Value>| {
                    let default = || {
                        let database = rbx_reflection_database::get().ok();
                        crate::settings::equivalence::reflection_default_settings_value(
                            database.filter(|_| label == "property")?,
                            class_name,
                            key,
                        )
                    };
                    value.cloned().or_else(default)
                };
                let mut values = [held(o), held(t), known.then(|| held(b)).flatten()];
                for (side, value) in values.iter_mut().enumerate() {
                    self.sides.place_in(side, value.as_mut());
                }
                let [ours, theirs, base] = values;
                let values = VcConflictValues { base, ours, theirs };
                let conflict = self.conflict(kind, Some(key), values, String::new());
                match self.settle(conflict) {
                    Some(false) => t.cloned(),
                    _ => o.cloned(),
                }
            };
            if let Some(value) = merged {
                out.insert(key.clone(), value);
            }
        }
        out
    }
}

struct PreparedSettingsMerge {
    base: SettingsBytecode,
    ours: SettingsBytecode,
    theirs: SettingsBytecode,
    /// The service the merged store is of.
    service: String,
}

/// The service a merge's store is of: the name of the root on the first
/// side that has one.
fn merged_store_service(documents: [&SettingsBytecode; 3]) -> String {
    documents
        .into_iter()
        .flat_map(|document| &document.instances)
        .find(|instance| instance.parent_index.is_none())
        .map(|instance| instance.name.clone())
        .unwrap_or_default()
}

fn prepare_settings_merge(
    base: &SettingsBytecode,
    ours: &SettingsBytecode,
    theirs: &SettingsBytecode,
    aligned_additions: &HashSet<String>,
) -> PreparedSettingsMerge {
    let mut base = base.clone();
    let mut ours = ours.clone();
    let mut theirs = theirs.clone();
    for document in [&mut base, &mut ours, &mut theirs] {
        for instance in &mut document.instances {
            if is_lua_source_class(&instance.class_name) {
                instance
                    .properties
                    .entry("Source".to_string())
                    .or_insert_with(|| Value::String(EXTERNAL_SOURCE_MARKER.to_string()));
            }
        }
    }
    stabilize_settings_document_references(&mut base);
    stabilize_settings_document_references(&mut ours);
    stabilize_settings_document_references(&mut theirs);
    let base_ids = settings_ids_by_index(&base);
    let ours_ids = settings_ids_by_index(&ours);
    let mut all_ids = [&base, &ours, &theirs]
        .into_iter()
        .flat_map(|document| {
            document
                .instances
                .iter()
                .map(|instance| instance.settings_id.clone())
        })
        .collect::<HashSet<_>>();
    let mut id_seed = fresh_id_start(all_ids.len());
    let mut theirs_id_remap = HashMap::new();
    let is_added = base.instances.is_empty() && store_service(&theirs).is_some();
    for (theirs_index, instance) in theirs.instances.iter().enumerate() {
        let id = &instance.settings_id;
        if is_added && let Some(twin) = built_in_twin(&ours, &theirs, theirs_index) {
            theirs_id_remap.insert(id.clone(), twin.to_string());
        } else if let Some(ours_index) = ours_ids.get(id.as_str()).copied()
            && !aligned_additions.contains(id)
            && !base_ids.contains_key(id.as_str())
            && !vc_instance_same_identity(&ours, ours_index, &theirs, theirs_index)
        {
            let fresh = next_editor_settings_id_fast(&mut all_ids, &mut id_seed);
            theirs_id_remap.insert(id.clone(), fresh);
        }
    }
    // The remap renames instances of this store. A reference into another
    // service can carry one of the renamed ids, as the id its target has in
    // its own store, and keeps it.
    let service = merged_store_service([&ours, &theirs, &base]);
    for instance in &mut theirs.instances {
        if let Some(id) = theirs_id_remap.get(&instance.settings_id) {
            instance.settings_id.clone_from(id);
        }
        remap_store_reference_ids(&mut instance.properties, &theirs_id_remap, &service);
        remap_store_reference_ids(&mut instance.attributes, &theirs_id_remap, &service);
    }
    PreparedSettingsMerge {
        base,
        ours,
        theirs,
        service,
    }
}

/// The id ours has for the service, or for an instance Roblox makes in it, that
/// both sides added a store for.
fn built_in_twin<'a>(
    ours: &'a SettingsBytecode,
    theirs: &SettingsBytecode,
    index: usize,
) -> Option<&'a str> {
    let instance = &theirs.instances[index];
    let below = instance
        .parent_index
        .map(|parent| &theirs.instances[parent]);
    let built_in = below
        .is_none_or(|parent| is_engine_managed_container(&parent.class_name, &instance.class_name));
    if !built_in {
        return None;
    }
    let twin = (ours.instances.iter()).find(|twin| {
        twin.class_name == instance.class_name && twin.parent_index.is_some() == below.is_some()
    })?;
    Some(twin.settings_id.as_str())
}

fn merged_instance_from(document: &SettingsBytecode, index: usize) -> VcMergedInstance {
    VcMergedInstance {
        settings_id: document.instances[index].settings_id.clone(),
        name: document.instances[index].name.clone(),
        class_name: document.instances[index].class_name.clone(),
        parent_id: settings_parent_id(document, index),
        properties: document.instances[index].properties.clone(),
        attributes: document.instances[index].attributes.clone(),
    }
}

/// Where decisions placed the merged records.
#[derive(Default)]
struct Placement {
    /// The side (`true` ours) each record follows once a decision placed
    /// it: an orphan's own, a restored instance's restorer's.
    follows: HashMap<String, bool>,
    /// Instances their decision left out with their removed parent; they
    /// stay out when another decision brings that parent back.
    left_out: HashSet<String>,
    /// Orphans no decision placed; each stays a conflict when another
    /// decision brings its parent back.
    undecided: BTreeSet<String>,
    /// Instances present only by a decision, taken or open: a contested
    /// removal it kept, or one it brought back. What hangs under them or refers to them is
    /// still decided as if they were removed.
    kept: HashSet<String>,
    /// The conflict whose decision placed each record, where one did.
    origins: HashMap<String, VcMergeConflict>,
    /// Instances brought back since the resolver last heard of them.
    restored: Vec<String>,
}

/// The side an orphan takes (`true` ours), with the conflict whose
/// decision chose it.
type Placed = (bool, Option<VcMergeConflict>);

/// An instance whose parent the merge left out follows the side its
/// conflict takes instead of vanishing with that parent. Where that side
/// still has the parent, the parent comes back: the other side's removal
/// loses to this side's use of it. Where that side removed the parent, the
/// instance stays where that side has it. Only an instance that side does
/// not have goes with its parent. An instance under a parent that is
/// present only by a decision is decided the same way, so its decision
/// holds whatever the parent's. `side_of` answers the side for an orphan,
/// or `None` to leave it; a restored parent follows the side that restored
/// it.
fn reattach_orphans(
    merged: &mut Vec<VcMergedInstance>,
    sides: &MergeSides<'_>,
    placement: &mut Placement,
    mut side_of: impl FnMut(&VcMergedInstance) -> Option<Placed>,
) {
    let Placement {
        follows,
        left_out,
        undecided,
        kept,
        origins,
        restored,
    } = placement;
    let mut present = merged
        .iter()
        .map(|record| record.settings_id.clone())
        .collect::<HashSet<_>>();
    let mut decide = |record: &VcMergedInstance,
                      follows: &mut HashMap<String, bool>,
                      origins: &mut HashMap<String, VcMergeConflict>| {
        if let Some(side) = follows.get(&record.settings_id) {
            return Some(*side);
        }
        let (side, origin) = side_of(record)?;
        follows.insert(record.settings_id.clone(), side);
        if let Some(origin) = origin {
            origins.insert(record.settings_id.clone(), origin);
        }
        Some(side)
    };
    // Every orphan takes its side before any parent comes back, so a parent
    // one decision brings back does not overrule another that put its
    // instance where its own side holds it, or left it out.
    let mut moves = Vec::new();
    for (index, record) in merged.iter().enumerate() {
        let Some(parent) = record
            .parent_id
            .as_ref()
            .filter(|parent| !present.contains(*parent) || kept.contains(*parent))
        else {
            continue;
        };
        let Some(side) = decide(record, follows, origins) else {
            undecided.insert(record.settings_id.clone());
            continue;
        };
        if sides.index(side, parent).is_some() {
            continue;
        }
        match sides.index(side, &record.settings_id) {
            Some(own_index) => {
                moves.push((index, settings_parent_id(sides.document(side), own_index)));
            }
            None => {
                left_out.insert(record.settings_id.clone());
            }
        }
    }
    for (index, parent) in moves {
        merged[index].parent_id = parent;
    }
    loop {
        let mut index = 0;
        // A restored parent is appended and visited in turn, so a chain of
        // removed ancestors comes back link by link.
        while index < merged.len() {
            let Some(parent) = merged[index]
                .parent_id
                .clone()
                .filter(|parent| !present.contains(parent))
            else {
                index += 1;
                continue;
            };
            let id = merged[index].settings_id.clone();
            let Some(side) = decide(&merged[index], follows, origins) else {
                index += 1;
                continue;
            };
            if let Some(parent_index) = sides.index(side, &parent) {
                present.insert(parent.clone());
                kept.insert(parent.clone());
                if let Some(origin) = origins.get(&id).cloned() {
                    origins.insert(parent.clone(), origin);
                }
                restored.push(parent.clone());
                follows.insert(parent, side);
                merged.push(sides.record(side, parent_index));
                index += 1;
            } else if let Some(own_index) = sides.index(side, &id) {
                // That side's parent of its own instance exists on that side, so
                // the next pass finds it present or restores it.
                merged[index].parent_id = settings_parent_id(sides.document(side), own_index);
            } else {
                left_out.insert(id);
                index += 1;
            }
        }
        let mut held = HashMap::<String, Vec<usize>>::new();
        for (index, record) in merged.iter().enumerate().filter(|_| !left_out.is_empty()) {
            if let Some(parent) = &record.parent_id {
                held.entry(parent.clone()).or_default().push(index);
            }
        }
        // What stands under an instance left out goes with it only where the
        // side that left it out does not have it either. One a decision of its
        // own kept brings the instance back.
        let mut placed = false;
        let mut out = left_out.iter().cloned().collect::<Vec<_>>();
        while let Some(parent) = out.pop() {
            for index in held.remove(&parent).unwrap_or_default() {
                let id = merged[index].settings_id.clone();
                if left_out.contains(&id) {
                    continue;
                }
                let own = match kept.contains(&id) {
                    true => decide(&merged[index], follows, origins),
                    false => None,
                };
                let Some(side) = own.or_else(|| follows.get(&parent).copied()) else {
                    continue;
                };
                let origin = origins
                    .get(if own.is_some() { &id } else { &parent })
                    .cloned();
                if sides.index(side, &parent).is_some() {
                    placed |= left_out.remove(&parent);
                    kept.insert(parent.clone());
                    restored.push(parent.clone());
                    follows.insert(parent.clone(), side);
                    origins.extend(origin.map(|origin| (parent.clone(), origin)));
                    continue;
                }
                follows.insert(id.clone(), side);
                origins.extend(origin.map(|origin| (id.clone(), origin)));
                match sides.index(side, &id) {
                    Some(own_index) => {
                        merged[index].parent_id =
                            settings_parent_id(sides.document(side), own_index);
                        placed = true;
                    }
                    None => {
                        left_out.insert(id.clone());
                        out.push(id);
                    }
                }
            }
        }
        if !placed {
            break;
        }
    }
}

/// What the other side removed along with an instance that a decision kept
/// stays below that one, which would be empty without it.
fn keep_what_it_holds(
    merged: &mut Vec<VcMergedInstance>,
    sides: &MergeSides<'_>,
    removals: &Removals,
    placement: &mut Placement,
) {
    for ours in [true, false] {
        let is_kept = |(id, removal): (&String, &Removal)| {
            removal.side == Some(ours) && sides.index(!ours, id).is_none()
        };
        if !removals.iter().any(is_kept) {
            continue;
        }
        let document = sides.document(ours);
        for (index, instance) in document.instances.iter().enumerate() {
            let id = &instance.settings_id;
            let went =
                |id: &str| sides.index(!ours, id).is_none() && sides.ids[BASE].contains_key(id);
            if !went(id) || removals.contains_key(id) {
                continue;
            }
            let mut above = settings_parent_id(document, index);
            while let Some(parent) = above.filter(|parent| went(parent)) {
                if let Some(removal) = removals.get(&parent) {
                    if removal.side == Some(ours) {
                        placement.follows.insert(id.clone(), ours);
                        placement.kept.insert(id.clone());
                        placement.restored.push(id.clone());
                        (placement.origins).insert(id.clone(), removal.conflict.clone());
                        merged.push(merged_instance_from(document, index));
                    }
                    break;
                }
                let at = sides.index(ours, &parent);
                above = at.and_then(|at| settings_parent_id(document, at));
            }
        }
    }
}

/// Tells the resolver which instances decisions brought back, and by
/// which conflict, since it last heard.
fn report_restores(placement: &mut Placement, resolver: &mut dyn VcResolve) {
    for id in std::mem::take(&mut placement.restored) {
        if let Some(origin) = placement.origins.get(&id) {
            resolver.restored(&id, origin);
        }
    }
}

/// The conflict of an instance whose parent the merge left out, with what
/// each side's decision does to it and to that parent.
fn orphan_conflict(
    record: &VcMergedInstance,
    sides: &MergeSides<'_>,
    removals: &Removals,
) -> VcMergeConflict {
    let parent = record.parent_id.as_deref().unwrap_or_default();
    let effect = |ours: bool| match (
        sides.path_on(ours, parent),
        sides.index(ours, &record.settings_id),
    ) {
        (Some(parent), _) => format!("keeps it, bringing {parent} back if removed"),
        (None, Some(own)) => match sides.parent_path(ours, own) {
            Some(Value::String(path)) => format!("puts it under {path}"),
            _ => "keeps it where that side holds it".to_string(),
        },
        (None, None) => "removes it".to_string(),
    };
    VcMergeConflict {
        detail: format!(
            "added under {}, deleted on the other side",
            sides.place(parent)
        ),
        kind: VcConflictKind::Orphan,
        settings_id: record.settings_id.clone(),
        rows: sides.rows(&record.settings_id),
        field: None,
        values: Some(sides.paths(parent)),
        follows: removals.get(parent).and_then(|removal| removal.side),
        decidable: true,
        part_of_removal: removals.contains_key(&record.settings_id),
        effects: Some([effect(true), effect(false)]),
    }
}

/// A removal both sides contested: the side its decision took (`true`
/// ours), or `None` while open, and its conflict.
struct Removal {
    side: Option<bool>,
    conflict: VcMergeConflict,
}

/// The removals both sides contested, by the removed instance's id.
type Removals = HashMap<String, Removal>;

/// The side an orphan takes: the decision on its own removal when it is
/// one side's removal (that conflict places it), else its conflict's.
fn orphan_side(
    resolver: &mut dyn VcResolve,
    sides: &MergeSides<'_>,
    removals: &Removals,
    record: &VcMergedInstance,
) -> Option<Placed> {
    if let Some(Removal {
        side: Some(side),
        conflict,
    }) = removals.get(&record.settings_id)
    {
        return Some((*side, Some(conflict.clone())));
    }
    let conflict = orphan_conflict(record, sides, removals);
    let side = resolver.resolve(&conflict)?;
    Some((side, Some(conflict)))
}

/// The conflict of an instance one side changed and the other removed.
/// Its values are the fields the changing side changed since the base.
fn removal_conflict(
    sides: &MergeSides<'_>,
    base_index: usize,
    edited: (bool, usize),
    source_changed: bool,
) -> VcMergeConflict {
    let ours_edited = edited.0;
    let (before, after) = changed_fields(sides, base_index, edited, source_changed);
    let id = &sides.documents[BASE].instances[base_index].settings_id;
    let keep = match sides
        .parent_of(ours_edited, id)
        .filter(|parent| sides.index(!ours_edited, parent).is_none())
        .and_then(|parent| sides.path_on(ours_edited, &parent))
    {
        Some(parent) => format!("keeps it, bringing {parent} back if removed"),
        None => "keeps it".to_string(),
    };
    let remove = "removes it unless another decision brings it back".to_string();
    VcMergeConflict {
        rows: sides.rows(id),
        detail: if ours_edited {
            "modified here but deleted on the other side"
        } else {
            "deleted here but modified on the other side"
        }
        .to_string(),
        kind: VcConflictKind::Removal,
        settings_id: id.clone(),
        field: None,
        values: Some(VcConflictValues {
            base: Some(before),
            ours: ours_edited.then(|| after.clone()),
            theirs: (!ours_edited).then_some(after),
        }),
        follows: None,
        decidable: true,
        part_of_removal: false,
        effects: Some(if ours_edited {
            [keep, remove]
        } else {
            [remove, keep]
        }),
    }
}

/// The fields of an instance one side changed since the base, as the base
/// and that side hold them: `Name`, `ClassName`, `Parent` (a path), each
/// property, `@` and each attribute, and `Source` when only its script
/// text changed.
fn changed_fields(
    sides: &MergeSides<'_>,
    base_index: usize,
    (ours, index): (bool, usize),
    source_changed: bool,
) -> (Value, Value) {
    let (old, new) = (
        &sides.documents[BASE].instances[base_index],
        &sides.document(ours).instances[index],
    );
    let mut before = Map::new();
    let mut after = Map::new();
    let mut compare = |name: String, left: Option<&Value>, right: Option<&Value>| {
        if left != right {
            before.insert(name.clone(), left.cloned().unwrap_or(Value::Null));
            after.insert(name, right.cloned().unwrap_or(Value::Null));
        }
    };
    compare(
        "Name".into(),
        Some(&json!(old.name)),
        Some(&json!(new.name)),
    );
    compare(
        "ClassName".into(),
        Some(&json!(old.class_name)),
        Some(&json!(new.class_name)),
    );
    let parent = settings_parent_id(sides.document(ours), index);
    if parent != settings_parent_id(sides.documents[BASE], base_index) {
        compare(
            "Parent".into(),
            sides.base_parent_path(base_index).as_ref(),
            sides.parent_path(ours, index).as_ref(),
        );
    }
    for (prefix, left, right) in [
        ("", &old.properties, &new.properties),
        ("@", &old.attributes, &new.attributes),
    ] {
        let mut keys = left.keys().chain(right.keys()).collect::<Vec<_>>();
        keys.sort();
        keys.dedup();
        for key in keys {
            let (left, right) = (left.get(key), right.get(key));
            let (class, is_property) = (&new.class_name, prefix.is_empty());
            let same = reconciliation_property_values_equal;
            if !is_property || !same(class, key, left, right) {
                compare(format!("{prefix}{key}"), left, right);
            }
        }
    }
    if source_changed && !after.contains_key("Source") {
        after.insert("Source".into(), json!("script text edited"));
    }
    (Value::Object(before), Value::Object(after))
}

/// The conflict of a cycle of parents; `decidable` is false for a cycle a
/// decision left behind.
fn cycle_conflict(
    merged: &[VcMergedInstance],
    cycle: &[usize],
    sides: &MergeSides<'_>,
    decidable: bool,
) -> VcMergeConflict {
    let names = cycle
        .iter()
        .map(|index| merged[*index].name.as_str())
        .collect::<Vec<_>>();
    // The id with the least value names the cycle whichever member the
    // search met first.
    let first = cycle
        .iter()
        .copied()
        .min_by(|left, right| merged[*left].settings_id.cmp(&merged[*right].settings_id))
        .unwrap_or_default();
    let record = &merged[first];
    let parent_on = |ours: bool| {
        sides
            .index(ours, &record.settings_id)
            .and_then(|index| sides.parent_path(ours, index))
    };
    VcMergeConflict {
        detail: format!(
            "Parent: combined moves create a cycle among {}",
            names.join(", ")
        ),
        kind: VcConflictKind::Cycle,
        settings_id: record.settings_id.clone(),
        rows: sides.rows(&record.settings_id),
        field: None,
        values: Some(VcConflictValues {
            base: None,
            ours: parent_on(true),
            theirs: parent_on(false),
        }),
        follows: None,
        decidable,
        part_of_removal: false,
        effects: None,
    }
}

/// The id a reference object names when it points into the store being
/// merged. A reference with a path into another service is that store's.
fn same_store_reference_id<'a>(object: &'a Map<String, Value>, service: &str) -> Option<&'a str> {
    if reference_leads_out_of(object, service) {
        return None;
    }
    object
        .get("settingsId")
        .or_else(|| object.get("instanceId"))
        .and_then(Value::as_str)
}

/// The references of the merged store that name an instance it does not
/// hold, as (referring id, target id).
fn dangling_references(merged: &[VcMergedInstance], service: &str) -> HashSet<(String, String)> {
    let present = merged
        .iter()
        .map(|record| record.settings_id.as_str())
        .collect::<HashSet<_>>();
    let mut dangling = HashSet::new();
    for record in merged {
        for value in record.properties.values().chain(record.attributes.values()) {
            for_each_reference(value, &mut |object| {
                if let Some(target) = same_store_reference_id(object, service)
                    && !present.contains(target)
                {
                    dangling.insert((record.settings_id.clone(), target.to_string()));
                }
            });
        }
    }
    dangling
}

/// The references one side holds to instances it has, as (referring id,
/// target id).
fn valid_references(side: &SettingsBytecode, service: &str, valid: &mut HashSet<(String, String)>) {
    let ids = settings_ids_by_index(side);
    for instance in &side.instances {
        for value in instance
            .properties
            .values()
            .chain(instance.attributes.values())
        {
            for_each_reference(value, &mut |object| {
                if let Some(target) = same_store_reference_id(object, service)
                    && ids.contains_key(target)
                {
                    valid.insert((instance.settings_id.clone(), target.to_string()));
                }
            });
        }
    }
}

/// The conflict of a reference to an instance the other side removed.
fn reference_conflict(
    referring: &str,
    field: &str,
    target: &str,
    sides: &MergeSides<'_>,
    follows: Option<bool>,
) -> VcMergeConflict {
    VcMergeConflict {
        detail: format!(
            "{field}: refers to {}, removed on the other side",
            sides.place(target)
        ),
        kind: VcConflictKind::Reference,
        settings_id: referring.to_string(),
        rows: sides.rows(referring),
        field: Some(field.to_string()),
        values: Some(sides.paths(target)),
        follows,
        decidable: true,
        part_of_removal: false,
        effects: Some([true, false].map(|ours| match sides.path_on(ours, target) {
            Some(path) => format!("keeps {field}, bringing {path} back if removed"),
            None => format!("clears {field}"),
        })),
    }
}

/// What the settlement of references decided, by (referring id, field,
/// target id): the side each one's conflict took, or `None` when it is
/// open.
type ReferenceDecisions = HashMap<(String, String, String), Option<bool>>;

/// What settling references needs beyond the merge's sides.
struct ReferenceSettlement<'a> {
    sides: &'a MergeSides<'a>,
    removals: &'a Removals,
    placement: &'a mut Placement,
    resolver: &'a mut dyn VcResolve,
    decided: ReferenceDecisions,
}

impl ReferenceSettlement<'_> {
    /// Whether an instance only side `ours` has is present by a decision for it.
    fn kept_by(&self, ours: bool, id: &str) -> bool {
        let removal = || self.removals.get(id)?.side;
        self.placement.kept.contains(id)
            && self.sides.index(!ours, id).is_none()
            && self.placement.follows.get(id).copied().or_else(removal) == Some(ours)
    }

    /// The side a reference's conflict takes, asked once per reference.
    /// Between two instances kept for one side it is that side's.
    fn side(&mut self, referring: &str, field: &str, target: &str) -> Option<bool> {
        let both = |ours: &bool| self.kept_by(*ours, referring) && self.kept_by(*ours, target);
        if let Some(ours) = [true, false].into_iter().find(both) {
            return Some(ours);
        }
        let key = (referring.to_string(), field.to_string(), target.to_string());
        if let Some(side) = self.decided.get(&key) {
            return *side;
        }
        let conflict = reference_conflict(
            referring,
            field,
            target,
            self.sides,
            self.placement.follows.get(referring).copied(),
        );
        let side = self.resolver.resolve(&conflict);
        self.decided.insert(key, side);
        side
    }
}

/// A merge can remove an instance one side still refers to: one side deletes
/// it, the other adds a reference to it, and no field was changed on both
/// sides. The reference's conflict decides: the instance comes back when the
/// side it takes still has it, and the reference is cleared when that side
/// removed it; an open one stays a conflict. A reference to an instance
/// present only by a decision is decided the same way, so its decision
/// holds whatever the instance's. A restored instance's own references
/// follow the side that restored it. A reference that was already broken
/// on the side it came from is not the merge's doing and stays as it is.
fn settle_references_to_removed_instances(
    merged: &mut Vec<VcMergedInstance>,
    settlement: &mut ReferenceSettlement<'_>,
    conflicts: &mut Vec<VcMergeConflict>,
) {
    let Some(service) = merged
        .iter()
        .find(|record| record.parent_id.is_none())
        .map(|record| record.name.clone())
    else {
        return;
    };
    if settlement.placement.kept.is_empty() && dangling_references(merged, &service).is_empty() {
        return;
    }
    let sides = settlement.sides;
    let mut broken_by_merge = HashSet::new();
    for ours in [true, false] {
        valid_references(sides.document(ours), &service, &mut broken_by_merge);
    }
    // A restored instance can itself refer to a removed one.
    let dangling = loop {
        let dangling = dangling_references(merged, &service);
        let mut present = merged
            .iter()
            .map(|record| record.settings_id.clone())
            .collect::<HashSet<_>>();
        let mut restored = Vec::new();
        for record in merged.iter() {
            for (field, value) in record.properties.iter().chain(&record.attributes) {
                for_each_reference(value, &mut |object| {
                    let Some(target) = same_store_reference_id(object, &service) else {
                        return;
                    };
                    let pair = (record.settings_id.clone(), target.to_string());
                    if !broken_by_merge.contains(&pair)
                        || !dangling.contains(&pair) && !settlement.placement.kept.contains(target)
                    {
                        return;
                    }
                    let referring = record.settings_id.as_str();
                    if let Some(side) = settlement.side(referring, field, target)
                        && let Some(index) = sides.index(side, target)
                        && present.insert(target.to_string())
                    {
                        restored.push((
                            side,
                            index,
                            reference_conflict(referring, field, target, sides, Some(side)),
                        ));
                    }
                });
            }
        }
        if restored.is_empty() {
            break dangling;
        }
        for (side, index, origin) in restored {
            let record = sides.record(side, index);
            let placement = &mut *settlement.placement;
            placement.follows.insert(record.settings_id.clone(), side);
            placement.kept.insert(record.settings_id.clone());
            placement.restored.push(record.settings_id.clone());
            placement.origins.insert(record.settings_id.clone(), origin);
            merged.push(record);
        }
        let removals = settlement.removals;
        let resolver = &mut *settlement.resolver;
        reattach_orphans(merged, sides, settlement.placement, |record| {
            orphan_side(resolver, sides, removals, record)
        });
        report_restores(settlement.placement, &mut *settlement.resolver);
    };
    for record in merged.iter_mut() {
        let referring = record.settings_id.clone();
        for (field, value) in record
            .properties
            .iter_mut()
            .chain(record.attributes.iter_mut())
        {
            for_each_reference_mut(value, &mut |object| {
                let Some(target) = same_store_reference_id(object, &service).map(str::to_string)
                else {
                    return;
                };
                let pair = (referring.clone(), target.clone());
                if !broken_by_merge.contains(&pair)
                    || !dangling.contains(&pair) && !settlement.placement.kept.contains(&target)
                {
                    return;
                }
                match settlement.side(&referring, field, &target) {
                    Some(side) if sides.index(side, &target).is_none() => {
                        for selector in SETTINGS_REFERENCE_SELECTOR_KEYS {
                            object.remove(selector);
                        }
                    }
                    Some(_) => {}
                    None => conflicts.push(reference_conflict(
                        &referring,
                        field,
                        &target,
                        sides,
                        settlement.placement.follows.get(&referring).copied(),
                    )),
                }
            });
        }
    }
    if !settlement.placement.kept.is_empty() {
        refer_to_what_a_decision_kept(merged, settlement, &service);
    }
}

/// Whether the value of a reference names nothing.
pub(crate) fn names_nothing(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::Object(reference)) => {
            let mut selectors = SETTINGS_REFERENCE_SELECTOR_KEYS.iter();
            !selectors.any(|selector| reference.contains_key(*selector))
        }
        Some(_) => false,
    }
}

/// A side that removed an instance refers to nothing where it referred to it,
/// which is no change of its own. Where a decision for the other side keeps
/// the instance, that side's references to it come back too.
fn refer_to_what_a_decision_kept(
    merged: &mut [VcMergedInstance],
    settlement: &ReferenceSettlement<'_>,
    service: &str,
) {
    let sides = settlement.sides;
    for record in merged {
        for ours in [true, false] {
            let rows = [ours, !ours].map(|side| {
                let row = sides.index(side, &record.settings_id)?;
                Some(&sides.document(side).instances[row])
            });
            let [Some(has), Some(lacks)] = rows else {
                continue;
            };
            for (has, lacks, now) in [
                (&has.properties, &lacks.properties, &mut record.properties),
                (&has.attributes, &lacks.attributes, &mut record.attributes),
            ] {
                for (field, value) in has {
                    let mut kept = false;
                    for_each_reference(value, &mut |object| {
                        let target = same_store_reference_id(object, service);
                        kept |= target.is_some_and(|id| settlement.kept_by(ours, id));
                    });
                    if kept && names_nothing(lacks.get(field)) && names_nothing(now.get(field)) {
                        now.insert(field.clone(), value.clone());
                    }
                }
            }
        }
    }
}

/// Siblings of one name are told apart by their order, so what came back to
/// a store stands before what the store as it was, `held`, does not have.
fn put_new_last(records: &mut [VcMergedInstance], held: &SettingsBytecode) {
    let held = settings_ids_by_index(held);
    records.sort_by_key(|record| {
        let at = held.get(record.settings_id.as_str());
        at.copied().unwrap_or(usize::MAX)
    });
}

/// Puts instances a merge removed from a store back into it, with the
/// ancestors the merged store lacks. `source` is the store as the merge's
/// base had it, so the instances return under the ids the merged stores use
/// for them.
pub(crate) fn restore_removed_instances(
    merged: &SettingsBytecode,
    source: &SettingsBytecode,
    settings_ids: &HashSet<String>,
) -> SettingsBytecode {
    let mut records = (0..merged.instances.len())
        .map(|index| merged_instance_from(merged, index))
        .collect::<Vec<_>>();
    let mut present = merged
        .instances
        .iter()
        .map(|instance| instance.settings_id.as_str())
        .collect::<HashSet<_>>();
    for (index, instance) in source.instances.iter().enumerate() {
        if settings_ids.contains(&instance.settings_id)
            && present.insert(instance.settings_id.as_str())
        {
            records.push(merged_instance_from(source, index));
        }
    }
    let names = InstanceNames::default();
    let sides = MergeSides::new([source; 3], [&names; 3]);
    reattach_orphans(&mut records, &sides, &mut Placement::default(), |_| {
        Some((true, None))
    });
    put_new_last(&mut records, source);
    for record in &mut records {
        if is_lua_source_class(&record.class_name) {
            record
                .properties
                .entry("Source".to_string())
                .or_insert_with(|| Value::String(EXTERNAL_SOURCE_MARKER.to_string()));
        }
    }
    finish_settings_merge(
        records,
        merged.version,
        Vec::new(),
        (&HashSet::new(), |_| None),
    )
    .0
}

fn parent_cycles(instances: &[VcMergedInstance]) -> Vec<Vec<usize>> {
    let index_by_id = instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.as_str(), index))
        .collect::<HashMap<_, _>>();
    let mut state = vec![0u8; instances.len()];
    let mut path_positions = vec![0; instances.len()];
    let mut path = Vec::new();
    let mut cycles = Vec::new();
    for start in 0..instances.len() {
        let mut current = Some(start);
        while let Some(index) = current {
            match state[index] {
                0 => {
                    state[index] = 1;
                    path_positions[index] = path.len();
                    path.push(index);
                    current = instances[index]
                        .parent_id
                        .as_deref()
                        .and_then(|parent| index_by_id.get(parent))
                        .copied();
                }
                1 => {
                    cycles.push(path[path_positions[index]..].to_vec());
                    break;
                }
                _ => break,
            }
        }
        for index in path.drain(..) {
            state[index] = 2;
        }
    }
    cycles
}

/// Breaks the cycles combined moves made. A cycle whose conflict takes a
/// side gets that side's parents; a cycle still standing after that, or one
/// left open, is a conflict and its first member moves to the root.
fn resolve_parent_cycles(
    merged: &mut [VcMergedInstance],
    sides: &MergeSides<'_>,
    placement: &mut Placement,
    resolver: &mut dyn VcResolve,
    conflicts: &mut Vec<VcMergeConflict>,
) {
    let cycles = parent_cycles(merged);
    if cycles.is_empty() {
        return;
    }
    let members = |merged: &[VcMergedInstance], cycle: &[usize]| {
        cycle
            .iter()
            .map(|index| merged[*index].settings_id.clone())
            .collect::<BTreeSet<_>>()
    };
    let mut open = Vec::new();
    let mut decided = false;
    for cycle in &cycles {
        let conflict = cycle_conflict(merged, cycle, sides, true);
        let Some(side) = resolver.resolve(&conflict) else {
            open.push((members(merged, cycle), conflict));
            continue;
        };
        decided = true;
        for index in cycle {
            let id = merged[*index].settings_id.clone();
            if let Some(own_index) = sides.index(side, &id) {
                merged[*index].parent_id = settings_parent_id(sides.document(side), own_index);
            }
            placement.follows.insert(id.clone(), side);
            placement.origins.insert(id, conflict.clone());
        }
    }
    let remaining = if decided {
        parent_cycles(merged)
    } else {
        cycles
    };
    let root_id = merged
        .iter()
        .find(|instance| instance.parent_id.is_none())
        .map(|instance| instance.settings_id.clone());
    for cycle in remaining {
        let found = members(merged, &cycle);
        let conflict = match open.iter().position(|(ids, _)| *ids == found) {
            Some(position) => open.swap_remove(position).1,
            None => cycle_conflict(merged, &cycle, sides, false),
        };
        conflicts.push(conflict);
        merged[cycle[0]].parent_id.clone_from(&root_id);
    }
}

/// Orders the merged records into a store. The instances in `orphans.0`
/// stay out with what hangs under them; an instance whose parent is missing
/// is left out, and `orphans.1` gives its conflict, or `None` when a
/// decision left it out on purpose.
fn finish_settings_merge(
    mut merged: Vec<VcMergedInstance>,
    version: u8,
    mut conflicts: Vec<VcMergeConflict>,
    orphans: (
        &HashSet<String>,
        impl FnMut(&VcMergedInstance) -> Option<VcMergeConflict>,
    ),
) -> (SettingsBytecode, Vec<VcMergeConflict>) {
    let (left_out, mut orphan) = orphans;
    let index_by_id = merged
        .iter()
        .enumerate()
        .map(|(index, record)| (record.settings_id.clone(), index))
        .collect::<HashMap<_, _>>();
    let mut children: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    for (index, record) in merged.iter().enumerate() {
        if left_out.contains(&record.settings_id) {
            continue;
        }
        match record
            .parent_id
            .as_deref()
            .and_then(|parent| index_by_id.get(parent))
        {
            Some(parent_index) => children.entry(Some(*parent_index)).or_default().push(index),
            None if record.parent_id.is_none() => children.entry(None).or_default().push(index),
            None => conflicts.extend(orphan(record)),
        }
    }
    let mut instances = Vec::new();
    let mut output_indices = HashMap::new();
    let mut stack = children
        .get(&None)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .rev()
        .collect::<Vec<_>>();
    while let Some(index) = stack.pop() {
        let parent_index = merged[index]
            .parent_id
            .as_deref()
            .and_then(|parent| index_by_id.get(parent))
            .and_then(|parent| output_indices.get(parent))
            .copied();
        output_indices.insert(index, instances.len());
        let record = &mut merged[index];
        instances.push(SettingsBytecodeInstance {
            settings_id: std::mem::take(&mut record.settings_id),
            name: std::mem::take(&mut record.name),
            class_name: std::mem::take(&mut record.class_name),
            parent_index,
            properties: std::mem::take(&mut record.properties),
            attributes: std::mem::take(&mut record.attributes),
        });
        if let Some(child_indices) = children.get(&Some(index)) {
            stack.extend(child_indices.iter().rev().copied());
        }
    }
    let indices_by_id = instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.clone(), index))
        .collect::<HashMap<_, _>>();
    let service = instances
        .iter()
        .find(|instance| instance.parent_index.is_none())
        .map(|instance| instance.name.clone())
        .unwrap_or_default();
    instances.par_iter_mut().for_each(|instance| {
        for values in [&mut instance.properties, &mut instance.attributes] {
            reindex_store_reference_indices(values, &indices_by_id, &service);
            values.share();
        }
    });
    (SettingsBytecode { version, instances }, conflicts)
}

pub(crate) fn merge_settings_documents(
    base: &SettingsBytecode,
    ours: &SettingsBytecode,
    theirs: &SettingsBytecode,
    resolver: &mut dyn VcResolve,
) -> (SettingsBytecode, Vec<VcMergeConflict>) {
    let none = HashSet::new();
    let names = <[InstanceNames; 3]>::default();
    let names = names.each_ref();
    merge_aligned_settings_documents(base, ours, theirs, resolver, names, (&none, &none), &none)
}

// Reconciliation has already matched live/file identities. Unlike independently
// created Git IDs, different values on a matched addition must not create a copy.
pub(crate) fn merge_aligned_settings_documents(
    base: &SettingsBytecode,
    ours: &SettingsBytecode,
    theirs: &SettingsBytecode,
    resolver: &mut dyn VcResolve,
    names: [&InstanceNames<'_>; 3],
    source_changes: (&HashSet<String>, &HashSet<String>),
    aligned_additions: &HashSet<String>,
) -> (SettingsBytecode, Vec<VcMergeConflict>) {
    merge_prepared_settings_documents(
        prepare_settings_merge(base, ours, theirs, aligned_additions),
        names,
        resolver,
        source_changes.0,
        source_changes.1,
    )
}

fn merge_prepared_settings_documents(
    prepared: PreparedSettingsMerge,
    names: [&InstanceNames<'_>; 3],
    resolver: &mut dyn VcResolve,
    ours_source_changes: &HashSet<String>,
    theirs_source_changes: &HashSet<String>,
) -> (SettingsBytecode, Vec<VcMergeConflict>) {
    let PreparedSettingsMerge {
        base,
        ours,
        theirs,
        service,
    } = prepared;
    let version = ours.version.max(theirs.version);
    let base = &base;
    let ours = &ours;
    let theirs = &theirs;
    let mut conflicts: Vec<VcMergeConflict> = Vec::new();

    let mut merged: Vec<VcMergedInstance> = Vec::new();
    let mut merged_ids: HashSet<&str> = HashSet::new();
    let mut removals = Removals::new();
    let sides = MergeSides::new([ours, theirs, base], names);
    let base_ids = &sides.ids[BASE];

    for (ours_index, instance) in ours.instances.iter().enumerate() {
        let id = &instance.settings_id;
        if merged_ids.contains(id.as_str()) {
            continue;
        }
        match (base_ids.get(id.as_str()).copied(), sides.index(false, id)) {
            (base_index, Some(theirs_index)) => {
                let base_inst = base_index.map(|index| &base.instances[index]);
                let theirs_inst = &theirs.instances[theirs_index];
                let mut merge_context = VcMergeContext {
                    resolver: &mut *resolver,
                    sides: &sides,
                    index: ours_index,
                    service: &service,
                    conflicts: &mut conflicts,
                };
                let texts = |pick: fn(&SettingsBytecodeInstance) -> &String| VcConflictValues {
                    base: base_inst.map(|base| json!(pick(base))),
                    ours: Some(json!(pick(instance))),
                    theirs: Some(json!(pick(theirs_inst))),
                };
                let name = merge_context.merge_scalar(
                    base_inst.map(|instance| &instance.name),
                    &instance.name,
                    &theirs_inst.name,
                    |context| {
                        context.conflict(
                            VcConflictKind::Name,
                            None,
                            texts(|instance| &instance.name),
                            format!("Name: ours={} theirs={}", instance.name, theirs_inst.name),
                        )
                    },
                );
                let class_name = merge_context.merge_scalar(
                    base_inst.map(|instance| &instance.class_name),
                    &instance.class_name,
                    &theirs_inst.class_name,
                    |context| {
                        context.conflict(
                            VcConflictKind::ClassName,
                            None,
                            texts(|instance| &instance.class_name),
                            format!(
                                "ClassName: ours={} theirs={}",
                                instance.class_name, theirs_inst.class_name
                            ),
                        )
                    },
                );
                let ours_parent = settings_parent_id(ours, ours_index);
                let base_parent = base_index.map(|index| settings_parent_id(base, index));
                let theirs_parent = settings_parent_id(theirs, theirs_index);
                let parent_id = merge_context.merge_scalar(
                    base_parent.as_ref(),
                    &ours_parent,
                    &theirs_parent,
                    |context| {
                        context.conflict(
                            VcConflictKind::Parent,
                            None,
                            VcConflictValues {
                                base: base_index.and_then(|index| sides.base_parent_path(index)),
                                ours: sides.parent_path(true, ours_index),
                                theirs: sides.parent_path(false, theirs_index),
                            },
                            "Parent: moved to different parents on both sides".to_string(),
                        )
                    },
                );
                let mut properties = merge_context.merge_maps(
                    base_inst.map(|instance| &instance.properties),
                    &instance.properties,
                    &theirs_inst.properties,
                    "property",
                );
                if instance.class_name != theirs_inst.class_name {
                    let mut sides = [instance, theirs_inst].into_iter();
                    let is = sides.find(|side| side.class_name == class_name);
                    keep_fields_of(&class_name, &mut properties, is.map(|is| &is.properties));
                }
                let attributes = merge_context.merge_maps(
                    base_inst.map(|instance| &instance.attributes),
                    &instance.attributes,
                    &theirs_inst.attributes,
                    "attribute",
                );
                merged.push(VcMergedInstance {
                    settings_id: id.clone(),
                    name,
                    class_name,
                    parent_id,
                    properties,
                    attributes,
                });
                merged_ids.insert(id);
            }
            (Some(base_index), None) => {
                if store_instances_equal(Some(&service), base, base_index, ours, ours_index)
                    && !ours_source_changes.contains(id)
                {
                    continue;
                }
                let conflict = removal_conflict(
                    &sides,
                    base_index,
                    (true, ours_index),
                    ours_source_changes.contains(id),
                );
                let side = resolver.resolve(&conflict);
                removals.insert(
                    id.clone(),
                    Removal {
                        side,
                        conflict: conflict.clone(),
                    },
                );
                if side.is_none() {
                    conflicts.push(conflict);
                }
                if side != Some(false) {
                    merged.push(merged_instance_from(ours, ours_index));
                    merged_ids.insert(id);
                }
            }
            (None, _) => {
                merged.push(merged_instance_from(ours, ours_index));
                merged_ids.insert(id);
            }
        }
    }

    for (theirs_index, instance) in theirs.instances.iter().enumerate() {
        let id = &instance.settings_id;
        if sides.index(true, id).is_some() {
            continue;
        }
        if let Some(base_index) = base_ids.get(id.as_str()).copied() {
            if store_instances_equal(Some(&service), base, base_index, theirs, theirs_index)
                && !theirs_source_changes.contains(id)
            {
                continue;
            }
            let conflict = removal_conflict(
                &sides,
                base_index,
                (false, theirs_index),
                theirs_source_changes.contains(id),
            );
            let side = resolver.resolve(&conflict);
            removals.insert(
                id.clone(),
                Removal {
                    side,
                    conflict: conflict.clone(),
                },
            );
            match side {
                Some(true) => {}
                Some(false) => {
                    merged.push(merged_instance_from(theirs, theirs_index));
                    merged_ids.insert(id);
                }
                None => conflicts.push(conflict),
            }
            continue;
        }
        merged.push(merged_instance_from(theirs, theirs_index));
        merged_ids.insert(id);
    }

    let mut placement = Placement {
        kept: (removals.keys())
            .filter(|id| merged_ids.contains(id.as_str()))
            .cloned()
            .collect(),
        ..Placement::default()
    };
    keep_what_it_holds(&mut merged, &sides, &removals, &mut placement);
    reattach_orphans(&mut merged, &sides, &mut placement, |record| {
        orphan_side(&mut *resolver, &sides, &removals, record)
    });
    report_restores(&mut placement, &mut *resolver);
    // Breaking a cycle moves an instance to the decided side's parent, which
    // the merge may have removed, and restoring a removed parent can close a
    // cycle; the two steps repeat until neither applies. Every round but the
    // last restores an instance of a side, which bounds the rounds.
    for _ in 0..=ours.instances.len() + theirs.instances.len() {
        if parent_cycles(&merged).is_empty() {
            break;
        }
        resolve_parent_cycles(
            &mut merged,
            &sides,
            &mut placement,
            &mut *resolver,
            &mut conflicts,
        );
        reattach_orphans(&mut merged, &sides, &mut placement, |record| {
            orphan_side(&mut *resolver, &sides, &removals, record)
        });
        report_restores(&mut placement, &mut *resolver);
    }
    let mut settlement = ReferenceSettlement {
        sides: &sides,
        removals: &removals,
        placement: &mut placement,
        resolver,
        decided: HashMap::new(),
    };
    settle_references_to_removed_instances(&mut merged, &mut settlement, &mut conflicts);
    let is_open = |id| (removals.get(id)).is_some_and(|removal| removal.side.is_none());
    if !placement.kept.iter().all(is_open) {
        put_new_last(&mut merged, base);
    }
    let Placement {
        follows,
        left_out,
        undecided,
        ..
    } = &placement;
    let present = merged
        .iter()
        .map(|record| record.settings_id.as_str())
        .collect::<HashSet<_>>();
    // An orphan whose parent another decision brought back is still its
    // own conflict; one whose parent stays out is reported as it is left.
    conflicts.extend(
        merged
            .iter()
            .filter(|record| {
                undecided.contains(&record.settings_id)
                    && !follows.contains_key(&record.settings_id)
                    && record
                        .parent_id
                        .as_deref()
                        .is_some_and(|parent| present.contains(parent))
            })
            .map(|record| orphan_conflict(record, &sides, &removals)),
    );
    finish_settings_merge(
        merged,
        version,
        conflicts,
        (left_out, |record: &VcMergedInstance| {
            (!follows.contains_key(&record.settings_id))
                .then(|| orphan_conflict(record, &sides, &removals))
        }),
    )
}

fn stabilize_settings_document_references(document: &mut SettingsBytecode) {
    let ids = document
        .instances
        .iter()
        .map(|instance| instance.settings_id.clone())
        .collect::<Vec<_>>();
    document.instances.par_iter_mut().for_each(|instance| {
        stabilize_record_references(&mut instance.properties, &ids);
        stabilize_record_references(&mut instance.attributes, &ids);
    });
}

fn read_settings_doc_or_empty(path: &Path, label: &str) -> Result<SettingsBytecode> {
    let metadata = fs::metadata(path)
        .with_context(|| format!("Failed to stat {label} file {}", path.display()))?;
    if metadata.len() == 0 {
        return Ok(SettingsBytecode {
            version: SETTINGS_BINARY_VERSION,
            instances: Vec::new(),
        });
    }
    SettingsBytecode::read_file(path)
        .with_context(|| format!("Failed to read {label} file {}", path.display()))
}

pub(super) fn is_revision(folder: &Path, name: &str) -> bool {
    git_command("git")
        .args([
            "rev-parse",
            "--quiet",
            "--verify",
            &format!("{name}^{{commit}}"),
        ])
        .current_dir(folder)
        .output()
        .is_ok_and(|output| output.status.success())
}

/// The commit two revisions of the project parted at.
pub(super) fn merge_base(project: Option<&Path>, one: &str, other: &str) -> Result<String> {
    let root = crate::project::config::load_project(project, None)?.root;
    let output = git_command("git")
        .args(["merge-base", one, other])
        .current_dir(root)
        .output()
        .context("Could not run git")?;
    anyhow::ensure!(
        output.status.success(),
        "Git finds no commit that {one} and {other} share; both must be Git revisions of this project"
    );
    let commit = String::from_utf8_lossy(&output.stdout);
    Ok(commit.trim().chars().take(12).collect())
}

/// The id of the commit a revision names.
pub(crate) fn commit_id(root: &Path, revision: &str) -> Result<String> {
    let commit = format!("{revision}^{{commit}}");
    let asked = ["rev-parse", "--verify", &commit].map(str::to_string);
    let id = run_git_checked("git", &asked, root);
    let id = id.ok().with_context(|| {
        format!(
            "{revision} is no place file, project folder, place of this project or Git revision"
        )
    })?;
    Ok(id)
}

/// Where a project lies in its Git repository.
pub(crate) struct Repository {
    top: PathBuf,
    inside: String,
}

/// Whether a file is a store as text.
fn is_text(file: &Path) -> bool {
    fs::read(file).is_ok_and(|bytes| crate::settings::text::is_text_store(&bytes))
}

const HOLDS_NO_PROJECT: &str = "does not hold this project";
/// The project file of an empty project, told from every written one by its
/// comment.
const NO_PROJECT: &str = "{\"schemaVersion\": 1} // the commit holds no project\n";

impl Repository {
    pub(crate) fn of(root: &Path) -> Result<Self> {
        let asked = ["rev-parse", "--show-toplevel", "--show-prefix"].map(str::to_string);
        let told = run_git_checked("git", &asked, root)?;
        let mut lines = told.lines();
        let mut line = || lines.next().unwrap_or_default().to_string();
        Ok(Self {
            top: PathBuf::from(line()),
            inside: line(),
        })
    }

    /// Puts the project's files as a commit holds them in `folder`, where the
    /// files of another one may stand from an earlier call.
    pub(crate) fn checkout(&self, commit: &str, folder: &Path) -> Result<()> {
        let index = folder.join(".renium").join("index");
        fs::create_dir_all(index.with_file_name(""))?;
        let project = self.top.join(&self.inside);
        let git = |arguments: &[&str]| {
            let mut command = git_command("git");
            command
                .args(arguments)
                .current_dir(&self.top)
                .env("GIT_INDEX_FILE", &index)
                .env(git_filter::PROJECT_FOLDER, &project);
            git_filter::ended(command.output())
        };
        let tree = format!("{commit}:{}", self.inside);
        let to = format!("--work-tree={}", folder.display());
        // The first time Git writes the stores as their texts.
        let raw = !index.exists() && git_filter::is_filtered(&project, &self.top);
        let filter = match raw {
            true => &["-c", "filter.renium.process="][..],
            false => &[],
        };
        let whole = ["-c", "core.sparseCheckout=false", "read-tree"];
        let whole = [&[&*to], filter, &whole, &["--reset", "-u", &tree]].concat();
        let (written, changed) = rayon::join(
            || git(&whole),
            || raw.then(|| self.changed_stores(commit)).flatten(),
        );
        if written.is_err() {
            git(&["rev-parse", "--verify", &tree])
                .with_context(|| format!("{commit} {HOLDS_NO_PROJECT}"))?;
        }
        written?;
        match raw {
            true => self.write_stores(folder, changed.as_ref()),
            false => Ok(()),
        }
    }

    /// The stores that differ between a commit and the working tree.
    fn changed_stores(&self, commit: &str) -> Option<HashSet<String>> {
        let asked = ["diff-index", "--name-only", "--relative", "-z", commit];
        let asked = [&asked[..], &["--", "*.renium"]].concat();
        let asked = asked.into_iter().map(str::to_string).collect::<Vec<_>>();
        let listed = run_git_bytes("git", &asked, &self.top.join(&self.inside)).ok()?;
        let listed = String::from_utf8(listed).ok()?;
        let stores = listed.split_terminator('\0').map(str::to_string);
        Some(stores.collect())
    }

    /// Gives the stores Git wrote as texts to `folder` their own form. Those
    /// that did not change stand in the working tree in it.
    fn write_stores(&self, folder: &Path, changed: Option<&HashSet<String>>) -> Result<()> {
        let files = walkdir::WalkDir::new(folder).into_iter().flatten();
        let stores = files.filter(|file| file.path().extension() == Some("renium".as_ref()));
        stores.par_bridge().try_for_each(|store| {
            let store = store.path();
            if !is_text(store) {
                return Ok(());
            }
            let inside = store.strip_prefix(folder)?;
            let own = self.top.join(&self.inside).join(inside);
            let name = inside.to_string_lossy().replace('\\', "/");
            let same = changed.is_some_and(|changed| !changed.contains(&name));
            if same && fs::copy(&own, store).is_ok() {
                return Ok(());
            }
            git_filter::write_store(store, &own.to_string_lossy())
        })
    }

    /// `checkout` for a comparison, where a commit from before the project
    /// began, such as that of a README, stands for an empty project.
    pub(crate) fn checkout_or_empty(&self, commit: &str, folder: &Path) -> Result<()> {
        let file = folder.join(PROJECT_FILE_NAME);
        if fs::read(&file).is_ok_and(|text| text == NO_PROJECT.as_bytes()) {
            fs::remove_file(&file)?;
        }
        match self.checkout(commit, folder) {
            Err(error) if error.to_string().ends_with(HOLDS_NO_PROJECT) => {
                fs::remove_dir_all(folder)?;
                fs::create_dir_all(folder)?;
            }
            written => written?,
        }
        if crate::project::config::own_project_file(folder)?.is_none() {
            fs::write(file, NO_PROJECT)?;
        }
        Ok(())
    }
}

/// Puts the project's files as the commit `revision` holds them in `folder`.
pub(super) fn checkout_revision(
    project: Option<&Path>,
    revision: &str,
    folder: &Path,
) -> Result<()> {
    let root = crate::project::config::load_project(project, None)?.root;
    let commit = commit_id(&root, revision)?;
    Repository::of(&root)?.checkout_or_empty(&commit, folder)
}

/// A commit as a list names it.
pub(super) struct Commit {
    pub(super) id: String,
    pub(super) short: String,
    /// The first commit has none.
    pub(super) parent: Option<String>,
    pub(super) date: String,
    pub(super) author: String,
    pub(super) subject: String,
}

/// The commits of a revision's past, or of a range `A..B`, that changed one
/// of the project's `files`, the newest first.
pub(super) fn commits(root: &Path, range: &str, files: &[PathBuf]) -> Result<Vec<Commit>> {
    let format = "--format=%H%x09%h%x09%P%x09%as%x09%an%x09%s";
    let files = files.iter().map(|file| file.to_string_lossy().into_owned());
    let mut arguments = ["log", "--no-merges", format, range, "--"]
        .map(str::to_string)
        .to_vec();
    arguments.extend(files);
    let listed = run_git_checked("git", &arguments, root)?;
    let commit = |line: &str| {
        let mut parts = line.splitn(6, '\t').map(str::to_string);
        Some(Commit {
            id: parts.next()?,
            short: parts.next()?,
            parent: parts.next().filter(|parent| !parent.is_empty()),
            date: parts.next()?,
            author: parts.next()?,
            subject: parts.next()?,
        })
    };
    Ok(listed.lines().filter_map(commit).collect())
}

struct StagedVersions {
    folder: PathBuf,
    base: PathBuf,
    ours: PathBuf,
    theirs: PathBuf,
}

impl Drop for StagedVersions {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// The three versions git keeps of a conflicted file, written beside each
/// other so the merge can run on them again.
fn staged_versions(file: &Path) -> Result<StagedVersions> {
    let name = file
        .file_name()
        .with_context(|| format!("{} is not a file", file.display()))?
        .to_string_lossy();
    let cwd = match file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let folder = std::env::temp_dir().join(format!(
        "renium-merge-{}-{}",
        std::process::id(),
        crate::app::output::automation_token("m")
    ));
    fs::create_dir_all(&folder)
        .with_context(|| format!("Failed to create {}", folder.display()))?;
    let versions = StagedVersions {
        base: folder.join("base.renium"),
        ours: folder.join("ours.renium"),
        theirs: folder.join("theirs.renium"),
        folder,
    };
    for (stage, side, path) in [
        (1, "base", &versions.base),
        (2, "ours", &versions.ours),
        (3, "theirs", &versions.theirs),
    ] {
        let blob = [
            "cat-file".into(),
            "blob".into(),
            format!(":{stage}:./{name}"),
        ];
        let bytes = match run_git_bytes("git", &blob, cwd) {
            Ok(bytes) => bytes,
            // Both sides added the file.
            Err(_) if stage == 1 => Vec::new(),
            Err(_) => bail!(
                "git holds no `{side}` version of {}: the file is not in a merge conflict (`git status` marks those UU), or that side deleted it (keep it with `git add`, drop it with `git rm`)",
                file.display()
            ),
        };
        fs::write(path, bytes).with_context(|| format!("Failed to write {}", path.display()))?;
    }
    Ok(versions)
}

/// Names a conflict of a store merge, the same each time the files are merged.
pub(crate) fn vc_conflict_id(conflict: &VcMergeConflict) -> String {
    let VcMergeConflict {
        kind,
        settings_id,
        field,
        ..
    } = conflict;
    fnv1a_hex(format!("{kind:?} {settings_id} {field:?}").as_bytes())[..8].to_string()
}

/// Whether a side given to `vcm` is ours.
fn vc_side(text: &str) -> Result<bool> {
    match text {
        "ours" => Ok(true),
        "theirs" => Ok(false),
        _ => bail!("a side is `ours` or `theirs`, got `{text}`"),
    }
}

/// The side (`true` ours) `vcm` was given for conflicts by their ids, and for
/// the rest.
#[derive(Default)]
pub(crate) struct VcSides {
    pub(crate) by_id: HashMap<String, bool>,
    pub(crate) rest: Option<bool>,
    pub(crate) met: HashSet<String>,
}

impl VcResolve for VcSides {
    fn resolve(&mut self, conflict: &VcMergeConflict) -> Option<bool> {
        if !conflict.decidable {
            return None;
        }
        let id = vc_conflict_id(conflict);
        let side = self.by_id.get(&id).copied().or(self.rest);
        self.met.insert(id);
        side
    }
}

/// Merges the bytes of three stores: the merged file, and the conflicts that
/// `resolver` left open, with which there is none.
pub(crate) fn merge_store_bytes(
    base: &[u8],
    ours: &[u8],
    theirs: &[u8],
    resolver: &mut dyn VcResolve,
) -> Result<std::result::Result<Vec<u8>, Vec<VcMergeConflict>>> {
    if let Ok(Some((file, _, conflicts))) = merge_stores_by_rows(base, ours, theirs, resolver) {
        return Ok(if conflicts.is_empty() {
            Ok(file)
        } else {
            Err(conflicts)
        });
    }
    let [base, ours, theirs] = [base, ours, theirs].map(decode_settings_bytecode);
    let (merged, conflicts) = merge_settings_documents(&base?, &ours?, &theirs?, resolver);
    if !conflicts.is_empty() {
        return Ok(Err(conflicts));
    }
    encode_settings_bytecode(&merged).map(Ok)
}

/// Merges the three versions of a file of links or places by its entries.
/// What both sides changed is a conflict, which stands in the file as Git
/// marks one, unless `prefer` (`true` ours) decides it.
fn merge_link_file(
    label: &str,
    [base, ours, theirs]: [&Path; 3],
    output: Option<&Path>,
    prefer: Option<bool>,
) -> Result<()> {
    // The next `rbx lk` finds out what the lock says of a copy both changed.
    let prefer = prefer.or(label.ends_with("link.lock.json").then_some(true));
    let read = |path: &Path| {
        let text = fs::read_to_string(path)
            .with_context(|| format!("Failed to read {}", path.display()))?;
        let text = text.trim_start_matches('\u{feff}').trim();
        if text.is_empty() {
            return Ok(None);
        }
        serde_json::from_str(text)
            .map(Some)
            .with_context(|| format!("Invalid JSON in {label}"))
    };
    let merged = read(base).and_then(|base| {
        super::json_merge::merged(
            base.as_ref(),
            read(ours)?.as_ref(),
            read(theirs)?.as_ref(),
            prefer,
        )
    });
    let merged = merged.and_then(|merged| super::package_links::link_file_text(label, &merged));
    match merged {
        Ok(text) => write_bytes_if_changed(output.unwrap_or(ours), text.as_bytes()).map(drop),
        Err(error) if output.is_some() => Err(error),
        Err(error) => {
            let names = ["ours", "base", "theirs"].map(|name| ["-L".to_string(), name.to_string()]);
            let files = [ours, base, theirs].map(|file| file.display().to_string());
            let mut arguments = vec!["merge-file".to_string()];
            arguments.extend(names.into_iter().flatten().chain(files));
            let _ = run_git_checked("git", &arguments, Path::new("."));
            bail!(
                "{label}: {error:#}. `rbx vcm --staged {label} --prefer ours|theirs` takes that side for it, and every other change of both sides stays; then `git add {label}`"
            )
        }
    }
}

pub(crate) fn vc_merge(mut args: VcMergeArgs) -> Result<()> {
    let staged = args.staged.as_deref().map(staged_versions).transpose()?;
    if let Some(versions) = &staged {
        args.base = Some(versions.base.clone());
        args.ours = Some(versions.ours.clone());
        args.theirs = Some(versions.theirs.clone());
        args.output = args.staged.clone();
        args.path
            .get_or_insert_with(|| args.staged.as_ref().unwrap().display().to_string());
    }
    let from_git = args.path.is_some();
    let base = args.base.clone().unwrap_or_default();
    let ours = args.ours.clone().unwrap_or_default();
    let theirs = args.theirs.clone().unwrap_or_default();
    let decided = args.resolve.iter().map(|decision| {
        let (id, side) = (decision.split_once('='))
            .with_context(|| format!("--resolve takes ID=ours|theirs, got `{decision}`"))?;
        Ok((id.to_string(), vc_side(side)?))
    });
    let mut sides = VcSides {
        by_id: decided.collect::<Result<_>>()?,
        rest: args.prefer.as_deref().map(vc_side).transpose()?,
        ..VcSides::default()
    };
    let label = args
        .path
        .clone()
        .unwrap_or_else(|| ours.display().to_string());
    if Path::new(&label)
        .extension()
        .is_some_and(|kind| kind == "json")
    {
        let output = args.output.as_deref();
        merge_link_file(&label, [&base, &ours, &theirs], output, sides.rest)?;
        return match staged.is_some() {
            true => print_json_output(
                &json!({"ok": true, "path": label, "next": format!("git add {label}")}),
                args.pretty,
            ),
            false => Ok(()),
        };
    }
    // Git keeps what its merge driver writes as it is, and holds the stores
    // of a project as text.
    let as_text = args.output.is_none() && [&ours, &theirs].iter().any(|side| is_text(side));
    if let Some(path) = args.path.as_ref().filter(|_| from_git) {
        for side in [&base, &ours, &theirs] {
            git_filter::write_store(side, path)?;
        }
    }
    // Whatever keeps the stores from being merged by their rows is said by
    // the merge of the whole documents. The merge by rows writes over ours,
    // in its blocks.
    let cut_whole = |file: &[u8]| {
        crate::settings::bytecode::blocks::BlockStore::open(file)
            .is_ok_and(|store| store.cut_whole())
    };
    let by_rows = match &[&base, &ours, &theirs].map(fs::read) {
        [Ok(base), Ok(ours), Ok(theirs)] if cut_whole(ours) => {
            merge_stores_by_rows(base, ours, theirs, &mut sides)
        }
        _ => Ok(None),
    };
    let (merged, conflicts) = match by_rows.ok().flatten() {
        Some((file, instances, conflicts)) => (MergedStore::File(file, instances), conflicts),
        None => {
            let base = read_settings_doc_or_empty(&base, "base")?;
            let ours = read_settings_doc_or_empty(&ours, "ours")?;
            let theirs = read_settings_doc_or_empty(&theirs, "theirs")?;
            let (merged, conflicts) = merge_settings_documents(&base, &ours, &theirs, &mut sides);
            (MergedStore::Document(merged), conflicts)
        }
    };
    if let Some(id) = (sides.by_id.keys()).find(|id| !sides.met.contains(*id)) {
        bail!("{label} has no conflict {id} to decide; nothing was written");
    }

    if !conflicts.is_empty() {
        let sides = [&ours, &theirs].map(|side| read_settings_doc_or_empty(side, "side"));
        let [ours, theirs] = sides;
        for line in conflict_lines(&conflicts, &[ours?, theirs?]) {
            eprintln!("[renium vc-merge] conflict in {label}: {line}");
        }
        if from_git {
            bail!(
                "{} merge conflict(s) in {label}. `rbx vcm --staged {label} --prefer ours|theirs` takes that side for them, `--resolve ID=ours|theirs` for one, and every other change of both sides stays; then `git add {label}`",
                conflicts.len()
            );
        }
        bail!(
            "{} merge conflict(s) in {label}. Re-run with --prefer ours|theirs, or --resolve ID=ours|theirs for one of them.",
            conflicts.len()
        );
    }

    let out_path = args.output.clone().unwrap_or_else(|| ours.clone());
    let merged = match merged {
        MergedStore::Document(merged) if as_text => {
            let instances = merged.instances.len();
            MergedStore::File(encode_settings_bytecode(&merged)?, instances)
        }
        merged => merged,
    };
    let instances = match merged {
        MergedStore::Document(merged) => {
            merged.write_file(&out_path)?;
            merged.instances.len()
        }
        MergedStore::File(file, instances) => {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("Failed to create {}", parent.display()))?;
            }
            let file = match as_text {
                true => git_filter::stored(file),
                false => file,
            };
            write_bytes_if_changed(&out_path, &file)?;
            instances
        }
    };
    if args.output.is_none() && !args.pretty {
        return Ok(());
    }
    let mut result = json!({
        "ok": true,
        "path": label,
        "instances": instances,
        "output": out_path,
    });
    if staged.is_some() {
        result["next"] = json!(format!("git add {label}"));
    }
    print_json_output(&result, args.pretty)
}

/// How many instances the merges by rows of this process left unread.
#[cfg(test)]
pub(crate) static ROWS_NOT_READ: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// What a merge leaves to write: the merged document, or the file of a
/// merge by rows with the number of its instances.
enum MergedStore {
    Document(SettingsBytecode),
    File(Vec<u8>, usize),
}

/// The file of a merge by rows, the number of its instances, and its
/// conflicts.
type RowMerge = (Vec<u8>, usize, Vec<VcMergeConflict>);

/// One store of a merge by its rows.
pub(crate) struct StoreSide {
    /// Its instances without their values, held once by the sides that hold
    /// the same ones.
    pub(crate) structure: Arc<SettingsBytecode>,
    /// The digest of each instance's whole row; of one in a block that every
    /// side holds, of its record alone.
    pub(crate) digests: Vec<[u8; 16]>,
    /// The digest of the UniqueId of each instance, all zero without one.
    pub(crate) unique_ids: Vec<[u8; 16]>,
    /// The instances that name another by an id.
    pub(crate) named: Vec<usize>,
    /// How the instances stand in the base, where they stand at other places.
    pub(crate) moved: Option<crate::settings::bytecode::property_edit::Moved>,
}

/// The rows of a base, ours and theirs, beside one another.
pub(crate) struct RowsBeside {
    pub(crate) sides: [StoreSide; 3],
    /// The row of the base each of the three holds an instance of, by its id.
    pub(crate) in_base: [Vec<Option<usize>>; 3],
    /// Where ours and theirs hold the instance of each row of the base.
    pub(crate) of_base: [Vec<Option<usize>>; 2],
    /// The rows of the base whose instance all three hold with one digest of
    /// its whole row and of its UniqueId, each side digested as its instances
    /// stand in the base, so that a parent and a reference by place say the
    /// same of one instance in all three. A root, a script, which a merge
    /// gives a Source, and an instance that names another by an id, which a
    /// merge may settle, are none of them.
    pub(crate) same: Vec<bool>,
    /// The instances of the base that all three hold the same, these with
    /// them.
    pub(crate) alike: Vec<bool>,
    /// The rows of the base in the blocks all three hold byte for byte, under
    /// the same instances.
    pub(crate) shared: Vec<bool>,
}

impl RowsBeside {
    /// The base, and each other side whose instances or their UniqueIds are
    /// not the base's at its places.
    pub(crate) fn unlike_trees(&self) -> impl Iterator<Item = (&StoreSide, &[Option<usize>])> {
        let base = &self.sides[0];
        (self.sides.iter().zip(&self.in_base).enumerate())
            .filter(|(at, (side, _))| {
                *at == 0
                    || !Arc::ptr_eq(&side.structure, &base.structure)
                    || side.unique_ids != base.unique_ids
            })
            .map(|(_, (side, in_base))| (side, in_base.as_slice()))
    }

    /// The rows of each that hold no instance of `same`.
    pub(crate) fn read(&self) -> [Vec<usize>; 3] {
        self.in_base.each_ref().map(|in_base| {
            (in_base.iter().enumerate())
                .filter(|(_, row)| row.is_none_or(|row| !self.same[row]))
                .map(|(row, _)| row)
                .collect()
        })
    }
}

/// The merge of three stores in blocks, read by the instances that differ:
/// its file, the number of its instances and its conflicts, as
/// `merge_settings_documents` of the three documents and the whole encode
/// of what it gives. An instance all three hold under one name, class and
/// parent with the same values comes out of that merge as it stands, so the
/// merge runs on the documents without the values of those instances, and
/// its file is ours with the instances the merge read (`EditedStore`).
/// `None` where the whole documents have to be merged: `rows_beside` says
/// so, a store is none of this writer, or the merge left out an instance all
/// three hold, which an instance that was not read may name.
pub(crate) fn merge_stores_by_rows(
    base: &[u8],
    ours: &[u8],
    theirs: &[u8],
    resolver: &mut dyn VcResolve,
) -> Result<Option<RowMerge>> {
    use crate::settings::bytecode::blocks::{BlockStore, EditedStore, RowReader};

    for file in [base, ours, theirs] {
        if !BlockStore::open(file)?.of_this_writer() {
            return Ok(None);
        }
    }
    let Some(rows) = rows_beside(base, ours, theirs)? else {
        return Ok(None);
    };
    let [base_read, ours_read, theirs_read] = rows.read();
    let (base_rows, [in_ours, in_theirs]) = (&rows.sides[0].structure.instances, &rows.of_base);
    let in_all = (base_rows.iter().zip(in_ours).zip(in_theirs))
        .filter_map(|((instance, ours), theirs)| ours.and(*theirs).map(|_| &instance.settings_id))
        .collect::<Vec<_>>();
    let (mut ours_document, edited) = EditedStore::decode(ours)?;
    let mut edited = edited.rewriting_moved_blocks();
    edited.materialize_in_passes(&mut ours_document, &ours_read)?;
    let beside = |file: &[u8], read: &[usize]| -> Result<SettingsBytecode> {
        let (mut document, mut rows) = RowReader::decode(file)?;
        rows.fill(&mut document, read)?;
        Ok(document)
    };
    let (base_document, theirs_document) =
        rayon::join(|| beside(base, &base_read), || beside(theirs, &theirs_read));
    let (merged, conflicts) =
        merge_settings_documents(&base_document?, &ours_document, &theirs_document?, resolver);
    if !conflicts.is_empty() {
        return Ok(Some((Vec::new(), merged.instances.len(), conflicts)));
    }
    let merged_ids = (merged.instances.iter())
        .map(|instance| instance.settings_id.as_str())
        .collect::<HashSet<_>>();
    if !in_all.iter().all(|id| merged_ids.contains(id.as_str())) {
        return Ok(None);
    }
    let file = edited.encode_restructured(&merged)?;
    Ok(Some((file, merged.instances.len(), conflicts)))
}

/// The rows of the base, ours and theirs, and the ones a merge reads (see
/// `RowsBeside`). `None` where the whole documents have to be merged: a store
/// has a frame that is not as its head says, which a whole decode refuses, or
/// holds one id twice, or ours holds the name of a reference by place outside
/// a reference, where a merge writes the id of that place beside it and
/// `Moved` places nothing.
pub(crate) fn rows_beside(base: &[u8], ours: &[u8], theirs: &[u8]) -> Result<Option<RowsBeside>> {
    let Some((base_rows, others, shared)) = stores_beside(base, [ours, theirs], true)? else {
        return Ok(None);
    };
    let [
        (ours_rows, ours_in_base, in_ours),
        (theirs_rows, theirs_in_base, in_theirs),
    ] = others;
    let base_instances = &base_rows.structure.instances;
    let count = base_instances.len();
    let same_as_base = |row: usize, side: &StoreSide, at: Option<usize>| {
        at.is_some_and(|at| {
            side.digests[at] == base_rows.digests[row]
                && side.unique_ids[at] == base_rows.unique_ids[row]
        })
    };
    let alike = (0..count)
        .map(|row| {
            same_as_base(row, &ours_rows, in_ours[row])
                && same_as_base(row, &theirs_rows, in_theirs[row])
        })
        .collect::<Vec<_>>();
    let mut same = (base_instances.iter().zip(&alike))
        .map(|(instance, alike)| {
            *alike && instance.parent_index.is_some() && !is_lua_source_class(&instance.class_name)
        })
        .collect::<Vec<_>>();
    let in_base = [(0..count).map(Some).collect(), ours_in_base, theirs_in_base];
    let sides = [base_rows, ours_rows, theirs_rows];
    for (side, in_base) in sides.iter().zip(&in_base) {
        for row in side.named.iter().filter_map(|row| in_base[*row]) {
            same[row] = false;
        }
    }
    #[cfg(test)]
    ROWS_NOT_READ.fetch_add(
        same.iter().filter(|same| **same).count(),
        std::sync::atomic::Ordering::Relaxed,
    );
    Ok(Some(RowsBeside {
        sides,
        in_base,
        of_base: [in_ours, in_theirs],
        same,
        alike,
        shared,
    }))
}

/// The instances of a store and the rows of some of them.
pub(crate) type RowsOf = (Arc<SettingsBytecode>, Vec<usize>);

/// The rows of each of two stores whose instance the other holds another way,
/// or not at all; `None` as `rows_beside` says.
pub(crate) fn rows_apart(files: &[u8], other: &[u8]) -> Result<Option<[RowsOf; 2]>> {
    Ok(rows_placed_apart(files, other)?.map(|(rows, _)| rows))
}

/// `rows_apart`, with the row of the other store that is each instance of the
/// files' and the row of the files' that is each of the other's.
#[allow(clippy::type_complexity)]
pub(crate) fn rows_placed_apart(
    files: &[u8],
    other: &[u8],
) -> Result<Option<([RowsOf; 2], [Vec<Option<usize>>; 2])>> {
    let Some((files, [(other, in_files, of_files)], _)) = stores_beside(files, [other], false)?
    else {
        return Ok(None);
    };
    let apart = |sides: [&StoreSide; 2], at: &[Option<usize>]| {
        let [mine, theirs] = sides.map(|side| &side.structure.instances);
        let one = Arc::ptr_eq(&sides[0].structure, &sides[1].structure);
        let same_place = |row: usize, at: usize| {
            let parents = [mine[row].parent_index, theirs[at].parent_index];
            mine[row].name == theirs[at].name
                && mine[row].class_name == theirs[at].class_name
                && match parents {
                    [Some(row), Some(at)] => mine[row].settings_id == theirs[at].settings_id,
                    parents => parents == [None, None],
                }
        };
        let same = |row: usize, at: usize| {
            sides[0].digests[row] == sides[1].digests[at]
                && sides[0].unique_ids[row] == sides[1].unique_ids[at]
                && (one || same_place(row, at))
        };
        (at.par_iter().enumerate())
            .filter(|(row, at)| at.is_none_or(|at| !same(*row, at)))
            .map(|(row, _)| row)
            .collect::<Vec<_>>()
    };
    let rows = [
        apart([&files, &other], &of_files),
        apart([&other, &files], &in_files),
    ];
    let [files_apart, other_apart] = rows;
    Ok(Some((
        [
            (files.structure, files_apart),
            (other.structure, other_apart),
        ],
        [of_files, in_files],
    )))
}

/// A store beside a base: its rows, the row of the base that is each, and
/// where it holds each row of the base.
type SideOfBase = (StoreSide, Vec<Option<usize>>, Vec<Option<usize>>);

/// The rows of `base` and of each of `others`, with the rows in blocks that
/// all of them share, which are not told apart: `with_unique_ids` says whether
/// their UniqueIds are read.
#[allow(clippy::type_complexity)]
fn stores_beside<const N: usize>(
    base: &[u8],
    others: [&[u8]; N],
    with_unique_ids: bool,
) -> Result<Option<(StoreSide, [SideOfBase; N], Vec<bool>)>> {
    use crate::settings::bytecode::blocks::BlockStore;
    use crate::settings::bytecode::property_edit::Moved;

    let open = |file| BlockStore::open(file).map(BlockStore::holding);
    let (base, others) = rayon::join(
        || open(base),
        || (others.into_par_iter().map(open)).collect::<Result<Vec<_>>>(),
    );
    let (base, others) = (base?, others?);
    let intact = rayon::join(
        || base.intact_beside(None),
        || (others.par_iter()).all(|other| other.intact_beside(Some(&base))),
    );
    if intact != (true, true) {
        return Ok(None);
    }
    let mut shared = vec![true; base.block_count()];
    for other in &others {
        let held = base.blocks_beside(other, with_unique_ids)?;
        shared
            .iter_mut()
            .zip(held)
            .for_each(|(shared, held)| *shared &= held);
    }
    let structure = base.held_structure()?;
    let read_base = || {
        let known = (&*shared, None, with_unique_ids);
        store_side(&base, Arc::clone(&structure), None, known)
    };
    // The others take the UniqueIds in the shared blocks from the base.
    let first = with_unique_ids.then(read_base).transpose()?;
    let count = structure.instances.len();
    let known = (&*shared, first.as_ref(), with_unique_ids);
    let beside = |store: &BlockStore<'_>| {
        if store.holds_structure_of(&base) {
            let rows = store_side(store, Arc::clone(&structure), None, known)?;
            let in_place = (0..count).map(Some).collect::<Vec<_>>();
            return Ok((rows, in_place.clone(), in_place));
        }
        let own = store.held_structure()?;
        let in_base = crate::settings::instance::rows_by_id(&own.instances, &structure.instances);
        let placed = !in_base.iter().copied().eq((0..count).map(Some));
        let moved = placed.then(|| Moved::paired(in_base.clone(), count));
        let mut of_base = vec![None; count];
        for (row, at) in in_base.iter().enumerate() {
            if let Some(at) = at {
                of_base[*at] = Some(row);
            }
        }
        let rows = store_side(store, own, moved, known)?;
        anyhow::Ok((rows, in_base, of_base))
    };
    let (base_rows, sides) = rayon::join(
        || first.is_none().then(read_base).transpose(),
        || (others.par_iter().map(beside)).collect::<Result<Vec<_>>>(),
    );
    let (base_rows, sides) = (base_rows?, sides?);
    let base_rows = first.or(base_rows).context("The base was just read")?;
    let shared = (shared.into_iter().enumerate())
        .flat_map(|(index, shared)| base.rows_of_block(index).map(move |_| shared))
        .collect();
    let sides = <[_; N]>::try_from(sides).ok();
    Ok(sides.map(|sides| (base_rows, sides, shared)))
}

/// The digested rows of `store`, which holds the instances of `structure`. A
/// block that `shared` says every side holds is not digested: its rows are as
/// `known` has them, and before that the UniqueIds alone are read where they
/// are wanted.
fn store_side(
    store: &crate::settings::bytecode::blocks::BlockStore<'_>,
    structure: Arc<SettingsBytecode>,
    moved: Option<crate::settings::bytecode::property_edit::Moved>,
    (shared, known, with_unique_ids): (&[bool], Option<&StoreSide>, bool),
) -> Result<StoreSide> {
    let blocks = (0..store.block_count())
        .into_par_iter()
        .map(|index| {
            let shared = shared.get(index) == Some(&true);
            if shared && (known.is_some() || !with_unique_ids) {
                return Ok(Vec::new());
            }
            store.block_digests(index, &structure.instances, moved.as_ref(), shared)
        })
        .collect::<Result<Vec<_>>>()?;
    let count = structure.instances.len();
    let (mut digests, mut unique_ids) = (Vec::with_capacity(count), Vec::with_capacity(count));
    let mut named = Vec::new();
    for (index, rows) in blocks.into_iter().enumerate() {
        if rows.is_empty() {
            let end = store.rows_of_block(index).end;
            match known {
                Some(known) => {
                    digests.extend_from_slice(&known.digests[digests.len()..end]);
                    unique_ids.extend_from_slice(&known.unique_ids[unique_ids.len()..end]);
                }
                None => {
                    digests.resize(end, [0; 16]);
                    unique_ids.resize(end, [0; 16]);
                }
            }
        }
        for (digest, unique_id, _, names_another) in rows {
            digests.push(digest);
            unique_ids.push(unique_id);
            named.extend(names_another);
        }
    }
    Ok(StoreSide {
        structure,
        digests,
        unique_ids,
        named,
        moved,
    })
}

#[cfg(test)]
#[path = "text_sim.rs"]
mod text_sim;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::{settings_document, settings_instance};

    /// A reference into the store then names the row of what came back.
    #[test]
    fn a_store_gets_back_only_what_was_asked_for() {
        let to = |row: usize| {
            serde_json::json!({
                "_type": "Ref",
                "settingsId": "back",
                "instanceIndex": row,
                "pathSegments": ["Workspace", "Back"],
                "pathOrdinals": [1, 1],
            })
        };
        let root = settings_instance("root", "Workspace", "Workspace", None);
        let below = |id: &str, name: &str| settings_instance(id, name, "Folder", Some(0));
        let mut pointer = settings_instance("pointer", "Pointer", "ObjectValue", Some(0));
        pointer.properties.insert("Value".into(), to(99));
        let (gone, back) = (below("gone", "Gone"), below("back", "Back"));
        let source = settings_document(vec![root.clone(), gone, back, pointer.clone()]);
        let merged = settings_document(vec![root, pointer]);
        let asked = HashSet::from(["back".to_string()]);
        let rows = restore_removed_instances(&merged, &source, &asked).instances;
        let at = |name: &str| rows.iter().position(|row| row.name == name);
        assert_eq!((rows.len(), at("Gone")), (3, None));
        let value = &rows[at("Pointer").unwrap()].properties["Value"];
        assert_eq!(*value, to(at("Back").unwrap() + 1));
    }
}

#[cfg(test)]
mod local_state_tests {
    use super::*;
    use crate::tests::support::{settings_document, settings_instance, temp_dir};

    #[test]
    fn the_folder_of_renium_is_made_at_once_or_tried_for_a_while() {
        let root = temp_dir("local-state");
        let took = || {
            let started = Instant::now();
            ensure_renium_local_state_ignored(&root).unwrap();
            started.elapsed()
        };
        let fastest = (0..5).map(|_| took()).min().unwrap();
        assert!(fastest < Duration::from_millis(150), "{fastest:?}");
        assert!(root.join(".renium/.gitignore").is_file());
        fs::remove_dir_all(root.join(".renium")).unwrap();
        fs::write(root.join(".renium"), "").unwrap();
        let started = Instant::now();
        assert!(ensure_renium_local_state_ignored(&root).is_err());
        assert!(started.elapsed() >= Duration::from_millis(200));
    }

    /// Only of a store that both sides add they are one.
    #[test]
    fn a_terrain_made_anew_replaces_the_one_both_sides_had() {
        let store = |terrain: &str| {
            settings_document(vec![
                settings_instance("w", "Workspace", "Workspace", None),
                settings_instance(terrain, "Terrain", "Terrain", Some(0)),
            ])
        };
        let (had, anew) = (store("had"), store("anew"));
        let mut edited = had.clone();
        let gravity = json!(50);
        (edited.instances[0].properties).insert("Gravity".into(), gravity);
        let mut sides = VcSides::default();
        let (merged, conflicts) = merge_settings_documents(&had, &edited, &anew, &mut sides);
        let ids = merged.instances.iter().map(|row| &*row.settings_id);
        assert_eq!(ids.collect::<Vec<_>>(), ["w", "anew"]);
        assert!(conflicts.is_empty());
    }
}
