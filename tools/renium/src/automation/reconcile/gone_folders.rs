//! The folders that the files lost since the last sync: what Studio has of them is
//! no news of Studio, also where no store told of it.

use super::merge::script_folder_in_project;
use super::*;
use crate::snapshot::export::is_store_path;
use crate::system::files::{normalized_child_stem_key, sanitized_name};

/// A store as the last sync would have it with the rows of the folders, and as the
/// files have it where neither they nor the last sync had that store.
pub(super) struct WithGoneFolders {
    pub(super) path: PathBuf,
    pub(super) before: SettingsBytecode,
    pub(super) files: Option<SettingsBytecode>,
}

/// The stores of `studio` with a row for a folder that held files in `before` and is
/// gone from `files` whole. One that holds something else stays Studio's own.
pub(super) fn stores_with_gone_folders(
    before: &ProjectSnapshot,
    files: &ProjectSnapshot,
    studio: &ProjectSnapshot,
) -> Result<Vec<WithGoneFolders>> {
    let lost = lost_folders(before, files);
    let mut found = Vec::new();
    if lost.is_empty() || crate::app::context::project_override().is_none() {
        return Ok(found);
    }
    let class_of = |folder: &Path| {
        let sidecars = ["init.meta.json", "init.meta.jsonc"].map(|name| folder.join(name));
        let class = sidecars
            .iter()
            .find_map(|path| match before.entries.get(path)? {
                SnapshotEntry::File(text) => config::class_in_sidecar(text),
                _ => None,
            });
        class.unwrap_or_else(|| "Folder".into())
    };
    for (path, store) in studio
        .entries
        .iter()
        .filter(|(path, _)| is_store_path(path))
    {
        let folder = script_folder_in_project(path)?;
        let mut below = lost.range(folder.clone()..);
        let below = below.by_ref().take_while(|lost| lost.starts_with(&folder));
        let below = below.filter(|lost| **lost != folder).collect::<Vec<_>>();
        let SnapshotEntry::File(bytes) = store else {
            continue;
        };
        if below.is_empty() {
            continue;
        }
        let rows = Rows::of(SettingsBytecode::decode_structure(bytes)?);
        let known = [&before.entries, &files.entries].map(|side| side.get(path));
        let sides = known.map(|held| anyhow::Ok(Rows::of(settings_document(held)?)));
        let [last, own] = sides;
        let (last, own) = (last?, own?);
        let mut goes = BTreeMap::new();
        for lost in below.iter().rev() {
            let at = |rows: &Rows| rows.at(&folder, lost, &class_of);
            let is_folder =
                |row: &usize| rows.document.instances[*row].class_name == class_of(lost);
            let is_known = at(&last).is_some() || at(&own).is_some();
            if let Some(row) = at(&rows).filter(|row| !is_known && is_folder(row))
                && rows.children[row].iter().all(|row| goes.contains_key(row))
            {
                goes.insert(row, *lost);
            }
        }
        if goes.is_empty() {
            continue;
        }
        let studio = settings_document(Some(store))?;
        if known.iter().all(Option::is_none) {
            let mut files = studio.clone();
            let goes = goes.into_keys().collect::<Vec<_>>();
            crate::settings::instance::remove_instances_at_indices(&mut files, &goes, true)?;
            found.push(WithGoneFolders {
                path: path.clone(),
                before: studio,
                files: Some(files),
            });
            continue;
        }
        let mut last = last;
        let mut is_changed = false;
        // A folder stands after the one it is in.
        let places = goes.into_iter().map(|(row, lost)| (lost, row));
        for (lost, row) in places.collect::<BTreeMap<_, _>>() {
            let above = lost.parent().unwrap_or(&folder);
            let Some(above) = last.at(&folder, above, &class_of) else {
                continue;
            };
            let mut instance = studio.instances[row].clone();
            instance.parent_index = Some(above);
            last.add(instance);
            is_changed = true;
        }
        if is_changed {
            found.push(WithGoneFolders {
                path: path.clone(),
                before: last.document,
                files: None,
            });
        }
    }
    Ok(found)
}

/// Has `given`, a service as the files make it, keep each instance of `held`, the same
/// before what `changed`, that it lost and in which `studio` has something that neither
/// made: that would go along.
pub(super) fn keep_what_holds_more(
    given: &mut SettingsBytecode,
    (held, service): (&SettingsBytecode, &str),
    studio: &ProjectSnapshot,
    changed: &HashSet<PathBuf>,
) -> Result<()> {
    let rows = given.instances.iter().enumerate();
    let mut stays = rows
        .map(|(row, it)| (it.settings_id.clone(), row))
        .collect::<HashMap<_, _>>();
    let is_lost = |row: &usize| !stays.contains_key(&held.instances[*row].settings_id);
    let lost = (0..held.instances.len())
        .filter(is_lost)
        .collect::<BTreeSet<_>>();
    if lost.is_empty() {
        return Ok(());
    }
    let held = Rows::of(held.clone());
    let is_top = |row: &usize| {
        let above = held.document.instances[*row].parent_index;
        !above.is_some_and(|above| lost.contains(&above))
    };
    let tops = lost.iter().copied().filter(is_top);
    let tops = tops.map(|row| (row, held.names(row))).collect::<Vec<_>>();
    let mut fuller = HashSet::new();
    for (path, store) in studio
        .entries
        .iter()
        .filter(|(path, _)| is_store_path(path))
    {
        let target = crate::project::storage::store_target(path).unwrap_or_default();
        let SnapshotEntry::File(bytes) = store else {
            continue;
        };
        if target.first().is_none_or(|first| first != service) {
            continue;
        }
        let store = Rows::of(SettingsBytecode::decode_structure(bytes)?);
        let folder = script_folder_in_project(path)?;
        for &(row, ref names) in &tops {
            if names.len() <= target.len() {
                continue;
            }
            let (above, below) = names.split_at(target.len());
            if !above
                .iter()
                .zip(&target)
                .all(|(one, other)| key(one) == key(other))
            {
                continue;
            }
            let class = &held.document.instances[row].class_name;
            if let Some(there) = store.find(below, class) {
                let file = below
                    .iter()
                    .fold(folder.clone(), |at, name| at.join(&*sanitized_name(name)));
                note_fuller((&held, row), (&store, there), &file, changed, &mut fuller);
            }
        }
    }
    for row in lost.into_iter().filter(|row| fuller.contains(row)) {
        let mut instance = held.document.instances[row].clone();
        let above = instance
            .parent_index
            .map(|above| &held.document.instances[above]);
        if let Some(above) = above.and_then(|above| stays.get(&above.settings_id)) {
            instance.parent_index = Some(*above);
            stays.insert(instance.settings_id.clone(), given.instances.len());
            given.instances.push(instance);
        }
    }
    Ok(())
}

/// Notes the rows at and below `row` in which Studio has more, a script aside whose file
/// went too, and answers whether that is one.
fn note_fuller(
    (held, row): (&Rows, usize),
    (studio, there): (&Rows, usize),
    file: &Path,
    changed: &HashSet<PathBuf>,
    fuller: &mut HashSet<usize>,
) -> bool {
    let mut is_fuller = false;
    for &child in &studio.children[there] {
        let instance = &studio.document.instances[child];
        let file = file.join(&*sanitized_name(&instance.name));
        let is_same =
            |row: &&usize| key(&held.document.instances[**row].name) == key(&instance.name);
        is_fuller |= match held.children[row].iter().find(is_same) {
            Some(row) => note_fuller((held, *row), (studio, child), &file, changed, fuller),
            None => {
                !is_lua_source_class(&instance.class_name)
                    || !changed.iter().any(|path| is_file_of(path, &file))
            }
        };
    }
    if is_fuller {
        fuller.insert(row);
    }
    is_fuller
}

fn key(name: &str) -> String {
    normalized_child_stem_key(&sanitized_name(name))
}

/// Whether the script file at `path` is that of the instance at `place`, which has the
/// name of its file without its ending or of its folder.
fn is_file_of(path: &Path, place: &Path) -> bool {
    let text = |path: &Path| normalized_child_stem_key(&path.to_string_lossy());
    let (file, place) = (text(path), text(place));
    let rest = file.strip_prefix(&place).filter(|_| is_source_path(path));
    rest.is_some_and(|rest| rest.starts_with('.') || rest.starts_with("/init."))
}

fn lost_folders(before: &ProjectSnapshot, files: &ProjectSnapshot) -> BTreeSet<PathBuf> {
    let gone = (before.entries.iter()).filter(|(path, entry)| {
        **entry != SnapshotEntry::Directory
            && !is_store_path(path)
            && !files.entries.contains_key(*path)
    });
    let mut lost = HashMap::<&Path, bool>::new();
    for (path, _) in gone {
        for folder in path.ancestors().skip(1) {
            if folder.as_os_str().is_empty() || lost.contains_key(folder) {
                break;
            }
            let is_lost = files.entries.at_and_below(folder).next().is_none();
            lost.insert(folder, is_lost);
            if !is_lost {
                break;
            }
        }
    }
    let lost = lost.into_iter().filter(|(_, is_lost)| *is_lost);
    lost.map(|(folder, _)| folder.to_path_buf()).collect()
}

struct Rows {
    document: SettingsBytecode,
    children: Vec<Vec<usize>>,
}

impl Rows {
    fn of(document: SettingsBytecode) -> Self {
        let mut children = vec![Vec::new(); document.instances.len()];
        for (row, instance) in document.instances.iter().enumerate() {
            if let Some(above) = instance.parent_index {
                children[above].push(row);
            }
        }
        Self { document, children }
    }

    /// The names from the root down to `row`.
    fn names(&self, row: usize) -> Vec<&str> {
        let rows = &self.document.instances;
        let above = std::iter::successors(Some(row), |row| rows[*row].parent_index);
        let mut names = above.map(|row| &*rows[row].name).collect::<Vec<_>>();
        names.reverse();
        names
    }

    /// The row that these `names` below the root lead to, of the `class` where it is one
    /// of several.
    fn find(&self, names: &[&str], class: &str) -> Option<usize> {
        let rows = &self.document.instances;
        let mut row = rows.iter().position(|row| row.parent_index.is_none())?;
        for name in names {
            let named = (self.children[row].iter().copied())
                .filter(|row| key(&rows[*row].name) == key(name));
            let named = named.collect::<Vec<_>>();
            let of_class = named.iter().find(|row| rows[**row].class_name == class);
            let holds = |row: &&usize| !self.children[**row].is_empty();
            row = *of_class
                .or_else(|| named.iter().find(holds))
                .or(named.first())?;
        }
        Some(row)
    }

    fn add(&mut self, instance: SettingsBytecodeInstance) {
        if let Some(above) = instance.parent_index {
            self.children[above].push(self.document.instances.len());
        }
        self.document.instances.push(instance);
        self.children.push(Vec::new());
    }

    /// The row that stands for the folder at `path` in that of this store, `folder`:
    /// one of the class that it was given, or one that holds something.
    fn at(&self, folder: &Path, path: &Path, class_of: &impl Fn(&Path) -> String) -> Option<usize> {
        let rows = &self.document.instances;
        let mut row = rows.iter().position(|row| row.parent_index.is_none())?;
        let mut at = folder.to_path_buf();
        for name in path.strip_prefix(folder).ok()? {
            at.push(name);
            let name = normalized_child_stem_key(&name.to_string_lossy());
            let class = class_of(&at);
            let named = self.children[row]
                .iter()
                .copied()
                .filter(|row| normalized_child_stem_key(&sanitized_name(&rows[*row].name)) == name);
            let named = named.collect::<Vec<_>>();
            let of_class = named.iter().find(|row| rows[**row].class_name == class);
            let holds = |row: &&usize| !self.children[**row].is_empty();
            row = *of_class.or_else(|| named.iter().find(holds))?;
        }
        Some(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::{project_dir, settings_document, settings_instance};

    const SERVICE: &str = "instances/ReplicatedStorage.renium";
    const SCRIPTS: &str = "src/ReplicatedStorage";

    /// A store with these instances below its root, each `Name Class` below the last
    /// one with a space less before it.
    fn store(lines: &[&str]) -> SettingsBytecode {
        let mut rows = vec![settings_instance(
            "root",
            "ReplicatedStorage",
            "Folder",
            None,
        )];
        let mut above = vec![(0, "root".to_owned())];
        for line in lines {
            let text = line.trim_start();
            above.truncate(line.len() - text.len() + 1);
            let (row, id) = above.last().unwrap();
            let (row, id) = (*row, format!("{id}/{text}"));
            let (name, class) = text.split_once(' ').unwrap();
            above.push((rows.len(), id.clone()));
            rows.push(settings_instance(id, name, class, Some(row)));
        }
        settings_document(rows)
    }

    fn told(document: &SettingsBytecode) -> String {
        let rows = Rows::of(document.clone());
        let told = (1..document.instances.len()).map(|row| {
            let class = &rows.document.instances[row].class_name;
            format!("{} {class}", rows.names(row)[1..].join("/"))
        });
        told.collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The files of the service, where a name that ends with a slash is an empty
    /// folder, and stores.
    fn snapshot(files: &[&str], stores: &[(&str, &[&str])]) -> ProjectSnapshot {
        let files = files.iter().map(|file| {
            let text = match file.contains(".meta.json") {
                true => r#"{"className":"Configuration"}"#,
                false => "return 1",
            };
            let entry = match file.ends_with('/') {
                true => SnapshotEntry::Directory,
                false => SnapshotEntry::file(text.as_bytes().to_vec()),
            };
            (Path::new(SCRIPTS).join(file.trim_end_matches('/')), entry)
        });
        let stores = stores.iter().map(|(path, lines)| {
            let bytes = encode_settings_bytecode(&store(lines)).unwrap();
            (PathBuf::from(path), SnapshotEntry::file(bytes))
        });
        ProjectSnapshot {
            entries: files.chain(stores).collect(),
        }
    }

    fn selected() -> crate::app::context::Selection {
        let project = project_dir("gone-folders").join("renium.project.jsonc");
        crate::app::context::select_automation_for_thread(None, project, None)
    }

    /// What no store told of goes from that of Studio, and a store that did not know it
    /// gets it as what the last sync had.
    #[test]
    fn a_folder_that_the_files_lost_is_no_news_of_studio() {
        type Lines = &'static [&'static str];
        let _selected = selected();
        let told_of = |files: [Lines; 2], stores: [Option<Lines>; 3]| {
            let [last, own, studio] = stores.map(|lines| lines.map(|lines| (SERVICE, lines)));
            let studio = snapshot(&[], studio.as_slice());
            let [last, own] = [(files[0], last), (files[1], own)]
                .map(|(files, store)| snapshot(files, store.as_slice()));
            let found = stores_with_gone_folders(&last, &own, &studio).unwrap();
            let found = found.iter().map(|store| {
                assert_eq!(store.path, Path::new(SERVICE));
                [Some(&store.before), store.files.as_ref()].map(|store| store.map(told))
            });
            found.collect::<Vec<_>>()
        };
        // Without a store, where Studio has this.
        let cases: [(Lines, Lines, Lines, Lines); 12] = [
            (
                &["Keep/K.luau", "N/Deep/In.luau"],
                &["Keep/K.luau"],
                &["Keep Folder", "N Folder", " Deep Folder", "V Part"],
                &["Keep Folder, V Part"],
            ),
            (
                &["N/Deep/In.luau"],
                &[],
                &["N Folder", " Deep Folder", "  Own Part"],
                &[],
            ),
            (
                &["N/Deep/In.luau"],
                &[],
                &["N Folder", " Deep Folder", " Own Part"],
                &["N Folder, N/Own Part"],
            ),
            (&["N/In.luau"], &[], &["N Model"], &[]),
            (
                &["N/Deep/In.luau"],
                &[],
                &["N Model", " Deep Folder"],
                &["N Model"],
            ),
            // One of several of its name is the folder by its class.
            (&["N/In.luau"], &[], &["N Part", "N Folder"], &["N Part"]),
            (&["N/A.luau", "N/B.luau"], &["N/B.luau"], &["N Folder"], &[]),
            (
                &["N/init.meta.jsonc", "M/init.meta.json"],
                &[],
                &["N Configuration", "M Folder"],
                &["M Folder"],
            ),
            (&["N/In.luau"], &[], &["N Folder"], &[""]),
            // Nothing in it was a file of its own.
            (&["N/Deep/"], &[], &["N Folder"], &[]),
            (&["N/Deep.renium"], &[], &["N Folder"], &[]),
            (
                &["N/In.luau", "N/Deep/"],
                &[],
                &["N Folder", " Deep Folder"],
                &[],
            ),
        ];
        for (last, own, studio, left) in cases {
            let found = told_of([last, own], [None, None, Some(studio)]);
            let meant = left.iter().map(|left| {
                let studio = told(&store(studio));
                [Some(studio), Some((*left).to_owned())]
            });
            assert_eq!(found, meant.collect::<Vec<_>>(), "{last:?} {studio:?}");
        }

        let gone: [Lines; 2] = [&["N/Deep/In.luau"], &[]];
        let studio: Lines = &["N Folder", " Deep Folder", "V Part"];
        let (known, unknown): (Lines, Lines) = (&["N Folder", " Deep Folder"], &["V Part"]);
        assert_eq!(
            told_of(gone, [Some(unknown), Some(unknown), Some(studio)]),
            [[Some("N Folder, N/Deep Folder, V Part".to_owned()), None]]
        );
        for [last, own] in [[known, unknown], [unknown, known]] {
            let found = told_of(gone, [Some(last), Some(own), Some(studio)]);
            assert!(found.is_empty(), "{last:?} {own:?}");
        }
        // The one it is in is no instance that the last sync had.
        let half: [Lines; 2] = [&["A/K.luau", "A/N/In.luau"], &["A/K.luau"]];
        let studio: Lines = &["A Folder", " N Folder"];
        let found = told_of(half, [Some(&[]), Some(&[]), Some(studio)]);
        assert!(found.is_empty(), "{found:?}");
    }

    /// What is gone by its files stays where Studio has something in it that neither
    /// they nor the last sync made.
    #[test]
    fn what_holds_something_of_studios_own_outlasts_its_files() {
        let _selected = selected();
        let left = |held: &[&str], given: &[&str], studio: &[(&str, &[&str])], changed: &str| {
            let (held, mut given) = (store(held), store(given));
            let changed = HashSet::from([Path::new(SCRIPTS).join(changed)]);
            let studio = snapshot(&[], studio);
            keep_what_holds_more(&mut given, (&held, "ReplicatedStorage"), &studio, &changed)
                .unwrap();
            told(&given)
        };
        let now: &[&str] = &["Box Folder", " N Folder", "  In ModuleScript", "  Own Part"];
        assert_eq!(
            left(
                &["Gone Folder", now[0], now[1], now[2]],
                &now[..1],
                &[(SERVICE, now)],
                "Box/N/In.luau"
            ),
            "Box Folder, Box/N Folder"
        );
        let same = [(SERVICE, &now[..3])];
        assert_eq!(
            left(&now[..3], &now[..1], &same, "Box/N/In.luau"),
            "Box Folder"
        );
        let deep: &[&str] = &["N Folder", " Deep Folder", "  Own Part"];
        assert_eq!(
            left(&deep[..2], &[], &[(SERVICE, deep)], "N/Deep/In.luau"),
            "N Folder, N/Deep Folder"
        );

        // A script of Studio's whose file went as well is none of its own.
        for (file, stays) in [
            ("N/Own.luau", false),
            ("N/own.server.luau", false),
            ("N/Own/init.luau", false),
            ("N/Own.meta.json", true),
            ("N/Owner.luau", true),
            ("N/Own/Deep.luau", true),
            ("M/Own.luau", true),
        ] {
            let studio: &[&str] = &["N Folder", " Own ModuleScript"];
            let left = left(&["N Folder"], &[], &[(SERVICE, studio)], file);
            assert_eq!(left, if stays { "N Folder" } else { "" }, "{file}");
        }

        let part: &[&str] = &["N Folder", " Own Part"];
        let stays = left(&["N Folder"], &[], &[(SERVICE, part)], "N/Own.luau");
        assert_eq!(stays, "N Folder");

        // Another instance of its name or beside it does not count.
        for studio in [
            ["N Model", " Own Part", "N Folder"],
            ["M Folder", " Own Part", "N Folder"],
        ] {
            assert_eq!(
                left(&["N Folder"], &[], &[(SERVICE, &studio)], "N/In.luau"),
                ""
            );
        }

        // A folder that the project maps has a store of its own.
        let mapped = "instances/ReplicatedStorage/Shared.renium";
        let below = "instances/ReplicatedStorage/Shared/A/B/C.renium";
        let more: &[&str] = &["N Folder", " Own Part"];
        for (above, then) in [
            ("Shared", "Shared Folder, Shared/N Folder"),
            ("Other", "Other Folder"),
        ] {
            let above = format!("{above} Folder");
            let stores = [(SERVICE, &[&*above][..]), (mapped, more), (below, more)];
            assert_eq!(
                left(&[&above, " N Folder"], &[&above], &stores, "N/In.luau"),
                then
            );
        }
    }
}
