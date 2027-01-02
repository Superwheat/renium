//! Stands in for a whole Studio on the Mac: the classes and instances of its
//! places as they lie in memory, and the helper that reads and calls there.
use super::super::super::arm64_flow::assembly::RET;
use super::super::image::sample::Sample;
use super::super::lookup::Queue;
use super::*;
use std::sync::MutexGuard;

/// Where Studio runs, apart from what its executable says.
const SLIDE: u64 = 0x5000_0000;
/// Where an instance has what.
const CLASS: u64 = 0x18;
const PARENT: u64 = 0x60;
const NAME: u64 = 0x48;
const CHILDREN: u64 = 0x70;
const PROPERTY: &str = "N3RBX10Reflection14PropDescriptorINS_8InstanceE";

/// What the helper was asked for: the number of the operation, what came with
/// it and the title of the place.
type Asked = (u32, Vec<u8>, String);

pub(super) struct World {
    build: Arc<Build>,
    tables: [(u64, u64); 2],
    memory: BTreeMap<u64, Vec<u8>>,
    next: u64,
    /// The names of properties by their descriptors, and those of classes.
    properties: HashMap<u64, String>,
    classes: HashMap<String, u64>,
    children: HashMap<u64, Vec<(u64, u64)>>,
    /// What an instance has in a property.
    pub(super) values: HashMap<(u64, String), String>,
    /// The places open in this Studio, of which the first is shown.
    pub(super) places: Vec<u64>,
    /// What the helper answers to tasks that only Studio can do, by their number.
    pub(super) tasks: HashMap<u32, Result<Vec<u8>, String>>,
    pub(super) asked: Vec<Asked>,
}

#[derive(Clone)]
pub(super) struct Studio(Arc<Mutex<World>>);

impl Studio {
    /// One with no place. The process of the test is that Studio from now on.
    pub(super) fn new() -> Self {
        let mut sample = Sample::new();
        let [submit, method, able, get, set, identity] =
            [(); 6].map(|()| sample.function(|_| vec![RET, RET]));
        let queue = Queue {
            submit,
            manager: 8,
            method,
            slot: 16,
            model: 24,
        };
        let mut property = |value: &str, through: &str, methods: &[u64]| {
            let kind = format!("{PROPERTY}{value}E");
            let class = sample.class(&format!("{kind}E"), &[]);
            let table = sample.table(class, 0, methods);
            let class = sample.class(&format!("{kind}{through}E"), &[]);
            (table, sample.table(class, 0, &[able, identity, set]))
        };
        let tables = [
            property("i", "10GetSetImplIiiE", &[able, get, set]),
            property("NS_8UniqueIdE", "7GetImplIiE", &[able]),
        ];
        let build = Build::standing_in(sample.image(), queue, tables.map(|(table, _)| table));
        let studio = Self(Arc::new(Mutex::new(World {
            build,
            tables,
            memory: BTreeMap::new(),
            next: 0x6_0000_0000,
            properties: HashMap::new(),
            classes: HashMap::new(),
            children: HashMap::new(),
            values: HashMap::new(),
            places: Vec::new(),
            tasks: HashMap::new(),
            asked: Vec::new(),
        })));
        studio.answers();
        studio
    }

    pub(super) fn world(&self) -> MutexGuard<'_, World> {
        self.0.lock_recover()
    }

    pub(super) fn memory(&self) -> Memory {
        let pid = std::process::id();
        let mut memory = Memory::for_process(pid, Duration::from_secs(20)).unwrap();
        memory.place = memory.selected_place("Place").unwrap();
        memory
    }

    /// Takes what was asked for since the last time, without the reading.
    pub(super) fn tasks(&self) -> Vec<Asked> {
        let asked = std::mem::take(&mut self.world().asked);
        let tasks = asked.into_iter().filter(|(operation, ..)| *operation == 2);
        tasks.collect()
    }

    fn answers(&self) {
        let socket = format!("/tmp/renium-studio-{}.sock", std::process::id());
        let _ = fs::remove_file(&socket);
        let server = std::os::unix::net::UnixListener::bind(socket).unwrap();
        let studio = self.clone();
        std::thread::spawn(move || {
            for client in server.incoming() {
                let mut client = client.unwrap();
                let mut header = [0; 56];
                client.read_exact(&mut header).unwrap();
                let field = |at| read_u32(&header, at).unwrap();
                assert_eq!(field(8), 3, "the command");
                let (size, title) = (field(12) as usize, field(16) as usize);
                let mut given = vec![0; size + title];
                client.read_exact(&mut given).unwrap();
                let title = String::from_utf8(given.split_off(size)).unwrap();
                let (told, refused) = match studio.world().answer(field(20), given, title) {
                    Ok(told) => (told, String::new()),
                    Err(refused) => (Vec::new(), refused),
                };
                let mut response = vec![0; RESPONSE_SIZE];
                put32(&mut response, 0, REQUEST_MAGIC);
                put32(&mut response, 4, u32::from(!refused.is_empty()));
                put32(&mut response, 8, told.len() as u32);
                response[24..24 + refused.len()].copy_from_slice(refused.as_bytes());
                // Nobody has to wait for the answer.
                let _ = client.write_all(&[response, told].concat());
            }
        });
    }
}

impl World {
    /// Puts words into memory and gives their place.
    pub(super) fn put(&mut self, bytes: Vec<u8>) -> u64 {
        let at = self.next;
        self.next += (bytes.len() as u64).next_multiple_of(16) + 32;
        self.memory.insert(at, bytes);
        at
    }

    fn words(&mut self, words: &[u64]) -> u64 {
        self.put(words.iter().flat_map(|word| word.to_le_bytes()).collect())
    }

    /// Writes over what is there.
    pub(super) fn write(&mut self, at: u64, word: u64) {
        let (start, bytes) = self.memory.range_mut(..=at).next_back().unwrap();
        put64(bytes, (at - start) as usize, word);
    }

    pub(super) fn forget(&mut self, at: u64) {
        self.memory.remove(&at).unwrap();
    }

    fn read(&self, at: u64, size: usize) -> Option<Vec<u8>> {
        let image = &self.build.image;
        let in_file = at.wrapping_sub(SLIDE);
        if image.holds(in_file) {
            return image.read(in_file, size).map(|bytes| bytes.into_owned());
        }
        let (start, bytes) = self.memory.range(..=at).next_back()?;
        bytes
            .get((at - start) as usize..)?
            .get(..size)
            .map(<[u8]>::to_vec)
    }

    /// A string as the library of the Mac keeps it.
    pub(super) fn string(&mut self, text: &str) -> Vec<u8> {
        let mut string = vec![0; 24];
        if text.len() < 23 {
            string[..text.len()].copy_from_slice(text.as_bytes());
            string[23] = text.len() as u8;
        } else {
            let at = self.put(text.into());
            put64(&mut string, 0, at);
            put64(&mut string, 8, text.len() as u64);
            put64(&mut string, 16, 1 << 63 | text.len() as u64);
        }
        string
    }

    /// An object that is called so, by a string at its start or behind a word.
    pub(super) fn name(&mut self, text: &str, before: usize) -> u64 {
        let string = self.string(text);
        let mut object = vec![0; 40];
        object[before..before + 24].copy_from_slice(&string);
        if before > 0 {
            put64(&mut object, 0, 0x7000_0000);
        }
        self.put(object)
    }

    /// A descriptor: of text that can be set, of text or of the identity.
    fn property(&mut self, name: &str, kind: usize) -> u64 {
        let (table, through) = self.tables[kind];
        let through = self.words(&[through + SLIDE, 0]);
        let name_object = self.name(name, 0);
        let mut words = [0; 0x80];
        words[..2].copy_from_slice(&[table + SLIDE, name_object]);
        words[0x90 / 8] = through;
        let at = self.words(&words);
        self.properties.insert(at, name.to_owned());
        at
    }

    /// A class with these properties besides the name and the identity.
    pub(super) fn class(&mut self, name: &str, properties: &[&str]) -> u64 {
        if let Some(class) = self.classes.get(name) {
            return *class;
        }
        let mut members = vec![self.property("Name", 0), self.property("UniqueId", 1)];
        members.extend(properties.iter().map(|name| self.property(name, 0)));
        let count = members.len() as u64;
        let rows = members.iter().flat_map(|member| [*member, 0]);
        let rows = self.words(&rows.collect::<Vec<_>>());
        let mut words = [0; 0x218 / 8];
        words[1] = self.name(name, 8);
        words[0x120 / 8..][..3].copy_from_slice(&[rows, count, count]);
        let class = self.words(&words);
        self.classes.insert(name.to_owned(), class);
        class
    }

    /// Adds an instance, and its class when there is none yet.
    pub(super) fn instance(&mut self, class: &str, name: &str, parent: u64) -> u64 {
        let class = self.class(class, &[]);
        let text = self.name(name, 0);
        let at = self.put(vec![0; 0x210]);
        for (field, word) in [(CLASS, class), (NAME, text), (PARENT, parent)] {
            self.write(at + field, word);
        }
        self.values.insert((at, "Name".into()), name.to_owned());
        if parent != 0 {
            self.children.entry(parent).or_default().push((at, at + 1));
            self.list(parent, 0);
        }
        at
    }

    /// Lists the children of an instance anew, with room for some more.
    fn list(&mut self, parent: u64, room: u64) {
        let children = self.children[&parent].clone();
        let words = children.iter().flat_map(|(at, owner)| [*at, *owner]);
        let words = words.collect::<Vec<_>>();
        let begin = self.words(&words);
        let end = begin + words.len() as u64 * 8;
        let vector = self.words(&[begin, end, end + room * 16]);
        self.write(parent + CHILDREN, vector);
    }

    /// Gives an instance many children at once.
    pub(super) fn many(&mut self, class: &str, parent: u64, names: impl Iterator<Item = String>) {
        let class = self.class(class, &[]);
        for name in names {
            let text = self.name(&name, 0);
            let at = self.put(vec![0; 0x80]);
            for (field, word) in [(CLASS, class), (NAME, text), (PARENT, parent)] {
                self.write(at + field, word);
            }
            self.children.entry(parent).or_default().push((at, at + 1));
        }
        self.list(parent, 3);
    }

    /// Opens a place with the services every one has.
    pub(super) fn place(&mut self, name: &str) -> u64 {
        let place = self.instance("DataModel", name, 0);
        for service in ["Workspace", "Players", "Lighting"] {
            self.instance(service, service, place);
        }
        self.places.push(place);
        place
    }

    pub(super) fn child(&self, parent: u64, place: usize) -> u64 {
        self.children[&parent][place].0
    }

    fn context(&self, place: u64) -> Vec<u8> {
        let base = self.build.image.base + SLIDE;
        let words = [base, place, 0, CHILDREN, NAME, CLASS, 8, place + 0x200];
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn answer(&mut self, operation: u32, given: Vec<u8>, title: String) -> Result<Vec<u8>, String> {
        self.asked.push((operation, given.clone(), title));
        let row = |row: &[u8]| {
            (
                read_u64(row, 0).unwrap(),
                read_u32(row, 8).unwrap() as usize,
            )
        };
        match operation {
            0 => {
                let place = self.places.first().ok_or("This Studio shows no place")?;
                Ok(self.context(*place))
            }
            1 => {
                let (at, size) = row(&given);
                self.read(at, size)
                    .ok_or_else(|| format!("{at:#x} is not readable"))
            }
            2 => self.task(&given[32..]),
            3 => Ok((given.chunks_exact(12).map(row))
                .flat_map(|(at, size)| match self.read(at, size) {
                    Some(bytes) => [vec![1], bytes].concat(),
                    None => vec![0; size + 1],
                })
                .collect()),
            4 => Ok(Vec::new()),
            5 => Ok(self
                .places
                .iter()
                .flat_map(|place| self.context(*place))
                .collect()),
            11 => {
                let mut window = given;
                put32(&mut window, 12, 7);
                window[48..53].copy_from_slice(b"Place");
                Ok(window)
            }
            other => panic!("operation {other} was not expected"),
        }
    }

    fn task(&mut self, given: &[u8]) -> Result<Vec<u8>, String> {
        let word = |at| read_u64(given, at).unwrap();
        let (instance, task) = (word(8), read_u32(given, 132).unwrap());
        let text = || {
            let size = read_u32(given, 136).unwrap() as usize;
            String::from_utf8(given[680..680 + size].to_vec()).unwrap()
        };
        if let Some(answer) = self.tasks.get(&task) {
            return answer.clone();
        }
        let field = (instance, self.properties[&word(24)].clone());
        let told = match task {
            0 => return Ok(u128::from(instance).to_be_bytes().to_vec()),
            1 => self.values[&field].clone().into_bytes(),
            2 => {
                self.values.insert(field, text());
                Vec::new()
            }
            12 => self.fields(&given[66216..]),
            other => panic!("task {other} was not expected"),
        };
        Ok([vec![0; 16], told].concat())
    }

    /// Reads and sets many properties as the helper does.
    fn fields(&mut self, given: &[u8]) -> Vec<u8> {
        let counts = [0, 4, 8, 12].map(|at| read_u32(given, at).unwrap() as usize);
        let [nodes, bindings, rows, recording] = counts;
        let word = |at| read_u64(given, at).unwrap();
        let (bound, listed) = (16 + nodes * 24, 16 + nodes * 24 + bindings * 56);
        let mut text = listed + rows * 16 + recording;
        let mut told = Vec::new();
        for row in 0..rows {
            let part = |at| read_u32(given, listed + row * 16 + at).unwrap() as usize;
            let descriptor = word(bound + part(4) * 56 + 8);
            let field = (
                word(16 + part(0) * 24),
                self.properties[&descriptor].clone(),
            );
            let given = &given[text..text + part(12)];
            text += given.len();
            if part(8) == 1 {
                let given = String::from_utf8(given.to_vec()).unwrap();
                self.values.insert(field.clone(), given);
            }
            let (failed, held) = match self.values.get(&field) {
                Some(held) => (0, held.clone()),
                None => (1, format!("{} has no value", field.1)),
            };
            for number in [failed, part(8) as u32, held.len() as u32] {
                told.extend(number.to_le_bytes());
            }
            told.extend(held.into_bytes());
        }
        told
    }
}

const TESTS: &str = "studio::native::serializer::macos::properties::world::";

fn runs(test: &str) -> bool {
    crate::tests::support::runs_in_its_own_process(&format!("{TESTS}{test}"))
}

fn path(path: &str) -> Vec<String> {
    path.split('.').map(str::to_owned).collect()
}

fn told<T>(result: Result<T>) -> String {
    format!("{:#}", result.err().expect("this was to fail"))
}

/// A long name lies apart from what is called so.
const LONG: &str = "A name that is longer than a string keeps in itself";

#[test]
fn a_property_of_a_place_is_found_told_to_the_helper_and_set() {
    if !runs("a_property_of_a_place_is_found_told_to_the_helper_and_set") {
        return;
    }
    let studio = Studio::new();
    let (place, [workspace, _, second, part]) = {
        let mut world = studio.world();
        let place = world.place("Place");
        let workspace = world.child(place, 0);
        // A service is known by its class, and nothing else is.
        let renamed = world.name("My world", 0);
        world.write(workspace + NAME, renamed);
        world.instance("Folder", "Workspace", place);
        let first = world.instance("Model", LONG, workspace);
        world.instance("Part", "Part", first);
        let second = world.instance("Model", LONG, workspace);
        world.class("WeldConstraintWithALongName", &["Text"]);
        let part = world.instance("WeldConstraintWithALongName", "Part", second);
        world.values.insert((part, "Text".into()), "before".into());
        (place, [workspace, first, second, part])
    };
    let pid = std::process::id();
    let limit = Duration::from_secs(20);
    let segments = path(&format!("Workspace.{LONG}.Part"));
    let prepare = |ordinals: &[usize], property: &str| {
        prepare_property(pid, "Place", &segments, ordinals, property, limit)
    };
    let mut native = prepare(&[1, 2, 1], "Text").unwrap();
    assert_eq!(native.class_name, "WeldConstraintWithALongName");
    assert_eq!(native.instance_id, format!("{part:032x}"));
    assert_eq!(native.read().unwrap(), "before");
    assert_eq!(native.write("after").unwrap(), "after");
    let asked = studio.tasks();
    let numbers = (asked.iter()).map(|(_, given, _)| read_u32(given, 32 + 132).unwrap());
    assert_eq!(numbers.collect::<Vec<_>>(), [0, 1, 2, 1]);
    assert!(asked.iter().all(|(.., title)| title == "Place"));

    let world = studio.world();
    let image = &world.build.image;
    let class = world.classes["WeldConstraintWithALongName"];
    let descriptor = |name: &str| {
        let rows = read_u64(&world.read(class + 0x120, 8).unwrap(), 0).unwrap();
        let rows = world.read(rows, 48).unwrap();
        let mut members = [0, 16, 32]
            .map(|at| read_u64(&rows, at).unwrap())
            .into_iter();
        members.find(|at| world.properties[at] == name).unwrap()
    };
    let held = |at: u64| read_u64(&world.read(at, 8).unwrap(), 0).unwrap();
    let text = descriptor("Text");
    let method = |table: u64, slot: u64| image.pointer(table + slot).unwrap() + SLIDE;
    let (table, through) = world.tables[0];
    assert_ne!(table, through);
    let identity = held(descriptor("UniqueId") + 0x90);
    let (slots, identity_slot) = ([8, 16], 8);
    let given = &asked[2].1[32..];
    let words = (0..16).map(|word| read_u64(given, word * 8).unwrap());
    assert_eq!(
        words.collect::<Vec<_>>(),
        [
            place + 0x200,
            part,
            part + 1,
            text,
            table + SLIDE,
            class,
            method(table, slots[0]),
            method(table, slots[1]),
            identity,
            method(world.tables[1].1, identity_slot),
            CLASS,
            8,
            PARENT,
            slots[0],
            slots[1],
            identity_slot,
        ]
    );
    assert_eq!(read_u32(given, 128), Some(4));
    let above = [0, 1, 2, 3, 4].map(|at| read_u64(given, 144 + at * 8).unwrap());
    assert_eq!(above, [part, second, workspace, place, 0]);
    assert_eq!(given[664..680], u128::from(part).to_be_bytes());
    assert_eq!(&given[680..685], b"after");
    drop(world);

    assert!(told(prepare(&[1, 3, 1], "Text")).contains("has 2 matches"));
    assert!(told(prepare(&[1, 2, 2], "Text")).contains("has 1 matches"));
    assert!(told(prepare(&[1, 2, 1], "Gone")).contains("Gone resolved 0 candidates"));
    let mut native = prepare(&[1, 1, 1], "Name").unwrap();
    assert_eq!(native.class_name, "Part");
    assert_eq!(native.read().unwrap(), "Part");
}
