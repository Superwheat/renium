pub(super) const COMMAND_EXAMPLES: &[(&str, &str)] = &[
    (
        "native-probe",
        "Examples:\n  rbx native-probe --pid 1234\n  rbx native-probe --pid 1234 --require-native",
    ),
    (
        "native-patch",
        "Examples:\n  rbx native-patch status\n  rbx native-patch list\n  rbx native-patch update\n  rbx native-patch update --studio 0.749.0.7491426\n  rbx native-patch clear --studio 0.749.0.7491426",
    ),
    (
        "audio",
        "Examples:\n  rbx audio auto --global\n  rbx audio status --global\n  rbx audio off --global\n  rbx audio mute\n  rbx audio unmute\n  rbx audio auto\n  rbx audio off\n  rbx audio status",
    ),
    (
        "fps",
        "Examples:\n  rbx fps unlock --global\n  rbx fps status --global\n  rbx fps default --global\n  rbx fps unlock\n  rbx fps unlock --player 1\n  rbx fps unlock --server\n  rbx fps default\n  rbx fps status",
    ),
    (
        "publish",
        "Examples:\n  rbx publish --dry-run\n  rbx --place lobby publish\n  rbx publish --open-cloud\n  rbx publish --open-cloud --file build.rbxl --universe 123 --place-id 456",
    ),
    (
        "access",
        "Examples:\n  rbx access mode\n  rbx access read Workspace StreamingEnabled\n  rbx access read ReplicatedStorage.Shared.PackageLink Status ServerStorage.Tools.PackageLink\n  rbx access call HttpRbxApiService GetDocumentationUrl '[\"studio\"]'\n  rbx access batch HttpRbxApiService GetDocumentationUrl '[[\"studio\"],[\"cloud\"]]'\n  rbx access approve REQUEST_ID",
    ),
    (
        "perf",
        "Examples:\n  rbx perf snapshot --player 1\n  rbx perf start --player 1 --seconds 10\n  rbx perf stop --player 1 --capture ID\n  rbx perf export --player 1 --capture ID --out trace.json",
    ),
    (
        "gfx",
        "Examples:\n  rbx gfx\n  rbx gfx max\n  rbx gfx set --play 21 --player 1\n  rbx gfx set --edit auto\n  rbx gfx restore",
    ),
    (
        "net",
        "Examples:\n  rbx net presets\n  rbx net set --player 1 --preset mid\n  rbx net set --player 1 --in-delay 50 --out-jitter 10\n  rbx net show --player 2\n  rbx net restore --player 1",
    ),
    (
        "plugin",
        "Examples:\n  rbx plugin new my-workflow\n  rbx plugin install ./my-workflow\n  rbx plugin list\n  rbx my-workflow hello --name World",
    ),
    (
        "ck",
        "Examples:\n  rbx ck\n  rbx ck src/ServerScriptService\n  rbx ck src/ServerScriptService/Main.server.luau src/ReplicatedStorage/Config.luau\n  Get-Content -Raw script.luau | rbx ck -",
    ),
    ("fmt", "Examples:\n  rbx fmt ."),
    ("pv", "Examples:\n  rbx pv"),
    ("xp", "Examples:\n  rbx xp src/Workspace/Door"),
    (
        "cfg",
        "Examples:\n  rbx cfg list\n  rbx cfg get liveSync.initialSyncPriority\n  rbx cfg set liveSync.initialSyncPriority reconcile",
    ),
    ("ad", "Examples:\n  rbx ad validate"),
    (
        "ir",
        "Examples:\n  rbx ir --preview\n  rbx ir default.project.json --apply",
    ),
    ("init", "Examples:\n  rbx init ."),
    ("build", "Examples:\n  rbx build"),
    (
        "q",
        "Examples:\n  rbx q Place.rbxl -n Reward\n  rbx q Place.rbxl --source \"Free car\"\n  rbx q Place.rbxl -c Workspace --props PlayerCharacterDestroyBehavior,Gravity",
    ),
    (
        "cmp",
        "Examples:\n  rbx cmp Place.rbxl\n  rbx cmp Before.rbxl --full --all\n  rbx cmp Before.rbxl After.rbxlx --full --all",
    ),
    ("dr", "Examples:\n  rbx dr"),
    (
        "report",
        "Examples:\n  rbx report -m \"lon dropped my Lighting edit after the pull\"\n  rbx report --since 30 --no-transcript",
    ),
    (
        "docs",
        "Examples:\n  rbx docs sync\n  rbx docs playtest\n  rbx docs",
    ),
    ("dm", "Examples:\n  rbx dm list"),
    ("so", "Examples:\n  rbx so Place.rbxl\n  rbx so 123:456"),
    ("ro", "Examples:\n  rbx ro Place.rbxl\n  rbx --place 456 ro"),
    ("sx", "Examples:\n  rbx sx --save"),
    ("status", "Examples:\n  rbx status --all"),
    ("upd", "Examples:\n  rbx upd"),
    (
        "oc",
        "Categories from data to server take ACTION [VALUE]...; `rbx oc CATEGORY --help` lists each action with its values, method and path.\n\nExamples:\n  rbx oc key add studio\n  rbx oc games \"Brainrot Town\"\n  rbx oc fetch \"Brainrot Town\" -r ./BrainrotTown\n  rbx oc key\n  rbx oc universe\n  rbx oc server list\n  rbx oc server find 61146e49-9b1a-496d-ab0e-acb8122eba02\n  rbx oc server logs 2797 61146e49-9b1a-496d-ab0e-acb8122eba02 -l 1000 --severity error --grep DataStore\n  rbx oc data entries Players --all\n  rbx oc analytics metrics --field metric=DailyActiveUsers --field granularity=OneDay --field startTime=2026-01-01T00:00:00Z --field endTime=2026-02-01T00:00:00Z\n  rbx oc event list --limit 10",
    ),
    (
        "ip",
        "Examples:\n  rbx ip ./Shared.server.luau --path-json '[\"ServerScriptService\",\"Shared\"]'\n  rbx ip ./SharedFolder --destination src/ReplicatedStorage/Shared --dry-run\n  rbx mip ServerStorage -I editor:parent -m car.rbxm   # model files",
    ),
    (
        "cr",
        "Examples:\n  rbx cr Workspace --class-name Part --name Door",
    ),
    (
        "cp",
        "Examples:\n  rbx cp Workspace --settings-id editor:source --parent-settings-id editor:parent",
    ),
    (
        "mv",
        "Examples:\n  rbx mv Workspace -i editor:item -I editor:parent\n  rbx mv Workspace -i editor:item --to-service ReplicatedStorage",
    ),
    (
        "rn",
        "Examples:\n  rbx rn Workspace Door --settings-id editor:item",
    ),
    (
        "rm",
        "Examples:\n  rbx rm Workspace --settings-id editor:item",
    ),
    (
        "upl",
        "Examples:\n  rbx upl ReplicatedStorage --settings-id editor:package",
    ),
    ("pd", "Examples:\n  rbx pd ReplicatedStorage.testPackage"),
    (
        "pp",
        "Examples:\n  rbx pp ReplicatedStorage.testPackage\n  rbx pp ReplicatedStorage.testPackage --timeout 300",
    ),
    ("pu", "Examples:\n  rbx pu ReplicatedStorage.testPackage"),
    (
        "mip",
        "Examples:\n  rbx mip ReplicatedStorage --parent-settings-id editor:parent --model car.rbxm",
    ),
    (
        "mep",
        "Examples:\n  rbx mep Workspace --settings-id editor:model --output model.rbxm",
    ),
    ("pl", "Examples:\n  rbx pl"),
    ("bd", "Examples:\n  rbx bd"),
    ("ed", "Examples:\n  rbx ed"),
    ("co", "Examples:\n  rbx co --player 1 --limit 20"),
    (
        "l",
        "Examples:\n  rbx l \"return game.PlaceId\"\n\nNote: Edit-mode chunks run in the plugin thread (auto-yielded by Renium's sandbox); yield with task.wait() in long loops.",
    ),
    (
        "lc",
        "Examples:\n  rbx lc \"return game.PlaceId\" 1\n  rbx lc -f probe.luau 1\n  rbx lc -t 30 --detach probe \"state.n = 0 while true do state.n += 1 task.wait(1) end\" 1\n  rbx lc --collect probe 1 --stop",
    ),
    ("dev", "Examples:\n  rbx dev set \"iPhone 16 Pro\""),
    (
        "pf",
        "Examples:\n  rbx pf ls\n  rbx pf use iphone-11\n  rbx pf show\n  rbx pf off\n  rbx pf adv cpu=25 cores=2 headroom=1g prio=low",
    ),
    ("as", "Examples:\n  rbx as \"sports car\" --limit 10"),
    ("ai", "Examples:\n  rbx ai 123456789"),
    ("gm", "Examples:\n  rbx gm \"small wooden cabin\""),
    ("js", "Examples:\n  rbx js job-id --wait-seconds 30"),
    (
        "iu",
        "Local files upload through Open Cloud and need an API key (`rbx oc key add NAME`, or ROBLOX_API_KEY); the creator is --user or --group, else Studio's signed-in user.\n\nExamples:\n  rbx iu icon.png --user 123456",
    ),
    ("ss", "Examples:\n  rbx ss DataStore UpdateAsync"),
    (
        "sg",
        "Examples:\n  rbx sg \"DailyReward\"\n  rbx sg DailyReward --fn\n  rbx sg -E 'Fire(Server|AllClients)' --in DataHandler --not Admin",
    ),
    (
        "sr",
        "Examples:\n  rbx sr src/ServerScriptService/Main.server.luau\n  rbx sr src/ServerScriptService/Main.server.luau --outline\n  rbx sr src/ServerScriptService/Main.server.luau --fn onPlayerAdded\n  rbx sr ServerScriptService.Main:1-40 src/ReplicatedStorage/Config.luau:120-\n  rbx sr Main:1-40 Config --all",
    ),
    (
        "play",
        "Examples:\n  rbx play\n  rbx play -x\n  rbx play -s --until \"shared.RoundHandler.GameState == 'InRound'\" --result \"shared.RoundHandler:Snapshot()\"",
    ),
    (
        "test",
        "Examples:\n  rbx test --push --until \"shared.Ready\" --server \"return shared.State\" --shot check.png",
    ),
    ("cs", "Examples:\n  rbx cs"),
    ("rv", "Examples:\n  rbx rv apply"),
    ("pr", "Examples:\n  rbx pr \"Shop.BuyButton\" -p 1"),
    ("ui", "Examples:\n  rbx ui -p 1"),
    (
        "ty",
        "Examples:\n  rbx ty \"hello\" --path \"Chat.Box\" --enter -p 1",
    ),
    (
        "wait",
        "Examples:\n  rbx wait \"workspace:GetAttribute('Ready') ~= nil\" -c -t 20\n  rbx wait \"shared.RoundHandler.GameState == 'InRound'\" --result \"shared.RoundHandler:Snapshot()\"",
    ),
    ("go", "Examples:\n  rbx go \"Workspace.Shop.Door\" -p 1"),
    ("sc", "Examples:\n  rbx sc --studio -o studio.png"),
    (
        "inp",
        "Actions (name value): kd KEY, ku KEY, key KEY, hold KEY MS, stick L|R X,Y, trigger L2|R2 VALUE, text STRING, click PATH|X,Y, right PATH|X,Y, down/up PATH|X,Y, move PATH|X,Y, drag FROM TO [MS], su/sd PATH|X,Y, wait MS (also 300ms or 0.3s; up to 60s), dismiss [X,Y], press LABEL|X,Y. Gamepad actions are Windows Play clients only: buttons (ButtonA/B/X/Y, ButtonL1/R1/L2/R2/L3/R3, ButtonStart, ButtonSelect, DPadUp/Down/Left/Right) use kd/ku/key/hold; stick L|R takes X,Y in -1..1 (+Y up); trigger L2|R2 takes VALUE in 0..1. The virtual controller appears on the first gamepad action in the first free gamepad slot (Gamepad1 unless a real controller holds it) and disconnects when Play ends. Keys, mouse buttons, gamepad buttons, sticks and triggers stay as set across calls until changed or Play ends; a failed action releases held inputs. drag presses at FROM, moves every frame for MS (default 300) and releases at TO. dismiss closes the Roblox prompt at the screen center (or X,Y) with its own Cancel/No/Close/OK button, hides it when that fails, and releases Roblox keyboard focus; press presses one named Roblox prompt button, and press Buy confirms a Studio test purchase.\n\nExamples:\n  rbx inp -p 1 click \"Shop.BuyButton\" wait 100 key E\n  rbx inp -p 2 hold W 3000\n  rbx inp -p 2 kd W wait 1.5s kd D wait 800 ku D ku W\n  rbx inp -p 1 key DPadDown wait 200 key ButtonA\n  rbx inp -p 1 stick L 0,1 wait 500 stick L 0,0 trigger R2 0.7\n  rbx inp -p 1 dismiss key E\n  rbx inp -p 1 drag Settings.Volume.Knob 315,430",
    ),
    ("rs", "Examples:\n  rbx rs -o playtest.mp4"),
    ("re", "Examples:\n  rbx re"),
    (
        "rf",
        "Examples:\n  rbx rf clip.mp4\n  rbx rf clip.mp4 --page 2\n  rbx rf clip.mp4 --frame 15",
    ),
    ("setup", "Examples:\n  rbx setup"),
    (
        "mcp",
        "Examples:\n  rbx mcp\n  rbx mcp --install\n  rbx mcp --uninstall",
    ),
    ("st", "Examples:\n  rbx st --event-wait-seconds 1"),
    (
        "lon",
        "Examples:\n  rbx lon\n  rbx lon --resolve 0a1b2c3d=studio --resolve 4e5f6a7b=editor\n  rbx lon --prefer studio\n  rbx lon --prefer editor",
    ),
    ("lof", "Examples:\n  rbx lof"),
    ("lst", "Examples:\n  rbx lst\n  rbx lst --wait 10"),
    (
        "collab",
        "Examples:
  rbx collab start
  rbx collab start --relay https://renium-relay.example.workers.dev
  rbx collab join wss://host.trycloudflare.com/?token=abc -r C:/proj
  rbx collab status
  rbx collab stop",
    ),
    ("rp", "Examples:\n  rbx rp"),
    ("dp", "Examples:\n  rbx dp"),
    (
        "se",
        "Examples:\n  rbx se src/ServerScriptService/Main.server.luau 'local speed = 16' 'local speed = 24'\n  rbx se ServerScriptService.Main 'oldCall()' 'newCall()' 'legacy = true' '' -f src/ReplicatedStorage/Config.luau 'Rounds = 3' 'Rounds = 5'\n  rbx se src/ReplicatedStorage/Config.luau oldName newName --all --no-push\n  Get-Content -Raw draft.luau | rbx se src/ServerScriptService/Rounds.server.luau --new",
    ),
    ("ps", "Examples:\n  rbx ps src/StarterGui/Menu.client.luau"),
    (
        "prop",
        "Examples:\n  rbx prop --service Workspace --path-segments-json '[\"Door\"]' --property Name --value-json '\"Gate\"'",
    ),
    (
        "del",
        "Examples:\n  rbx del --service Workspace --path-segments-json '[\"TemporaryPart\"]'",
    ),
    (
        "rev",
        "Examples:\n  rbx rev --service Workspace --settings-id editor:item",
    ),
    (
        "me",
        "Examples:\n  rbx me src/ServerScriptService/Main.server.luau oldName newName",
    ),
    (
        "f",
        "Examples:\n  rbx f Workspace -n Door --limit 5\n  rbx f ReplicatedStorage --path Vehicles.Cars -c Model",
    ),
    ("tr", "Examples:\n  rbx tr Workspace Door --depth 2"),
    ("in", "Examples:\n  rbx in Workspace -i editor:item"),
    (
        "bg",
        "Examples:\n  rbx bg Workspace Lobby.Door Anchored\n  rbx bg Workspace -i editor:item Name\n  rbx bg Workspace -p Gravity\n  rbx bg Workspace Lobby.Door",
    ),
    (
        "bs",
        "Examples:\n  rbx bs Workspace -i editor:item -p Name --str Gate",
    ),
    (
        "bss",
        "Examples:\n  rbx bss ServerScriptService -i editor:script --str \"print('hello')\"",
    ),
    (
        "bb",
        "Examples:\n  rbx bb Workspace -j '{\"ops\":[{\"type\":\"counts\"}]}'",
    ),
    (
        "ba",
        "Examples:\n  rbx ba Workspace -n Door -c Part -I editor:parent\n  '{\"ops\":[{\"parent\":\"ServerScriptService\",\"name\":\"Battle\",\"class\":\"Folder\",\"ref\":\"battle\"},{\"parent\":\"#battle\",\"name\":\"Rounds\",\"class\":\"ModuleScript\",\"sourceFile\":\"src/ServerScriptService/Battle/Rounds.luau\"},{\"op\":\"set\",\"path\":\"Workspace.Lobby.Door\",\"props\":{\"Anchored\":true}},{\"op\":\"rename\",\"path\":\"Workspace.Lobby.Sign\",\"name\":\"Board\"},{\"op\":\"remove\",\"path\":\"Workspace.Old\"}]}' | rbx ba --batch - --push\n  rbx ba --batch ops.json",
    ),
    (
        "br",
        "Examples:\n  rbx br Workspace -i editor:item\n  rbx br Workspace Lobby.OldPart",
    ),
    (
        "bem",
        "Examples:\n  rbx bem Workspace -i editor:model -o model.rbxm",
    ),
    (
        "bep",
        "Examples:\n  rbx bep -o place.rbxl\n  rbx bep --base Original.rbxl -o place.rbxl",
    ),
    ("pi", "Examples:\n  rbx pi Place.rbxl"),
    (
        "bim",
        "Examples:\n  rbx bim ReplicatedStorage --model model.rbxm -I editor:parent",
    ),
    ("wally", "Examples:\n  rbx wally"),
    ("lk", "Examples:\n  rbx lk\n  rbx lk --experience"),
    ("lkb", "Examples:\n  rbx lkb --link shared-module"),
    ("lks", "Examples:\n  rbx lks\n  rbx lks --experience"),
    (
        "lka",
        "Examples:\n  rbx lka --service ReplicatedStorage --path '[\"Shared\"]' --source src/Shared.luau",
    ),
    (
        "lkp",
        "Examples:\n  rbx lkp --service ReplicatedStorage --path '[\"Vehicles\",\"Car\"]'\n  rbx lkp --share --service ReplicatedStorage --path '[\"ReplicatedStorage\",\"Public\"]'",
    ),
    ("lkd", "Examples:\n  rbx lkd --id shared-module"),
    (
        "bpack",
        "Examples:\n  rbx bpack Workspace ReplicatedStorage",
    ),
    ("sm", "Examples:\n  rbx sm -o sourcemap.json"),
    ("vci", "Examples:\n  rbx vci"),
    ("vct", "Examples:\n  rbx vct instances/Workspace.renium"),
    ("v", "Examples:\n  rbx v model.rbxm --json"),
    (
        "vcm",
        "Examples:\n  rbx vcm base.renium ours.renium theirs.renium --output merged.renium",
    ),
    (
        "pa",
        "Examples:\n  rbx pa 123456 \"Lobby\" --game-id 654321 --alias lobby",
    ),
    ("pn", "Examples:\n  rbx pn 123456 main"),
    ("po", "Examples:\n  rbx po 123456 789012"),
];

#[cfg(test)]
mod tests {
    #[test]
    fn agent_guide_examples_use_canonical_commands() {
        use pulldown_cmark::{Event, Parser};
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut paths = vec![root.join("renium-agents.md")];
        paths.extend(
            std::fs::read_dir(root.join("renium-guides"))
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|extension| extension == "md")),
        );
        let command = super::super::command();
        let mut examples = 0;
        for path in paths {
            let text = std::fs::read_to_string(&path).unwrap();
            for event in Parser::new(&text) {
                let (Event::Code(code) | Event::Text(code)) = event else {
                    continue;
                };
                for line in code.lines() {
                    let Some(example) = line.trim().strip_prefix("rbx ") else {
                        continue;
                    };
                    let mut tokens = example.split_whitespace();
                    while let Some(token) = tokens.next() {
                        if token == "<PLUGIN>" {
                            // Dynamic namespaces are discovered from installed manifests.
                            examples += 1;
                            break;
                        }
                        if token == "-r" {
                            tokens.next();
                            continue;
                        }
                        if let Some(option) = token.strip_prefix("--") {
                            let (name, inline_value) = option
                                .split_once('=')
                                .map_or((option, false), |(name, _)| (name, true));
                            let argument = command
                                .get_arguments()
                                .find(|arg| arg.get_long() == Some(name))
                                .unwrap_or_else(|| {
                                    panic!("{}: unknown global option {token}", path.display())
                                });
                            if argument.get_action().takes_values() && !inline_value {
                                tokens.next();
                            }
                            continue;
                        }
                        assert!(
                            command
                                .get_subcommands()
                                .any(|subcommand| subcommand.get_name() == token),
                            "{}: use a canonical short command, not {token}",
                            path.display()
                        );
                        examples += 1;
                        break;
                    }
                }
            }
        }
        assert!(examples > 0, "no command examples were checked");
    }
}
