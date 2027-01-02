//! What Renium calls or changes in Studio, found in its executable by what
//! cannot change without the feature itself: types, strings, reflection names,
//! and what a function does with what it receives. Every lookup finds exactly
//! one candidate or says what it found instead.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::super::arm64_flow::{Call, Flow, Outcome, Root, Source, State, Value};
use super::super::history_rule::{Asks, Hears, HistoryRule};
use super::super::kept::Kept;
use super::super::probes::{
    CHUNKS, DOES_TASKS, FETCHES_CONTENT, NativeOperation, PLATFORM, PLAYS_WITH,
};
use super::image::{Image, Member, View, one, template};
use super::{panels, player_input, requests, saves, settings_wait, test_copy};
use crate::system::LockRecover;

type Found<T> = OnceLock<Result<T, String>>;

/// The builds that were opened, by their paths, with the size and the time of
/// each file then.
type Opened = HashMap<PathBuf, ((u64, Option<SystemTime>), Arc<Build>)>;
static BUILDS: Mutex<Option<Opened>> = Mutex::new(None);

/// One Studio executable and what was already found in it.
pub(super) struct Build {
    pub image: Image,
    serializer: Found<Serializer>,
    queue: Found<Queue>,
    package_flag: Found<u64>,
    frame_limit: Found<u64>,
    undo_selection: Found<Vec<u64>>,
    playback: Found<u64>,
    history_rule: Found<HistoryRule>,
    terrain_listener: Found<Listener>,
    stream_writer: Found<u64>,
    observation: Found<Observation>,
    panels: Found<Vec<panels::Call>>,
    text: Found<Text>,
    mesh_wait: Found<Vec<panels::Call>>,
    settings_wait: Found<Vec<panels::Call>>,
    test_copy: Found<Vec<panels::Call>>,
    player_input: Found<Vec<panels::Call>>,
    post: Found<requests::Post>,
    saves: Found<saves::Saves>,
    members: Found<Vec<Result<Arc<Member>, String>>>,
    properties: Mutex<HashMap<u64, Result<Property, String>>>,
}

/// The reflected members Renium uses whatever place is open.
const MEMBERS: [(&str, &str); 30] = [
    ("RBX::Instance", "Name"),
    ("RBX::Instance", "UniqueId"),
    ("RBX::Instance", "GetDebugId"),
    ("RBX::Selection", "Set"),
    ("RBX::ChangeHistoryService", "Undo"),
    ("RBX::ChangeHistoryService", "Redo"),
    ("RBX::ChangeHistoryService", "FinishRecording"),
    ("RBX::ChangeHistoryService", "SetEnabled"),
    ("RBX::ObjectValue", "Changed"),
    ("RBX::MegaClusterInstance", "SmoothGrid"),
    ("RBX::MegaClusterInstance", "PhysicsGrid"),
    ("RBX::MegaClusterInstance", "AcquisitionMethod"),
    ("RBX::MegaClusterInstance", "Clear"),
    ("RBX::HttpRbxApiService", "GetAsyncFullUrl"),
    ("RBX::HttpRbxApiService", "PostAsyncFullUrl"),
    ("RBX::DataModel", "HttpPostAsync"),
    ("RBX::StudioPublishService", "PublishAs"),
    ("RBX::PackageUIService", "PublishPackage"),
    ("RBX::PackageUIService", "SetPackageVersion"),
    ("RBX::Stats::StatsService", "GetPaginatedMemoryByTexture"),
    ("RBX::Stats::StatsService", "GetTotalMemoryUsageMb"),
    ("RBX::UserInputService", PLAYS_WITH[0].2),
    ("RBX::UserInputService", PLAYS_WITH[1].2),
    ("RBX::UserInputService", PLATFORM),
    ("RBX::VirtualInputManager", PLAYED[0]),
    ("RBX::VirtualInputManager", PLAYED[1]),
    ("RBX::VirtualInputManager", PLAYED[2]),
    ("RBX::VirtualInputManager", PLAYED[3]),
    ("RBX::VirtualInputManager", PLAYED[4]),
    ("RBX::VirtualInputManager", PLAYED[5]),
];

/// What plays the gamepad, keys and mouse buttons of a Play client.
const PLAYED: [&str; 6] = [
    "HandleGamepadConnect",
    "HandleGamepadDisconnect",
    "HandleGamepadButtonInput",
    "HandleGamepadAxisInput",
    "SendKeyEvent",
    "SendMouseButtonEvent",
];

/// The C++ types of the reflected functions Renium calls itself.
const FUNCTIONS: [(&str, &str); 16] = [
    (
        "Clear",
        "RBX::Reflection::BoundFuncDesc<RBX::MegaClusterInstance, void (), false, 0>",
    ),
    (
        "FinishRecording",
        "RBX::Reflection::BoundFuncDesc<RBX::ChangeHistoryService, void (std::string, RBX::Enums::FinishRecordingOperation, std::optional<std::shared_ptr<RBX::Reflection::ValueTable const>>), false, 3>",
    ),
    (
        "GetDebugId",
        "RBX::Reflection::BoundFuncDesc<RBX::Instance, std::string (int), false, 1>",
    ),
    (
        "GetAsyncFullUrl",
        "RBX::Reflection::BoundYieldFuncDesc<RBX::HttpRbxApiService, std::string (std::string, RBX::ThrottlingPriority, RBX::HttpRequestType), false, std::string, 3>",
    ),
    (
        "PostAsyncFullUrl",
        "RBX::Reflection::BoundYieldFuncDesc<RBX::HttpRbxApiService, std::string (std::string, std::string, RBX::ThrottlingPriority, RBX::Enums::HttpContentTypeEnum::HttpContentType, RBX::HttpRequestType), false, std::string, 5>",
    ),
    (
        "HttpPostAsync",
        "RBX::Reflection::BoundYieldFuncDesc<RBX::DataModel, std::string (std::string, std::string, std::string, RBX::HttpRequestType), true, std::string, 4>",
    ),
    (
        "PublishAs",
        "RBX::Reflection::BoundFuncDesc<RBX::StudioPublishService, void (long long, long long, long long, bool, RBX::Reflection::Variant, bool, bool), false, 7>",
    ),
    (
        "PublishPackage",
        "RBX::Reflection::BoundYieldFuncDesc<RBX::PackageUIService, void (std::shared_ptr<RBX::Instance>, bool), false, std::string, 2>",
    ),
    (
        "SetPackageVersion",
        "RBX::Reflection::BoundYieldFuncDesc<RBX::PackageUIService, std::shared_ptr<RBX::Instance> (std::shared_ptr<RBX::Instance>, long long), false, std::string, 2>",
    ),
    (
        "SetEnabled",
        "RBX::Reflection::BoundFuncDesc<RBX::ChangeHistoryService, void (bool), false, 1>",
    ),
    (
        PLAYED[0],
        "RBX::Reflection::BoundFuncDesc<RBX::VirtualInputManager, void (int), false, 1>",
    ),
    (
        PLAYED[1],
        "RBX::Reflection::BoundFuncDesc<RBX::VirtualInputManager, void (int), false, 1>",
    ),
    (
        PLAYED[2],
        "RBX::Reflection::BoundFuncDesc<RBX::VirtualInputManager, void (int, RBX::KeyCode, int), false, 3>",
    ),
    (
        PLAYED[3],
        "RBX::Reflection::BoundFuncDesc<RBX::VirtualInputManager, void (int, RBX::KeyCode, float, float, float), false, 5>",
    ),
    (
        PLAYED[4],
        "RBX::Reflection::BoundFuncDesc<RBX::VirtualInputManager, void (bool, RBX::KeyCode, bool, std::shared_ptr<RBX::Instance>), false, 4>",
    ),
    (
        PLAYED[5],
        "RBX::Reflection::BoundFuncDesc<RBX::VirtualInputManager, void (int, int, int, bool, std::shared_ptr<RBX::Instance>, int), false, 6>",
    ),
];

impl Build {
    /// The place in the source that calls it stands for the search.
    #[track_caller]
    fn kept<T: Clone + Serialize + DeserializeOwned>(
        &self,
        found: &Found<T>,
        find: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let search = Location::caller();
        found
            .get_or_init(|| self.search(&(search.file(), search.line()), find))
            .clone()
            .map_err(anyhow::Error::msg)
    }

    fn search<T: Serialize + DeserializeOwned>(
        &self,
        search: &impl Serialize,
        find: impl FnOnce() -> Result<T>,
    ) -> Result<T, String> {
        let kept = Kept::new(&self.image.path, search);
        if let Some(found) = kept.as_ref().and_then(Kept::read) {
            return Ok(found);
        }
        let found = find().map_err(|error| format!("{error:#}"))?;
        if let Some(kept) = kept {
            let _ = kept.write(&found);
        }
        Ok(found)
    }

    /// The executable at this path, opened once until it changes.
    pub fn of(path: &Path) -> Result<Arc<Self>> {
        let metadata = std::fs::metadata(path)
            .with_context(|| format!("Could not inspect {}", path.display()))?;
        let state = (metadata.len(), metadata.modified().ok());
        let mut builds = BUILDS.lock_recover();
        let builds = builds.get_or_insert_default();
        if let Some((known, build)) = builds.get(path)
            && *known == state
        {
            return Ok(build.clone());
        }
        let build = Arc::new(Self::new(Image::open(path)?));
        builds.insert(path.to_path_buf(), (state, build.clone()));
        // The first pull waits for these two, which take longest to find.
        let ahead = build.clone();
        std::thread::spawn(move || drop((ahead.queue(), ahead.stream_writer())));
        Ok(build)
    }

    /// A build in which this was found.
    #[cfg(test)]
    pub fn knowing(image: Image, queue: Queue, undo_selection: Vec<u64>) -> Arc<Self> {
        Arc::new(Self {
            queue: OnceLock::from(Ok(queue)),
            undo_selection: OnceLock::from(Ok(undo_selection)),
            ..Self::new(image)
        })
    }

    /// A build that the process of a test runs from now on, with the tables of
    /// text that can be set and of an identity.
    #[cfg(test)]
    pub fn standing_in(image: Image, queue: Queue, [text, identity]: [u64; 2]) -> Arc<Self> {
        let property = |value| {
            Ok(Property {
                accessor: Accessor {
                    field: 0x90,
                    get: 8,
                    set: 16,
                    value,
                },
                yes: [0].into(),
                gets: [8].into(),
                sets: [16].into(),
            })
        };
        let properties = [
            (text, property(Returned::Object)),
            (identity, property(Returned::Pair)),
        ];
        let build = Arc::new(Self {
            queue: OnceLock::from(Ok(queue)),
            text: OnceLock::from(Ok(Text {
                able: 0,
                get: 8,
                set: 16,
            })),
            properties: Mutex::new(properties.into()),
            ..Self::new(image)
        });
        let path = super::process_executable_path(std::process::id()).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let state = (metadata.len(), metadata.modified().ok());
        let mut builds = BUILDS.lock_recover();
        let builds = builds.get_or_insert_default();
        builds.insert(path, (state, build.clone()));
        build
    }

    fn new(image: Image) -> Self {
        Self {
            image,
            serializer: OnceLock::new(),
            queue: OnceLock::new(),
            package_flag: OnceLock::new(),
            frame_limit: OnceLock::new(),
            undo_selection: OnceLock::new(),
            playback: OnceLock::new(),
            history_rule: OnceLock::new(),
            terrain_listener: OnceLock::new(),
            stream_writer: OnceLock::new(),
            observation: OnceLock::new(),
            panels: OnceLock::new(),
            text: OnceLock::new(),
            mesh_wait: OnceLock::new(),
            settings_wait: OnceLock::new(),
            test_copy: OnceLock::new(),
            player_input: OnceLock::new(),
            post: OnceLock::new(),
            saves: OnceLock::new(),
            members: OnceLock::new(),
            properties: Mutex::default(),
        }
    }

    pub fn member(&self, class: &str, name: &str) -> Result<Arc<Member>> {
        let index = MEMBERS
            .iter()
            .position(|member| *member == (class, name))
            .with_context(|| format!("{class}.{name} is not looked up"))?;
        let members = self.kept(&self.members, || {
            let members = self.image.members(&MEMBERS).into_iter();
            let members =
                members.map(|member| member.map(Arc::new).map_err(|error| format!("{error:#}")));
            Ok(members.collect())
        })?;
        members[index].clone().map_err(anyhow::Error::msg)
    }

    /// The member function a reflected function calls.
    pub fn function(&self, class: &str, name: &str) -> Result<u64> {
        Ok(bound(&self.image, &*self.member(class, name)?, None)?.function)
    }

    pub fn serializer(&self) -> Result<Serializer> {
        self.kept(&self.serializer, || serializer(&self.image))
    }
    pub fn queue(&self) -> Result<Queue> {
        self.kept(&self.queue, || queue(&self.image))
    }
    pub fn package_flag(&self) -> Result<u64> {
        self.kept(&self.package_flag, || package_flag(&self.image))
    }
    pub fn frame_limit(&self) -> Result<u64> {
        self.kept(&self.frame_limit, || frame_limit(&self.image))
    }
    pub fn undo_selection(&self) -> Result<Vec<u64>> {
        self.kept(&self.undo_selection, || undo_selection(self))
    }
    /// The reflected functions that show what Studio's texture count needs.
    pub fn texture_functions(&self) -> Result<Vec<u64>> {
        let class = |class| match class {
            "StatsService" => "RBX::Stats::StatsService",
            _ => "RBX::Instance",
        };
        super::super::texture_memory::FUNCTIONS
            .iter()
            .map(|(owner, name)| Ok(self.member(class(*owner), name)?.descriptor))
            .collect()
    }
    pub fn playback(&self) -> Result<u64> {
        self.kept(&self.playback, || playback(self))
    }
    pub fn history_rule(&self) -> Result<HistoryRule> {
        self.kept(&self.history_rule, || history_rule(self))
    }
    pub fn terrain_listener(&self) -> Result<Listener> {
        self.kept(&self.terrain_listener, || terrain_listener(&self.image))
    }
    pub fn stream_writer(&self) -> Result<u64> {
        self.kept(&self.stream_writer, || stream_writer(&self.image))
    }
    pub fn mesh_wait(&self) -> Result<Vec<panels::Call>> {
        self.kept(&self.mesh_wait, || {
            mesh_wait(&self.image).map(|found| found.into())
        })
    }
    pub fn observation(&self) -> Result<Observation> {
        self.kept(&self.observation, || observation(self))
    }
    pub fn panels(&self) -> Result<Vec<panels::Call>> {
        self.kept(&self.panels, || panels::calls(&self.image))
    }
    pub fn settings_wait(&self) -> Result<Vec<panels::Call>> {
        self.kept(&self.settings_wait, || {
            settings_wait::settings_wait(&self.image).map(|call| vec![call])
        })
    }
    pub fn test_copy(&self) -> Result<Vec<panels::Call>> {
        self.kept(&self.test_copy, || {
            test_copy::test_copy(&self.image).map(|call| vec![call])
        })
    }
    pub fn player_input(&self) -> Result<Vec<panels::Call>> {
        self.kept(&self.player_input, || player_input::player_input(self))
    }
    /// How `DataModel.HttpPostAsync` posts, whose descriptor names no other
    /// function than the one behind it.
    pub fn post(&self) -> Result<requests::Post> {
        self.kept(&self.post, || {
            let name = "HttpPostAsync";
            let member = self.member("RBX::DataModel", name)?;
            self.expected(name, &member)?;
            let words = (member.descriptor..member.descriptor + 0x100).step_by(8);
            let words = words.filter_map(|at| member.word(&self.image, at));
            let function = one(words.filter(|word| self.image.is_code(*word)), name)?;
            requests::post(&self.image, function)
        })
    }
    pub fn saves(&self) -> Result<saves::Saves> {
        self.kept(&self.saves, || saves::saves(&self.image))
    }

    /// What an operation finds in this build, and the functions among it that a
    /// running Studio must still have as they are in its executable. `member`
    /// gives reflected members, of the executable or of that Studio.
    pub fn examine(
        &self,
        operation: NativeOperation,
        member: &mut dyn FnMut(&str, &str) -> Result<Arc<Member>>,
    ) -> Result<(serde_json::Value, Vec<u64>)> {
        use serde_json::json;
        let rva = |address: u64| address.wrapping_sub(self.image.base);
        Ok(match operation {
            NativeOperation::TaskQueue => {
                let queue = self.queue()?;
                (
                    json!({"submitter": rva(queue.submit), "managerOffset": queue.manager, "method": rva(queue.method), "slot": queue.slot, "modelOffset": queue.model}),
                    vec![queue.submit, queue.method],
                )
            }
            NativeOperation::Snapshot => {
                let serializer = self.serializer()?;
                (
                    json!({"factory": rva(serializer.factory), "execute": rva(serializer.execute)}),
                    vec![serializer.factory, serializer.execute],
                )
            }
            NativeOperation::DescriptorBinding => {
                let (get, set) = self.text(&*member("RBX::Instance", "Name")?)?;
                let set = set.context("Studio does not set a name from text")?;
                let (_, identity) = self.identity(&*member("RBX::Instance", "UniqueId")?)?;
                (
                    json!({"getterSlot": get.slot, "setterSlot": set.slot, "identityGetter": rva(identity.function)}),
                    vec![get.function, set.function, identity.function],
                )
            }
            NativeOperation::Capture => {
                let (_, identity) = self.identity(&*member("RBX::Instance", "UniqueId")?)?;
                let debug = self.call("GetDebugId", &*member("RBX::Instance", "GetDebugId")?)?;
                let writer = self.stream_writer()?;
                (
                    json!({"identityGetter": rva(identity.function), "debugIdGetter": rva(debug.function), "streamWriter": rva(writer)}),
                    vec![identity.function, debug.function, writer],
                )
            }
            NativeOperation::FunctionCalls => {
                let mut found = serde_json::Map::new();
                let post = self.post()?;
                let mut functions = post.functions.to_vec();
                for name in ["GetAsyncFullUrl", "PostAsyncFullUrl"] {
                    let call = self.call(name, &*member("RBX::HttpRbxApiService", name)?)?;
                    functions.push(call.function);
                    let call =
                        json!({"functionRva": rva(call.function), "descriptorField": call.field});
                    found.insert(name.into(), call);
                }
                let [construct, send, destroy, view] = post.functions.map(rva);
                let post = json!({"constructorRva": construct, "postRva": send, "destructorRva": destroy, "viewRva": view, "responseOffset": post.response});
                found.insert("HttpPostAsync".into(), post);
                (found.into(), functions)
            }
            NativeOperation::History => {
                let finish = member("RBX::ChangeHistoryService", "FinishRecording")?;
                let finish = self.call("FinishRecording", &finish)?;
                let rule = self.history_rule()?;
                (
                    json!({"finish": rva(finish.function), "author": rva(rule.asks.author), "teammate": rule.asks.teammate}),
                    rule.functions().chain([finish.function]).collect(),
                )
            }
            NativeOperation::Terrain => {
                let class = "RBX::MegaClusterInstance";
                let mut functions = Vec::new();
                for name in ["SmoothGrid", "PhysicsGrid"] {
                    let grid = self.grid(&*member(class, name)?)?;
                    functions.extend([grid.get.function, grid.set.function]);
                }
                functions.push(self.call("Clear", &*member(class, "Clear")?)?.function);
                let (_, acquisition) = self.text(&*member(class, "AcquisitionMethod")?)?;
                functions.push(
                    acquisition
                        .context("Studio does not set Terrain.AcquisitionMethod from text")?
                        .function,
                );
                (
                    json!({"functions": functions.iter().copied().map(rva).collect::<Vec<_>>()}),
                    functions,
                )
            }
            NativeOperation::TerrainObservation => {
                let listener = self.terrain_listener()?;
                let method = self.method(listener.table, listener.slot)?;
                (
                    json!({"table": rva(listener.table), "listenerOffset": listener.offset, "slot": listener.slot, "methods": listener.count}),
                    vec![method.function],
                )
            }
            NativeOperation::AttributeObservation => {
                let found = self.observation()?;
                let relay = relay(&self.image, &*self.member("RBX::ObjectValue", "Changed")?)?;
                (
                    json!({"placeField": found.place, "signalOffset": found.signal, "connect": rva(found.connect), "assign": rva(found.assign), "relayOffset": relay.offset, "fire": rva(relay.fire)}),
                    [&found.functions[..], &relay.functions()].concat(),
                )
            }
            NativeOperation::UndoSelection => {
                let sites = self.undo_selection()?;
                (
                    json!({"calls": sites.into_iter().map(rva).collect::<Vec<_>>()}),
                    Vec::new(),
                )
            }
            NativeOperation::PublishAs => {
                let member = member("RBX::StudioPublishService", "PublishAs")?;
                let call = self.publish_as(&member)?.0;
                (
                    json!({"functionRva": rva(call.function), "descriptorField": call.field}),
                    vec![call.function],
                )
            }
            NativeOperation::PackageActions => {
                let mut found = serde_json::Map::new();
                let mut functions = Vec::new();
                for name in ["PublishPackage", "SetPackageVersion"] {
                    let member = member("RBX::PackageUIService", name)?;
                    let call = self.package_call(name, &member, None)?;
                    functions.push(call.function);
                    let call =
                        json!({"functionRva": rva(call.function), "descriptorField": call.field});
                    found.insert(name.into(), call);
                }
                (found.into(), functions)
            }
            NativeOperation::Gamepad => {
                let mut found = json!({});
                let mut functions = Vec::new();
                for name in PLAYED {
                    let call = self.call(name, &*member("RBX::VirtualInputManager", name)?)?;
                    functions.push(call.function);
                    found[name] =
                        json!({"functionRva": rva(call.function), "descriptorField": call.field});
                }
                (found, functions)
            }
            NativeOperation::PackageNotices => {
                (json!({"flag": rva(self.package_flag()?)}), Vec::new())
            }
            NativeOperation::SeparateSaves => {
                let saves::Saves { request, checks } = self.saves()?;
                (
                    json!({
                        "requestCallRva": rva(request.at),
                        "requestFunctionRva": rva(request.function),
                        "publishCheckRvas": checks.iter().map(|check| rva(check.at)).collect::<Vec<_>>(),
                    }),
                    Vec::new(),
                )
            }
            NativeOperation::TestPanels
            | NativeOperation::MeshWait
            | NativeOperation::SettingsWait
            | NativeOperation::TestCopy
            | NativeOperation::PlayerInput => {
                let calls = match operation {
                    NativeOperation::TestPanels => self.panels()?,
                    NativeOperation::MeshWait => self.mesh_wait()?,
                    NativeOperation::SettingsWait => self.settings_wait()?,
                    NativeOperation::TestCopy => self.test_copy()?,
                    _ => self.player_input()?,
                };
                let calls = calls.iter().map(|call| {
                    json!({"name": call.what, "callRva": rva(call.at), "functionRva": rva(call.function)})
                });
                (json!({"calls": calls.collect::<Vec<_>>()}), Vec::new())
            }
            NativeOperation::TextureMemory => {
                let functions = self.texture_functions()?;
                (
                    json!({"functions": functions.into_iter().map(rva).collect::<Vec<_>>()}),
                    Vec::new(),
                )
            }
            NativeOperation::FpsUnlock => {
                let throttle = throttle(&self.image)?;
                (
                    json!({"slot": rva(throttle.slot), "decides": rva(throttle.method), "frameCounter": throttle.counter, "throttleCount": throttle.count, "roundEndsAt": throttle.last}),
                    vec![throttle.method],
                )
            }
            _ => bail!("This operation looks nothing up in Studio"),
        })
    }

    /// How the descriptors with this method table reach their property.
    fn property(&self, table: u64) -> Result<Property> {
        self.properties
            .lock_recover()
            .entry(table)
            .or_insert_with(|| self.search(&("property", table), || property(&self.image, table)))
            .clone()
            .map_err(anyhow::Error::msg)
    }
}

const THIS: Value = Value {
    root: Root::Argument(0),
    offset: 0,
};
const FIRST: Value = Value {
    root: Root::Argument(1),
    offset: 0,
};
const SECOND: Value = Value {
    root: Root::Argument(2),
    offset: 0,
};
const RESULT: Value = Value {
    root: Root::Argument(8),
    offset: 0,
};

fn containing(image: &Image, addresses: &BTreeSet<u64>) -> BTreeSet<u64> {
    image
        .references(addresses)
        .into_iter()
        .filter_map(|(at, _)| image.containing(at))
        .collect()
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Serializer {
    pub factory: u64,
    pub execute: u64,
}

/// Saving a place to a local file: `factory` makes the shared state,
/// `execute` writes the file and logs how long that took.
fn serializer(image: &Image) -> Result<Serializer> {
    let logged = one(
        containing(image, &image.strings("serializeDataModel() took %.2f s")),
        "The function that logs serializeDataModel()",
    )?;
    // Every caller that only hands its own state on belongs to it.
    let (mut level, mut outermost) = (BTreeSet::from([logged]), BTreeSet::new());
    let mut seen = level.clone();
    while !level.is_empty() {
        let handed = image
            .callers(&level)
            .into_iter()
            .map(|(caller, _, target)| (caller, target))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|(caller, target)| {
                calls(image, *caller).iter().any(|call| {
                    call.target == Some(Value::constant(*target)) && call.arguments[0] == Some(THIS)
                })
            })
            .collect::<Vec<_>>();
        outermost.extend(
            level
                .iter()
                .filter(|inner| !handed.iter().any(|(_, target)| target == *inner)),
        );
        level = handed
            .into_iter()
            .map(|(caller, _)| caller)
            .filter(|caller| seen.insert(*caller))
            .collect();
    }
    let execute = one(outermost, "The function that runs serializeDataModel()")?;
    let types = image.types("StudioLocalSaveHelper", |name| {
        name == "std::__shared_ptr_emplace<StudioLocalSaveHelper, std::allocator<StudioLocalSaveHelper>>"
    });
    let table = one(
        image
            .tables(&types.keys().copied().collect())
            .into_iter()
            .map(|(table, _, _)| table),
        "The shared StudioLocalSaveHelper",
    )?;
    let mut makers = containing(image, &[table].into());
    makers.extend(image.callers(&makers).into_iter().map(|call| call.0));
    let factory = one(
        makers
            .into_iter()
            .filter(|maker| shares_save_helper(image, *maker, table) == Some(true)),
        "The function that shares a new StudioLocalSaveHelper",
    )?;
    Ok(Serializer { factory, execute })
}

/// Whether a function returns a new shared helper through x8, made of the
/// file name, the place pointer and the flag its arguments point to.
fn shares_save_helper(image: &Image, function: u64, table: u64) -> Option<bool> {
    let mut flow = Flow::new(image);
    let outcome = flow.run(function, &[], &mut |_, call, _| {
        call.depth < 4
            && (call.arguments[8] == Some(RESULT)
                || call.arguments[0]
                    .is_some_and(|value| matches!(value.root, Root::Heap(_)) && value.offset == 0))
    })?;
    let exit = outcome.exit.as_ref()?;
    let word = |at: Value| flow.load(exit, at, 8);
    let (object, block) = (word(RESULT)?, word(RESULT.add(8))?);
    let made = outcome.calls.iter().any(|call| {
        call.arguments[0] == Some(object)
            && call.arguments[1] == Some(FIRST)
            && call.arguments[2].and_then(|value| flow.source_of(value)) == Some((SECOND, 8))
            && call.arguments[3].and_then(|value| flow.source_of(value))
                == Some((Value::argument(3), 1))
    });
    Some(
        made && matches!(block.root, Root::Heap(_))
            && block.offset == 0
            && object.root == block.root
            && word(block) == Some(Value::constant(table))
            && word(block.add(8)) == Some(Value::constant(0))
            && word(block.add(16)) == Some(Value::constant(0)),
    )
}

fn calls(image: &Image, function: u64) -> Vec<Call> {
    Flow::new(image)
        .run(function, &[], &mut |_, _, _| false)
        .unwrap_or_default()
        .calls
}

/// How work reaches a place's own task queue.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Queue {
    /// `bool submit(EngineContext*, callback*, mode)`.
    pub submit: u64,
    /// Where the context holds its `DataModelManager`.
    pub manager: u64,
    /// The manager's method the submitter calls, and its place in the table.
    pub method: u64,
    pub slot: u64,
    /// Where the manager holds the place the work runs in.
    pub model: u64,
}

/// A method table for a callback only the lookup itself passes.
const OPERATIONS: u64 = 0x7d00_0000_0000;
const TAG: u64 = OPERATIONS | 6;

fn carries(flow: &Flow<'_>, state: &State, callback: Value) -> bool {
    flow.load(state, callback.add(24), 8)
        .and_then(|tag| flow.known(tag))
        == Some(TAG)
}

/// Which field of the manager a method hands a callback to, if it only moves
/// it there: a 32-byte callback whose last word is its method table and the
/// tag 6, with the operations invoke, copy, move and destroy.
fn hands_on(image: &Image, method: u64) -> Option<u64> {
    let mut flow = Flow::new(image).assume(FIRST.add(24), TAG);
    for operation in 0..4 {
        flow = flow.assume(
            Value::constant(OPERATIONS + operation * 8),
            OPERATIONS + 0x100 + operation * 8,
        );
    }
    let mut fields = BTreeSet::new();
    let outcome = flow.run(method, &[], &mut |flow, call, state| {
        let carried = call
            .arguments
            .iter()
            .flatten()
            .any(|value| carries(flow, state, *value));
        if call.depth == 0
            && call.arguments[2] == Some(SECOND)
            && call.arguments[1].is_some_and(|callback| carries(flow, state, callback))
            && let Some(field) = call.arguments[0].and_then(|model| flow.origin(model))
            && field.root == THIS.root
        {
            fields.insert(field.offset as u64);
        }
        carried
    })?;
    let used = outcome
        .calls
        .iter()
        .filter_map(|call| flow.known(call.target?)?.checked_sub(OPERATIONS + 0x100))
        .filter(|operation| *operation < 32)
        .collect::<BTreeSet<_>>();
    let emptied = flow
        .load(outcome.exit.as_ref()?, FIRST.add(24), 8)
        .is_some_and(|tag| flow.known(tag) == Some(0));
    (used == BTreeSet::from([16, 24]) && emptied && fields.len() == 1)
        .then(|| *fields.first().unwrap())
}

fn queue(image: &Image) -> Result<Queue> {
    let types = image.types("DataModelManager", |name| name == "RBX::DataModelManager");
    let table = one(
        image
            .tables(&types.keys().copied().collect())
            .into_iter()
            .filter(|(_, offset, _)| *offset == 0)
            .map(|(table, _, _)| table),
        "RBX::DataModelManager",
    )?;
    let methods = (0..)
        .step_by(8)
        .zip(image.methods(table))
        .filter_map(|(slot, method)| Some((slot, method, hands_on(image, method)?)))
        .collect::<Vec<_>>();
    let slot = one(
        methods.iter().map(|(slot, _, _)| *slot),
        "The DataModelManager method that queues a callback",
    )?;
    let (_, method, model) = methods[0];
    // The context's own entry calls that method with its own arguments, and is
    // the only such function that others pass a callback of theirs to.
    let load = 0xf940_0000 | (slot as u32 / 8) << 10;
    let candidates = image
        .functions
        .par_iter()
        .copied()
        .filter(|function| {
            let code = image.function(*function).unwrap_or_default();
            let mut held = 0u32;
            code.as_chunks::<4>().0.iter().any(|word| {
                let word = u32::from_le_bytes(*word);
                if word & 0xffff_fc00 == load {
                    held |= 1 << (word & 31);
                }
                word & 0xffdf_fc1f == 0xd61f_0000 && held >> (word >> 5 & 31) & 1 != 0
            })
        })
        .collect::<BTreeSet<_>>();
    let mut callers = BTreeMap::<u64, BTreeSet<u64>>::new();
    for (caller, _, target) in image.callers(&candidates) {
        callers.entry(target).or_default().insert(caller);
    }
    let found = callers
        .into_par_iter()
        .filter_map(|(function, callers)| {
            let mut flow = Flow::new(image).within(1000);
            let outcome = flow.run(function, &[], &mut |_, _, _| false)?;
            let manager = outcome.calls.iter().find_map(|call| {
                let (object, at) = flow.slot(call.target?)?;
                let field = flow.origin(object)?;
                (at == slot
                    && call.arguments[..3] == [Some(object), Some(FIRST), Some(SECOND)]
                    && field.root == THIS.root)
                    .then_some(field.offset as u64)
            })?;
            let passes = |caller: &u64| passes_callback(image, *caller, function);
            (callers.iter().find_map(passes) == Some(true)).then_some((function, manager))
        })
        .collect::<BTreeMap<_, _>>();
    let submit = one(
        found.keys().copied(),
        "The function that queues a callback on a DataModelManager",
    )?;
    Ok(Queue {
        submit,
        manager: found[&submit],
        method,
        slot: slot as u64,
        model,
    })
}

/// Whether a function gives this one a callback it made, which has a method
/// table and a tag in its last word, or rather a constant.
fn passes_callback(image: &Image, function: u64, target: u64) -> Option<bool> {
    let mut passes = None;
    Flow::new(image).run(function, &[], &mut |flow, call, state| {
        if call.target == Some(Value::constant(target))
            && let Some(given) = call.arguments[1]
        {
            let tag = flow
                .load(state, given.add(24), 8)
                .and_then(|tag| flow.known(tag));
            if given.root == Root::Constant {
                passes = passes.or(Some(false));
            } else if let Some(tag) = tag
                && tag & 7 != 0
                && !image.writable(tag & !7)
                && image
                    .pointer(tag & !7)
                    .is_some_and(|invoke| image.is_code(invoke))
            {
                passes = Some(true);
            }
        }
        false
    });
    passes
}

/// A pointer to a member function a descriptor holds and calls on its instance,
/// and the function that is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Bound {
    pub field: u64,
    pub function: u64,
}

/// The member a reflected function calls. One of the methods of its instance is
/// found through the instance's method table.
fn bound(image: &Image, member: &Member, methods: Option<u64>) -> Result<Bound> {
    let table = member
        .word(image, member.descriptor)
        .context("A reflected function has no type")?;
    let view = View { image, member };
    let word = |field: u64| member.word(image, member.descriptor + field);
    let mut found = BTreeSet::new();
    for method in image.methods(table) {
        let mut flow = Flow::new(&view);
        if let Some(methods) = methods {
            flow = flow.assume(FIRST, methods);
        }
        let outcome = flow.run(
            method,
            &[(0, Value::constant(member.descriptor))],
            &mut |_, call, state| {
                call.depth < 3
                    && call.arguments[..8].iter().flatten().any(|value| {
                        *value == FIRST
                            || value.root == Root::Stack
                                && state.written().iter().any(|(at, _, held)| {
                                    at.root == Root::Stack
                                        && (0..64).contains(&(at.offset - value.offset))
                                        && *held == Some(FIRST)
                                })
                    })
            },
        );
        for call in outcome.unwrap_or_default().calls {
            let Some(target) = call.target.filter(|_| call.arguments[0] == Some(FIRST)) else {
                continue;
            };
            // A pointer to a method holds its place in the table, and a 1.
            let field = match flow.slot(target) {
                Some((object, slot)) if object == FIRST => (0..0x400)
                    .step_by(8)
                    .find(|at| [word(*at), word(at + 8)] == [Some(slot as u64), Some(1)]),
                _ => (flow
                    .origin(target)
                    .filter(|from| from.root == Root::Constant))
                .and_then(|from| (from.offset as u64).checked_sub(member.descriptor))
                .filter(|field| *field < 0x400),
            };
            found.extend(field.zip(flow.known(target)));
        }
    }
    ensure!(
        found.len() == 1,
        "A reflected function calls {} of its member pointers on the instance",
        found.len()
    );
    let (field, function) = *found.first().unwrap();
    ensure!(
        word(field + 8) == Some(u64::from(methods.is_some())),
        "A reflected function adjusts its instance before the call"
    );
    Ok(Bound { field, function })
}

/// Whether a reflected function's C++ type is this one. Newer descriptors also
/// name the error type a function may raise, before the argument count.
fn same_function(kind: &str, expected: &str) -> bool {
    let (Some((name, mut types)), Some((wanted, expected))) = (template(kind), template(expected))
    else {
        return false;
    };
    if types.len() == expected.len() + 1 {
        let raised = types.remove(expected.len() - 1);
        if raised != "std::string" && !raised.ends_with("Error") {
            return false;
        }
    }
    name == wanted && types == expected
}

/// How a property descriptor reads and writes its value: through the object
/// at `field`, whose methods get the instance.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Accessor {
    field: u64,
    get: u64,
    set: u64,
    value: Returned,
}

/// Where the reading method leaves the value.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
enum Returned {
    /// An object where x8 pointed.
    Object,
    /// Two words in x0 and x1.
    Pair,
    Other,
}

/// The method that copies a property from one instance to another shows both.
fn accessor(image: &Image, table: u64) -> Result<Accessor> {
    let mut found = BTreeSet::new();
    for method in image.methods(table) {
        let mut flow = Flow::new(image);
        let mut reads = BTreeMap::new();
        let mut copies = BTreeSet::new();
        flow.run(method, &[], &mut |flow, call, state| {
            if let Some((field, slot)) = through(flow, call) {
                let value = call.arguments[2];
                if call.arguments[1] == Some(FIRST) {
                    reads.insert(field, (slot, call.site, call.arguments[8]));
                } else if call.arguments[1] == Some(SECOND)
                    && let Some((get, site, place)) = reads.get(&field)
                    && let Some(value) = value.filter(|value| value.root == Root::Stack)
                {
                    let word = |index: u8| {
                        flow.load(state, value.add(i64::from(index) * 8), 8)
                            == Some(Value::result(*site, index))
                    };
                    let returned = if *place == Some(value) {
                        Returned::Object
                    } else if word(0) && word(1) {
                        Returned::Pair
                    } else {
                        Returned::Other
                    };
                    copies.insert((field, *get, slot, returned));
                }
            }
            call.depth == 0 && call.arguments[0] == Some(THIS)
        });
        found.extend(copies);
    }
    ensure!(
        found.len() == 1,
        "The method that copies a property between instances has {} candidates",
        found.len()
    );
    let (field, get, set, value) = *found.first().unwrap();
    Ok(Accessor {
        field,
        get,
        set,
        value,
    })
}

/// The field and slot of a call through an object this one holds.
fn through(flow: &Flow<'_>, call: &Call) -> Option<(u64, u64)> {
    let (object, slot) = flow.slot(call.target?)?;
    let field = flow.origin(object)?;
    (call.arguments[0] == Some(object) && field.root == THIS.root)
        .then_some((field.offset as u64, slot as u64))
}

/// What a descriptor's methods do for its property, by their slots.
#[derive(Clone, Deserialize, Serialize)]
struct Property {
    accessor: Accessor,
    /// Methods that only say yes, as the one does for a value with text.
    yes: BTreeSet<u64>,
    /// Methods that return the value as text and that parse it from text.
    gets: BTreeSet<u64>,
    sets: BTreeSet<u64>,
}

fn property(image: &Image, table: u64) -> Result<Property> {
    let mut property = Property {
        accessor: accessor(image, table)?,
        yes: BTreeSet::new(),
        gets: BTreeSet::new(),
        sets: BTreeSet::new(),
    };
    for (slot, method) in (0..).step_by(8).zip(image.methods(table)) {
        // The last byte of a string says where its text is, here inside it.
        let mut flow = Flow::new(image).assume(SECOND.add(23), 1);
        let Some(outcome) = flow.run(method, &[], &mut |_, call, _| {
            call.depth == 0 && call.arguments[0] == Some(THIS)
        }) else {
            continue;
        };
        let returned = outcome.exit.as_ref().and_then(|exit| exit.register(0));
        if outcome.calls.is_empty() && returned == Some(Value::constant(1)) {
            property.yes.insert(slot);
        }
        let uses = |wanted: u64| {
            outcome.calls.iter().any(|call| {
                through(&flow, call) == Some((property.accessor.field, wanted))
                    && call.arguments[1] == Some(FIRST)
            })
        };
        // A string is returned where x8 pointed, by a later call or by copying.
        let handed = outcome.calls.iter().any(|call| {
            call.arguments[0] == Some(RESULT)
                || call.after != 0 && call.arguments[8] == Some(RESULT)
        });
        let written = outcome.exit.as_ref().is_some_and(|exit| {
            (0..24).step_by(8).all(|offset| {
                exit.written().iter().any(|(at, size, value)| {
                    at.root == RESULT.root
                        && at.offset <= offset
                        && at.offset + i64::from(*size) >= offset + 8
                        && value.is_some()
                })
            })
        });
        if uses(property.accessor.get) && (handed || written) {
            property.gets.insert(slot);
        }
        let parses = outcome.calls.iter().any(|call| {
            returned == Some(Value::result(call.site, 0))
                && through(&flow, call).is_none()
                && call.arguments[..8].iter().flatten().any(|value| {
                    *value == SECOND
                        || flow
                            .origin(*value)
                            .is_some_and(|text| text.root == SECOND.root)
                })
        });
        if uses(property.accessor.set) && parses {
            property.sets.insert(slot);
        }
    }
    Ok(property)
}

/// The slots every descriptor has for a value as text: one that says it can,
/// one that returns it and one that parses it. All descriptors share them, so
/// the name of an instance, which is text, shows them.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Text {
    able: u64,
    get: u64,
    set: u64,
}

fn text(build: &Build) -> Result<Text> {
    let name = build.member("RBX::Instance", "Name")?;
    let table = name.word(&build.image, name.descriptor).unwrap_or(0);
    let property = build.property(table)?;
    Ok(Text {
        able: one(property.yes, "The method that says a property has text")?,
        get: one(property.gets, "The method that returns a property as text")?,
        set: one(property.sets, "The method that sets a property from text")?,
    })
}

/// The object through which a Terrain grid is read and written whole.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Grid {
    pub binding: u64,
    pub table: u64,
    pub get: Method,
    pub set: Method,
}

/// A method found through a method table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Method {
    pub slot: u64,
    pub function: u64,
}

impl Build {
    fn method(&self, table: u64, slot: u64) -> Result<Method> {
        Ok(Method {
            slot,
            function: self
                .image
                .pointer(table + slot)
                .context("A method table is truncated")?,
        })
    }

    /// How a reflected property is read and, unless it is read-only, written
    /// as text through its descriptor.
    pub fn text(&self, member: &Member) -> Result<(Method, Option<Method>)> {
        // An enum's descriptor derives from the plain one.
        let (property, _, _) = self.reflected(member, |kind| kind.contains("PropDescriptor<"))?;
        let table = member.word(&self.image, member.descriptor).unwrap_or(0);
        let text = self.kept(&self.text, || text(self))?;
        ensure!(
            property.yes.contains(&text.able) && property.gets.contains(&text.get),
            "Studio does not give this property as text"
        );
        let set = property.sets.contains(&text.set);
        Ok((
            self.method(table, text.get)?,
            set.then(|| self.method(table, text.set)).transpose()?,
        ))
    }

    /// The object a descriptor reads its property through, and that object's
    /// C++ type and method table.
    fn reflected(
        &self,
        member: &Member,
        expected: impl FnOnce(&str) -> bool,
    ) -> Result<(Property, u64, String)> {
        let kind = member.kind(&self.image, member.descriptor);
        let kind = kind.context("A reflected member has no C++ type")?;
        ensure!(expected(&kind), "Unsupported reflected property {kind}");
        let property = self.property(member.word(&self.image, member.descriptor).unwrap_or(0))?;
        let binding = member
            .word(&self.image, member.descriptor + property.accessor.field)
            .unwrap_or(0);
        let through = member.kind(&self.image, binding).unwrap_or_default();
        ensure!(
            through.contains("PropDescriptor<")
                && [">::GetSetImpl<", ">::GetImpl<"]
                    .iter()
                    .any(|part| through.contains(part)),
            "{kind} is not read through its getter and setter but {through:?}"
        );
        Ok((property, binding, through))
    }

    /// The object through which `Instance.UniqueId` is read, and the method
    /// that returns it in x0 and x1.
    pub fn identity(&self, member: &Member) -> Result<(u64, Method)> {
        let (property, binding, _) = self.reflected(member, |kind| {
            kind == "RBX::Reflection::PropDescriptor<RBX::Instance, RBX::UniqueId>"
        })?;
        ensure!(
            property.accessor.value == Returned::Pair,
            "Studio does not return an identity in two registers"
        );
        let table = member.word(&self.image, binding).unwrap_or(0);
        Ok((binding, self.method(table, property.accessor.get)?))
    }

    pub fn grid(&self, member: &Member) -> Result<Grid> {
        const GRID: &str =
            "RBX::Reflection::PropDescriptor<RBX::MegaClusterInstance, RBX::BinaryString>";
        let (property, binding, through) = self.reflected(member, |kind| kind == GRID)?;
        ensure!(
            property.accessor.value == Returned::Object
                && through.strip_prefix(GRID)
                    == Some(
                        "::GetSetImpl<RBX::BinaryString (RBX::TerrainProp::*)() const, void (RBX::TerrainProp::*)(RBX::BinaryString)>"
                    ),
            "Unsupported Terrain property {through}"
        );
        let table = member.word(&self.image, binding).unwrap_or(0);
        Ok(Grid {
            binding,
            table,
            get: self.method(table, property.accessor.get)?,
            set: self.method(table, property.accessor.set)?,
        })
    }

    fn expected(&self, name: &str, member: &Member) -> Result<()> {
        let expected = FUNCTIONS
            .iter()
            .find(|function| function.0 == name)
            .with_context(|| format!("{name} is not called natively"))?;
        let kind = member
            .kind(&self.image, member.descriptor)
            .context("A reflected function has no C++ type")?;
        ensure!(
            same_function(&kind, expected.1),
            "Unsupported native function signature: {kind}"
        );
        Ok(())
    }

    /// The member function one of the reflected `FUNCTIONS` calls.
    pub fn call(&self, name: &str, member: &Member) -> Result<Bound> {
        self.expected(name, member)?;
        bound(&self.image, member, None)
    }

    /// A function of PackageUIService. All are methods, of a running service by
    /// its method table and else of the class.
    pub fn package_call(&self, name: &str, member: &Member, methods: Option<u64>) -> Result<Bound> {
        const CLASS: &str = "RBX::PackageUIService";
        self.expected(name, member)?;
        let methods = methods.map_or_else(
            || {
                let types = self.image.types("PackageUIService", |name| name == CLASS);
                let tables = self.image.tables(&types.into_keys().collect()).into_iter();
                let tables = tables.filter_map(|(table, top, _)| (top == 0).then_some(table));
                one(tables, CLASS)
            },
            Ok,
        )?;
        bound(&self.image, member, Some(methods))
    }

    /// `PublishAs` and the empty value it has for the fifth of its arguments,
    /// of which the last three may be left out.
    pub fn publish_as(&self, member: &Member) -> Result<(Bound, u64)> {
        let call = self.call("PublishAs", member)?;
        let defaults = member.descriptor + call.field + 16;
        let defaults = [0, 1, 2, 3, 4, 5, 6]
            .map(|index| member.word(&self.image, defaults + index * 8).unwrap_or(0));
        let [required @ .., none, retry, new_place] = defaults;
        ensure!(
            required == [0; 4] && ![none, retry, new_place].contains(&0),
            "Studio's PublishAs has other optional arguments"
        );
        Ok((call, none))
    }
}

/// Whether Studio may show its package popup, a flag of one byte.
fn package_flag(image: &Image) -> Result<u64> {
    const NAME: &str = "RemovePackageModificationPopupDialog";
    let names = image.strings(NAME);
    let mut flags = BTreeSet::new();
    // Registered by a call with its name, place and default, or listed in data
    // as name, length and place.
    for function in containing(image, &names) {
        for call in calls(image, function) {
            if let [Some(name), Some(flag), Some(default), ..] = call.arguments
                && [name, flag, default]
                    .iter()
                    .all(|value| value.root == Root::Constant)
                && names.contains(&(name.offset as u64))
                && default.offset & !1 == 0
            {
                flags.insert(flag.offset as u64);
            }
        }
    }
    flags.extend(listed(image, NAME));
    one(
        flags.into_iter().filter(|flag| {
            let place = Value::constant(*flag);
            let sizes = containing(image, &[*flag].into())
                .into_iter()
                .filter_map(|function| Flow::new(image).run(function, &[], &mut |_, _, _| false))
                .flat_map(|outcome| outcome.tested)
                .filter_map(|(at, size)| (at == place).then_some(size))
                .collect::<BTreeSet<_>>();
            image.writable(*flag)
                && image.read(*flag, 1).is_some_and(|value| value[0] <= 1)
                && sizes == BTreeSet::from([1])
        }),
        format!("The place of the flag {NAME}"),
    )
}

/// The places of the flags that are listed in data as name, length and place.
fn listed(image: &Image, name: &str) -> impl Iterator<Item = u64> {
    (image.pointers_to(&image.strings(name)).into_iter())
        .filter(|(at, _)| image.pointer(at + 8) == Some(name.len() as u64))
        .filter_map(|(at, _)| image.pointer(at + 16))
}

/// How many pictures Studio draws a second at most, a number of four bytes.
fn frame_limit(image: &Image) -> Result<u64> {
    let name = crate::studio::film::FRAME_LIMIT;
    one(
        listed(image, name).filter(|limit| image.writable(*limit)),
        format!("The place of the flag {name}"),
    )
}

/// The calls that select what an undone or redone waypoint moved.
fn undo_selection(build: &Build) -> Result<Vec<u64>> {
    let image = &build.image;
    let select = build.function("RBX::Selection", "Set")?;
    let mut sites = BTreeMap::<u64, Vec<u64>>::new();
    for (caller, site, _) in image.callers(&[select].into()) {
        sites.entry(caller).or_default().push(site);
    }
    let mut reached = Vec::new();
    for name in ["Undo", "Redo"] {
        reached.push(BTreeSet::from([
            build.function("RBX::ChangeHistoryService", name)?
        ]));
    }
    for _ in 0..5 {
        let restore = sites
            .keys()
            .filter(|caller| reached.iter().all(|reached| reached.contains(caller)))
            .copied()
            .collect::<Vec<_>>();
        if !restore.is_empty() {
            let restore = one(
                restore,
                "The function that restores a waypoint and selects it",
            )?;
            return Ok(sites.remove(&restore).unwrap());
        }
        for reached in &mut reached {
            let next = reached
                .iter()
                .flat_map(|function| image.callees(*function))
                .collect::<Vec<_>>();
            reached.extend(next);
        }
    }
    bail!("Nothing that Undo and Redo both reach selects instances")
}

/// The field of `ChangeHistoryService` that is set while it plays changes
/// back, when nothing it sees is recorded.
fn playback(build: &Build) -> Result<u64> {
    let run = |name: &str| -> Result<Outcome> {
        let entry = build.function("RBX::ChangeHistoryService", name)?;
        Flow::new(&build.image)
            .run(entry, &[], &mut |_, call, _| {
                call.depth < 2 && call.arguments[0] == Some(THIS)
            })
            .with_context(|| format!("ChangeHistoryService.{name} cannot be followed"))
    };
    let set = |name: &str| -> Result<BTreeSet<i64>> {
        Ok(run(name)?
            .stores
            .into_iter()
            .filter(|(at, size, value)| {
                at.root == THIS.root && *size == 1 && *value == Some(Value::constant(1))
            })
            .map(|(at, _, _)| at.offset)
            .collect())
    };
    let (undo, redo) = (set("Undo")?, set("Redo")?);
    let finish = run("FinishRecording")?.tested;
    one(
        undo.intersection(&redo)
            .filter(|field| finish.contains(&(THIS.add(**field), 1)))
            .map(|field| *field as u64),
        "The playback field of ChangeHistoryService",
    )
}

/// The call by which Studio waits for a mesh until it is loaded, and, as
/// `tasks`, from where to where the function goes that does a data model's tasks
/// one by one. A mesh that a game made comes with such a task, so a wait for it
/// inside another one never ends.
fn mesh_wait(image: &Image) -> Result<[panels::Call; 2]> {
    let user = |text, what| {
        let uses = image.references(&image.strings(text)).into_iter();
        one(uses.filter_map(|(at, _)| image.containing(at)), what)
    };
    let fetch = user(FETCHES_CONTENT, "The function that fetches content")?;
    let tasks = user(DOES_TASKS, "The function that does a data model's tasks")?;
    let waits = (image.callers(&BTreeSet::from([fetch])).into_iter())
        .filter(|(function, call, _)| waits(image, *function, *call));
    let call = one(waits.map(|(_, call, _)| call), "The wait for a mesh")?;
    let code = Source::function(image, tasks).context("Studio's tasks have no function")?;
    let place = |what: &'static str, at, function| panels::Call {
        what: what.into(),
        at,
        function,
    };
    Ok([
        place("fetch", call, fetch),
        place("tasks", tasks, tasks + code.len() as u64),
    ])
}

/// Whether a function goes on with this fetch for as long as nothing is there,
/// and knows when it failed.
fn waits(image: &Image, function: u64, call: u64) -> bool {
    const FAILED: u64 = 2;
    /// Where the address of a content says whether it is kept in place.
    const KEPT: i64 = 31;
    let run = |flow: Flow<'_>| {
        let mut flow = flow;
        flow.run(function, &[], &mut |_, _, _| false)
    };
    let Some(plain) = run(Flow::new(image)) else {
        return false;
    };
    let fetch = plain.calls.iter().find(|made| made.site == call);
    let Some([_, Some(content), _, _, Some(status), ..]) = fetch.map(|fetch| fetch.arguments)
    else {
        return false;
    };
    let ends = |value| {
        run(Flow::new(image).assume(status, value)).is_some_and(|outcome| outcome.exit.is_some())
    };
    status.root == Root::Stack
        && plain.compared.contains(&(status, 4, FAILED))
        && plain.tested.contains(&(content.add(KEPT), 1))
        && ends(1)
        && ends(FAILED)
        && !ends(0)
}

/// How Studio leaves out frames of a window that lost focus: while `count` is
/// above 0, the method in this slot of its table answers that a frame is
/// skipped, but for the first of a round, which follows a `counter` of `last`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Throttle {
    pub slot: u64,
    pub method: u64,
    pub counter: i64,
    pub count: i64,
    pub last: u64,
}

pub(super) fn throttle(image: &Image) -> Result<Throttle> {
    let logs = |action: &str| {
        let text =
            format!("[FLog::RenderSchedulerState] {action} throttle render state (count {{}})");
        one(
            image
                .references(&image.strings(&text))
                .into_iter()
                .filter_map(|(at, _)| image.containing(at)),
            format!("The function that logs {action}"),
        )
    };
    let scheduler = BTreeSet::from([logs("Pushing")?, logs("Popping")?]);
    let slots = image.pointers_to(&scheduler);
    let mut found = Vec::new();
    for (slot, _) in slots {
        let method = |slot| image.pointer(slot).filter(|method| image.is_code(*method));
        let mut table = slot;
        while method(table - 8).is_some() {
            table -= 8;
        }
        let methods = image.methods(table);
        if scheduler.iter().all(|function| methods.contains(function)) {
            found.extend((table..).step_by(8).zip(methods));
        }
    }
    found.sort_unstable();
    found.dedup();
    let mut deciding = found.into_iter().filter_map(|(slot, method)| {
        let (counter, count, last) = leaves_out(image, method)?;
        Some(Throttle {
            slot,
            method,
            counter,
            count,
            last,
        })
    });
    let only = deciding.next().filter(|_| deciding.next().is_none());
    only.context("No one method decides which frames Studio leaves out")
}

/// The counter of frames, the count of holds and the counter's last value,
/// where this method leaves out all but the first frame of a round.
fn leaves_out(image: &Image, method: u64) -> Option<(i64, i64, u64)> {
    const LONGEST_ROUND: u64 = 10;
    let run = |held: &[(i64, u64)]| {
        held.iter()
            .fold(Flow::new(image), |flow, (field, value)| {
                flow.assume(THIS.add(*field), *value)
            })
            .run(method, &[], &mut |_, _, _| false)
    };
    let own = |at: &Value, size: u8| (at.root == THIS.root && size == 4).then_some(at.offset);
    let plain = run(&[])?;
    let counter = one(
        plain
            .stores
            .iter()
            .filter_map(|(at, size, _)| own(at, *size)),
        "The frame counter",
    )
    .ok()?;
    let fields: Vec<_> = (plain.tested.iter())
        .filter_map(|(at, size)| own(at, *size).filter(|field| *field != counter))
        .collect();
    let frame = |count: i64, held: u64, at: u64| {
        let mut values = fields.iter().map(|field| (*field, 0)).collect::<Vec<_>>();
        values.extend([(count, held), (counter, at)]);
        let outcome = run(&values)?;
        let (_, _, next) = outcome.stores.first()?;
        let next = next.filter(|next| next.root == Root::Constant)?.offset as u64;
        Some((next, outcome.exit?.register(0) == Some(Value::constant(1))))
    };
    let last = |count: i64| {
        let mut at = 0;
        for _ in 0..LONGEST_ROUND {
            let (next, left_out) = frame(count, 1, at)?;
            if left_out != (next != 0) || frame(count, 0, at)?.1 {
                return None;
            }
            if next == 0 {
                return (at != 0).then_some(at);
            }
            at = next;
        }
        None
    };
    let mut holds = fields
        .iter()
        .filter_map(|field| Some((*field, last(*field)?)));
    let (count, last) = holds.next()?;
    holds.next().is_none().then_some((counter, count, last))
}

/// How `ChangeHistoryService` hears of a teammate's changes.
fn history_rule(build: &Build) -> Result<HistoryRule> {
    let image = &build.image;
    let playback = build.playback()? as i64;
    let types = image.types("ChangeHistoryService", |name| {
        name == "RBX::ChangeHistoryService"
    });
    let tables = image.tables(&types.into_keys().collect());
    let tables = tables
        .into_iter()
        .map(|(table, offset, _)| (offset as u64, table, image.methods(table)));
    HistoryRule::of(tables, |offset, method| {
        // A table further in may only lead on to the method of the first.
        let service = THIS.add(-(offset as i64));
        let run = |known: &[(Value, u64)]| {
            let mut flow = (known.iter()).fold(Flow::new(image), |flow, (at, number)| {
                flow.assume(*at, *number)
            });
            let outcome = flow.run(method, &[], &mut |_, call, _| {
                offset > 0 && call.depth == 0 && call.arguments[0] == Some(service)
            })?;
            let places = (outcome.calls.iter())
                .filter_map(|call| flow.origin(call.arguments[0]?))
                .map(|place| (place, flow.origin(place.add(-0x10))))
                .collect::<Vec<_>>();
            Some((outcome, places))
        };
        let (outcome, _) = run(&[])?;
        let asked = |call: &Call| {
            let place = Value::result(call.site, 0);
            let mut numbers = (outcome.compared.iter())
                .filter_map(|(at, size, number)| ((*at, *size) == (place, 4)).then_some(*number));
            let (author, teammate) = (call.target?, numbers.next()?);
            let asks = Asks {
                author: author.offset as u64,
                teammate: u32::try_from(teammate).ok()?,
            };
            (author.root == Root::Constant && numbers.next().is_none()).then_some((place, asks))
        };
        let asked = (outcome.calls.iter().filter_map(asked)).collect::<Vec<_>>();
        let mut rules = asked.iter().map(|(_, asks)| *asks).collect::<BTreeSet<_>>();
        let asks = rules
            .pop_first()
            .filter(|_| rules.is_empty() && outcome.tested.contains(&(service.add(playback), 1)))?;
        let by = |author: u32, held: &[(Value, u64)]| {
            let answers = asked.iter().map(|(place, _)| (*place, author.into()));
            run(&answers.chain(held.iter().copied()).collect::<Vec<_>>())
        };
        // A node of a list has two links before what it holds, and the list
        // ends in one, whose second link leads to the first.
        let (_, places) = by(asks.teammate, &[])?;
        let steps = (places.into_iter())
            .filter_map(|(_, list)| list.filter(|list| list.root == service.root))
            .map(|first| (first.offset - 8) as u64)
            .collect();
        let recording = (outcome.compared.iter())
            .filter(|(at, size, number)| at.root == service.root && (*size, *number) == (8, 0))
            .filter(|(at, ..)| {
                by(!asks.teammate, &[(*at, 1)])
                    .is_some_and(|(_, places)| places.iter().any(|(place, _)| place == at))
            })
            .map(|(at, ..)| at.offset as u64)
            .collect();
        let handed_on = |call: &Call| {
            call.after != 0 && call.arguments[1..].contains(&Some(Value::argument(2)))
        };
        Some(Hears {
            asks,
            steps,
            recording,
            value: outcome.calls.iter().any(handed_on),
        })
    })
}

/// The interface through which a Terrain hears that voxels changed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Listener {
    pub table: u64,
    pub offset: u64,
    pub count: u64,
    pub slot: u64,
}

fn terrain_listener(image: &Image) -> Result<Listener> {
    let terrain = one(
        image
            .types("MegaClusterInstance", |name| {
                name == "RBX::MegaClusterInstance"
            })
            .into_keys(),
        "RBX::MegaClusterInstance",
    )?;
    let offset = one(
        image
            .bases(terrain)
            .into_iter()
            .filter(|(_, name)| name == "RBX::Voxel2::GridListener")
            .map(|(offset, _)| offset),
        "The GridListener in RBX::MegaClusterInstance",
    )?;
    let table = one(
        image
            .tables(&[terrain].into())
            .into_iter()
            .filter(|(_, top, _)| *top as u64 == offset)
            .map(|(table, _, _)| table),
        "The method table of Terrain's GridListener",
    )?;
    let methods = image.methods(table);
    // The only notification with a flag that makes it do nothing.
    let acts = |method: u64, flag: u64| {
        let outcome =
            Flow::new(image).run(method, &[(2, Value::constant(flag))], &mut |_, call, _| {
                call.arguments[0] == Some(THIS.add(-(offset as i64)))
            })?;
        let inner = |call: &Call| call.arguments[0] != Some(THIS.add(-(offset as i64)));
        Some(!outcome.stores.is_empty() || outcome.calls.iter().any(inner))
    };
    let slot = one(
        (0..)
            .step_by(8)
            .zip(&methods)
            .filter(|(_, method)| {
                acts(**method, 1) == Some(false) && acts(**method, 0) == Some(true)
            })
            .map(|(slot, _)| slot),
        "Terrain's notification of changed voxels",
    )?;
    Ok(Listener {
        table,
        offset,
        count: methods.len() as u64,
        slot,
    })
}

/// The function that writes instances as a binary file to a stream. It takes
/// the stream, an instance or null, the chosen instances, a context, flags
/// and seven more pointers, each of which may be null.
fn stream_writer(image: &Image) -> Result<u64> {
    let mut found = (image.callers(&image.stream_writers).into_iter())
        .map(|(caller, _, _)| caller)
        .collect::<BTreeSet<_>>();
    for chunk in CHUNKS {
        let users = containing(image, &image.strings(chunk));
        found.retain(|function| users.contains(function));
    }
    let writer = one(found, "The function that writes instances to a stream")?;
    ensure!(
        (image.callers(&[writer].into()).iter())
            .any(|(caller, _, _)| hands_kept_arguments(image, *caller, writer)),
        "The function that writes instances to a stream takes other arguments"
    );
    Ok(writer)
}

/// Whether a queued call hands the writer ten values it kept and two nulls.
fn hands_kept_arguments(image: &Image, function: u64, writer: u64) -> bool {
    let mut handed = false;
    Flow::new(image).run(function, &[], &mut |flow, call, state| {
        if call.target == Some(Value::constant(writer))
            && let Some(stack) = state.register(31)
        {
            let passed = (0..4).map(|index| flow.load(state, stack.add(index * 8), 8));
            let arguments = (call.arguments[..8].iter().copied())
                .chain(passed)
                .collect::<Vec<_>>();
            let fields = (arguments[..10].iter().enumerate())
                .filter_map(|(index, value)| {
                    let (at, size) = flow.source_of((*value)?)?;
                    (at.root == THIS.root && size == if index == 4 { 4 } else { 8 })
                        .then_some(at.offset)
                })
                .collect::<BTreeSet<_>>();
            handed |= fields.len() == 10 && arguments[10..] == [Some(Value::constant(0)); 2];
        }
        false
    });
    handed
}

/// How Studio's own history listens to every change in its place.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Observation {
    /// Where ChangeHistoryService holds its place, and that one the signal.
    pub place: u64,
    pub signal: u64,
    /// Returns the connection of a signal to a member function and its object.
    pub connect: u64,
    /// Sets a connection to another one and ends the one it was.
    pub assign: u64,
    functions: Vec<u64>,
}

fn direct(call: &Call) -> Option<u64> {
    call.target
        .filter(|target| target.root == Root::Constant)
        .map(|target| target.offset as u64)
}

/// The functions this one calls with this first argument.
fn called_with(image: &Image, function: u64, first: Value) -> BTreeSet<u64> {
    (calls(image, function).iter())
        .filter(|call| call.arguments[0] == Some(first))
        .filter_map(direct)
        .collect()
}

/// ChangeHistoryService listens while it is enabled: one of the functions
/// behind SetEnabled connects it to its place and another disconnects it.
fn observation(build: &Build) -> Result<Observation> {
    let image = &build.image;
    let member = build.member("RBX::ChangeHistoryService", "SetEnabled")?;
    let enable = build.call("SetEnabled", &member)?.function;
    let switched = called_with(image, enable, THIS);
    let mut found = BTreeSet::new();
    let mut assigned = BTreeSet::new();
    for &attach in &switched {
        Flow::new(image).run(attach, &[], &mut |flow, call, state| {
            let (Some(target), [Some(object), Some(value), ..]) = (direct(call), call.arguments)
            else {
                return false;
            };
            if object.root == THIS.root && object.offset > 0 {
                assigned.insert((value, target, object.offset, attach));
            } else if let Some(place) = flow.origin(Value {
                offset: 0,
                ..object
            }) && place.root == THIS.root
                && (0x100..0x2000).contains(&object.offset)
                && flow.load(state, value.add(16), 8) == Some(THIS)
                && let Some(connection) = call.arguments[8].filter(|at| at.root == Root::Stack)
            {
                found.insert((
                    place.offset as u64,
                    object.offset as u64,
                    target,
                    connection,
                    attach,
                ));
            }
            false
        });
    }
    ensure!(
        found.len() == 1,
        "Studio's history listens to its place in {} ways",
        found.len()
    );
    let (place, signal, connect, connection, attach) = found.pop_first().unwrap();
    assigned.retain(|(value, _, _, function)| (*value, *function) == (connection, attach));
    let assign = one(
        assigned.iter().map(|(_, assign, _, _)| *assign),
        "The function that keeps a connection",
    )?;
    let ends = called_with(image, assign, THIS);
    let disconnect = one(
        (switched.iter())
            .filter(|function| **function != attach)
            .flat_map(|detach| {
                (assigned.iter())
                    .flat_map(|(_, _, field, _)| called_with(image, *detach, THIS.add(*field)))
            })
            .filter(|function| ends.contains(function)),
        "The function that ends a connection",
    )?;
    ensure!(
        takes_over(image, assign) == Some(true),
        "Studio keeps a connection in another way"
    );
    let invoke = listener_call(image, connect)
        .context("Studio calls the listeners of its place in another way")?;
    Ok(Observation {
        place,
        signal,
        connect,
        assign,
        functions: vec![connect, assign, disconnect, invoke],
    })
}

/// Whether a function stores what its second argument points to in its first.
fn takes_over(image: &Image, function: u64) -> Option<bool> {
    let mut flow = Flow::new(image);
    let outcome = flow.run(function, &[], &mut |_, call, _| {
        call.arguments[..2] == [Some(THIS), Some(FIRST)]
    })?;
    Some(outcome.stores.iter().any(|(at, size, value)| {
        (*at, *size) == (THIS, 8)
            && value.and_then(|value| flow.source_of(value)) == Some((FIRST, 8))
    }))
}

/// Whether two words lie at one address as they lie at another.
fn copies(flow: &Flow<'_>, state: &State, copy: Value, of: Value, words: i64) -> bool {
    (0..words * 8).step_by(8).all(|word| {
        let value = flow.load(state, copy.add(word), 8);
        value.and_then(|value| flow.source_of(value)) == Some((of.add(word), 8))
    })
}

/// What calls a listener, where that is the member function `connect` was
/// given, on its object, with an instance it shares and what changed.
fn listener_call(image: &Image, connect: u64) -> Option<u64> {
    const CALL: i64 = 8;
    const FUNCTION: i64 = 0x28;
    const OBJECT: i64 = 0x38;
    let mut calls = BTreeSet::new();
    Flow::new(image).run(connect, &[], &mut |flow, call, state| {
        if let [Some(signal), Some(listener), ..] = call.arguments
            && call.arguments[8] == Some(RESULT)
            && flow.origin(signal) == Some(THIS)
            && copies(flow, state, listener.add(FUNCTION), FIRST, 3)
        {
            let called = flow.load(state, listener.add(CALL), 8);
            calls.extend(called.and_then(|called| flow.known(called)));
        }
        false
    })?;
    let invoke = one(calls, "The function that calls a listener").ok()?;
    let mut called = false;
    Flow::new(image)
        .assume(THIS.add(FUNCTION), OPERATIONS)
        .assume(THIS.add(FUNCTION + 8), 0)
        .assume(THIS.add(OBJECT), OPERATIONS + 8)
        .run(invoke, &[], &mut |flow, call, state| {
            let known = |value: Option<Value>| value.and_then(|value| flow.known(value));
            if known(call.target) != Some(OPERATIONS) {
                return call.depth == 0;
            }
            called |= known(call.arguments[0]) == Some(OPERATIONS + 8)
                && call.arguments[2] == Some(SECOND)
                && call.arguments[1].is_some_and(|shared| {
                    shared.root == Root::Stack && copies(flow, state, shared, FIRST, 2)
                });
            false
        })?;
    called.then_some(invoke)
}

/// How an ObjectValue tells its listeners of a value: `fire` gets the signal
/// the instance holds at `offset` and a shared instance.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Relay {
    pub offset: u64,
    pub fire: u64,
    method: u64,
}

impl Relay {
    pub fn functions(&self) -> [u64; 2] {
        [self.fire, self.method]
    }
}

/// The method of the descriptor of ObjectValue.Changed that fires the event
/// with the first of the values its second argument lists.
pub(super) fn relay(image: &Image, changed: &Member) -> Result<Relay> {
    const EVENT: &str = "RBX::Reflection::EventDesc<RBX::ObjectValue, void (std::shared_ptr<RBX::Instance>), rbx::signal<";
    let kind = changed.kind(image, changed.descriptor).unwrap_or_default();
    ensure!(
        kind.starts_with(EVENT),
        "ObjectValue.Changed has another signature: {kind}"
    );
    let view = View {
        image,
        member: changed,
    };
    let this = Value::constant(changed.descriptor);
    let mut found = BTreeSet::new();
    for method in image.methods(changed.word(image, changed.descriptor).unwrap_or(0)) {
        Flow::new(&view).run(method, &[(0, this)], &mut |flow, call, state| {
            if let (Some(fire), [Some(signal), Some(shared), ..]) = (direct(call), call.arguments)
                && signal.root == FIRST.root
                && (8..0x1000).contains(&signal.offset)
                && shared.root == Root::Stack
                && let Some(owner) = flow.load(state, shared.add(8), 8)
                && let Some(value) = flow.origin(owner)
                && flow.origin(Value { offset: 0, ..value }) == Some(SECOND)
            {
                found.insert(Relay {
                    offset: signal.offset as u64,
                    fire,
                    method,
                });
            }
            call.depth == 0 && call.arguments[..2] == [Some(this), Some(FIRST)]
        });
    }
    ensure!(
        found.len() == 1,
        "ObjectValue.Changed is fired in {} ways",
        found.len()
    );
    Ok(found.pop_first().unwrap())
}

#[cfg(test)]
mod tests {
    use super::super::super::arm64_flow::assembly::{set as set_word, *};
    use super::super::image::sample::{DATA, Sample};
    use super::super::image::type_name;
    use super::*;

    const FIELD: u32 = 0x90;

    /// Calls a method of the object a descriptor holds.
    fn through_binding(descriptor: u32, slot: u32) -> [u32; 4] {
        [
            load(0, descriptor, FIELD),
            load(9, 0, 0),
            load(9, 9, slot),
            call_register(9),
        ]
    }

    #[test]
    fn the_wait_for_a_mesh_goes_on_until_it_is_there_and_knows_a_failure() {
        const LOOKS_AGAIN: u32 = 0x34ff_ff88; // cbz w8, -4
        const FAILED: u32 = 0x7100_091f; // cmp w8, #2
        for (form, again, compares, waits) in [
            ("a wait", LOOKS_AGAIN, FAILED, true),
            ("one look", mov(9, 9), FAILED, false),
            ("no failure", LOOKS_AGAIN, FAILED + (1 << 10), false),
        ] {
            let mut sample = Sample::new();
            let text = sample.text(FETCHES_CONTENT);
            let uses = |at, text| [&address(0, at, text)[..], &[RET]].concat();
            let fetch = sample.function(|at| uses(at, text));
            let text = sample.text(DOES_TASKS);
            let tasks = sample.function(|at| uses(at, text));
            sample.function(|at| vec![call(at, fetch), RET]);
            let wait = sample.function(|at| {
                vec![
                    sub(SP, SP, 128),
                    store(ZERO, SP, 32),
                    add(1, SP, 64),
                    add(4, SP, 32),
                    call(at + 16, fetch),
                    0xb940_23e8, // ldr w8, [sp, #32]
                    again,
                    compares,
                    0x5400_0041, // b.ne +2
                    mov(0, ZERO),
                    load_byte(8, SP, 64 + 31),
                    skip_zero(8, 1),
                    mov(1, ZERO),
                    add(SP, SP, 128),
                    RET,
                ]
            });
            let found = mesh_wait(&sample.image());
            assert_eq!(found.is_ok(), waits, "{form}");
            if let Ok(found) = found {
                assert_eq!(
                    found.map(|place| (place.at, place.function)),
                    [(wait + 16, fetch), (tasks, tasks + 0x100)]
                );
            }
        }
    }

    #[test]
    fn a_property_is_text_only_through_the_object_that_copies_it() {
        let outside = DATA;
        let get = |finish: &[u32]| {
            let mut code = vec![sub(SP, SP, 64), mov(19, 8), add(8, SP, 8)];
            code.extend(through_binding(0, 32));
            code.extend(finish);
            code.extend([add(SP, SP, 64), RET]);
            code
        };
        let set = |parse: &[u32], instance: u32, returned: u32| {
            let mut code = vec![sub(SP, SP, 64), mov(19, 1), mov(20, 0), mov(22, 2)];
            code.extend(parse);
            code.extend([
                mov(21, 0),
                skip_zero(21, 6),
                add(2, SP, 8),
                mov(1, instance),
            ]);
            code.extend(through_binding(20, 40));
            code.extend([mov(0, returned), add(SP, SP, 64), RET]);
            code
        };
        let copied = |last: u32| {
            [
                load(9, SP, 8),
                store(9, 19, 0),
                load(9, SP, 16),
                store(9, 19, 8),
                load(9, SP, 24),
                store(9, 19, last),
            ]
        };
        let converted = |at: u64| get(&[add(0, SP, 8), mov(8, 19), call(at + 36, outside)]);
        let parsed = |at: u64| [add(1, SP, 8), mov(0, 2), call(at + 24, outside)];
        let chosen = |at: u64| {
            let text = [load(1, 2, 0), load(0, 0, 0x40), add(2, SP, 8)];
            [&text[..], &[call(at + 28, outside)]].concat()
        };
        type Code<'a> = &'a dyn Fn(u64) -> Vec<u32>;
        let rows: [(&str, Code, Code, bool, bool); 7] = [
            (
                "converted",
                &converted,
                &|at| set(&parsed(at), 19, 21),
                true,
                true,
            ),
            (
                "copied",
                &|_| get(&copied(16)),
                &|at| set(&chosen(at), 19, 21),
                true,
                true,
            ),
            (
                "incomplete copy",
                &|_| get(&copied(24)),
                &|_| vec![RET],
                false,
                false,
            ),
            (
                "read-only",
                &converted,
                &|_| vec![set_word(0, 0), RET],
                true,
                false,
            ),
            (
                "another instance",
                &converted,
                &|at| set(&parsed(at), 22, 21),
                true,
                false,
            ),
            (
                "another answer",
                &converted,
                &|at| set(&parsed(at), 19, 19),
                true,
                false,
            ),
            (
                "nothing parsed",
                &converted,
                &|_| set(&[mov(0, 2)], 19, 21),
                true,
                false,
            ),
        ];
        for (form, getter, setter, gets, sets) in rows {
            let mut sample = Sample::new();
            let methods = [
                sample.function(|_| vec![set_word(0, 1), RET]),
                sample.function(getter),
                sample.function(setter),
                sample.function(|_| {
                    let mut code = vec![sub(SP, SP, 64), mov(19, 2), mov(20, 0), add(8, SP, 0)];
                    code.extend(through_binding(0, 32));
                    code.extend([add(2, SP, 0), mov(1, 19)]);
                    code.extend(through_binding(20, 40));
                    code.extend([add(SP, SP, 64), RET]);
                    code
                }),
            ];
            let table = sample.table(0, 0, &methods);
            let found = property(&sample.image(), table).unwrap();
            let accessor = Accessor {
                field: u64::from(FIELD),
                get: 32,
                set: 40,
                value: Returned::Object,
            };
            assert_eq!(found.accessor, accessor, "{form}");
            assert!(found.yes.contains(&0), "{form}");
            assert_eq!(found.gets.contains(&8), gets, "{form}: read");
            assert_eq!(found.sets.contains(&16), sets, "{form}: written");
        }
    }

    /// The method of a descriptor that calls the function it holds at 0xa8.
    fn invoke(_: u64) -> Vec<u32> {
        vec![load(9, 0, 0xa8), mov(0, 1), jump_register(9)]
    }

    #[test]
    fn a_reflected_function_is_what_its_descriptor_calls_on_the_instance() {
        // The instance on the stack, the pointer to the member in x0; both
        // words of that pointer are read and the second moves the instance.
        let wrapper = |at: u64| {
            vec![
                sub(SP, SP, 64),
                store(1, SP, 16),
                add(0, 0, 0x78),
                add(1, SP, 16),
                call(at + 16, at + 0x100),
                add(SP, SP, 64),
                RET,
            ]
        };
        let member_call = |receiver: u32| {
            vec![
                load(8, 1, 0),
                0xa940_2415, // ldp x21, x9, [x0]
                0x8b89_0514, // add x20, x8, x9, asr #1
                0x3600_0069, // tbz w9, #0, +3
                load(8, 20, 0),
                0xf875_4915, // ldr x21, [x8, w21, uxtw]
                mov(0, receiver),
                call_register(21),
                RET,
            ]
        };
        for (form, code, helper, field, adjustment, works) in [
            ("in place", invoke(0), vec![RET], 0xa8, 0, true),
            (
                "in another function",
                wrapper(DATA),
                member_call(20),
                0x78,
                0,
                true,
            ),
            (
                "on another object",
                wrapper(DATA),
                member_call(0),
                0x78,
                0,
                false,
            ),
            (
                "on a part of it",
                wrapper(DATA),
                member_call(20),
                0x78,
                32,
                false,
            ),
        ] {
            let mut sample = Sample::new();
            let method = sample.function(|_| code);
            sample.function(|_| helper);
            let function = sample.function(|_| vec![RET]);
            let table = sample.table(0, 0, &[method]);
            let member = Member {
                descriptor: DATA,
                words: [
                    (DATA, table),
                    (DATA + field, function),
                    (DATA + field + 8, adjustment),
                ]
                .into(),
            };
            let image = sample.image();
            let found = bound(&image, &member, None).ok();
            assert_eq!(found, works.then_some(Bound { field, function }), "{form}");
        }
        for (receiver, second, works) in [(20, 1, true), (20, 0, false), (0, 1, false)] {
            let mut sample = Sample::new();
            let method = sample.function(wrapper);
            sample.function(|_| member_call(receiver));
            let function = sample.function(|_| vec![RET]);
            let table = sample.table(0, 0, &[method]);
            let methods = sample.table(0, 0, &[method, method, function]);
            let words = [(DATA, table), (DATA + 0x78, 16), (DATA + 0x80, second)];
            let member = Member {
                descriptor: DATA,
                words: words.into(),
            };
            let found = bound(&sample.image(), &member, Some(methods)).ok();
            let expected = Bound {
                field: 0x78,
                function,
            };
            assert_eq!(found, works.then_some(expected), "{receiver} {second}");
        }
    }

    #[test]
    fn work_is_queued_only_where_the_callback_is_moved() {
        const TAG: u32 = 24;
        for (form, slot, apart, works) in [
            ("in place", 16, false, true),
            ("in functions of its own", 16, true, true),
            ("copied", 8, false, false),
        ] {
            let mut sample = Sample::new();
            let nothing = sample.function(|_| vec![RET]);
            let destroy = sample.function(|_| {
                vec![
                    load(8, 0, TAG),
                    store(ZERO, 0, TAG),
                    skip_zero(8, 3),
                    untag(8, 8),
                    load(8, 8, 24),
                    jump_register(8),
                    RET,
                ]
            });
            // move(to x0, from x1), which keeps its caller's registers.
            let transfer = vec![
                mov(22, 1),
                load(8, 1, TAG),
                store(8, 0, TAG),
                untag(8, 8),
                load(8, 8, slot),
                call_register(8),
                load(8, 22, TAG),
                untag(8, 8),
                load(8, 8, 24),
                mov(0, 22),
                call_register(8),
                store(ZERO, 22, TAG),
            ];
            let function = sample.function(|_| [&transfer[..], &[RET]].concat());
            let queue_method = sample.function(|at| {
                let mut code = vec![sub(SP, SP, 64), mov(19, 0), mov(20, 2), add(0, SP, 0)];
                if apart {
                    code.push(call(at + 16, function));
                } else {
                    code.extend(&transfer);
                }
                code.extend([load(0, 19, 0x20), add(1, SP, 0), mov(2, 20)]);
                code.push(call(at + code.len() as u64 * 4, nothing));
                code.push(add(0, SP, 0));
                code.push(call(at + code.len() as u64 * 4, destroy));
                code.extend([add(SP, SP, 64), RET]);
                code
            });
            let class = sample.class("N3RBX16DataModelManagerE", &[]);
            sample.table(class, 0, &[nothing, queue_method]);
            let submit = sample.function(|_| {
                vec![
                    load(0, 0, 0x30),
                    load(8, 0, 0),
                    load(8, 8, 8),
                    jump_register(8),
                ]
            });
            let operations = sample.constants(&[nothing; 4]);
            sample.function(|at| {
                let mut code = vec![sub(SP, SP, 64)];
                code.extend(address(9, at + 4, operations + 6));
                code.extend([store(9, SP, TAG), add(1, SP, 0), set_word(2, 1)]);
                code.extend([call(at + 24, submit), add(SP, SP, 64), RET]);
                code
            });
            let expected = Queue {
                submit,
                manager: 0x30,
                method: queue_method,
                slot: 8,
                model: 0x20,
            };
            assert_eq!(
                queue(&sample.image()).ok(),
                works.then_some(expected),
                "{form}"
            );
        }
    }

    /// What fills in a descriptor of this kind with one method, given it and
    /// the function it is for.
    fn constructor(sample: &mut Sample, kind: &str, method: u64) -> u64 {
        let class = sample.class(&format!("N3RBX10Reflection{kind}"), &[]);
        let table = sample.table(class, 0, &[method]);
        sample.function(|at| {
            let mut code = address(8, at, table).to_vec();
            code.extend([store(8, 0, 0), store(2, 0, 0xa8), store(ZERO, 0, 0xb0), RET]);
            code
        })
    }

    /// Registers members, each a name, a function and its constructor.
    fn register(sample: &mut Sample, members: &[(&str, u64, u64)]) {
        let members = (members.iter())
            .map(|(name, function, constructor)| (sample.text(name), *function, *constructor))
            .collect::<Vec<_>>();
        sample.initializer(|at| {
            let mut code = Vec::new();
            for (index, (name, function, constructor)) in (0..).zip(members) {
                for (register, of) in [(0, DATA + index * 0x100), (1, name), (2, function)] {
                    code.extend(address(register, at + code.len() as u64 * 4, of));
                }
                code.push(call(at + code.len() as u64 * 4, constructor));
            }
            code.push(RET);
            code
        });
    }

    #[test]
    fn a_registration_shows_its_member_and_what_undo_and_redo_share() {
        let mut sample = Sample::new();
        let method = sample.function(invoke);
        let nothing = sample.function(|_| vec![RET]);
        let select = sample.function(|_| vec![RET]);
        let restore = sample.function(|at| vec![call(at, select), call(at + 4, select), RET]);
        // Both set 0x160 while they restore; only one also sets another field.
        let play = |at: u64, also: u32| {
            vec![
                mov(19, 0),
                set_word(8, 1),
                store_byte(8, 0, 0x160),
                store_byte(8, 0, also),
                call(at + 16, restore),
                store_byte(ZERO, 19, 0x160),
                RET,
            ]
        };
        let undo = sample.function(|at| play(at, 0x162));
        let redo = sample.function(|at| play(at, 0x163));
        let finish = sample.function(|at| {
            vec![
                load_byte(8, 0, 0x161),
                skip_zero(8, 3),
                load_byte(8, 0, 0x160),
                skip_nonzero(8, 1),
                call(at + 16, nothing),
                RET,
            ]
        });
        let [history, selection] = ["20ChangeHistoryService", "9Selection"].map(|class| {
            let kind = format!("13BoundFuncDescINS_{class}EFvvELb0ELi0EEE");
            constructor(&mut sample, &kind, method)
        });
        register(
            &mut sample,
            &[
                ("Undo", undo, history),
                ("Redo", redo, history),
                ("FinishRecording", finish, history),
                ("Set", select, selection),
            ],
        );
        let build = Build::new(sample.image());
        let member = build.member("RBX::ChangeHistoryService", "Redo").unwrap();
        assert_eq!(member.descriptor, DATA + 0x100);
        assert_eq!(build.function("RBX::Selection", "Set").unwrap(), select);
        assert_eq!(build.undo_selection().unwrap(), [restore, restore + 4]);
        assert_eq!(build.playback().unwrap(), 0x160);
    }

    #[test]
    fn a_history_hears_of_a_teammates_changes_through_the_callbacks_that_ask() {
        const PLAYBACK: u32 = 0x158;
        for (mates, flag, works) in [
            ([9; 4], PLAYBACK, true),
            ([9, 9, 3, 9], PLAYBACK, false),
            ([9; 4], 0x160, false),
        ] {
            let mut sample = Sample::new();
            let [author, record, other] = [(); 3].map(|()| sample.function(|_| vec![RET]));
            let mut told = mates.map(|mate| (mate, false));
            told[1].1 = true;
            let told = told.map(|(mate, value)| {
                sample.function(|at| {
                    vec![
                        load_byte(8, 0, flag),
                        skip_nonzero(8, 20),
                        mov(20, 0),
                        mov(19, 2),
                        call(at + 16, author),
                        0xb940_0008,              // ldr w8, [x0]
                        0x7100_011f | mate << 10, // cmp w8, mate
                        0x5400_0041,              // b.ne over the call
                        call(at + 32, other),
                        load(21, 20, 0xf0),
                        load(9, 20, 0xf8),
                        0xf100_013f, // cmp x9, #0
                        0x9a89_02b5, // csel x21, x21, x9, eq
                        call(at + 52, author),
                        0xb940_0008,              // ldr w8, [x0]
                        0x7100_011f | mate << 10, // cmp w8, mate
                        0x5400_0061,              // b.ne over the teammate's step
                        load(8, 20, if value { 0x128 } else { 0x130 }),
                        load(21, 8, 0x10),
                        mov(0, 21),
                        mov(2, if value { 19 } else { 20 }),
                        call(at + 84, record),
                        RET,
                    ]
                })
            });
            // The second table only leads on to the last method of the first.
            let onward = sample.function(|at| vec![sub(0, 0, 0xc8), jump(at + 4, told[3])]);
            let class = sample.class("N3RBX20ChangeHistoryServiceE", &[]);
            let first = [other, told[0], told[1], other, told[2], told[3]];
            let tables = [
                sample.table(class, 0, &first),
                sample.table(class, 0xc8, &[other, onward]),
            ];
            let build = Build::new(sample.image());
            build.playback.set(Ok(PLAYBACK.into())).unwrap();
            let found = build.history_rule();
            if !works {
                assert!(found.is_err());
                continue;
            }
            let found = found.unwrap();
            assert_eq!(
                found.asks,
                Asks {
                    author,
                    teammate: 9
                }
            );
            let listeners = (found.listeners.iter())
                .map(|listener| (listener.offset, listener.table, listener.told.clone()));
            let expected = [(0, tables[0], vec![2, 1, 4, 5]), (0xc8, tables[1], vec![1])];
            assert_eq!(listeners.collect::<Vec<_>>(), expected);
            assert_eq!(found.listeners[0].methods, first);
            assert_eq!((found.steps, found.recording), (0x128, 0xf8));
        }
    }

    #[test]
    fn a_flag_is_the_one_byte_place_registered_with_its_name() {
        const NAME: &str = "RemovePackageModificationPopupDialog";
        for (form, listed, value, works) in [
            ("registered by a call", false, 0, true),
            ("listed in data", true, 1, true),
            ("not a flag", false, 7, false),
        ] {
            let mut sample = Sample::new();
            let register = sample.function(|_| vec![RET]);
            let name = sample.text(NAME);
            let flag = DATA + 0x40;
            sample.data(flag, value);
            if listed {
                sample.constants(&[name, NAME.len() as u64, flag]);
            } else {
                sample.function(|at| {
                    let mut code = address(0, at, name).to_vec();
                    code.extend(address(1, at + 8, flag));
                    code.extend([set_word(2, 0), jump(at + 20, register)]);
                    code
                });
            }
            sample.function(|at| {
                let mut code = address(8, at, flag).to_vec();
                code.extend([load_byte(8, 8, 0), skip_zero(8, 1), mov(0, 1), RET]);
                code
            });
            assert_eq!(
                package_flag(&sample.image()).ok(),
                works.then_some(flag),
                "{form}"
            );
        }
    }

    #[test]
    fn the_limit_of_pictures_a_second_is_listed_with_its_name() {
        let name = crate::studio::film::FRAME_LIMIT;
        for (length, place, works) in [
            (name.len() as u64, Some(DATA + 0x40), true),
            (name.len() as u64 + 5, Some(DATA + 0x40), false),
            (name.len() as u64, None, false),
        ] {
            let mut sample = Sample::new();
            sample.function(|_| vec![RET]);
            let text = sample.text(name);
            sample.data(DATA + 0x40, 0);
            sample.constants(&[text, length, place.unwrap_or(text)]);
            let found = Build::new(sample.image()).frame_limit().ok();
            assert_eq!(found, place.filter(|_| works));
        }
    }

    /// Studio 0.751 decides with this whether it leaves out a frame.
    const LEAVES_OUT: [u32; 46] = [
        0x294c_2408,
        0x1100_0508,
        0x6b08_03ea,
        0x1200_054a,
        0x1200_0508,
        0x5a8a_4508,
        0xb900_6008,
        0x7100_013f,
        0x5400_006d,
        0x5280_0020,
        0xd65f_03c0,
        0xa9be_4ff4,
        0xa901_7bfd,
        0x9100_43fd,
        0xaa00_03f3,
        0x9101_a008,
        0x88df_fd08,
        0x7100_011f,
        0x5400_00ad,
        0x5280_0020,
        0xa941_7bfd,
        0xa8c2_4ff4,
        0xd65f_03c0,
        0xaa01_03f4,
        0xaa01_03e0,
        0x947c_379a,
        0x7100_0c1f,
        0x5400_0040,
        0x3500_0080,
        0xaa14_03e0,
        0x947c_1a2f,
        0x3707_fe80,
        0xf940_0268,
        0xf940_1908,
        0xaa13_03e0,
        0xd63f_0100,
        0x34ff_fde0,
        0x9101_b268,
        0x88df_fd08,
        0x7100_051f,
        0x5400_008b,
        0xb940_6268,
        0x7100_011f,
        0x54ff_fd0c,
        0x5280_0000,
        0x17ff_ffe7,
    ];

    #[test]
    fn frames_are_held_by_the_method_that_draws_only_the_first_of_a_round() {
        const NO_ROUND: (usize, u32) = (2, 0x5280_0000);
        const NOT_HELD: (usize, u32) = (39, 0x7100_ad1f);
        for (form, changed, found) in [
            ("whole", None, true),
            ("counts no rounds", Some(NO_ROUND), false),
            ("never held", Some(NOT_HELD), false),
        ] {
            let mut sample = Sample::new();
            let logs = |sample: &mut Sample, action: &str| {
                let text = sample.text(&format!(
                    "[FLog::RenderSchedulerState] {action} throttle render state (count {{}})"
                ));
                sample.function(|at| [&address(3, at, text)[..], &[RET]].concat())
            };
            let (push, pop) = (logs(&mut sample, "Pushing"), logs(&mut sample, "Popping"));
            let other = sample.function(|_| vec![set_word(0, 1), RET]);
            let decides = sample.function(|_| {
                let mut code = LEAVES_OUT;
                if let Some((at, word)) = changed {
                    code[at] = word;
                }
                code.to_vec()
            });
            let table = sample.table(0, 0, &[other, decides, push, pop]);
            let throttle = throttle(&sample.image());
            assert_eq!(throttle.is_ok(), found, "{form}");
            if let Ok(throttle) = throttle {
                let expected = Throttle {
                    slot: table + 8,
                    method: decides,
                    counter: 0x60,
                    count: 0x6c,
                    last: 3,
                };
                assert_eq!(throttle, expected);
            }
        }
    }

    #[test]
    fn terrain_hears_of_changes_through_the_notification_that_can_be_silenced() {
        let offset = 0x248;
        let own = sub(0, 0, offset);
        let acts = [store_byte(1, 0, 0x50), RET];
        for (form, thunk) in [
            ("jump", Some(vec![own])),
            (
                "jump with another argument",
                Some(vec![own, set_word(3, 0)]),
            ),
            ("in place", None),
        ] {
            let mut sample = Sample::new();
            let body = sample.function(|_| [&[skip_zero(2, 1), RET][..], &acts].concat());
            let notified = sample.function(|at| match thunk {
                Some(mut code) => {
                    code.push(jump(at + code.len() as u64 * 4, body));
                    code
                }
                None => [&[skip_zero(2, 1), RET, own][..], &acts].concat(),
            });
            let always = sample.function(|_| acts.to_vec());
            let never = sample.function(|_| vec![RET]);
            let base = sample.class("N3RBX8InstanceE", &[]);
            let listener = sample.class("N3RBX6Voxel212GridListenerE", &[]);
            let class = sample.class(
                "N3RBX19MegaClusterInstanceE",
                &[(base, 0), (listener, u64::from(offset))],
            );
            sample.table(class, 0, &[always]);
            let table = sample.table(class, u64::from(offset), &[never, always, notified]);
            let expected = Listener {
                table,
                offset: u64::from(offset),
                count: 3,
                slot: 16,
            };
            assert_eq!(
                terrain_listener(&sample.image()).unwrap(),
                expected,
                "{form}"
            );
        }
    }

    #[test]
    fn instances_are_written_by_the_function_that_takes_a_stream_and_ten_kept_values() {
        for (form, chunks, last, works) in [
            ("a place to a stream", 4, ZERO, true),
            ("with another argument", 4, 19, false),
            ("without the end", 3, ZERO, false),
        ] {
            let mut sample = Sample::new();
            let names = CHUNKS.map(|chunk| sample.text(chunk));
            let write = sample.stream_write();
            let writer = sample.function(|at| {
                let mut code = Vec::new();
                for name in &names[..chunks] {
                    code.extend(address(1, at + code.len() as u64 * 4, *name));
                    code.push(call(at + code.len() as u64 * 4, write));
                }
                code.push(RET);
                code
            });
            sample.function(|at| {
                let mut code = vec![sub(SP, SP, 48), mov(19, 0)];
                for (index, slot) in [(8, 0), (9, 8)] {
                    code.extend([load(9, 19, 8 + index * 8), store(9, SP, slot)]);
                }
                code.extend([store(ZERO, SP, 16), store(last, SP, 24)]);
                code.extend((0..8).map(|index| match index {
                    4 => 0xb940_2a64, // ldr w4, [x19, #40]
                    _ => load(index, 19, 8 + index * 8),
                }));
                code.push(call(at + code.len() as u64 * 4, writer));
                code.extend([add(SP, SP, 48), RET]);
                code
            });
            assert_eq!(
                stream_writer(&sample.image()).ok(),
                works.then_some(writer),
                "{form}"
            );
        }
    }

    #[test]
    fn a_place_is_listened_to_the_way_its_history_does_while_it_is_enabled() {
        const PLACE: u32 = 0x108;
        const SIGNAL: u32 = 0x700;
        const KEPT: u32 = 0x158;
        for (form, listens, ends, shares, works) in [
            ("as Studio does", 19, true, true, true),
            ("for another object", 9, true, true, false),
            ("without ending the old connection", 19, false, true, false),
            ("with an instance it does not share", 19, true, false, false),
        ] {
            let mut sample = Sample::new();
            let nothing = sample.function(|_| vec![RET]);
            let new = nothing - 0x100;
            let disconnect = sample.function(|_| vec![RET]);
            let append = sample.function(|_| vec![RET]);
            let invoke_listener = sample.function(|_| {
                let mut code = vec![sub(SP, SP, 48)];
                code.extend([
                    load(9, 1, 0),
                    store(9, SP, 8),
                    load(9, 1, 8),
                    store(9, SP, 16),
                ]);
                code.extend([load(8, 0, 0x28), load(0, 0, 0x38)]);
                code.extend([
                    if shares { add(1, SP, 8) } else { mov(1, 2) },
                    call_register(8),
                ]);
                code.extend([add(SP, SP, 48), RET]);
                code
            });
            let connect = sample.function(|at| {
                let mut code = vec![mov(19, 0), mov(20, 1), mov(21, 8), set_word(0, 0x40)];
                code.push(call(at + 16, new));
                code.extend(address(9, at + 20, invoke_listener));
                code.push(store(9, 0, 8));
                for word in [0, 8, 16] {
                    code.extend([load(9, 20, word), store(9, 0, 0x28 + word)]);
                }
                code.extend([mov(1, 0), load(0, 19, 0), mov(8, 21)]);
                code.extend([call(at + code.len() as u64 * 4, append), RET]);
                code
            });
            let assign = sample.function(|at| {
                let ended = if ends { disconnect } else { nothing };
                let mut code = vec![mov(19, 0), mov(20, 1), call(at + 8, ended)];
                code.extend([load(9, 20, 0), store(9, 19, 0), RET]);
                code
            });
            let listener = sample.function(|_| vec![RET]);
            let attach = sample.function(|at| {
                let mut code = vec![sub(SP, SP, 64), mov(19, 0)];
                code.extend(address(10, at + 8, listener));
                code.extend([
                    store(10, SP, 8),
                    store(ZERO, SP, 16),
                    store(listens, SP, 24),
                ]);
                code.extend([
                    load(0, 19, PLACE),
                    add(0, 0, SIGNAL),
                    add(1, SP, 8),
                    add(8, SP, 40),
                ]);
                code.push(call(at + code.len() as u64 * 4, connect));
                code.extend([add(0, 19, KEPT), add(1, SP, 40)]);
                code.push(call(at + code.len() as u64 * 4, assign));
                code.extend([add(SP, SP, 64), RET]);
                code
            });
            let detach = sample.function(|at| vec![add(0, 0, KEPT), jump(at + 4, disconnect)]);
            let enable = sample
                .function(|at| vec![skip_zero(1, 1), jump(at + 4, attach), jump(at + 8, detach)]);
            let method = sample.function(invoke);
            let history = constructor(
                &mut sample,
                "13BoundFuncDescINS_20ChangeHistoryServiceEFvbELb0ENSt3__112basic_stringIcNS4_11char_traitsIcEENS4_9allocatorIcEEEELi1EEE",
                method,
            );
            register(&mut sample, &[("SetEnabled", enable, history)]);
            let expected = Observation {
                place: u64::from(PLACE),
                signal: u64::from(SIGNAL),
                connect,
                assign,
                functions: vec![connect, assign, disconnect, invoke_listener],
            };
            assert_eq!(
                observation(&Build::new(sample.image())).ok(),
                works.then_some(expected),
                "{form}"
            );
        }
    }

    #[test]
    fn an_object_value_fires_its_event_with_the_shared_instance_it_was_given() {
        let changed = "9EventDescINS_11ObjectValueEFvNSt3__110shared_ptrINS_8InstanceEEEEN3rbx6signalIS7_EEMS2_SA_EE";
        for (form, kind, values, works) in [
            ("of the value", changed.to_owned(), 2, true),
            ("of something else", changed.to_owned(), 3, false),
            (
                "of another class",
                changed.replace("11ObjectValue", "11StringValue"),
                2,
                false,
            ),
        ] {
            let mut sample = Sample::new();
            let fire = sample.function(|_| vec![RET]);
            let method = sample.function(|at| {
                let mut code = vec![sub(SP, SP, 32), load(9, values, 0)];
                code.extend([load(10, 9, 16), store(10, SP, 8)]);
                code.extend([load(10, 9, 24), store(10, SP, 16)]);
                code.extend([add(0, 1, 0xd0), add(1, SP, 8), call(at + 32, fire)]);
                code.extend([add(SP, SP, 32), RET]);
                code
            });
            let event = constructor(&mut sample, &kind, method);
            register(&mut sample, &[("Changed", fire, event)]);
            let build = Build::new(sample.image());
            let member = (build.image.members(&[("RBX::ObjectValue", "Changed")])).remove(0);
            let found = member.and_then(|member| relay(&build.image, &member));
            let expected = Relay {
                offset: 0xd0,
                fire,
                method,
            };
            assert_eq!(found.ok(), works.then_some(expected), "{form}");
        }
    }

    #[test]
    fn a_place_is_saved_by_the_outermost_function_that_hands_its_state_on() {
        for (form, first, works) in [
            ("arguments in order", 20, true),
            ("another file", 21, false),
        ] {
            let mut sample = Sample::new();
            let new = sample.function(|_| vec![RET]) - 0x100;
            let construct = new + 0x100;
            let class = sample.class(
                "NSt3__120__shared_ptr_emplaceI21StudioLocalSaveHelperNS_9allocatorIS1_EEEE",
                &[],
            );
            let table = sample.table(class, 0, &[construct]);
            let factory = sample.function(|at| {
                let mut code = vec![mov(19, 8), mov(20, 1), mov(21, 2), mov(22, 3)];
                code.extend([set_word(0, 0x60), call(at + 20, new), mov(23, 0)]);
                code.extend(address(9, at + 28, table));
                code.extend([store(9, 0, 0), store(ZERO, 0, 8), store(ZERO, 0, 16)]);
                code.extend([
                    add(0, 0, 24),
                    mov(1, first),
                    load(2, 21, 0),
                    load_byte(3, 22, 0),
                ]);
                code.push(call(at + 64, construct));
                code.extend([add(9, 23, 24), store(9, 19, 0), store(23, 19, 8), RET]);
                code
            });
            let message = sample.text("serializeDataModel() took %.2f s");
            let logged = sample.function(|at| {
                let mut code = address(0, at, message).to_vec();
                code.extend([call(at + 8, construct), RET]);
                code
            });
            let execute = sample.function(|at| vec![mov(19, 0), call(at + 4, logged), RET]);
            sample.function(|at| vec![load(0, 1, 0), call(at + 4, execute), RET]);
            let right = Serializer { factory, execute };
            let expected = works.then_some(right);
            assert_eq!(serializer(&sample.image()).ok(), expected, "{form}");
            // Renium Studio has a call of its own there.
            let changed = sample.function(|_| vec![RET]);
            let there = sample.exchange(execute + 4, call(execute + 4, changed));
            let mut image = sample.image();
            assert_ne!(serializer(&image).ok(), Some(right), "{form}");
            let words = [&(execute + 4).to_le_bytes()[..], &there.to_le_bytes()].concat();
            let running = image.function(execute).unwrap().to_vec();
            image.put_back(&words).unwrap();
            assert_eq!(serializer(&image).ok(), expected, "{form}");
            assert_ne!(image.function(execute).unwrap(), running);
            assert_eq!(*image.running(execute).unwrap(), running);
        }
    }

    #[test]
    fn a_function_type_may_only_gain_the_error_it_raises() {
        let plain = "N3RBX10Reflection13BoundFuncDescINS_19MegaClusterInstanceEFvvELb0ELi0EEE";
        let finish = "N3RBX10Reflection13BoundFuncDescINS_20ChangeHistoryServiceEFvNSt3__112basic_stringIcNS3_11char_traitsIcEENS3_9allocatorIcEEEENS_5Enums24FinishRecordingOperationENS3_8optionalINS3_10shared_ptrIKNS0_10ValueTableEEEEEELb0";
        let text = "NSt3__112basic_stringIcNS3_11char_traitsIcEENS3_9allocatorIcEEEE";
        let yields = |rest: &str| format!("N3RBX10Reflection18BoundYieldFuncDescINS_{rest}EEE");
        let get = yields(&format!(
            "17HttpRbxApiServiceEF{text}S9_NS_18ThrottlingPriorityENS_15HttpRequestTypeEELb0ES9_Li3"
        ));
        let post = yields(&format!(
            "17HttpRbxApiServiceEF{text}S9_S9_NS_18ThrottlingPriorityENS_5Enums19HttpContentTypeEnum15HttpContentTypeENS_15HttpRequestTypeEELb0ES9_Li5"
        ));
        let upload = yields(&format!(
            "9DataModelEF{text}S9_S9_S9_NS_15HttpRequestTypeEELb1ES9_Li4"
        ));
        for (name, kind, same) in [
            ("Clear", plain.to_owned(), true),
            (
                "Clear",
                plain.replace(
                    "Li0",
                    "NSt3__112basic_stringIcNS4_11char_traitsIcEENS4_9allocatorIcEEEELi0",
                ),
                true,
            ),
            (
                "Clear",
                plain.replace("Li0", "NS_3Lua15StructuredErrorELi0"),
                true,
            ),
            ("Clear", plain.replace("Li0", "iLi0"), false),
            ("Clear", plain.replace("Li0", "Li1"), false),
            ("Clear", plain.replace("FvvE", "FvbE"), false),
            ("FinishRecording", format!("{finish}ELi3EEE"), true),
            ("FinishRecording", format!("{finish}ES9_Li3EEE"), true),
            ("GetAsyncFullUrl", get.clone(), true),
            ("PostAsyncFullUrl", post.clone(), true),
            ("HttpPostAsync", upload, true),
            ("GetAsyncFullUrl", post, false),
            ("PostAsyncFullUrl", get, false),
        ] {
            let expected = FUNCTIONS
                .iter()
                .find(|function| function.0 == name)
                .unwrap()
                .1;
            let kind = type_name(&kind).unwrap();
            assert_eq!(same_function(&kind, expected), same, "{kind}");
        }
    }
}
