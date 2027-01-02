//! A desktop for a test: as much of an X server as `linux` asks for, with the
//! windows of programs that do not run.
use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};

use x11rb::protocol::res::{self, ClientIdMask, ClientIdSpec, ClientIdValue, QueryClientIdsReply};
use x11rb::protocol::xproto::*;
use x11rb::protocol::{composite, shm};
use x11rb::rust_connection::{DefaultStream, PollMode, Stream as _};
use x11rb::x11_utils::{Serialize, TryParse as _};

use crate::system::LockRecover;

pub(super) const ROOT: Window = 1;
/// The windows of a program have the numbers from a multiple of this on.
pub(super) const PROGRAM: Window = 1 << 21;
const EXTENSIONS: [(&str, u8); 3] = [
    ("X-Resource", RES),
    ("Composite", COMPOSITE),
    ("MIT-SHM", SHM),
];
const RES: u8 = 130;
const COMPOSITE: u8 = 131;
const SHM: u8 = 132;
const FIRST_ATOM: Atom = 100;

#[derive(Default)]
pub(super) struct Shown {
    pub(super) size: (u16, u16),
    /// Blue, green, red and one more for each pixel, or nothing while it has
    /// no picture.
    pub(super) pixels: Vec<u8>,
    /// The width in bits of what each one holds, and that.
    pub(super) properties: BTreeMap<String, (u8, Vec<u8>)>,
}

impl Shown {
    pub(super) fn set(&mut self, property: &str, numbers: &[u32]) {
        let bytes = numbers.iter().flat_map(|number| number.to_le_bytes());
        (self.properties).insert(property.into(), (32, bytes.collect()));
    }

    pub(super) fn name(&mut self, class: &str) {
        let class = (8, class.as_bytes().to_vec());
        self.properties.insert("WM_CLASS".into(), class);
    }
}

#[derive(Default)]
pub(super) struct Desktop {
    pub(super) windows: BTreeMap<Window, Shown>,
    /// The process behind the windows of each program.
    pub(super) processes: Vec<(Window, u32)>,
    /// What programs asked to have changed.
    pub(super) asked: Vec<(Window, String)>,
    /// After how many more pictures a window has drawn itself, and what.
    pub(super) draws: Option<(u32, Window, Vec<u8>)>,
    names: Vec<String>,
    watchers: Vec<(Arc<DefaultStream>, Arc<AtomicU16>)>,
}

impl Desktop {
    /// Has the desktop tell of these windows and no others.
    pub(super) fn list(&mut self, windows: &[Window]) {
        let list = "_NET_CLIENT_LIST";
        (self.windows.entry(ROOT).or_default()).set(list, windows);
        let atom = self.atom(list);
        for (stream, sequence) in &self.watchers {
            let event = PropertyNotifyEvent {
                response_type: PROPERTY_NOTIFY_EVENT,
                sequence: sequence.load(Ordering::Relaxed),
                window: ROOT,
                atom,
                ..Default::default()
            };
            let _ = write(stream, &<[u8; 32]>::from(event), Vec::new());
        }
    }

    pub(super) fn atom(&mut self, name: &str) -> Atom {
        if name == "WM_CLASS" {
            return AtomEnum::WM_CLASS.into();
        }
        let known = self.names.iter().position(|known| known == name);
        let at = known.unwrap_or_else(|| {
            self.names.push(name.into());
            self.names.len() - 1
        });
        FIRST_ATOM + at as Atom
    }

    fn name(&self, atom: Atom) -> &str {
        match atom.checked_sub(FIRST_ATOM) {
            Some(at) => &self.names[at as usize],
            None => "WM_CLASS",
        }
    }

    fn window(&self, window: Window) -> Result<&Shown, u8> {
        self.windows.get(&window).ok_or(WINDOW_ERROR)
    }
}

/// Serves `desktop` as the display of this number until this process ends. What
/// it shares goes into `folder`.
pub(super) fn serve(display: u32, folder: PathBuf, desktop: &Arc<Mutex<Desktop>>) {
    let sockets = Path::new("/tmp/.X11-unix");
    let _ = std::fs::create_dir(sockets);
    let socket = sockets.join(format!("X{display}"));
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    let desktop = Arc::clone(desktop);
    std::thread::spawn(move || {
        for (number, stream) in listener.incoming().enumerate() {
            let (stream, _) = DefaultStream::from_unix_stream(stream.unwrap()).unwrap();
            let mut client = Client {
                stream: Arc::new(stream),
                sequence: Arc::default(),
                number: number as u32 + 10,
                shared: None,
                memory: folder.join(format!("shared-{number}")),
                desktop: Arc::clone(&desktop),
            };
            std::thread::spawn(move || client.serve());
        }
    });
}

struct Client {
    stream: Arc<DefaultStream>,
    sequence: Arc<AtomicU16>,
    number: u32,
    /// What it shares with this client, in place of memory.
    shared: Option<File>,
    memory: PathBuf,
    desktop: Arc<Mutex<Desktop>>,
}

fn half(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from(half(bytes, at)) | u32::from(half(bytes, at + 2)) << 16
}

fn read(stream: &DefaultStream, length: usize) -> std::io::Result<Vec<u8>> {
    let (mut bytes, mut at) = (vec![0; length], 0);
    while at < length {
        stream.poll(PollMode::Readable)?;
        at += match stream.read(&mut bytes[at..], &mut Vec::new()) {
            Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => 0,
            read => read?,
        };
    }
    Ok(bytes)
}

fn write(
    stream: &DefaultStream,
    mut bytes: &[u8],
    mut files: Vec<std::os::fd::OwnedFd>,
) -> std::io::Result<()> {
    while !bytes.is_empty() {
        stream.poll(PollMode::Writable)?;
        match stream.write(bytes, &mut files) {
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            written => bytes = &bytes[written?..],
        }
    }
    Ok(())
}

/// A reply with the length it tells.
fn whole(reply: &impl Serialize) -> Vec<u8> {
    let mut bytes = Vec::new();
    reply.serialize_into(&mut bytes);
    bytes.resize(bytes.len().next_multiple_of(4).max(32), 0);
    let more = (bytes.len() as u32 - 32) / 4;
    bytes[4..8].copy_from_slice(&more.to_le_bytes());
    bytes
}

impl Client {
    fn serve(&mut self) -> std::io::Result<()> {
        let greeting = read(&self.stream, 12)?;
        let login = [6, 8].map(|at| usize::from(half(&greeting, at)).next_multiple_of(4));
        read(&self.stream, login.iter().sum())?;
        let setup = Setup {
            status: 1,
            protocol_major_version: 11,
            resource_id_base: self.number * PROGRAM,
            resource_id_mask: PROGRAM - 1,
            maximum_request_length: u16::MAX,
            roots: vec![Screen {
                root: ROOT,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut setup = setup.serialize();
        let more = (setup.len() as u16 - 8) / 4;
        setup[6..8].copy_from_slice(&more.to_le_bytes());
        write(&self.stream, &setup, Vec::new())?;
        loop {
            let mut request = read(&self.stream, 4)?;
            let length = usize::from(half(&request, 2)) * 4;
            request.extend(read(&self.stream, length - 4)?);
            let mut files = Vec::new();
            if (request[0], request[1]) == (SHM, shm::CREATE_SEGMENT_REQUEST) {
                // Opened anew, it is read from its beginning.
                let _ = std::fs::remove_file(&self.memory);
                let file = File::create_new(&self.memory)?;
                files.push(file.try_clone()?.into());
                self.shared = Some(file);
            }
            let mut desktop = self.desktop.lock_recover();
            let sequence = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
            let mut answer = self.answer(&mut desktop, &request).unwrap_or_else(|code| {
                let mut error = vec![0; 32];
                error[1] = code;
                error
            });
            if !answer.is_empty() {
                answer[2..4].copy_from_slice(&sequence.to_le_bytes());
            }
            write(&self.stream, &answer, files)?;
        }
    }

    /// The reply, which some requests have none of, or the number of an error.
    fn answer(&self, desktop: &mut Desktop, request: &[u8]) -> Result<Vec<u8>, u8> {
        let first = request.get(4..8).map_or(0, |bytes| word(bytes, 0));
        let named = |from: usize| {
            let name = &request[from..][..usize::from(half(request, 4))];
            String::from_utf8_lossy(name).into_owned()
        };
        Ok(match (request[0], request[1]) {
            (CHANGE_WINDOW_ATTRIBUTES_REQUEST, _) => {
                let (values, value) = (word(request, 8), word(request, 12));
                if values == u32::from(CW::EVENT_MASK) {
                    assert_eq!(
                        (first, value),
                        (ROOT, u32::from(EventMask::PROPERTY_CHANGE))
                    );
                    let watcher = (Arc::clone(&self.stream), Arc::clone(&self.sequence));
                    desktop.watchers.push(watcher);
                } else if values == u32::from(CW::BACK_PIXEL) {
                    desktop.asked.push((first, format!("color {value:08x}")));
                } else {
                    assert_eq!((values, value), (u32::from(CW::BACK_PIXMAP), 0));
                    desktop.asked.push((first, "no color".into()));
                }
                Vec::new()
            }
            (GET_WINDOW_ATTRIBUTES_REQUEST, _) => {
                desktop.window(first)?;
                let mut reply = whole(&GetWindowAttributesReply::default());
                reply.resize(44, 0);
                reply[4] = 3;
                reply
            }
            (GET_GEOMETRY_REQUEST, _) => {
                let (width, height) = desktop.window(first)?.size;
                whole(&GetGeometryReply {
                    width,
                    height,
                    ..Default::default()
                })
            }
            (INTERN_ATOM_REQUEST, _) => whole(&InternAtomReply {
                atom: desktop.atom(&named(8)),
                ..Default::default()
            }),
            (CHANGE_PROPERTY_REQUEST, _) => {
                let numbers = (0..word(request, 20) as usize).map(|at| word(request, 24 + at * 4));
                let (numbers, name) = (numbers.collect::<Vec<_>>(), word(request, 8));
                let name = desktop.name(name).to_owned();
                let told = numbers.iter().map(|atom| desktop.name(*atom));
                let told = format!("{name}: {}", told.collect::<Vec<_>>().join(", "));
                desktop.asked.push((first, told));
                let window = desktop.windows.get_mut(&first).ok_or(WINDOW_ERROR)?;
                window.set(&name, &numbers);
                Vec::new()
            }
            (GET_PROPERTY_REQUEST, _) => {
                let held = &desktop.window(first)?.properties;
                let held = held.get(desktop.name(word(request, 8))).cloned();
                let (format, value) = held.unwrap_or_default();
                whole(&GetPropertyReply {
                    format,
                    value_len: value.len() as u32 / u32::from(format / 8).max(1),
                    value,
                    ..Default::default()
                })
            }
            (GET_SELECTION_OWNER_REQUEST, _) => whole(&GetSelectionOwnerReply::default()),
            (SEND_EVENT_REQUEST, _) => {
                let (event, _) = ClientMessageEvent::try_parse(&request[12..]).unwrap();
                let (name, data) = (desktop.name(event.type_), event.data.as_data32());
                let told = format!("{name}: {data:?} to {first} as {:x}", word(request, 8));
                desktop.asked.push((event.window, told));
                Vec::new()
            }
            (GET_INPUT_FOCUS_REQUEST, _) => whole(&GetInputFocusReply::default()),
            (QUERY_EXTENSION_REQUEST, _) => {
                let known = EXTENSIONS.iter().find(|(name, _)| *name == named(8));
                whole(&QueryExtensionReply {
                    present: known.is_some(),
                    major_opcode: known.map_or(0, |(_, code)| *code),
                    ..Default::default()
                })
            }
            (RES, res::QUERY_CLIENT_IDS_REQUEST) => {
                let ids = desktop
                    .processes
                    .iter()
                    .map(|(program, pid)| ClientIdValue {
                        spec: ClientIdSpec {
                            client: *program,
                            mask: ClientIdMask::LOCAL_CLIENT_PID,
                        },
                        value: vec![*pid],
                    });
                whole(&QueryClientIdsReply {
                    ids: ids.collect(),
                    ..Default::default()
                })
            }
            (COMPOSITE, composite::QUERY_VERSION_REQUEST) => {
                whole(&composite::QueryVersionReply::default())
            }
            (COMPOSITE, composite::REDIRECT_WINDOW_REQUEST) => {
                desktop.window(first)?;
                desktop.asked.push((first, "kept whole".into()));
                Vec::new()
            }
            (SHM, shm::CREATE_SEGMENT_REQUEST) => {
                let mut reply = whole(&GetInputFocusReply::default());
                reply[1] = 1;
                reply
            }
            (SHM, shm::GET_IMAGE_REQUEST) => {
                if let Some((more, window, pixels)) = desktop.draws.take() {
                    match more {
                        0 => desktop.windows.get_mut(&window).unwrap().pixels = pixels,
                        more => desktop.draws = Some((more - 1, window, pixels)),
                    }
                }
                let [left, top, width, height] =
                    [8, 10, 12, 14].map(|at| usize::from(half(request, at)));
                let window = desktop.window(first)?;
                let across = usize::from(window.size.0) * 4;
                let rows = (top..top + height).map(|row| {
                    let from = row * across + left * 4;
                    window.pixels.get(from..from + width * 4)
                });
                let picture = rows.collect::<Option<Vec<_>>>().ok_or(MATCH_ERROR)?;
                let picture = picture.concat();
                let shared = self.shared.as_ref().unwrap();
                shared.write_all_at(&picture, 0).unwrap();
                whole(&shm::GetImageReply {
                    size: picture.len() as u32,
                    ..Default::default()
                })
            }
            (SHM, shm::DETACH_REQUEST) => Vec::new(),
            other => panic!("the desktop is asked for {other:?}"),
        })
    }
}
