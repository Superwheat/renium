//! What a test with its own saves changes in Studio: how requests are set up,
//! and the checks that keep an unpublished place from its saved data.
use super::engine::only;
use super::flow::{Kind, Trace, Value, decisions, not_followed, trace};
use super::image::PeImage;
use anyhow::{Context, Result};
use std::collections::BTreeSet;

const NO_BODY: u64 = 44;
const UPLOAD: u64 = 46;
const POST: u64 = 47;
const HTTP_GET: u64 = 80;
const URL: u64 = 10002;
const POST_FIELDS: u64 = 10015;
const CUSTOM_REQUEST: u64 = 10036;
/// curl's public option numbers, by the names Studio reports them with.
const OPTIONS: [(&str, u64); 8] = [
    ("CURLOPT_URL", URL),
    ("CURLOPT_PROXY", 10004),
    ("CURLOPT_POSTFIELDS", POST_FIELDS),
    ("CURLOPT_HTTPHEADER", 10023),
    ("CURLOPT_COOKIEFILE", 10031),
    ("CURLOPT_CUSTOMREQUEST", CUSTOM_REQUEST),
    ("CURLOPT_SOCKOPTFUNCTION", 20148),
    ("CURLOPT_OPENSOCKETFUNCTION", 20163),
];
const METHOD_OPTIONS: [u64; 6] = [NO_BODY, UPLOAD, POST, HTTP_GET, POST_FIELDS, CUSTOM_REQUEST];

/// The function that sets one option of a request.
pub(crate) fn request_option(image: &PeImage<'_>) -> Result<usize> {
    let names = OPTIONS
        .iter()
        .map(|(name, option)| (image.text(name), *option))
        .collect::<Vec<_>>();
    let texts = names
        .iter()
        .flat_map(|(texts, _)| texts.iter().copied())
        .collect::<Vec<_>>();
    let used = image.callers(&texts);
    let builders = image
        .users_of_all(&["CURLOPT_URL"])
        .into_iter()
        .map(|builder| {
            let trace = trace(image, builder as u64, &not_followed)
                .context("Studio's request builder cannot be followed")?;
            let named = names
                .iter()
                .filter(|(texts, _)| texts.iter().any(|text| used.contains(&(*text, builder))))
                .map(|(_, option)| *option)
                .collect::<Vec<_>>();
            option_setter(&trace, &named)
        })
        .collect::<Result<Vec<_>>>()?;
    let setter = only("function that sets a request's options", builders)?;
    image.require_executable_rva(setter)?;
    Ok(setter)
}

/// The function that is handed every option this builder names.
fn option_setter(trace: &Trace, named: &[u64]) -> Result<usize> {
    const FEWEST: usize = 4;
    let sent = trace
        .calls()
        .filter_map(|call| {
            Some((
                call.target.constant()? as usize,
                call.arguments[1].constant()?,
            ))
        })
        .collect::<Vec<_>>();
    let setter = only(
        "function that is handed every named option",
        sent.iter().map(|(target, _)| *target).filter(|target| {
            named
                .iter()
                .all(|option| sent.contains(&(*target, *option)))
        }),
    )?;
    anyhow::ensure!(
        named.len() >= FEWEST,
        "Studio names only {} of its request options",
        named.len()
    );
    let mut after_url = sent
        .iter()
        .filter(|(target, _)| *target == setter)
        .skip_while(|(_, option)| *option != URL);
    anyhow::ensure!(
        !after_url.any(|(_, option)| METHOD_OPTIONS.contains(option)),
        "Studio sets a request's method after its URL"
    );
    Ok(setter)
}

/// A jump that decides whether a place without an id is refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PublishCheck {
    pub(crate) jump: usize,
    pub(crate) size: usize,
    /// Whether the refusal is where the jump goes.
    pub(crate) refuses_when_taken: bool,
}

pub(crate) fn publish_checks(image: &PeImage<'_>) -> Result<Vec<PublishCheck>> {
    const REFUSALS: [&str; 2] = [
        "You must publish this place to the web to access DataStore.",
        "You must publish this place to use MemoryStoreService.",
    ];
    let mut checks = Vec::new();
    for refusal in REFUSALS {
        let sites = image.references(&image.text(refusal));
        anyhow::ensure!(
            !sites.is_empty(),
            "Studio does not use its message {refusal:?}"
        );
        for (_, site) in sites {
            let function = image
                .function_of(site)
                .context("Studio's publish message is in no function")?;
            checks.extend(
                checks_before(image, function, site)
                    .with_context(|| format!("The message {refusal:?} at 0x{site:X}"))?,
            );
        }
    }
    Ok(checks)
}

fn checks_before(image: &PeImage<'_>, function: usize, site: usize) -> Result<Vec<PublishCheck>> {
    let trace = trace(image, function as u64, &not_followed).context("cannot be followed")?;
    let deciding =
        decisions(image, function as u64, site as u64).context("is in no readable function")?;
    anyhow::ensure!(!deciding.is_empty(), "has no check before it");
    let number = |value: &Value| {
        value
            .choices()
            .all(|value| matches!(value, Value::Load(_, 8)))
    };
    let place_ids = trace
        .events
        .iter()
        .filter(|event| {
            matches!(&event.kind, Kind::Decision { left, right, test }
                if number(left) && (*test && number(right) || !*test && *right == Value::Const(0)))
        })
        .map(|event| event.at)
        .collect::<BTreeSet<_>>();
    deciding
        .into_iter()
        .map(|(jump, refuses_when_taken)| {
            anyhow::ensure!(
                place_ids.contains(&jump.ip()),
                "is decided by something else than a place id"
            );
            Ok(PublishCheck {
                jump: usize::try_from(jump.ip())?,
                size: jump.len(),
                refuses_when_taken,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::samples::{Addressed, Built, Sample};
    use super::*;
    use iced_x86::code_asm::*;

    #[test]
    fn the_option_setter_is_the_function_every_named_option_goes_to() {
        let named = [
            ("CURLOPT_PROXY", 10004u32),
            ("CURLOPT_HTTPHEADER", 10023),
            ("CURLOPT_CUSTOMREQUEST", 10036),
            ("CURLOPT_URL", 10002),
        ];
        let method_last = [named[0], named[1], named[3], named[2]];
        for (options, found) in [
            (&named[..], true),
            (&method_last, false),
            (&named[1..], false),
        ] {
            let mut sample = Sample::new();
            let [setter, report] = sample.others();
            let texts = options
                .iter()
                .map(|(name, option)| (sample.text(name), *option))
                .collect::<Vec<_>>();
            sample.function(|asm| {
                asm.push(rbx)?;
                asm.sub(rsp, 0x20)?;
                asm.mov(rbx, rcx)?;
                for (text, option) in &texts {
                    let mut set = asm.create_label();
                    asm.mov(edx, *option)?;
                    asm.mov(r8, qword_ptr(rbx + 8))?;
                    asm.mov(rcx, qword_ptr(rbx))?;
                    asm.call(setter)?;
                    asm.test(eax, eax)?;
                    asm.je(set)?;
                    asm.mov(edx, eax)?;
                    asm.lea_at(rcx, *text)?;
                    asm.call(report)?;
                    asm.set_label(&mut set)?;
                }
                asm.mov(edx, 10004)?;
                asm.call(report)?;
                asm.add(rsp, 0x20)?;
                asm.pop(rbx)?;
                asm.ret()
            });
            let setter_found = request_option(&sample.image());
            assert_eq!(setter_found.is_ok(), found, "{setter_found:?}");
            if found {
                assert_eq!(setter_found.unwrap(), setter as usize);
            }
        }
    }

    #[test]
    fn the_check_before_a_refusal_is_the_one_of_the_place_id() {
        type Check = fn(&mut CodeAssembler, u64, u64) -> Built;
        let forms: [(&str, Check, Option<bool>); 3] = [
            (
                "jumps over the refusal",
                |asm, text, refuse| {
                    let mut published = asm.create_label();
                    asm.cmp(qword_ptr(rcx + 0x3b8), 0)?;
                    asm.jne(published)?;
                    asm.lea_at(rdx, text)?;
                    asm.jmp(refuse)?;
                    asm.set_label(&mut published)?;
                    asm.ret()
                },
                Some(false),
            ),
            (
                "jumps to the refusal",
                |asm, text, refuse| {
                    let mut unpublished = asm.create_label();
                    asm.mov(rax, qword_ptr(rcx + 0x3b8))?;
                    asm.test(rax, rax)?;
                    asm.je(unpublished)?;
                    asm.ret()?;
                    asm.set_label(&mut unpublished)?;
                    asm.lea_at(rdx, text)?;
                    asm.jmp(refuse)
                },
                Some(true),
            ),
            (
                "looks at something else",
                |asm, text, refuse| {
                    let mut unpublished = asm.create_label();
                    asm.cmp(dword_ptr(rcx + 8), 1)?;
                    asm.je(unpublished)?;
                    asm.ret()?;
                    asm.set_label(&mut unpublished)?;
                    asm.lea_at(rdx, text)?;
                    asm.jmp(refuse)
                },
                None,
            ),
        ];
        for (name, form, refuses_when_taken) in forms {
            let mut sample = Sample::new();
            let [refuse] = sample.others();
            for refusal in [
                "You must publish this place to the web to access DataStore.",
                "You must publish this place to use MemoryStoreService.",
            ] {
                let text = sample.text(refusal);
                sample.function(|asm| form(asm, text, refuse));
            }
            let checks = publish_checks(&sample.image());
            let Some(refuses_when_taken) = refuses_when_taken else {
                assert!(checks.is_err(), "{name}");
                continue;
            };
            let checks = checks.expect(name);
            assert_eq!(checks.len(), 2, "{name}");
            assert!(
                checks
                    .iter()
                    .all(|check| check.refuses_when_taken == refuses_when_taken),
                "{name}: {checks:?}"
            );
        }
    }
}
