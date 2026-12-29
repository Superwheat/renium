//! Has a script draw the same random numbers in every test.
use serde::{Deserialize, Serialize};

use super::luau_names::{self, Names};

/// Where a piece of a script begins, in bytes, its text and what replaces it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct Patch(pub(crate) usize, pub(crate) String, pub(crate) String);

#[derive(Debug, Default)]
pub(crate) struct Fixed {
    /// In the order of the text; the first defines what the others use.
    pub(crate) patches: Vec<Patch>,
    /// The lines whose random numbers still differ from test to test.
    pub(crate) varies: Vec<usize>,
}

const FIXED: &str = "__fixedRandom";

/// Each script has numbers of its own, whatever else the game draws meanwhile.
fn definition(seed: u32) -> String {
    format!(
        "local {FIXED} = (function(seed) local own = Random.new(seed) \
         local function fresh() seed += 1 return Random.new(seed) end \
         return {{ fresh = fresh, new = function(given) \
         return if given == nil then fresh() else Random.new(given) end, \
         random = function(a, b) if a == nil then return own:NextNumber() \
         elseif b == nil then return own:NextInteger(1, (math.modf(a))) end \
         return own:NextInteger((math.modf(a)), (math.modf(b))) end }} end)({seed}) "
    )
}

pub(crate) fn seed_of(seed: u32, file: &str) -> u32 {
    let mut hash = 0x811c_9dc5_u32 ^ seed;
    for byte in file.to_lowercase().bytes() {
        hash = (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193);
    }
    hash
}

/// What differs each time it is read.
fn reads_clock(text: &str) -> bool {
    [
        "tick(",
        "time(",
        "clock(",
        ".now(",
        "GetServerTimeNow(",
        "GenerateGUID(",
        "JobId",
    ]
    .iter()
    .any(|clock| text.contains(clock))
}

pub(crate) fn fix(source: &str, seed: u32) -> Fixed {
    if !source.contains("andom") {
        return Fixed::default();
    }
    let found = luau_names::with_names(source, |names| find(source, &names));
    // One Studio refuses as well, or too much for the parser.
    let Some(mut fixed) = found else {
        let draws = |line: &str| line.contains("math.random") || line.contains("Random.new");
        let lines = source.lines().enumerate();
        let lines = lines.filter(|(_, line)| draws(line));
        return Fixed {
            varies: lines.map(|(at, _)| at + 1).collect(),
            ..Fixed::default()
        };
    };
    if !fixed.patches.is_empty()
        && let Some(first) = first_code(source)
    {
        let definition = Patch(first, String::new(), definition(seed));
        fixed.patches.insert(0, definition);
    }
    fixed
}

fn first_code(source: &str) -> Option<usize> {
    use full_moon::tokenizer::{Lexer, LexerResult};
    match Lexer::new(source, full_moon::LuaVersion::luau()).consume()? {
        LexerResult::Ok(token) => Some(token.token().start_position().bytes()),
        _ => None,
    }
}

/// Where `word` ends after the spaces from `from` on, if it stands there.
fn after(source: &str, from: usize, word: &str) -> Option<usize> {
    let rest = source[from..].trim_start();
    let next = rest.strip_prefix(word)?.chars().next();
    let is_name = |letter: char| letter.is_alphanumeric() || letter == '_';
    let goes_on = word.ends_with(is_name) && next.is_some_and(is_name);
    (!goes_on).then(|| source.len() - rest.len() + word.len())
}

fn find(source: &str, names: &Names) -> Fixed {
    let mut fixed = Fixed::default();
    let line_of = |at: usize| source[..at].matches('\n').count() + 1;
    let globals = names.uses.iter().filter(|used| used.definition.is_none());
    for used in globals {
        let member = after(source, used.start + used.name.len(), ".");
        let is = |name: &str| member.and_then(|at| after(source, at, name));
        let (end, by) = match used.name.as_str() {
            "math" => match (is("random"), member) {
                (Some(end), _) => (end, "random"),
                // `local math = math` and the like draw through another name.
                (None, None) => {
                    fixed.varies.push(used.line);
                    continue;
                }
                _ => continue,
            },
            "Random" => match is("new") {
                Some(end) => {
                    let call = names
                        .calls
                        .iter()
                        .find(|call| call.callee == (used.start..end));
                    let taken = call.and_then(|call| call.arguments.first());
                    let by_clock = taken.is_some_and(|seed| reads_clock(&source[seed.clone()]));
                    (end, if by_clock { "fresh" } else { "new" })
                }
                None => {
                    fixed.varies.push(used.line);
                    continue;
                }
            },
            _ => continue,
        };
        fixed.patches.push(Patch(
            used.start,
            source[used.start..end].to_string(),
            format!("{FIXED}.{by}"),
        ));
    }
    fixed.patches.sort_by_key(|patch| patch.0);
    // A seed that is made of the clock before it is given to anything.
    for (at, line) in source.lines().enumerate() {
        let code = line.split("--").next().unwrap_or_default();
        let is_seed = code.to_lowercase().contains("seed") && reads_clock(code);
        let is_fixed = |patch: &Patch| line_of(patch.0) == at + 1 && patch.2.ends_with(".fresh");
        if is_seed && !fixed.patches.iter().any(is_fixed) && !code.contains("math.randomseed(") {
            fixed.varies.push(at + 1);
        }
    }
    fixed.varies.sort_unstable();
    fixed.varies.dedup();
    fixed
}

pub(crate) fn patched(source: &str, patches: &[Patch]) -> String {
    let (mut text, mut from) = (String::with_capacity(source.len() + 512), 0);
    for Patch(at, was, by) in patches {
        text.push_str(&source[from..*at]);
        text.push_str(by);
        from = at + was.len();
    }
    text.push_str(&source[from..]);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(source: &str) -> (String, Vec<usize>) {
        let fixed = fix(source, 7);
        let text = patched(source, &fixed.patches);
        crate::studio::automation::validate_luau_syntax(&text).unwrap();
        (text.replace(&definition(7), "<seed>"), fixed.varies)
    }

    #[test]
    fn every_draw_of_a_script_comes_from_the_seed() {
        let source = "--!strict\n-- math.random\nlocal a = math.random(1, 6)\nlocal draw = math . random\nlocal rng, other = Random.new(), Random.new(tick() * 5)\nlocal own = Random.new(12)\nmath.randomseed(os.time())\nprint(math.randomseed, \"math.random()\")\nreturn function() return Random.new end\n";
        let (text, varies) = shown(source);
        assert_eq!(
            text,
            "--!strict\n-- math.random\n<seed>local a = __fixedRandom.random(1, 6)\nlocal draw = __fixedRandom.random\nlocal rng, other = __fixedRandom.new(), __fixedRandom.fresh(tick() * 5)\nlocal own = __fixedRandom.new(12)\nmath.randomseed(os.time())\nprint(math.randomseed, \"math.random()\")\nreturn function() return __fixedRandom.new end\n"
        );
        assert!(varies.is_empty(), "{varies:?}");
    }

    #[test]
    fn a_script_that_draws_nothing_stays_as_it_is() {
        for source in [
            "print(1)",
            "local Random = require(script.Random)\nreturn Random.new()",
            "local randomize = math.floor(2.5)",
        ] {
            assert_eq!(shown(source), (source.to_string(), vec![]), "{source}");
        }
    }

    #[test]
    fn a_draw_that_still_differs_is_told_with_its_line() {
        assert_eq!(shown("local math = math\nreturn math.random()").1, [1]);
        let clock = "local random = 1\nlocal seed = os.time()\nlocal rng = Random.new(seed)";
        assert_eq!(shown(clock).1, [2]);
    }

    #[test]
    fn each_script_has_a_seed_of_its_own() {
        let main = seed_of(1, "src/ServerScriptService/Main.server.luau");
        assert_eq!(main, seed_of(1, "src/serverscriptservice/main.server.luau"));
        assert_ne!(main, seed_of(2, "src/ServerScriptService/Main.server.luau"));
        assert_ne!(
            main,
            seed_of(1, "src/ServerScriptService/Other.server.luau")
        );
    }

    #[test]
    fn the_seeded_functions_answer_like_the_ones_they_stand_for() {
        let lua = mlua::Lua::new();
        lua.load("Random = { new = function(seed) return { seed = seed, NextNumber = function() return seed end, NextInteger = function(_, a, b) return a .. '-' .. b end } end }")
            .exec()
            .unwrap();
        let source = "return math.random() .. ' ' .. math.random(6) .. ' ' .. math.random(2, 5.7) .. ' ' .. Random.new().seed .. ' ' .. Random.new().seed .. ' ' .. Random.new(3).seed";
        let text = patched(source, &fix(source, 7).patches);
        let answer: String = lua.load(text).eval().unwrap();
        assert_eq!(answer, "7 1-6 2-5 8 9 3");
    }
}
