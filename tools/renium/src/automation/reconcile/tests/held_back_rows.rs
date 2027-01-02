//! Seeded stores that the files and Studio both edited since the last sync:
//! what a switch of Studio's panel gives the files is the same read by the
//! instances that differ and from the whole stores.

use super::live_store_edits::edit;
use super::*;
use crate::settings::bytecode::blocks::sim::in_blocks;
use crate::settings::bytecode::for_each_reference_mut;
use crate::settings::equivalence::canonicalize_instances;
use crate::tests::support::{SimRng, run_seeds, told};
use std::sync::atomic::{AtomicUsize, Ordering};

const BLOCK_ROWS: [usize; 4] = [1, 3, 8, 4096];

fn simulate(seed: u64, [read, held]: [&AtomicUsize; 2]) -> Result<(), String> {
    let mut rng = SimRng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let blocks = BLOCK_ROWS[(seed >> 4) as usize % 4];
    let (base, synced) = loop {
        let mut store = changed_instances_store(&mut rng);
        for instance in store.instances.iter_mut().skip(1) {
            if rng.below(6) == 0 && instance.class_name == "Folder" {
                instance.class_name = "ModuleScript".into();
            }
        }
        if let Ok(bytes) = in_blocks(&store, blocks) {
            break (store, bytes);
        }
    };
    let edited = |rng: &mut SimRng, edits: usize| {
        let mut store = base.clone();
        for _ in 0..edits {
            edit(rng.below(8) as u64, rng, &mut store);
        }
        in_blocks(&store, blocks).ok()
    };
    let edits = rng.below(3);
    let (files, studio) = (edited(&mut rng, edits), edited(&mut rng, 1 + edits));
    let (Some(files), Some(studio)) = (files, studio) else {
        return Ok(());
    };
    // A capture names Studio's instances anew where it knows none of them.
    let studio = match rng.below(2) {
        0 => studio,
        _ => named_anew(&studio, blocks).map_err(|error| told(&error))?,
    };
    for switches in [(true, false), (false, true), (true, true)] {
        let sides = [&synced, &files, &studio].map(|side| side.clone().into());
        let given = super::super::held_back::given_both_ways(switches, sides);
        let Some(given) = given.map_err(|error| told(&error))? else {
            continue;
        };
        read.fetch_add(1, Ordering::Relaxed);
        held.fetch_add(usize::from(given[0].1), Ordering::Relaxed);
        // One value may be told under two names.
        let stores = given.map(|(store, _)| -> Result<_> {
            let mut store = decode_settings_bytecode(&store)?;
            canonicalize_instances(&mut store.instances)?;
            Ok(store)
        });
        let [by_rows, whole] = stores.map(|store| store.map_err(|error| told(&error)));
        let (by_rows, whole) = (by_rows?, whole?);
        let place = |row: &SettingsBytecodeInstance| {
            let row = row.bare();
            (row.settings_id, row.name, row.class_name, row.parent_index)
        };
        let is_same = by_rows.instances.len() == whole.instances.len()
            && (0..whole.instances.len()).all(|at| {
                place(&by_rows.instances[at]) == place(&whole.instances[at])
                    && settings_instances_equal(&by_rows, at, &whole, at)
            });
        if !is_same {
            let [base, files, studio] = [&synced, &files, &studio]
                .map(|side| decode_settings_bytecode(side).unwrap_or_default());
            let sides = [
                ("read by rows", &by_rows),
                ("whole", &whole),
                ("last sync", &base),
                ("files", &files),
                ("Studio", &studio),
            ];
            let sides = sides.map(|(how, side)| {
                let rows = side.instances.iter().map(|row| format!("\n    {row:?}"));
                format!("\n  {how}:{}", rows.collect::<String>())
            });
            return Err(format!("{switches:?}: {}", sides.concat()));
        }
    }
    Ok(())
}

fn named_anew(store: &[u8], blocks: usize) -> Result<Vec<u8>> {
    let mut store = decode_settings_bytecode(store)?;
    let below = store
        .instances
        .iter_mut()
        .filter(|row| row.parent_index.is_some());
    let mut named = HashMap::new();
    for (at, row) in below.enumerate() {
        let id = format!("debug:7_{at}");
        named.insert(std::mem::replace(&mut row.settings_id, id.clone()), id);
    }
    for row in &mut store.instances {
        for value in row
            .properties
            .values_mut()
            .chain(row.attributes.values_mut())
        {
            for_each_reference_mut(value, &mut |reference| {
                let id = reference.get("settingsId").and_then(Value::as_str);
                if let Some(id) = id.and_then(|id| named.get(id)) {
                    reference["settingsId"] = json!(id);
                }
            });
        }
    }
    in_blocks(&store, blocks)
}

#[test]
fn seeded_stores_are_held_back_by_rows_as_from_whole_stores() {
    let (read, held) = (AtomicUsize::new(0), AtomicUsize::new(0));
    run_seeds(4_000, |seed, _| simulate(seed, [&read, &held]));
    let (read, held) = (read.into_inner(), held.into_inner());
    // A few chosen ones need not come by as many.
    let chosen = ["RENIUM_SIM_SEED", "RENIUM_SIM_SEEDS"].map(std::env::var_os);
    assert!(
        chosen.iter().any(Option::is_some) || read > 6_000 && held > 3_000,
        "{read} read, {held} held back"
    );
}
