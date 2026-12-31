pub(super) const COMMAND_EXAMPLES: &[(&str, &str)] = &[
    (
        "native-probe",
        "Examples:\n  rbx native-probe --pid 1234\n  rbx native-probe --pid 1234 --require-native\n  rbx native-probe --studio PATH_TO_STUDIO_EXECUTABLE",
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
        "Examples:\n  rbx fps unlock --global\n  rbx fps status --global\n  rbx fps default --global\n  rbx fps unlock\n  rbx fps unlock -p 1\n  rbx fps unlock --server\n  rbx fps default\n  rbx fps status",
    ),
    (
        "publish",
        "Examples:\n  rbx publish --dry-run\n  rbx --place lobby publish\n  rbx publish --open-cloud\n  rbx publish --open-cloud --file build.rbxl --universe 123 --place-id 456",
    ),
    (
        "access",
        "Examples:\n  rbx access mode\n  rbx access read Workspace StreamingEnabled\n  rbx access read ReplicatedStorage.Shared.PackageLink Status ServerStorage.Tools.PackageLink\n  rbx access call HttpRbxApiService GetAsyncFullUrl '[\"https://users.roblox.com/v1/users/1\"]'\n  rbx access batch HttpRbxApiService GetAsyncFullUrl '[[\"https://users.roblox.com/v1/users/1\"],[\"https://users.roblox.com/v1/users/2\"]]'\n  rbx access approve REQUEST_ID",
    ),
    (
        "perf",
        "Examples:\n  rbx perf --player 1 --seconds 5    what limits the frame, slowest frames, scopes and scripts, memory\n  rbx perf --server --seconds 5\n  rbx perf scene --player 1          milliseconds of each thing in view, and what physics moves\n  rbx perf scene --player 1 --all    every single thing, scripts too; PATHs measure only those\n  rbx perf changing --player 1       what each thing that changes makes all others cost, such as shadows\n  rbx perf assets --player 1         textures, meshes, sounds and animations in memory, by asset\n  rbx perf network --player 1        remotes and replicated changes by name, KB each way, pings\n  rbx perf heap --server --top 10    what stays in memory, and which script holds it\n  rbx perf --player 1 --repeat 300 'require(Shop).open()'   what every run leaves behind\n\nTo act meanwhile:\n  rbx perf start --player 1 --seconds 60\n  rbx perf stop --player 1           the same answer\n\nWhat an effect costs after it began:\n  rbx perf --player 1 --seconds 20 --since 'require(Effects).explode()' --every 5\n\nIs it faster:\n  rbx perf --player 1 --variant all '' --variant 'no rain' 'workspace.Rain.Enabled = false return function() workspace.Rain.Enabled = true end'\n  rbx perf --player 1 --seconds 20 --a 'game.Lighting.GlobalShadows = true' --b 'game.Lighting.GlobalShadows = false'\n  rbx perf compare a1.gprx b1.gprx a2.gprx b2.gprx   which of two builds is faster, from recordings\n\nMore of a recording, by the capture path it answered:\n  rbx perf analyze FILE.gprx --scope ShopGlow        callers, contents and worst frame of a scope or script\n  rbx perf analyze FILE.gprx --worst game            the worst frames without Studio's own work, with their contents\n  rbx perf analyze FILE.gprx --scope ShopGlow --each frame   a line for every frame (or --each 0.5)\n  rbx perf analyze FILE.gprx --during boom..+2       2 s from the label boom on, beside the rest\n  rbx perf analyze FILE.gprx --frame 84\n  rbx perf means updatePerform                       what a scope does",
    ),
    (
        "gfx",
        "Examples:\n  rbx gfx\n  rbx gfx max\n  rbx gfx set --play 21 --player 1\n  rbx gfx set --edit auto\n  rbx gfx restore",
    ),
    (
        "net",
        "Examples:\n  rbx net presets\n  rbx net set --player 1 --preset mid\n  rbx net set --player 1 --in-delay 50 --out-jitter 10\n  rbx net set -p 2 --in-rate 2 --out-rate 0.5   megabits a second\n  rbx net watch -p 2                  what the player received each second since the join\n  rbx net show --player 2\n  rbx net restore --player 1\n  rbx play -s --net high              every client, from its first frame on",
    ),
    (
        "plugin",
        "Examples:\n  rbx plugin new my-workflow\n  rbx plugin install ./my-workflow\n  rbx plugin list\n  rbx my-workflow hello --name World",
    ),
    (
        "ck",
        "Examples:\n  rbx ck\n  rbx ck src/ServerScriptService\n  rbx ck src/ServerScriptService/Main.server.luau src/ReplicatedStorage/Config.luau\n  rbx ck src --types\n  rbx ck Shop --strict\n  Get-Content -Raw script.luau | rbx ck -\n\nA changed copy of some scripts, kept outside the project:\n  rbx ck --types --with ../new          which type errors it adds to the project, which go\n  rbx ck --types --with Shop=../try/Shop.luau\n\nBefore you have Studio:\n  rbx ck -- l --server 'return Round.state()'   names, requires and functions that are not there\n  rbx ck --types --with ../new -- l -f probe.luau\n  rbx ck -- bash turn.sh                the script runs, each rbx in it is only checked\n  rbx ck --say 'Round.state={\"ok\":true,\"results\":[\"on\"]}' -- bash turn.sh",
    ),
    (
        "terrain",
        r#"Examples:
  rbx terrain                                 judge and draw the saved world
  rbx terrain --area -500,-500,500,500 -o map.png
  rbx terrain world.luau --push               build this world, then judge and draw it

A world file; only its size and what it is to change are needed:
  local hills = image("heights.png")          -- a PNG laid over the world: brightness, r, g, b, a from 0 to 1
  local road = path({ {0, 0}, {300, 80}, {600, 0} })   -- {x, z} or {x, y, z}; road(x, z) gives the distance to it, its height there and the studs along it
  return {
      size = 4096,                            -- or {x, z}, or from = {x, z}, to = {x, z}
      water = 0,                              -- the level of the sea
      height = function(x, z)                 -- the height, and maybe a material and a water level; nil: no ground
          return hills(x, z) * 200 - 30 + math.noise(x / 90, z / 90, 7) * 8, road(x, z) < 8 and "Asphalt" or nil
      end,
      surface = function(x, z, y, slope)      -- the material where height names none; slope in degrees
          return if slope > 40 then "Rock" elseif y < 4 then "Sand" else "Grass"
      end,
      carve = { { {0, 20, 0, 12}, {90, 10, 40, 16} } },   -- caves: ways of {x, y, z, radius}; fill adds such ways as ground
      place = { ["Workspace.SpawnLocation"] = {0, 0} },   -- things that are there go onto the ground at x, z
      walls = "Workspace.Walls",              -- a folder of invisible walls around the world
      props = { {
          copy = "ServerStorage.Props.Pine",  -- or a list; underwater = true puts them under water
          into = "Workspace.Trees",           -- a folder that every run fills anew
          every = 24,
          where = function(x, z, y, slope, material) return material == "Grass" and slope < 30 and 0.6 end,   -- true, false or a chance
      } },
  }
A height that takes (x, z, y, material) changes the ground there is and leaves it where it gives nil; with x, z alone it makes the area anew. under = "Rock" and floor = -80 say what lies below the surface and how deep."#,
    ),
    ("fmt", "Examples:\n  rbx fmt ."),
    ("pv", "Examples:\n  rbx pv"),
    ("xp", "Examples:\n  rbx xp src/Workspace/Door"),
    (
        "cfg",
        "Examples:\n  rbx cfg list\n  rbx cfg get liveSync.initialSyncPriority\n  rbx cfg set liveSync.initialSyncPriority reconcile\n  rbx cfg set services Workspace,Lighting",
    ),
    (
        "ad",
        "An adapter in renium.project.jsonc makes an instance of a data file: \"adapters\": [{\"source\": \"data/prices.json\", \"target\": \"ReplicatedStorage.Prices\", \"generated\": true}]\n\nExamples:\n  rbx ad build\n  rbx ad build --check\n  rbx ad syncback --preview",
    ),
    (
        "ir",
        "Examples:\n  rbx ir --preview\n  rbx ir default.project.json --apply",
    ),
    ("init", "Examples:\n  rbx init ."),
    (
        "build",
        "Examples:\n  rbx build\n  rbx build -o game.rbxl\n  rbx build default.project.json -o game.rbxl\n  rbx build plugin.project.json --plugin MyPlugin.rbxm",
    ),
    (
        "serve",
        "Examples:\n  rbx serve\n  rbx serve dev.project.json",
    ),
    (
        "sourcemap",
        "Examples:\n  rbx sourcemap -o sourcemap.json\n  rbx sourcemap default.project.json -o sourcemap.json --watch",
    ),
    (
        "syncback",
        "Examples:\n  rbx syncback --input game.rbxl --dry-run\n  rbx syncback default.project.json --input game.rbxl",
    ),
    (
        "upload",
        "Examples:\n  rbx upload --asset-id 123 --universe-id 456 --api-key KEY\n  rbx upload plugin.project.json --asset-id 789",
    ),
    (
        "q",
        "Examples:\n  rbx q Place.rbxl -n Reward\n  rbx q Place.rbxl 'is:Script Enabled=false'\n  rbx q Place.rbxl --source \"Free car\"\n  rbx q Place.rbxl -c Workspace --props PlayerCharacterDestroyBehavior,Gravity",
    ),
    (
        "cmp",
        "Examples:\n  rbx cmp Place.rbxl\n  rbx cmp Before.rbxl After.rbxlx --all\n  rbx cmp HEAD\n  rbx cmp HEAD Workspace.Map.Door --log   # who changed it, when and how\n  rbx cmp lobby arena   # two places of the project\n  rbx cmp studio --path Workspace.Map\n  rbx cmp Car.rbxm --path Workspace.Cars.Car",
    ),
    ("dr", "Examples:\n  rbx dr"),
    (
        "report",
        "Examples:\n  rbx report -m \"lon dropped my Lighting edit after the pull\"\n  rbx report --since 30 --no-transcript",
    ),
    (
        "docs",
        "Examples:\n  rbx docs sync\n  rbx docs Humanoid\n  rbx docs Humanoid.MoveTo Humanoid.Died\n  rbx docs UpdateAsync\n  rbx docs data stores retry\n  rbx docs undo a change\n  rbx docs",
    ),
    ("dm", "Examples:\n  rbx dm list"),
    (
        "so",
        "Examples:\n  rbx so Place.rbxl\n  rbx so 123:456\n  rbx so Place.rbxl --headless",
    ),
    ("ro", "Examples:\n  rbx ro Place.rbxl\n  rbx --place 456 ro"),
    (
        "save",
        "Examples:\n  rbx save\n  rbx --place lobby save\n  rbx save --note \"New shop\"   # its title in the version history of a place on Roblox",
    ),
    ("sx", "Examples:\n  rbx sx --save"),
    ("status", "Examples:\n  rbx status --all"),
    ("upd", "Examples:\n  rbx upd"),
    (
        "oc",
        "Categories from data to server take ACTION [VALUE]...; `rbx oc CATEGORY --help` lists each action with its values, method and path.\n\nExamples:\n  rbx oc key add studio\n  rbx oc games \"Brainrot Town\"\n  rbx oc fetch \"Brainrot Town\" -r ./BrainrotTown\n  rbx oc key\n  rbx oc universe\n  rbx oc server list\n  rbx oc server find 61146e49-9b1a-496d-ab0e-acb8122eba02\n  rbx oc server logs 2797 61146e49-9b1a-496d-ab0e-acb8122eba02 -l 1000 --severity error --grep DataStore\n  rbx oc server logs --severity error\n  rbx oc data entries Players --all\n  rbx oc analytics metrics --field metric=DailyActiveUsers --field granularity=OneDay --field startTime=2026-01-01T00:00:00Z --field endTime=2026-02-01T00:00:00Z\n  rbx oc event list --limit 10",
    ),
    (
        "ip",
        "Examples:\n  rbx ip ./Shared.server.luau --path-json ServerScriptService.Shared\n  rbx ip ./SharedFolder --destination src/ReplicatedStorage/Shared --dry-run\n  rbx mip ServerStorage Cars -m car.rbxm   # model files",
    ),
    (
        "cr",
        "Examples:\n  rbx cr Workspace --class-name Part --name Door",
    ),
    (
        "cp",
        "Examples:\n  rbx cp Workspace Lobby.Pad -n Pad2\n  rbx cp Workspace.Lobby.Pad ReplicatedStorage.Models",
    ),
    (
        "mv",
        "Examples:\n  rbx mv Workspace Lobby.Pad Lobby.Sign -I Props\n  rbx mv Workspace Lobby.Pad -I ReplicatedStorage.Props\n  rbx mv Workspace Map --where 'SM_Barrier*' -I Map.Barriers",
    ),
    (
        "rn",
        "Examples:\n  rbx rn Workspace Lobby.Door Gate\n  rbx rn Workspace Lobby --where Glass --replace Glass Window",
    ),
    (
        "rm",
        "Examples:\n  rbx rm Workspace Lobby.Door Lobby.Sign\n  rbx rm Workspace Lobby --where Trim",
    ),
    ("upl", "Examples:\n  rbx upl ReplicatedStorage.testPackage"),
    ("pd", "Examples:\n  rbx pd ReplicatedStorage.testPackage"),
    (
        "pp",
        "Examples:\n  rbx pp ReplicatedStorage.testPackage\n  rbx pp ReplicatedStorage.testPackage --timeout 300",
    ),
    ("pu", "Examples:\n  rbx pu ReplicatedStorage.testPackage"),
    (
        "mip",
        "Examples:\n  rbx mip ReplicatedStorage Cars --model car.rbxm\n  rbx mip StarterGui --model design/Shop.html --push\n  rbx mip LocalizationService --model Texts.csv --push",
    ),
    (
        "mep",
        "Examples:\n  rbx mep Workspace Lobby.Car --output model.rbxm\n  rbx mep Workspace.Map -o map.rbxm --server   # out of the running test",
    ),
    ("pl", "Examples:\n  rbx pl"),
    ("bd", "Examples:\n  rbx bd"),
    ("ed", "Examples:\n  rbx ed"),
    ("co", "Examples:\n  rbx co --player 1 --limit 20"),
    (
        "l",
        "Examples:\n  rbx l \"return game.PlaceId\"\n  rbx l --server \"return DataService.get(me).Coins, stand(me, workspace.Lobby.Pad)\"\n\nNames in every Play chunk (also lc, wait and the chunks of play and test); your own locals win:\n  me, p1, p2 ...                    players, by the number that -p takes\n  char(p) root(p) hum(p)            of the living character, after a respawn if need be\n  Name                              the ModuleScript of that name, required\n  stand(who, where)                 put a character on a part, position or player; what happened next\n  dummy(where)                      a copy of your character to hit (server)\n  crowd(count, act, perSecond)      the work of so many more players: characters (server), what they send (client)\n  change(what, act, seconds)        before, after and the seconds an act took to show\n  till(condition, seconds)          its value once it holds, or false and why not\n  rec(thing, ...) then rec()        record health, values, children, remotes, rec(Module, \"Fn\"); the lines\n  rec(folder of NPCs), rec(\"name\", function)   how units moved and got stuck; how a value went\n  restream(thing)                   on a client: walk away until it streams out, and back\n  fuzz(remote, ...)                 on a client: wrong arguments one at a time, then a flood\n  server()                          in Edit: one of several servers that share stores and messages\n  saved(who)                        what the stores hold for a player (with --saves copy; in Edit the real saves)\n\nNote: Edit-mode chunks run in the plugin thread (auto-yielded by Renium's sandbox); yield with task.wait() in long loops.",
    ),
    (
        "lc",
        "Examples:\n  rbx lc \"return hum(me).Health\" 1\n  rbx lc -f probe.luau 1\n  rbx lc --times 3 --server \"me.leaderstats.Coins.Value\" \"return game.ReplicatedStorage.Buy:InvokeServer('Dog')\"\n  rbx lc -t 30 --detach probe \"state.n = 0 while true do state.n += 1 task.wait(1) end\" 1\n  rbx lc --collect probe 1 --stop",
    ),
    (
        "dev",
        "Examples:\n  rbx dev set \"iPhone 16 Pro\"\n  rbx dev set \"iPhone 7\" \"Samsung Galaxy A06\" off --shot shop.png --result \"game.Players.LocalPlayer.PlayerGui.Shop.Panel.AbsoluteSize\"\n  rbx dev off\n  rbx play -s --device \"iPhone 16 Pro\" --orientation landscape",
    ),
    (
        "pf",
        "Examples:\n  rbx pf use galaxy-a14 -p 1\n  rbx pf use 4x -p 2\n  rbx pf off -p 1\n  rbx pf ls\n  rbx pf use iphone-11\n  rbx pf show\n  rbx pf off\n  rbx pf adv cpu=25 cores=2 headroom=1g prio=low",
    ),
    (
        "as",
        "Examples:\n  rbx as \"sports car\" --limit 10\n  rbx as \"smoke flipbook\" --type Decal --limit 12 --shot\n  rbx as 243660364,446111271 --shot\n  rbx as \"footstep gravel\" 123456789 --type SoundEffect --creator ProSoundEffects --details --fields id,name,heard   # the results beside a sound you have",
    ),
    (
        "ai",
        "Examples:\n  rbx ai 123456789 --parent Workspace.Trees --name Palm\n  rbx ai 123456789 987654321 --parent ServerStorage.Props --name Palm --name Rock",
    ),
    (
        "gm",
        "Examples:\n  rbx gm \"small wooden cabin\" --size 24,16,20 --wait-job\n  rbx gm \"treasure chest\" --part Box --part Lid --max-triangles 4000 --parent ReplicatedStorage.Props --name Chest --wait-job\n  rbx gm \"wooden ladder\" --kind parts --name Ladder --wait-job\n  rbx gm \"a person waves\" --kind animation --seconds 2 --wait-job\n  rbx gm \"rusty metal\" --kind texture --on Workspace.Crate",
    ),
    ("js", "Examples:\n  rbx js job-id --wait-seconds 30"),
    (
        "tool",
        "Examples:\n  rbx tool\n  rbx tool segment_mesh --about\n  rbx tool segment_mesh instance_path=Workspace.Chest 'parts=[\"lid\",\"box\"]'",
    ),
    (
        "iu",
        "Uploads go through Open Cloud with an API key (`rbx oc key add NAME`, or ROBLOX_API_KEY), without one or with --login under the login of the open Studio.\n\nExamples:\n  rbx iu icon.png\n  rbx iu hit.ogg crate.glb shop.png --group 123456\n  rbx iu --manifest assets.json   # [{\"source\":\"assets/shop.png\",\"name\":\"Shop\"}]\n  rbx iu --stage hit.ogg   # try it in Studio before uploading",
    ),
    ("ss", "Examples:\n  rbx ss DataStore UpdateAsync"),
    (
        "sg",
        "Examples:\n  rbx sg \"DailyReward\"\n  rbx sg DailyReward --fn\n  rbx sg -E 'Fire(Server|AllClients)' --in DataHandler --not Admin\n  rbx sg OnServerEvent --in '*.server.luau'\n  rbx sg --requires DataHandler\n  rbx sg --unrequired --not Packages\n  rbx sg --remotes --in ShopHandler\n  rbx sg --unkept --in ServerScriptService\n  rbx sg --untranslated --in StarterGui\n  rbx sg --backdoors",
    ),
    (
        "sr",
        "Examples:\n  rbx sr src/ServerScriptService/Main.server.luau\n  rbx sr src/ServerScriptService/Main.server.luau --outline\n  rbx sr Main:onPlayerAdded,onPlayerRemoving\n  rbx sr Config:Items.Sword\n  rbx sr ServerScriptService.Main:1-40 src/ReplicatedStorage/Config.luau:120-\n  rbx sr Main:1-40 Config --all",
    ),
    (
        "play",
        "Examples:\n  rbx play\n  rbx play -x\n  rbx play -r\n  rbx play -s -w 300\n  rbx play -s --net high\n  rbx play -s --until \"shared.Ready\" --remember\n  rbx play -s --until \"shared.RoundHandler ~= nil\" --result \"shared.RoundHandler:Snapshot()\"",
    ),
    (
        "test",
        "Examples:\n  rbx test --push Main --until \"shared.Ready\" --server \"return shared.State\" --shot\n  rbx test --saves copy --server \"return Shop.Buy(me, 'Sword')\" --rejoin \"return DataService.get(me).Items\"\n  rbx test --offline   # NAME.spec.luau scripts, without Studio\n  rbx test --offline checks/prices.luau   # any script on the files; what it prints and returns",
    ),
    ("cs", "Examples:\n  rbx cs"),
    ("rv", "Examples:\n  rbx rv apply"),
    ("pr", "Examples:\n  rbx pr \"Shop.BuyButton\" -p 1"),
    (
        "ui",
        "Examples:\n  rbx ui Shop\n  rbx ui Shop.Window -p 1 --include overlaps\n  rbx ui -p 1",
    ),
    (
        "ty",
        "Examples:\n  rbx ty \"hello\" --path \"Chat.Box\" --enter -p 1",
    ),
    (
        "do",
        "Examples:\n  rbx do shop\n  rbx ps && rbx do shop trade\n  rbx do buy item=Dog price=50\n  rbx do shop --accept\n  rbx do shop --with try/new-shop\n\n  rbx do --keep 'buy item=Dog: buying takes the price' <<'EOF'\n  play -s --until 'workspace:FindFirstChild(\"Shop\")'\n  inp -p 1 click Shop wait-for Shop.{item} 5s click Shop.{item}\n  l --server 'return game.Players:GetPlayers()[1].leaderstats.Coins.Value'\n  EOF\n\nThe checks are RENIUM/checks/NAME.txt: a line per command and, after |, its answer. A run\nstarts Play when the check needs it, restarts a session that is older than the place and\nleaves a session that was open. A difference counts once two fresh runs agree on it.",
    ),
    (
        "wait",
        "Examples:\n  rbx wait -p 1 \"Shop.Window and me@Coins>=50\" --read Shop.Title.Text\n  rbx wait \"workspace:GetAttribute('Ready') ~= nil\" -c -t 20\n  rbx wait \"DataService.get(me)\" --result \"DataService.get(me).Coins\"",
    ),
    (
        "turn",
        "Examples:\n  rbx turn lamps 10 \"measure the lamps\" -- bash measure.sh   # waits in line, runs it, gives Studio back\n  rbx turn lamps 5 \"look at the shop\"   # returns when it is your turn\n  rbx play -s --turn lamps               # a command of the turn; RENIUM_TURN=lamps does it for a script\n  rbx turn lamps -x                      # gives Studio back\n  rbx turn                               # who has Studio, for how long, who is next\n\nWith a copy of the project of your own, beside the turns of others:\n  rbx turn lamps --copy                  # makes it or brings it up to date; edit there\n  rbx turn lamps 5 \"test the lamps\" --copy -- bash measure.sh   # runs in the copy, in the next Studio that is free or fits into the memory\n  rbx turn lamps --keep                  # merges your changes into the project\n\nIn an MCP call `turn lamps 5 \"look at the shop\"` stands first, and the lines below it are the turn.",
    ),
    (
        "go",
        "Examples:\n  rbx go \"Workspace.Shop.Door\" -p 1\n  rbx go Obby.Stage1 Obby.Stage2 Obby.Finish -p 1\n  rbx go Workspace.Vault -p 1 --through Workspace.Guard\n  rbx go '@Kind=lab' tag:Shop -p 1\n  rbx go Obby.Stage1 Obby.Finish   # without Play: the way planned in Edit",
    ),
    (
        "sc",
        "Examples:\n  rbx sc --studio\n  rbx sc -p 1 docs/menu.png\n  rbx sc --look-at Workspace.Dummy\n  rbx sc --look-at ReplicatedStorage.Props --around\n  rbx sc -p 1 --look-at Workspace.Shop --from 20,12,20 --no-ui\n  rbx sc -p 1 --visit '@Kind=lab' tag:Shop Workspace.Tower\n  rbx sc --from spawn\n  rbx sc --look-at Workspace.Cave --lit\n  rbx sc --look-at R15 --play ServerStorage.Anims.Walk\n  rbx sc --look-at ReplicatedStorage.Effects.Hit --frames-ms 0,60,120,250,500\n  rbx sc -p 1 --run 'VFX.hit(root().Position, 1)' --frames-ms 0,60,120,250,500\n  rbx sc -p 1 --like design/Shop.html",
    ),
    (
        "inp",
        "Actions (name value): kd KEY, ku KEY, key KEY [2s], hold KEY MS, stick L|R X,Y, trigger L2|R2 VALUE, text STRING, click PATH|X,Y (X,Y@WIDTH for a point read off a picture WIDTH wide), right PATH|X,Y, down PATH|X,Y|KEY, up [PATH|X,Y|KEY], move PATH|X,Y, drag FROM TO [MS], su/sd PATH|X,Y, touch N PATH|X,Y (finger N down), touch-move N PATH|X,Y|+X,+Y [MS] (goes on while the next actions run), touch-up N, pinch PATH|X,Y FROM TO [MS], wait MS (also 300ms or 0.3s; up to 60s), wait-for PATH [5s|300ms], wait-gone PATH [5s], wait-any A|B [5s], wait-clickable PATH [5s], click-if-visible PATH, dismiss [X,Y], press LABEL|X,Y, go PATH|X,Y,Z [MS] (walks there), look PATH|X,Y,Z (turns the view), and last shot FILE.png. Except on a Mac the keys Roblox binds itself act as for a player (1-9 equip hotbar tools, Tab, Escape, F9), and click X,Y on a hotbar slot selects it. Gamepad actions work in Play clients, not on a Mac: buttons (ButtonA/B/X/Y, ButtonL1/R1/L2/R2/L3/R3, ButtonStart, ButtonSelect, DPadUp/Down/Left/Right) use kd/ku/key/hold; stick L|R takes X,Y in -1..1 (+Y up); trigger L2|R2 takes VALUE in 0..1. The virtual controller appears on the first gamepad action in the first free gamepad slot (Gamepad1 unless a real controller holds it) and disconnects when Play ends. Keys, mouse buttons, gamepad buttons, sticks and triggers stay as set across calls until changed or Play ends; a failed action releases held inputs. drag presses at FROM, moves every frame for MS (default 300) and releases at TO. Fingers need a client started as a phone: play -s --device \"iPhone 16 Pro\". dismiss closes the Roblox prompt at the screen center (or X,Y) with its own Cancel/No/Close/OK button, hides it when that fails, and releases Roblox keyboard focus; press presses one named Roblox prompt button, and press Buy confirms a Studio test purchase.\n\nA click waits up to 2 s for its target. After the last action the call waits for a still screen, up to 1.5 s, and answers changed: the windows and Roblox menus that opened and closed, texts, leaderstats and attributes before and after, the character's way, health and tool, the sounds that started, or that nothing did. wait-for and wait-gone also take values: 'Shop.Title.Text~=\"\"', 'me@Coins>=50', 'A|B', 'A and not B'.\n\nExamples:\n  rbx inp -p 1 click Shop.Buy click Shop.Confirm --read Shop.Title.Text me@Coins\n  rbx inp -p 1 click \"Shop.BuyButton\" key E --shot\n  rbx inp -p 2 hold W 3000\n  rbx inp -p 2 kd W wait 1.5s kd D wait 800 ku D ku W\n  rbx inp -p 1 key DPadDown wait 200 key ButtonA\n  rbx inp -p 1 stick L 0,1 wait 500 stick L 0,0 trigger R2 0.7\n  rbx inp -p 1 dismiss key E\n  rbx inp -p 1 drag Settings.Volume.Knob 315,430\n  rbx inp -p 1 touch 1 160,300 touch-move 1 +60,0 touch 2 Gun.Fire touch-up 2 touch-up 1\n  rbx inp -p 1 hold W 2s --sample \"root(me).AssemblyLinearVelocity.Magnitude\"\n  rbx inp -p 1 click Workspace.Dummy --frames-ms 0,100,250 --look-at Workspace.Dummy --no-ui",
    ),
    (
        "sp",
        "Without NAME it lists every button by plugin, every panel, and the menu or question that is open now. NAME presses what has this text (or the ID an answer gives), and the answer tells the panels it opened with what they show, the menu or the question. Items in a panel go by their name or their text. ACTIONS are those of `rbx inp` for mouse and keyboard; `text` after a click on a box replaces what the box says. `cancel` closes a menu or a question. Studio's own menus, ribbon, panels, settings and dialogs work the same way, out of the user's sight: --all lists its windows and commands, and `Studio` is its main window.\n\nExamples:\n  rbx sp\n  rbx sp \"Resize\"\n  rbx sp \"Tag Editor\" look\n  rbx sp \"Tag Editor\" click Search text Lava click Create --shot\n  rbx sp \"Import list\" --file fruits.csv\n  rbx sp view click Workspace.Wall drag 400,300 520,300\n  rbx sp Yes\n  rbx sp \"Tag Editor\" close\n  rbx sp --all\n  rbx sp File\n  rbx sp \"Show Welds\"\n  rbx sp Explorer --shot\n  rbx sp Properties click Name.Value text Wall key Return",
    ),
    (
        "rs",
        "Examples:\n  rbx rs -p 1\n  rbx rs -p 1 --size 4k --no-ui\n  rbx rs -p 1 --look-at Workspace.Pet --no-ui\n  rbx rs --studio --look-at Workspace.Pet --play Walk",
    ),
    ("re", "Examples:\n  rbx re"),
    (
        "rf",
        "Examples:\n  rbx rf clip.mp4\n  rbx rf clip.mp4 --page 2\n  rbx rf clip.mp4 --frame 15\n\nSounds, each with its length, loudness, hits and loop, and what is wrong:\n  rbx rf 9120386436 step.ogg\n  rbx rf SoundService",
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
        "Examples:\n  rbx se src/ServerScriptService/Main.server.luau 'local speed = 16' 'local speed = 24'\n  rbx se ServerScriptService.Main 'oldCall()' 'newCall()' 'legacy = true' '' -f src/ReplicatedStorage/Config.luau 'Rounds = 3' 'Rounds = 5'\n  rbx se src/ReplicatedStorage/Config.luau oldName newName --all --no-push\n  rbx se src/ServerScriptService 'GetCoins(' 'GetMoney(' --all\n  rbx se Shop:Buy,Sell,120-310 --to Trade\n  rbx se src/ServerScriptService -w -E 'Coins(\\d)' 'Money$1' --all\n  rbx se src --modernize\n  rbx se src/ReplicatedStorage --strict\n  rbx se src/ServerScriptService/Rounds.server.luau --new draft.luau",
    ),
    ("ps", "Examples:\n  rbx ps src/StarterGui/Menu.client.luau"),
    (
        "prop",
        "Examples:\n  rbx prop Workspace Lobby.Door --property Transparency --value-json 0.5",
    ),
    (
        "del",
        "Examples:\n  rbx del Workspace Lobby.Door\n  rbx del --service Workspace --path-segments-json '[\"OnlyInStudio\"]'",
    ),
    (
        "rev",
        "Examples:\n  rbx rev --list\n  rbx rev --path src/ServerScriptService/Main.server.luau\n  rbx rev --sync latest\n  rbx rev --service Workspace",
    ),
    (
        "me",
        "Examples:\n  rbx me src/ServerScriptService/Main.server.luau oldName newName",
    ),
    (
        "f",
        "Examples:\n  rbx f Workspace -n Door --limit 5\n  rbx f 'is:BasePart Size.Y>50' --count-by className\n  rbx f ReplicatedStorage --path Vehicles.Cars -c Model",
    ),
    (
        "tr",
        "Examples:\n  rbx tr Workspace Door --depth 2\n  rbx tr Lobby.Shop StarterGui.Shop",
    ),
    (
        "in",
        "Examples:\n  rbx in Workspace Lobby.Door\n  rbx in Workspace.Lobby.Door -F props\n  rbx in Workspace.Lobby.Door.Size",
    ),
    (
        "bg",
        "Examples:\n  rbx bg Workspace Lobby.Door Anchored\n  rbx bg Workspace.Lobby.Door Size\n  rbx bg Workspace -p Gravity\n  rbx bg Workspace Lobby.Door",
    ),
    (
        "bs",
        "Examples:\n  rbx bs Workspace Lobby.Door Lobby.Gate -p Transparency=0.5 -p @Title=Gate\n  rbx bs Workspace Lobby.Door -p Position.Y=9 -p 'Size=Vector3.new(4,8,1)'\n  rbx bs Workspace Map --where 'is:BasePart Cone' -p Position.Y+=2 -p 'Size*=1.5'\n  rbx bs Workspace Map --where is:Model -p PrimaryPart=Body\n  rbx bs Workspace Map.Props.Bench --ground --push",
    ),
    (
        "bss",
        "Examples:\n  rbx bss ServerScriptService Main --str \"print('hello')\"",
    ),
    (
        "bb",
        "Examples:\n  rbx bb Workspace -j '{\"ops\":[{\"type\":\"counts\"}]}'",
    ),
    (
        "ba",
        "Examples:\n  rbx ba Workspace Lobby -n Door -c Part\n  rbx ba - --push <<'EOF'\n  Workspace.Props\n   Lamp Model PrimaryPart=Pole\n    Pole Part Size=1,9,1 Position=0,4.5,0 Anchored=true\n  StarterGui.Shop.Window.Title Text='Item shop'\n  EOF\n  '{\"ops\":[{\"parent\":\"ServerScriptService\",\"name\":\"Battle\",\"class\":\"Folder\",\"ref\":\"battle\"},{\"parent\":\"#battle\",\"name\":\"Rounds\",\"class\":\"ModuleScript\",\"sourceFile\":\"src/ServerScriptService/Battle/Rounds.luau\"},{\"op\":\"set\",\"path\":\"Workspace.Lobby.Door\",\"props\":{\"Anchored\":true}},{\"op\":\"rename\",\"path\":\"Workspace.Lobby.Sign\",\"name\":\"Board\"},{\"op\":\"remove\",\"path\":\"Workspace.Old\"}]}' | rbx ba --batch - --push\n  rbx ba --batch ops.json",
    ),
    (
        "br",
        "Examples:\n  rbx br Workspace Lobby.OldPart Lobby.Sign",
    ),
    (
        "bem",
        "Examples:\n  rbx bem Workspace Lobby.Car -o model.rbxm",
    ),
    (
        "bep",
        "Examples:\n  rbx bep -o place.rbxl\n  rbx bep --base Original.rbxl -o place.rbxl",
    ),
    (
        "pi",
        "Examples:\n  rbx pi Place.rbxl\n  rbx pi Place.rbxl --replace-local",
    ),
    (
        "bim",
        "Examples:\n  rbx bim ReplicatedStorage Models --model model.rbxm",
    ),
    (
        "wally",
        "Examples:\n  rbx wally\n  rbx wally --update\n  rbx wally --update sleitnick/signal",
    ),
    ("lk", "Examples:\n  rbx lk\n  rbx lk --experience"),
    ("lkb", "Examples:\n  rbx lkb --link shared-module"),
    ("lks", "Examples:\n  rbx lks\n  rbx lks --experience"),
    (
        "lka",
        "Examples:\n  rbx lka --path ReplicatedStorage.Shared.Logger --source links/Logger.luau",
    ),
    (
        "lkp",
        "Examples:\n  rbx lkp --path ReplicatedStorage.Vehicles.Car\n  rbx lkp --share --path ReplicatedStorage.Public",
    ),
    ("lkd", "Examples:\n  rbx lkd --id shared-module"),
    (
        "bpack",
        "Examples:\n  rbx bpack Workspace ReplicatedStorage",
    ),
    ("sm", "Examples:\n  rbx sm -o sourcemap.json"),
    ("vci", "Examples:\n  rbx vci\n  rbx vci --github"),
    ("vct", "Examples:\n  rbx vct instances/Workspace.renium"),
    (
        "v",
        "Examples:\n  rbx v Place.rbxl\n  rbx v Place.rbxl Workspace.Map\n  rbx v model.rbxm --json",
    ),
    (
        "vcm",
        "Examples:\n  rbx vcm --staged instances/Workspace.renium --resolve 0a1b2c3d=ours --prefer theirs\n  rbx vcm base.renium ours.renium theirs.renium --output merged.renium",
    ),
    (
        "pa",
        "Examples:\n  rbx pa 123456 \"Lobby\" --game-id 654321 --alias lobby",
    ),
    ("pn", "Examples:\n  rbx pn 123456 lobby"),
    ("po", "Examples:\n  rbx po 123456 789012"),
];
