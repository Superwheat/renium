//! Where Studio tells a game that its player has a keyboard or a mouse now.
use std::collections::BTreeSet;

use anyhow::Result;

use super::super::arm64_flow::{Source as _, branch_target};
use super::super::probes::{PLATFORM, PLAYS_WITH};
use super::image::{Image, one};
use super::lookup::Build;
use super::panels::Call;

const CLASS: &str = "RBX::UserInputService";

/// The calls that tell so, and for either device where the service keeps
/// whether there is one, beside the function that names the player's platform.
pub(super) fn player_input(build: &Build) -> Result<Vec<Call>> {
    let image = &build.image;
    let platform = build.function(CLASS, PLATFORM)?;
    let (mut calls, mut flags) = (Vec::new(), Vec::new());
    for (what, flag, property) in PLAYS_WITH {
        let told = told(image, build.member(CLASS, property)?.descriptor);
        let kept = one(told.iter().map(|(kept, ..)| *kept), property)?;
        flags.push(Call {
            what: flag.into(),
            at: image.base + kept,
            function: platform,
        });
        calls.extend(told.into_iter().map(|(_, at, function)| Call {
            what: what.into(),
            at,
            function,
        }));
    }
    one(
        calls.iter().map(|call| call.function),
        "function that tells a game what changed",
    )?;
    calls.extend(flags);
    Ok(calls)
}

/// Where code notes a new value and hands this property on: the field it
/// notes it in, the call or the jump in place of one, and what that leads to.
fn told(image: &Image, property: u64) -> Vec<(u64, u64, u64)> {
    const NEAR: u64 = 6;
    let word = |at: u64| image.word(at, 4).map(|word| word as u32);
    let mut slots = BTreeSet::from([property]);
    let pointers = image.pointers_to(&slots).into_iter();
    slots.extend(pointers.map(|(slot, _)| slot));
    let named = image.references(&slots).into_iter().map(|(at, _)| at);
    let told = |site: u64| {
        let notes = (1..=2).filter_map(|back| word(site - back * 4));
        let notes = notes
            .into_iter()
            .find(|word| word & 0xffc0_0000 == 0x3900_0000)?;
        let mut next = (1..=NEAR).map(|on| site + on * 4);
        let (at, function) = next.find_map(|at| Some((at, branch_target(word(at)?, at)?)))?;
        Some((u64::from(notes >> 10 & 0xfff), at, function))
    };
    (named.collect::<BTreeSet<_>>().into_iter())
        .filter_map(told)
        .collect()
}
