//! What the scopes of a recording mean, in a sentence each.
use serde_json::{Value, json};

/// From Roblox's reference: a page of it, a name and the sentence.
const REFERENCE: &str = include_str!("meanings.tsv");

/// What the reference does not know, or not of Studio.
const OWN: [(&str, &str); 4] = [
    (
        "Qt/$Event",
        "Studio's own window handles an event: its panels, menus and timers. Not the game's",
    ),
    (
        "QtUIThread/UI Task Run",
        "Studio's own window does its work on the main thread. Not the game's",
    ),
    (
        "Scene2D",
        "Draws Roblox's own panels, in Studio those of its window. Not the game's: UI draws the game's interface",
    ),
    (
        "Id_Screen",
        "Flat pictures on the screen: in UI those of the game's interface, in Scene2D those of Roblox's own panels and Studio's",
    ),
];

fn entries() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    let lines = REFERENCE.lines().filter(|line| !line.starts_with('#'));
    lines.filter_map(|line| {
        let mut parts = line.splitn(3, '\t');
        Some((parts.next()?, parts.next()?, parts.next()?))
    })
}

fn own(name: &str) -> Option<&'static str> {
    let bare = name.rsplit('/').next().unwrap_or(name);
    let known = OWN.iter().find(|(own, _)| *own == name || *own == bare);
    known.map(|(_, meaning)| *meaning)
}

/// What a scope means that a recording calls `Group/Name`.
pub(super) fn of(title: &str) -> Option<&'static str> {
    if let Some(meaning) = own(title) {
        return Some(meaning);
    }
    let (group, name) = title.split_once('/')?;
    // A job says in brackets which game it runs for.
    let name = name.split('(').next().filter(|bare| !bare.is_empty())?;
    let known = entries().filter(|(_, known, _)| *known == name);
    let known = Vec::from_iter(known);
    let same = known
        .iter()
        .find(|(page, ..)| page.eq_ignore_ascii_case(group));
    same.or(known.first()).map(|(.., meaning)| *meaning)
}

/// What `rbx perf means` says of the scopes of exactly this name, if it is a
/// name that nobody takes for another word.
pub(crate) fn named(name: &str) -> Option<String> {
    let letters = name.as_bytes().windows(2);
    let joined = |pair: &[u8]| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase();
    if !name.contains('_') && !letters.into_iter().any(joined) {
        return None;
    }
    let own = OWN.iter().filter(|(own, _)| *own == name);
    let own = own.map(|(own, meaning)| format!("{own}: {meaning}"));
    let known = entries().filter(|(_, known, _)| known.rsplit("::").next() == Some(name));
    let known = known.map(|(page, known, meaning)| format!("{page}/{known}: {meaning}"));
    let told = Vec::from_iter(own.chain(known).take(3));
    (!told.is_empty()).then(|| told.join("\n"))
}

/// What every scope means whose name holds one of these words, those of just
/// that name first.
pub(in crate::studio::automation) fn find(words: &[String], top: usize) -> Value {
    let mut found = Vec::new();
    let mut unknown = Vec::new();
    for word in words {
        let bare = word.rsplit('/').next().unwrap_or(word);
        let bare = bare.split('(').next().unwrap_or(bare).to_lowercase();
        let holds = |name: &str| name.to_lowercase().contains(&bare);
        let own = OWN.iter().filter(|(name, _)| holds(name));
        let own = own.map(|(name, meaning)| ((*name).to_owned(), *meaning));
        let known = entries().filter(|(_, name, _)| holds(name));
        let known = known.map(|(page, name, meaning)| (format!("{page}/{name}"), meaning));
        let mut names = Vec::from_iter(own.chain(known));
        names.sort_by_key(|(name, _)| {
            name.rsplit('/').next().map(str::to_lowercase).as_deref() != Some(bare.as_str())
        });
        if bare.is_empty() || names.is_empty() {
            unknown.push(word.clone());
            continue;
        }
        let more = names.len().saturating_sub(top);
        for (name, meaning) in names.into_iter().take(top) {
            found.push(format!("{name}: {meaning}"));
        }
        if more > 0 {
            found.push(format!("{more} more hold {word}: --top N lists them"));
        }
    }
    let mut answer = json!({ "means": found });
    if !unknown.is_empty() {
        answer["unknown"] = json!(format!(
            "{}: Roblox's list of scopes does not have it. A name in quotes is a label that a script gave with debug.profilebegin, one without a group is a script",
            unknown.join(", ")
        ));
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_is_explained_by_its_name() {
        assert!(of("Physics/worldStep").is_some());
        assert_ne!(of("GPU/UI"), None);
        assert!(of("Render/Scene2D").unwrap().contains("Not the game's"));
        assert!(of("Jobs/Heartbeat(Default;Game)").is_some());
        assert_eq!(of("Pets"), None);
        assert!(
            named("updatePerform")
                .unwrap()
                .contains("::updatePerform: ")
        );
        assert!(named("Id_Screen").is_some());
        assert_eq!(named("Physics"), None);
        let found = find(&["scene2d".into(), "myLabel".into()], 5);
        let first = found["means"][0].as_str().unwrap();
        assert!(first.starts_with("Scene2D: "), "{found}");
        assert!(found["unknown"].as_str().unwrap().starts_with("myLabel"));
        // The same name on two pages, and a word that is a name and a part of one.
        let says = |name: &str| of(name).unwrap().split(' ').next().unwrap();
        assert_eq!([says("GPU/Clear"), says("Render/Clear")], ["GPU", "Clears"]);
        let found = find(&["uploadChunk".into()], 5);
        let means = found["means"].as_array().unwrap().iter();
        let names = means.map(|line| line.as_str().unwrap().split(": ").next().unwrap());
        let names = Vec::from_iter(names.map(|name| name.rsplit('/').next().unwrap()));
        assert_eq!(names, ["uploadChunk", "lightingUploadChunk"], "{found}");
        let entries = Vec::from_iter(entries());
        assert!(entries.len() > 1000);
        assert!(entries.iter().all(|(.., text)| !text.contains('\u{2014}')));
    }
}
