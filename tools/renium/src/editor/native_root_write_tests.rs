use super::*;
use crate::settings::equivalence::SavedFieldDifference;
use crate::studio::bridge::routing_tests;
use serde_json::json;
use std::sync::{Arc, Mutex};
use tungstenite::{Message, WebSocket, protocol::Role};

/// A plugin that holds the fences, and an engine with a few properties.
struct Fixture {
    bridge: Option<BridgeServer>,
    requests: Arc<Mutex<Vec<Value>>>,
    plugin: Option<std::thread::JoinHandle<()>>,
    native: access::TestState,
}

impl Fixture {
    fn new(moved: Value, fields: &[(&str, &str)]) -> Self {
        Self::with_plugin(true, moved, fields)
    }

    /// Without `many_at_once` the plugin is that of Renium 0.7.6.
    fn with_plugin(many_at_once: bool, moved: Value, fields: &[(&str, &str)]) -> Self {
        let bridge = routing_tests::fixture();
        let mut info = routing_tests::edit_info("root-write-test", 20);
        info.many_at_once = many_at_once;
        let stream = routing_tests::connect(&bridge, 0, info);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::clone(&requests);
        let held = saved_terrain(&[7; 300]);
        let plugin = std::thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            while let Ok(message) = socket.read() {
                let Message::Text(text) = message else {
                    continue;
                };
                let mut request: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(request["method"], "getEditorTransactionState");
                let params = request["params"].take();
                let indices = params["nativeRootWrites"].as_array();
                let result = if params["captureTerrainPayload"] == true {
                    match many_at_once {
                        true => json!({"terrainPayloadHeld": true}),
                        false => json!({"terrainPayload": held}),
                    }
                } else if let Some(start) = params["terrainPayloadStart"].as_u64() {
                    let start = start as usize;
                    let last = held.len().min(start + 99);
                    json!({"start": start, "nextStart": last + 1, "total": held.len(), "chunk": held[start - 1..last]})
                } else if params.get("describeNativeRootWrites").is_some() {
                    json!({"nativeRootTargets": moved})
                } else if params.get("loadMeshes").is_some() {
                    json!({"failedMeshes": []})
                } else if params["cookNativeRootWrite"] == true {
                    json!({"cooked": true})
                } else if params["finishNativeRootWrite"] == true {
                    json!({"needsMeshCook": params["nativeRootWrite"] == 3})
                } else if params["finishNativeRootWrites"] == true {
                    json!({"needsMeshCook": if indices.unwrap().contains(&json!(3)) { json!([3]) } else { json!([]) }})
                } else {
                    json!({"nativeRootWrites": indices.map(Vec::len),
                        "nativeRootWrite": params["nativeRootWrite"],
                        "historyRecording": "test-recording", "terrainBaseline": "test-baseline"})
                };
                // The answer that a write of 9 began does not arrive.
                let lost = params["nativeRootWrites"] == json!([9]);
                let ok = !lost || params["finishNativeRootWrites"] == true;
                calls.lock().unwrap().push(params);
                let answer = json!({"id":request["id"],"ok":ok,"result":result,"error":"lost"});
                socket
                    .send(Message::Text(answer.to_string().into()))
                    .unwrap();
            }
        });
        let fields = fields
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()));
        let native = std::rc::Rc::new(std::cell::RefCell::new(access::TestAccess {
            fields: fields.collect(),
            ..Default::default()
        }));
        access::TEST_ACCESS.set(Some(native.clone()));
        Self {
            bridge: Some(bridge),
            requests,
            plugin: Some(plugin),
            native,
        }
    }

    fn apply(&self, writes: &[Value]) -> Result<NativeRootVerification> {
        let mut summary = Map::from_iter([("nativeRootWrites".into(), json!(writes))]);
        let bridge = self.bridge.as_ref().unwrap();
        super::apply(
            bridge,
            &mut summary,
            Some("transaction"),
            &EditorChangeSet::default(),
        )
    }

    /// The requests about the writes, as `begin`, `end` or `load` with the
    /// indices, and the changed ones or the fidelity after a `*`.
    fn fences(&self) -> Vec<String> {
        let requests = self.requests.lock().unwrap();
        let reads = [
            "captureTerrainPayload",
            "terrainPayloadStart",
            "describeNativeRootWrites",
        ];
        let writes = (requests.iter())
            .filter(|params| !reads.iter().any(|read| params.get(*read).is_some()));
        let named = writes.map(|params| {
            assert_eq!(params["transactionId"], "transaction");
            let one = &params["nativeRootWrite"];
            let writes = if one.is_null() {
                &params["nativeRootWrites"]
            } else {
                one
            };
            let ends = |name: &str| params[name] == true;
            if ends("finishNativeRootWrites") || ends("finishNativeRootWrite") {
                format!("end {writes}*{}", params["nativeRootChanged"])
            } else if let Some(meshes) = params["loadMeshes"].as_array() {
                let loads = (meshes.iter())
                    .map(|mesh| format!("load {}*{}", mesh["index"], mesh["fidelity"]));
                loads.collect::<Vec<_>>().join(" ")
            } else if params["cookNativeRootWrite"] == true {
                format!("cook {writes}")
            } else {
                format!("begin {writes}")
            }
        });
        named.collect()
    }
}

fn saved_terrain(voxels: &[u8]) -> String {
    let voxels = rbx_dom_weak::types::BinaryString::from(voxels);
    let terrain = rbx_dom_weak::InstanceBuilder::new("Terrain");
    let dom = rbx_dom_weak::WeakDom::new(terrain.with_property("SmoothGrid", voxels));
    let mut saved = Vec::new();
    rbx_binary::to_writer(&mut saved, &dom, &[dom.root_ref()]).unwrap();
    base64::encode(saved)
}

impl Drop for Fixture {
    fn drop(&mut self) {
        access::TEST_ACCESS.set(None);
        drop(self.bridge.take());
        self.plugin.take().unwrap().join().unwrap();
    }
}

fn write(index: usize, class: &str, name: &str, value: Value) -> Value {
    json!({"index":index,"className":class,"pathSegments":["Workspace","same"],"pathOrdinals":[1,index],"name":name,"value":value})
}

#[test]
fn one_fence_and_one_read_back_do_for_many_targets() -> Result<()> {
    let names = (1..=5001)
        .map(|index| format!("Workspace[1].same[{index}]:SourceAssetId"))
        .collect::<Vec<_>>();
    let held = names
        .iter()
        .map(|name| (name.as_str(), "-1"))
        .collect::<Vec<_>>();
    let fixture = Fixture::new(json!([]), &held);
    fixture
        .native
        .borrow_mut()
        .fields
        .insert(names[1].clone(), "7".into());
    let writes = (1..=5001)
        .map(|index| write(index, "Part", "SourceAssetId", json!(7)))
        .collect::<Vec<_>>();
    let verified = fixture.apply(&writes)?;
    assert_eq!(verified.completed_dispatches, 5001);
    let native = fixture.native.borrow();
    assert!(native.fields.values().all(|value| value == "7"));
    let sets = [(2000, 1999), (2000, 2000), (1000, 1000)];
    let reads = [(2000, 0), (2000, 0), (999, 0)];
    assert_eq!(
        native.tasks,
        [&sets[..], &reads, &[(1, 1), (1, 0)]].concat()
    );
    assert_eq!(native.recordings, ["test-recording"; 4]);
    // The third of them is a mesh to load, as far as this plugin knows.
    let fences = fixture.fences();
    assert_eq!(fences.len(), 5);
    assert_eq!(
        fences[2..],
        ["load 3*null", "begin [5001]", "end [5001]*[5001]"]
    );
    let requests = fixture.requests.lock().unwrap();
    let changed = requests[2]["nativeRootChanged"].as_array().unwrap();
    assert!(changed.len() == 4999 && !changed.contains(&json!(2)));
    Ok(())
}

#[test]
fn a_task_that_ends_early_leaves_the_rest_to_the_next() -> Result<()> {
    let fields = [
        ("Workspace[1].same[1]:SourceAssetId", "-1"),
        ("Workspace[1].same[2]:SourceAssetId", "-1"),
        ("Workspace[1].other[4]:SourceAssetId", "-1"),
    ];
    let moved = json!([{"index":3,"pathSegments":["Workspace","other"],"pathOrdinals":[1,4]}]);
    let fixture = Fixture::new(moved, &fields);
    fixture.native.borrow_mut().time = Some(2);
    fixture.apply(&[1, 2, 3].map(|index| write(index, "Model", "SourceAssetId", json!(7))))?;
    assert!(
        fixture
            .native
            .borrow()
            .fields
            .values()
            .all(|value| value == "7")
    );
    assert_eq!(
        fixture.fences(),
        ["begin [1,2,3]", "end [1,2,3]*[1,2,3]", "load 3*null"]
    );
    assert_eq!(
        fixture.native.borrow().tasks,
        [(3, 2), (1, 1), (3, 0), (1, 0)]
    );
    Ok(())
}

#[test]
fn a_mesh_is_loaded_before_its_other_fields_are_written() -> Result<()> {
    let fields = [
        ("Workspace[1].same[2]:CollisionFidelity", "Default"),
        ("Workspace[1].same[2]:MeshId", ""),
        ("Workspace[1].same[4]:InitialSize", "1, 2, 3"),
        ("Workspace[1].same[4]:MeshId", "rbxassetid://6"),
    ];
    let fixture = Fixture::new(json!([]), &fields);
    let settled = (
        "Workspace[1].same[2]:CollisionFidelity".into(),
        "Box".into(),
    );
    fixture.native.borrow_mut().settling = vec![(3, settled.0, settled.1)];
    let hull = json!({"_type":"EnumItem","enumType":"CollisionFidelity","name":"Box"});
    let size = json!({"_type":"Vector3","x":1.0,"y":2.0,"z":3.0});
    let mut writes = [
        write(2, "MeshPart", "CollisionFidelity", hull),
        write(2, "MeshPart", "MeshContent", json!("rbxassetid://5")),
        write(4, "MeshPart", "MeshSize", size),
        write(4, "MeshPart", "MeshContent", json!("rbxassetid://6")),
    ];
    writes[1]["index"] = json!(1);
    writes[3]["index"] = json!(5);
    fixture.apply(&writes)?;
    assert_eq!(
        fixture.fences(),
        [
            "begin [1,5]",
            "end [1,5]*[1]",
            "load 1*\"Box\"",
            "begin [2,4]",
            "end [2,4]*[2]"
        ]
    );
    // The setter of the fidelity ends on a later task: only reads wait for it.
    assert_eq!(
        fixture.native.borrow().tasks,
        [(2, 1), (1, 0), (2, 1), (1, 0)]
    );
    Ok(())
}

#[test]
fn the_plugin_of_an_older_renium_takes_one_write_at_a_time() -> Result<()> {
    let fields = [
        ("Workspace[1].same[2]:SourceAssetId", "-1"),
        ("Workspace[1].same[3]:MeshId", ""),
        ("Workspace[1].same[4]:SourceAssetId", "7"),
    ];
    let fixture = Fixture::with_plugin(false, json!([]), &fields);
    let grid = json!({"_type":"BinaryString","base64":"AA=="});
    fixture.apply(&[
        write(1, "Terrain", "SmoothGrid", json!({ "SmoothGrid": grid })),
        write(2, "Part", "SourceAssetId", json!(7)),
        write(3, "MeshPart", "MeshContent", json!("rbxassetid://5")),
        write(4, "Part", "SourceAssetId", json!(7)),
    ])?;
    assert_eq!(
        fixture.fences(),
        [
            "begin 3",
            "end 3*true",
            "cook 3",
            "begin 2",
            "end 2*true",
            "begin 4",
            "end 4*false",
            "begin 1",
            "end 1*true",
        ]
    );
    Ok(())
}

#[test]
fn saved_fields_are_set_at_once_and_each_says_what_came_of_it() -> Result<()> {
    let fixture = Fixture::new(
        json!([]),
        &[
            ("A[1]:StreamingMinRadius", "64"),
            ("B[1]:Technology", "ShadowMap"),
            ("D[1]:Level", "0.5"),
            ("E[1]:Refused", "true"),
        ],
    );
    fixture.native.borrow_mut().settling = vec![
        (2, "D[1]:Level".into(), "0.25".into()),
        (usize::MAX, "E[1]:Refused".into(), "false".into()),
    ];
    let field = |name: &str, property: &str, value| SavedFieldDifference {
        path_segments: vec![name.into()],
        path_ordinals: vec![1],
        class_name: "Folder".into(),
        property: property.into(),
        value,
        ambiguous: false,
    };
    let fields = [
        field("A", "StreamingMinRadius", json!(128)),
        field("A", "Tags", json!([1])),
        field("B", "Technology", json!("ShadowMap")),
        field("C", "Gone", json!("text")),
        field("D", "Level", json!(0.25)),
        field("E", "Refused", json!(false)),
    ];
    let began = std::time::Instant::now();
    let bridge = fixture.bridge.as_ref().unwrap();
    let runtime = "root-write-test";
    let written = write_saved_fields(bridge, runtime, &fields.each_ref())?;
    let said = written.iter().map(|result| match result {
        Ok(changed) => changed.to_string(),
        Err(error) => format!("{error:#}"),
    });
    assert_eq!(
        said.collect::<Vec<_>>(),
        [
            "true",
            "only text, numbers, booleans, vectors and enum values can be written natively",
            "false",
            "no such property",
            "true",
            "Studio took the write but holds true",
        ]
    );
    assert!(began.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(
        fixture.native.borrow().fields["A[1]:StreamingMinRadius"],
        "128"
    );
    assert_eq!(
        fixture.native.borrow().tasks[..4],
        [(5, 3), (3, 0), (2, 0), (1, 0)]
    );
    assert!(fixture.native.borrow().recordings.is_empty());
    assert!(fixture.fences().is_empty());
    Ok(())
}

#[test]
fn a_failed_write_ends_its_fence_with_nothing_done() {
    let fixture = Fixture::new(json!([]), &[("Workspace[1].same[1]:SourceAssetId", "-1")]);
    let writes = [1, 2].map(|index| write(index, "Part", "SourceAssetId", json!(7)));
    let error = format!("{:#}", fixture.apply(&writes).err().unwrap());
    assert!(
        error.contains("Could not write Part.SourceAssetId: no such property"),
        "{error}"
    );
    assert_eq!(fixture.fences(), ["begin [1,2]", "end []*[1,2]"]);
    let fixture = Fixture::new(json!([]), &[("Workspace[1].same[9]:SourceAssetId", "-1")]);
    let lost = fixture.apply(&[write(9, "Part", "SourceAssetId", json!(7))]);
    assert!(lost.is_err());
    assert_eq!(fixture.fences(), ["begin [9]", "end []*[9]"]);
}

#[test]
fn terrain_is_written_in_a_fence_of_its_own_after_the_rest() -> Result<()> {
    let fixture = Fixture::new(json!([]), &[("Workspace[1].same[2]:SourceAssetId", "-1")]);
    let mut terrain = write(1, "Terrain", "SmoothGrid", Value::Null);
    // Studio takes no empty cache beside voxels, so only these are written.
    terrain["value"] = json!({
        "SmoothGrid":{"_type":"BinaryString","base64":"AA=="},
        "PhysicsGrid":{"_type":"BinaryString","base64":""},
    });
    let written = fixture.apply(&[terrain, write(2, "Part", "SourceAssetId", json!(7))])?;
    let before = written.before_terrain_grids.unwrap();
    assert_eq!(before["SmoothGrid"]["base64"], base64::encode([7; 300]));
    assert_eq!(fixture.native.borrow().writes, 1);
    assert_eq!(
        fixture.fences(),
        ["begin [2]", "end [2]*[2]", "begin [1]", "end [1]*[1]"]
    );
    let requests = fixture.requests.lock().unwrap();
    assert_eq!(requests[0]["captureTerrainPayload"], true);
    assert!(requests[2]["terrainPayloadStart"].is_u64());
    let last = requests.last().unwrap();
    assert_eq!(last["nativeTerrainBaseline"], "test-baseline");
    Ok(())
}
