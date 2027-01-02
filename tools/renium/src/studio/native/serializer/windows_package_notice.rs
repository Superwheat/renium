//! Turns off Studio's notice about modified packages by its own flag. Only
//! GetFastFlag can confirm that the flag is the right one. The work runs in the
//! background; transient failures retry, and the watcher stays available.
use super::*;
use crate::system::files::atomic_write_file;

const NAME: &str = "RemovePackageModificationPopupDialog";

/// The address of the flag's value in this Studio, and what it holds.
fn flag(memory: &ProcessMemory, studio: &ModuleEntry) -> Result<(usize, bool)> {
    static FLAGS: PerBuild<(usize, [u32; 3])> = PerBuild::new();
    let (flag, stamp) = FLAGS
        .get(&studio.path, |image| {
            Ok((x64::flags::storage(image, NAME)?, image.image_stamp))
        })
        .context(Disposition::Terminal)?;
    verify_loaded_image(memory, studio, stamp)?;
    let value = memory.read_vec(studio.base + flag, 1)?[0];
    anyhow::ensure!(value <= 1, Disposition::Terminal);
    Ok((studio.base + flag, value != 0))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Disposition {
    Terminal,
    Transient,
    Readback,
}
impl std::fmt::Display for Disposition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Package flag {self:?}")
    }
}
fn classify(error: &anyhow::Error) -> Disposition {
    use properties::NativeError;
    if error.downcast_ref::<Disposition>() == Some(&Disposition::Terminal)
        || matches!(
            error.downcast_ref::<NativeError>(),
            Some(NativeError::Unsupported(_))
        )
        || matches!(error.downcast_ref::<NativeError>(), Some(NativeError::Task(exit, status, _))
            if [*exit, *status].iter().any(|code| matches!(code, 0xE405 | 0xE40A | 0xE411)))
    {
        Disposition::Terminal
    } else {
        Disposition::Transient
    }
}

static SEARCHES: OnceLock<Searches> = OnceLock::new();
fn cache_path(pid: u32, identity: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "renium-native/package-flag-by-name-{pid}-{identity}.json"
    ))
}
// Only terminal answers survive a daemon reconnect.
fn remembered(
    path: &Path,
    work: impl FnOnce(bool) -> Result<serde_json::Value>,
) -> Result<serde_json::Value> {
    fs::create_dir_all(path.parent().context("Missing cache directory")?)?;
    let _lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(path.with_extension("lock"))?;
    let saved = match fs::read(path) {
        Ok(bytes) => Some(
            serde_json::from_slice::<std::result::Result<serde_json::Value, String>>(&bytes)
                .unwrap_or(Ok(serde_json::Value::Null)),
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(Err(error)) = saved {
        return Err(anyhow::Error::msg(error)).context(Disposition::Terminal);
    }
    let answer = work(saved.is_some() || path.with_extension("submitted").try_exists()?);
    if answer.as_ref().err().map(classify) != Some(Disposition::Transient) {
        let stored = answer.as_ref().map_err(|e| format!("{e:#}"));
        atomic_write_file(path, &serde_json::to_vec(&stored)?)?;
        if let Err(error) = &answer {
            crate::app::output::log_global(
                2,
                format_args!("[renium] package flag unavailable; using dialog watcher: {error:#}"),
            );
        }
    }
    answer
}

/// Removes what Studios that have ended left here. Their number stands in the
/// names, and Wine reads the whole folder for every new name.
fn forget_ended(directory: &Path, runs: impl Fn(u32) -> bool) {
    let mut running = HashMap::new();
    for file in fs::read_dir(directory).into_iter().flatten().flatten() {
        let name = file.file_name();
        let pid =
            (name.to_str()).and_then(|name| name.split('-').find_map(|part| part.parse().ok()));
        if pid.is_some_and(|pid| !*running.entry(pid).or_insert_with(|| runs(pid))) {
            let _ = fs::remove_file(file.path());
        }
    }
}

fn reserve(path: &Path) -> Result<bool> {
    use std::io::Write;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path.with_extension("submitted"))
    {
        Ok(mut marker) => {
            marker.write_all(b"write submitted\n")?;
            marker.sync_all()?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[derive(Default)]
struct Searches(Arc<Mutex<HashSet<(u32, String)>>>);
impl Searches {
    fn request(
        &self,
        key: (u32, String),
        connected: impl Fn() -> bool + Send + 'static,
        mut work: impl FnMut() -> Result<serde_json::Value> + Send + 'static,
    ) -> Result<bool> {
        if !self.0.lock_recover().insert(key.clone()) {
            return Ok(false);
        }
        let searches = Arc::clone(&self.0);
        let cleanup = crate::system::files::OnDrop::new(move || {
            searches.lock_recover().remove(&key);
        });
        std::thread::Builder::new().name("package flag".into()).spawn(move || {
            let _cleanup = cleanup;
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
            if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) } == 0 { return; }
            let last = std::cell::Cell::new((Instant::now() - Duration::from_secs(1), false));
            let alive = || {
                if last.get().0.elapsed() >= Duration::from_secs(1) { last.set((Instant::now(), connected())); }
                last.get().1
            };
            for attempt in 0..8 {
                if !alive() { return; }
                let Err(error) = work() else { return; };
                if classify(&error) == Disposition::Terminal { return; }
                if attempt == 7 {
                    crate::app::output::log_global(3, format_args!("[renium] package flag not this session; reconnect to retry: {error:#}"));
                    return;
                }
                std::thread::sleep(Duration::from_millis(250 << attempt.min(5)));
            }
        })?;
        Ok(true)
    }
}

fn enable(pid: u32, path: &Path, read_only: bool) -> Result<serde_json::Value> {
    let mut getter = properties::prepare_package_flag(pid)?;
    let already_set = getter.package_flag(None)?;
    if !already_set {
        anyhow::ensure!(!read_only, Disposition::Readback);
        let current = modules(pid)?;
        let memory = ProcessMemory::open_read_only(pid)?;
        let (found, _) = flag(&memory, studio_module(&current)?)?;
        anyhow::ensure!(reserve(path)?, Disposition::Readback);
        anyhow::ensure!(getter.package_flag(Some(found))?, Disposition::Terminal);
    }
    Ok(
        serde_json::json!({"value":true,"confirmedBy":"DataModel.GetFastFlag","alreadySet":already_set}),
    )
}

// Connect/setup only starts work or reads the completed answer. It never waits.
pub(crate) fn suppress_package_notices(pid: u32) -> Result<()> {
    let identity = crate::app::update::process_start_identity(pid)
        .context("Cannot identify Studio process; use the dialog watcher")?;
    let path = cache_path(pid, &identity);
    SEARCHES.get_or_init(Default::default).request(
        (pid, identity.clone()),
        move || {
            crate::app::update::process_start_identity(pid).as_deref() == Some(&identity)
                && (super::super::host::serves()
                    || crate::studio::bridge::package_notice_connected(pid))
        },
        move || {
            let answer = remembered(&path, |read_only| enable(pid, &path, read_only));
            let runs = |pid| crate::app::update::process_start_identity(pid).is_some();
            if let Some(directory) = path.parent() {
                forget_ended(directory, runs);
                forget_ended(&directory.join("answers"), runs);
            }
            answer
        },
    )?;
    Ok(())
}

/// The answer of the background work once there is one, and where the flag is.
pub(super) fn probe(memory: &ProcessMemory, studio: &ModuleEntry) -> Result<serde_json::Value> {
    let (address, value) = flag(memory, studio)?;
    let mut report = serde_json::json!({"flagRva": address - studio.base, "value": value});
    if memory.file.is_some() {
        report["runningOnly"] = "whether DataModel.GetFastFlag confirms the flag".into();
        return Ok(report);
    }
    let identity =
        crate::app::update::process_start_identity(memory.pid).context("Studio ended")?;
    match fs::File::open(cache_path(memory.pid, &identity)) {
        Ok(file) => {
            let answer: std::result::Result<serde_json::Value, String> =
                serde_json::from_reader(file.take(65536))?;
            report["answer"] = answer.map_err(anyhow::Error::msg)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_names_what_became_of_the_flag() {
        let told = anyhow::anyhow!("no such flag").context(Disposition::Readback);
        assert_eq!(format!("{told:#}"), "Package flag Readback: no such flag");
    }

    #[test]
    fn submitted_marker_is_durable_before_write_and_never_allows_another_writer() -> Result<()> {
        let directory = crate::tests::support::temp_dir("package-marker");
        let path = directory.join("answer.json");
        let writes = std::cell::Cell::new(0);
        remembered(&path, |read_only| {
            assert!(!read_only);
            assert!(reserve(&path)?);
            assert_eq!(
                fs::read(path.with_extension("submitted"))?,
                b"write submitted\n"
            );
            writes.set(writes.get() + 1);
            Err(anyhow::anyhow!("timed out"))
        })
        .unwrap_err();
        assert!(!path.exists());
        for value in [false, true] {
            let result = remembered(&path, |read_only| {
                assert!(read_only);
                assert!(!reserve(&path)?);
                value
                    .then_some(serde_json::json!({"value":true}))
                    .context(Disposition::Readback)
            });
            assert_eq!(result.is_ok(), value);
        }
        assert_eq!(writes.get(), 1);
        for file in [
            path.clone(),
            path.with_extension("submitted"),
            path.with_extension("lock"),
        ] {
            fs::remove_file(file)?;
        }
        fs::remove_dir(directory)?;
        Ok(())
    }

    #[test]
    fn only_what_ended_studios_left_goes() -> Result<()> {
        let directory = crate::tests::support::temp_dir("package-ended");
        fs::create_dir_all(&directory)?;
        let kept = [
            "package-flag-by-name-7-900.json",
            "package-flag-by-name-7-900.lock",
            "attributes-7-00000000000000000000000000000008.tmp",
            "renium-studio-helper-00000000000000ff.dll",
        ];
        let ended = [
            "package-flag-by-name-8-7.submitted",
            "attributes-8-00000000000000000000000000000007.tmp",
        ];
        for name in kept.iter().chain(&ended) {
            fs::write(directory.join(name), b"")?;
        }
        forget_ended(&directory, |pid| pid == 7);
        for name in kept {
            fs::remove_file(directory.join(name))?;
        }
        fs::remove_dir(directory)?;
        Ok(())
    }

    #[test]
    fn forged_terminal_answers_are_verified_without_writing() -> Result<()> {
        let directory = crate::tests::support::temp_dir("package-forged-answer");
        let path = directory.join("answer.json");
        fs::write(
            &path,
            br#"{"Ok":{"value":true,"values":[1],"distinct":true}}"#,
        )?;
        for engine in [false, true] {
            let result = remembered(&path, |read_only| {
                assert!(read_only, "disk answer authorised a write");
                engine
                    .then_some(serde_json::json!({"value":true}))
                    .context(Disposition::Readback)
            });
            assert_eq!(result.is_ok(), engine);
        }
        fs::remove_file(&path)?;
        fs::remove_file(path.with_extension("lock"))?;
        fs::remove_dir(directory)?;
        Ok(())
    }
}
