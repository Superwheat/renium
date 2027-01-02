//! `rbx tool`, which runs a tool of Studio's own MCP server, and the kinds of
//! `rbx gm` that Roblox makes through one.
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use super::commands::daemon_result;
use super::op;
use crate::app::output::{emit_global_output, print_json_output};
use crate::cli::jobs::of_roblox;
use crate::cli::{BridgeConnectionArgs, GenerateModelArgs, MadeKind, ToolArgs};

/// How long a tool may take before its command answers with a job.
const TOOL_WAIT_SECONDS: f64 = 100.0;

fn ask(
    project: Option<&Path>,
    parameters: Value,
    bridge: Option<&BridgeConnectionArgs>,
) -> Result<Value> {
    let mut answer = daemon_result(op::STUDIO_TOOL, project, parameters, false, bridge)?;
    if let Some(job) = answer["jobId"].as_str() {
        answer["next"] = json!(format!("rbx js {job} --wait-seconds 120"));
    }
    Ok(answer)
}

/// Runs a tool to its end and gives what it answered.
pub(crate) fn run(project: Option<&Path>, tool: &str, arguments: &Value) -> Result<Value> {
    let parameters =
        json!({ "tool": tool, "arguments": arguments, "waitSeconds": TOOL_WAIT_SECONDS });
    let mut answer = ask(project, parameters, None)?;
    while let Some(job) = answer["jobId"].as_str() {
        answer = job_answer(project, job, 120.0)?;
    }
    Ok(answer)
}

pub(crate) fn job_answer(project: Option<&Path>, job: &str, wait: f64) -> Result<Value> {
    ask(project, json!({ "job": job, "waitSeconds": wait }), None)
}

fn first_sentence(text: &str) -> &str {
    let line = text.trim().lines().next().unwrap_or_default();
    line.find(". ").map_or(line, |end| &line[..=end])
}

fn listing(tools: &[Value]) -> String {
    let name = |tool: &Value| tool["name"].as_str().unwrap_or_default().to_string();
    let mut named = tools
        .iter()
        .map(|tool| (name(tool), tool))
        .collect::<Vec<_>>();
    named.sort_by(|a, b| a.0.cmp(&b.0));
    let (own, others): (Vec<_>, Vec<_>) =
        (named.iter()).partition(|(name, _)| of_roblox(name).is_some_and(|line| line != "tool"));
    let mut lines = (others.iter())
        .map(|(name, tool)| {
            let about = tool["description"].as_str().unwrap_or_default();
            format!("{name}: {}", first_sentence(about))
        })
        .collect::<Vec<_>>();
    let own = (own.iter())
        .filter_map(|(name, _)| Some(format!("{name} = rbx {}", of_roblox(name)?)))
        .collect::<Vec<_>>();
    lines.push(format!("Commands of rbx do these: {}", own.join(", ")));
    lines.join("\n")
}

fn about(tool: &Value) -> String {
    let schema = &tool["inputSchema"];
    let required = schema["required"].as_array().cloned().unwrap_or_default();
    let options = schema["properties"].as_object().into_iter().flatten();
    let options = options
        .filter(|(name, _)| !matches!(name.as_str(), "studio_id" | "async"))
        .map(|(name, option)| {
            let kind = match option["enum"].as_array() {
                Some(values) => values
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("|"),
                None => option["type"].as_str().unwrap_or("value").to_string(),
            };
            let needed = match required.contains(&json!(name)) && name != "datamodel_type" {
                true => ", required",
                false => "",
            };
            let text = option["description"].as_str().unwrap_or_default();
            format!("{name} ({kind}{needed}): {text}")
        });
    let text = tool["description"].as_str().unwrap_or_default();
    std::iter::once(text.trim().to_string())
        .chain(options)
        .collect::<Vec<_>>()
        .join("\n")
}

/// `NAME=VALUE` words, or one JSON object, as the arguments of a tool.
fn arguments(words: &[String]) -> Result<Value> {
    if let [word] = words
        && word.trim_start().starts_with('{')
    {
        return serde_json::from_str(word).context("The arguments are not JSON");
    }
    let mut given = Map::new();
    for word in words {
        let (name, value) = word
            .split_once('=')
            .with_context(|| format!("Give arguments as NAME=VALUE, not {word:?}"))?;
        given.insert(name.to_string(), json!(value));
    }
    Ok(Value::Object(given))
}

pub(crate) fn tool_command(args: ToolArgs, project: Option<&Path>) -> Result<()> {
    let name = args.name.map(|name| name.replace('-', "_"));
    let name = match name {
        Some(name) if !args.about => name,
        name => return tools_command(name.as_deref(), &args.bridge, project),
    };
    let parameters = json!({
        "tool": name,
        "arguments": arguments(&args.arguments)?,
        "waitSeconds": args.wait_job.unwrap_or(TOOL_WAIT_SECONDS),
    });
    let answer = ask(project, parameters, Some(&args.bridge))?;
    match (answer["text"].as_str(), answer.as_object()) {
        (Some(text), Some(fields)) if fields.len() == 1 => emit_global_output(&answer, text),
        _ => print_json_output(&answer, false),
    }
}

fn tools_command(
    name: Option<&str>,
    bridge: &BridgeConnectionArgs,
    project: Option<&Path>,
) -> Result<()> {
    let listed = ask(project, json!({}), Some(bridge))?;
    let tools = listed["tools"].as_array().cloned().unwrap_or_default();
    let Some(name) = name else {
        return emit_global_output(&listed, &listing(&tools));
    };
    let tool = (tools.iter())
        .find(|tool| tool["name"] == name)
        .with_context(|| format!("There is no tool {name}; `rbx tool` lists them"))?;
    emit_global_output(tool, &about(tool))
}

/// A name for what a description is of: `mossy old bricks` is `MossyOldBricks`.
fn name_from(prompt: &str) -> String {
    let words = prompt
        .split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| !word.is_empty() && !matches!(*word, "a" | "an" | "the"));
    let capital = |word: &str| {
        let mut letters = word.chars();
        let first = letters
            .next()
            .map(|letter| letter.to_uppercase().to_string());
        first.unwrap_or_default() + letters.as_str()
    };
    words.take(4).map(capital).collect()
}

/// What `rbx gm` asks for of this kind: the tool, its arguments, the name its
/// picture goes by there and where to find what it made.
struct Order {
    tool: &'static str,
    arguments: Value,
    image: &'static str,
    place: Value,
}

fn order(args: &GenerateModelArgs) -> Result<Order> {
    let prompt = args.prompt.as_deref().unwrap_or_default();
    let name = args.name.clone().unwrap_or_else(|| name_from(prompt));
    let parts = (!args.parts.is_empty()).then(|| args.parts.join(","));
    let to = json!({ "name": args.name, "parentPath": args.parent });
    let (tool, arguments, image, place) = match args.kind {
        MadeKind::Mesh => {
            let size = args
                .size
                .as_deref()
                .map(super::tools::model_size)
                .transpose()?;
            (
                "generate_mesh",
                json!({
                    "textPrompt": args.prompt,
                    "maxTriangles": args.max_triangles,
                    "partNames": parts,
                    "segmentation": args.segmentation,
                    "size": size.map(|[x, y, z]| json!({ "x": x, "y": y, "z": z })),
                }),
                "hintImage",
                to,
            )
        }
        MadeKind::Parts => (
            "generate_procedural_model",
            json!({
                "prompt": prompt,
                "partNames": parts,
                "segmentation": args.segmentation,
            }),
            "attachedImageUri",
            to,
        ),
        MadeKind::Animation => (
            "generate_animation",
            json!({
                "textPrompt": args.prompt,
                "duration": args.seconds,
                "inputAssetId": args.from.map(|id| id.to_string()),
            }),
            "",
            to,
        ),
        MadeKind::Avatar => (
            "generate_avatar",
            json!({ "textPrompt": prompt, "avatarName": name }),
            "attachedImageUri",
            json!({ "made": format!("Workspace.{name}"), "parentPath": args.parent }),
        ),
        MadeKind::Texture => (
            "generate_texture",
            json!({ "textPrompt": args.prompt, "instance_path": args.on }),
            "hintImage",
            json!({ "path": args.on }),
        ),
    };
    let mut arguments = arguments;
    if let Some(given) = arguments.as_object_mut() {
        given.retain(|_, value| !value.is_null());
    }
    Ok(Order {
        tool,
        arguments,
        image,
        place,
    })
}

/// Refuses an option that the kind has no use for.
pub(super) fn check(args: &GenerateModelArgs) -> Result<()> {
    use MadeKind::{Animation, Avatar, Mesh, Parts, Texture};
    let options: &[(&str, bool, &[MadeKind])] = &[
        (
            "--image",
            args.image.is_some(),
            &[Mesh, Parts, Avatar, Texture],
        ),
        ("--image-asset-id", args.image_asset_id.is_some(), &[Mesh]),
        (
            "--parent",
            args.parent.is_some(),
            &[Mesh, Parts, Animation, Avatar],
        ),
        (
            "--name",
            args.name.is_some(),
            &[Mesh, Parts, Animation, Avatar],
        ),
        ("--size", args.size.is_some(), &[Mesh]),
        ("--max-triangles", args.max_triangles.is_some(), &[Mesh]),
        (
            "--generate-textures",
            args.generate_textures.is_some(),
            &[Mesh],
        ),
        ("--unanchored", args.unanchored, &[Mesh]),
        ("--part", !args.parts.is_empty(), &[Mesh, Parts]),
        (
            "--segmentation",
            args.segmentation.is_some(),
            &[Mesh, Parts],
        ),
        ("--seconds", args.seconds.is_some(), &[Animation]),
        ("--from", args.from.is_some(), &[Animation]),
        ("--on", args.on.is_some(), &[Texture]),
    ];
    let unfit = (options.iter()).find(|(_, given, kinds)| *given && !kinds.contains(&args.kind));
    if let Some((option, _, kinds)) = unfit {
        let kinds = kinds.iter().map(|kind| kind.name()).collect::<Vec<_>>();
        bail!("{option} goes with --kind {} only", kinds.join(", "));
    }
    if args.kind == Texture && args.on.is_none() {
        bail!("Name the MeshPart or Model that gets the texture: --on Workspace.Crate");
    }
    let told = args.prompt.as_deref().is_some_and(|text| !text.is_empty());
    let shown = args.image.is_some() || args.image_asset_id.is_some();
    if !told && !shown && args.from.is_none() {
        bail!("Describe what to make, or show it with --image FILE");
    }
    if args.image.is_some()
        && (args.image_asset_id.is_some() || args.unanchored || args.generate_textures.is_some())
    {
        bail!("--image-asset-id, --unanchored and --generate-textures do not go with --image");
    }
    Ok(())
}

/// Makes what only Roblox's own tools make.
pub(crate) fn generate(args: &GenerateModelArgs, project: Option<&Path>) -> Result<Value> {
    check(args)?;
    let order = order(args)?;
    let image = args.image.as_ref().map(std::path::absolute).transpose()?;
    if let Some(image) = image.as_ref().filter(|image| !image.is_file()) {
        bail!("There is no picture {}", image.display());
    }
    let parameters = json!({
        "tool": order.tool,
        "arguments": order.arguments,
        "image": image.map(|file| json!({ "file": file, "as": order.image })),
        "place": order.place,
        "waitSeconds": args.wait_job.unwrap_or(0.0),
    });
    ask(project, parameters, Some(&args.bridge))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_takes_named_values_or_one_object() {
        let words = |words: &[&str]| words.iter().map(ToString::to_string).collect::<Vec<_>>();
        let given = arguments(&words(&["prompt=a = b", "parts=[\"Lid\"]"])).unwrap();
        assert_eq!(given, json!({ "prompt": "a = b", "parts": "[\"Lid\"]" }));
        let whole = arguments(&words(&["{\"timeout\":5}"])).unwrap();
        assert_eq!(whole["timeout"], 5);
        assert!(arguments(&words(&["prompt"])).is_err());
    }

    #[test]
    fn a_tool_that_takes_longer_is_asked_until_it_is_done() {
        crate::daemon::TEST_DAEMON.set(Some(|operation, asked| {
            assert_eq!(operation, op::STUDIO_TOOL);
            match asked["job"].as_str() {
                None => json!({ "jobId": "one" }),
                Some("one") => json!({ "jobId": "two" }),
                Some(job) => json!({ "done": job, "waited": asked["waitSeconds"] }),
            }
        }));
        let begun = ask(None, json!({ "tool": "a" }), None).unwrap();
        assert!(begun["next"].as_str().unwrap().starts_with("rbx js one"));
        let told = run(None, "a", &json!({})).unwrap();
        assert_eq!(told, json!({ "done": "two", "waited": 120.0 }));
        crate::daemon::TEST_DAEMON.set(None);
    }

    #[test]
    fn a_description_gives_the_name() {
        assert_eq!(
            name_from("a mossy old brick wall, wet"),
            "MossyOldBrickWall"
        );
    }
    fn made(words: &[&str]) -> Result<Value> {
        use clap::Parser as _;
        let typed = [&["rbx", "gm"][..], words].concat();
        let args = match crate::cli::Cli::try_parse_from(typed)?.command {
            crate::cli::Commands::GenerateModel(args) => args,
            _ => unreachable!(),
        };
        check(&args)?;
        let order = order(&args)?;
        Ok(json!([order.tool, order.arguments, order.place]))
    }

    #[test]
    fn each_kind_asks_its_own_tool_for_what_was_given() {
        let parts = ["--part", "Lid", "--part", "Hinge"];
        let to = ["--name", "Chest", "--parent", "Workspace.Made"];
        let place = json!({ "name": "Chest", "parentPath": "Workspace.Made" });
        let given = |words: &[&str]| made(words).unwrap();
        assert_eq!(
            given(&[&["a chest", "--size", "2,3,4"][..], &parts, &to].concat()),
            json!(["generate_mesh", {
                "textPrompt": "a chest",
                "partNames": "Lid,Hinge",
                "size": { "x": 2.0, "y": 3.0, "z": 4.0 },
            }, place])
        );
        assert_eq!(
            given(&[&["a chest", "--kind", "parts"][..], &parts, &to].concat()),
            json!(["generate_procedural_model", {
                "prompt": "a chest",
                "partNames": "Lid,Hinge",
            }, place])
        );
        let walk = ["a limp", "--kind", "animation", "--seconds", "3", "--from"];
        assert_eq!(
            given(&[&walk[..], &["77"], &to].concat()),
            json!(["generate_animation", {
                "textPrompt": "a limp",
                "duration": 3.0,
                "inputAssetId": "77",
            }, place])
        );
        assert_eq!(
            given(&["the old knight", "--kind", "avatar"]),
            json!(["generate_avatar", {
                "textPrompt": "the old knight",
                "avatarName": "OldKnight",
            }, { "made": "Workspace.OldKnight", "parentPath": null }])
        );
        assert_eq!(
            given(&["rust", "--kind", "texture", "--on", "Workspace.Crate"]),
            json!(["generate_texture", {
                "textPrompt": "rust",
                "instance_path": "Workspace.Crate",
            }, { "path": "Workspace.Crate" }])
        );
    }

    #[test]
    fn what_a_kind_has_no_use_for_is_refused() {
        for (words, told) in [
            (
                &["x", "--kind", "avatar", "--size", "1,1,1"][..],
                "--size goes with --kind mesh only",
            ),
            (
                &["x", "--seconds", "3"],
                "--seconds goes with --kind animation only",
            ),
            (&["x", "--kind", "texture"], "--on Workspace.Crate"),
            (&[], "Describe what to make"),
            (
                &["--image", "a.png", "--unanchored"],
                "do not go with --image",
            ),
        ] {
            let error = made(words).unwrap_err().to_string();
            assert!(error.contains(told), "{words:?}: {error}");
        }
    }

    #[test]
    fn the_tools_that_rbx_does_itself_are_named_by_its_commands() {
        let tools = [
            json!({ "name": "generate_mesh", "description": "Makes a mesh." }),
            json!({
                "name": "generate_scene",
                "description": "Builds a scene. It takes a while.\nMore.",
                "inputSchema": {
                    "required": ["prompt", "datamodel_type"],
                    "properties": {
                        "studio_id": { "type": "string" },
                        "datamodel_type": { "enum": ["Edit", "Server"], "description": "Where" },
                        "prompt": { "type": "string", "description": "What" },
                    },
                },
            }),
        ];
        assert_eq!(
            listing(&tools),
            "generate_scene: Builds a scene.\nCommands of rbx do these: generate_mesh = rbx gm"
        );
        let about = about(&tools[1]);
        assert!(
            about.contains("\nprompt (string, required): What"),
            "{about}"
        );
        assert!(
            about.contains("\ndatamodel_type (Edit|Server): Where"),
            "{about}"
        );
        assert!(!about.contains("studio_id"), "{about}");
    }
}
