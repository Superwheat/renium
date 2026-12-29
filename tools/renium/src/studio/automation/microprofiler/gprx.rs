//! Reads what Roblox's MicroProfiler records (`.gprx`): a chain of blocks that
//! hold hash tables of descriptions, the frames, and one log of 64-bit entries
//! per thread and frame. The page a phone or a server saves (`.x.html`) holds the
//! same blocks as text, in the comment it begins with. Roblox publishes the format
//! in github.com/Roblox/libmp.
use ahash::HashMap;
use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use smallvec::SmallVec;
use std::borrow::Cow;
use std::io::Read;
use std::ops::Range;

const MAGIC: &[u8] = b"\0\0\0\0A0BF";
const PAGE_MAGIC: &[u8] = b"<!--A0BF";
const PAGE_END: &[u8] = b"-->";
const HEADER: usize = 32;
const CONTAINER_VERSION: u16 = 1;
const MAX_BLOCK_BYTES: usize = 1 << 30;
const DEFERRED_SIZE: u32 = u32::MAX;
/// How many blocks are unpacked at once. More threads take longer to start than
/// they save.
const UNPACKERS: usize = 4;
const TRAILER_STEP: usize = 512;
const TRAILER: usize = 24;
const TRAILER_ID: [u8; 16] = [
    0x71, 0x8c, 0x50, 0x7d, 0x3a, 0xbd, 0x43, 0x6a, 0xa3, 0x1c, 0xb7, 0xa5, 0x2b, 0xb5, 0xe4, 0x24,
];

mod kind {
    pub const TERMINATOR: u16 = 1031;
    pub const STORE: u16 = 1070;
    pub const SEGMENT_START: u16 = 2080;
    pub const SEGMENT_FINISH: u16 = 2081;
}

mod query {
    pub const GLOBAL: u32 = 1;
    pub const PLATFORM: u32 = 2;
    pub const COUNTER_IDS: u32 = 10;
    pub const COUNTER: u32 = 11;
    pub const GROUP: u32 = 13;
    pub const TIMER: u32 = 15;
    pub const THREAD: u32 = 17;
    pub const FRAME_MIN: u32 = 30;
    pub const FRAME_MAX: u32 = 31;
    pub const FRAME: u32 = 32;
    pub const LABEL_REGIONS: u32 = 42;
    pub const COUNTER_SAMPLES: u32 = 50;
}

const NO_ARGUMENT: u32 = 127 << 24;
const VALUE: u32 = 0x3fff_ffff;

struct Header {
    kind: u16,
    base64: bool,
    lz4: bool,
    id: u32,
    start: usize,
    unpacked: usize,
    payload: Range<usize>,
}

pub(super) struct Capture<'a> {
    bytes: &'a [u8],
    blocks: Vec<Header>,
    /// The blocks of each run of frames.
    pub segments: Vec<Range<usize>>,
}

pub(super) struct Timer {
    pub name: String,
    pub group: String,
    pub user: bool,
}

#[derive(Clone)]
pub(super) struct Thread {
    pub name: String,
    pub gpu: bool,
}

pub(super) struct Counter {
    pub path: String,
    pub samples: Vec<(u32, f64)>,
}

struct Log {
    thread: u32,
    entries: usize,
    block: u32,
    element: usize,
}

pub(super) struct Frame {
    pub id: u32,
    pub absolute: u32,
    pub begin: u64,
    pub end: u64,
    gpu_begin: u64,
    gpu_end: u64,
    /// Whether the recorder took all of it, by its own word.
    pub whole: bool,
    logs: Vec<Log>,
}

impl Frame {
    /// How much its threads logged.
    pub fn logged(&self) -> usize {
        self.logs.iter().map(|log| log.entries).sum()
    }
}

pub(super) struct Segment {
    payloads: HashMap<u32, (usize, Vec<u8>)>,
    labels: Vec<(u64, u64, u32, usize)>,
    pub cpu_ms: f64,
    pub gpu_ms: f64,
    /// The device in JSON, if the capture names it.
    pub platform: String,
    pub timers: HashMap<u32, Timer>,
    pub threads: HashMap<u32, Thread>,
    pub counters: Vec<Counter>,
    pub frames: Vec<Frame>,
}

/// Most calls of the engine have two, the member and the class.
pub(super) type Labels = SmallVec<[u64; 2]>;

/// One stay in a scope, cut to its frame. Times are ticks since the frame began.
#[derive(Clone)]
pub(super) struct Span {
    pub timer: u32,
    pub parent: Option<u32>,
    pub begin: i64,
    pub end: i64,
    pub labels: Labels,
}

pub(super) struct Event {
    pub kind: u8,
    pub data: u64,
    pub extra: u64,
    pub span: Option<u32>,
}

#[derive(Default)]
pub(super) struct ThreadFrame {
    pub thread: u32,
    pub gpu: bool,
    pub spans: Vec<Span>,
    pub events: Vec<Event>,
}

fn number<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N]> {
    let part = at.checked_add(N).and_then(|end| bytes.get(at..end));
    Ok(part
        .context("The capture ends inside a value")?
        .try_into()?)
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(number(bytes, at)?))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(number(bytes, at)?))
}

fn u64_at(bytes: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(number(bytes, at)?))
}

/// What stands in a capture outside its payloads, which a page writes in
/// hexadecimal digits.
fn plain(stored: &[u8], page: bool) -> Option<Cow<'_, [u8]>> {
    if !page {
        return Some(Cow::Borrowed(stored));
    }
    let byte = |digits| u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok();
    stored.chunks_exact(2).map(byte).collect()
}

impl<'a> Capture<'a> {
    pub fn open(bytes: &'a [u8]) -> Result<Self> {
        let page = bytes.starts_with(PAGE_MAGIC);
        ensure!(
            page || bytes.starts_with(MAGIC),
            "This is no MicroProfiler capture: neither a .gprx nor the .x.html that a phone's MicroProfiler page or the Developer Console saves"
        );
        let width = 1 + usize::from(page);
        let mut blocks = Vec::new();
        let mut at = 0;
        while at + HEADER * width <= bytes.len() && !bytes[at..].starts_with(PAGE_END) {
            let begin = at + HEADER * width;
            let header = plain(&bytes[at + MAGIC.len() * width..begin], page)
                .context("A block of this capture is damaged")?;
            let kind = u16_at(&header, 8)?;
            let encoding = header[11];
            let size = u32_at(&header, 20)?;
            let (payload, next) = if size == DEFERRED_SIZE {
                deferred_payload(bytes, begin, page)?
            } else {
                let end = begin + size as usize;
                (begin..end, end.next_multiple_of(8))
            };
            ensure!(
                payload.end <= bytes.len(),
                "The capture ends inside a block; it was not saved whole"
            );
            blocks.push(Header {
                kind,
                base64: encoding & 1 != 0,
                lz4: encoding & 2 != 0,
                id: u32_at(&header, 12)?,
                start: u32_at(&header, 0)? as usize,
                unpacked: u32_at(&header, 16)? as usize,
                payload,
            });
            if kind == kind::TERMINATOR {
                break;
            }
            at = next;
        }
        let mut segments: Vec<Range<usize>> = Vec::new();
        for (index, block) in blocks.iter().enumerate() {
            match block.kind {
                kind::SEGMENT_START => segments.push(index..blocks.len()),
                kind::SEGMENT_FINISH => {
                    if let Some(segment) = segments.last_mut() {
                        segment.end = index;
                    }
                }
                _ => {}
            }
        }
        // A recording that ended before its first frame has no table either.
        if segments.is_empty() && blocks.iter().any(|block| block.kind == kind::STORE) {
            segments.push(0..blocks.len());
        }
        let capture = Self {
            bytes,
            blocks,
            segments,
        };
        let version = capture.blocks[0].kind;
        ensure!(
            version == CONTAINER_VERSION,
            "Roblox's capture format is version {version} now and Renium reads {CONTAINER_VERSION}; update Renium"
        );
        Ok(capture)
    }

    fn payload(&self, block: &Header) -> Result<Vec<u8>> {
        let mut stored = Cow::Borrowed(&self.bytes[block.payload.clone()]);
        if block.base64 {
            stored = base64::decode(&stored)
                .context("A block of this capture is damaged")?
                .into();
        }
        if !block.lz4 {
            return Ok(stored.into_owned());
        }
        ensure!(
            block.unpacked <= MAX_BLOCK_BYTES,
            "A block of this capture claims {} bytes",
            block.unpacked
        );
        let mut bytes = Vec::with_capacity(block.unpacked);
        lz4_flex::frame::FrameDecoder::new(&stored[..])
            .take(block.unpacked as u64)
            .read_to_end(&mut bytes)
            .context("A compressed block of this capture is damaged")?;
        Ok(bytes)
    }

    pub fn segment(&self, index: usize) -> Result<Segment> {
        let mut payloads = HashMap::default();
        let mut store = Store::default();
        let blocks = &self.blocks[self.segments[index].clone()];
        let threads = rayon::ThreadPoolBuilder::new().num_threads(UNPACKERS);
        let read = threads.build()?.install(|| {
            let read = blocks.par_iter().map(|block| self.payload(block));
            read.collect::<Result<Vec<_>>>()
        })?;
        for (block, payload) in blocks.iter().zip(read) {
            if block.kind == kind::STORE {
                store.read(&payload, block.start)?;
            } else {
                payloads.insert(block.id, (block.start, payload));
            }
        }
        Segment::read(payloads, &store)
    }
}

/// A block written before its size was known ends with its sizes and a mark, at
/// a multiple of 512 bytes.
fn deferred_payload(bytes: &[u8], begin: usize, page: bool) -> Result<(Range<usize>, usize)> {
    let mut end = begin + TRAILER_STEP;
    while end <= bytes.len() {
        let at = end - TRAILER * (1 + usize::from(page));
        if let Some(trailer) = plain(&bytes[at..end], page)
            && trailer[8..] == TRAILER_ID
            && u32_at(&trailer, 4)? as usize == end - begin
        {
            let size = u32_at(&trailer, 0)? as usize;
            ensure!(size <= at - begin, "A block of this capture is damaged");
            return Ok((begin..begin + size, end));
        }
        end += TRAILER_STEP;
    }
    bail!("The capture ends inside a block; it was not saved whole")
}

/// Every key of the hash tables with its values, all of one width.
#[derive(Default)]
struct Store(HashMap<u32, (usize, Vec<u32>)>);

impl Store {
    fn read(&mut self, table: &[u8], config: usize) -> Result<()> {
        let [level1, level2] = number(table, config)?;
        let (line, chain) = (
            u16_at(table, config + 2)? as usize,
            u16_at(table, config + 4)? as usize,
        );
        ensure!(
            level1 < 24 && level2 < 24 && line >= 3 && chain >= 4,
            "A table of this capture is damaged"
        );
        for slot in 0..1usize << level1 {
            let second = u32_at(table, slot * 4)? as usize;
            if second == 0 {
                continue;
            }
            for entry in 0..1usize << level2 {
                let mut at = match level2 {
                    0 => second,
                    _ => u32_at(table, second + entry * 4)? as usize,
                };
                let mut lines = table.len() / (line * 4);
                while at != 0 && lines > 0 {
                    self.line(table, at, line, chain)?;
                    at = u32_at(table, at + (line - 1) * 4)? as usize;
                    lines -= 1;
                }
            }
        }
        Ok(())
    }

    fn line(&mut self, table: &[u8], at: usize, line: usize, chain: usize) -> Result<()> {
        let words = (0..line - 1)
            .map(|index| u32_at(table, at + index * 4))
            .collect::<Result<Vec<_>>>()?;
        let mut words = &words[..];
        while words.first().is_some_and(|word| *word != 0) {
            let keys = words.iter().take_while(|word| *word >> 31 == 0).count();
            let width = words[keys..]
                .iter()
                .take_while(|word| *word >> 31 == 1)
                .count();
            if width == 0 {
                break;
            }
            let value = &words[keys..keys + width];
            if keys == 1 {
                let (stored, values) = self.0.entry(words[0]).or_insert((width, Vec::new()));
                ensure!(*stored == width, "A table of this capture is damaged");
                if value[0] >> 30 == 3 {
                    values.extend(chained(table, (value[0] & VALUE) as usize, chain, width)?);
                } else {
                    values.extend(value.iter().map(|word| word & VALUE));
                }
            }
            words = &words[keys + width..];
        }
        Ok(())
    }

    fn values(&self, key: u32) -> &[u32] {
        self.0.get(&key).map_or(&[], |(_, values)| values)
    }

    fn one(&self, query: u32) -> Option<u32> {
        self.values(NO_ARGUMENT | query).first().copied()
    }

    fn all(&self, query: u32) -> impl Iterator<Item = (u32, &[u32])> {
        self.0
            .iter()
            .filter(move |(key, _)| **key >> 24 == query)
            .map(|(key, (_, values))| (key & 0xff_ffff, &values[..]))
    }
}

/// The values of a key that has several: lines filled in order, each naming the
/// one before it, reached from the last.
fn chained(table: &[u8], last: usize, line: usize, width: usize) -> Result<Vec<u32>> {
    let count = u32_at(table, last + (line - 3) * 4)? as usize;
    let per_line = (line - 1) / width;
    ensure!(
        per_line > 0 && count <= table.len() / 4 / width,
        "A table of this capture is damaged"
    );
    let mut lines = Vec::new();
    let mut at = last;
    while at != 0 && lines.len() <= count {
        lines.push(at);
        at = u32_at(table, at + (line - 1) * 4)? as usize;
    }
    let mut values = Vec::with_capacity(count * width);
    for (index, at) in lines.iter().rev().enumerate() {
        let filled = count.saturating_sub(index * per_line).min(per_line);
        for word in 0..filled * width {
            values.push(u32_at(table, at + word * 4)? & VALUE);
        }
    }
    Ok(values)
}

fn wide(parts: &[u32]) -> u64 {
    u64::from(parts[1]) << 30 | u64::from(parts[0])
}

/// A flatbuffers table.
struct Table<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Table<'a> {
    fn root(bytes: &'a [u8], at: usize) -> Result<Self> {
        let at = at + 4;
        Ok(Self {
            bytes,
            at: at + u32_at(bytes, at)? as usize,
        })
    }

    fn field(&self, index: usize) -> Option<usize> {
        let distance = i32::from_le_bytes(number(self.bytes, self.at).ok()?);
        let fields = usize::try_from(self.at as i64 - i64::from(distance)).ok()?;
        let at = 4 + index * 2;
        if at + 2 > u16_at(self.bytes, fields).ok()? as usize {
            return None;
        }
        match u16_at(self.bytes, fields + at).ok()? {
            0 => None,
            offset => Some(self.at + offset as usize),
        }
    }

    fn u32(&self, index: usize) -> u32 {
        self.field(index)
            .and_then(|at| u32_at(self.bytes, at).ok())
            .unwrap_or(0)
    }

    fn u64(&self, index: usize) -> u64 {
        self.field(index)
            .and_then(|at| u64_at(self.bytes, at).ok())
            .unwrap_or(0)
    }

    fn flag(&self, index: usize) -> bool {
        self.field(index)
            .and_then(|at| self.bytes.get(at))
            .is_some_and(|value| *value != 0)
    }

    /// Where a vector's items begin and how many there are.
    fn vector(&self, index: usize) -> Option<(usize, usize)> {
        let at = self.field(index)?;
        let at = at + u32_at(self.bytes, at).ok()? as usize;
        Some((at + 4, u32_at(self.bytes, at).ok()? as usize))
    }

    fn text(&self, index: usize) -> String {
        self.vector(index)
            .and_then(|(at, length)| self.bytes.get(at..at.checked_add(length)?))
            .map(|text| String::from_utf8_lossy(text).into_owned())
            .unwrap_or_default()
    }
}

impl Segment {
    fn read(payloads: HashMap<u32, (usize, Vec<u8>)>, store: &Store) -> Result<Self> {
        let place = |values: &[u32]| -> Result<(&[u8], usize)> {
            ensure!(values.len() >= 2, "A table of this capture is damaged");
            let (start, payload) = payloads
                .get(&values[1])
                .context("The capture names a block it does not hold")?;
            let at = (values[0] as usize * 8)
                .checked_sub(*start)
                .context("The capture names data it dropped")?;
            Ok((payload, at))
        };
        let table = |values: &[u32]| -> Result<Table<'_>> {
            let (bytes, at) = place(values)?;
            Table::root(bytes, at)
        };
        let (scale, at) = place(store.values(NO_ARGUMENT | query::GLOBAL))?;
        let ticks = |at| Ok::<_, anyhow::Error>(f32::from_le_bytes(number(scale, at)?).into());
        let (cpu_ms, gpu_ms) = (ticks(at)?, ticks(at + 4)?);
        let platform = match store.values(NO_ARGUMENT | query::PLATFORM) {
            [] => String::new(),
            values => table(values)?.text(0),
        };
        let mut groups = HashMap::default();
        for (id, values) in store.all(query::GROUP) {
            groups.insert(id, table(values)?.text(1));
        }
        let mut timers = HashMap::default();
        for (id, values) in store.all(query::TIMER) {
            let timer = table(values)?;
            timers.insert(
                id,
                Timer {
                    name: timer.text(1),
                    group: groups.get(&timer.u32(2)).cloned().unwrap_or_default(),
                    user: timer.flag(4),
                },
            );
        }
        let mut threads = HashMap::default();
        for (id, values) in store.all(query::THREAD) {
            let thread = table(values)?;
            threads.insert(
                id,
                Thread {
                    name: thread.text(1).trim().to_owned(),
                    gpu: thread.flag(3),
                },
            );
        }
        let mut names = HashMap::default();
        for (id, values) in store.all(query::COUNTER) {
            let counter = table(values)?;
            names.insert(id, (counter.text(1), counter.u32(2)));
        }
        let counters = store
            .values(NO_ARGUMENT | query::COUNTER_IDS)
            .iter()
            .filter_map(|id| {
                let samples = store.values(query::COUNTER_SAMPLES << 24 | id);
                (!samples.is_empty()).then(|| Counter {
                    path: counter_path(&names, *id),
                    samples: samples
                        .chunks_exact(3)
                        .map(|sample| (sample[0], f64::from_bits(wide(&sample[1..]) << 4)))
                        .collect(),
                })
            })
            .collect();
        let mut labels = Vec::new();
        for values in store
            .values(NO_ARGUMENT | query::LABEL_REGIONS)
            .chunks_exact(2)
        {
            let (bytes, at) = place(values)?;
            let locator = u64_at(bytes, at + 16)?;
            labels.push((
                u64_at(bytes, at)?,
                u64_at(bytes, at + 8)?,
                (locator >> 32) as u32,
                locator as u32 as usize * 8,
            ));
        }
        labels.sort_unstable();
        let (first, last) = (
            store.one(query::FRAME_MIN).unwrap_or(0),
            store.one(query::FRAME_MAX).unwrap_or(0),
        );
        let mut frames = Vec::new();
        for id in first.max(1)..=last {
            let values = store.values(query::FRAME << 24 | id);
            if values.is_empty() {
                continue;
            }
            frames.push(frame(id, &table(values)?)?);
        }
        Ok(Self {
            labels,
            cpu_ms,
            gpu_ms,
            platform,
            timers,
            threads,
            counters,
            frames,
            payloads,
        })
    }

    /// Leaves out the frames the profiler still had when the recording began:
    /// those before the `first`, and all up to the pause in which it was off,
    /// whose time counts to the frame before it.
    pub fn leave_out(&mut self, first: u32) {
        let pause = (self.frames.windows(2))
            .rposition(|pair| pair[1].absolute != pair[0].absolute.wrapping_add(1));
        let older = (self.frames).partition_point(|frame| frame.absolute < first);
        self.frames.drain(..pause.map_or(0, |at| at + 1).max(older));
    }

    pub fn label(&self, offset: u64) -> Option<&str> {
        let after = self.labels.partition_point(|(begin, ..)| *begin <= offset);
        let (begin, end, block, at) = self.labels.get(after.checked_sub(1)?)?;
        let (start, payload) = self.payloads.get(block)?;
        let at = (at + (offset - begin) as usize).checked_sub(*start)?;
        let text = payload.get(at..)?;
        let text = &text[..text.len().min(end.checked_sub(offset)? as usize)];
        std::str::from_utf8(&text[..text.iter().position(|byte| *byte == 0)?]).ok()
    }

    fn entries(&self, log: &Log) -> Option<&[u8]> {
        if log.entries == 0 {
            return Some(&[]);
        }
        let (start, payload) = self.payloads.get(&log.block)?;
        let at = (log.element * 8).checked_sub(*start)?;
        payload.get(at..at + log.entries * 8)
    }
}

fn counter_path(names: &HashMap<u32, (String, u32)>, id: u32) -> String {
    let mut parts = Vec::new();
    let mut at = id;
    while let Some((name, parent)) = names.get(&at).filter(|_| parts.len() < 32) {
        parts.push(name.as_str());
        at = *parent;
    }
    parts.reverse();
    parts.join("/")
}

fn frame(id: u32, table: &Table) -> Result<Frame> {
    let mut logs = Vec::new();
    if let Some((at, count)) = table.vector(10) {
        for index in 0..count {
            let at = at + index * 24;
            let locator = u64_at(table.bytes, at + 8)?;
            if number::<1>(table.bytes, at + 16)?[0] == 0 {
                logs.push(Log {
                    thread: u32_at(table.bytes, at)?,
                    entries: u32_at(table.bytes, at + 4)? as usize,
                    block: (locator >> 32) as u32,
                    element: locator as u32 as usize,
                });
            }
        }
    }
    Ok(Frame {
        id,
        absolute: table.u32(1),
        begin: table.u64(2),
        end: table.u64(3),
        gpu_begin: table.u64(4),
        gpu_end: table.u64(5),
        whole: !table.flag(8) && !table.flag(9),
        logs,
    })
}

/// Follows the scopes of every thread from frame to frame.
#[derive(Default)]
pub(super) struct Walk {
    open: HashMap<u32, Vec<(u32, Labels)>>,
    previous: Option<u32>,
    /// Whether the frame before this one was recorded.
    pub follows: bool,
    /// The share of what the threads logged in this frame that was kept.
    pub kept: f64,
}

/// A thread can log something this long after the frame it still counts to.
const LATE_MS: f64 = 1.0;

impl Walk {
    /// What the threads did in a frame whose logs were kept. Scopes still open
    /// when it ends go on in the next one.
    pub fn frame(&mut self, segment: &Segment, frame: &Frame) -> Vec<ThreadFrame> {
        self.follows = self.previous == Some(frame.absolute.wrapping_sub(1));
        self.previous = Some(frame.absolute);
        if !self.follows {
            self.open.clear();
        }
        let (mut logged, mut kept) = (0, 0);
        let mut threads = Vec::with_capacity(frame.logs.len());
        for log in &frame.logs {
            let gpu = segment
                .threads
                .get(&log.thread)
                .is_some_and(|thread| thread.gpu);
            let open = self.open.entry(log.thread).or_default();
            logged += log.entries;
            // A capture of the rolling log can name what the log had dropped.
            let Some(entries) = segment.entries(log) else {
                open.clear();
                continue;
            };
            if entries.is_empty() && open.is_empty() {
                continue;
            }
            let (begin, end) = match gpu {
                true => (frame.gpu_begin, frame.gpu_end),
                false => (frame.begin, frame.end),
            };
            let mut state = ThreadFrame {
                thread: log.thread,
                gpu,
                ..Default::default()
            };
            let length = end.saturating_sub(begin) as i64;
            let last = thread_frame(entries, begin, length, open, &mut state);
            // What a thread did later was written over its part of this frame.
            if !gpu && last > length + (LATE_MS / segment.cpu_ms) as i64 {
                open.clear();
                continue;
            }
            kept += log.entries;
            threads.push(state);
        }
        self.kept = match kept == logged {
            true => f64::from(u8::from(frame.whole)),
            false => kept as f64 / logged as f64,
        };
        threads
    }
}

/// Gives when the last scope was entered or left.
fn thread_frame(
    entries: &[u8],
    begin: u64,
    length: i64,
    open: &mut Vec<(u32, Labels)>,
    state: &mut ThreadFrame,
) -> i64 {
    let mut stack: Vec<u32> = Vec::new();
    let mut left: Vec<Left> = Vec::new();
    let spans = &mut state.spans;
    let enter = |spans: &mut Vec<Span>, stack: &mut Vec<u32>, timer, at, labels| {
        let parent = stack.last().copied();
        stack.push(spans.len() as u32);
        spans.push(Span {
            timer,
            parent,
            begin: at,
            end: length,
            labels,
        });
    };
    for (timer, labels) in open.drain(..) {
        enter(spans, &mut stack, timer, 0, labels);
    }
    let mut entries = entries
        .chunks_exact(8)
        .map(|entry| u64::from_le_bytes(entry.try_into().expect("eight bytes")));
    let mut last = 0;
    while let Some(entry) = entries.next() {
        let since = ((entry & 0xffff_ffff_ffff).wrapping_sub(begin) << 16) as i64 >> 16;
        if entry >> 61 < 2 {
            last = last.max(since);
        }
        let at = since.clamp(0, length);
        let timer = (entry >> 48) as u32 & 0x1fff;
        match entry >> 61 {
            1 => enter(spans, &mut stack, timer, at, Labels::new()),
            0 => {
                if let Some(index) = stack.pop() {
                    spans[index as usize].end = at;
                } else {
                    let (spans, events) = (spans.len(), state.events.len());
                    left.push(Left {
                        timer,
                        at,
                        spans,
                        events,
                    });
                }
            }
            3 => {
                if let Some(index) = stack.last() {
                    spans[*index as usize].labels.push(entry & 0xffff_ffff_ffff);
                }
            }
            6 => {
                let size = (entry >> 58 & 3) as u32;
                let mut extra = [0u8; 16];
                if size < 3 {
                    for part in 0..size as usize * 2 {
                        let Some(more) = entries.next() else { break };
                        if part < 2 {
                            extra[part * 5..part * 5 + 5].copy_from_slice(&more.to_le_bytes()[..5]);
                        }
                    }
                    if entry >> 60 & 1 == 1 {
                        entries.next();
                    }
                }
                state.events.push(Event {
                    kind: (entry >> 50) as u8,
                    data: entry & 0x3_ffff_ffff_ffff,
                    extra: u64::from_le_bytes(extra[..8].try_into().expect("eight bytes")),
                    span: stack.last().copied(),
                });
            }
            _ => {}
        }
    }
    for index in stack {
        let span = &spans[index as usize];
        open.push((span.timer, span.labels.clone()));
    }
    if !left.is_empty() {
        enclose(&left, state);
    }
    last
}

/// A scope that was left and had been entered where nothing is known of its
/// thread, with how many spans and events there were by then.
struct Left {
    timer: u32,
    at: i64,
    spans: usize,
    events: usize,
}

/// Puts such scopes, the innermost first, around what ran in them.
fn enclose(left: &[Left], state: &mut ThreadFrame) {
    let count = left.len() as u32;
    let outer = |inner: Option<u32>, index: usize, before: fn(&Left) -> usize| match inner {
        Some(inner) => Some(inner + count),
        None => {
            let gone = left.partition_point(|scope| before(scope) <= index) as u32;
            count.checked_sub(gone + 1)
        }
    };
    for (index, span) in state.spans.iter_mut().enumerate() {
        span.parent = outer(span.parent, index, |scope| scope.spans);
    }
    for (index, event) in state.events.iter_mut().enumerate() {
        event.span = outer(event.span, index, |scope| scope.events);
    }
    let scopes = left.iter().rev().enumerate().map(|(index, scope)| Span {
        timer: scope.timer,
        parent: (index as u32).checked_sub(1),
        begin: 0,
        end: scope.at,
        labels: Labels::new(),
    });
    state.spans.splice(..0, scopes);
}

/// One thing a thread did: when, in ticks since the frame began, and what.
#[cfg(test)]
pub(super) enum Did {
    Enter(u64, usize),
    Leave(u64, usize),
    /// Memory a script took.
    Took(u32),
    /// A label of the scope the thread is in.
    Says(&'static str),
}

/// A segment for tests, 100 ticks in a millisecond: the group and name of each
/// timer, the threads, and for each frame its length and what each thread did.
#[cfg(test)]
pub(super) fn sample(
    timers: &[(&str, &str)],
    threads: &[&str],
    frames: &[(u64, Vec<Vec<Did>>)],
) -> Segment {
    let mut segment = Segment {
        payloads: HashMap::default(),
        labels: Vec::new(),
        cpu_ms: 0.01,
        gpu_ms: 0.01,
        platform: String::new(),
        timers: HashMap::default(),
        threads: HashMap::default(),
        counters: Vec::new(),
        frames: Vec::new(),
    };
    for (id, (group, name)) in timers.iter().enumerate() {
        let timer = Timer {
            name: (*name).into(),
            group: (*group).into(),
            user: *group == "User",
        };
        segment.timers.insert(id as u32, timer);
    }
    for (id, name) in threads.iter().enumerate() {
        let thread = Thread {
            name: (*name).into(),
            gpu: false,
        };
        segment.threads.insert(id as u32, thread);
    }
    let (mut log, mut begin) = (Vec::<u64>::new(), 1000);
    let mut texts = Vec::new();
    for (index, (length, did)) in frames.iter().enumerate() {
        let mut logs = Vec::new();
        for (thread, did) in did.iter().enumerate() {
            let element = log.len();
            for did in did {
                match did {
                    Did::Enter(at, timer) => {
                        log.push(1 << 61 | (*timer as u64) << 48 | (begin + at));
                    }
                    Did::Leave(at, timer) => log.push((*timer as u64) << 48 | (begin + at)),
                    Did::Says(text) => {
                        log.push(3 << 61 | texts.len() as u64);
                        texts.extend(text.bytes().chain([0]));
                    }
                    Did::Took(bytes) => {
                        let extra = u64::from(*bytes) << 32;
                        log.push(6 << 61 | 1 << 58 | 20 << 50);
                        log.extend([extra & 0xff_ffff_ffff, extra >> 40]);
                    }
                }
            }
            logs.push(Log {
                thread: thread as u32,
                entries: log.len() - element,
                block: 1,
                element,
            });
        }
        segment.frames.push(Frame {
            id: index as u32 + 1,
            absolute: index as u32 + 1,
            begin,
            end: begin + length,
            gpu_begin: 0,
            gpu_end: 0,
            whole: true,
            logs,
        });
        begin += length;
    }
    let bytes = log.iter().flat_map(|entry| entry.to_le_bytes()).collect();
    segment.payloads.insert(1, (0, bytes));
    segment.labels.push((0, texts.len() as u64, 2, 0));
    segment.payloads.insert(2, (0, texts));
    segment
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written by Roblox's own library, in the form of a phone's page.
    const PAGE: &[u8] = include_bytes!("../fixtures/microprofiler.x.html");

    #[test]
    fn a_page_holds_what_a_recording_holds() {
        let capture = Capture::open(PAGE).unwrap();
        let segment = capture.segment(0).unwrap();
        let [frame] = &segment.frames[..] else {
            panic!("one frame")
        };
        assert_eq!((frame.absolute, frame.end - frame.begin), (1, 99));
        let threads = Walk::default().frame(&segment, frame);
        assert_eq!(segment.threads[&threads[0].thread].name, "Label thread");
        let spans = threads[0].spans.iter().map(|span| {
            let timer = &segment.timers[&span.timer];
            let label = segment.label(span.labels[0]).unwrap();
            (timer.name.as_str(), label, span.begin, span.end)
        });
        assert_eq!(
            spans.collect::<Vec<_>>(),
            [
                ("$Scope", "alpha", 9, 19),
                ("$Scope", "beta", 29, 39),
                ("$ScriptOverflow", "gamma", 49, 59)
            ]
        );
        let used = |counter: &&Counter| counter.path == "frame_stats/basic/memory_used_bytes";
        let used = segment.counters.iter().find(used).unwrap();
        assert_eq!(used.samples, [(1, 64.0 * 1024.0 * 1024.0)]);

        for (bytes, problem) in [
            (&PAGE[..PAGE.len() / 2], "not saved whole"),
            (
                &b"<!DOCTYPE html><html></html>"[..],
                "no MicroProfiler capture",
            ),
        ] {
            let told = Capture::open(bytes).err().unwrap().to_string();
            assert!(told.contains(problem), "{told}");
        }
    }

    #[test]
    fn a_scope_entered_before_what_was_kept_holds_what_ran_in_it() {
        use Did::{Enter, Leave, Took};
        let timers = ["job", "script", "call"].map(|name| ("Script", name));
        let did = vec![
            Took(1),
            Enter(10, 2),
            Leave(20, 2),
            Leave(30, 1),
            Enter(40, 2),
            Took(1),
            Leave(50, 2),
            Leave(60, 0),
            Enter(70, 0),
            Leave(80, 0),
        ];
        let segment = sample(&timers, &["RBX Worker 1"], &[(100, vec![did])]);
        let threads = Walk::default().frame(&segment, &segment.frames[0]);
        let spans = threads[0].spans.iter();
        assert_eq!(
            Vec::from_iter(spans.map(|span| (span.timer, span.parent, span.begin, span.end))),
            [
                (0, None, 0, 60),
                (1, Some(0), 0, 30),
                (2, Some(1), 10, 20),
                (2, Some(0), 40, 50),
                (0, None, 70, 80),
            ]
        );
        let events = threads[0].events.iter().map(|event| event.span);
        assert_eq!(Vec::from_iter(events), [Some(1), Some(3)]);
    }
}
