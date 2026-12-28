//! Scoped, immutable file views for executable-image discovery.
use super::super::kept::Kept;
use super::*;
use crate::app::output::log_global;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::panic::Location;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_SHARE_READ, GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY,
    UnmapViewOfFile,
};
use x64::flow::Code;
use x64::image::Index;

pub(super) struct ImageView {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    _mapping: OwnedHandle,
    _file: fs::File,
    len: usize,
}

impl ImageView {
    pub(super) fn open(path: &Path) -> Result<Self> {
        // Deny writes/deletion while borrowed slices exist. Discovery can
        // scan the image without allocating a second, file-sized heap copy.
        let file = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)?;
        let len = usize::try_from(file.metadata()?.len())?;
        anyhow::ensure!(
            len > 0 && len <= isize::MAX as usize,
            "Invalid Studio image size"
        );
        let mapping = unsafe {
            CreateFileMappingW(
                file.as_raw_handle() as HANDLE,
                null(),
                PAGE_READONLY,
                0,
                0,
                null(),
            )
        };
        anyhow::ensure!(
            !mapping.is_null(),
            "Cannot map Studio image: {}",
            io::Error::last_os_error()
        );
        let mapping = unsafe { OwnedHandle::from_raw_handle(mapping) };
        let view = unsafe { MapViewOfFile(mapping.as_raw_handle(), FILE_MAP_READ, 0, 0, len) };
        anyhow::ensure!(
            !view.Value.is_null(),
            "Cannot read Studio image mapping: {}",
            io::Error::last_os_error()
        );
        Ok(Self {
            view,
            _mapping: mapping,
            _file: file,
            len,
        })
    }

    pub(super) fn bytes(&self) -> &[u8] {
        // The read-only mapping and write-denying file handle outlive this slice.
        unsafe { std::slice::from_raw_parts(self.view.Value.cast(), self.len) }
    }
}

pub(super) fn read_image<T>(
    path: &Path,
    find: impl FnOnce(&PeImage<'_>) -> Result<T>,
) -> Result<T> {
    let view =
        ImageView::open(path).with_context(|| format!("Could not read {}", path.display()))?;
    find(&PeImage {
        index: index(path)?,
        ..PeImage::parse(view.bytes())?
    })
}

/// What tells one file at a path from the next.
type Stamp = [u32; 4];

fn stamp(path: &Path) -> Result<Stamp> {
    // In Wine every opened file costs a dozen requests, and this opens none.
    let mut file: WIN32_FILE_ATTRIBUTE_DATA = unsafe { zeroed() };
    let found = unsafe {
        GetFileAttributesExW(
            wide(path).as_ptr(),
            GetFileExInfoStandard,
            (&raw mut file).cast(),
        )
    };
    if found == 0 {
        let error = io::Error::last_os_error();
        return Err(error).with_context(|| format!("Could not inspect {}", path.display()));
    }
    let written = file.ftLastWriteTime;
    Ok([
        file.nFileSizeHigh,
        file.nFileSizeLow,
        written.dwHighDateTime,
        written.dwLowDateTime,
    ])
}

/// The index of an executable. Its searches follow close on each other, so they
/// share it for a minute, and then its memory is free again.
fn index(path: &Path) -> Result<Arc<Index>> {
    static INDEXES: Mutex<BTreeMap<PathBuf, (Stamp, Arc<Index>)>> = Mutex::new(BTreeMap::new());
    let stamp = stamp(path)?;
    let mut indexes = INDEXES.lock_recover();
    if indexes.is_empty() {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(60));
            INDEXES.lock_recover().clear();
        });
    }
    let (of, index) = indexes.entry(path.to_owned()).or_default();
    if *of != stamp {
        (*of, *index) = (stamp, Arc::default());
    }
    Ok(Arc::clone(index))
}

/// Or why it was not found.
type Found<T> = std::result::Result<T, String>;
type Known<T> = (Stamp, Found<T>);

/// What a search found in each executable, by what it looked at there, or why
/// it found nothing. A build is searched once; only another file at its path
/// is searched again.
pub(super) struct PerBuild<T, K = ()> {
    search: &'static Location<'static>,
    known: Mutex<BTreeMap<(PathBuf, K), Known<T>>>,
}

impl<T: Clone + Serialize + DeserializeOwned> PerBuild<T> {
    pub(super) fn get(
        &self,
        path: &Path,
        find: impl FnOnce(&PeImage<'_>) -> Result<T>,
    ) -> Result<T> {
        self.keyed(path, (), find)
    }
}

impl<T: Clone + Serialize + DeserializeOwned, K: Clone + Ord + Serialize> PerBuild<T, K> {
    /// The place in the source that calls it stands for the search.
    #[track_caller]
    pub(super) const fn new() -> Self {
        Self {
            search: Location::caller(),
            known: Mutex::new(BTreeMap::new()),
        }
    }

    pub(super) fn keyed(
        &self,
        path: &Path,
        key: K,
        find: impl FnOnce(&PeImage<'_>) -> Result<T>,
    ) -> Result<T> {
        self.known(path, key, |key| self.find(path, key, find))
    }

    /// Remembered in this process only: for what is looked up sooner than read
    /// from a file of its own.
    pub(super) fn known(
        &self,
        path: &Path,
        key: K,
        look: impl FnOnce(&K) -> Result<Found<T>>,
    ) -> Result<T> {
        let stamp = stamp(path)?;
        let key = (path.to_owned(), key);
        let known = self
            .known
            .lock_recover()
            .get(&key)
            .filter(|known| known.0 == stamp)
            .map(|known| known.1.clone());
        let found = match known {
            Some(found) => found,
            None => {
                let found = look(&key.1)?;
                self.known
                    .lock_recover()
                    .insert(key, (stamp, found.clone()));
                found
            }
        };
        found.map_err(anyhow::Error::msg)
    }

    fn find(
        &self,
        path: &Path,
        key: &K,
        find: impl FnOnce(&PeImage<'_>) -> Result<T>,
    ) -> Result<Found<T>> {
        let kept = Kept::new(path, &(self.search.file(), self.search.line(), key));
        if let Some(found) = kept.as_ref().and_then(Kept::read) {
            return Ok(Ok(found));
        }
        let started = Instant::now();
        let found = read_image(path, |image| {
            Ok(find(image).map_err(|error| format!("{error:#}")))
        })?;
        if let (Some(kept), Ok(found)) = (kept, &found) {
            let _ = kept.write(found);
        }
        log_global(
            5,
            format_args!(
                "[renium] {} searched {} for {} ms",
                self.search,
                path.display(),
                started.elapsed().as_millis()
            ),
        );
        Ok(found)
    }
}

/// Functions as an executable holds them.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Functions(pub(super) Arc<[(usize, Vec<u8>)]>);

impl Functions {
    pub(super) fn of(image: &PeImage<'_>, functions: &[usize]) -> Result<Self> {
        functions
            .iter()
            .map(|function| {
                let at = *function as u64;
                let code = Code::range(image, at)
                    .filter(|range| range.start == at)
                    .and_then(|range| Code::bytes(image, range.start, range.end))
                    .with_context(|| format!("0x{function:X} is not the start of a function"))?;
                Ok((*function, code.to_vec()))
            })
            .collect::<Result<_>>()
            .map(Self)
    }

    /// Refuses functions the running module does not hold like this.
    pub(super) fn verify(&self, memory: &ProcessMemory, module: &ModuleEntry) -> Result<()> {
        for (function, code) in self.0.iter() {
            anyhow::ensure!(
                memory.read_vec(module.base + function, code.len())? == *code,
                "The function at 0x{function:X} differs from its file; refusing an unverified call"
            );
        }
        Ok(())
    }
}

impl Drop for ImageView {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(self.view);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_image_discovery_releases_file_handles() -> Result<()> {
        let directory = crate::tests::support::temp_dir("native-image-failure");
        let path = directory.join("image.exe");
        assert!(ImageView::open(&path).is_err());
        fs::write(&path, [])?;
        assert!(ImageView::open(&path).is_err());
        fs::remove_file(&path)?;
        fs::write(&path, b"not a PE image")?;
        let discover = || -> Result<()> {
            let mapped = ImageView::open(&path)?;
            PeImage::parse(mapped.bytes())?;
            Ok(())
        };
        assert!(discover().is_err());
        Ok(())
    }
}
