//! How Studio's history hears of a teammate's changes, which it takes in
//! without a step of their own. It hears of Renium's the same way.
use anyhow::Result;
use std::collections::BTreeSet;

/// An instance that came, one that goes and a value that changed.
const CHANGES: usize = 3;
/// What the helper's binding has room for.
const LISTENERS: usize = 2;
const TOLD: usize = 5;

/// A table through which Studio tells the service of changes.
#[derive(Clone, Debug, serde::Deserialize, Eq, PartialEq, serde::Serialize)]
pub(super) struct Listener {
    /// Where the service holds it.
    pub offset: u64,
    pub table: u64,
    pub methods: Vec<u64>,
    /// The slots that ask whose a change is. In the first table the one that
    /// hears of values leads.
    pub told: Vec<usize>,
}

/// What a method compares to tell a teammate's change from the user's.
#[derive(
    Clone, Copy, Debug, serde::Deserialize, Eq, Ord, PartialEq, PartialOrd, serde::Serialize,
)]
pub(super) struct Asks {
    /// The function that answers with the place that says whose changes the
    /// current thread makes.
    pub author: u64,
    /// What that place holds for a teammate.
    pub teammate: u32,
}

/// What a method that asks shows of the service.
pub(super) struct Hears {
    pub asks: Asks,
    /// The list of steps, when it puts a teammate's change into the first.
    pub steps: BTreeSet<u64>,
    /// The step of an open recording, when it puts the user's change there.
    pub recording: BTreeSet<u64>,
    /// Whether it hands on what about an instance changed.
    pub value: bool,
}

#[derive(Clone, Debug, serde::Deserialize, Eq, PartialEq, serde::Serialize)]
pub(super) struct HistoryRule {
    pub listeners: Vec<Listener>,
    pub asks: Asks,
    pub steps: u64,
    pub recording: u64,
}

impl HistoryRule {
    /// The rule that every method of these tables, each with its place in the
    /// service, follows when `hears` finds it to ask whose a change is.
    pub fn of(
        tables: impl IntoIterator<Item = (u64, u64, Vec<u64>)>,
        hears: impl Fn(u64, u64) -> Option<Hears>,
    ) -> Result<Self> {
        let mut rules = BTreeSet::new();
        let [mut steps, mut recordings] = [const { BTreeSet::new() }; 2];
        let mut values = 0;
        let mut listeners = tables
            .into_iter()
            .map(|(offset, table, methods)| {
                let mut told = Vec::new();
                for (slot, method) in methods.iter().enumerate() {
                    let Some(heard) = hears(offset, *method) else {
                        continue;
                    };
                    rules.insert(heard.asks);
                    let value = offset == 0 && heard.value;
                    told.insert(if value { 0 } else { told.len() }, slot);
                    values += usize::from(value);
                    if offset == 0 {
                        recordings.extend(heard.recording);
                    }
                    // The method for values starts from the last step.
                    if offset == 0 && !value {
                        steps.extend(heard.steps);
                    }
                }
                Listener {
                    offset,
                    table,
                    methods,
                    told,
                }
            })
            .filter(|listener| !listener.told.is_empty())
            .collect::<Vec<_>>();
        listeners.sort_by_key(|listener| listener.offset);
        let main = listeners.first();
        anyhow::ensure!(
            [rules.len(), steps.len(), recordings.len(), values] == [1; 4]
                && main.is_some_and(|main| main.offset == 0 && main.told.len() >= CHANGES)
                && listeners.len() <= LISTENERS
                && listeners.iter().all(|listener| listener.told.len() <= TOLD),
            "Studio's history hears of changes another way: {rules:x?} {steps:x?} {recordings:x?} {listeners:x?}"
        );
        Ok(Self {
            listeners,
            asks: rules.pop_first().unwrap(),
            steps: steps.pop_first().unwrap(),
            recording: recordings.pop_first().unwrap(),
        })
    }

    /// The functions a running Studio must still have as its file does.
    pub fn functions(&self) -> impl Iterator<Item = u64> {
        let told = (self.listeners.iter())
            .flat_map(|listener| listener.told.iter().map(|slot| listener.methods[*slot]));
        std::iter::once(self.asks.author).chain(told)
    }

    /// Fills in the part of a helper's binding that says all this.
    pub fn bind(&self, author: u64, binding: &mut [u8]) -> Result<()> {
        binding[40..44].copy_from_slice(&self.asks.teammate.to_le_bytes());
        binding[48..56].copy_from_slice(&author.to_le_bytes());
        let word = |word: u64| anyhow::Ok(u16::try_from(word)?.to_le_bytes());
        binding[72..74].copy_from_slice(&word(self.steps)?);
        binding[74..76].copy_from_slice(&word(self.recording)?);
        for (listener, bytes) in (self.listeners.iter()).zip(binding[56..].chunks_exact_mut(8)) {
            bytes[..2].copy_from_slice(&word(listener.offset)?);
            bytes[2] = u8::try_from(listener.methods.len())?;
            for (slot, byte) in listener.told.iter().zip(&mut bytes[3..]) {
                *byte = u8::try_from(*slot)?;
            }
        }
        Ok(())
    }
}
