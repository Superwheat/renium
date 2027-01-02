use super::*;

pub(crate) fn fixture() -> BridgeServer {
    BridgeServer {
        verified_full_pushes: Default::default(),
        captured_identities: Default::default(),
        live_attribute_relays: Mutex::new(HashMap::new()),
        channels: (0..2)
            .map(|port| {
                Arc::new(BridgeChannel {
                    port,
                    sockets: Mutex::new(HashMap::new()),
                    snapshots: Mutex::new(HashMap::new()),
                })
            })
            .collect(),
        listening: Vec::new(),
        alive: Arc::new(AtomicBool::new(true)),
        next_id: Arc::new(std::sync::atomic::AtomicU64::new(1)),
        preferred_index: Default::default(),
        runtime_gates: Mutex::new(HashMap::new()),
        runtime_claims: Mutex::new(HashMap::new()),
        active_request_leases: Mutex::new(HashMap::new()),
        runtime_pins: Mutex::new(HashMap::new()),
        routing: Default::default(),
        kept_devices: Default::default(),
        device_reconciled_runtimes: Default::default(),
        performance_manager: None,
        team_create: Mutex::new(HashMap::new()),
        projects: Mutex::new(HashMap::new()),
        published_versions: Mutex::new(HashMap::new()),
        server_chunks: Mutex::default(),
        silent_since: Mutex::new(HashMap::new()),
        edited_since: Mutex::new(HashMap::new()),
    }
}

#[cfg(windows)]
#[test]
fn renium_changes_are_marked_except_overrides_that_new_test_windows_read() {
    let marked = |role: &str, method: &str, action: &str| {
        changes_unsaved_setting(role, method, &json!({ "action": action }))
    };
    assert!(marked(BRIDGE_ROLE_EDIT, "deviceSimulator", "set"));
    assert!(!marked(
        BRIDGE_ROLE_EDIT,
        "deviceSimulator",
        "capture-status"
    ));
    for method in ["renderQuality", "networkSimulation"] {
        assert!(marked(BRIDGE_ROLE_PLAY_CLIENT, method, "set"));
        assert!(!marked(BRIDGE_ROLE_PLAY_CLIENT, method, "show"));
        assert!(!marked(BRIDGE_ROLE_EDIT, method, "set"));
    }
}

#[test]
fn committed_continuation_survives_client_disconnect_and_keeps_its_gate() {
    let bridge = fixture();
    let client = Arc::new(BridgeRequestLease::new("import-client".into()));
    let project = || bridge.try_acquire_edit_gate(None, "project", "push");
    let gate = project().unwrap();
    let request = bridge.activate_request_lease(Arc::clone(&client)).unwrap();
    bridge.continue_request_lease().unwrap();
    let continuation = bridge.active_request_lease().unwrap();
    assert!(!Arc::ptr_eq(&client, &continuation));
    assert!(!client.cancel());
    assert!(continuation.ensure_active().is_ok());
    assert!(project().is_none());
    drop(request);
    assert!(bridge.active_request_lease().is_none());
    drop(gate);
    assert!(project().is_some());
}

#[test]
fn cancellation_before_the_continuation_handoff_fails_closed() {
    let bridge = fixture();
    let client = Arc::new(BridgeRequestLease::new("cancelled-import".into()));
    let _request = bridge.activate_request_lease(Arc::clone(&client)).unwrap();
    assert!(client.cancel());
    assert!(bridge.continue_request_lease().is_err());
    assert!(Arc::ptr_eq(
        &client,
        &bridge.active_request_lease().unwrap()
    ));
}

#[test]
fn cancelled_settlement_read_does_not_wait_for_a_hung_studio() {
    let bridge = Arc::new(fixture());
    let stream = connect(&bridge, 0, edit_info("hung-settlement", 20));
    let (started, request_seen) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let peer = thread::spawn(move || {
        let mut socket =
            WebSocket::from_raw_socket(stream, tungstenite::protocol::Role::Client, None);
        socket.read().unwrap();
        started.send(()).unwrap();
        released.recv().unwrap(); // Never answer the read or cancellation.
    });
    let (lease_sender, leases) = std::sync::mpsc::channel();
    let (done, results) = std::sync::mpsc::channel();
    let worker_bridge = Arc::clone(&bridge);
    let worker = thread::spawn(move || {
        let client = Arc::new(BridgeRequestLease::new("hung-client".into()));
        let _active = worker_bridge.activate_request_lease(client).unwrap();
        worker_bridge.continue_request_lease().unwrap();
        lease_sender
            .send(worker_bridge.active_request_lease().unwrap())
            .unwrap();
        let result = worker_bridge.call_for_runtime_with_timeout(
            "getStudioChangeState",
            json!({"start":false}),
            BridgeTarget::Edit,
            "hung-settlement",
            Some(Duration::from_secs(5)),
        );
        done.send(result.map_err(|error| error.to_string()))
            .unwrap();
    });
    let lease = leases.recv().unwrap();
    request_seen.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(lease.cancel());
    let response = results.recv_timeout(Duration::from_secs(1));
    release.send(()).unwrap();
    peer.join().unwrap();
    worker.join().unwrap();
    let error = response
        .expect("settlement still waits for an unresponsive Studio")
        .unwrap_err();
    assert!(error.contains("settlement was cancelled"), "{error}");
}

#[test]
fn a_push_that_studio_keeps_is_carried_to_its_end() {
    let commit = ("commitEditorTransaction", json!({"transactionId": "t"}));
    // A request is as large as what it says.
    let large = "x".repeat(40 << 20);
    let bulk = json!({"commit": {}, "data": large});
    let bulk = ("applyEditorBulkProperties", bulk);
    let prepare = ("commitEditorTransaction", json!({"prepareOnly": true}));
    for ((method, params), kept) in [(commit, true), (bulk, true), (prepare, false)] {
        let bridge = fixture();
        let stream = connect(&bridge, 0, edit_info("kept-push", 20));
        let client = tungstenite::protocol::Role::Client;
        let sizes = tungstenite::protocol::WebSocketConfig::default().max_frame_size(None);
        let _answers = respond(
            WebSocket::from_raw_socket(stream, client, Some(sizes)),
            json!({"ok": true}),
        );
        let client = Arc::new(BridgeRequestLease::new("left-client".into()));
        let _request = bridge.activate_request_lease(Arc::clone(&client)).unwrap();
        let call = |method: &str, params: Value| {
            let (target, wait) = (BridgeTarget::Edit, Some(Duration::from_secs(60)));
            bridge.call_for_runtime_with_timeout(method, params, target, "kept-push", wait)
        };
        call(method, params).unwrap();
        assert_eq!(client.cancel(), !kept);
        assert_eq!(call("getStudioChangeState", json!({})).is_ok(), kept);
        assert_eq!(bridge.continue_request_lease().is_ok(), kept);
    }
}

#[test]
fn a_cancelled_push_still_tells_studio_how_its_native_write_ended() {
    let bridge = fixture();
    let stream = connect(&bridge, 0, edit_info("native-write", 20));
    let peer = thread::spawn(move || {
        let mut socket =
            WebSocket::from_raw_socket(stream, tungstenite::protocol::Role::Client, None);
        let mut requests = Vec::new();
        while requests.len() < 3 {
            let message = socket.read().unwrap();
            let request: Value = serde_json::from_slice(&message.into_data()).unwrap();
            let answer = json!({"id": request["id"], "ok": true, "result": {"ok": true}});
            socket.send(Message::text(answer.to_string())).unwrap();
            requests.push(request);
        }
        requests
    });
    let client = Arc::new(BridgeRequestLease::new("ended-push".into()));
    let _request = bridge.activate_request_lease(Arc::clone(&client)).unwrap();
    let call = |method: &str, params: Value| {
        let (target, wait) = (BridgeTarget::Edit, Some(Duration::from_secs(5)));
        bridge.call_for_runtime_with_timeout(method, params, target, "native-write", wait)
    };
    let invoke = json!({"nativePhase": "invoke"});
    call("finishEditorBinaryImport", invoke.clone()).unwrap();
    client.cancel();
    call("finishEditorBinaryImport", invoke).unwrap_err();
    call("appendEditorBinaryImport", json!({"index": 1})).unwrap_err();
    call("appendEditorBinaryImport", json!({"nativeReceipt": true})).unwrap();
    let end = json!({"nativePhase": "complete"});
    call("finishEditorBinaryImport", end).unwrap();
    let requests = peer.join().unwrap();
    let leases = requests.iter().map(|request| request["lease_id"].as_str());
    assert_eq!(leases.collect::<Vec<_>>(), [Some("ended-push"), None, None]);
}

#[test]
fn a_studio_that_answers_nothing_is_named_until_it_answers() {
    let bridge = fixture();
    let (pid, silent) = (std::process::id(), "silent");
    let mut peer = connect(&bridge, 0, edit_info(silent, 21));
    let ask = || {
        let wait = Some(Duration::from_millis(600));
        let target = BridgeTarget::Edit;
        bridge.call_for_runtime_with_timeout("getStudioState", json!({}), target, silent, wait)
    };
    let told = |error: anyhow::Error, said: &str| {
        assert!(is_response_timeout(&error), "{error:#}");
        let told = error.to_string();
        let who = format!("Studio (pid {pid}) has not answered for ");
        assert!(told.starts_with(&who), "{told}");
        assert!(told.contains(said), "{told}");
    };
    told(ask().unwrap_err(), " s. It is busy");
    told(ask().unwrap_err(), " s. It is busy");
    let silence = bridge.check_answers(silent).unwrap_err();
    told(silence, "may still run. `rbx status -w 60` waits until");
    *bridge.silent_since.lock().unwrap().get_mut(silent).unwrap() -= Duration::from_secs(30);
    let asked = Instant::now();
    let target = BridgeTarget::Edit;
    let long = bridge.call_for_runtime_with_timeout("getTree", json!({}), target, silent, None);
    told(long.unwrap_err(), "may still run. ");
    assert!(asked.elapsed() < Duration::from_secs(10));
    let gate = bridge.try_acquire_runtime_gate(silent, "luau");
    assert_eq!(bridge.busy_with(silent).unwrap(), "`l` has run for 0 s");
    bridge.check_answers(silent).unwrap();
    drop(gate);
    peer.set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    while std::io::Read::read(&mut peer, &mut [0; 1024]).is_ok_and(|read| read > 0) {}
    peer.set_read_timeout(None).unwrap();
    let client = tungstenite::protocol::Role::Client;
    let _answers = respond(WebSocket::from_raw_socket(peer, client, None), json!({}));
    ask().unwrap();
    assert!(bridge.silent_since.lock().unwrap().is_empty());

    let killed = "killed";
    let mut ended = crate::system::tools::hidden_command(std::env::current_exe().unwrap())
        .arg("--help")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    ended.wait().unwrap();
    (bridge.routing.lock().unwrap().studios).insert(killed.into(), ended.id());
    let asked = Instant::now();
    for _ in 0..2 {
        let error = bridge
            .call_for_runtime_with_timeout(
                "getStudioState",
                json!({}),
                BridgeTarget::Edit,
                killed,
                None,
            )
            .unwrap_err();
        assert!(error.to_string().contains("`rbx ro`"), "{error:#}");
    }
    assert!(asked.elapsed() < Duration::from_secs(5));
    let mut listed = bridge.list_bridge_clients().into_iter();
    assert!(listed.all(|client| client["runtimeId"] != killed));

    // Wine keeps the connection of a killed Studio open.
    let left_open = "left open";
    let _peers = [0, 1].map(|channel| {
        let peer = connect(&bridge, channel, edit_info(left_open, 22));
        for connection in (bridge.channels[channel].sockets.lock().unwrap()).values_mut() {
            let mut socket = connection.io.lock().unwrap();
            if socket.bridge_info.runtime_id == left_open {
                socket.studio_pid = Some(ended.id());
                connection.studio_pid = socket.studio_pid;
            }
        }
        peer
    });
    // A request that still reads from it holds it.
    let held = (bridge.channels[0].sockets.lock().unwrap().values())
        .map(|connection| Arc::clone(&connection.io))
        .collect::<Vec<_>>();
    let held = held.iter().map(|io| io.lock().unwrap()).collect::<Vec<_>>();
    let mut listed = bridge.list_bridge_clients().into_iter();
    assert!(listed.all(|client| client["runtimeId"] != left_open));
    drop(held);
    (bridge.routing.lock().unwrap().studios).insert(left_open.into(), ended.id());
    let asked = Instant::now();
    let long = bridge.call_for_runtime_with_timeout("getTree", json!({}), target, left_open, None);
    let told = long.unwrap_err().to_string();
    assert!(told.contains("`rbx ro`"), "{told}");
    assert!(asked.elapsed() < Duration::from_secs(5));
    let project = std::path::PathBuf::from("game");
    let _selected =
        crate::app::context::select_automation_for_thread(Some(killed.into()), project, None);
    for told in [
        bridge.call("getStudioState", json!({})).unwrap_err(),
        bridge
            .wait_for_all_target(1.0, BridgeTarget::Edit)
            .unwrap_err(),
    ] {
        assert!(told.to_string().contains("`rbx ro`"), "{told:#}");
    }
    #[cfg(unix)]
    {
        let mut suspended = std::process::Command::new("sleep")
            .arg("9")
            .spawn()
            .unwrap();
        let pid = suspended.id();
        // SAFETY: the signal goes to the process started above.
        unsafe { libc::kill(pid as i32, libc::SIGSTOP) };
        while !crate::daemon::is_suspended(pid) {
            std::thread::yield_now();
        }
        let told = silent_text(BRIDGE_ROLE_EDIT, Some(pid), Duration::from_secs(1));
        assert!(told.contains(&format!("`kill -CONT {pid}`")), "{told}");
        suspended.kill().unwrap();
        suspended.wait().unwrap();
    }
    let client = silent_text(BRIDGE_ROLE_PLAY_CLIENT, None, Duration::from_secs(9));
    assert!(client.starts_with("The Play client has not answered for 9 s. "));
    assert!(client.contains("`rbx play -r`"), "{client}");
}

// Only loopback sockets. No daemon, native watchers, Studio, or game mutations.
pub(crate) fn connect(
    bridge: &BridgeServer,
    channel_index: usize,
    info: BridgeInfoPayload,
) -> TcpStream {
    connect_from(std::process::id(), bridge, channel_index, info)
}

pub(crate) fn connect_from(
    studio: u32,
    bridge: &BridgeServer,
    channel_index: usize,
    info: BridgeInfoPayload,
) -> TcpStream {
    let (peer, stream) = crate::tests::support::tcp_pair();
    let address = peer.local_addr().unwrap();
    let channel = &bridge.channels[channel_index];
    let mut sockets = channel.sockets.lock().unwrap();
    let key = BridgeServer::bridge_socket_key(&sockets, &info.bridge_role, &address.to_string());
    sockets.insert(
        key,
        BridgeConnection::new(BridgeSocket {
            port: channel.port,
            peer: address.to_string(),
            studio_pid: Some(studio),
            role: info.bridge_role.clone(),
            last_focused_at: Instant::now(),
            bridge_info: info,
            request_session_id: "routing-test".into(),
            pending_player_identity: None,
            emptied: false,
            news: Vec::new(),
            active_request_lease: None,
            cancel_request_id: None,
            socket: WebSocket::from_raw_socket(
                stream.into(),
                tungstenite::protocol::Role::Server,
                None,
            ),
        }),
    );
    BridgeServer::refresh_channel_snapshots(channel, &sockets);
    peer
}

fn listening_fixture() -> BridgeServer {
    listening_fixture_with_preparation(None)
}

fn listening_fixture_with_preparation(
    native_preparation: Option<Arc<NativeConnectionPreparation>>,
) -> BridgeServer {
    let mut bridge = fixture();
    let mut listeners = Vec::new();
    bridge.channels = (0..2)
        .map(|_| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            bridge.listening.push(listener.local_addr().unwrap());
            let channel = Arc::new(BridgeChannel {
                port: listener.local_addr().unwrap().port(),
                sockets: Mutex::new(HashMap::new()),
                snapshots: Mutex::new(HashMap::new()),
            });
            listeners.push(listener);
            channel
        })
        .collect();
    let state = BridgeAcceptState {
        alive: Arc::clone(&bridge.alive),
        request_session_id: "routing-test".into(),
        next_id: Arc::clone(&bridge.next_id),
        routing: Arc::clone(&bridge.routing),
        kept_devices: Default::default(),
        device_reconciled_runtimes: Default::default(),
        all_channels: Arc::new(Mutex::new(bridge.channels.clone())),
        expected_channels: 2,
        reconcile_device_on_connect: false,
        performance_manager: None,
        update_checked_runtimes: Default::default(),
        check_updates_on_connect: false,
        native_preparation,
        launched: Default::default(),
    };
    for (channel, listener) in bridge.channels.iter().zip(listeners) {
        BridgeServer::spawn_accept_loop(
            "127.0.0.1".into(),
            channel.port,
            listener,
            Arc::clone(channel),
            state.clone(),
        );
    }
    bridge
}

fn handshake(
    bridge: &BridgeServer,
    channel: usize,
    info: &BridgeInfoPayload,
) -> Option<WebSocket<TcpStream>> {
    let address = format!("127.0.0.1:{}", bridge.channels[channel].port);
    // A loaded machine (another test binary or a release build on the same
    // runner) can reset the socket during the WebSocket upgrade or before the
    // first frame; that is noise from the host, not from the bridge, so the
    // opening handshake is retried a few times before the test gives up.
    let (mut peer, request) = connect_until_registered(&address);
    peer.send(Message::Text(
        json!({"id": request["id"], "ok": true, "result": {
            "runtimeId": info.runtime_id, "bridgeRole": info.bridge_role,
            "launchNonce": info.launch_nonce, "launchEditRuntimeId": info.launch_edit_runtime_id,
            "playerName": info.player_name, "playerUserId": info.player_user_id,
            "gameId": info.game_id, "placeId": info.place_id, "placeName": info.place_name,
            "protocolVersion": "compact-v5", "codecVersion": "compact-v5-schema-9",
            "registrationAck": true
        }})
        .to_string()
        .into(),
    ))
    .unwrap();
    let ack = peer.read().ok()?;
    let ack: Value = serde_json::from_str(&ack.into_text().ok()?).ok()?;
    assert_eq!(ack["method"], "bridgeRegistered");
    // Only the handshake is bounded: on a loaded machine the next request can
    // take longer than its ten seconds.
    peer.get_ref().set_read_timeout(None).unwrap();
    Some(peer)
}

/// The window of `runtime` belongs to the process `pid` from now on.
pub(crate) fn runs_in(bridge: &BridgeServer, channel: usize, runtime: &str, pid: u32) {
    let channel = &bridge.channels[channel];
    let mut sockets = channel.sockets.lock().unwrap();
    for connection in sockets.values_mut() {
        if connection.bridge_info.runtime_id == runtime {
            connection.studio_pid = Some(pid);
        }
    }
    BridgeServer::refresh_channel_snapshots(channel, &sockets);
    let mut routing = bridge.routing.lock().unwrap();
    routing.studios.insert(runtime.to_string(), pid);
}

fn connect_until_registered(address: &str) -> (WebSocket<TcpStream>, Value) {
    let mut last_error = String::new();
    for attempt in 0..8 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(150 * attempt));
        }
        let stream = match TcpStream::connect(address) {
            Ok(stream) => stream,
            Err(error) => {
                last_error = format!("connect: {error}");
                continue;
            }
        };
        stream.set_nodelay(true).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut peer = match tungstenite::client(format!("ws://{address}"), stream) {
            Ok((peer, _)) => peer,
            Err(error) => {
                last_error = format!("upgrade: {error}");
                continue;
            }
        };
        match peer.read() {
            Ok(message) => {
                let request: Value = serde_json::from_str(&message.into_text().unwrap()).unwrap();
                return (peer, request);
            }
            Err(error) => {
                last_error = format!("first frame: {error}");
            }
        }
    }
    panic!("the test peer could not open a bridge channel on {address}: {last_error}");
}

pub(crate) fn respond(mut peer: WebSocket<TcpStream>, result: Value) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        while let Ok(message) = peer.read() {
            if let Message::Text(text) = message {
                let request: Value = serde_json::from_str(&text).unwrap();
                let result = json!({"id": request["id"], "ok": true, "result": result});
                if peer.send(Message::Text(result.to_string().into())).is_err() {
                    break;
                }
            }
        }
    })
}

pub(crate) fn edit_info(runtime: &str, place: i64) -> BridgeInfoPayload {
    BridgeInfoPayload {
        runtime_id: runtime.into(),
        bridge_role: BRIDGE_ROLE_EDIT.into(),
        game_id: Some(10),
        place_id: Some(place),
        place_name: format!("place-{place}"),
        protocol_version: "compact-v5".into(),
        codec_version: "compact-v5-schema-9".into(),
        many_at_once: true,
        ..Default::default()
    }
}

#[test]
fn what_one_connection_of_a_studio_leaves_out_another_one_tells() {
    let whole = || play_info("player", "edit", BRIDGE_ROLE_PLAY_CLIENT, "Ann", 20);
    let scant = || BridgeInfoPayload {
        runtime_id: "player".into(),
        bridge_role: BRIDGE_ROLE_PLAY_CLIENT.into(),
        ..Default::default()
    };
    let other = || BridgeInfoPayload {
        launch_nonce: "launch-other".into(),
        player_name: "Ben".into(),
        ..scant()
    };
    for (first, second) in [(scant(), whole()), (whole(), scant()), (whole(), other())] {
        let bridge = fixture();
        let _studio = [(0, first), (1, second)].map(|(port, info)| connect(&bridge, port, info));
        let clients = bridge.list_bridge_clients();
        assert_eq!(clients.len(), 1, "{clients:?}");
        let client = &clients[0];
        for (told, value) in [
            ("launchNonce", json!("launch-edit")),
            ("playerName", json!("Ann")),
            ("placeId", json!(20)),
            ("gameId", json!(10)),
            ("placeName", json!("place-20")),
            ("ports", json!([0, 1])),
        ] {
            assert_eq!(client[told], value, "{told}: {client}");
        }
    }
    // Two that do not name themselves are one only in the same role.
    let bridge = fixture();
    let _studio = [BRIDGE_ROLE_EDIT, BRIDGE_ROLE_PLAY_SERVER].map(|role| {
        let mut info = edit_info("", 20);
        info.bridge_role = role.into();
        connect(&bridge, 0, info)
    });
    assert_eq!(bridge.list_bridge_clients().len(), 2);
}

#[test]
fn what_goes_to_either_window_goes_to_the_server_once_a_test_runs() {
    let bridge = fixture();
    let main = || {
        let pin = bridge.runtime_pin_for_selector(BridgeTarget::Main, None);
        pin.unwrap().runtime_id
    };
    let _edit = connect(&bridge, 0, edit_info("edit", 20));
    assert_eq!([main(), main()], ["edit", "edit"]);
    let server = play_info("server", "edit", BRIDGE_ROLE_PLAY_SERVER, "", 20);
    let _server = connect(&bridge, 1, server);
    assert_eq!(main(), "server");
}

#[test]
fn a_cancelled_request_is_ended_in_studio_too() {
    for answered_first in [false, true] {
        let bridge = fixture();
        let stream = connect(&bridge, 0, edit_info("busy", 20));
        let client = Arc::new(BridgeRequestLease::new("ended-read".into()));
        let cancelled = Arc::clone(&client);
        let ended = Arc::new(AtomicBool::new(false));
        let ends = Arc::clone(&ended);
        let studio = thread::spawn(move || {
            let mut socket =
                WebSocket::from_raw_socket(stream, tungstenite::protocol::Role::Client, None);
            let mut asked = Vec::<Value>::new();
            for _ in 0..2 {
                let message = socket.read().unwrap();
                asked.push(serde_json::from_slice(&message.into_data()).unwrap());
                cancelled.cancel();
            }
            let end = asked[1].clone();
            if !answered_first {
                asked.reverse();
            }
            for request in &asked {
                thread::sleep(Duration::from_millis(50));
                ends.fetch_or(*request == end, Ordering::SeqCst);
                let answer = json!({ "id": request["id"], "ok": true, "result": {} });
                socket.send(Message::text(answer.to_string())).unwrap();
            }
            end
        });
        let _request = bridge.activate_request_lease(client).unwrap();
        let wait = Some(Duration::from_secs(5));
        let read = ("getStudioChangeState", json!({ "start": false }));
        let answer =
            bridge.call_for_runtime_with_timeout(read.0, read.1, BridgeTarget::Edit, "busy", wait);
        assert!(ended.load(Ordering::SeqCst), "Studio still works on it");
        assert_eq!(answer.map_err(|error| error.to_string()), Ok(json!({})));
        let end = studio.join().unwrap();
        assert_eq!(end["method"], "cancelRequestLease");
        assert_eq!(end["params"]["leaseId"], "ended-read");
    }
}

#[test]
fn a_message_that_answers_nothing_is_passed_over() {
    let bridge = fixture();
    let stream = connect(&bridge, 0, edit_info("chatty", 20));
    let studio = thread::spawn(move || {
        let mut socket =
            WebSocket::from_raw_socket(stream, tungstenite::protocol::Role::Client, None);
        let request = socket.read().unwrap().into_data();
        let request: Value = serde_json::from_slice(&request).unwrap();
        for answer in [
            json!({ "told": "nothing" }),
            json!({ "id": request["id"], "ok": true, "result": { "read": 1 } }),
        ] {
            socket.send(Message::text(answer.to_string())).unwrap();
        }
        socket
    });
    let wait = Some(Duration::from_secs(5));
    let read = ("getStudioChangeState", json!({ "start": false }));
    let answer =
        bridge.call_for_runtime_with_timeout(read.0, read.1, BridgeTarget::Edit, "chatty", wait);
    assert_eq!(
        answer.map_err(|error| error.to_string()),
        Ok(json!({ "read": 1 }))
    );
    studio.join().unwrap();
}

#[test]
fn a_watched_connection_stands_until_either_side_closes_it() {
    let bridge = fixture();
    let studios = ["one", "two"].map(|runtime| connect(&bridge, 0, edit_info(runtime, 1)));
    let watched = ["one", "two"].map(|runtime| {
        let sockets = bridge.channels[0].sockets.lock().unwrap();
        let mut connections = sockets.values();
        let of_it = connections.find(|held| held.bridge_info.runtime_id == runtime);
        of_it.unwrap().watched()
    });
    let stand = || watched.each_ref().map(|stands| stands());
    assert_eq!(stand(), [true, true]);
    let [_open, closed] = studios;
    drop(closed);
    let deadline = Instant::now() + Duration::from_secs(5);
    while stand()[1] {
        assert!(Instant::now() < deadline, "the closed Studio stands");
        thread::yield_now();
    }
    assert_eq!(stand(), [true, false]);
    // Whoever watches does not keep it open.
    drop(bridge);
    assert_eq!(stand(), [false, false]);
}

#[test]
fn a_look_at_the_studios_sends_them_nothing_and_finds_a_closed_one() {
    let bridge = fixture();
    let studios = ["one", "two"].map(|runtime| connect(&bridge, 0, edit_info(runtime, 1)));
    assert_eq!(bridge.list_bridge_clients().len(), 2);
    assert!((bridge.cached_bridge_info_for_runtime(BridgeTarget::Edit, "one")).is_ok());
    let [quiet, closed] = studios;
    quiet.set_nonblocking(true).unwrap();
    let error = quiet.peek(&mut [0; 1]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    drop(closed);
    let deadline = Instant::now() + Duration::from_secs(5);
    while bridge.list_bridge_clients().len() == 2 {
        assert!(Instant::now() < deadline, "the closed Studio stays listed");
        thread::yield_now();
    }
    assert_eq!(bridge.list_bridge_clients()[0]["runtimeId"], "one");
}

#[test]
fn a_performance_profile_limits_each_studio_once_and_no_client() {
    let bridge = listening_fixture();
    let client = play_info("ann", "edit", BRIDGE_ROLE_PLAY_CLIENT, "Ann", 20);
    let _client = handshake(&bridge, 0, &client).unwrap();
    assert_eq!(bridge.list_bridge_clients().len(), 1);
    assert_eq!(bridge.limited_studios(), HashSet::new());
    let _edit = [0, 1].map(|channel| handshake(&bridge, channel, &edit_info("edit", 20)).unwrap());
    assert_eq!(bridge.limited_studios(), [std::process::id()].into());
}

/// The connected Studios take values as patches, as those with our plugin do.
pub(crate) fn take_patches(bridge: &BridgeServer) {
    let mut sockets = bridge.channels[0].sockets.lock().unwrap();
    for connection in sockets.values_mut() {
        Arc::make_mut(&mut connection.bridge_info).bulk_property_patch = true;
        (connection.io.lock().unwrap().bridge_info).bulk_property_patch = true;
    }
    BridgeServer::refresh_channel_snapshots(&bridge.channels[0], &sockets);
}

/// What the connected Studios have open is `place` from now on.
pub(crate) fn name_places(bridge: &BridgeServer, place: i64) {
    let mut sockets = bridge.channels[0].sockets.lock().unwrap();
    for connection in sockets.values_mut() {
        Arc::make_mut(&mut connection.bridge_info).place_id = Some(place);
        connection.io.lock().unwrap().bridge_info.place_id = Some(place);
    }
    BridgeServer::refresh_channel_snapshots(&bridge.channels[0], &sockets);
}

/// A play runtime the Edit window `owner` launched.
pub(crate) fn play_info(
    runtime: &str,
    owner: &str,
    role: &str,
    player: &str,
    place: i64,
) -> BridgeInfoPayload {
    let mut info = edit_info(runtime, place);
    info.bridge_role = role.into();
    info.launch_edit_runtime_id = owner.into();
    info.launch_nonce = format!("launch-{owner}");
    info.player_name = player.into();
    info
}

#[test]
fn a_wait_names_what_keeps_the_studio_or_the_project_busy() {
    let (bridge, place) = (fixture(), project_gate("place"));
    let waits = |project| bridge.busy_text("one", project);
    assert_eq!(waits(None), "Waiting for another request to Studio to end");
    let own = bridge.try_acquire_edit_gate(None, "place", "pushEditorChanges");
    let busy = waits(Some(place.as_str()));
    assert!(
        busy.starts_with("Waiting for this project, where `"),
        "{busy}"
    );
    assert!(busy.ends_with("` has run for 0 s"), "{busy}");
    let studio = bridge.try_acquire_runtime_gate("one", "executeLuau");
    let busy = waits(Some(place.as_str()));
    assert!(busy.starts_with("Waiting for Studio, where `"), "{busy}");
    drop((own, studio));
}

#[test]
fn a_studio_is_found_by_its_process_while_one_edit_window_is_its() {
    let bridge = fixture();
    let found = |pid| {
        let found = bridge.runtime_id_for_studio_pid(BridgeTarget::Edit, pid);
        found.map_err(|error| error.to_string())
    };
    let _one = connect_from(71, &bridge, 0, edit_info("one", 1));
    let played = play_info("played", "two", BRIDGE_ROLE_PLAY_SERVER, "", 2);
    let _played = connect_from(72, &bridge, 1, played);
    assert_eq!(found(71), Ok("one".to_string()));
    let none = "Studio process 72 has no connected edit bridge";
    assert_eq!(found(72), Err(none.to_string()));
    let _two = connect_from(71, &bridge, 1, edit_info("two", 2));
    assert_eq!(
        found(71),
        Err("Studio process 71 has 2 edit runtimes".to_string())
    );
}

#[test]
fn a_studio_goes_on_to_the_daemon_that_launched_it() {
    let holder = listening_fixture();
    let info = edit_info("launched", 20);
    let here = || !holder.runtime_connection_signature("launched").is_empty();
    let mut studio = handshake(&holder, 0, &info).unwrap();
    assert!(here());
    let ports = [4001, 4002];
    launch_forward::tell(holder.channels[1].port, &ports, &[std::process::id()]);
    assert!(studio.read().is_err());
    assert!(!here());

    let mut studio = handshake(&holder, 0, &info).unwrap();
    let asked = studio.read().unwrap().into_text().unwrap();
    let asked: Value = serde_json::from_str(&asked).unwrap();
    assert_eq!(asked["method"], "redirectBridgePorts");
    assert_eq!(asked["params"], json!({ "ports": ports }));
    assert!(!here());
}

#[test]
fn a_studio_connects_while_many_others_only_begin_to() {
    let bridge = listening_fixture();
    let address = format!("127.0.0.1:{}", bridge.channels[0].port);
    let _others = [(); 20].map(|()| TcpStream::connect(&address).unwrap());
    let begun = Instant::now();
    assert!(handshake(&bridge, 0, &edit_info("own", 1)).is_some());
    assert!(begun.elapsed() < Duration::from_secs(4));
}

#[test]
fn a_look_at_one_studio_finds_its_test_and_leaves_the_others_alone() {
    let bridge = fixture();
    let _window = connect(&bridge, 0, edit_info("own", 1));
    let test = play_info("test", "own", BRIDGE_ROLE_PLAY_SERVER, "", 1);
    let _test = connect(&bridge, 0, test);
    drop(connect(&bridge, 0, edit_info("other", 2)));
    runs_in(&bridge, 0, "other", 1);
    let clients = bridge.clients_of("own");
    let mut found = (clients.iter().map(|client| &client["runtimeId"])).collect::<Vec<_>>();
    found.sort_by_key(|runtime| runtime.to_string());
    assert_eq!(found, ["own", "test"]);
    assert_eq!(bridge.channels[0].sockets.lock().unwrap().len(), 3);
}

#[test]
fn the_look_whether_a_pushed_studio_is_still_there_does_not_wake_it() {
    let bridge = fixture();
    let studio = connect(&bridge, 0, edit_info("resting", 20));
    let stands = || !bridge.runtime_connection_signature("resting").is_empty();
    assert!(stands());
    studio.set_nonblocking(true).unwrap();
    let heard = studio.peek(&mut [0]).map_err(|error| error.kind());
    assert_eq!(heard, Err(std::io::ErrorKind::WouldBlock));
    drop(studio);
    let left = (0..400).any(|_| {
        thread::sleep(Duration::from_millis(5));
        !stands()
    });
    assert!(left);
}

#[test]
fn a_studio_is_found_while_its_connections_are_held() {
    let bridge = fixture();
    let _studio = connect(&bridge, 0, edit_info("own", 1));
    bridge.pin_runtime(BridgeTarget::Edit, "own");
    let held = [0, 1].map(|channel| bridge.channels[channel].sockets.lock().unwrap());
    thread::scope(|scope| {
        let pid = scope.spawn(|| bridge.studio_pid_for_selector(BridgeTarget::Edit, None));
        let channels = scope.spawn(|| bridge.channel_count_for_target(BridgeTarget::Edit));
        thread::sleep(Duration::from_millis(50));
        drop(held);
        assert_eq!(pid.join().unwrap().unwrap(), std::process::id());
        assert_eq!(channels.join().unwrap(), 1);
    });
    let read = bridge.channels[0].sockets.lock().unwrap();
    thread::scope(|threads| {
        threads.spawn(|| bridge.retire_runtime("own"));
        thread::sleep(Duration::from_millis(50));
        drop(read);
    });
    assert!(bridge.channels[0].sockets.lock().unwrap().is_empty());
}

#[test]
fn a_client_keeps_its_number_when_another_one_leaves() {
    let bridge = fixture();
    assert_eq!(
        bridge.no_client(&[], Some("1")),
        "No Play session is running. `rbx play -s` starts one"
    );
    let mut clients = Vec::new();
    for number in [10, 3, 2, 1] {
        let name = format!("Player{number}");
        let mut info = play_info(&name, "edit", BRIDGE_ROLE_PLAY_CLIENT, &name, 20);
        info.player_user_id = Some(-number);
        bridge.routing.lock().unwrap().note_player(&info);
        clients.push(connect(&bridge, 0, info));
    }
    bridge.retire_runtime("Player2");
    let has = "it has Player1 (-p 1), Player3 (-p 3), Player10 (-p 10)";
    let closed = format!(
        "The window of Player2 has closed; this Play has {}",
        &has["it has ".len()..]
    );
    let known = bridge.play_runtimes(BridgeTarget::Client, Some("edit"));
    assert!(!BridgeServer::client_may_join(&known));
    for (selector, told) in [
        (None, "Player1".to_string()),
        (Some("3"), "Player3".to_string()),
        (Some("p10"), "Player10".to_string()),
        (Some("player3"), "Player3".to_string()),
        (Some("2"), closed.clone()),
        (Some("Player2"), closed.clone()),
        (
            Some("both"),
            format!(
                "No client of this Play is both; {has}. `rbx play --add-players 1` adds one more"
            ),
        ),
    ] {
        let found = bridge.play_runtime_for_request(BridgeTarget::Client, selector, "edit");
        let found = found.unwrap_or_else(|| bridge.no_client(&known, selector));
        assert_eq!(found, told, "{selector:?}");
    }
    let lift = |player| {
        crate::studio::automation::runner_lift(&bridge, BridgeTarget::Client, Some(player), "run")
    };
    assert_eq!(lift("3"), lift("Player3"));
    assert_ne!(lift("3"), lift("1"));
}

#[test]
fn native_export_stays_in_edit_during_rapid_play_server_replacement() {
    let _selection = crate::app::context::select_automation_for_thread(
        Some("export-edit".into()),
        ".".into(),
        Some("10:20".into()),
    );
    let bridge = fixture();
    let peer = connect(&bridge, 0, edit_info("export-edit", 20));
    let context = crate::automation::BoundContext {
        id: 1,
        initialized: true,
        project: "routing/renium.project.jsonc".into(),
        root: "routing".into(),
        experience: String::new(),
        source: "routing/src".into(),
        resource_lease: None,
        place_id: Some(20),
        game_id: Some(10),
        selector: "10:20".into(),
        runtime_id: Some("export-edit".into()),
        plugin_build: None,
        fingerprint: String::new(),
    };
    peer.set_nodelay(true).unwrap();
    let mut edit = WebSocket::from_raw_socket(peer, tungstenite::protocol::Role::Client, None);
    let rename = json!({"event":"bridgeInfoChanged","result":{
        "runtimeId":"export-edit","bridgeRole":"edit","gameId":10,"placeId":20,"placeName":"Renamed"
    }});
    edit.send(Message::Text(rename.to_string().into())).unwrap();
    let edit_worker = respond(
        edit,
        json!({"runtime":"export-edit","start":1,"nextStart":5,"total":4,"chunk":"edit"}),
    );
    for cycle in 0..32 {
        let mut info = edit_info(&format!("play-{cycle}"), 20);
        info.bridge_role = BRIDGE_ROLE_PLAY_SERVER.into();
        info.launch_edit_runtime_id = "export-edit".into();
        let peer = connect(&bridge, 1, info);
        peer.set_nodelay(true).unwrap();
        let play_worker = respond(
            WebSocket::from_raw_socket(peer, tungstenite::protocol::Role::Client, None),
            json!({"runtime":"play","start":1,"nextStart":5,"total":4,"chunk":"play"}),
        );
        // Reproduce Live Sync's Edit pin while a higher-ranked server exists.
        bridge.clear_runtime_pins();
        bridge.pin_runtime(BridgeTarget::Edit, "export-edit");
        for method in [
            "beginEditorBinaryExport",
            "awaitEditorBinaryExport",
            "finishEditorBinaryExport",
            "beginEditorTransaction",
            "commitEditorTransaction",
            "rollbackEditorTransaction",
            "getLiveSourceBatch",
            "getStudioChangeState",
            "recordSyncCompletion",
        ] {
            assert_eq!(
                bridge.call(method, json!({})).unwrap()["runtime"],
                "export-edit",
                "{method}, cycle {cycle}"
            );
        }
        for method in [
            "readEditorBinaryExport",
            "readEditorBinaryExportBatch",
            "getEditorBinaryOverlayChunk",
        ] {
            assert_eq!(
                bridge.call_chunk(method, json!({})).unwrap().chunk,
                "edit",
                "{method}, cycle {cycle}"
            );
        }
        // A runtime command chooses Play even while the Edit pin stands.
        assert_eq!(
            bridge.call("getGuiBounds", json!({})).unwrap()["runtime"],
            "play"
        );
        // A play-runtime request keeps the shared pins; a new runtime
        // operation re-selects and still chooses Play.
        let _play =
            crate::automation::runtime::select_bridge_context_for_request(&context, &bridge, true);
        assert_eq!(
            bridge.call("commitEditorTransaction", json!({})).unwrap()["runtime"],
            "export-edit"
        );
        {
            let mut other = context.clone();
            other.runtime_id = Some("other-place-edit".into());
            let _other = crate::automation::runtime::select_bridge_context_for_request(
                &other, &bridge, true,
            );
            assert_eq!(
                bridge
                    .runtime_pins
                    .lock()
                    .unwrap()
                    .get(&(
                        Some("export-edit".into()),
                        BridgeServer::runtime_pin_key(BridgeTarget::Edit, None)
                    ))
                    .unwrap()
                    .runtime_id,
                "export-edit",
                "a concurrent play request from another place must not replace the Edit pin"
            );
        }
        let _command = crate::automation::runtime::select_bridge_context(&context, &bridge);
        assert_eq!(
            bridge.call("getGuiBounds", json!({})).unwrap()["runtime"],
            "play"
        );
        assert_eq!(
            bridge.call("commitEditorTransaction", json!({})).unwrap()["runtime"],
            "export-edit"
        );
        let channel = &bridge.channels[1];
        let mut sockets = channel.sockets.lock().unwrap();
        for (_, connection) in sockets.drain() {
            connection.close();
        }
        BridgeServer::refresh_channel_snapshots(channel, &sockets);
        drop(sockets);
        play_worker.join().unwrap();
        assert_eq!(
            bridge.call("finishEditorBinaryExport", json!({})).unwrap()["runtime"],
            "export-edit"
        );
    }
    let info = bridge
        .cached_bridge_info_for_target(BridgeTarget::Edit)
        .unwrap();
    assert_eq!(info.place_name, "Renamed");
    assert_eq!(bridge.list_bridge_clients()[0]["placeName"], "Renamed");
    drop(bridge);
    edit_worker.join().unwrap();
}

#[test]
fn a_device_stays_with_its_studio_until_the_place_is_opened_again() {
    let bridge = listening_fixture();
    let device = json!({ "action": "set", "device": "iphone_7" });
    let taken = |runtime: &str| {
        let sockets = bridge.channels[0].sockets.lock_recover().clone();
        let connection = (sockets.values()).find(|other| other.bridge_info.runtime_id == runtime);
        BridgeServer::take_over_device(
            &bridge.kept_devices,
            &bridge.channels,
            connection.unwrap(),
            &bridge.device_reconciled_runtimes,
        )
    };
    let taken_over = |runtime: &str| taken(runtime).map(|(device, _)| device);
    let first = handshake(&bridge, 0, &edit_info("first", 7)).unwrap();
    bridge.keep_device("first", device.clone()).unwrap();
    let _clone = handshake(&bridge, 0, &edit_info("clone", 7)).unwrap();
    let _other = handshake(&bridge, 0, &edit_info("other", 8)).unwrap();
    assert_eq!(taken_over("first"), Some(device.clone()));
    assert_eq!(taken_over("first"), None);
    assert_eq!(taken_over("clone"), None);
    drop(first);
    assert_eq!(taken_over("other"), None);
    // macOS tells the other end of a closed connection a moment later.
    let closed_by = Instant::now() + Duration::from_secs(5);
    let (after, due) = loop {
        match taken("clone") {
            None if Instant::now() < closed_by => thread::sleep(Duration::from_millis(5)),
            after => break after.unwrap(),
        }
    };
    assert_eq!(after, device);
    for (chosen, still_due) in [("other", true), ("clone", false)] {
        bridge.choose_device(chosen);
        assert_eq!(taken_over("clone"), None, "it connects once more");
        assert_eq!(*due.lock_recover(), still_due, "{chosen}");
        assert!(
            !bridge
                .device_reconciled_runtimes
                .lock_recover()
                .insert(chosen.to_owned())
        );
    }

    let _unsaved = handshake(&bridge, 0, &edit_info("unsaved", 0)).unwrap();
    bridge.keep_device("unsaved", device).unwrap();
    assert_eq!(taken_over("unsaved"), None);
}

#[test]
fn parallel_status_and_edit_profiling_leave_foreground_routing_untouched() {
    use crate::automation::authorization::signed_fixture_request;
    use crate::automation::{State, runtime::automation_parse_response_with_lease};
    struct Project(std::path::PathBuf);
    impl Drop for Project {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let project = Project(std::env::temp_dir().join(format!(
            "renium-bridge-status-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )));
    std::fs::create_dir_all(project.0.join("src")).unwrap();
    std::fs::write(
        project.0.join("renium.project.jsonc"),
        r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
    )
    .unwrap();
    let bridge = Arc::new(listening_fixture());
    let state = State::default();
    let mut contexts = Vec::new();
    let mut responders = Vec::new();
    for place in 1..=3 {
        let runtime = format!("status-{place}");
        for port in 0..2 {
            responders.push(respond(
                handshake(&bridge, port, &edit_info(&runtime, place)).unwrap(),
                json!({"runtimeId":runtime, "placeId": place, "playRunning": false, "playStarting": false}),
            ));
        }
        let response = automation_parse_response_with_lease(
            &signed_fixture_request(
                &state,
                json!({
                    "v": 1, "id": place, "op": 1,
                    "p": {"root": project.0, "place": format!("10:{place}")}
                }),
            ),
            &state,
            &bridge,
            0.1,
            None,
        );
        assert_eq!(
            response.ok,
            1,
            "{}",
            serde_json::to_string(&response).unwrap()
        );
        contexts.push((place, response.r.unwrap()["id"].as_u64().unwrap()));
    }
    bridge.pin_runtime(BridgeTarget::Edit, "foreground-operation");
    let gate = bridge.acquire_edit_gate(
        Some("foreground-operation"),
        &state.context(contexts[0].1).unwrap().root,
        "push",
    );
    let (completed, completions) = std::sync::mpsc::channel();
    thread::scope(|scope| {
        for (place, context) in contexts {
            let bridge = &bridge;
            let state = &state;
            let completed = completed.clone();
            scope.spawn(move || {
                for id in 10..110 {
                    let response = automation_parse_response_with_lease(
                        &signed_fixture_request(
                            state,
                            json!({
                                "v": 1, "id": id, "op": 51, "cx": context, "p": {}
                            }),
                        ),
                        state,
                        bridge,
                        0.1,
                        None,
                    );
                    assert_eq!(
                        response.ok,
                        1,
                        "{}",
                        serde_json::to_string(&response).unwrap()
                    );
                    let result = response.r.unwrap();
                    assert_eq!(result["selected"], format!("status-{place}"));
                    assert_eq!(result["studioState"]["placeId"], place, "{result}");
                    assert_eq!(result["playState"], "stopped");
                    let response = automation_parse_response_with_lease(
                        &signed_fixture_request(
                            state,
                            json!({
                                "v":1, "id":id+400, "op":14, "cx":context,
                                "p":{"manageFiles":false,"compact":true,"eventWaitSeconds":0.01}
                            }),
                        ),
                        state,
                        bridge,
                        0.1,
                        None,
                    );
                    assert_eq!(
                        response.ok,
                        1,
                        "{}",
                        serde_json::to_string(&response).unwrap()
                    );
                    assert_eq!(response.r.unwrap()["runtimeId"], format!("status-{place}"));
                    completed.send(false).unwrap();
                }
                for (id, action) in ["snapshot", "start", "stop"].into_iter().enumerate() {
                    let response = automation_parse_response_with_lease(
                        &signed_fixture_request(
                            state,
                            json!({
                                "v":1, "id":id+200, "op":101, "cx":context,
                                "p":{"action":action}
                            }),
                        ),
                        state,
                        bridge,
                        0.1,
                        None,
                    );
                    assert_eq!(
                        response.ok,
                        1,
                        "{}",
                        serde_json::to_string(&response).unwrap()
                    );
                    assert_eq!(response.r.unwrap()["runtimeId"], format!("status-{place}"));
                    completed.send(false).unwrap();
                }
                completed.send(true).unwrap();
            });
        }
        // Release before joining even on regression: the test fails instead of
        // deadlocking forever behind the intentionally held mutation gate.
        // This proves that requests progress while the gate is held, not that
        // hundreds of debug-build requests finish within one throughput budget.
        let mut remaining = 3;
        while remaining > 0 {
            match completions.recv_timeout(Duration::from_secs(3)) {
                Ok(true) => remaining -= 1,
                Ok(false) => {}
                Err(_) => break,
            }
        }
        drop(gate);
        assert_eq!(remaining, 0, "diagnostics waited for the active mutation");
    });
    assert_eq!(
        bridge.runtime_pins.lock().unwrap()[&(
            None,
            BridgeServer::runtime_pin_key(BridgeTarget::Edit, None)
        )]
            .runtime_id,
        "foreground-operation"
    );
    drop(bridge);
    for responder in responders {
        responder.join().unwrap();
    }
}

#[test]
fn only_requests_of_one_studio_or_one_project_follow_each_other() {
    let bridge = fixture();
    let push = |runtime, root| bridge.try_acquire_edit_gate(runtime, root, "push");
    let held = push(Some("studio-a"), "one").unwrap();
    assert!(push(Some("studio-b"), "two").is_some());
    assert!(
        bridge
            .try_acquire_runtime_gate("studio-b", "play-start")
            .is_some()
    );
    assert!(push(Some("studio-a"), "two").is_none());
    assert!(push(Some("studio-b"), "one").is_none());
    assert!(push(None, "one").is_none());
    drop(held);
    assert!(push(Some("studio-b"), "one").is_some());
}

#[test]
fn requests_of_two_studios_keep_their_own_selection_and_pins() {
    let bridge = fixture();
    let edit = || {
        let pin = bridge.runtime_pin_for_selector(BridgeTarget::Edit, None);
        pin.unwrap().runtime_id
    };
    let both = std::sync::Barrier::new(2);
    let request = |studio: &str| {
        let _selection = crate::app::context::select_automation_for_thread(
            Some(studio.into()),
            studio.into(),
            None,
        );
        bridge.clear_runtime_pins();
        bridge.pin_runtime(BridgeTarget::Edit, studio);
        both.wait();
        assert_eq!(edit(), studio);
        thread::scope(|scope| {
            let worker = scope.spawn(for_request(|| {
                assert_eq!(
                    crate::app::context::project_override().unwrap(),
                    Path::new(studio)
                );
                edit()
            }));
            assert_eq!(worker.join().unwrap(), studio);
        });
        both.wait();
        bridge.clear_runtime_pins();
    };
    thread::scope(|scope| {
        scope.spawn(|| request("studio-a"));
        scope.spawn(|| request("studio-b"));
    });
    assert!(bridge.runtime_pins.lock_recover().is_empty());
}

#[test]
fn a_request_for_both_gates_is_not_kept_out_by_its_studios_brief_requests() {
    let bridge = Arc::new(fixture());
    let stop = Arc::new(AtomicBool::new(false));
    let brief_requests = {
        let (bridge, stop) = (Arc::clone(&bridge), Arc::clone(&stop));
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match bridge.try_acquire_runtime_gate("fair-a", "luau") {
                    Some(_gate) => thread::sleep(Duration::from_millis(40)),
                    None => thread::sleep(Duration::from_millis(1)),
                }
            }
        })
    };
    let another_studio = {
        let (bridge, stop) = (Arc::clone(&bridge), Arc::clone(&stop));
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let gate = bridge.acquire_edit_gate(None, "project", "push");
                thread::sleep(Duration::from_millis(40));
                drop(gate);
                thread::sleep(Duration::from_millis(40));
            }
        })
    };
    thread::sleep(Duration::from_millis(60));
    let (entered, waited) = std::sync::mpsc::channel();
    let queued = {
        let bridge = Arc::clone(&bridge);
        thread::spawn(move || {
            let started = Instant::now();
            let gates = bridge
                .acquire_edit_gates("fair-a", "project", "push", None)
                .unwrap();
            let _ = entered.send(started.elapsed());
            drop(gates);
        })
    };
    let waited = waited.recv_timeout(Duration::from_secs(5));
    stop.store(true, Ordering::Relaxed);
    brief_requests.join().unwrap();
    another_studio.join().unwrap();
    let waited = waited.expect("the queued request never got both gates");
    queued.join().unwrap();
    assert!(waited < Duration::from_secs(1), "waited {waited:?}");
    assert!(
        bridge.try_acquire_runtime_gate("fair-a", "luau").is_some(),
        "the claim outlived the request"
    );
}

#[test]
fn a_command_from_a_shell_runs_beside_a_long_chunk_and_not_before_a_short_one() {
    let bridge = fixture();
    let chunk = bridge.try_acquire_runtime_gate("play-a", "luau").unwrap();
    let began = Instant::now();
    let beside = bridge.acquire_play_gate("play-a", true, "luau", None);
    let beside = beside.unwrap().unwrap();
    assert!(began.elapsed() >= Duration::from_millis(900));
    // The waits leave the second connection to it.
    assert!((bridge.try_acquire_runtime_gate("play-a/wait", "wait")).is_none());
    drop(beside);
    thread::scope(|scope| {
        let queued = scope.spawn(|| bridge.acquire_play_gate("play-a", false, "luau", None));
        thread::sleep(Duration::from_millis(50));
        assert!(!queued.is_finished());
        drop(chunk);
        assert!(queued.join().unwrap().unwrap().is_some());
    });
}

#[test]
fn verify_push_dispatch_reads_sources_without_replacement_or_review() {
    use crate::automation::authorization::signed_fixture_request;
    use crate::automation::{State, op, runtime::automation_parse_response_with_lease};
    use crate::tests::support::{settings_document, settings_instance, temp_dir};
    let root = temp_dir("verify-dispatch");
    let service = root.join("src/ReplicatedStorage");
    std::fs::create_dir_all(&service).unwrap();
    std::fs::write(
        root.join("renium.project.jsonc"),
        r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(root.join("instances")).unwrap();
    let store = root.join("instances/ReplicatedStorage.renium");
    settings_document(vec![
        settings_instance("root", "ReplicatedStorage", "ReplicatedStorage", None),
        settings_instance("code", "Code", "ModuleScript", Some(0)),
    ])
    .write_file(&store)
    .unwrap();
    let script = service.join("Code.luau");
    std::fs::write(&script, "return 1").unwrap();
    let before = std::fs::read(&store).unwrap();
    let bridge = Arc::new(listening_fixture());
    let methods = Arc::new(Mutex::new(Vec::new()));
    let mut responders = Vec::new();
    for channel in 0..2 {
        let mut peer = handshake(&bridge, channel, &edit_info("verify-only", 20)).unwrap();
        let received = Arc::clone(&methods);
        responders.push(thread::spawn(move || {
        while let Ok(message) = peer.read() {
            let Message::Text(text) = message else { continue; };
            let request: Value = serde_json::from_str(&text).unwrap();
            let method = request["method"].as_str().unwrap().to_string();
            received.lock().unwrap().push(method.clone());
            let result = if method == "getLiveSourceBatch" {
                json!({"rows": [{"index": 0, "source": "return 1", "className": "ModuleScript"}]})
            } else {
                json!({})
            };
            if peer
                .send(Message::Text(
                    json!({"id": request["id"], "ok": true, "result": result})
                        .to_string()
                        .into(),
                ))
                .is_err()
            {
                break;
            }
        }
        }));
    }
    let state = State::default();
    let request = |value| {
        automation_parse_response_with_lease(
            &signed_fixture_request(&state, value),
            &state,
            &bridge,
            0.1,
            None,
        )
    };
    let bound =
        request(json!({"v": 1, "id": 1, "op": op::BIND, "p": {"root": root, "place": "10:20"}}));
    assert_eq!(bound.ok, 1, "{}", serde_json::to_string(&bound).unwrap());
    assert_eq!(
        bound.r.as_ref().unwrap()["runtimeId"],
        "verify-only",
        "{:?}",
        methods.lock().unwrap()
    );
    let context = bound.r.unwrap()["id"].as_u64().unwrap();
    for (index, paths) in [json!([]), json!([store]), json!([service]), json!([script])]
        .into_iter()
        .enumerate()
    {
        let response = request(
            json!({"v": 1, "id": index + 2, "op": op::PUSH, "cx": context,
            "p": {"verify": true, "destructive": true, "changedPaths": paths}}),
        );
        assert_eq!(
            response.ok,
            1,
            "{}",
            serde_json::to_string(&response).unwrap()
        );
        let result = response.r.unwrap();
        assert_eq!(result["verifyOnly"], true);
        // This store carries no inline sources; a store-only selection checks
        // no scripts and must still never apply its instance/property changes.
        assert_eq!(result["sourceVerified"], if index == 1 { 0 } else { 1 });
    }
    let response = request(
        json!({"v": 1, "id": 6, "op": op::REVIEW_PREPARE, "cx": context,
        "p": {"op": op::PUSH, "p": {"verify": true}}}),
    );
    assert_eq!(response.ok, 0);
    assert_eq!(response.e.unwrap().c, "bad_req");
    assert_eq!(std::fs::read(&store).unwrap(), before);
    assert_eq!(*methods.lock().unwrap(), vec!["getLiveSourceBatch"; 3]);
    drop(bridge);
    for responder in responders {
        responder.join().unwrap();
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn unfiltered_verify_uses_only_plugin_sources_when_native_capture_is_unavailable() {
    use crate::automation::authorization::signed_fixture_request;
    use crate::automation::{State, op, runtime::automation_parse_response_with_lease};
    // Isolate process-global project selection from the parallel test suite.
    if std::env::var_os("RENIUM_TEST_VERIFY_FALLBACK").is_none() {
        let status = crate::system::tools::hidden_command(std::env::current_exe().unwrap())
            .args(["--exact", "studio::bridge::routing_tests::unfiltered_verify_uses_only_plugin_sources_when_native_capture_is_unavailable"])
            .env("RENIUM_TEST_VERIFY_FALLBACK", "1").status().unwrap();
        assert!(status.success());
        return;
    }
    let root = crate::tests::support::temp_dir("verify-native-fallback");
    std::fs::create_dir_all(root.join("src/ServerScriptService")).unwrap();
    std::fs::write(
        root.join("src/ServerScriptService/Canary.server.luau"),
        "return 42\n",
    )
    .unwrap();
    std::fs::write(
        root.join("renium.project.jsonc"),
        r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
    )
    .unwrap();
    let mut bridge = fixture();
    bridge.channels.truncate(1);
    let bridge = Arc::new(bridge);
    // The test process is deliberately not Studio: native capture cannot pass.
    let stream = connect(&bridge, 0, edit_info("verify-edit", 20));
    let worker = thread::spawn(move || {
        let mut peer =
            WebSocket::from_raw_socket(stream, tungstenite::protocol::Role::Client, None);
        let mut methods = Vec::new();
        while let Ok(message) = peer.read() {
            let Message::Text(text) = message else {
                if let Message::Ping(bytes) = message {
                    peer.send(Message::Pong(bytes)).unwrap();
                }
                continue;
            };
            let request: Value = serde_json::from_str(&text).unwrap();
            methods.push(request["method"].as_str().unwrap().to_string());
            assert_eq!(
                request["method"], "getLiveSourceBatch",
                "unexpected mutation or capture: {request}"
            );
            assert!(request["params"]["transactionId"].is_null());
            peer.send(Message::Text(
                json!({"id":request["id"], "ok":true, "result":{
                    "rows":[{"index":0,"source":"return 42\n","className":"Script"}]
                }})
                .to_string()
                .into(),
            ))
            .unwrap();
        }
        methods
    });
    let state = State::default();
    let bind = automation_parse_response_with_lease(
        &signed_fixture_request(
            &state,
            json!({
                "v":1,"id":1,"op":op::BIND,"p":{"root":root,"place":"10:20"}
            }),
        ),
        &state,
        &bridge,
        0.1,
        None,
    );
    assert_eq!(bind.ok, 1, "{}", serde_json::to_string(&bind).unwrap());
    let context = bind.r.unwrap()["id"].as_u64().unwrap();
    let response = automation_parse_response_with_lease(
        &signed_fixture_request(
            &state,
            json!({
                "v":1,"id":2,"op":op::PUSH,"cx":context,"p":{"verify":true,"compact":true}
            }),
        ),
        &state,
        &bridge,
        0.1,
        None,
    );
    assert_eq!(
        response.ok,
        1,
        "{}",
        serde_json::to_string(&response).unwrap()
    );
    let result = response.r.unwrap();
    assert_eq!(result["verifyOnly"], true, "{result}");
    assert_eq!(result["sourceVerified"], 1, "{result}");
    assert_eq!(result["sourceVerifyFailed"], 0, "{result}");
    assert!(result.get("sourceVerifyErrors").is_none(), "{result}");
    assert_eq!(
        result["sourceVerification"], "plugin ScriptDocument/source batch",
        "{result}"
    );
    drop(bridge);
    assert_eq!(worker.join().unwrap(), ["getLiveSourceBatch"]);
    // The push goes on writing its records for a moment.
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn launch_filter_preserves_other_places_manual_play_and_reordered_observations() {
    let bridge = fixture();
    let current = client_info("current", "current-launch");
    let mut other = client_info("other-place", "other-launch");
    other.launch_edit_runtime_id = "other-editor".into();
    let manual = client_info("manual-client", "");
    let mut unnamed = client_info("test-in-wine", "");
    unnamed.launch_edit_runtime_id.clear();
    let mut routing = bridge.routing.lock().unwrap();
    routing.observe_launch("edit-dte", 12, "current-launch");
    routing.observe_launch("edit-dte", 11, "late-old-status");
    routing.observe_launch("edit-dte", 0, "late-old-handshake");
    assert!(routing.allows(&current));
    assert!(routing.allows(&other));
    assert!(routing.allows(&manual));
    assert!(!routing.allows(&client_info("previous", "old-launch")));
    routing.name_launch(&mut unnamed, "edit-dte");
    let named = [&unnamed.launch_edit_runtime_id, &unnamed.launch_nonce];
    assert_eq!(named, ["edit-dte", "current-launch"]);
    drop(routing);
    unnamed.player_name.clear();
    let _peer = connect(&bridge, 1, unnamed);
    let window = (bridge.channels[1].sockets.lock().unwrap().values())
        .find(|window| window.bridge_info.runtime_id == "test-in-wine")
        .cloned()
        .unwrap();
    for (nonce, player) in [("old-launch", ""), ("", "Player1")] {
        let mut socket = window.io.lock().unwrap();
        socket.pending_player_identity = Some((7, Instant::now()));
        let told = json!({"id": 7, "ok": true, "result": {
            "runtimeId": "test-in-wine", "bridgeRole": BRIDGE_ROLE_PLAY_CLIENT,
            "launchNonce": nonce, "playerName": "Player1", "playerUserId": -1,
        }});
        assert!(BridgeServer::capture_socket_notification(
            &mut socket,
            &told
        ));
        assert_eq!(socket.bridge_info.player_name, player, "{nonce}");
    }
    bridge.retire_runtime(&manual.runtime_id);
    assert!(!bridge.runtime_is_routable(&manual));
    assert!(bridge.runtime_is_routable(&current));
}

fn client_info(runtime: &str, launch: &str) -> BridgeInfoPayload {
    BridgeInfoPayload {
        runtime_id: runtime.into(),
        launch_nonce: launch.into(),
        launch_edit_runtime_id: "edit-dte".into(),
        bridge_role: BRIDGE_ROLE_PLAY_CLIENT.into(),
        player_name: "The_SirMeme".into(),
        player_user_id: Some(1176961298),
        ..Default::default()
    }
}

/// The server of a local test calls its place Place1, whatever its file is called.
#[test]
fn a_test_with_another_name_than_its_edit_window_is_no_second_place() {
    let bridge = fixture();
    let mut server = play_info("server", "one", BRIDGE_ROLE_PLAY_SERVER, "", 20);
    server.place_name = "Place1".into();
    let _peers = [edit_info("one", 20), server].map(|info| connect(&bridge, 0, info));
    let works_in = || bridge.choose_runtime_pin(BridgeTarget::Main);
    let unclear = works_in().err().unwrap().to_string();
    assert!(unclear.contains("'Place1' (placeId 20)"), "{unclear}");
    let _selection =
        crate::app::context::select_automation_for_thread(Some("one".into()), ".".into(), None);
    assert_eq!(works_in().unwrap().runtime_id, "server");
}

#[test]
fn a_play_is_known_by_its_own_launch_beside_another() {
    let bridge = fixture();
    let peers = ["one", "other"].map(|owner| {
        let client = format!("client-{owner}");
        let info = play_info(&client, owner, BRIDGE_ROLE_PLAY_CLIENT, "Ann", 20);
        connect(&bridge, 0, info)
    });
    for owner in ["one", "other"] {
        let launch = bridge.launch_of(&format!("client-{owner}"));
        assert_eq!(launch, Some(format!("launch-{owner}")));
    }
    assert_eq!(bridge.launch_of("nobody"), None);
    drop(peers);
}

/// Once in a session, and again in the next one when nothing came of it.
#[test]
fn a_studio_that_connects_is_told_of_the_newest_release() {
    if !crate::tests::support::runs_for_a_new_user(concat!(
        "studio::bridge::routing_tests::",
        "a_studio_that_connects_is_told_of_the_newest_release"
    )) {
        return;
    }
    let found = json!({
        "schemaVersion": 2,
        "checkedAtUnixMs": crate::app::timing::current_millis(),
        "latestVersion": "99.0.1",
    });
    let state = update::lifecycle_state_dir().unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("update-check.json"), found.to_string()).unwrap();
    let bridge = fixture();
    let checked = Arc::new(Mutex::new(HashSet::new()));
    let tell = || {
        let (channel, next) = (&bridge.channels[0], &bridge.next_id);
        let (channel, next) = (Arc::clone(channel), Arc::clone(next));
        BridgeServer::check_for_update("one".into(), channel, next, Arc::clone(&checked));
    };
    let hears = |studio: TcpStream| {
        let wait = Some(Duration::from_secs(10));
        studio.set_read_timeout(wait).unwrap();
        let client = tungstenite::protocol::Role::Client;
        let mut studio = WebSocket::from_raw_socket(studio, client, None);
        let asked: Value = serde_json::from_str(studio.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(asked["method"], "setUpdateStatus");
        assert_eq!(asked["params"]["latestVersion"], "99.0.1");
        studio
    };

    tell();
    let began = Instant::now();
    while !checked.lock().unwrap().is_empty() {
        assert!(began.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(1));
    }
    let studio = connect(&bridge, 0, edit_info("one", 1));
    tell();
    let studio = hears(studio);
    tell();
    thread::sleep(Duration::from_millis(50));
    studio.get_ref().set_nonblocking(true).unwrap();
    let silent = studio.get_ref().peek(&mut [0; 1]).unwrap_err();
    assert_eq!(silent.kind(), io::ErrorKind::WouldBlock);
}

#[test]
fn a_wait_for_a_studio_ends_well_only_once_one_is_connected() {
    let bridge = fixture();
    let error = bridge.wait_for_target(0.0, BridgeTarget::Edit).unwrap_err();
    assert!(error.to_string().contains("0/1"), "{error}");
    let _studio = connect(&bridge, 0, edit_info("one", 1));
    bridge.wait_for_target(0.0, BridgeTarget::Edit).unwrap();
    bridge
        .wait_for_target(0.0, BridgeTarget::Server)
        .unwrap_err();
}

/// One connection of a Studio can have been told before the place was known.
#[test]
fn a_shared_session_is_told_of_the_studio_and_not_of_its_players() {
    let bridge = fixture();
    let mut edit = edit_info("edit", 20);
    let _first = connect(&bridge, 0, edit.clone());
    edit.team_create = Some(true);
    let _second = connect(&bridge, 1, edit);
    let mut player = play_info("player", "edit", BRIDGE_ROLE_PLAY_CLIENT, "Player1", 20);
    player.team_create = Some(true);
    let _player = connect(&bridge, 0, player);
    let mut told = (bridge.list_bridge_clients().into_iter())
        .map(|client| (client["role"].clone(), client.get("teamCreate").cloned()))
        .collect::<Vec<_>>();
    told.sort_by_key(|(role, _)| role.to_string());
    let wanted = [
        (json!(BRIDGE_ROLE_EDIT), Some(json!(true))),
        (json!(BRIDGE_ROLE_PLAY_CLIENT), None),
    ];
    assert_eq!(told, wanted);
}
