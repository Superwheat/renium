//! Engine access for native-root writes. The routing and transaction fences
//! stay in `native_root_writer` and run unchanged in its tests.
use crate::studio::bridge::BridgeServer;
use crate::studio::native::field_batch::{
    NATIVE_FIELDS_PER_TASK, NativeField, NativeFieldValue, NativePropertyPath,
};
#[cfg(any(windows, target_os = "macos"))]
use crate::studio::native::serializer;
use anyhow::Result;
use std::time::Duration;

/// The runtime, process and window of the Studio that `bridge` edits.
pub(super) fn studio(bridge: &BridgeServer) -> Result<(String, u32, String)> {
    use crate::studio::bridge::BridgeTarget;
    let info = bridge.cached_bridge_info_for_target(BridgeTarget::Edit);
    #[cfg(test)]
    if TEST_ACCESS.with_borrow(Option::is_some) {
        let runtime_id = info.map(|info| info.runtime_id).unwrap_or_default();
        return Ok((runtime_id, 0, "test".into()));
    }
    let info = info?;
    #[cfg(any(windows, target_os = "macos"))]
    {
        let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, &info.runtime_id)?;
        let title = serializer::target_name(pid, &info.place_name)?;
        Ok((info.runtime_id, pid, title))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    anyhow::bail!(
        "{} is not in reach: native access requires Windows or macOS",
        info.place_name
    )
}

pub(super) enum Batch {
    #[cfg(any(windows, target_os = "macos"))]
    Engine(Box<serializer::NativePropertyBatch>),
    #[cfg(test)]
    Test(TestState, Vec<String>),
}

impl Batch {
    pub(super) fn new(pid: u32, title: &str, paths: &[NativePropertyPath<'_>]) -> Result<Self> {
        #[cfg(test)]
        if let Some(state) = TEST_ACCESS.with_borrow(Clone::clone) {
            let paths = paths.iter().map(|path| {
                let parts = path.segments.iter().zip(path.ordinals);
                let parts = parts.map(|(name, ordinal)| format!("{name}[{ordinal}]"));
                parts.collect::<Vec<_>>().join(".")
            });
            return Ok(Self::Test(state, paths.collect()));
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            let timeout = Duration::from_secs(30);
            serializer::NativePropertyBatch::new(pid, title, paths, timeout)
                .map(Box::new)
                .map(Self::Engine)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (pid, title, paths);
            anyhow::bail!("Native property access requires Windows or macOS")
        }
    }

    /// Reads or sets the first of `fields`, as many as fit in one engine task.
    pub(super) fn run(
        &mut self,
        fields: &[NativeField<'_>],
        timeout: Duration,
    ) -> Result<Vec<Result<NativeFieldValue>>> {
        let fields = &fields[..fields.len().min(NATIVE_FIELDS_PER_TASK)];
        match self {
            #[cfg(any(windows, target_os = "macos"))]
            Self::Engine(batch) => batch.prepare_fields(fields)?.run_fields(timeout),
            #[cfg(test)]
            Self::Test(state, paths) => {
                let _ = timeout;
                let fields = fields.iter().map(|field| {
                    let name = format!("{}:{}", paths[field.target], field.property);
                    (name, field.text.map(str::to_owned))
                });
                state.borrow_mut().run(&fields.collect::<Vec<_>>())
            }
        }
    }
}

pub(super) enum Terrain {
    #[cfg(any(windows, target_os = "macos"))]
    Engine(Box<serializer::NativeTerrain>),
    #[cfg(test)]
    Test { state: TestState, queried: bool },
}

impl Terrain {
    pub(super) fn expect(&mut self, baseline: &str) -> Result<()> {
        match self {
            #[cfg(any(windows, target_os = "macos"))]
            Self::Engine(terrain) => terrain.expect(baseline),
            #[cfg(test)]
            Self::Test { .. } => {
                let _ = baseline;
                Ok(())
            }
        }
    }
    pub(super) fn lock_baseline(&mut self, token: &str) -> Result<()> {
        match self {
            #[cfg(any(windows, target_os = "macos"))]
            Self::Engine(terrain) => terrain.lock_baseline(token),
            #[cfg(test)]
            Self::Test { .. } => {
                let _ = token;
                Ok(())
            }
        }
    }
    pub(super) fn write_after_clear(
        &mut self,
        token: &str,
        smooth: Option<&[u8]>,
        physics: Option<&[u8]>,
    ) -> Result<bool> {
        match self {
            #[cfg(any(windows, target_os = "macos"))]
            Self::Engine(terrain) => terrain.write_after_clear(token, smooth, physics),
            #[cfg(test)]
            Self::Test { state, queried, .. } => {
                let _ = token;
                *queried = true;
                let grids = [smooth, physics].into_iter().flatten().count();
                state.borrow_mut().writes += grids;
                Ok(grids > 0)
            }
        }
    }
    pub(super) fn write(
        &mut self,
        token: &str,
        smooth: Option<&[u8]>,
        physics: Option<&[u8]>,
    ) -> Result<bool> {
        match self {
            #[cfg(any(windows, target_os = "macos"))]
            Self::Engine(terrain) => terrain.write(token, smooth, physics),
            #[cfg(test)]
            Self::Test { state, queried, .. } => {
                let _ = token;
                *queried = true;
                let grids = [smooth, physics].into_iter().flatten().count();
                state.borrow_mut().writes += grids;
                Ok(grids > 0)
            }
        }
    }
    pub(super) fn fingerprint(&self) -> String {
        match self {
            #[cfg(any(windows, target_os = "macos"))]
            Self::Engine(terrain) => terrain.fingerprint(),
            #[cfg(test)]
            Self::Test { state, queried, .. } => {
                if !*queried {
                    return base64::encode([0u8; 64]);
                }
                let fp = &state.borrow().fingerprint;
                if fp.is_empty() {
                    "test-baseline".into()
                } else {
                    fp.clone()
                }
            }
        }
    }
}

pub(super) fn prepare_terrain(
    pid: u32,
    title: &str,
    segments: &[String],
    ordinals: &[usize],
    timeout: Duration,
) -> Result<Terrain> {
    #[cfg(test)]
    if let Some(state) = TEST_ACCESS.with_borrow(Clone::clone) {
        return Ok(Terrain::Test {
            state,
            queried: false,
        });
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        serializer::prepare_terrain(pid, title, segments, ordinals, timeout)
            .map(Box::new)
            .map(Terrain::Engine)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (pid, title, segments, ordinals, timeout);
        anyhow::bail!("Native Terrain access requires Windows or macOS")
    }
}

pub(super) fn register_history(pid: u32, title: &str, token: &str, terrain: bool) -> Result<()> {
    #[cfg(test)]
    if TEST_ACCESS.with_borrow(Option::is_some) {
        return Ok(());
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        serializer::register_history_if_available(pid, title, token, terrain).map(|_| ())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (pid, title, token, terrain);
        anyhow::bail!("Native history access requires Windows or macOS")
    }
}

#[cfg(test)]
pub(super) type TestState = std::rc::Rc<std::cell::RefCell<TestAccess>>;
#[cfg(test)]
#[derive(Default)]
pub(super) struct TestAccess {
    /// What the properties hold, by path and name.
    pub fields: std::collections::BTreeMap<String, String>,
    /// How many fields each task had, and of these how many it set.
    pub tasks: Vec<(usize, usize)>,
    /// How many fields a task has time for, when not all.
    pub time: Option<usize>,
    /// Values that a setter leaves for a later task, each after some reads.
    pub settling: Vec<(usize, String, String)>,
    pub fingerprint: String,
    pub writes: usize,
}
#[cfg(test)]
impl TestAccess {
    fn run(
        &mut self,
        fields: &[(String, Option<String>)],
    ) -> Result<Vec<Result<NativeFieldValue>>> {
        for (reads, name, value) in &mut self.settling {
            if *reads == 0 {
                self.fields.insert(name.clone(), value.clone());
            }
            *reads = reads.wrapping_sub(1);
        }
        let done = &fields[..fields.len().min(self.time.unwrap_or(usize::MAX))];
        let mut set = 0;
        let mut values = Vec::new();
        for (name, wanted) in done {
            let held = self.fields.get(name).cloned();
            values.push(match (held, wanted) {
                (None, _) => Err(anyhow::anyhow!("no such property")),
                (Some(text), Some(wanted)) if text != *wanted => {
                    set += 1;
                    if !(self.settling.iter()).any(|(_, settling, _)| settling == name) {
                        self.fields.insert(name.clone(), wanted.clone());
                    }
                    Ok(NativeFieldValue { text, set: true })
                }
                (Some(text), _) => Ok(NativeFieldValue { text, set: false }),
            });
        }
        self.tasks.push((fields.len(), set));
        Ok(values)
    }
}
#[cfg(test)]
thread_local! { pub(super) static TEST_ACCESS: std::cell::RefCell<Option<TestState>> = const { std::cell::RefCell::new(None) }; }
