//! Finds the section of Renium's guides that answers a question in anybody's
//! words.
use std::collections::{BTreeMap, BTreeSet};

use regex::Regex;

use super::jobs::{is_plain, is_thing, words};

/// Everyday words, a line for those that ask for the same thing.
const ALIKE: &str = "\
fps framerate frames rate
cost costly expensive heavy tank drain eat hog slow
film video recording clip movie record
picture screenshot photo capture image shot snapshot
offline without
unit spec
truncated cut shortened
mobile phone device tablet
listener connection connect handler
loud loudness volume
gui ui interface
lag latency ping laggy
background detach
friend teammate collaborate
measure benchmark profile time
same identical
lua luau
angle side
unused unrequired
unban ban
perf performance
remove delete";

/// Words of a question about Renium, Studio or the project rather than about
/// how a game is made.
const TOOLS: &str = "studio file files offline test tests testing measure benchmark profile profiler \
    compare fps framerate frame frames cost costs gpu cpu triangles picture pictures screenshot film \
    films video videos recording recordings capture captures output console agent agents sync push pull \
    git merge commit detach plugin simulate phone device path argument arguments timeout powershell \
    linux mac renium undo revert slow spike spikes ping lag laggy packet microprofiler traffic bandwidth \
    leak leaks unit listener answer reply chunk quotes cut daemon unused checks check rejoin crowd fuzz \
    gfx quality perf memory";

/// Words that ask for a page of Roblox even beside one of `TOOLS`.
const GAMES: &str = "gamepass robux store queue service humanoid tween raycast animator datastore";

const TEXT_LIMIT: usize = 1800;
const OTHERS: usize = 3;
/// What the words of a question have to reach in a section to name it, and
/// to answer with it.
const NAMED: f64 = 1.0;
const ANSWERS: f64 = 0.5;

/// `Changes`, `changing` and `changed` as one word.
fn root(word: &str) -> String {
    let endings = ["ings", "ing", "ies", "ied", "ed", "es", "s", "e", "y"];
    let stem = endings.iter().find_map(|end| word.strip_suffix(end));
    let mut stem = stem
        .filter(|stem| stem.len() > 2 && word != "lighting")
        .unwrap_or(word)
        .to_owned();
    let twice =
        stem.len() > 3 && stem.as_bytes()[stem.len() - 2] == stem.as_bytes()[stem.len() - 1];
    if twice && stem.is_ascii() {
        stem.pop();
    }
    stem
}

/// The words of a text, those of a name such as `ServerStorage` also apart.
fn roots(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for word in words(text) {
        let mut apart = String::with_capacity(word.len() + 4);
        let mut before = ' ';
        for letter in word.chars() {
            if letter.is_ascii_uppercase() && before.is_ascii_lowercase() {
                apart.push(' ');
            }
            apart.push(letter.to_ascii_lowercase());
            before = letter;
        }
        if apart.contains(' ') {
            found.insert(root(&word.to_ascii_lowercase()));
        }
        found.extend(words(&apart).map(root));
    }
    found
}

struct Section<'a> {
    guide: &'a str,
    heading: &'a str,
    lines: Vec<(&'a str, BTreeSet<String>)>,
    named: BTreeSet<String>,
    length: f64,
}

fn sections<'a>(guides: &[(&'a str, &'a str)]) -> Vec<Section<'a>> {
    let mut sections = Vec::<Section>::new();
    for (file, text) in guides {
        let guide = file.trim_end_matches(".md");
        // The pages on a kind of work have one heading each and go by that kind.
        if guide.contains('/') {
            continue;
        }
        let mut fenced = false;
        for line in text.lines() {
            if line.starts_with("```") {
                fenced = !fenced;
            } else if line.starts_with('#') && !fenced {
                let heading = line.trim_start_matches('#').trim();
                sections.push(Section {
                    guide,
                    heading,
                    lines: Vec::new(),
                    named: roots(heading),
                    length: 0.0,
                });
            } else if !line.trim().is_empty()
                && let Some(section) = sections.last_mut()
            {
                section.length += line.len() as f64;
                section.lines.push((line, roots(line)));
            }
        }
    }
    sections.retain(|section| !section.lines.is_empty());
    sections
}

impl Section<'_> {
    /// What `rbx docs` prints this section for.
    fn call(&self) -> String {
        let name = self.heading.split([':', ',', '`', '(']).next();
        let name = name.unwrap_or_default().trim().trim_end_matches(['?', '.']);
        format!("{} {}", self.guide, name.to_lowercase())
    }

    /// The heading and the lines that say most, as many as fit.
    fn told(&self, said: impl Fn(&(&str, BTreeSet<String>)) -> f64, whole: bool) -> String {
        let limit = if whole { usize::MAX } else { TEXT_LIMIT };
        let mut order = (0..self.lines.len()).collect::<Vec<_>>();
        order.sort_by(|a, b| said(&self.lines[*b]).total_cmp(&said(&self.lines[*a])));
        let (mut length, mut shown) = (0, BTreeSet::new());
        for at in order {
            length += self.lines[at].0.len() + 1;
            if length > limit && !shown.is_empty() {
                break;
            }
            shown.insert(at);
        }
        let mut text = format!("## {}\n", self.heading);
        for at in &shown {
            text.push_str(self.lines[*at].0);
            text.push('\n');
        }
        if shown.len() < self.lines.len() {
            let left = self.lines.len() - shown.len();
            text.push_str(&format!("[{left} more lines: rbx docs {}]\n", self.call()));
        }
        text
    }
}

/// What Renium's guides say on a question.
pub(crate) struct Found {
    /// The section that says most, or its lines that do.
    pub(crate) text: String,
    /// What `rbx docs` prints it whole for, then the next ones.
    pub(crate) calls: Vec<String>,
    /// Whether the question goes to this section by its guide's name.
    pub(crate) by_name: bool,
    /// Whether it says enough on all the words to name it.
    pub(crate) sure: bool,
}

/// Whether a question is about Renium, Studio or the project.
pub(crate) fn is_ours(topic: &str) -> bool {
    let asked = roots(topic);
    let any = |list: &str| words(list).any(|word| asked.contains(&root(word)));
    any(TOOLS) && !any(GAMES)
}

/// The section that answers `topic`, for which the command lines in `lines`
/// were found: `is_job` when they are what it asks for.
pub(crate) fn find(
    topic: &str,
    (lines, is_job): (&[String], bool),
    guides: &[(&str, &str)],
) -> Option<Found> {
    let sections = sections(guides);
    let asked = topic.to_ascii_lowercase();
    let (guide, rest) = asked.split_once(' ').unwrap_or((&asked, ""));
    let rest = roots(rest);
    let mut terms = words(&asked)
        .filter(|word| !is_plain(word))
        .map(root)
        .collect::<BTreeSet<_>>();
    if terms.is_empty() {
        terms = roots(&asked);
    }
    let common = words(&asked).filter(|word| is_thing(word) || *word == "test");
    let common = common.map(root).collect::<BTreeSet<_>>();
    let asks = terms.iter().any(|term| !common.contains(term));
    let mut alike = BTreeMap::<String, BTreeSet<String>>::new();
    for group in ALIKE.lines() {
        let group = words(group).map(root).collect::<BTreeSet<_>>();
        for word in &group {
            alike.entry(word.clone()).or_default().extend(group.clone());
        }
    }
    let has = |held: &BTreeSet<String>, term: &String| match alike.get(term) {
        _ if held.contains(term) => 1.0,
        Some(others) if !others.is_disjoint(held) => 0.6,
        _ => 0.0,
    };
    let weight = |term: &String| {
        let holds = |section: &&Section| {
            section.named.contains(term)
                || section.lines.iter().any(|(_, held)| held.contains(term))
        };
        let holding = sections.iter().filter(holds).count() as f64;
        // Every other question is about a test or a script.
        let share = if common.contains(term) { 0.3 } else { 1.0 };
        share * ((sections.len() as f64 + 0.5) / (holding + 0.5)).ln_1p()
    };
    let weights = terms.iter().map(|term| (term, weight(term)));
    let weights = weights.collect::<Vec<_>>();
    let total = weights
        .iter()
        .map(|(_, weight)| weight)
        .sum::<f64>()
        .max(f64::EPSILON);
    let middle = sections.iter().map(|section| section.length).sum::<f64>() / sections.len() as f64;
    let shown = lines.iter().map(|line| {
        let (name, option) = line.split_once(" -").unwrap_or((line, ""));
        let option = match option {
            "" => String::new(),
            option => format!(r"\b[^`#]*?\s-{}", regex::escape(option)),
        };
        let name = regex::escape(name);
        Regex::new(&format!(r"(^|`|\brbx ){name}{option}(?:[\s`=,]|$)"))
    });
    let shown = shown.collect::<Result<Vec<_>, _>>().ok()?;
    let trust = if is_job { 1.0 } else { 0.4 };
    let said = |(line, held): &(&str, BTreeSet<String>)| {
        let words = weights
            .iter()
            .map(|(term, weight)| weight * has(held, term));
        let command = shown.iter().any(|shown| shown.is_match(line));
        words.sum::<f64>() / total + if command { 0.8 * trust } else { 0.0 }
    };
    let mut ranked = sections
        .iter()
        .map(|section| {
            let guide_name = roots(section.guide);
            let words = weights.iter().map(|(term, weight)| {
                let times = section
                    .lines
                    .iter()
                    .map(|(_, held)| has(held, term))
                    .sum::<f64>();
                let times = times / (times + 0.6 + 0.8 * section.length / middle);
                weight * (1.1 * has(&section.named, term) + 0.3 * has(&guide_name, term) + times)
            });
            let words = words.sum::<f64>() / total;
            let near = section.lines.iter().map(&said).fold(0.0, f64::max);
            let commands = shown.iter().zip(1..).map(|(shown, place)| {
                let starts =
                    |(line, _): &(&str, _)| shown.find(line).is_some_and(|found| found.start() < 2);
                let any = section.lines.iter().any(|(line, _)| shown.is_match(line));
                let most = section.lines.iter().any(starts) || shown.is_match(section.heading);
                (f64::from(u8::from(any)) * 0.3 + f64::from(u8::from(most)) * 0.5)
                    / f64::from(place)
            });
            let by_name =
                section.guide == guide && !rest.is_empty() && rest.is_subset(&section.named);
            let named = if by_name { 10.0 } else { 0.0 };
            let commands = commands.sum::<f64>() * trust;
            let all = terms.iter().all(|term| {
                common.contains(term)
                    || has(&section.named, term) > 0.0
                    || section.lines.iter().any(|(_, held)| has(held, term) > 0.0)
            });
            let on_it = commands > 0.0
                || terms.len() > 1
                    && terms
                        .iter()
                        .any(|term| !common.contains(term) && has(&section.named, term) > 0.0);
            let score = words + near + commands + named;
            (score, by_name, asks && all && on_it, section)
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    let &(best, by_name, fits, first) = ranked.first()?;
    if best < ANSWERS {
        return None;
    }
    let near = ranked.iter().filter(|(score, ..)| *score > best * 0.6);
    let calls = near.take(OTHERS + 1).map(|(.., section)| section.call());
    Some(Found {
        text: first.told(said, by_name),
        calls: calls.collect(),
        by_name,
        sure: fits && best >= NAMED,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::workflows::EMBEDDED_AGENT_GUIDES;

    /// Questions as agents and people put them, and the start of the headings
    /// that answer them.
    const ASKED: &str = include_str!("guides_asked.txt");

    #[test]
    fn a_guide_is_read_by_its_headings_and_words() {
        let held = |text: &str| roots(text).into_iter().collect::<Vec<_>>();
        assert_eq!(
            held("HTTP and ServerStorage"),
            ["and", "http", "server", "serverstorag", "storag"]
        );
        let guide = "## Build\n```\n# the whole place\nrbx bep\n```\n\n## Empty\n";
        let found = sections(&[("G.md", guide), ("kinds/ui.md", "# UI\nA page.")]);
        let found = found.iter().map(|section| {
            let lines = section.lines.iter().map(|line| line.0);
            (section.heading, lines.collect::<Vec<_>>())
        });
        assert_eq!(
            found.collect::<Vec<_>>(),
            [("Build", vec!["# the whole place", "rbx bep"])]
        );
    }

    /// What small guides say on a question, and whether that is sure.
    #[test]
    fn each_word_of_a_question_says_as_much_as_it_narrows_down() {
        let ask = |question: &str, guide: &str| {
            let found = find(question, (&[], false), &[("G.md", guide)]);
            found.map(|found| (found.calls, found.sure))
        };
        let is = |calls: &[&str], sure: bool| {
            let calls = calls.iter().map(|call| format!("G {call}"));
            Some((calls.collect::<Vec<_>>(), sure))
        };
        let pages = "## How do I do it\nAsk somebody.\n## Pictures of a door\nIt has a handle.\n";
        for (question, guide, answer) in [
            // Plain words say nothing, and another word for the same is found too.
            (
                "how do I do pictures",
                pages,
                is(&["pictures of a door"], false),
            ),
            (
                "how do I take a screenshot",
                pages,
                is(&["pictures of a door"], false),
            ),
            ("which zebra", pages, None),
            // It is sure of what it says something on all the words of.
            ("door handle", pages, is(&["pictures of a door"], true)),
            (
                "door handle color",
                pages,
                is(&["pictures of a door"], false),
            ),
            // Nearly every question is about a script, few about gravity.
            (
                "script gravity",
                "## Scripts\nA script runs.\n## Physics\nThe gravity of a place.\n",
                is(&["physics"], false),
            ),
            (
                "crate lid",
                "## Crate one\nIs red.\n## Crate two\nIs blue.\n## Crate three\nIs green.\n## Others\nThe lid opens.\n",
                is(&["others"], false),
            ),
        ] {
            assert_eq!(ask(question, guide), answer, "{question}");
        }
    }

    #[test]
    fn a_section_is_shown_whole_where_it_fits() {
        let text = |guide: &str| {
            let found = find("crate lid", (&[], false), &[("G.md", guide)]);
            found.unwrap().text
        };
        let short = "## Crate lid\nIt opens.\nIt closes.\n";
        assert_eq!(text(short), short);
        let filler = "Nothing of it stands here, only words.\n".repeat(60);
        let long = text(&format!("## Crate lid\n{filler}The lid opens.\n"));
        assert!(long.contains("\nThe lid opens.\n"), "{long}");
        let left = filler.lines().count() + 3 - long.lines().count();
        let more = format!("\n[{left} more lines: rbx docs G crate lid]\n");
        assert!(long.ends_with(&more), "{long}");
        assert!(long.len() < TEXT_LIMIT + 100, "{}", long.len());
    }

    #[test]
    fn questions_lead_to_the_section_that_answers_them() {
        let root = crate::cli::command();
        let (mut first, mut near, mut all, mut wrong) = (0, 0, 0, Vec::new());
        for line in ASKED.lines().filter(|line| !line.is_empty()) {
            let (question, answers) = line.split_once(" | ").expect("a question and its sections");
            let (lines, is_job) = crate::cli::jobs::asked(&root, question);
            let found = find(question, (&lines, is_job), EMBEDDED_AGENT_GUIDES);
            let calls = found.map(|found| found.calls).unwrap_or_default();
            let right = |call: &String| {
                answers.split(';').any(|answer| {
                    let answer = answer.replace('#', " ").to_lowercase();
                    call.starts_with(answer.trim())
                })
            };
            all += 1;
            first += usize::from(calls.first().is_some_and(right));
            if calls.iter().any(right) {
                near += 1;
            } else {
                wrong.push(format!(
                    "{question}: {} ({})",
                    calls.join(", "),
                    lines.join(", ")
                ));
            }
        }
        println!(
            "{first} first and {near} near of {all}\n{}",
            wrong.join("\n")
        );
        assert!(
            first * 100 >= all * 80 && near * 100 >= all * 92,
            "{first}, {near} of {all}: {wrong:#?}"
        );
    }
}
