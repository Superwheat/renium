//! Where Studio loads its own panels into a data model: the task that does so,
//! the choice between the panels, and the end of what keeps them. Renium's part
//! in Studio learns it from a file, so that a test Renium starts leaves out
//! those that only a person looks at.
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::super::arm64_flow::{Flow, Root, Value};
use super::image::{Image, one};
use super::*;

const LOADER: &str = "DataModelPluginLoader";
const OWN_LOADERS: [&str; 2] = [
    "RBX::Studio::AssetDataModelPluginLoader",
    "RBX::Studio::StandaloneDataModelPluginLoader",
];
const TASK: &str = "AssetDataModelPluginLoader/LoadInitialPlugins";
const LOADING: &str = "[FLog::PluginLoadingEnhanced] Loading initial plugins for datamodel {}";
const ALLOWED: &str = "StudioPlayModeAllowedBuiltins";
/// How many values the task keeps, the loader first.
const KEPT: i64 = 4;
const THIS: Value = Value {
    root: Root::Argument(0),
    offset: 0,
};

/// A call, or a jump in place of a last call, and the function it leads to.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Call {
    pub what: Cow<'static, str>,
    pub at: u64,
    pub function: u64,
}

pub(super) fn calls(image: &Image) -> Result<Vec<Call>> {
    let tables = tables(image);
    let table = |kind| tables.get(kind).cloned().unwrap_or_default();
    let list = list(image)?;
    // One look through Studio's code for all of them.
    let [loads, starts, readers, loaders] = users(
        image,
        [
            image.strings(LOADING),
            image.strings(TASK),
            BTreeSet::from([list]),
            table(LOADER),
        ],
    );
    let load = one(loads, "function that loads a data model's panels")?;
    let (batch, allows) = batch(image, load, readers)?;
    let (end, ends) = end(image, OWN_LOADERS.map(table), &loaders)?;
    let task = task(image, starts, batch)?;
    let callers = image.callers(&BTreeSet::from([load, batch, allows, end]));
    let sites = |function, by: &dyn Fn(u64) -> bool| {
        let calls = callers.iter().filter(|(_, _, to)| *to == function);
        let calls = calls.filter(|(caller, ..)| by(*caller));
        calls.map(|(_, at, _)| *at).collect::<Vec<_>>()
    };
    let loads = sites(load, &|_| true);
    anyhow::ensure!(
        loads.len() >= OWN_LOADERS.len(),
        "Studio loads the panels of only {} kinds of data models",
        loads.len()
    );
    let found = [
        ("make", task.make, task.makes),
        ("track", task.track, vec![task.tracks]),
        ("load", load, loads),
        ("batch", batch, sites(batch, &|_| true)),
        ("allows", allows, sites(allows, &|caller| caller == batch)),
        ("end", end, sites(end, &|caller| ends.contains(&caller))),
    ];
    let calls = found.into_iter().flat_map(|(what, function, sites)| {
        let call = move |at| Call {
            what: Cow::Borrowed(what),
            at,
            function,
        };
        sites.into_iter().map(call)
    });
    Ok(calls.collect())
}

/// Leaves the places where a Studio looks for them as it starts, and has this
/// one look now in case it started before.
pub(crate) fn find_panels(pid: u32) -> Result<()> {
    let build = lookup::Build::of(&process_executable_path(pid)?)?;
    let image = &build.image;
    let id = image.uuid.map(|byte| format!("{byte:02x}")).concat();
    let name = format!("panels-{id}.txt");
    let rva = |address| address - image.base;
    let lines = |calls: &[Call]| {
        (calls.iter())
            .map(|call| {
                let (at, function) = (rva(call.at), rva(call.function));
                format!("{} {at:x} {function:x}\n", call.what)
            })
            .collect::<String>()
    };
    // Of the places, a Studio without a window needs those of its player's
    // input, and it reads no other folder.
    if let Some(folder) = folder_of(pid) {
        let own = lines(&build.player_input()?);
        atomic_write_file(&folder.join(name), own.as_bytes())?;
        return launch_guard(pid, LaunchGuard::FindPlayerInput).map(drop);
    }
    let path = crate::app::update::user_data_dir()?.join(name);
    let found = [
        build.panels(),
        build.mesh_wait(),
        build.settings_wait(),
        build.test_copy(),
        build.player_input(),
    ];
    let text = (found.iter().flatten())
        .map(|calls| lines(calls))
        .collect::<String>();
    if fs::read(&path).ok().as_deref() != Some(text.as_bytes()) {
        atomic_write_file(&path, text.as_bytes())?;
    }
    let changed = launch_guard(pid, LaunchGuard::FindPanels);
    found.into_iter().collect::<Result<Vec<_>>>()?;
    changed.map(drop)
}

/// While the result lives, Studio leaves those panels out of a test, and loads
/// them once somebody uses its window.
pub(crate) fn hold_panels(pid: u32) -> Result<impl Sized> {
    launch_guard(pid, LaunchGuard::HoldPanels)
}

/// The functions that use what is at these addresses.
pub(super) fn users<const N: usize>(
    image: &Image,
    targets: [BTreeSet<u64>; N],
) -> [BTreeSet<u64>; N] {
    let references = image.references(&targets.iter().flatten().copied().collect());
    targets.map(|targets| {
        let own = references.iter().filter(|(_, to)| targets.contains(to));
        own.filter_map(|(at, _)| image.containing(*at)).collect()
    })
}

/// The method tables that a loader of each kind begins with.
fn tables(image: &Image) -> BTreeMap<String, BTreeSet<u64>> {
    let types = image.types(LOADER, |kind| kind == LOADER || OWN_LOADERS.contains(&kind));
    let mut tables = BTreeMap::<_, BTreeSet<_>>::new();
    for (table, top, of) in image.tables(&types.keys().copied().collect()) {
        if top == 0 {
            tables.entry(types[&of].clone()).or_default().insert(table);
        }
    }
    tables
}

/// Where Studio keeps the names of the panels a test may load.
fn list(image: &Image) -> Result<u64> {
    let rows = image.pointers_to(&image.strings(ALLOWED)).into_iter();
    one(
        rows.filter_map(|(row, _)| {
            let words = (1..4).filter_map(|word| image.pointer(row + word * 8));
            words.into_iter().find(|at| image.writable(*at))
        }),
        format!("row of the flag {ALLOWED}"),
    )
}

/// The function that loads panels of a data model, for `load` and for those that
/// Studio adds later, and the one that tells it which of them may run there: it
/// looks into the list.
fn batch(image: &Image, load: u64, readers: BTreeSet<u64>) -> Result<(u64, u64)> {
    let mut choosers = readers;
    choosers.extend(image.callers(&choosers).into_iter().map(|(by, ..)| by));
    let called = image.callees(load);
    let within = called.iter().flat_map(|function| image.callees(*function));
    let mut found = Vec::new();
    for loads in called.iter().copied().chain(within) {
        let callees = image.callees(loads);
        found.extend(callees.intersection(&choosers).map(|by| (loads, *by)));
    }
    // What chooses may ask another function for the list.
    let asked = found.iter().map(|(_, by)| *by).collect::<BTreeSet<_>>();
    found.retain(|(loads, _)| !asked.contains(loads));
    let batch = one(found.iter().map(|(loads, _)| *loads), "load of panels")?;
    let allows = one(
        found.iter().map(|(_, by)| *by),
        "choice between the panels of a test",
    )?;
    Ok((batch, allows))
}

/// The destructor all loaders share, and those of Studio's own that end in it:
/// each kind has one that leaves its memory and one that gives it back.
fn end(
    image: &Image,
    own: [BTreeSet<u64>; 2],
    loaders: &BTreeSet<u64>,
) -> Result<(u64, BTreeSet<u64>)> {
    let mut ended = BTreeSet::new();
    let mut ends = BTreeSet::new();
    for tables in own {
        let table = one(tables, "method table of a kind of loader")?;
        let methods = image.methods(table).into_iter().take(2).collect::<Vec<_>>();
        let first = *methods.first().context("A kind of loader has no methods")?;
        ended.extend(image.callees(first).intersection(loaders));
        ends.extend(methods);
    }
    Ok((one(ended, "end of a loader of panels")?, ends))
}

struct Task {
    make: u64,
    makes: Vec<u64>,
    track: u64,
    tracks: u64,
}

/// How the loader of a game's panels makes the task that loads them, and hands
/// it to itself, as `batch` does with its own tasks.
fn task(image: &Image, starts: BTreeSet<u64>, batch: u64) -> Result<Task> {
    let constructor = one(starts, "start of the task that loads a game's panels")?;
    let mut makes = BTreeSet::new();
    let mut flow = Flow::new(image);
    let outcome = flow
        .run(constructor, &[], &mut |flow, call, state| {
            let on_stack = |index: usize| {
                call.arguments[index].filter(|value: &Value| value.root == Root::Stack)
            };
            let queue = call.arguments[0].is_some_and(|at| at.root == THIS.root && at.offset > 0);
            if let Some(values) = on_stack(2)
                && queue
                && [1, 3, 8].iter().all(|index| on_stack(*index).is_some())
                && flow.load(state, values, 8) == Some(THIS)
                && let Some(function) = call.target.and_then(|target| flow.known(target))
                && takes(image, function) == Some(KEPT * 8)
            {
                makes.insert((function, call.site));
            }
            false
        })
        .context("Studio's loader of a game's panels cannot be followed")?;
    let make = one(
        makes.iter().map(|(function, _)| *function),
        "task of a loader of panels",
    )?;
    let own = image.callees(batch);
    let handed = outcome.calls.iter().filter(|call| {
        call.arguments[0] == Some(THIS) && makes.iter().all(|(_, site)| *site < call.site)
    });
    let handed = handed.filter_map(|call| Some((flow.known(call.target?)?, call.site)));
    let handed = handed.filter(|(function, _)| own.contains(function));
    let handed = handed.collect::<BTreeMap<_, _>>();
    let track = one(
        handed.keys().copied(),
        "function that a loader keeps its tasks with",
    )?;
    Ok(Task {
        make,
        makes: makes.iter().map(|(_, site)| *site).collect(),
        track,
        tracks: handed[&track],
    })
}

/// How many bytes a function copies from the start of what its third argument
/// leads to.
fn takes(image: &Image, function: u64) -> Option<i64> {
    let mut taken = BTreeSet::new();
    Flow::new(image).run(function, &[], &mut |flow, _, state| {
        for (_, size, value) in state.written() {
            if let Some((at, _)) = value.and_then(|value| flow.source_of(value))
                && at.root == Root::Argument(2)
            {
                taken.insert((at.offset, i64::from(*size)));
            }
        }
        false
    })?;
    let copied = taken.iter().try_fold(0, |end, (at, size)| {
        (*at <= end).then(|| end.max(at + size))
    });
    copied.filter(|end| *end > 0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_studio_behind_leaves_windows_and_pointer_to_the_user() {
        let told = crate::tests::support::native_test("renium-launch-test")
            .output()
            .expect("the native test runs");
        assert!(told.status.success(), "{told:?}");
    }

    #[test]
    fn a_task_of_a_test_does_not_wait_for_good_for_a_mesh() {
        assert!(
            crate::tests::support::native_test("renium-mesh-wait-test")
                .status()
                .expect("run macOS mesh wait test")
                .success()
        );
    }

    #[test]
    fn the_server_of_a_test_waits_for_the_scripts_it_tries() {
        assert!(
            crate::tests::support::native_test("renium-test-copy-test")
                .status()
                .expect("run macOS test copy test")
                .success()
        );
    }

    #[test]
    fn a_simulated_phone_keeps_no_keyboard_and_no_mouse() {
        assert!(
            crate::tests::support::native_test("renium-player-input-test")
                .status()
                .expect("run macOS player input test")
                .success()
        );
    }

    use super::super::super::arm64_flow::assembly::{load as load_word, *};
    use super::super::image::sample::{DATA, Sample};
    use super::*;

    /// A Studio whose task keeps so many values and is tracked by its loader or
    /// not, and the calls that are looked for, each as its function and the one
    /// that it is in.
    fn studio(kept: u32, tracks: bool, ends: bool) -> (Sample, Vec<(&'static str, u64, u64)>) {
        let mut sample = Sample::new();
        let [task, loading, allowed] = [TASK, LOADING, ALLOWED].map(|text| sample.text(text));
        let [track, take, delete] = [(); 3].map(|()| sample.function(|_| vec![RET]));
        let calling = |sample: &mut Sample, functions: &[u64], last: Option<u64>| {
            sample.function(|at| {
                let calls = (at..).step_by(4).zip(functions);
                let mut code = calls.map(|(at, to)| call(at, *to)).collect::<Vec<_>>();
                let end = at + code.len() as u64 * 4;
                code.push(last.map_or(RET, |to| jump(end, to)));
                code
            })
        };
        let list = DATA + 0x100;
        sample.data(DATA, allowed);
        sample.data(DATA + 16, list);
        let reader = sample.function(|at| [&address(0, at, list)[..], &[RET]].concat());
        let allows = calling(&mut sample, &[reader], None);
        let batch = calling(&mut sample, &[take, allows, track], None);
        calling(&mut sample, &[allows], None);
        let load = sample.function(|at| {
            let mut code = vec![mov(19, 0)];
            code.extend(address(0, at + 4, loading));
            code.extend([call(at + 12, take), mov(0, 19), call(at + 20, batch), RET]);
            code
        });
        let game = calling(&mut sample, &[take, load], None);
        let window = calling(&mut sample, &[take], Some(load));
        let added = calling(&mut sample, &[take, batch, delete], None);
        let shared = sample.class("21DataModelPluginLoader", &[]);
        let table = sample.table(shared, 0, &[delete]);
        let end = sample.function(|at| {
            let mut code = address(8, at, table).to_vec();
            code.extend([store(8, 0, 0), RET]);
            code
        });
        let last = ends.then_some(end);
        let ended = calling(&mut sample, &[], last);
        let deleted = calling(&mut sample, last.as_slice(), Some(delete));
        for kind in [
            "26AssetDataModelPluginLoader",
            "31StandaloneDataModelPluginLoader",
        ] {
            let class = sample.class(&format!("N3RBX6Studio{kind}E"), &[(shared, 0)]);
            sample.table(class, 0, &[ended, deleted]);
        }
        let make = sample.function(|at| {
            let mut code = Vec::new();
            for value in 0..kept {
                code.extend([load_word(9, 2, value * 8), store(9, 0, value * 8)]);
            }
            code.push(call(at + code.len() as u64 * 4, take));
            code.push(RET);
            code
        });
        let constructor = sample.function(|at| {
            let mut code = vec![sub(SP, SP, 0x90), mov(19, 0)];
            code.extend(address(1, at + 8, task));
            code.extend([
                add(0, SP, 0x50),
                call(at + 20, take),
                store(19, SP, 0x30),
                add(8, SP, 0x70),
                add(3, SP, 0x20),
                add(2, SP, 0x30),
                add(1, SP, 0x50),
                add(0, 19, 0x30),
                call(at + 48, make),
            ]);
            if tracks {
                code.extend([load_word(1, SP, 0x70), mov(0, 19), call(at + 60, track)]);
            }
            code.extend([add(SP, SP, 0x90), RET]);
            code
        });
        let calls = vec![
            ("make", make, constructor),
            ("track", track, constructor),
            ("load", load, game),
            ("load", load, window),
            ("batch", batch, load),
            ("batch", batch, added),
            ("allows", allows, batch),
            ("end", end, ended),
            ("end", end, deleted),
        ];
        (sample, calls)
    }

    #[test]
    fn the_calls_around_the_panels_are_found_by_what_they_do() {
        let (sample, expected) = studio(4, true, true);
        let image = sample.image();
        let expected = expected.into_iter().map(|(what, function, within)| {
            let callers = image.callers(&BTreeSet::from([function]));
            let at = callers.iter().find(|(caller, ..)| *caller == within);
            let at = at.unwrap().1;
            Call {
                what: Cow::Borrowed(what),
                at,
                function,
            }
        });
        assert_eq!(calls(&image).unwrap(), expected.collect::<Vec<_>>());
        for (kept, tracks, ends) in [
            (3, true, true),
            (5, true, true),
            (4, false, true),
            (4, true, false),
        ] {
            let (sample, _) = studio(kept, tracks, ends);
            assert!(calls(&sample.image()).is_err(), "{kept} {tracks} {ends}");
        }
    }
}
