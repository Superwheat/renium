//! The memory a Studio build would have, as far as its files show it: its
//! image and libraries, what its reflection initializers write, and one bare
//! object of each class a probe asks for.
use super::*;
use flow::Value;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::hash_map::Entry;

const LIBRARIES: usize = 0x7ff0_0000_0000;
const OBJECTS: usize = 0x6000_0000_0000;
const OBJECT_SIZE: usize = 0x2_0000;
const LAYOUT: InstanceLayout = InstanceLayout {
    data_model_instance: 0,
    self_pointer: 0x1_0000,
    class_descriptor: 0x1_0010,
    children: 0x1_0018,
    name: 0x1_0020,
};
/// The classes a probe looks at, below the place, by their C++ names.
const CLASSES: [(&str, &str, &[&str]); 8] = [
    ("DataModel", "DataModel", &[]),
    ("Workspace", "Workspace", &["Terrain"]),
    ("Terrain", "MegaClusterInstance", &[]),
    ("ChangeHistoryService", "ChangeHistoryService", &[]),
    ("PackageUIService", "PackageUIService", &[]),
    ("StudioPublishService", "StudioPublishService", &[]),
    ("VirtualInputManager", "VirtualInputManager", &[]),
    ("HttpRbxApiService", "HttpRbxApiService", &[]),
];

struct FileImage {
    base: usize,
    size: usize,
    sections: Vec<PeSection>,
    view: ImageView,
}

impl FileImage {
    fn read(&self, address: usize, output: &mut [u8]) -> bool {
        let Some(rva) = address.checked_sub(self.base) else {
            return false;
        };
        if rva
            .checked_add(output.len())
            .is_none_or(|end| end > self.size)
        {
            return false;
        }
        output.fill(0);
        let headers = PeSection {
            name: [0; 8],
            virtual_size: 0x400,
            virtual_address: 0,
            raw_size: 0x400,
            raw_offset: 0,
            characteristics: 0,
        };
        for section in std::iter::once(&headers).chain(&self.sections) {
            let start = rva.max(section.virtual_address);
            let end = (rva + output.len()).min(section.virtual_address + section.raw_size);
            if start < end {
                let from = section.raw_offset + start - section.virtual_address;
                output[start - rva..end - rva]
                    .copy_from_slice(&self.view.bytes()[from..from + end - start]);
            }
        }
        true
    }
}

pub(super) struct FileMemory {
    images: Vec<FileImage>,
    layout: InstanceLayout,
    written: RefCell<BTreeMap<usize, u8>>,
    members: RefCell<HashMap<(String, String), std::result::Result<usize, String>>>,
}

impl FileMemory {
    /// A program alone, without the objects that only Studio has.
    pub(super) fn program(path: &Path) -> Result<(Self, ModuleEntry)> {
        let mut memory = Self {
            images: Vec::new(),
            layout: LAYOUT,
            written: RefCell::default(),
            members: RefCell::default(),
        };
        let program = memory.load(path, None)?;
        Ok((memory, program))
    }

    pub(super) fn open(studio: &Path) -> Result<(Self, Vec<ModuleEntry>)> {
        let (mut memory, program) = Self::program(studio)?;
        let mut loaded = vec![program];
        let directory = studio.parent().unwrap_or(Path::new("."));
        for library in [
            "mimalloc.dll",
            "Qt5Core.dll",
            "Qt5Gui.dll",
            "Qt5Widgets.dll",
            "QtitanDocking.dll",
            "QtitanBase.dll",
            "Plugins/Qt5/platforms/qwindows.dll",
        ] {
            let path = directory.join(library);
            if path.is_file() {
                let base = LIBRARIES + loaded.len() * 0x1000_0000;
                loaded.push(memory.load(&path, Some(base))?);
            }
        }
        memory.bind_imports(&loaded)?;
        memory.layout.data_model_instance = memory.create_objects()?;
        Ok((memory, loaded))
    }

    fn load(&mut self, path: &Path, base: Option<usize>) -> Result<ModuleEntry> {
        let view =
            ImageView::open(path).with_context(|| format!("Could not read {}", path.display()))?;
        let image = PeImage::parse(view.bytes())?;
        let base = base.unwrap_or(image.image_base);
        let size = image.image_stamp[1] as usize;
        let sections = image.sections;
        self.images.push(FileImage {
            base,
            size,
            sections,
            view,
        });
        Ok(ModuleEntry {
            base,
            size,
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            path: path.to_owned(),
        })
    }

    /// Fills Studio's import slots as the loader does. A system library is
    /// not among the files, so its functions only get addresses of their own.
    fn bind_imports(&self, loaded: &[ModuleEntry]) -> Result<()> {
        let studio = PeImage::parse(self.images[0].view.bytes())?;
        let mut exports = HashMap::new();
        for import in studio.imports()? {
            let library = loaded
                .iter()
                .position(|module| module.name.eq_ignore_ascii_case(import.library));
            let address = match library {
                Some(index) => {
                    let exports = match exports.entry(index) {
                        Entry::Occupied(known) => known.into_mut(),
                        Entry::Vacant(free) => {
                            let library = PeImage::parse(self.images[index].view.bytes())?;
                            free.insert(library.exports()?)
                        }
                    };
                    match exports.get(import.name) {
                        Some(rva) => self.images[index].base + rva,
                        None => continue,
                    }
                }
                None => LIBRARIES - self.images[0].size + import.slot,
            };
            self.write(self.images[0].base + import.slot, &address.to_le_bytes());
        }
        Ok(())
    }

    pub(super) fn image(&self) -> Result<PeImage<'_>> {
        PeImage::parse(self.images[0].view.bytes())
    }

    fn base(&self) -> usize {
        self.images[0].base
    }

    fn write(&self, address: usize, bytes: &[u8]) {
        self.written.borrow_mut().extend(
            bytes
                .iter()
                .enumerate()
                .map(|(at, byte)| (address + at, *byte)),
        );
    }

    pub(super) fn read(&self, address: usize, output: &mut [u8]) -> Result<()> {
        let known = self.images.iter().any(|image| image.read(address, output))
            || (OBJECTS..LIBRARIES).contains(&address);
        anyhow::ensure!(
            known && address.checked_add(output.len()).is_some(),
            "Studio's files do not hold memory at 0x{address:X}"
        );
        for (at, byte) in self.written.borrow().range(address..address + output.len()) {
            output[at - address] = *byte;
        }
        Ok(())
    }

    fn instance(index: usize) -> usize {
        OBJECTS + index * OBJECT_SIZE
    }

    /// Makes every object; where in the place its own instance begins.
    fn create_objects(&self) -> Result<usize> {
        let image = self.image()?;
        let kinds = CLASSES.map(|(_, class, _)| format!(".?AV{class}@RBX@@"));
        let mut parts = Vec::new();
        for table in image.tables(".?AV", |kind| kinds.iter().any(|known| known == kind)) {
            let object = kinds.iter().position(|kind| kind == table.kind).unwrap();
            self.write(
                Self::instance(object) + table.offset,
                &(self.base() + table.address).to_le_bytes(),
            );
            if object == 0 && table.offset == 0 {
                parts = image.bases(table.address).unwrap_or_default();
            }
        }
        let part = parts
            .iter()
            .find(|base| base.kind == ".?AVInstance@RBX@@" && !base.indirect)
            .context("Studio's DataModel is no instance")?
            .offset;
        for index in 0..CLASSES.len() {
            self.describe(index, if index == 0 { part } else { 0 })?;
        }
        Ok(part)
    }

    /// Gives an object its name, class and children.
    fn describe(&self, index: usize, part: usize) -> Result<()> {
        let (name, _, children) = CLASSES[index];
        let object = Self::instance(index) + part;
        let string = object + 0x1_1000;
        self.write(string, &(string + 64).to_le_bytes());
        self.write(string + 16, &name.len().to_le_bytes());
        self.write(string + 24, &name.len().max(16).to_le_bytes());
        self.write(string + 64, name.as_bytes());
        let descriptor = object + 0x1_2000;
        self.write(descriptor + 8, &string.to_le_bytes());
        self.write(object + LAYOUT.class_descriptor, &descriptor.to_le_bytes());
        self.write(object + LAYOUT.name, &string.to_le_bytes());
        let vector = object + 0x1_3000;
        let entries = vector + 24;
        let end = entries + children.len() * 16;
        for (at, value) in [entries, end, end].into_iter().enumerate() {
            self.write(vector + at * 8, &value.to_le_bytes());
        }
        for (at, child) in children.iter().enumerate() {
            let child = CLASSES
                .iter()
                .position(|(name, ..)| name == child)
                .context("Unknown child class")?;
            for (half, value) in [Self::instance(child); 2].into_iter().enumerate() {
                self.write(entries + at * 16 + half * 8, &value.to_le_bytes());
            }
        }
        self.write(object + LAYOUT.children, &vector.to_le_bytes());
        Ok(())
    }

    pub(super) fn data_model(&self) -> ActiveDataModel {
        ActiveDataModel {
            outer: Self::instance(0),
            owner: 0,
            roots: (1..CLASSES.len())
                .map(|index| SharedEntry {
                    instance: Self::instance(index),
                    owner: Self::instance(index),
                })
                .collect(),
            classes: Arc::default(),
            layout: self.layout,
        }
    }

    /// The descriptor of a class member, built by running the initializer
    /// that registers it.
    pub(super) fn member(&self, instance: usize, name: &str) -> Result<usize> {
        let class = instance
            .checked_sub(OBJECTS)
            .and_then(|at| CLASSES.get(at / OBJECT_SIZE))
            .context("A file holds no instances")?
            .1;
        let key = (class.to_owned(), name.to_owned());
        if let Some(found) = self.members.borrow().get(&key) {
            return found.clone().map_err(anyhow::Error::msg);
        }
        let found = self
            .register(class, name)
            .map_err(|error| format!("{error:#}"));
        self.members.borrow_mut().insert(key, found.clone());
        found.map_err(anyhow::Error::msg)
    }

    fn register(&self, class: &str, name: &str) -> Result<usize> {
        let image = self.image()?;
        let registration = reflection::registration(&image, class, name)?;
        let base = self.base();
        let place = |value: &Value| -> Option<usize> {
            let (object, at) = value.split();
            Some(match object {
                Value::Const(_) => base.checked_add(usize::try_from(at).ok()?)?,
                Value::Result(call) => (OBJECTS + 0x1000_0000 + call as usize * 0x100)
                    .checked_add_signed(at as isize)?,
                _ => return None,
            })
        };
        for (address, size, value) in &registration.memory {
            let Some(at) = place(address) else {
                continue;
            };
            let number = match value {
                Value::Const(number) if !image.holds(*number as usize) => *number,
                value => match place(value) {
                    Some(address) => address as u64,
                    None => continue,
                },
            };
            self.write(at, &number.to_le_bytes()[..(*size).min(8)]);
        }
        Ok(base + registration.descriptor)
    }
}
