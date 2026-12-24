use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::app::context;
use crate::project::config;
use crate::system::files::{canonical_path, path_word};

pub(crate) fn configured_project_layout(
    project_root: &Path,
    source_root: &Path,
) -> Result<(PathBuf, PathBuf)> {
    let project_override = context::project_override();
    let explicit = project_override.as_deref();
    if explicit.is_none() && source_root != Path::new("src") {
        return Ok((project_root.to_path_buf(), source_root.to_path_buf()));
    }
    let loaded = config::load_project(explicit, Some(project_root))?;
    let root = canonical_path(&loaded.root)
        .with_context(|| format!("Failed to resolve project root {}", loaded.root.display()))?;
    let source_root = if source_root == Path::new("src") {
        config::validate_relative_portable_path(&loaded.project.source_root, "sourceRoot")?;
        loaded.project.source_root
    } else {
        source_root.to_path_buf()
    };
    Ok((root, source_root))
}

/// The folder an explicit `-r DIR` names becomes a project when it has nothing
/// of a game in it yet. One that does without being a project is left alone.
pub(crate) fn ensure_named_project_root() -> Result<()> {
    let Some(root) = context::named_root() else {
        return Ok(());
    };
    std::fs::create_dir_all(&root)
        .with_context(|| format!("Failed to create {}", root.display()))?;
    if config::try_resolve_project_path(None, Some(&root))?.is_some() {
        return Ok(());
    }
    if let Some(name) =
        (["src", "instances", "places"].iter()).find(|name| root.join(name).exists())
    {
        bail!(
            "{} has a {name} folder but no Renium project file; create one with `rbx init {}`, then repeat the command",
            root.display(),
            path_word(&root)
        );
    }
    let path = crate::project::workflows::ensure_project_file(&root, Path::new("src"))?;
    crate::app::output::log_global(3, format_args!("[renium] created {}", path.display()));
    Ok(())
}

pub(crate) fn apply_configured_project_layout(
    project_root: &mut PathBuf,
    source_root: &mut PathBuf,
) -> Result<()> {
    let (root, source) = configured_project_layout(project_root, source_root)?;
    *project_root = root;
    *source_root = source;
    Ok(())
}
