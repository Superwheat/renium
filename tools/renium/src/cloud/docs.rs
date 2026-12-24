use std::cmp::Reverse;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rbx_reflection::PropertyTag;
use regex::Regex;
use serde_json::Value;

use crate::bytecode::closest_property_names;
use crate::system::files::atomic_write_file;

const SITE: &str = "https://create.roblox.com";
const INDEX: &str = "/docs/reference/engine/llms.txt";
const PAGES: &str = "/docs/llms-full.txt";
const PAGE: &str = "<document url=\"";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const OVERVIEW_LIMIT: usize = 1500;
const TEXT_LIMIT: usize = 4000;
const LISTED_MEMBERS: usize = 80;
const LISTED_OWNERS: usize = 20;

static MARKUP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        !?\[([^\]]*)\]\((?:[/\#.]|https?:)[^)\s]*\)
        | `(?:Class|Datatype|Library|Global\.\w+)\.([^`|]+)(?:\|[^`]*)?`
        | `(Enum\.[^`|]+)\|[^`]*`",
    )
    .expect("the pattern is valid")
});

#[derive(Clone, Copy)]
struct Page<'a> {
    path: &'a str,
    title: &'a str,
    body: &'a str,
}

struct Member<'a> {
    page: Page<'a>,
    title: String,
    blocks: Vec<&'a str>,
}

pub(crate) fn library() -> Result<String> {
    let file = crate::app::update::user_data_dir()?
        .join("cache")
        .join("roblox-docs.txt");
    kept_for_a_day(&file, || {
        download().context("Roblox's documentation could not be read")
    })
}

fn download() -> Result<String> {
    let mut text = String::new();
    for path in [INDEX, PAGES] {
        super::agent()
            .get(&format!("{SITE}{path}"))
            .call()?
            .into_reader()
            .read_to_string(&mut text)?;
    }
    ensure!(text.contains(PAGE), "{SITE} sent no documentation pages");
    Ok(text.replace('\r', ""))
}

fn kept_for_a_day(file: &Path, download: impl FnOnce() -> Result<String>) -> Result<String> {
    let fresh = fs::metadata(file)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|written| written.elapsed().is_ok_and(|age| age < DAY));
    if fresh && let Ok(text) = fs::read_to_string(file) {
        return Ok(text);
    }
    let text = download()?;
    let _ = atomic_write_file(file, text.as_bytes());
    Ok(text)
}

pub(crate) fn lookup(topic: &str, library: &str) -> Result<String> {
    let index = library.split(PAGE).next().unwrap_or_default();
    let pages = pages(library);
    let engine = pages
        .iter()
        .copied()
        .filter(|page| page.path.contains("/reference/engine/"))
        .collect::<Vec<_>>();
    let guides = pages
        .iter()
        .copied()
        .filter(|page| !page.path.contains("/reference/") && !page.path.contains("/legacy/"))
        .collect::<Vec<_>>();
    let members = engine
        .iter()
        .flat_map(|page| members(*page, &blocks(page.body)))
        .collect::<Vec<_>>();
    let members = members.iter().collect::<Vec<_>>();
    let types = |name: &str| {
        let name = if name == "game" { "DataModel" } else { name };
        named(&engine, name, |page| page.title)
    };

    let spaced = topic.contains(char::is_whitespace);
    let asked = topic.split_whitespace().collect::<Vec<_>>();
    let is_member = |name: &&str| name.contains(['.', ':']);
    if spaced
        && asked.iter().any(is_member)
        && asked
            .iter()
            .all(|name| is_member(name) || !types(name).is_empty())
    {
        let found = asked.iter().map(|name| lookup(name, library));
        return Ok(found.collect::<Result<Vec<_>>>()?.join("\n\n"));
    }
    let mut names = topic
        .split('(')
        .next()
        .unwrap_or_default()
        .split(|letter: char| letter.is_whitespace() || matches!(letter, '.' | ':'))
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>();
    if names.len() > 1 {
        names.retain(|name| *name != "Enum");
    }
    let name = names.last().copied().unwrap_or_default();
    let owner = names.iter().rev().nth(1).copied();
    if let Some(owner) = owner.filter(|_| !spaced || names.len() == 2) {
        let owners = types(owner);
        let parents = owners
            .iter()
            .flat_map(|page| page.list("inherits:"))
            .filter_map(|parent| engine.iter().find(|page| page.title == parent).copied());
        let own = owners
            .iter()
            .copied()
            .chain(parents)
            .flat_map(|page| {
                members
                    .iter()
                    .copied()
                    .filter(move |member| member.page.path == page.path)
            })
            .collect::<Vec<_>>();
        let found = named(&own, name, |member| member.name());
        if !found.is_empty() {
            return Ok(details(&found));
        }
        if !owners.is_empty() && !spaced {
            bail!(
                "{owner} has no member '{name}'{}",
                closest(name, own.iter().map(|member| member.name()))
            );
        }
    } else if names.len() == 1 {
        let found = types(name);
        if !found.is_empty() {
            return Ok(found
                .iter()
                .map(|page| overview(*page, index))
                .collect::<Vec<_>>()
                .join("\n\n"));
        }
    }
    if !spaced
        && let Some(text) = member_alone(
            owner,
            &named(&members, name, |member| member.name()),
            &guides,
        )
    {
        return Ok(text);
    }
    if (spaced || names.len() == 1)
        && let Some(text) = guide(topic, spaced, &guides)
    {
        return Ok(text);
    }
    let near = if spaced {
        String::new()
    } else {
        closest(
            name,
            engine
                .iter()
                .map(|page| page.title)
                .chain(members.iter().map(|member| member.name()))
                .filter(|near| near.len() * 2 > name.len()),
        )
    };
    bail!(
        "No documentation topic matches '{topic}'{near}. Guides: {}; README sections match by heading",
        crate::project::workflows::embedded_guide_names().join(", ")
    )
}

fn closest<'a>(name: &str, names: impl IntoIterator<Item = &'a str>) -> String {
    let near = closest_property_names(name, names);
    if near.is_empty() {
        String::new()
    } else {
        format!(". Closest: {}", near.join(", "))
    }
}

fn named<T: Copy>(items: &[T], name: &str, title: impl Fn(&T) -> &str) -> Vec<T> {
    let exact = items
        .iter()
        .copied()
        .filter(|item| title(item) == name)
        .collect::<Vec<_>>();
    if !exact.is_empty() {
        return exact;
    }
    items
        .iter()
        .copied()
        .filter(|item| title(item).eq_ignore_ascii_case(name))
        .collect()
}

fn member_alone(owner: Option<&str>, found: &[&Member], guides: &[Page]) -> Option<String> {
    let near = owner
        .map(|owner| closest_property_names(owner, found.iter().map(|member| member.page.title)))
        .unwrap_or_default();
    let mut found = found.to_vec();
    found.sort_by_cached_key(|member| {
        let mentions = guides
            .iter()
            .map(|page| page.body.matches(member.title.as_str()).count())
            .sum::<usize>();
        let distance = near.iter().position(|title| title == member.page.title);
        (distance.unwrap_or(near.len()), Reverse(mentions))
    });
    let first = found.first()?;
    let mut text = details(&found);
    let mut others = found
        .iter()
        .map(|member| member.title.as_str())
        .filter(|title| *title != first.title)
        .collect::<Vec<_>>();
    others.dedup();
    if !others.is_empty() {
        let listed = others.len().min(LISTED_OWNERS);
        text.push_str(&format!("\nAlso: {}", others[..listed].join(", ")));
        if listed < others.len() {
            text.push_str(&format!(" and {} more", others.len() - listed));
        }
    }
    Some(text)
}

fn details(found: &[&Member]) -> String {
    found
        .iter()
        .filter(|member| member.title == found[0].title)
        .map(|member| member.detail())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn pages(library: &str) -> Vec<Page<'_>> {
    library
        .split(PAGE)
        .skip(1)
        .filter_map(|page| {
            let (head, body) = page.split_once("\">\n")?;
            let (path, title) = head.split_once("\" title=\"")?;
            let (body, _) = body.rsplit_once("\n</document>")?;
            Some(Page { path, title, body })
        })
        .collect()
}

impl<'a> Page<'a> {
    fn address(&self) -> String {
        format!("{SITE}{}", self.path)
    }

    fn front(&self) -> std::str::Lines<'a> {
        self.body.split("---").nth(1).unwrap_or_default().lines()
    }

    fn value(&self, key: &str) -> &'a str {
        self.front()
            .find_map(|line| line.strip_prefix(key))
            .unwrap_or_default()
            .trim_matches([' ', '"'])
    }

    fn list(&self, key: &str) -> Vec<&'a str> {
        self.front()
            .skip_while(|line| *line != key)
            .skip(1)
            .map_while(|line| line.strip_prefix("  - "))
            .collect()
    }
}

fn level(line: &str) -> usize {
    let marks = line.bytes().take_while(|byte| *byte == b'#').count();
    if line[marks..].starts_with(' ') {
        marks
    } else {
        0
    }
}

fn blocks(body: &str) -> Vec<&str> {
    let (mut cuts, mut end, mut fenced) = (vec![0], 0, false);
    for line in body.split_inclusive('\n') {
        let heading = !fenced && level(line) > 0;
        if heading || (!fenced && line.trim().is_empty()) {
            cuts.push(end);
        }
        end += line.len();
        if heading {
            cuts.push(end);
        }
        fenced ^= !line.starts_with('|') && line.matches("```").count() % 2 == 1;
    }
    cuts.push(end);
    cuts.windows(2)
        .map(|cut| body[cut[0]..cut[1]].trim_matches('\n'))
        .filter(|block| !block.trim().is_empty())
        .collect()
}

fn below<'a, 'b>(blocks: &'a [&'b str], heading: usize, depth: usize) -> &'a [&'b str] {
    let rest = &blocks[heading + 1..];
    let end = rest
        .iter()
        .position(|block| (1..=depth).contains(&level(block)))
        .unwrap_or(rest.len());
    &rest[..end]
}

fn plain(text: &str) -> String {
    MARKUP.replace_all(text, "$1$2$3").into_owned()
}

fn capped(blocks: &[&str], limit: usize, more: &str) -> String {
    let mut text = String::new();
    for block in blocks {
        let block = plain(block);
        if !text.is_empty() {
            if text.len() + block.len() > limit {
                text.push_str(&format!("\n[more at {more}]"));
                break;
            }
            text.push('\n');
        }
        text.push_str(&block);
    }
    text
}

fn members<'a>(page: Page<'a>, blocks: &[&'a str]) -> Vec<Member<'a>> {
    let mut members = Vec::new();
    for (index, &heading) in blocks.iter().enumerate() {
        let depth = level(heading);
        if !(2..=3).contains(&depth) {
            continue;
        }
        let text = below(blocks, index, 3);
        let first = text.first().copied().unwrap_or_default();
        if depth == 2 && first.starts_with("| Name |") {
            members.extend(first.lines().skip(2).map(|row| {
                let name = row.split('`').nth(1).unwrap_or_default();
                let title = if page.path.contains("/enums/") {
                    format!("Enum.{}.{name}", page.title)
                } else {
                    name.to_string()
                };
                Member {
                    page,
                    title,
                    blocks: vec![row],
                }
            }));
        } else if depth == 3
            && ["**Signature:**", "**Type:**", "```json"]
                .iter()
                .any(|start| first.starts_with(start))
        {
            let title = heading[4..].split(" *(").next().unwrap_or_default();
            let title = title.split_once(": ").map_or(title, |(_, title)| title);
            members.push(Member {
                page,
                title: title.to_string(),
                blocks: [&[heading][..], text].concat(),
            });
        }
    }
    members
}

fn is_facts(block: &str) -> bool {
    block.starts_with('*') && !block.starts_with("**") && block.contains("Security: ")
}

impl Member<'_> {
    fn name(&self) -> &str {
        self.title.rsplit(['.', ':']).next().unwrap_or_default()
    }

    fn deprecated(&self) -> bool {
        self.blocks.iter().any(|block| {
            [
                "*(deprecated)*",
                "\"deprecated\": true",
                "> **Deprecated:**",
            ]
            .iter()
            .any(|mark| block.contains(mark))
        })
    }

    fn head(&self) -> (String, Vec<String>) {
        let Some(first) = self.blocks.get(1) else {
            let values = self.blocks[0].split_once(" | ").map_or("", |cells| cells.1);
            let values = plain(values);
            let values = values.trim_end_matches([' ', '|']);
            return (format!("{}: {values}", self.title), Vec::new());
        };
        let mut facts = Vec::new();
        if let Some(json) = first.strip_prefix("```json") {
            let property =
                serde_json::from_str::<Value>(json.trim_end_matches('`')).unwrap_or_default();
            let value = |path: &str| {
                property
                    .pointer(path)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            };
            let tags = rbx_reflection_database::get().ok().and_then(|database| {
                let class = database.classes.get(self.page.title)?;
                Some(&class.properties.get(self.name())?.tags)
            });
            for (tag, fact) in [
                (PropertyTag::NotScriptable, "Not scriptable"),
                (PropertyTag::ReadOnly, "Read-only"),
            ] {
                if tags.is_some_and(|tags| tags.contains(&tag)) {
                    facts.push(fact.to_string());
                }
            }
            let (read, write) = (value("/security/read"), value("/security/write"));
            facts.push(if read == write {
                format!("Security: {read}")
            } else {
                format!("Security: read {read}, write {write}")
            });
            return (format!("{}: {}", self.title, value("/type")), facts);
        }
        let code = first.split('`').nth(1).unwrap_or_default();
        if first.starts_with("**Type:**") {
            return (format!("{}: {code}", self.title), facts);
        }
        if let Some(line) = self.blocks.iter().find(|block| is_facts(block)) {
            if self.title.contains(':') && !line.starts_with("*Yields") {
                facts.push("Doesn't yield".to_string());
            }
            facts.extend(
                line.trim_matches('*')
                    .split(" · ")
                    .filter(|fact| *fact == "Yields" || fact.starts_with("Security: "))
                    .map(str::to_string),
            );
        }
        (code.to_string(), facts)
    }

    fn detail(&self) -> String {
        let (signature, mut facts) = self.head();
        if self.deprecated() {
            facts.insert(0, "Deprecated".to_string());
        }
        let (text, example) = samples(self.blocks.get(2..).unwrap_or_default());
        let described = text
            .iter()
            .position(|block| is_facts(block) || *block == "**Parameters:**")
            .unwrap_or(text.len());
        let mut parts = vec![
            signature,
            facts.join(". "),
            capped(&text[..described], TEXT_LIMIT, &self.page.address()),
        ];
        parts.extend(
            text[described..]
                .iter()
                .filter(|block| !is_facts(block))
                .map(|block| plain(block)),
        );
        if !text.iter().any(|block| block.contains("```lua")) {
            parts.extend(example);
        }
        parts.retain(|part| !part.is_empty());
        parts.join("\n")
    }
}

fn samples<'a, 'b>(blocks: &'a [&'b str]) -> (&'a [&'b str], Option<String>) {
    let (mut start, mut title) = (blocks.len(), None);
    let mut shortest: Option<(&str, &str)> = None;
    for (index, &block) in blocks.iter().enumerate() {
        let bold = block
            .strip_prefix("**")
            .and_then(|block| block.strip_suffix("**"));
        if bold.is_some_and(|text| !text.contains("**") && !text.ends_with(':')) {
            title = Some(index);
        } else if let Some(title) = title
            && block.starts_with("```lua")
        {
            start = start.min(title);
            if shortest.is_none_or(|(_, code)| block.len() < code.len()) {
                shortest = Some((blocks[title], block));
            }
        }
    }
    (
        &blocks[..start],
        shortest.map(|(title, code)| format!("{title}\n{code}")),
    )
}

fn overview(page: Page, index: &str) -> String {
    let mut title = format!("{} {}", page.value("type:"), page.title);
    let (parents, tags) = (page.list("inherits:"), page.list("tags:"));
    if !parents.is_empty() {
        title.push_str(&format!(" : {}", parents.join(", ")));
    }
    if !tags.is_empty() {
        title.push_str(&format!(" ({})", tags.join(", ")));
    }
    let mut parts = vec![title];
    let row = format!("| `{}` | ", page.title);
    if let Some(instead) = index.lines().find_map(|line| line.strip_prefix(&row)) {
        let instead = instead.trim_end_matches([' ', '|']);
        parts.push(format!("Deprecated: use {instead}"));
    }
    let blocks = blocks(page.body);
    if !blocks.contains(&"## Description") {
        parts.push(page.value("summary:").to_string());
    }
    let mut deprecated = Vec::new();
    for (start, &heading) in blocks.iter().enumerate() {
        if level(heading) != 2 || heading == "## Inherited Members" {
            continue;
        }
        let text = below(&blocks, start, 2);
        if heading == "## Code Samples" {
            parts.extend(samples(text).1.filter(|code| code.len() < OVERVIEW_LIMIT));
            continue;
        }
        parts.push(heading.to_string());
        let members = members(page, &blocks[start..=start + text.len()]);
        if members.is_empty() {
            parts.push(capped(text, OVERVIEW_LIMIT, &page.address()));
        } else if members.len() > LISTED_MEMBERS {
            let names = members.iter().map(Member::name).collect::<Vec<_>>();
            parts.push(names.join(", "));
        } else {
            for member in &members {
                if member.deprecated() {
                    deprecated.push(member.name().to_string());
                    continue;
                }
                let (signature, mut facts) = member.head();
                facts.retain(|fact| !matches!(fact.as_str(), "Doesn't yield" | "Security: None"));
                let owner = member.title.len() - member.name().len();
                let mut line = signature.get(owner..).unwrap_or_default().to_string();
                if !facts.is_empty() {
                    line.push_str(&format!(" ({})", facts.join(", ")));
                }
                parts.push(line);
            }
        }
    }
    if !deprecated.is_empty() {
        parts.push(format!("Deprecated: {}", deprecated.join(", ")));
    }
    parts.join("\n")
}

fn word_pattern(word: &str) -> Regex {
    let word = word.to_ascii_lowercase();
    let stem = ["ing", "ies", "es", "s", "y"]
        .iter()
        .find_map(|ending| word.strip_suffix(*ending).filter(|stem| stem.len() > 2))
        .unwrap_or(&word);
    let (first, rest) = stem.split_at(1);
    let hump = format!("{}{rest}", first.to_ascii_uppercase());
    Regex::new(&format!(
        r"(?:(?-u:\b)(?i:{stem})|{hump})(?:y|ie[ds]|e?[drs]?|y?ing)(?:[^a-z]|$)"
    ))
    .expect("the pattern is valid")
}

fn guide(topic: &str, spaced: bool, guides: &[Page]) -> Option<String> {
    let texts = guides
        .iter()
        .map(|page| blocks(page.body))
        .collect::<Vec<_>>();
    let sections = texts
        .iter()
        .enumerate()
        .flat_map(|(page, blocks)| (0..blocks.len()).map(move |start| (page, start)))
        .filter(|&(page, start)| level(texts[page][start]) > 0)
        .collect::<Vec<_>>();
    let title = |&(page, start): &(usize, usize)| {
        let heading = texts[page][start].trim_start_matches(['#', ' ']);
        format!("{}: {heading}", guides[page].title)
    };
    let words = topic
        .split(|letter: char| !letter.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(word_pattern)
        .collect::<Vec<_>>();
    let mut scores = vec![0.0_f64; sections.len()];
    for word in &words {
        let count = |text: &str| word.find_iter(text).count() as f64;
        let mut whole = guides
            .iter()
            .map(|page| 10.0 * count(page.title))
            .collect::<Vec<_>>();
        let mut found = Vec::new();
        for &(page, start) in &sections {
            let text = below(&texts[page], start, 6);
            let hits = 5.0 * count(texts[page][start])
                + text.iter().map(|block| count(block)).sum::<f64>();
            let length = text.iter().map(|block| block.len()).sum::<usize>() as f64;
            whole[page] += hits;
            found.push(hits / (hits + 0.5 + length / 1400.0));
        }
        let holding = whole.iter().filter(|hits| **hits > 0.0).count().max(1);
        let weight = (guides.len() as f64 / holding as f64).ln_1p();
        for ((score, found), &(page, _)) in scores.iter_mut().zip(found).zip(&sections) {
            let length = guides[page].body.len() as f64;
            *score += weight * (found + whole[page] / (whole[page] + 2.0 + length / 3000.0));
        }
    }
    for (score, section) in scores.iter_mut().zip(&sections) {
        if title(section).eq_ignore_ascii_case(topic) {
            *score = f64::INFINITY;
        }
    }
    let mut ranked = sections
        .iter()
        .zip(&scores)
        .filter(|&(section, score)| {
            *score > 0.0 && (spaced || words.iter().all(|word| word.is_match(&title(section))))
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| right.1.total_cmp(left.1));
    let (&(best, _), others) = ranked.split_first()?;
    let &(page, start) = best;
    let text = below(&texts[page], start, level(texts[page][start]));
    let mut parts = vec![
        title(best),
        capped(text, TEXT_LIMIT, &guides[page].address()),
    ];
    if !others.is_empty() {
        parts.push("Other sections:".to_string());
    }
    parts.extend(
        others
            .iter()
            .take(3)
            .map(|(section, _)| format!("- {}", title(section))),
    );
    Some(parts.join("\n"))
}

/// The section of Renium's guides that says most about these command lines,
/// the one whose heading holds most words of the topic first, then one with a line
/// that starts with a command: its heading and the lines that show one of them.
pub(crate) fn section_on(topic: &str, lines: &[String], guides: &[(&str, &str)]) -> Option<String> {
    let lines = lines.iter().map(|line| regex::escape(line));
    let lines = lines.collect::<Vec<_>>().join("|");
    let shown = Regex::new(&format!(r"(?:`|\brbx )(?:{lines})(?:\s|`|$)")).ok()?;
    let mut best = ((0, false, 0), String::new());
    for (file, text) in guides {
        let blocks = blocks(text);
        for (at, heading) in blocks.iter().enumerate() {
            if level(heading) == 0 {
                continue;
            }
            let own = blocks[at + 1..]
                .iter()
                .take_while(|block| level(block) == 0)
                .flat_map(|block| block.lines())
                .filter(|line| shown.is_match(line))
                .collect::<Vec<_>>();
            let named = heading.to_lowercase();
            let named = topic
                .split_whitespace()
                .filter(|word| word.len() > 3 && named.contains(word))
                .count();
            let times = own.iter().map(|line| shown.find_iter(line).count());
            let starts = |line: &&str| shown.find(line).is_some_and(|found| found.start() < 2);
            let rank = (named, own.iter().any(starts), times.sum::<usize>());
            if rank.2 > 0 && rank > best.0 {
                let guide = file.trim_end_matches(".md");
                let text = capped(&own, OVERVIEW_LIMIT, &format!("rbx docs {guide}"));
                best = (rank, format!("{heading}\n{text}"));
            }
        }
    }
    Some(best.1).filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIBRARY: &str = r##"| `BodyVelocity` | `LinearVelocity` |
- [Humanoid](/docs/reference/engine/classes/Humanoid.md): A character.
<document url="/docs/en-us/data-stores.md" title="Data stores">
# Data stores

Keep data in `Class.DataStore|stores`.

## Handle failures

Requests fail.

### Retries

Wait before retrying (`Enum.HttpError.Timeout|Timeout`).
#### In code

```lua
# not a heading

handlers[name](request)
```

## Limits

Data has limits.
</document>

<document url="/docs/en-us/purchases.md" title="Purchases">
# Purchases

Sell things with `Class.Humanoid:MoveTo()`.

## Save data

Put data in data stores.
</document>

<document url="/docs/en-us/reference/engine/classes/BodyVelocity.md" title="BodyVelocity">
---
name: BodyVelocity
type: class
tags:
  - Deprecated
summary: "Pushes."
---
</document>

<document url="/docs/en-us/reference/engine/classes/Humanoid.md" title="Humanoid">
---
name: Humanoid
inherits:
  - Instance
type: class
tags:
  - NotCreatable
summary: "A character."
---

# Class: Humanoid

## Description

Lets a [Model](/docs/reference/engine/classes/Model.md) walk
around.

## Code Samples

**Walk**

```lua
humanoid:MoveTo(goal)
```

## Properties

### Property: Humanoid.MoveDirection

```json
{
  "type": "Vector3",
  "access": "ReadWrite",
  "security": { "read": "None", "write": "None" }
}
```

Where it walks.

## Methods

### Method: Humanoid:MoveTo

**Signature:** `Humanoid:MoveTo(location: Vector3, part?: Instance): ()`

Walks to a [point](/docs/reference/engine/datatypes/Vector3.md) and
gives up after 8 seconds.

*Security: None · Thread Safety: Unsafe · Capabilities: AvatarBehavior*

**Parameters:**

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `location` | `Vector3` |  | Where to go. |

**Returns:** `()`

**Long Walk**

```lua
for _, point in points do
	humanoid:MoveTo(point)
end
```

**Short Walk**

Walks once.

```lua
humanoid:MoveTo(goal)

print("walking")
```

### Method: Humanoid:PlayEmoteAsync

**Signature:** `Humanoid:PlayEmoteAsync(name: string): boolean`

*Yields · Security: PluginSecurity · Thread Safety: Unsafe*

### Method: Humanoid:LoadAnimation

**Signature:** `Humanoid:LoadAnimation(animation: Animation): AnimationTrack`

> **Deprecated:** Use [Animator:LoadAnimation()](/docs/reference/engine/classes/Animator.md) instead.

*Security: None · Thread Safety: Unsafe*

## Events

### Event: Humanoid.Died

**Signature:** `Humanoid.Died()`

*Security: None · Thread Safety: Unsafe*

## Inherited Members

### From [Instance](/docs/reference/engine/classes/Instance.md)

- **Method `Destroy(): ()`**: Removes it.
</document>

<document url="/docs/en-us/reference/engine/classes/Instance.md" title="Instance">
## Methods

### Method: Instance:Destroy

**Signature:** `Instance:Destroy(): ()`

Removes it.
</document>

<document url="/docs/en-us/reference/engine/classes/Model.md" title="Model">
## Methods

### Method: Model:MoveTo

**Signature:** `Model:MoveTo(position: Vector3): ()`
</document>

<document url="/docs/en-us/reference/engine/classes/Workspace.md" title="Workspace">
## Properties

### Property: Workspace.SignalBehavior

```json
{ "type": "SignalBehavior", "security": { "read": "None", "write": "PluginSecurity" } }
```
</document>

<document url="/docs/en-us/reference/engine/datatypes/Color3.md" title="Color3">
## Constructors

### Color3.fromRGB

**Signature:** `Color3.fromRGB(red?: number)`
</document>

<document url="/docs/en-us/reference/engine/enums/HumanoidStateType.md" title="HumanoidStateType">
## Items

| Name | Value | Description |
|------|-------|-------------|
| `Dead` | 15 | It [died](/docs/a.md). |
</document>
"##;

    fn found(topic: &str) -> String {
        lookup(topic, LIBRARY).unwrap()
    }

    fn missed(topic: &str) -> String {
        lookup(topic, LIBRARY).unwrap_err().to_string()
    }

    #[test]
    fn a_member_prints_its_signature_facts_text_and_shortest_example() {
        assert_eq!(
            found("Humanoid:MoveTo(goal)"),
            "Humanoid:MoveTo(location: Vector3, part?: Instance): ()\n\
             Doesn't yield. Security: None\n\
             Walks to a point and\n\
             gives up after 8 seconds.\n\
             **Parameters:**\n\
             | Name | Type | Default | Description |\n\
             |------|------|---------|-------------|\n\
             | `location` | `Vector3` |  | Where to go. |\n\
             **Returns:** `()`\n\
             **Short Walk**\n\
             ```lua\nhumanoid:MoveTo(goal)\n\nprint(\"walking\")\n```"
        );
        assert_eq!(found("Humanoid MoveTo"), found("Humanoid.MoveTo"));
        assert_eq!(
            found("Humanoid.MoveTo Humanoid:PlayEmoteAsync BodyVelocity"),
            ["Humanoid.MoveTo", "Humanoid.PlayEmoteAsync", "BodyVelocity"]
                .map(found)
                .join("\n\n")
        );
        assert_eq!(
            found("Humanoid.PlayEmoteAsync"),
            "Humanoid:PlayEmoteAsync(name: string): boolean\nYields. Security: PluginSecurity"
        );
        assert_eq!(
            found("humanoid.loadanimation"),
            "Humanoid:LoadAnimation(animation: Animation): AnimationTrack\n\
             Deprecated. Doesn't yield. Security: None\n\
             > **Deprecated:** Use Animator:LoadAnimation() instead."
        );
        assert_eq!(
            found("Enum.HumanoidStateType.Dead"),
            "Enum.HumanoidStateType.Dead: 15 | It died."
        );
    }

    #[test]
    fn a_property_says_what_a_script_may_do_with_it() {
        assert_eq!(
            found("Humanoid.MoveDirection"),
            "Humanoid.MoveDirection: Vector3\nRead-only. Security: None\nWhere it walks."
        );
        assert_eq!(
            found("workspace.SignalBehavior"),
            "Workspace.SignalBehavior: SignalBehavior\n\
             Not scriptable. Security: read None, write PluginSecurity"
        );
    }

    #[test]
    fn a_member_is_found_through_parents_variables_and_alone() {
        assert_eq!(
            found("Humanoid.Destroy"),
            "Instance:Destroy(): ()\nRemoves it."
        );
        assert_eq!(found("fromRGB"), "Color3.fromRGB(red?: number)");
        for (topic, first, also) in [
            ("MoveTo", "Humanoid:MoveTo(", "\nAlso: Model:MoveTo"),
            ("hum.MoveTo", "Humanoid:MoveTo(", "\nAlso: Model:MoveTo"),
            (
                "shopModel.MoveTo",
                "Model:MoveTo(",
                "\nAlso: Humanoid:MoveTo",
            ),
        ] {
            let text = found(topic);
            assert!(text.starts_with(first) && text.ends_with(also), "{text}");
        }
    }

    #[test]
    fn a_class_lists_its_members_or_its_replacement() {
        assert_eq!(
            found("Humanoid"),
            "class Humanoid : Instance (NotCreatable)\n\
             ## Description\n\
             Lets a Model walk\n\
             around.\n\
             **Walk**\n\
             ```lua\nhumanoid:MoveTo(goal)\n```\n\
             ## Properties\n\
             MoveDirection: Vector3 (Read-only)\n\
             ## Methods\n\
             MoveTo(location: Vector3, part?: Instance): ()\n\
             PlayEmoteAsync(name: string): boolean (Yields, Security: PluginSecurity)\n\
             ## Events\n\
             Died()\n\
             Deprecated: LoadAnimation"
        );
        assert_eq!(
            found("BodyVelocity"),
            "class BodyVelocity (Deprecated)\nDeprecated: use `LinearVelocity`\nPushes."
        );
    }

    #[test]
    fn a_near_miss_names_the_closest() {
        assert_eq!(
            missed("Humanoid.MoveTo Humanoid.MoveToo"),
            "Humanoid has no member 'MoveToo'. Closest: MoveTo, MoveDirection"
        );
        for (topic, near) in [
            (
                "Humaniod",
                ". Closest: Humanoid, HumanoidStateType. Guides: ",
            ),
            ("fromRBG", ". Closest: fromRGB. Guides: "),
            ("xyzzy plugh", ". Guides: "),
        ] {
            let error = missed(topic);
            assert!(
                error.starts_with(&format!("No documentation topic matches '{topic}'{near}")),
                "{error}"
            );
        }
    }

    #[test]
    fn words_find_a_guide_section_that_can_be_asked_for_by_name() {
        let section = "Data stores: Retries\n\
             Wait before retrying (Enum.HttpError.Timeout).\n\
             #### In code\n\
             ```lua\n# not a heading\n\nhandlers[name](request)\n```";
        assert_eq!(found("retry"), section);
        let named = found("data stores: retries");
        assert!(
            named.starts_with(section)
                && named.contains("\nOther sections:\n")
                && named.contains("\n- Data stores: Handle failures"),
            "{named}"
        );
        assert!(found("save data").starts_with("Purchases: Save data\nPut data in data stores."));
    }

    #[test]
    fn the_pages_are_kept_for_a_day() {
        let root = crate::tests::support::temp_dir("roblox-docs");
        let file = root.join("cache").join("pages");
        let read = |text: &str| kept_for_a_day(&file, || Ok(text.to_string())).unwrap();
        assert_eq!(read("first"), "first");
        assert_eq!(read("second"), "first");
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - DAY)
            .unwrap();
        assert!(kept_for_a_day(&file, || bail!("offline")).is_err());
        assert_eq!(read("third"), "third");
        let _ = fs::remove_dir_all(&root);
    }
}
