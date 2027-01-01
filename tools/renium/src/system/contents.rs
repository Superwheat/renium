//! What files hold, shared by all who read them: a file that stands as it was
//! last read is not read again while anyone holds what it had.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Duration, SystemTime};

use ahash::AHashMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use sha2::{Digest, Sha256};

use super::files::{hex, is_kept_stage};
use super::listing::is_private;

struct Content {
    bytes: Vec<u8>,
    sha256: OnceLock<([u8; 32], String)>,
}

/// The bytes of a file, whose digest is worked out once.
#[derive(Clone)]
pub(crate) struct FileBytes(Arc<Content>);

impl FileBytes {
    fn digests(&self) -> &([u8; 32], String) {
        self.0.sha256.get_or_init(|| {
            let digest = <[u8; 32]>::from(Sha256::digest(&self.0.bytes));
            (digest, hex(&digest))
        })
    }

    pub(crate) fn digest(&self) -> [u8; 32] {
        self.digests().0
    }

    /// The digest in the digits file names have.
    pub(crate) fn sha256(&self) -> &str {
        &self.digests().1
    }
}

/// How long after a file's last write its stamp can still be that of a later
/// write: the coarsest clock a file system stamps writes with, FAT's two
/// seconds.
pub(crate) const STAMP_SETTLES: Duration = Duration::from_secs(2);

/// The same for a file whose last write was at `modified`: many ticks of the
/// system's clock where that tells that the file system keeps finer times.
fn settles_after(modified: SystemTime) -> Duration {
    let since = modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    if since.subsec_nanos().is_multiple_of(10_000_000) {
        STAMP_SETTLES
    } else {
        Duration::from_millis(100)
    }
}

/// Whether a write later than `at` gives a file another last write than
/// `modified`.
pub(crate) fn has_settled(modified: SystemTime, at: SystemTime) -> bool {
    at.duration_since(modified)
        .is_ok_and(|age| age > settles_after(modified))
}

/// All a write of a file changes without reading the file.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    length: u64,
    modified: SystemTime,
    /// When anything of the file last changed, which a program that sets its
    /// last write back cannot set back too. Some file systems do not tell.
    changed: Option<SystemTime>,
    #[cfg(unix)]
    node: (u64, u64),
    #[cfg(windows)]
    created: u64,
}

/// A file as its folder told of it, before it is read.
#[derive(Clone, Copy)]
pub(crate) struct Seen {
    is_folder: bool,
    stamp: Option<Stamp>,
    /// Whether a later write is sure to change the stamp.
    settled: bool,
}

/// Places as they were looked at, none where nothing was.
#[derive(Default)]
pub(crate) struct Looks(Vec<(PathBuf, Option<Seen>)>);

impl Looks {
    /// Whether what is at `path` is a folder.
    pub(crate) fn at(&mut self, path: &Path) -> Option<bool> {
        let seen = Seen::at(path).ok();
        self.0.push((path.to_path_buf(), seen));
        seen.map(|seen| seen.is_folder)
    }

    /// What was read at `path`, or listed in it, from `begun` on: where it last
    /// changed well before that, it is known again.
    pub(crate) fn read_since(&mut self, path: &Path, begun: SystemTime) {
        let seen = Seen::at(path).ok().map(|seen| Seen {
            settled: (seen.changed()).is_some_and(|changed| has_settled(changed, begun)),
            ..seen
        });
        self.0.push((path.to_path_buf(), seen));
    }

    /// Whether all is still there as it was, a folder with the same entries.
    pub(crate) fn stand(&self) -> bool {
        self.0.iter().all(|(path, seen)| {
            let now = Seen::at(path).ok();
            match (seen, now) {
                (Some(seen), Some(now)) => seen.known_by().is_some() && seen.stamp == now.stamp,
                (seen, now) => seen.is_none() && now.is_none(),
            }
        })
    }
}

struct Held {
    stamp: Stamp,
    content: Weak<Content>,
    sha256: Option<String>,
    round: u32,
}

#[derive(Default)]
struct Memory {
    files: AHashMap<PathBuf, Held>,
    round: u32,
    limit: usize,
}

static MEMORY: LazyLock<Mutex<Memory>> = LazyLock::new(Mutex::default);

impl Memory {
    fn of(path: &Path, stamp: Option<Stamp>) -> (Option<FileBytes>, Option<String>) {
        let Some(stamp) = stamp else {
            return (None, None);
        };
        let mut memory = MEMORY.lock().unwrap_or_else(PoisonError::into_inner);
        let round = memory.round;
        match memory.files.get_mut(path) {
            Some(held) if held.stamp == stamp => {
                held.round = round;
                (held.content.upgrade().map(FileBytes), held.sha256.clone())
            }
            _ => (None, None),
        }
    }

    fn keep(path: &Path, stamp: Stamp, content: Weak<Content>, sha256: Option<String>) {
        let mut memory = MEMORY.lock().unwrap_or_else(PoisonError::into_inner);
        if memory.files.len() >= memory.limit.max(8_192) {
            let round = memory.round;
            memory
                .files
                .retain(|_, held| held.round == round || held.content.strong_count() > 0);
            memory.round = round.wrapping_add(1);
            memory.limit = 2 * memory.files.len();
        }
        let held = Held {
            stamp,
            content,
            sha256,
            round: memory.round,
        };
        memory.files.insert(path.to_path_buf(), held);
    }
}

/// A written store of up to this size is kept in memory for whoever reads it
/// next: Windows looks through a file that was written, and the first read
/// waits for that, up to 30 ms.
pub(crate) const FEW_BYTES: usize = 256 * 1024;

type Written = (PathBuf, Stamp, Arc<Vec<u8>>);

/// The stores this process wrote last into its private copies of projects.
static OWN: Mutex<VecDeque<Written>> = Mutex::new(VecDeque::new());

/// Whether `path` is a store that only this process writes to, so that a write
/// right after another, which can leave the stamp as it is, is one of its own.
fn is_own(path: &Path) -> bool {
    path.extension().is_some_and(|it| it == "renium") && (is_private(path) || is_kept_stage(path))
}

/// Keeps the `bytes` that this process just wrote to `path` where that is a
/// store in a private copy: whoever writes one there says so.
pub(crate) fn note_own(path: &Path, bytes: &[u8]) {
    const KEPT: usize = 16 * FEW_BYTES;
    forget_own(path);
    let few = || is_own(path) && bytes.len() <= FEW_BYTES;
    let Some(stamp) = few().then(|| Seen::at(path).ok()?.stamp).flatten() else {
        return;
    };
    let mut own = OWN.lock().unwrap_or_else(PoisonError::into_inner);
    own.push_back((path.to_path_buf(), stamp, Arc::new(bytes.to_vec())));
    while own.iter().map(|(.., bytes)| bytes.len()).sum::<usize>() > KEPT {
        own.pop_front();
    }
}

/// The file at `path` gets others.
pub(crate) fn forget_own(path: &Path) {
    if is_own(path) {
        let mut own = OWN.lock().unwrap_or_else(PoisonError::into_inner);
        own.retain(|(held, ..)| held != path);
    }
}

/// The bytes of the file at `path`, from memory where `note_own` has them.
pub(crate) fn read_own(path: &Path) -> io::Result<Vec<u8>> {
    let held = is_own(path).then(|| {
        let own = OWN.lock().unwrap_or_else(PoisonError::into_inner);
        let held = own.iter().find(|(held, ..)| held == path)?;
        Some((held.1, Arc::clone(&held.2)))
    });
    match held.flatten() {
        Some((stamp, bytes)) if Seen::at(path)?.stamp == Some(stamp) => Ok(bytes.to_vec()),
        _ => fs::read(path),
    }
}

/// What the file at `path` holds.
pub(crate) fn read(path: &Path) -> io::Result<FileBytes> {
    Seen::at(path)?.read(path)
}

/// The digest and the length of the file at `path`.
pub(crate) fn sha256(path: &Path) -> io::Result<(String, u64)> {
    Seen::at(path)?.sha256(path)
}

/// Whether the file at `path` holds `expected`.
pub(crate) fn holds(path: &Path, expected: &FileBytes) -> io::Result<bool> {
    Seen::at(path)?.holds(path, expected)
}

impl Seen {
    #[cfg(unix)]
    pub(crate) fn at(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::metadata(path)?;
        let changed = u64::try_from(metadata.ctime())
            .ok()
            .zip(u32::try_from(metadata.ctime_nsec()).ok())
            .map(|(seconds, nanos)| SystemTime::UNIX_EPOCH + Duration::new(seconds, nanos));
        Ok(Self::of(&metadata, changed))
    }

    #[cfg(windows)]
    pub(crate) fn at(path: &Path) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
        let opened = fs::File::options()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path);
        match opened {
            Ok(file) => Ok(Self::of(&file.metadata()?, changed_at(&file))),
            Err(_) => fs::metadata(path).map(|metadata| Self::of(&metadata, None)),
        }
    }

    /// When this computer last changed the entry, which no program that unpacks
    /// or copies files can set.
    pub(crate) fn changed(&self) -> Option<SystemTime> {
        self.stamp?.changed
    }

    /// Its length and its last write.
    pub(crate) fn written(&self) -> Option<(u64, SystemTime)> {
        self.stamp.map(|stamp| (stamp.length, stamp.modified))
    }

    /// The stamp by which the file is known again.
    fn known_by(&self) -> Option<Stamp> {
        self.stamp.filter(|_| self.settled)
    }

    fn of(metadata: &fs::Metadata, changed: Option<SystemTime>) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        let stamp = metadata.modified().ok().map(|modified| Stamp {
            length: metadata.len(),
            modified,
            changed,
            #[cfg(unix)]
            node: (metadata.dev(), metadata.ino()),
            #[cfg(windows)]
            created: metadata.creation_time(),
        });
        let now = SystemTime::now();
        Self {
            is_folder: metadata.is_dir(),
            stamp,
            settled: changed.is_some_and(|changed| has_settled(changed, now)),
        }
    }

    fn read(self, path: &Path) -> io::Result<FileBytes> {
        if let (Some(held), _) = Memory::of(path, self.known_by()) {
            return Ok(held);
        }
        let read = FileBytes::from(fs::read(path)?);
        self.keep(path, &read, None);
        Ok(read)
    }

    pub(crate) fn sha256(self, path: &Path) -> io::Result<(String, u64)> {
        let known_by = self.known_by();
        match (Memory::of(path, known_by), known_by) {
            ((_, Some(sha256)), Some(stamp)) => return Ok((sha256, stamp.length)),
            ((Some(held), _), _) => {
                let sha256 = held.sha256().to_owned();
                self.keep(path, &held, Some(sha256.clone()));
                return Ok((sha256, held.len() as u64));
            }
            _ => {}
        }
        let read = FileBytes::from(fs::read(path)?);
        let sha256 = read.sha256().to_owned();
        self.keep(path, &read, Some(sha256.clone()));
        Ok((sha256, read.len() as u64))
    }

    fn holds(self, path: &Path, expected: &FileBytes) -> io::Result<bool> {
        if (self.stamp).is_some_and(|stamp| stamp.length != expected.len() as u64) {
            return Ok(false);
        }
        if let (Some(held), _) = Memory::of(path, self.known_by()) {
            return Ok(held == *expected);
        }
        let mut file = fs::File::open(path)?;
        let mut part = [0_u8; 64 * 1024];
        let mut left = expected.as_slice();
        loop {
            let read = file.read(&mut part)?;
            if read == 0 {
                break;
            }
            let Some(rest) = left.strip_prefix(&part[..read]) else {
                return Ok(false);
            };
            left = rest;
        }
        if left.is_empty() {
            self.keep(path, expected, None);
        }
        Ok(left.is_empty())
    }

    fn keep(self, path: &Path, content: &FileBytes, sha256: Option<String>) {
        if let Some(stamp) = self.known_by()
            && stamp.length == content.len() as u64
        {
            let sha256 =
                sha256.or_else(|| content.0.sha256.get().map(|(_, sha256)| sha256.clone()));
            Memory::keep(path, stamp, Arc::downgrade(&content.0), sha256);
        }
    }
}

#[cfg(windows)]
fn changed_at(file: &fs::File) -> Option<SystemTime> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
    };
    /// The ticks of 100 ns from the start of 1601 to that of 1970.
    const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
    let mut basic = FILE_BASIC_INFO {
        CreationTime: 0,
        LastAccessTime: 0,
        LastWriteTime: 0,
        ChangeTime: 0,
        FileAttributes: 0,
    };
    let told = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            std::ptr::from_mut(&mut basic).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    let ticks = u64::try_from(basic.ChangeTime - UNIX_EPOCH_TICKS).ok()?;
    let since = Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100);
    (told != 0).then(|| SystemTime::UNIX_EPOCH + since)
}

impl Deref for FileBytes {
    type Target = Vec<u8>;

    fn deref(&self) -> &Vec<u8> {
        &self.0.bytes
    }
}

impl AsRef<[u8]> for FileBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0.bytes
    }
}

impl PartialEq for FileBytes {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0.bytes == other.0.bytes
    }
}

impl Eq for FileBytes {}

#[cfg(test)]
impl std::fmt::Debug for FileBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", String::from_utf8_lossy(&self.0.bytes))
    }
}

impl PartialEq<[u8]> for FileBytes {
    fn eq(&self, other: &[u8]) -> bool {
        self.0.bytes == other
    }
}

impl From<Vec<u8>> for FileBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self(Arc::new(Content {
            bytes,
            sha256: OnceLock::new(),
        }))
    }
}

impl From<&[u8]> for FileBytes {
    fn from(bytes: &[u8]) -> Self {
        bytes.to_vec().into()
    }
}

impl From<&Vec<u8>> for FileBytes {
    fn from(bytes: &Vec<u8>) -> Self {
        bytes.clone().into()
    }
}

impl<const N: usize> From<&[u8; N]> for FileBytes {
    fn from(bytes: &[u8; N]) -> Self {
        bytes.to_vec().into()
    }
}

impl From<&FileBytes> for FileBytes {
    fn from(shared: &FileBytes) -> Self {
        shared.clone()
    }
}

impl From<String> for FileBytes {
    fn from(text: String) -> Self {
        text.into_bytes().into()
    }
}

impl From<&str> for FileBytes {
    fn from(text: &str) -> Self {
        text.as_bytes().into()
    }
}

impl From<FileBytes> for Vec<u8> {
    fn from(file: FileBytes) -> Self {
        Arc::try_unwrap(file.0).map_or_else(|shared| shared.bytes.clone(), |own| own.bytes)
    }
}

impl Serialize for FileBytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.bytes.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for FileBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<u8>::deserialize(deserializer).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::files::{create_unique_directory, sha256_hex, write_bytes_if_changed};

    #[test]
    fn a_file_that_stands_is_read_once_and_a_written_one_again() -> anyhow::Result<()> {
        let folder = create_unique_directory(&std::env::temp_dir(), "renium-contents")?;
        let path = folder.join("a.luau");
        let before = SystemTime::now() - Duration::from_secs(60);
        let write = |text: &str, at: SystemTime| -> io::Result<()> {
            fs::write(&path, text)?;
            fs::File::options()
                .write(true)
                .open(&path)?
                .set_modified(at)
        };
        write("return 1", before)?;
        std::thread::sleep(Duration::from_millis(150));
        let first = read(&path)?;
        let again = read(&path)?;
        assert!(Arc::ptr_eq(&first.0, &again.0), "the same bytes are shared");
        assert!(holds(&path, &first)?);
        assert_eq!(sha256(&path)?, (sha256_hex(b"return 1"), 8));

        write("return 2", before)?;
        assert!(!holds(&path, &first)?);
        assert_eq!(*read(&path)?, *b"return 2");
        assert_eq!(sha256(&path)?, (sha256_hex(b"return 2"), 8));

        drop((first, again));
        assert_eq!(*read(&path)?, *b"return 2");
        assert!(holds(&path, &"return 2".into())?);
        Ok(())
    }

    #[test]
    fn a_store_written_into_a_private_copy_is_read_from_memory_while_it_stands()
    -> anyhow::Result<()> {
        let folder = create_unique_directory(&std::env::temp_dir(), "renium-contents")?;
        let is_kept = |path: &Path| {
            let own = OWN.lock().unwrap_or_else(PoisonError::into_inner);
            own.iter().any(|(held, ..)| held == path)
        };
        let private = folder.join(".renium");
        fs::create_dir(&private)?;
        let store = private.join("Workspace.renium");
        write_bytes_if_changed(&store, b"first")?;
        assert!(is_kept(&store), "a store of the copy is kept");
        assert_eq!(read_own(&store)?, b"first");

        // Whatever else writes it, or a write of its own that is not told.
        fs::write(&store, b"another")?;
        assert_eq!(read_own(&store)?, b"another");
        write_bytes_if_changed(&store, b"second")?;
        crate::system::files::atomic_write_file(&store, b"fourth")?;
        assert!(!is_kept(&store), "a file put in its place ends that");
        assert_eq!(read_own(&store)?, b"fourth");
        fs::remove_file(&store)?;
        assert!(read_own(&store).is_err());

        for other in [folder.join("Workspace.renium"), private.join("a.luau")] {
            write_bytes_if_changed(&other, b"1")?;
            assert!(!is_kept(&other), "{} is not kept", other.display());
        }
        write_bytes_if_changed(&store, &vec![0; FEW_BYTES + 1])?;
        assert!(!is_kept(&store), "a large store is not kept");
        Ok(())
    }

    #[test]
    fn a_file_just_written_is_read_each_time() -> anyhow::Result<()> {
        let folder = create_unique_directory(&std::env::temp_dir(), "renium-contents")?;
        let path = folder.join("a.luau");
        let whole_seconds = SystemTime::UNIX_EPOCH
            + Duration::from_secs(
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)?
                    .as_secs(),
            );
        for text in ["return 1", "return 2", "return 3"] {
            fs::write(&path, text)?;
            let file = fs::File::options().write(true).open(&path)?;
            file.set_modified(whole_seconds)?;
            assert_eq!(*read(&path)?, *text.as_bytes());
            assert_eq!(sha256(&path)?.0, sha256_hex(text.as_bytes()));
        }
        Ok(())
    }

    #[test]
    fn files_nobody_asks_about_are_forgotten() {
        let stamp = Stamp {
            length: 0,
            modified: SystemTime::UNIX_EPOCH,
            changed: None,
            #[cfg(unix)]
            node: (0, 0),
            #[cfg(windows)]
            created: 0,
        };
        for number in 0..100_000 {
            let path = PathBuf::from(format!("stage-{number}/a.luau"));
            Memory::keep(&path, stamp, Weak::new(), Some(String::new()));
        }
        let memory = MEMORY.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(memory.files.len() < 40_000, "{} kept", memory.files.len());
    }
}
