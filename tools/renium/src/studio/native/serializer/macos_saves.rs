//! What a test with its own saves changes in Studio on a Mac: where a request
//! gets its options, and the checks that keep an unpublished place from its
//! saved data. The processes of a test take both over from their editor.
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use super::super::arm64_flow::{
    Flow, Outcome, Root, Source, Value, branch_target, conditional_target, traps,
};
use super::super::save_requests::{OPTIONS, REFUSALS, option_setter};
use super::image::{Image, one};
use super::panels::{Call, users};
use super::*;

const SAVES_REQUEST: u32 = 12;
const NOP: u32 = 0xd503_201f;
/// A jump to where a register says; a return differs by one bit that this leaves out.
const JUMP: u32 = 0xd61f_0000;
const RETURN_OR_JUMP: u32 = 0xffbf_fc1f;

/// A branch that refuses a place without an id, and what lets it pass instead.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Check {
    pub at: u64,
    refuses: u32,
    passes: u32,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Saves {
    pub request: Call,
    pub checks: Vec<Check>,
}

pub(super) fn saves(image: &Image) -> Result<Saves> {
    Ok(Saves {
        request: request(image)?,
        checks: checks(image)?,
    })
}

/// Where the function that sets one option of a request hands it on, with
/// whatever its caller gave beside the option.
fn request(image: &Image) -> Result<Call> {
    let texts = OPTIONS.map(|(name, _)| image.strings(name));
    let builders = users(image, texts);
    let setters = builders[0].iter().map(|builder| {
        let mut flow = Flow::new(image);
        let made = flow
            .run(*builder, &[], &mut |_, _, _| false)
            .context("Studio's request builder cannot be followed")?;
        let sent = made.calls.iter().filter_map(|call| {
            Some((
                flow.known(call.target?)?,
                flow.known(call.arguments[1]?)? & u64::from(u32::MAX),
            ))
        });
        let named = OPTIONS.iter().zip(&builders);
        let named = named.filter(|(_, builders)| builders.contains(builder));
        let named = named.map(|((_, option), _)| *option).collect::<Vec<_>>();
        option_setter(&sent.collect::<Vec<_>>(), &named)
    });
    let setter = one(
        setters.collect::<Result<Vec<_>>>()?,
        "function that sets a request's options",
    )?;
    let mut flow = Flow::new(image);
    let hands_on = flow
        .run(setter, &[], &mut |_, _, _| false)
        .context("Studio's request function cannot be followed")?;
    let rest = Value {
        root: Root::Stack,
        offset: 0,
    };
    let given = [Value::argument(0), Value::argument(1), rest].map(Some);
    let calls = hands_on
        .calls
        .iter()
        .filter(|call| call.arguments[..3] == given)
        .filter_map(|call| Some((call.site, flow.known(call.target?)?)))
        .collect::<BTreeMap<_, _>>();
    let at = one(
        calls.keys().copied(),
        "call that hands on a request's option",
    )?;
    Ok(Call {
        what: "request".into(),
        at,
        function: calls[&at],
    })
}

fn checks(image: &Image) -> Result<Vec<Check>> {
    let throwers = Throwers {
        image,
        known: RefCell::default(),
    };
    let mut checks = Vec::new();
    for refusal in REFUSALS {
        let uses = image.references(&image.strings(refusal));
        anyhow::ensure!(
            !uses.is_empty(),
            "Studio does not use its message {refusal:?}"
        );
        for (at, text) in uses {
            let check = check(&throwers, at, text);
            checks.push(check.with_context(|| format!("The message {refusal:?} at {at:#x}"))?);
        }
    }
    Ok(checks)
}

/// The functions that never return, which a compiler puts at the end of code.
struct Throwers<'a> {
    image: &'a Image,
    known: RefCell<HashMap<u64, bool>>,
}

impl Throwers<'_> {
    fn has(&self, function: u64) -> bool {
        const STEPS: usize = 500;
        if let Some(throws) = self.known.borrow().get(&function) {
            return *throws;
        }
        let run = Flow::new(self.image)
            .within(STEPS)
            .run(function, &[], &mut |_, _, _| false);
        let throws = run.is_some_and(|run| run.exit.is_none());
        self.known.borrow_mut().insert(function, throws);
        throws
    }

    /// What a function does up to where it throws.
    fn run(&self, function: u64, mut flow: Flow<'_>) -> Result<Outcome> {
        flow.run(function, &[], &mut |flow, call, _| {
            let target = call.target.and_then(|target| flow.known(target));
            target.is_some_and(|target| self.has(target))
        })
        .context("cannot be followed")
    }
}

/// The branch right before a refusal, which has to be about a number of 8 bytes
/// that is 0 in an unpublished place.
fn check(throwers: &Throwers<'_>, refusal: u64, text: u64) -> Result<Check> {
    let image = throwers.image;
    let function = image.containing(refusal).context("is in no function")?;
    let refused = |outcome: &Outcome| {
        let mut calls = outcome.calls.iter();
        calls.any(|call| {
            call.site > refusal && call.arguments.contains(&Some(Value::constant(text)))
        })
    };
    let plain = throwers.run(function, Flow::new(image))?;
    let with = |place, id| {
        let flow = Flow::new(image).assume(place, id);
        throwers
            .run(function, flow)
            .is_ok_and(|outcome| refused(&outcome))
    };
    let mut numbers = plain.tested.iter().filter(|(_, size)| *size == 8);
    anyhow::ensure!(
        numbers.any(|(place, _)| with(*place, 0) && !with(*place, 1)),
        "is decided by something else than a place id"
    );

    let code = Source::function(image, function).context("is in no readable function")?;
    let words = code.as_chunks::<4>().0.iter();
    let words = words
        .map(|word| u32::from_le_bytes(*word))
        .collect::<Vec<_>>();
    let address = |index: usize| function + index as u64 * 4;
    let index = |address: u64| {
        let index = address.checked_sub(function)? / 4;
        (index < words.len() as u64).then_some(index as usize)
    };
    let next = |at: usize| {
        let (word, here) = (words[at], address(at));
        if let Some(taken) = conditional_target(word, here) {
            return vec![index(taken), index(here + 4)];
        }
        match branch_target(word, here) {
            Some(to) if word >> 31 == 0 => vec![index(to)],
            Some(to) if throwers.has(to) => Vec::new(),
            _ if traps(word) || word & RETURN_OR_JUMP == JUMP => Vec::new(),
            _ => vec![index(here + 4)],
        }
    };
    let mut leads = vec![false; words.len()];
    leads[index(refusal).context("is outside its function")?] = true;
    let is_led = |leads: &[bool], to: &Option<usize>| to.is_some_and(|to| leads[to]);
    loop {
        let found = (0..words.len()).rev().filter(|at| !leads[*at]);
        let mut found = found.filter(|at| {
            let next = next(*at);
            !next.is_empty() && next.iter().all(|to| is_led(&leads, to))
        });
        let Some(at) = found.next() else { break };
        leads[at] = true;
    }
    let decides = (0..words.len()).filter_map(|at| {
        let taken = conditional_target(words[at], address(at))?;
        let [taken_leads, next_leads] =
            [index(taken), index(address(at) + 4)].map(|to| is_led(&leads, &to));
        (taken_leads != next_leads).then_some((at, taken, taken_leads))
    });
    let decides = decides.collect::<Vec<_>>();
    let [(at, taken, refuses_when_taken)] = decides[..] else {
        bail!("has {} branches before it", decides.len());
    };
    let past = ((taken - address(at)) / 4) as u32 & 0x03ff_ffff;
    Ok(Check {
        at: address(at),
        refuses: words[at],
        passes: if refuses_when_taken {
            NOP
        } else {
            0x1400_0000 | past
        },
    })
}

/// The port that this Studio's saves go to instead of Roblox.
pub(crate) fn separate_saves_port(pid: u32) -> Result<Option<u16>> {
    let [port, _] = ask_helper(pid, SAVES_REQUEST, 0, [0; 2], &[0; 16], &[])?;
    Ok(Some(u16::try_from(port)?).filter(|port| *port != 0))
}

/// `closed` is the experience a test may not save to.
pub(crate) fn separate_saves(
    pid: u32,
    test: Option<u32>,
    port: u16,
    token: &str,
    closed: Option<i64>,
) -> Result<()> {
    super::super::probes::run(pid, "", NativeOperation::SeparateSaves)?;
    let build = lookup::Build::of(&process_executable_path(pid)?)?;
    let Saves { request, checks } = build.saves()?;
    let id = build.image.uuid.map(|byte| format!("{byte:02x}")).concat();
    let closed = closed.map_or_else(|| "-".into(), |experience| experience.to_string());
    let rva = |address| address - build.image.base;
    let mut order = format!(
        "{id} {port} {token} {closed} {:x} {:x}",
        rva(request.at),
        rva(request.function)
    );
    for check in checks {
        let Check {
            at,
            refuses,
            passes,
        } = check;
        order += &format!(" {:x} {refuses:x} {passes:x}", rva(at));
    }
    let pid = test.unwrap_or(pid);
    ask_helper(pid, SAVES_REQUEST, 1, [0; 2], &[0; 16], order.as_bytes()).map(drop)
}

pub(crate) fn restore_saves(pid: u32) -> Result<()> {
    ask_helper(pid, SAVES_REQUEST, 2, [0; 2], &[0; 16], &[]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::super::super::arm64_flow::assembly::*;
    use super::super::image::sample::Sample;
    use super::*;

    #[test]
    fn a_mac_studio_led_to_the_copy_sends_everything_else_as_before() {
        assert!(
            Command::new(concat!(env!("OUT_DIR"), "/renium-saves-test"))
                .status()
                .expect("run macOS separate saves test")
                .success()
        );
    }

    #[test]
    fn a_request_is_led_away_where_every_named_option_passes() {
        let named = [OPTIONS[1], OPTIONS[3], OPTIONS[5], OPTIONS[0]];
        let method_last = [named[0], named[1], named[3], named[2]];
        for (options, rest, is_found) in [
            (&named[..], 0x20, true),
            (&named, 0x18, false),
            (&method_last, 0x20, false),
            (&named[1..], 0x20, false),
        ] {
            let mut sample = Sample::new();
            let [hand_on, report] = [(); 2].map(|()| sample.function(|_| vec![RET]));
            let setter = sample.function(|at| {
                vec![
                    sub(SP, SP, 0x20),
                    add(2, SP, rest),
                    call(at + 8, hand_on),
                    add(SP, SP, 0x20),
                    RET,
                ]
            });
            let texts = options.iter().map(|(name, _)| sample.text(name));
            let texts = texts.collect::<Vec<_>>();
            sample.function(|at| {
                let mut code = vec![mov(19, 0)];
                for ((_, option), text) in options.iter().zip(texts) {
                    code.extend([mov(0, 19), set(1, *option as u32)]);
                    code.push(call(at + code.len() as u64 * 4, setter));
                    code.extend(address(1, at + code.len() as u64 * 4, text));
                    code.push(call(at + code.len() as u64 * 4, report));
                }
                code.push(RET);
                code
            });
            let found = request(&sample.image());
            assert_eq!(found.is_ok(), is_found, "{found:?}");
            if let Ok(found) = found {
                assert_eq!((found.at, found.function), (setter + 8, hand_on));
            }
        }
    }

    #[test]
    fn a_place_passes_the_branch_that_asks_for_its_id() {
        const ID: u32 = 0x3a0;
        // Each refuses with a call of the text, or goes on; the number is where
        // its branch stands and what is there for a test.
        type Form = fn(u64, [u32; 2], u64, u64) -> Vec<u32>;
        let forms: [(&str, Form, Option<(u64, u32)>); 5] = [
            (
                "goes on over the refusal",
                |at, text, refuse, _| {
                    let refuses = [text[0], text[1], call(at + 16, refuse), RET];
                    [&[load(8, 0, ID), skip_nonzero(8, 4)], &refuses[..], &[RET]].concat()
                },
                Some((4, jump(0, 20))),
            ),
            (
                "refuses at its end, after another one",
                |at, text, refuse, throw| {
                    let null = [skip_zero(0, 3), load(8, 0, ID), skip_zero(8, 2), RET];
                    let throws = call(at + 16, throw);
                    let refuses = [text[0], text[1], call(at + 28, refuse), RET];
                    [&null, &[throws][..], &refuses].concat()
                },
                Some((8, NOP)),
            ),
            (
                "asks for something else",
                |at, text, refuse, _| {
                    let refuses = [text[0], text[1], call(at + 16, refuse), RET];
                    [
                        &[load_byte(8, 0, ID), skip_nonzero(8, 4)],
                        &refuses[..],
                        &[RET],
                    ]
                    .concat()
                },
                None,
            ),
            (
                "refuses a place with an id",
                |at, text, refuse, _| {
                    let refuses = [text[0], text[1], call(at + 16, refuse), RET];
                    [&[load(8, 0, ID), skip_zero(8, 4)], &refuses[..], &[RET]].concat()
                },
                None,
            ),
            (
                "always refuses",
                |at, text, refuse, _| vec![text[0], text[1], call(at + 8, refuse), RET],
                None,
            ),
        ];
        for (name, form, expected) in forms {
            let mut sample = Sample::new();
            let refuse = sample.function(|_| vec![RET]);
            let throw = sample.function(|at| vec![call(at, refuse)]);
            let functions = REFUSALS.map(|refusal| {
                let text = sample.text(refusal);
                let length = form(0, [0; 2], 0, 0).len();
                let before = (0..length)
                    .position(|index| form(0, [1, 2], 0, 0)[index] == 1)
                    .unwrap() as u64;
                sample.function(|at| form(at, address(1, at + before * 4, text), refuse, throw))
            });
            let found = checks(&sample.image());
            let Some((at, passes)) = expected else {
                assert!(found.is_err(), "{name}: {found:?}");
                continue;
            };
            let found = found.expect(name);
            let found = found.iter().map(|check| (check.at, check.passes));
            assert_eq!(
                found.collect::<Vec<_>>(),
                functions.map(|function| (function + at, passes)),
                "{name}"
            );
        }
    }
}
