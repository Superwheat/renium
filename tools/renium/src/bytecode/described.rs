//! What becomes of the files that describe instances by their names when an
//! edit renames, moves, copies or removes one: the metadata files beside a
//! script or folder, and what is in a folder without a script.

use std::cell::OnceCell;

use super::*;
use crate::system::files::sanitize_name;

/// The instances of a store by the paths their names make below its `folder`.
pub(super) struct Named<'a> {
    document: &'a SettingsBytecode,
    folder: &'a Path,
    children: OnceCell<Vec<Vec<usize>>>,
}

impl<'a> Named<'a> {
    pub(super) fn new(document: &'a SettingsBytecode, folder: &'a Path) -> Self {
        Self {
            document,
            folder,
            children: OnceCell::new(),
        }
    }

    fn path(&self, row: usize) -> PathBuf {
        let instances = &self.document.instances;
        let above = std::iter::successors(Some(row), |row| instances[*row].parent_index);
        let above = above.filter(|row| instances[*row].parent_index.is_some());
        let mut names = above.map(|row| &instances[row].name).collect::<Vec<_>>();
        names.reverse();
        self.folder.join(names.into_iter().collect::<PathBuf>())
    }

    fn children(&self) -> &[Vec<usize>] {
        (self.children).get_or_init(|| settings_children_by_parent(self.document))
    }

    /// Whether no other instance beside the one at `row` has its name.
    fn is_alone(&self, row: usize) -> bool {
        let instances = &self.document.instances;
        let beside = (instances[row].parent_index).map_or(&[][..], |above| &self.children()[above]);
        let mut beside = beside.iter().filter(|other| **other != row);
        !beside.any(|other| instances[*other].name == instances[row].name)
    }

    /// Whether files can mean the instance at `row`: they find the first of a
    /// name.
    fn is_meant(&self, row: usize) -> bool {
        let instances = &self.document.instances;
        let children = self.children();
        let mut row = row;
        while let Some(parent) = instances[row].parent_index {
            let name = &instances[row].name;
            let mut beside = children[parent].iter();
            if beside.find(|row| instances[**row].name == *name) != Some(&row)
                || sanitize_name(name) != *name
            {
                return false;
            }
            row = parent;
        }
        true
    }
}

/// The files of instances an edit renamed, moved, copied or removed.
#[derive(Default)]
pub(super) struct DescribedMoves {
    metadata: HashMap<PathBuf, HashMap<String, Vec<PathBuf>>>,
    files: Vec<(PathBuf, PathBuf)>,
    pub(super) folders: Vec<(PathBuf, PathBuf)>,
    /// By the folder that went.
    gone: Vec<(PathBuf, Vec<PathBuf>)>,
    /// Files of a name that two instances have now.
    shared: Vec<PathBuf>,
    /// What tells the files of the project apart, once a folder needed it.
    project: Option<config::DescribedFiles>,
}

impl DescribedMoves {
    /// The metadata files beside the script or folder at `path`.
    fn beside(&mut self, path: &Path) -> &[PathBuf] {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return &[];
        };
        let files = (self.metadata.entry(folder.to_path_buf()))
            .or_insert_with(|| config::metadata_files_in(folder));
        (name.to_str().and_then(|name| files.get(name))).map_or(&[], Vec::as_slice)
    }

    /// `beside` the place `from`, each with its path beside `to`.
    fn renamed(&mut self, from: &Path, to: &Path) -> Vec<(PathBuf, PathBuf)> {
        let [old, new] = [from, to].map(|path| path.file_name().and_then(|name| name.to_str()));
        let (Some(old), Some(new)) = (old, new) else {
            return Vec::new();
        };
        let renamed = |file: &PathBuf| {
            let ending = file.file_name()?.to_str()?.strip_prefix(old)?;
            Some((file.clone(), to.with_file_name(format!("{new}{ending}"))))
        };
        self.beside(from).iter().filter_map(renamed).collect()
    }

    /// The metadata files of the script or folder at `path`, beside it and in it.
    fn describing(&mut self, path: &Path) -> Vec<PathBuf> {
        let mut files = self.beside(path).to_vec();
        if path.is_dir() {
            files.extend(
                config::metadata_files_in(path)
                    .remove("init")
                    .into_iter()
                    .flatten(),
            );
        }
        files
    }

    /// The files as many as `levels` below `folder`.
    fn within(&mut self, folder: &Path, levels: usize) -> Result<Vec<PathBuf>> {
        if self.project.is_none() {
            self.project = Some(config::DescribedFiles::around(folder)?);
        }
        let project = self.project.iter();
        Ok(project
            .flat_map(|project| project.within(folder, levels))
            .collect())
    }

    /// Notes the files of the instance at the first row, which stands at the
    /// second now.
    pub(super) fn moved(&mut self, (was, row): (&Named, usize), (now, to): (&Named, usize)) {
        let [from, to_path] = [was.path(row), now.path(to)];
        let there = self.describing(&to_path);
        let files = self.renamed(&from, &to_path);
        let is_folder = from.is_dir();
        let is_meant = (is_folder || !files.is_empty()) && was.is_meant(row);
        if there.is_empty() && !is_meant {
            return;
        }
        if !now.is_alone(to) {
            let own = is_meant.then(|| self.describing(&from));
            self.shared.extend(own.into_iter().flatten().chain(there));
        } else if is_meant {
            self.files.extend(files);
            self.folders.extend(is_folder.then_some((from, to_path)));
        }
    }

    /// Notes the files of an instance that went, with all it held where `whole`.
    fn removed(&mut self, was: &Named, row: usize, whole: bool) -> Result<()> {
        let path = was.path(row);
        let mut files = self.describing(&path);
        if whole && path.is_dir() {
            files.extend(self.within(&path, usize::MAX)?);
        }
        if !files.is_empty() && was.is_meant(row) {
            self.gone.push((path, files));
        }
        Ok(())
    }

    /// Notes what `before` and `after` tell of the instances of one store.
    /// Those in `crossed` went to another.
    pub(super) fn between(
        &mut self,
        before: &Named,
        after: &Named,
        crossed: &HashSet<usize>,
    ) -> Result<()> {
        let (was, now) = (&before.document.instances, &after.document.instances);
        let rows = rows_after(was, now);
        let gone = |row: usize| rows[row].is_none();
        let outlived = (was.iter().enumerate())
            .filter(|(row, _)| !gone(*row))
            .filter_map(|(_, instance)| instance.parent_index.filter(|above| gone(*above)));
        let outlived = outlived.collect::<HashSet<_>>();
        for (row, instance) in was.iter().enumerate() {
            let above = instance.parent_index;
            let Some(to) = rows[row] else {
                if above.is_some_and(|above| rows[above].is_some()) && !crossed.contains(&row) {
                    self.removed(before, row, !outlived.contains(&row))?;
                }
                continue;
            };
            if now[to].name != instance.name
                || now[to].parent_index != above.and_then(|above| rows[above])
            {
                self.moved((before, row), (after, to));
            }
        }
        Ok(())
    }

    /// Plans the moves and removals of the metadata files. A folder's own files
    /// go along with it. Refuses an edit after which files that describe an
    /// instance by its name could mean two.
    pub(super) fn plan(
        &self,
        writes: &mut BTreeMap<PathBuf, Vec<u8>>,
        removals: &mut Vec<PathBuf>,
    ) -> Result<()> {
        // What an edit took out of a folder before that went is not gone.
        let out = self.folders.iter().map(|(from, _)| from.as_path());
        let out = out.collect::<HashSet<_>>();
        for (gone, files) in &self.gone {
            let inside = |above: &&Path| *above != gone && above.starts_with(gone);
            let went = files.iter().filter(|file| {
                let mut above = file.ancestors().skip(1).take_while(inside);
                !above.any(|above| out.contains(above))
            });
            removals.extend(went.cloned());
        }
        let left = self.files.iter().map(|(from, _)| from).chain(&*removals);
        let left = left.map(|path| path_key(path)).collect::<HashSet<_>>();
        if let Some(file) = (self.shared.iter()).find(|file| !left.contains(&path_key(file))) {
            bail!(
                "{} describes an instance by its name, and after this edit two in the same place would have that name; take another name",
                file.display()
            );
        }
        for (from, to) in &self.files {
            if to.exists() && !left.contains(&path_key(to)) && !same_file(from, to) {
                bail!(
                    "{} would become {}, which is there already; remove or rename that first",
                    from.display(),
                    to.display()
                );
            }
        }
        let pairs = self.files.iter();
        let pairs = pairs.map(|(from, to)| (from.as_path(), to.as_path()));
        collect_source_path_move_pairs(pairs, writes, removals)
    }

    /// Copies the files of what the copy at `row` and each instance in it is
    /// `of`, with no id: a copy has its own.
    pub(super) fn copied<'n>(
        &mut self,
        of: &impl Fn(&str) -> Option<(&'n Named<'n>, usize)>,
        (now, row): (&Named, usize),
        writes: &mut BTreeMap<PathBuf, Vec<u8>>,
    ) -> Result<()> {
        let instance = &now.document.instances[row];
        let Some((was, original)) = of(&instance.settings_id) else {
            return Ok(());
        };
        let [from, to] = [was.path(original), now.path(row)];
        let mut files = self.renamed(&from, &to);
        if from.is_dir() {
            let own = self.within(&from, 1)?.into_iter().filter_map(|file| {
                let name = file.file_name()?.to_owned();
                let own = !config::only_gives_values(&file)
                    || config::metadata_files_in(&from)
                        .get("init")?
                        .contains(&file);
                own.then(|| (file, to.join(name)))
            });
            files.extend(own);
            for child in &now.children()[row] {
                self.copied(of, (now, *child), writes)?;
            }
        }
        if files.is_empty() || !was.is_meant(original) {
            return Ok(());
        }
        if !now.is_meant(row) {
            bail!(
                "{} describes {} by its name, and the copy is not the first there with that name; give the copy another name",
                files[0].0.display(),
                was.document.instances[original].name
            );
        }
        for (file, copy) in files {
            let mut bytes =
                fs::read(&file).with_context(|| format!("Failed to read {}", file.display()))?;
            if config::only_gives_values(&file) {
                let text = String::from_utf8_lossy(&bytes);
                let mut held = config::parse_jsonc_value(&text)?;
                let own = held.as_object_mut().and_then(|held| held.remove("id"));
                if own.is_some() {
                    bytes = config::jsonc_holding(&text, &held)?.into_bytes();
                }
            }
            check_new_source_file(&copy, &bytes)?;
            writes.insert(copy, bytes);
        }
        Ok(())
    }
}

/// The row each instance of `was` has in `now`.
fn rows_after(
    was: &[SettingsBytecodeInstance],
    now: &[SettingsBytecodeInstance],
) -> Vec<Option<usize>> {
    let mut rows = vec![None; was.len()];
    let mut at = 0;
    for (row, instance) in rows.iter_mut().zip(was) {
        if (now.get(at)).is_some_and(|now| now.settings_id == instance.settings_id) {
            *row = Some(at);
            at += 1;
        }
    }
    let rest = now[at..].iter().zip(at..);
    let rest = rest.map(|(instance, row)| (instance.settings_id.as_str(), row));
    let rest = rest.collect::<HashMap<_, _>>();
    if !rest.is_empty() {
        for (row, instance) in rows.iter_mut().zip(was) {
            *row = row.or_else(|| rest.get(instance.settings_id.as_str()).copied());
        }
    }
    rows
}

/// A batch that removes many folders asks for each of them.
#[test]
fn the_project_is_read_once_for_all_the_folders_that_went() {
    let root = crate::tests::support::project_dir("described-once");
    let folder = root.join("src/Workspace/Shop");
    fs::create_dir_all(&folder).unwrap();
    let door = folder.join("Door.meta.json");
    fs::write(&door, "{}").unwrap();
    let mut moves = DescribedMoves::default();
    assert_eq!(moves.within(&folder, 1).unwrap(), [door.as_path()]);
    fs::write(root.join("renium.project.jsonc"), "{").unwrap();
    assert_eq!(moves.within(&folder, 1).unwrap(), [door.as_path()]);
}
