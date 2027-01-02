//! The UniqueId of the instance Studio gave each debug id, as its captures
//! told them. A store names its instances by the one; an instance that left
//! is known by the other alone.

use std::collections::HashMap;
use std::sync::Mutex;

use ahash::AHashMap;
use rayon::prelude::*;
use rbx_dom_weak::types::UniqueId;
use serde_json::Value;

use crate::snapshot::types::{ExportedSnapshotParts, NativeSettingsValue};
use crate::system::LockRecover;

/// A debug id by the number Studio made it of.
pub(crate) fn debug_number(debug_id: &str) -> Option<u64> {
    let (scope, number) = debug_id.split_once('_')?;
    let (scope, number) = (scope.parse::<u32>().ok()?, number.parse::<u32>().ok()?);
    Some(u64::from(scope) << 32 | u64::from(number))
}

/// The ids of each of the instances of `parts` that has both.
pub(crate) fn told(parts: &ExportedSnapshotParts) -> Vec<(u64, UniqueId)> {
    let natives = parts.native_properties_by_instance.as_deref();
    (parts.instances.par_iter().enumerate())
        .filter_map(|(at, instance)| {
            let native = || {
                let mut properties = natives?.get(at)?.iter();
                properties.find_map(|property| match &property.value {
                    NativeSettingsValue::UniqueId(id) if property.name == "UniqueId" => {
                        Some(id.as_str())
                    }
                    _ => None,
                })
            };
            let id = unique_id_text(&instance.properties).or_else(native)?;
            Some((
                debug_number(instance.debug_id.as_deref()?)?,
                id.parse().ok()?,
            ))
        })
        .collect()
}

pub(crate) fn unique_id_text(properties: &serde_json::Map<String, Value>) -> Option<&str> {
    properties.get("UniqueId")?.get("value")?.as_str()
}

/// The ids told of each service.
type ToldOfServices = HashMap<String, AHashMap<u64, UniqueId>>;

/// What the captures of each service of each Edit runtime told.
#[derive(Default)]
pub(crate) struct CapturedIdentities(Mutex<HashMap<String, ToldOfServices>>);

impl CapturedIdentities {
    /// Takes what a capture of `service` told, which took all of it where
    /// `whole`. The instances that left stay known until they outnumber
    /// those that stand there; `connected` says of which other runtimes any do.
    pub(crate) fn learn(
        &self,
        (runtime, service): (&str, &str),
        told: Vec<(u64, UniqueId)>,
        whole: bool,
        connected: impl Fn(&str) -> bool,
    ) {
        let mut runtimes = self.0.lock_recover();
        runtimes.retain(|other, _| other == runtime || connected(other));
        let known = (runtimes.entry(runtime.to_string()).or_default())
            .entry(service.to_string())
            .or_default();
        if whole && known.len() > 2 * told.len() {
            known.clear();
        }
        known.extend(told);
    }

    pub(crate) fn forget(&self, runtime: &str) {
        self.0.lock_recover().remove(runtime);
    }

    /// The debug id of the instance in `service` that has the UniqueId `id`.
    pub(crate) fn debug_id(&self, runtime: &str, service: &str, id: &str) -> Option<String> {
        let id = id.parse::<UniqueId>().ok()?;
        let runtimes = self.0.lock_recover();
        let known = runtimes.get(runtime)?.get(service)?;
        let (number, _) = known.iter().find(|(_, known)| **known == id)?;
        Some(format!("{}_{}", number >> 32, number & u64::from(u32::MAX)))
    }

    /// The UniqueId of the instance of each of `ids` in `service`.
    pub(crate) fn of(&self, runtime: &str, service: &str, ids: &[u64]) -> Vec<Option<UniqueId>> {
        let runtimes = self.0.lock_recover();
        let known = (runtimes.get(runtime)).and_then(|services| services.get(service));
        ids.iter()
            .map(|id| known.and_then(|known| known.get(id)).copied())
            .collect()
    }
}

#[test]
fn an_instance_that_left_is_known_until_more_left_than_stayed() {
    let told = |numbers: std::ops::Range<u32>| {
        let ids = numbers.map(|number| {
            let debug_id = debug_number(&format!("3_{number}")).unwrap();
            (debug_id, UniqueId::new(number, 1, 1))
        });
        ids.collect::<Vec<_>>()
    };
    let known = CapturedIdentities::default();
    let knows = |runtime: &str, number: u32| {
        let id = UniqueId::new(number, 1, 1);
        let debug_id = known.debug_id(runtime, "Workspace", &id.to_string());
        let of = known.of(runtime, "Workspace", &[told(number..number + 1)[0].0]);
        assert_eq!(debug_id.is_some(), of == [Some(id)]);
        debug_id.is_some_and(|debug_id| debug_id == format!("3_{number}"))
    };
    let (one, two) = (("one", "Workspace"), ("two", "Workspace"));
    known.learn(one, told(0..10), true, |_| true);
    known.learn(two, told(0..1), true, |_| true);
    known.learn(one, told(5..10), true, |_| true);
    assert!(knows("one", 0) && knows("one", 9) && knows("two", 0));
    known.learn(one, told(9..10), false, |_| true);
    assert!(knows("one", 0));
    known.learn(one, told(9..10), true, |_| false);
    assert!(!knows("one", 0) && knows("one", 9) && !knows("two", 0));
}
