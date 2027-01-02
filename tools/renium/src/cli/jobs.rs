//! What people call the jobs Renium's commands do. A command Renium does not
//! know and a question to `rbx docs` are read by the same words: first by what
//! they mean, and a slip of the pen by how it is spelled.
use clap::Command;

use crate::bytecode::edit_distance;

/// A command line and the words that ask for it, beside its names.
const JOBS: &[(&str, &str)] = &[
    ("rev", "undo redo rollback revert restore history last"),
    ("init", "setup up project"),
    ("save", "unsaved persist"),
    ("sx", "close quit exit x"),
    ("play -x", "stop end x running"),
    ("play -s", "start game"),
    ("play -r", "restart rerun game"),
    ("play -p 2", "two second several players multiplayer"),
    ("--version", "version"),
    ("play --seed", "seed"),
    (
        "play --with",
        "try trial experiment temporary temporarily swap old version versions build other module without project",
    ),
    (
        "play --random",
        "random randomness seed numbers same every start deterministic reproducible",
    ),
    ("play --saves", "datastore datastores reset fresh"),
    ("play --device", "phone tablet mobile device run start"),
    ("test --device", "phone tablet mobile device run"),
    ("test --rejoin", "rejoin"),
    ("cs", "players"),
    ("status", "connect connection disconnect"),
    (
        "turn",
        "turns queue line reserve lock claim share sharing agents busy wait free using",
    ),
    ("so", "open launch published"),
    ("ro", "restart"),
    ("rs", "record recording recordings video film clip"),
    (
        "rs --when",
        "start begin begins event fires happens when recording",
    ),
    (
        "rf",
        "sound sounds loudness listen hear films videos recordings frames compare",
    ),
    ("audio", "mute unmute silence"),
    ("access", "protected"),
    ("ui", "screen visible"),
    ("sc --size", "thumbnail icon"),
    ("f", "query locate lookup class count list"),
    ("f --count-by", "count many each"),
    ("sg", "search grep rg find text string word function"),
    (
        "sg --requires",
        "refs references requires requirers dependents dependencies usages used uses",
    ),
    (
        "sg --unrequired",
        "unused unreferenced unrequired dead orphans",
    ),
    (
        "sg --backdoors",
        "backdoor backdoors virus viruses malware infected malicious suspicious free models",
    ),
    ("ck", "check lint syntax parse rehearse"),
    (
        "ck --types",
        "types typecheck typed typing checker analysis deprecated outdated old api",
    ),
    (
        "se --modernize",
        "modernize modernise deprecated outdated old api",
    ),
    ("se --strict", "strict typed"),
    ("se", "replace substitute edit patch text e"),
    ("se --new", "write new create touch"),
    ("iu", "upload"),
    ("co", "logs log console output errors warnings"),
    ("tr", "ls list hierarchy"),
    ("sr", "cat read"),
    (
        "sc",
        "screenshot capture cap ca snap snapshot picture photo",
    ),
    ("sc --preview", "preview"),
    ("sc --play", "animate animation walk cycle pose motion"),
    ("sc --like", "design mockup compare"),
    (
        "sc --same-as",
        "same identical unchanged before compare pictures screenshots",
    ),
    ("sc --levels", "levels graphics quality several"),
    (
        "sc --around",
        "side sides every all angles around behind below underneath shape model mesh holes gaps flicker flickers \
         faces z fighting loose",
    ),
    ("l", "run ex exec eval e code luau chunk"),
    ("l -a", "argument arguments pass"),
    ("l -o", "result answer output write long cut truncated"),
    (
        "lc --detach",
        "detach background long keep listener listeners connection connections loop minutes",
    ),
    ("lon", "sync live conflict"),
    ("ps", "push sync conflict"),
    ("pl", "pull sync conflict"),
    ("br", "delete destroy remove"),
    ("rm", "delete destroy remove"),
    ("bs", "set property attribute color"),
    (
        "bs --where",
        "many every each once bulk property attribute color",
    ),
    (
        "bs -p Position.Y+=2",
        "shift offset raise lower nudge height",
    ),
    (
        "bs --ground",
        "float floating drop settle snap ground lower align",
    ),
    ("bg", "property attribute"),
    ("ba", "new insert add mkdir"),
    ("ba --batch", "figma animate animation walk cycle keyframe"),
    ("cp", "duplicate copy"),
    ("mv", "reparent"),
    ("se --to", "move function another module"),
    ("rn", "rename"),
    ("cmp", "diff compare changed difference two"),
    (
        "inp",
        "click tap press button drag key keyboard mouse touch finger pinch gamepad controller",
    ),
    (
        "sp",
        "plugin plugins toolbar button panel widget menu dialog",
    ),
    ("go", "walk jump point move character"),
    ("do", "check kept again still valid broken"),
    ("do --keep", "keep"),
    ("do --accept", "accept update range varies differs expected"),
    (
        "test --offline",
        "offline unit spec specs pure module without luau files mock fake stub",
    ),
    (
        "play -w",
        "another agent take turn turns busy done finished",
    ),
    ("dev", "phone tablet mobile device switch"),
    (
        "perf",
        "profile lag laggy slow frame rate fps limits spike spikes stutter",
    ),
    (
        "perf scene",
        "cost costs expensive heavy fps gpu every each thing model effect light lights shadow shadows \
         drawing triangles tanks",
    ),
    (
        "perf scene --all",
        "cost costs fps every single thing everything benchmark script scripts list",
    ),
    (
        "perf changing",
        "moves moving every frame redraw redraws lamp lamps shadow shadows cost costs",
    ),
    (
        "perf --variant",
        "cost costs fps every each thing benchmark switch off variant variants faster measure",
    ),
    (
        "perf assets",
        "memory asset assets texture textures mesh meshes sound sounds animations loaded most",
    ),
    (
        "perf network",
        "traffic bandwidth remote remotes busiest replication",
    ),
    ("perf --repeat", "memory leak leaks grow grows growing"),
    ("perf heap", "memory leak leaks holds held luau"),
    (
        "perf analyze",
        "microprofiler scope profiler single recording capture",
    ),
    ("perf compare", "compare builds recordings captures"),
    ("perf analyze --worst", "worst slowest bad frames"),
    (
        "perf analyze --each",
        "every each single frame frames time numbers scope step label over",
    ),
    (
        "perf analyze --during",
        "moment between marks labels recording during span",
    ),
    (
        "sc --visit",
        "room rooms several visit tour picture pictures screenshot screenshots streams random",
    ),
    ("perf means", "mean means name names scope scopes explain"),
    (
        "perf --since",
        "explosion explodes effect event after drops",
    ),
    (
        "net",
        "simulate lag latency ping jitter slow bad internet network bandwidth connection mobile data received",
    ),
    ("publish", "publish deploy release"),
    ("as", "toolbox marketplace"),
    ("ai", "insert free model"),
    ("gm", "generate ai model text"),
    ("tool", "roblox mcp tools"),
    ("collab", "share friend teammate together work"),
    ("upd", "upgrade"),
    ("upd auto", "automatic updates"),
    ("cfg", "settings"),
    ("docs", "guide manual api documentation"),
    ("report", "feedback"),
    ("pi", "import turn unpack rbxl"),
    ("vcm", "git merge conflict"),
    ("mip", "import html css convert ui"),
    ("ip", "import"),
    ("bep", "export save"),
    ("mep", "export"),
    ("fmt", "format"),
    (
        "terrain",
        "heightmap height map world landscape ground voxel biome cave island mountain hill river scatter hole unreachable",
    ),
];

/// Jobs around the published game, which `rbx oc` does: what each command does
/// and the words that ask for it.
pub(crate) const ONLINE: &[(&str, &str, &str)] = &[
    (
        "oc server logs",
        "Logs and errors of the live servers",
        "live",
    ),
    (
        "oc server list",
        "Live servers and their players by version",
        "live online running",
    ),
    (
        "oc universe migrate",
        "Restart the live servers that run an older version",
        "restart outdated",
    ),
    (
        "oc universe message",
        "Send a message to all live servers",
        "announce announcement broadcast",
    ),
    (
        "oc universe",
        "How many play now, visits and votes",
        "visits votes likes",
    ),
    (
        "oc restriction ban",
        "Ban a player; `unban` ends it",
        "ban unban",
    ),
    (
        "oc data get",
        "Read a player's entry, or any other, of a live data store",
        "entry",
    ),
    (
        "oc data upsert",
        "Write the value of an entry of a live data store",
        "entry",
    ),
    (
        "oc data revisions",
        "Earlier versions of an entry of a live data store, such as a player's",
        "old earlier previous revision",
    ),
    (
        "oc fetch",
        "Download a place that the API key reaches",
        "download",
    ),
    (
        "oc place update",
        "Change the name, description or player limit of a place; the start place's name and text are the game's",
        "description title",
    ),
    (
        "oc place history",
        "Published versions of the live place, with author and time",
        "older",
    ),
    ("oc pass create", "Make a game pass", "pass gamepass"),
    ("oc product create", "Make a developer product", "product"),
    (
        "oc analytics metrics",
        "Players, revenue, retention and other figures over time",
        "analytics statistics metrics revenue earn earnings retention",
    ),
    (
        "oc key",
        "What the API key may do; `oc key add NAME` stores one",
        "permission scope",
    ),
];

/// The tools of Studio's own MCP server and the command that does the same.
const ROBLOX_TOOLS: &[(&str, &str)] = &[
    ("list_roblox_studios", "cs"),
    ("get_studio_state", "status"),
    ("search_game_tree", "f"),
    ("inspect_instance", "in"),
    ("script_search", "sg"),
    ("script_grep", "sg"),
    ("script_read", "sr"),
    ("multi_edit", "se"),
    ("execute_luau", "l"),
    ("get_console_output", "co"),
    ("start_stop_play", "play"),
    ("screen_capture", "sc"),
    ("capture_plugin_gui", "sp"),
    ("video_capture", "rs"),
    ("character_navigation", "go"),
    ("user_mouse_input", "inp"),
    ("user_keyboard_input", "inp"),
    ("search_asset", "as"),
    ("insert_asset", "ai"),
    ("upload_image", "iu"),
    ("generate_mesh", "gm"),
    ("generate_procedural_model", "gm --kind"),
    ("generate_animation", "gm --kind"),
    ("generate_avatar", "gm --kind"),
    ("generate_texture", "gm --kind"),
    ("wait_job_finished", "js"),
    ("open_place", "so"),
    ("close_place", "sx"),
    ("save_place", "save"),
    ("list_place", "oc games"),
    ("open_cloud_invoke", "oc request"),
    ("get_permissions", "oc key"),
    ("get_best_practices", "docs"),
    ("list_plugin_guis", "sp"),
    ("open_plugin", "sp"),
    ("list_plugin_actions", "sp"),
    ("generate_scene", "tool"),
    ("segment_mesh", "tool"),
    ("auto_setup_avatar", "tool"),
    ("generate_animation_from_video", "tool"),
    ("list_roblox_skills", "tool"),
    ("get_roblox_skill", "tool"),
    ("http_get", "tool"),
    ("store_image", "tool"),
];

/// The command that does what a tool of Roblox does; `tool` runs one that no
/// other command stands for.
pub(crate) fn of_roblox(tool: &str) -> Option<&'static str> {
    let tool = tool.replace('-', "_");
    let mut tools = ROBLOX_TOOLS.iter();
    tools.find(|(name, _)| *name == tool).map(|(_, line)| *line)
}

/// The guides on how to do a kind of work well, and the words it goes by.
const KINDS: &[(&str, &str)] = &[
    (
        "performance",
        "performance optimize optimise fast faster slow slower lag laggy lags stutter fps heavy",
    ),
    (
        "saves",
        "save saves saved saving datastore data progress profile wipe lost lose loses \
         receipt purchase refund",
    ),
    (
        "security",
        "security secure exploit exploiter cheat cheater hack hacker anticheat dupe validate",
    ),
    (
        "ui",
        "ui gui screen menu hud button popup shop layout mobile phone",
    ),
    (
        "world",
        "world map build building terrain decorate lobby props scenery",
    ),
    (
        "effects",
        "effect effects vfx particle particles glow sound sounds music animation animate tween",
    ),
    (
        "gameplay",
        "gameplay mechanic round npc enemy boss weapon combat pet quest ability feel",
    ),
    (
        "refactoring",
        "refactor split reorganize restructure clean cleanup rename extract",
    ),
    (
        "debugging",
        "debug bug broken error errors crash fix fails wrong",
    ),
];

/// The guide on the kind of work `text` is about, by the most of its words.
pub(crate) fn kind_of_work(text: &str) -> Option<&'static str> {
    let kinds = KINDS.iter().map(|(kind, asks)| {
        let said = words(text).filter(|word| holds(asks, word)).count();
        (said, *kind)
    });
    let most = kinds.clone().map(|(said, _)| said).max()?;
    let mut of_most = kinds.filter(|(said, _)| *said == most && most > 0);
    of_most.next().map(|(_, kind)| kind)
}

/// Words that say nothing about the job.
const PLAIN: &str = "something a an the all my of in into to from for on at with and or how do does can i \
    is as it by that this what which where who why when its until now were was did one take make get show see go use";

/// Words for what nearly every job is done to.
const THINGS: &str = "studio place game file files code script scripts source instance instances part parts \
    object objects change changes changing image images";

/// What commands do to `THINGS`. How a game does the same is another question,
/// so it takes the word for an instance or a script as well.
const DONE: &str = "create write edit find list count run search rename delete remove duplicate";

/// Words for a job that Roblox's documentation has pages on as well.
const SHARED: &str = "automatic updates start end run history property attribute click tap press button drag key \
    keyboard mouse walk jump phone tablet mobile memory lag profile marketplace share settings \
    pass product move character new create import export players color text point animation cycle motion \
    sound gamepad controller screen thumbnail icon every each thing model effect light lights shadow \
    asset texture mesh sounds animations loaded most remote remotes event after fires begin begins \
    around behind below shape flicker faces z fighting room rooms visit tour streams try swap other random numbers wait moves moving lamp lamps everything during names \
    happens count list class many several long keep connection connections loop minutes module without \
    another turn turns before same result answer write pass off switch luau scope single drawing";

/// The most commands a misspelled name or a job is answered with.
const SHOWN: usize = 4;

/// Whether a word says nothing about the job.
pub(super) fn is_plain(word: &str) -> bool {
    words(PLAIN).any(|plain| plain == word)
}

/// Whether a word names what nearly every job is done to.
pub(super) fn is_thing(word: &str) -> bool {
    words(THINGS).any(|thing| thing == word)
}

/// Whether a text has the name of an API in it, such as `Humanoid.MoveTo`.
pub(crate) fn names_an_api(text: &str) -> bool {
    text.split_whitespace().any(|word| {
        let inner = word.trim_matches(|letter: char| !letter.is_ascii_alphanumeric());
        let mut pairs = inner.as_bytes().windows(2);
        inner.contains(['.', ':'])
            || pairs.any(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase())
    })
}

pub(super) fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|letter: char| !letter.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
}

/// `changed` and `changing` as one word.
fn stem(word: &str) -> &str {
    let mut endings = ["ing", "ed", "es", "s", "e"].iter();
    let stem = endings.find_map(|end| word.strip_suffix(end).filter(|stem| stem.len() > 2));
    // The service is not one light.
    let stem = stem.filter(|_| !word.eq_ignore_ascii_case("lighting"));
    stem.unwrap_or(word)
}

fn holds(text: &str, word: &str) -> bool {
    words(text).any(|known| stem(known).eq_ignore_ascii_case(stem(word)))
}

/// The command lines that say most of the job in `text`, and whether that
/// answers it: a word they leave open, or one that Roblox's documentation has
/// pages on as well, does not, unless a short command's own name stands beside
/// it. A name of an API is no job.
pub(crate) fn asked(root: &Command, text: &str) -> (Vec<String>, bool) {
    if let Some(line) = of_roblox(text) {
        return (vec![line.to_string()], true);
    }
    if names_an_api(text) {
        return (Vec::new(), false);
    }
    let text = text.to_ascii_lowercase();
    let all = words(&text).collect::<Vec<_>>();
    let job = all.iter().copied();
    let job = job.filter(|word| !is_plain(word) && !is_thing(word));
    let mut job = job.collect::<Vec<_>>();
    if job.is_empty() && all.len() == 1 {
        job.clone_from(&all);
    }
    let others = root
        .get_subcommands()
        .filter(|command| !command.is_hide_set())
        .map(Command::get_name)
        .filter(|name| JOBS.iter().all(|(line, _)| line != name));
    let online = ONLINE.iter().map(|(line, _, asks)| (*line, *asks));
    let others = others.map(|name| (name, ""));
    let lines = JOBS.iter().copied().chain(online).chain(others);
    let (mut best, mut found) = ((1, 0, 0), Vec::new());
    let (mut ours, mut named) = (false, false);
    for (line, asks) in lines {
        let name = line.split(" -").next().unwrap_or(line);
        let command = root.find_subcommand(name);
        let aliases = command.into_iter().flat_map(Command::get_all_aliases);
        let names = std::iter::once(name).chain(aliases).collect::<Vec<_>>();
        let help = about(root, line);
        let own = |word: &str| holds(asks, word) || name == line && names.contains(&word);
        let part = |word: &str| names.iter().any(|name| holds(name, word));
        let told = |word: &str| own(word) || part(word) || holds(&help, word);
        let count = |words: &[&str], said: &dyn Fn(&str) -> bool| {
            words.iter().filter(|word| said(word)).count()
        };
        let rank = (
            count(&job, &told),
            count(&job, &own),
            count(&all, &|word| word.len() > 3 && told(word)),
        );
        if rank < best {
            continue;
        }
        if rank > best {
            (best, ours, named) = (rank, false, false);
            found.clear();
        }
        if rank.1 > 0 || job.len() > 1 && name == line && count(&job, &part) > 0 {
            // The command that goes by the very word stands first.
            let called = name == line && names.iter().any(|name| job.contains(name));
            let at = if called { 0 } else { found.len() };
            found.insert(at, line.to_string());
        }
        named |= job.iter().any(|word| *word == line && word.len() <= 3);
        ours |= job
            .iter()
            .any(|word| holds(asks, word) && !holds(SHARED, word));
    }
    let any = |list: &str| words(list).any(|word| all.contains(&word));
    ours |= any("instance instances") || any("script scripts code luau") && any(DONE);
    let whole = best.0 == job.len();
    let mostly = (ours || named) && best.0 * 2 >= job.len();
    if !(whole || mostly) {
        found.clear();
    }
    found.truncate(SHOWN);
    let ours = (ours && whole || named) && !found.is_empty();
    (found, ours)
}

/// The command lines whose names, or whose words for a job, are spelled most
/// like `name`.
fn near(parent: &Command, top: bool, name: &str) -> Vec<String> {
    let commands = parent
        .get_subcommands()
        .filter(|command| !command.is_hide_set())
        .flat_map(|command| {
            let line = command.get_name();
            let names = std::iter::once(line).chain(command.get_all_aliases());
            names.map(move |name| (name, line))
        });
    let jobs = JOBS
        .iter()
        .filter(|_| top)
        .flat_map(|(line, asked)| words(asked).map(move |word| (word, *line)));
    let mut found = commands
        .chain(jobs)
        .filter_map(|(known, line)| {
            let begun = name.len() > 2 && known.starts_with(name);
            let distance = if begun { 0 } else { edit_distance(name, known) };
            let other_start = known.chars().next() != name.chars().next();
            (distance <= ((name.len() + 1) / 3).clamp(1, 3) && known.len() > 2)
                .then_some(((distance, other_start), line))
        })
        .collect::<Vec<_>>();
    let nearest = found.iter().map(|(distance, _)| *distance).min();
    found.retain(|(distance, _)| Some(*distance) == nearest);
    let mut lines = Vec::new();
    for (_, line) in found {
        if lines.len() < SHOWN && !lines.iter().any(|known| known == line) {
            lines.push(line.to_string());
        }
    }
    lines
}

/// What the examples of a command say beside `rbx perf scene`, an action
/// that is no command of its own, or beside its option.
fn example_of(parent: &Command, line: &str) -> Option<String> {
    let command = parent.find_subcommand(line.split(' ').next()?)?;
    let examples = command.get_after_help()?.to_string();
    let (action, option) = line.split_once(" -").unwrap_or((line, ""));
    let shown = format!("rbx {action} ");
    let option = format!(" -{option}");
    let mut lines = examples.lines().map(str::trim);
    let line = lines.find(|example| {
        let rest = example.strip_prefix(&shown);
        let told = rest.is_some_and(|rest| rest.trim().contains("  "));
        told && (action == line || example.contains(&option))
    })?;
    line.rsplit_once("  ")
        .map(|(_, text)| text.trim().to_owned())
}

/// What a command line does, as its help says: the start of the option's where
/// it has one.
pub(crate) fn about(parent: &Command, line: &str) -> String {
    if let Some((_, about, _)) = ONLINE.iter().find(|(online, ..)| *online == line) {
        return (*about).to_string();
    }
    if line == "--version" {
        return "The version of rbx".to_owned();
    }
    let (command, option) = match line.strip_prefix('-') {
        Some(option) => (Some(parent), Some(option)),
        None => {
            let mut parts = line.split(" -");
            let mut names = parts.next().unwrap_or_default().split(' ');
            let command = names.try_fold(parent, |parent, name| parent.find_subcommand(name));
            (command, parts.next())
        }
    };
    let option = option.and_then(|option| {
        let long = option.strip_prefix('-');
        command?.get_arguments().find(|arg| match long {
            Some(long) => arg.get_long() == Some(long),
            None => arg.get_short() == option.chars().next(),
        })
    });
    if command.is_none()
        && let Some(text) = example_of(parent, line)
    {
        return text;
    }
    let Some(option) = option else {
        let text = command.and_then(Command::get_about);
        return text.map(ToString::to_string).unwrap_or_default();
    };
    let text = option.get_help().map(ToString::to_string);
    let text = text.unwrap_or_default();
    let ends = [". ", " (", ": "].iter().filter_map(|end| text.find(end));
    text[..ends.min().unwrap_or(text.len())].to_owned()
}

/// The error for a command name Renium does not know.
pub(crate) fn unknown(path: &[String]) -> anyhow::Error {
    if path.is_empty() {
        return anyhow::anyhow!("Missing command. rbx --help lists commands");
    }
    let root = super::command();
    let mut parent = &root;
    let known = path.iter().take_while(|segment| {
        let below = parent.find_subcommand(segment);
        parent = below.unwrap_or(parent);
        below.is_some()
    });
    let (parents, words) = path.split_at(known.count());
    let name = if parents.is_empty() {
        words.join(" ")
    } else {
        words.first().cloned().unwrap_or_default()
    };
    let lower = name.to_ascii_lowercase();
    let mut lines = match parents {
        [] => asked(&root, &lower).0,
        _ => Vec::new(),
    };
    if lines.is_empty() {
        lines = near(parent, parents.is_empty(), &lower);
    }
    let listing = std::iter::once("rbx")
        .chain(parents.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    let mut told = lines
        .iter()
        .map(|line| format!("`{listing} {line}` ({})", about(parent, line)))
        .collect::<Vec<_>>();
    let last = told.pop();
    match (told.is_empty(), last) {
        (true, Some(one)) => anyhow::anyhow!("Unknown command '{name}'. Did you mean {one}?"),
        (false, Some(last)) => anyhow::anyhow!(
            "Unknown command '{name}'. Did you mean {} or {last}?",
            told.join(", ")
        ),
        (_, None) if parents.is_empty() => anyhow::anyhow!(
            "Unknown command '{name}'. `rbx --help` lists the commands, `rbx docs WORDS` finds one by its job and `rbx plugin list` shows those of plugins"
        ),
        (_, None) => {
            anyhow::anyhow!("Unknown command '{name}'. `{listing} --help` lists the commands")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn silent(command: &Command, line: &str, found: &mut Vec<String>) {
        if command.get_about().is_none() {
            found.push(line.to_owned());
        }
        for arg in command.get_arguments().filter(|arg| !arg.is_hide_set()) {
            let choices = arg.get_action().takes_values() && !arg.get_possible_values().is_empty();
            if arg.get_help().is_none() && !choices {
                found.push(format!("{line}: {}", arg.get_id()));
            }
        }
        for below in command.get_subcommands().filter(|one| !one.is_hide_set()) {
            silent(below, &format!("{line} {}", below.get_name()), found);
        }
    }

    #[test]
    fn the_help_says_what_every_command_and_option_does() {
        let mut found = Vec::new();
        for command in crate::cli::command().get_subcommands() {
            if !command.is_hide_set() {
                silent(command, command.get_name(), &mut found);
            }
        }
        assert!(found.is_empty(), "without a word: {}", found.join("\n"));
        assert_eq!(
            about(&crate::cli::command(), "--version"),
            "The version of rbx"
        );
    }

    #[test]
    fn a_job_done_to_an_instance_is_one_for_renium() {
        let root = crate::cli::command();
        for (job, ours) in [("create an instance", true), ("create a pass", false)] {
            let (lines, is_ours) = asked(&root, job);
            assert_eq!(is_ours, ours, "{job}: {lines:?}");
        }
        for (text, is_api) in [
            ("MoveTo", true),
            ("Humanoid:Move", true),
            ("scale the GUI", false),
        ] {
            assert_eq!(names_an_api(text), is_api, "{text}");
        }
    }
}
