use super::*;

fn example() -> Manifest {
    serde_json::from_value(json!({
        "schemaVersion":1,"name":"example-workflow","version":"0.1.0","description":"Example",
        "executable":{"default":["bin/example"]},"commands":{"inspect":{"description":"Inspect",
        "arguments":[{"name":"count","type":"integer","description":"Count","default":3},{"name":"enabled","type":"boolean","description":"Enable"},{"name":"label","type":"string","description":"Label","required":true}]}}
    })).unwrap()
}

#[test]
fn invalid_manifests_never_reach_execution() {
    for name in ["../escape", "Status", "status", "studio-status", "help"] {
        let mut manifest = example();
        manifest.name = name.into();
        assert!(manifest::validate(&manifest).is_err(), "{name}");
    }
    let mut manifest = example();
    manifest.commands.get_mut("inspect").unwrap().arguments[0].default = Some(json!("bad"));
    assert!(manifest::validate(&manifest).is_err());
    let mut manifest = example();
    manifest
        .executable
        .insert("default".into(), vec!["../escape".into()]);
    assert!(manifest::validate(&manifest).is_err());
}

#[test]
fn registration_and_resource_names_cannot_escape_the_registry() {
    for name in ["../one", "a/b", "C:\\one", "", "a.b"] {
        assert!(registration_path(Path::new("test"), name).is_err());
    }
}

#[test]
fn concurrent_claims_have_one_winner_and_corrupt_records_stay_quarantined() {
    let root = crate::tests::support::temp_dir("plugin-claim-race");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
    let claims = std::thread::scope(|scope| {
        let workers = (0..16)
            .map(|index| {
                let barrier = barrier.clone();
                let root = &root;
                scope.spawn(move || {
                    barrier.wait();
                    lease::Registry::new(root.join("leases")).acquire(
                        "studio-place-1",
                        "example",
                        &format!("task-{index}"),
                        root,
                    )
                })
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .filter_map(|worker| worker.join().unwrap().ok())
            .collect::<Vec<_>>()
    });
    assert_eq!(claims.len(), 1);
    fs::write(root.join("leases/studio-place-1.json"), b"{broken").unwrap();
    let registry = lease::Registry::new(root.join("leases"));
    assert!(
        registry
            .acquire("studio-place-1", "example", "other", &root)
            .is_err()
    );
    assert!(registry.verify("studio-place-1", None).is_err());
    fs::remove_dir_all(root).unwrap();
}
