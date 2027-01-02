//! Files of the project that Studio plays and shows from its own folder, to
//! try them before their upload.

use std::io::Write;

use super::batch::{Item, media, read_map};
use super::*;
use crate::studio::sound::listen;
use crate::system::files::{atomic_write_file, sha256_hex, write_json_file};
use anyhow::{Result, ensure};

const TRACKED: &str = ".renium/staged-assets.json";
/// Lines told of the staged files at one start of a Play.
const TOLD: usize = 6;

/// `path` with the separators of this system alone.
fn spelled(path: &Path) -> PathBuf {
    path.components().collect()
}

/// The staged files by their paths, however an earlier version spelled those.
pub(super) fn tracked(root: &Path) -> Result<Map<String, Value>> {
    let entries = read_map(&root.join(TRACKED))?.into_iter();
    let entries = entries.map(|(key, mut entry)| {
        let Some(file) = entry["file"].as_str().map(|file| spelled(Path::new(file))) else {
            return (key, entry);
        };
        entry["file"] = json!(file);
        (file.display().to_string(), entry)
    });
    Ok(entries.collect())
}

pub(super) fn preview_name(root: &Path) -> String {
    format!(
        "Renium-{}",
        &sha256_hex(root.to_string_lossy().as_bytes())[..16]
    )
}

/// The folder of this project's files in Studio's `content`.
fn folder(root: &Path, content: &Path) -> Result<PathBuf> {
    let content = spelled(content);
    let dir = content.join(preview_name(root));
    ensure!(
        content.is_dir() && !dir.is_symlink() && !content.is_symlink(),
        "Missing or redirected Studio content. Check `rbx iu --help`"
    );
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// What the project of this folder has staged, by the uri: the source of each
/// and a file with these very bytes.
pub(crate) fn staged_files() -> std::collections::HashMap<String, (String, PathBuf)> {
    let project = crate::project::config::try_load_project(None, None);
    let project = project.ok().flatten();
    let tracked = project.and_then(|project| tracked(&project.root).ok());
    let entries = tracked.into_iter().flatten().filter_map(|(_, entry)| {
        let text = |key: &str| entry[key].as_str().map(str::to_string);
        Some((text("uri")?, (text("source")?, text("file")?.into())))
    });
    entries.collect()
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

fn holds(path: &Path, hash: &str) -> Option<Vec<u8>> {
    fs::read(path)
        .ok()
        .filter(|bytes| sha256_hex(bytes) == hash)
}

/// How loud the file was that `source` staged last with other bytes.
fn loudness_before(tracked: &Map<String, Value>, source: &str, hash: &str) -> Option<f64> {
    tracked
        .values()
        .filter(|entry| entry["source"] == source && entry["sha256"] != hash)
        .max_by_key(|entry| modified(Path::new(entry["file"].as_str()?)))?["lufs"]
        .as_f64()
}

pub(super) fn stage(root: &Path, files: &[Item]) -> Result<Value> {
    ensure!(
        cfg!(windows),
        "Local staging requires a Windows Studio content directory. Check `rbx iu --help`"
    );
    #[cfg(target_os = "macos")]
    let content = PathBuf::new();
    #[cfg(not(target_os = "macos"))]
    let content = crate::project::workflows::studio_content()?;
    let dir = folder(root, &content)?;
    let mut tracked = tracked(root)?;
    let mut uris = Map::new();
    let mut sounds = Vec::new();
    for file in files {
        let bytes = fs::read(root.join(&file.source))?;
        ensure!(
            sha256_hex(&bytes) == file.sha256,
            "Source changed. Rerun `rbx iu --stage --manifest FILE`"
        );
        let (_, ext) = media(file, &bytes)?;
        let name = format!("{}.{ext}", file.sha256);
        let target = dir.join(&name);
        let uri = format!("rbxasset://{}/{name}", preview_name(root));
        let key = target.display().to_string();
        if target.try_exists()? {
            ensure!(
                tracked.contains_key(&key) && !target.is_symlink() && fs::read(&target)? == bytes,
                "Unowned or edited local asset {}. Inspect `rbx iu --audit`",
                target.display()
            );
        } else {
            fs::File::create_new(&target)?.write_all(&bytes)?;
            if file.asset_type == "Audio" {
                let before = loudness_before(&tracked, &file.source, &file.sha256);
                sounds.push((key.clone(), &file.source, before));
            }
        }
        let lufs = tracked.get(&key).map(|entry| entry["lufs"].clone());
        tracked.insert(
            key,
            json!({"file":target,"sha256":file.sha256,"uri":uri,"source":file.source,"lufs":lufs}),
        );
        write_json_file(&root.join(TRACKED), &tracked, true)?;
        uris.insert(file.source.clone(), json!(uri));
    }
    let mut wrong = Vec::new();
    let heard = crate::cloud::read_many(8, &sounds, |(file, ..)| listen(fs::read(file)?));
    for ((file, source, before), heard) in heard {
        if let Ok(heard) = heard {
            wrong.extend(heard.faults(source, *before));
            tracked[file]["lufs"] = json!(heard.lufs);
        }
    }
    if !sounds.is_empty() {
        write_json_file(&root.join(TRACKED), &tracked, true)?;
    }
    let mut told = json!({"uris":uris,"manifest":root.join(TRACKED)});
    if !wrong.is_empty() {
        told["soundsWrong"] = json!(wrong);
    }
    Ok(told)
}

pub(super) fn clean(root: &Path) -> Result<Value> {
    let own = preview_name(root);
    let mut tracked = tracked(root)?;
    let mut removed = Vec::new();
    tracked.retain(|_, entry| {
        let (Some(file), Some(hash)) = (entry["file"].as_str(), entry["sha256"].as_str()) else {
            return true;
        };
        let file = Path::new(file);
        let Some(directory) = file.parent() else {
            return true;
        };
        let Some(content) = directory.parent() else {
            return true;
        };
        if directory != content.join(&own)
            || content.file_name().is_none_or(|name| name != "content")
            || file.file_stem().is_none_or(|stem| stem != hash)
            || [Some(directory), Some(content), content.parent()]
                .into_iter()
                .flatten()
                .any(Path::is_symlink)
        {
            return true;
        }
        if holds(file, hash).is_some() && fs::remove_file(file).is_ok() {
            removed.push(file.to_owned());
            let _ = fs::remove_dir(directory);
            false
        } else {
            file.exists()
        }
    });
    write_json_file(&root.join(TRACKED), &tracked, true)?;
    Ok(json!({"removed":removed,"kept":tracked.len()}))
}

/// Gives the Studio that runs `program` the staged files it lacks: an update
/// of Studio takes them away, and every installation has a folder of its own.
/// Names once what the game plays in an older version than the project has, or
/// not at all.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn restage(
    root: &Path,
    program: impl FnOnce() -> Result<PathBuf>,
) -> Result<Vec<String>> {
    let mut tracked = tracked(root)?;
    if tracked.is_empty() {
        return Ok(Vec::new());
    }
    let dir = folder(root, &program()?.with_file_name("content"))?;
    let there = fs::read_dir(&dir)?.flatten().filter_map(|entry| {
        let staged = entry.metadata().and_then(|file| file.modified()).ok()?;
        Some((entry.file_name(), staged))
    });
    let there = there.collect::<std::collections::HashMap<_, _>>();
    let (mut wrong, mut changed) = (std::collections::BTreeMap::new(), false);
    // By source: when its newest file was staged, none where that is not known.
    let mut sources = std::collections::BTreeMap::<String, Option<SystemTime>>::new();
    for (key, mut entry) in tracked.clone() {
        let (Some(source), Some(hash), Some(file)) = (
            entry["source"].as_str().map(str::to_string),
            entry["sha256"].as_str().map(str::to_string),
            entry["file"].as_str().map(PathBuf::from),
        ) else {
            continue;
        };
        let Some(name) = file
            .file_name()
            .filter(|_| file.file_stem() == Some(hash.as_ref()))
        else {
            continue;
        };
        if let Some(staged) = there.get(name) {
            let newest = sources.entry(source).or_insert(Some(*staged));
            *newest = newest.map(|newest| newest.max(*staged));
            continue;
        }
        changed = true;
        if !file.exists() {
            tracked.remove(&key);
        }
        if let Some(bytes) = holds(&file, &hash).or_else(|| holds(&root.join(&source), &hash)) {
            let target = dir.join(name);
            atomic_write_file(&target, &bytes)?;
            entry["file"] = json!(target);
            tracked.insert(target.display().to_string(), entry);
        } else {
            wrong.insert(
                source.clone(),
                "gone from Studio's folder, so the game has nothing there",
            );
        }
        sources.insert(source, None);
    }
    for (source, staged) in sources {
        let file = root.join(&source);
        if modified(&file).is_none_or(|at| staged.is_some_and(|staged| at <= staged)) {
            continue;
        }
        let Ok(hash) = fs::read(&file).map(|bytes| sha256_hex(&bytes)) else {
            continue;
        };
        let mut versions = tracked.values().filter(|entry| entry["source"] == source);
        if versions.any(|entry| entry["sha256"] == hash || entry["told"] == hash) {
            wrong.remove(&source);
            continue;
        }
        for entry in tracked
            .values_mut()
            .filter(|entry| entry["source"] == source)
        {
            entry["told"] = json!(hash);
            changed = true;
        }
        wrong
            .entry(source)
            .or_insert("changed since it was staged, so the game has the old one");
    }
    if changed {
        write_json_file(&root.join(TRACKED), &tracked, true)?;
    }
    let more = wrong.len().saturating_sub(TOLD);
    let lines = wrong.into_iter().take(TOLD);
    let mut lines = lines
        .map(|(source, why)| format!("{source}: {why}"))
        .collect::<Vec<_>>();
    if more > 0 {
        lines.push(format!("and {more} more"));
    }
    if let Some(last) = lines.last_mut() {
        *last += "; `rbx iu --stage --manifest FILE` stages what changed, then put the new uris into the game";
    }
    Ok(lines)
}

#[test]
fn a_studio_gets_the_staged_files_it_lacks_and_old_ones_are_named_once() {
    let place = crate::tests::support::temp_dir("staged");
    let root = place.join("game");
    let played = |version: &str| {
        restage(&root, || {
            Ok(place.join(version).join("RobloxStudioBeta.exe"))
        })
        .unwrap()
    };
    for folder in ["game/.renium", "old/content", "new/content"] {
        fs::create_dir_all(place.join(folder)).unwrap();
    }
    assert!(played("old").is_empty());
    let hash = |name: &str| sha256_hex(name.as_bytes());
    let old = place.join("old/content").join(preview_name(&root));
    fs::create_dir_all(&old).unwrap();
    let mut entries = Map::new();
    for name in ["horn", "drum", "bell"] {
        let file = old.join(format!("./{}.ogg", hash(name)));
        fs::write(&file, name).unwrap();
        fs::write(root.join(name), name).unwrap();
        entries.insert(
            file.display().to_string(),
            json!({"file": file, "sha256": hash(name), "source": name}),
        );
    }
    write_json_file(&root.join(TRACKED), &entries, true).unwrap();
    assert!(played("old").is_empty());
    let horn = spelled(&old.join(format!("{}.ogg", hash("horn"))));
    let known = tracked(&root).unwrap();
    assert!(known.contains_key(&horn.display().to_string()), "{known:?}");
    // Another installation, and one file that is only in the project.
    fs::remove_file(horn).unwrap();
    assert!(played("new").is_empty());
    let new = place.join("new/content").join(preview_name(&root));
    assert_eq!(fs::read_dir(&new).unwrap().count(), 3);
    // Studio's update took all of them, and two changed since.
    fs::remove_dir_all(place.join("old")).unwrap();
    fs::remove_dir_all(&new).unwrap();
    for name in ["horn", "drum"] {
        fs::write(root.join(name), "other").unwrap();
    }
    let told = played("new");
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[0].starts_with("drum: gone from"), "{told:?}");
    assert_eq!(fs::read_dir(&new).unwrap().count(), 1);
    assert!(played("new").is_empty());
    fs::write(root.join("bell"), "other").unwrap();
    let later = SystemTime::now() + Duration::from_secs(5);
    let bell = fs::File::options().write(true).open(root.join("bell"));
    bell.unwrap().set_modified(later).unwrap();
    let told = played("new");
    assert!(told[0].starts_with("bell: changed since"), "{told:?}");
    assert!(played("new").is_empty());
}

#[cfg(test)]
#[test]
fn a_sound_is_as_loud_as_what_its_file_staged_last() {
    let root = crate::tests::support::temp_dir("staged-loudness");
    let now = SystemTime::now();
    let mut tracked = Map::new();
    for (name, source, age, lufs) in [
        ("first", "hit.ogg", 30, -20.0),
        ("second", "hit.ogg", 20, -14.0),
        ("now", "hit.ogg", 10, -9.0),
        ("other", "step.ogg", 5, -30.0),
    ] {
        let file = root.join(name);
        fs::write(&file, name).unwrap();
        let written = now - std::time::Duration::from_secs(age);
        let open = fs::File::options().write(true).open(&file).unwrap();
        open.set_modified(written).unwrap();
        tracked.insert(
            file.display().to_string(),
            json!({ "source": source, "sha256": name, "file": file, "lufs": lufs }),
        );
    }
    assert_eq!(loudness_before(&tracked, "hit.ogg", "now"), Some(-14.0));
    assert_eq!(loudness_before(&tracked, "step.ogg", "other"), None);
    assert_eq!(loudness_before(&tracked, "new.ogg", "new"), None);
}
