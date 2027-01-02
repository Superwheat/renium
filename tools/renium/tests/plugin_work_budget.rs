use mlua::Lua;

#[test]
fn fallback_enumeration_publishes_only_after_its_last_yield() -> mlua::Result<()> {
    let lua = Lua::new();
    lua.load(r#"
        local now, generation = 0, 0
        os.clock = function() return now end
        task = {wait = function() generation += 1 end, defer = function() end}
        coroutine = {running = function() end, yield = function() end}
        Config = {LUA_SOURCE_CLASS={Script=true}, studioChanges={serviceGeneration=function() return generation end}}
        ALLOWED_SERVICES = {Workspace=true}
        stateByService = {}
        local service = {Name="Workspace", ClassName="Workspace", Archivable=true}
        local descendants = {}
        for i=1,200 do descendants[i] = {Name=tostring(i), ClassName="Script", Parent=service} end
        service.GetDescendants = function() return table.clone(descendants) end
        local limit = {SetTimeout=function() end}
        game = {GetService=function(_, name) return if name == "ScriptContext" then limit else service end}
        excludedExportRoots = function() return {} end
        isNeverSerialized = function() now += 0.001; return false end
        refreshMatchedSettingsIds = function() end
    "#).exec()?;
    let parallel: mlua::Table = lua
        .load(include_str!(
            "../../plugin_ws_bridge/BridgeParallel.module.luau"
        ))
        .eval()?;
    lua.globals().set("ParallelModule", parallel)?;
    let source = include_str!("../../plugin_ws_bridge/BridgePluginRuntime.module.luau");
    let body = source
        .split("prepareService = function(")
        .nth(1)
        .unwrap()
        .split("function Config.getBridgeInfo(")
        .next()
        .unwrap();
    lua.load(format!("prepareService = function({body}"))
        .exec()?;
    lua.load(r#"
        local ok, message = pcall(prepareService, "Workspace")
        assert(not ok and string.find(tostring(message), "Studio changed Workspace", 1, true))
        assert(stateByService.Workspace == nil, "a service that changed meanwhile must not be published")
    "#).exec()
}

#[test]
fn bulk_instance_reconcile_checks_ownership_after_yielding() -> mlua::Result<()> {
    let lua = Lua::new();
    lua.load(r#"
        now, yields, writes, owned = 0, 0, 0, true
        game = {GetService = function() return {SetTimeout = function() end} end}
        BridgeIdentity = {newChildIndex = function() return {} end}
        os.clock = function() return now end
        task = {wait = function() yields += 1; owned = false end, defer = function() end}
        coroutine = {running = function() end, yield = function() end}
        local entries = {}
        for i=1,200 do entries[i] = {previousPathSegments={}, key=tostring(i), className="Part", pathSegments={"Workspace", tostring(i)}} end
        sortedInstanceEntries = function() return entries end
        validatedChangeService = function() return "Workspace", {Name="Workspace"} end
        liveHydrateEnabled = function() return true end
        resolveEntryParent = function() return "parent" end
        liveInstance = function() end
        resolveEntryInstance = function() end
        syncDesiredEntry = function(entry, _, _, stats)
            assert(owned, "must never mutate after losing ownership")
            writes += 1
            now += 0.001
            stats.instanceCreated += 1
            return {ClassName="Part", Name=entry.key, Parent="parent"}
        end
    "#).exec()?;
    let parallel: mlua::Table = lua
        .load(include_str!(
            "../../plugin_ws_bridge/BridgeParallel.module.luau"
        ))
        .eval()?;
    lua.globals().set("BridgeParallel", parallel)?;
    let source = include_str!("../../plugin_ws_bridge/BridgeEditorSync.module.luau");
    let body = source
        .split("local TransactionState = {}")
        .nth(1)
        .unwrap()
        .split("local function applyInstanceDeletes(")
        .next()
        .unwrap()
        .replace(
            "local function applyInstanceUpserts(",
            "function applyInstanceUpserts(",
        );
    lua.load(format!("local TransactionState = {{}}{body}"))
        .exec()?;
    lua.load(r#"
        local budget = BridgeParallel.newWorkBudget()
        local ctx = {yieldForBudget = function()
            if budget() then assert(owned, "ownership lost after yielding") end
        end}
        local stats = {instanceCreated=0, instanceReplaced=0, propertyUpdated=0}
        local ok, message = pcall(applyInstanceUpserts, {}, ctx, stats, {})
        assert(not ok and string.find(tostring(message), "ownership lost after yielding", 1, true))
        assert(yields == 1 and writes >= 8 and writes <= 9, "a single bulk change must yield and stop at cancellation")
    "#).exec()
}
