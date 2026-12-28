//! How Studio on a Mac posts to Roblox and reads the answer, found from the
//! function behind `DataModel.HttpPostAsync`.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::super::arm64_flow::{Flow, Root, Source, Value, branch_target};
use super::image::{Image, one};
use super::*;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Post {
    /// What makes a request, sends it with a body and takes it apart, and what
    /// views the bytes of a response.
    pub functions: [u64; 4],
    /// Where the error of a refused request keeps its response.
    pub response: u64,
}

pub(super) fn post(image: &Image, member: u64) -> Result<Post> {
    // It hands copies of its texts on to what sends them.
    let senders = image.callees(member).into_iter().chain([member]);
    let found = senders.filter_map(|sender| sent(image, sender));
    let found = found.collect::<Vec<_>>();
    let [([construct, send, destroy], answer)] = found[..] else {
        bail!("Studio posts to Roblox in {} functions", found.len());
    };
    let views = calls_on_first(image, answer)?.into_iter();
    let views = views.filter_map(|(offset, function)| (offset == 0).then_some(function));
    let view = one(views, "What views a response")?;

    let refusals = image.types("http_status_error", |name| name == "RBX::http_status_error");
    let tables = image.tables(&refusals.into_keys().collect());
    let table = one(tables.iter().map(|table| table.0), "A refusal's methods")?;
    let release = image.pointer(table).context("A refusal has no methods")?;
    let kept = calls_on_first(image, release)?.into_iter();
    let kept = kept.filter_map(|(offset, _)| u64::try_from(offset).ok().filter(|at| *at > 0));
    Ok(Post {
        functions: [construct, send, destroy, view],
        response: one(kept, "The response a refusal keeps")?,
    })
}

/// What makes, sends and takes apart the request of a function that gets an
/// address, a body, its type and the request's own type after the place, and
/// what reads the answer.
fn sent(image: &Image, sender: u64) -> Option<([u64; 3], u64)> {
    const REQUEST: u32 = 0x9100_03e0; // add x0, sp, #offset
    let [url, body, kind, asked] = [1, 2, 3, 4].map(|index| Some(Value::argument(index)));
    let [no, yes] = [0, 1].map(|number| Some(Value::constant(number)));
    let mut flow = Flow::new(image);
    let mut answers = BTreeSet::new();
    let outcome = flow.run(sender, &[], &mut |flow, call, state| {
        let given = call.arguments.iter().flatten();
        let given = given.filter(|value| value.root == Root::Stack);
        let held = given.filter_map(|at| flow.known(flow.load(state, *at, 8)?));
        answers.extend(held.filter(|word| image.is_code(*word)));
        false
    })?;
    let answer = one(answers, "answer").ok()?;
    let send = outcome
        .calls
        .iter()
        .find(|call| call.arguments[1..3] == [body, kind] && call.arguments[5..7] == [no, yes])?;
    let construct = outcome.calls.iter().find(|call| {
        call.arguments[0] == send.arguments[0] && call.arguments[1..4] == [url, asked, no]
    })?;

    let code = Source::function(image, sender)?;
    let words = code.as_chunks::<4>().0.iter();
    let words = words
        .map(|word| u32::from_le_bytes(*word))
        .collect::<Vec<_>>();
    let before = &words[..((send.site - sender) / 4) as usize];
    let request = before.iter().rfind(|word| *word & 0xffc0_03ff == REQUEST)?;
    let [construct, send] = [flow.known(construct.target?)?, flow.known(send.target?)?];
    let destroys = words.array_windows().enumerate();
    let destroys = destroys.filter_map(|(index, [given, called])| {
        let at = sender + index as u64 * 4 + 4;
        (given == request && called >> 31 == 1).then(|| branch_target(*called, at))?
    });
    let destroys = destroys.filter(|function| ![construct, send].contains(function));
    let destroy = one(destroys, "destructor").ok()?;
    Some(([construct, send, destroy], answer))
}

/// What a function calls on its first argument, and how far into that.
fn calls_on_first(image: &Image, function: u64) -> Result<BTreeSet<(i64, u64)>> {
    let mut flow = Flow::new(image);
    let outcome = flow
        .run(function, &[], &mut |_, _, _| false)
        .with_context(|| format!("Studio's function at {function:#x} cannot be followed"))?;
    let calls = outcome.calls.iter().filter_map(|call| {
        let given = call.arguments[0].filter(|given| given.root == Value::argument(0).root)?;
        Some((given.offset, flow.known(call.target?)?))
    });
    Ok(calls.collect())
}

#[cfg(test)]
mod tests {
    use super::super::super::arm64_flow::assembly::*;
    use super::super::image::sample::Sample;
    use super::*;

    #[test]
    fn a_mac_studio_answers_what_its_requests_say() {
        assert!(
            Command::new(concat!(env!("OUT_DIR"), "/renium-requests-test"))
                .status()
                .expect("run macOS request test")
                .success()
        );
    }

    #[test]
    fn a_post_is_followed_from_its_texts_to_its_answer() {
        // Whether the sender gets the texts through another function, whether it
        // takes the request apart by a function, and the number of its last flag.
        for (handed_on, destroyed, last, is_found) in [
            (true, true, 1, true),
            (false, true, 1, true),
            (true, false, 1, false),
            (true, true, 0, false),
        ] {
            let mut sample = Sample::new();
            let [construct, send, destroy, view, tell, release] =
                [(); 6].map(|()| sample.function(|_| vec![RET]));
            let answer = sample.function(|at| {
                let mut code = vec![mov(19, 2), skip_zero(0, 4), call(at + 8, view)];
                code.extend([mov(1, 0), jump(at + 16, at + 20)]);
                code.extend([mov(0, 19), call(at + 24, tell), RET]);
                code
            });
            let sender = sample.function(|at| {
                let mut code = vec![sub(SP, SP, 0x100), mov(20, 2), mov(19, 3)];
                code.extend([add(0, SP, 0x40), mov(2, 4), set(3, 0)]);
                code.push(call(at + 24, construct));
                code.extend(address(8, at + 28, answer));
                code.extend([store(8, SP, 0), add(0, SP, 0x40), add(4, SP, 0)]);
                code.extend([mov(1, 20), mov(2, 19), set(5, 0), set(6, last)]);
                code.push(call(at + 64, send));
                if destroyed {
                    code.extend([add(0, SP, 0x40), call(at + 72, destroy)]);
                }
                code.extend([add(SP, SP, 0x100), RET]);
                code
            });
            let member = if handed_on {
                sample.function(|at| vec![call(at, sender), RET])
            } else {
                sender
            };
            let refusal = sample.class("N3RBX17http_status_errorE", &[]);
            let releases = sample.function(|at| {
                vec![
                    mov(19, 0),
                    add(0, 0, 0x10),
                    call(at + 8, release),
                    mov(0, 19),
                    jump(at + 16, release),
                ]
            });
            sample.table(refusal, 0, &[releases]);
            let found = post(&sample.image(), member);
            let expected = Post {
                functions: [construct, send, destroy, view],
                response: 0x10,
            };
            assert_eq!(found.ok(), is_found.then_some(expected));
        }
    }
}
