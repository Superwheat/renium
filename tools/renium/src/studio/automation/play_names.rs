//! What Renium does for a chunk before and after it runs: the names it uses
//! without declaring them, returned values that fail one by one, and what a
//! failed read could have meant.
use std::collections::HashMap;

use full_moon::ast::luau::{ConstAssignment, ConstFunction};
use full_moon::ast::{Expression, Field, LastStmt, Parameter, Prefix, Stmt, Var};
use full_moon::node::Node;
use full_moon::tokenizer::TokenReference;
use full_moon::visitors::Visitor;

use super::*;

/// The globals of Luau and Roblox. One that is missing here still wins at
/// run time, since a name the game already has is never replaced.
const GLOBALS: &str = " _G _VERSION Axes BrickColor CFrame CatalogSearchParams CellId Color3 \
    ColorSequence ColorSequenceKeypoint Content DateTime DebuggerManager DockWidgetPluginGuiInfo \
    Enum Faces File FloatCurveKey Font Instance NumberRange NumberSequence NumberSequenceKeypoint \
    OverlapParams Path2DControlPoint PathWaypoint PhysicalProperties PluginDrag PluginManager \
    Random Ray RaycastParams Rect Region3 Region3int16 RotationCurveKey SecurityCapabilities \
    Secret SharedTable TweenInfo UDim UDim2 UserSettings Vector2 Vector2int16 Vector3 \
    Vector3int16 Workspace assert bit32 buffer collectgarbage coroutine debug delay elapsedTime \
    error game gcinfo getfenv getmetatable ipairs loadstring math newproxy next os pairs pcall \
    plugin print printidentity rawequal rawget rawlen rawset require script select self \
    setfenv setmetatable settings shared spawn stats state string table task tick time tonumber tostring \
    type typeof unpack utf8 vector version wait warn workspace xpcall ";

/// What the plugin gives a chunk besides modules and services, in the order of
/// BridgePlayNames.
const GIVEN: &str = " me PlayerGui LocalPlayer server skip char hum root stand restream dummy \
    change till crowd rec fuzz saved ";

const KEEP: &str = "__reniumKeep";
/// Starts what a returned value that raised an error becomes, until
/// `explain_fields` shows it as `error: ...`.
const FAILED: &str = "\u{1}error: ";
const LOOKUPS: usize = 4;
const SHOWN_CHILDREN: usize = 8;
const SHOWN_LINE: usize = 160;

#[derive(Default)]
struct FreeNames {
    scopes: Vec<HashSet<String>>,
    declared_in: HashMap<*const ast::Block, HashSet<String>>,
    read: Vec<String>,
    assigned: HashSet<String>,
}

fn name_of(token: &TokenReference) -> String {
    token.token().to_string()
}

impl FreeNames {
    fn declare<'a>(&mut self, names: impl IntoIterator<Item = &'a TokenReference>) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.extend(names.into_iter().map(name_of));
        }
    }

    fn is_free(&self, name: &str) -> bool {
        !self.scopes.iter().any(|scope| scope.contains(name)) && !is_global(name)
    }

    fn read(&mut self, token: &TokenReference) {
        let name = name_of(token);
        if self.is_free(&name) && !self.read.contains(&name) {
            self.read.push(name);
        }
    }

    fn assign(&mut self, token: &TokenReference) {
        let name = name_of(token);
        if self.is_free(&name) {
            self.assigned.insert(name);
        }
    }
}

impl Visitor for FreeNames {
    fn visit_block(&mut self, block: &ast::Block) {
        let declared = self.declared_in.remove(&std::ptr::from_ref(block));
        self.scopes.push(declared.unwrap_or_default());
    }

    fn visit_block_end(&mut self, _: &ast::Block) {
        self.scopes.pop();
    }

    fn visit_local_assignment_end(&mut self, node: &ast::LocalAssignment) {
        self.declare(node.names());
    }

    fn visit_local_function(&mut self, node: &ast::LocalFunction) {
        self.declare([node.name()]);
    }

    fn visit_const_assignment_end(&mut self, node: &ConstAssignment) {
        self.declare(node.names());
    }

    fn visit_const_function(&mut self, node: &ConstFunction) {
        self.declare([node.name()]);
    }

    fn visit_function_declaration(&mut self, node: &ast::FunctionDeclaration) {
        let name = node.name();
        let Some(first) = name.names().iter().next() else {
            return;
        };
        if name.names().len() == 1 && name.method_name().is_none() {
            self.assign(first);
        } else {
            self.read(first);
        }
    }

    fn visit_function_body(&mut self, node: &ast::FunctionBody) {
        let named = node.parameters().iter().filter_map(|parameter| {
            let Parameter::Name(name) = parameter else {
                return None;
            };
            Some(name_of(name))
        });
        self.declared_in.insert(node.block(), named.collect());
    }

    fn visit_numeric_for(&mut self, node: &ast::NumericFor) {
        let index = HashSet::from([name_of(node.index_variable())]);
        self.declared_in.insert(node.block(), index);
    }

    fn visit_generic_for(&mut self, node: &ast::GenericFor) {
        let names = node.names().iter().map(name_of).collect();
        self.declared_in.insert(node.block(), names);
    }

    // The condition after `until` sees the locals of the loop's block.
    fn visit_repeat(&mut self, node: &ast::Repeat) {
        self.scopes.push(HashSet::new());
        for statement in node.block().stmts() {
            match statement {
                Stmt::LocalAssignment(local) => self.declare(local.names()),
                Stmt::ConstAssignment(local) => self.declare(local.names()),
                _ => {}
            }
        }
    }

    fn visit_repeat_end(&mut self, _: &ast::Repeat) {
        self.scopes.pop();
    }

    fn visit_assignment(&mut self, node: &ast::Assignment) {
        for variable in node.variables() {
            if let Var::Name(name) = variable {
                self.assign(name);
            }
        }
    }

    fn visit_var(&mut self, node: &Var) {
        if let Var::Name(name) = node {
            self.read(name);
        }
    }

    fn visit_prefix(&mut self, node: &Prefix) {
        if let Prefix::Name(name) = node {
            self.read(name);
        }
    }
}

/// The names a chunk reads that nothing in it declares or assigns and that
/// neither Luau nor Roblox has.
fn free_names(code: &str) -> Vec<String> {
    let found = on_luau_parser_stack(|| {
        let parsed = parse_compiled_luau(code);
        let mut found = FreeNames::default();
        if parsed.errors().is_empty() {
            found.visit_ast(parsed.ast());
        }
        found.read.retain(|name| !found.assigned.contains(name));
        found.read
    });
    found.unwrap_or_default()
}

/// The numbers of the players a condition or chunk names: 2 for `p2`.
pub(super) fn numbered_players(luau: &str) -> impl Iterator<Item = u32> {
    let names = [free_names(luau), free_names(&format!("return {luau}"))];
    names
        .into_iter()
        .flatten()
        .filter_map(|name| numbered(&name))
}

fn numbered(name: &str) -> Option<u32> {
    let number = name.strip_prefix('p')?;
    (number.len() == 1).then(|| number.parse().ok()).flatten()
}

/// Asks the plugin to declare the names the chunk of `request` uses without
/// declaring them, and tells it who `me` is on the server when that is not the
/// first player, and which saves the game has touched when one of the names is
/// `saved`.
pub(super) fn add_play_names(
    request: &mut Value,
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
) {
    let names = free_names(request["code"].as_str().unwrap_or_default());
    if names.is_empty() {
        return;
    }
    if names.iter().any(|name| name == "saved") {
        request["stores"] = json!(saves::used_keys(bridge));
    }
    if target == BridgeTarget::Server && player.is_some() {
        let clients = bridge.play_runtimes(BridgeTarget::Client, request_edit_runtime().as_deref());
        request["me"] = json!(BridgeServer::pick_client(&clients, player).map(|me| &me.player));
    }
    request["names"] = json!(names);
}

fn may_fail(value: &Expression) -> bool {
    !matches!(
        value,
        Expression::Number(_)
            | Expression::String(_)
            | Expression::Symbol(_)
            | Expression::Function(_)
            | Expression::Var(Var::Name(_))
    ) && !value
        .tokens()
        .any(|token| token.token().to_string() == "...")
}

fn values_that_may_fail<'a>(value: &'a Expression, found: &mut Vec<&'a Expression>) {
    if let Expression::TableConstructor(table) = value {
        for field in table.fields() {
            if let Field::ExpressionKey { value, .. }
            | Field::NameKey { value, .. }
            | Field::NoKey(value) = field
            {
                values_that_may_fail(value, found);
            }
        }
    } else if may_fail(value) {
        found.push(value);
    }
}

fn keep_each_value(code: &str) -> Option<String> {
    let parsed = parse_compiled_luau(code);
    if !parsed.errors().is_empty() {
        return None;
    }
    let ast = parsed.ast();
    let Some(LastStmt::Return(returned)) = ast.nodes().last_stmt() else {
        return None;
    };
    let values = returned.returns().iter().collect::<Vec<_>>();
    let [only] = values.as_slice() else {
        let mut found = Vec::new();
        for value in values {
            values_that_may_fail(value, &mut found);
        }
        return kept(code, ast, &found);
    };
    let Expression::TableConstructor(table) = wait_parts::unwrapped(only) else {
        return None;
    };
    if table.fields().len() < 2 {
        return None;
    }
    let mut found = Vec::new();
    values_that_may_fail(wait_parts::unwrapped(only), &mut found);
    kept(code, ast, &found)
}

fn kept(code: &str, ast: &ast::Ast, values: &[&Expression]) -> Option<String> {
    let start = ast.tokens().next()?.token().start_position().bytes();
    let mut out = format!(
        "{}local function {KEEP}(read) local got = table.pack(pcall(read)) if got[1] then return table.unpack(got, 2, got.n) end return \"\\1error: \" .. {} end ",
        &code[..start],
        shown_in_luau("got[2]"),
    );
    let mut previous = start;
    for value in values {
        let (from, to) = value.range()?;
        out.push_str(&code[previous..from.bytes()]);
        out.push_str(&format!("{KEEP}(function() return "));
        out.push_str(&code[from.bytes()..to.bytes()]);
        out.push_str(" end)");
        previous = to.bytes();
    }
    out.push_str(&code[previous..]);
    (!values.is_empty() && validate_luau_syntax(&out).is_ok()).then_some(out)
}

/// Luau for the text of a value: a table as JSON, any other as it prints.
pub(super) fn shown_in_luau(value: &str) -> String {
    format!(
        "(type({value}) == 'table' and game:GetService('HttpService'):JSONEncode({value}) or tostring({value}))"
    )
}

/// The chunk with every value of its last `return`, and every field of a
/// table there, read on its own: one that fails becomes `"error: ..."`, which
/// fails the run, and the others stay. Lines keep their numbers.
pub(super) fn keeps_good_values(code: String) -> String {
    on_luau_parser_stack(|| keep_each_value(&code))
        .ok()
        .flatten()
        .unwrap_or(code)
}

/// Finds out what failed reads could have meant, from the runtime they ran in.
pub(super) struct Explainer<'a> {
    bridge: &'a BridgeServer,
    pub(super) target: BridgeTarget,
    pub(super) player: Option<&'a str>,
    /// The names the plugin found nothing for.
    pub(super) unnamed: Vec<Value>,
    /// How many of the returned values raised an error.
    failed: usize,
    known: HashMap<(String, String), Option<String>>,
}

impl<'a> Explainer<'a> {
    pub(super) fn new(
        bridge: &'a BridgeServer,
        target: BridgeTarget,
        player: Option<&'a str>,
    ) -> Self {
        Self {
            bridge,
            target,
            player,
            unnamed: Vec::new(),
            failed: 0,
            known: HashMap::new(),
        }
    }

    /// Explains the error of a run of `code`, where one that was stopped still
    /// waited, or the fields of its results that failed, and notes the names a
    /// good run read that nothing has.
    pub(super) fn explain_run(&mut self, code: &str, result: &mut Value) {
        let mut take = |key| result.as_object_mut().and_then(|map| map.remove(key));
        let standing = take("standing");
        if let Some(Value::Array(unnamed)) = take("unnamed") {
            self.unnamed = unnamed;
        }
        if let Some(results) = result.get_mut("results") {
            self.explain_fields(code, results);
        }
        if let Some(error) = result["error"].as_str() {
            let said = match standing {
                Some(standing) => self.still_waiting(code, &standing),
                None => self.said(code, error).map(|said| format!("; {said}")),
            };
            if let Some(said) = said {
                let end = error.find('\n').unwrap_or(error.len());
                result["error"] = json!(format!("{}{said}{}", &error[..end], &error[end..]));
            }
            return;
        }
        if let Some(failed) = self.failed_values() {
            result["ok"] = json!(false);
            result["error"] = json!(failed);
        }
        let results = result["results"].to_string();
        let is_told = |name: &&Value| {
            let returned = name["returned"].as_str();
            returned.is_some_and(|returned| results.contains(returned))
        };
        let untold = self.unnamed.iter().filter(|name| !is_told(name));
        let said = untold.map(|name| self.unnamed_said(name).0);
        let said = said.collect::<Vec<_>>();
        if !said.is_empty() {
            result["note"] = json!(said.join("; "));
        }
    }

    /// Says that values the code returned raised errors, if any did.
    pub(super) fn failed_values(&self) -> Option<String> {
        match self.failed {
            0 => None,
            1 => Some("1 returned value raised an error".to_string()),
            several => Some(format!("{several} returned values raised errors")),
        }
    }

    pub(super) fn explain_fields(&mut self, code: &str, value: &mut Value) {
        match value {
            Value::String(text) => {
                if let Some(raw) = text.strip_prefix(FAILED) {
                    self.failed += 1;
                    let (_, plain) = own_lines::without_place(raw);
                    let said = self
                        .said(code, raw)
                        .or_else(|| crate::app::output::luau_error_hint(raw).map(str::to_string))
                        .map(|said| format!("; {said}"))
                        .unwrap_or_default();
                    *text = format!("error: {plain}{said}");
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.explain_fields(code, item);
                }
            }
            Value::Object(fields) => {
                for item in fields.values_mut() {
                    self.explain_fields(code, item);
                }
            }
            _ => {}
        }
    }

    /// What an error of `code` comes from: the names nothing has, the member a
    /// module lacks, the child that is missing or the expression that was nil.
    pub(super) fn said(&mut self, code: &str, error: &str) -> Option<String> {
        if crate::app::output::luau_error_hint(error).is_some() {
            return None;
        }
        let (line, first) = own_lines::without_place(error.lines().next()?);
        if let Some((class, path, name)) = wait_parts::missing_member(&first) {
            let key = (path, name);
            if !self.known.contains_key(&key) && self.known.len() < LOOKUPS {
                let found = self.what_exists(&class, &key.0, &key.1);
                self.known.insert(key.clone(), found);
            }
            return self.known.get(&key).cloned().flatten();
        }
        // An error that starts with a game script's own place is not the caller's.
        if line.is_none() && own_lines::names_a_place(&first) {
            return None;
        }
        let mut nil = own_lines::Reads::of(code).nil_in(&first, line);
        let unnamed = self.unnamed.iter().find(|unnamed| {
            nil.iter()
                .filter_map(|read| read.path.as_deref()?.first())
                .any(|root| unnamed["name"] == root.as_str())
        });
        if let Some(unnamed) = unnamed {
            return Some(self.unnamed_said(unnamed).0);
        }
        let paths = nil.iter().map(|read| read.path.clone().unwrap_or_default());
        let paths = paths.collect::<Vec<_>>();
        let looks = self.look(code, &paths);
        let mut found = paths.iter().zip(&looks);
        if let Some((_, said)) = found.find_map(|(path, look)| no_member(path, look)) {
            return Some(said);
        }
        let mut looks = looks.iter();
        nil.retain(|_| looks.next() != Some(&json!(true)));
        own_lines::told_nil(&nil)
    }

    /// What each of `paths` leads to that starts at a global or at a name `code`
    /// was given: `true` for a value, or the step whose table has no such member
    /// with the names it has.
    fn look(&self, code: &str, paths: &[Vec<String>]) -> Vec<Value> {
        let free = free_names(code);
        let is_known = |path: &Vec<String>| {
            path.first()
                .is_some_and(|root| free.contains(root) || is_global(root))
        };
        if !paths.iter().any(is_known) {
            return Vec::new();
        }
        let looks = paths.iter().map(|path| match is_known(path) {
            true => format!(
                "look({}, {})",
                path[0],
                crate::bytecode::edit::luau_string_list(&path[1..])
            ),
            false => "false".to_string(),
        });
        let looks = looks.collect::<Vec<_>>().join(", ");
        let look = format!("{LOOK} return true, {{ {looks} }}");
        let limit = WAIT_LOOK_LIMIT.as_secs_f64();
        run_luau_task(self.bridge, self.target, self.player, &look, limit)
            .ok()
            .and_then(|mut found| found.detail.as_array_mut().map(std::mem::take))
            .unwrap_or_default()
    }

    /// What is known of a name nothing has, and whether that lasts.
    fn unnamed_said(&self, unnamed: &Value) -> (String, bool) {
        let name = unnamed["name"].as_str().unwrap_or_default();
        if let Some(why) = unnamed["why"].as_str() {
            let lasting = unnamed["lasting"] == true || numbered(name) > Some(1) && self.alone();
            return (format!("`{name}` {why}"), lasting);
        }
        let place = find_modules(self.bridge, name, None).unwrap_or_default();
        let Some(path) = place["paths"][0].as_str() else {
            let near = near_module(name, &place).map_or(String::new(), |near| format!("; {near}"));
            return (
                format!(
                    "`{name}` is nil: no local, global, service or ModuleScript has that name{near}"
                ),
                true,
            );
        };
        match (self.target, module_side(path)) {
            (BridgeTarget::Client, Some(BridgeTarget::Server)) => (
                format!("`{name}` is nil here: only the server has {path}; use --server"),
                true,
            ),
            (BridgeTarget::Client, _) => (
                format!("`{name}` is nil: {path} is not on this client yet"),
                false,
            ),
            _ => (
                format!("`{name}` is nil here: {path} runs on the client; use -p 1"),
                true,
            ),
        }
    }

    /// Whether this is ordinary Play, which no second player can join.
    fn alone(&self) -> bool {
        let edit = self
            .bridge
            .runtime_pin_for_selector(BridgeTarget::Edit, None);
        let launched = edit
            .ok()
            .and_then(|edit| sessions::launched_as(&edit.runtime_id));
        launched.is_some_and(|(plan, _)| plan == PlayLaunchPlan::Play)
    }

    /// Why a condition can never hold, when it cannot: a name nothing has, or
    /// a member that its module lacks and that nothing in the place spells.
    pub(super) fn never_holds(&self, condition: &str) -> Option<String> {
        let free = free_names(condition);
        let mut unnamed = self
            .unnamed
            .iter()
            .filter(|unnamed| free.iter().any(|free| unnamed["name"] == free.as_str()))
            .peekable();
        if unnamed.peek().is_some() {
            return unnamed.find_map(|name| {
                let (said, lasts) = self.unnamed_said(name);
                lasts.then_some(said)
            });
        }
        let reads = own_lines::Reads::of(condition);
        let members = reads.members().collect::<Vec<_>>();
        let looks = self.look(condition, &members);
        let mut found = members.iter().zip(&looks);
        let (path, said) = found.find_map(|(path, look)| no_member(path, look))?;
        let [module, member] = path.as_slice() else {
            return None;
        };
        let place = find_modules(self.bridge, module, Some(member))?;
        (place["paths"][0].is_string() && place["anywhere"] == false).then_some(said)
    }

    /// Where a chunk that was stopped still waited.
    fn still_waiting(&self, code: &str, standing: &Value) -> Option<String> {
        let frames = strings(&standing["frames"]);
        let (at, line) = frames
            .iter()
            .enumerate()
            .find_map(|(index, frame)| Some((index, own_lines::first_own_line(frame)?)))?;
        let reads = own_lines::Reads::of(code);
        let call = standing["call"].as_str().filter(|_| at == 0);
        let Some((text, owner)) = call.and_then(|call| reads.waits_in(call, line)) else {
            let written = code.lines().nth(line - 1).unwrap_or_default().trim();
            let shown = written.chars().take(SHOWN_LINE).collect::<String>();
            let inside = match at {
                0 => String::new(),
                _ => format!(", in {}", frames[0]),
            };
            return Some(format!(" on line {line}{inside}: `{shown}`"));
        };
        let near = owner
            .and_then(|owner| owner.path.as_deref())
            .filter(|path| is_global(&path[0]))
            .zip(wait_parts::child_waited_for(&text))
            .and_then(|(path, name)| {
                let at = format!(
                    "local at = {} for _, name in {} do at = at[name] end",
                    path[0],
                    crate::bytecode::edit::luau_string_list(&path[1..])
                );
                self.near_child(&at, Vec::new(), &name)
            })
            .map(|near| format!("; {near}"))
            .unwrap_or_default();
        Some(format!(" on line {line}, still in `{text}`{near}"))
    }

    fn what_exists(&self, class: &str, path: &str, name: &str) -> Option<String> {
        let segments = if class == "DataModel" {
            Vec::new()
        } else {
            path.split('.').map(str::to_string).collect::<Vec<_>>()
        };
        let at = format!(
            "local at = game for _, name in {} do at = at:FindFirstChild(name) if at == nil then return false end end if at.ClassName ~= {} then return false end",
            crate::bytecode::edit::luau_string_list(&segments),
            luau_literal(&json!(class)),
        );
        let properties = crate::bytecode::reflected_property_names(class);
        if properties.contains(&name) {
            let at = crate::app::mcp::checks::quoted(path);
            return Some(format!(
                "no script can read this property; `rbx bg {at} {name}` reads the saved value"
            ));
        }
        self.near_child(&at, properties, name)
    }

    /// The children of what the Luau `at` finds that are close to `name`, with
    /// the properties of its class.
    fn near_child(&self, at: &str, properties: Vec<&str>, name: &str) -> Option<String> {
        let code = format!(
            "{at} local names = {{}} for _, child in at:GetChildren() do if #names == 500 then break end table.insert(names, child.Name) end return true, names"
        );
        let limit = WAIT_LOOK_LIMIT.as_secs_f64();
        let found = run_luau_task(self.bridge, self.target, self.player, &code, limit).ok()?;
        if !found.success {
            return None;
        }
        Some(nearest(name, &strings(&found.detail), properties))
    }
}

/// Follows a path through tables to its value or the first step that is nil.
const LOOK: &str = "local function look(at, path) \
    if at == nil then return false end \
    for step, key in path do \
    if type(at) ~= 'table' then return false end \
    local inner = at[key] \
    if inner == nil then \
    local names, meta = {}, getmetatable(at) \
    local index = type(meta) == 'table' and meta.__index \
    for _, from in { at, type(index) == 'table' and index or nil } do \
    for name in from do if type(name) == 'string' then table.insert(names, name) end end end \
    return { step, names } end \
    at = inner end \
    return true end";

/// The part of a path up to the member its table lacks, as a `look` found it,
/// and the names closest to that member.
fn no_member(path: &[String], look: &Value) -> Option<(Vec<String>, String)> {
    let step = usize::try_from(look[0].as_u64()?).ok()?;
    let member = path.get(step)?;
    let owner = path[..step].join(".");
    let has = nearest(member, &strings(&look[1]), []);
    let said = format!("`{owner}` has no `{member}`; {has}");
    Some((path[..=step].to_vec(), said))
}

fn strings(list: &Value) -> Vec<&str> {
    let items = list.as_array().into_iter().flatten();
    items.filter_map(Value::as_str).collect()
}

/// The names close to `wanted`, or the first of what there is.
fn nearest<'a>(wanted: &str, there: &[&'a str], more: impl IntoIterator<Item = &'a str>) -> String {
    let mut names = Vec::new();
    for name in there {
        if !names.contains(name) {
            names.push(*name);
        }
    }
    let close = crate::bytecode::closest_property_names(wanted, names.iter().copied().chain(more));
    if !close.is_empty() {
        return format!("nearest: {}", close.join(", "));
    }
    let rest = match names.len().saturating_sub(SHOWN_CHILDREN) {
        0 => String::new(),
        rest => format!(" and {rest} more"),
    };
    names.truncate(SHOWN_CHILDREN);
    if names.is_empty() {
        "it is empty".to_string()
    } else {
        format!("it has {}{rest}", names.join(", "))
    }
}

fn is_global(name: &str) -> bool {
    GLOBALS.contains(&format!(" {name} "))
}

/// Whether every chunk has the name without a module or service of it.
pub(crate) fn is_given(name: &str) -> bool {
    is_global(name) || numbered(name).is_some() || GIVEN.contains(&format!(" {name} "))
}

/// Where the place has modules called `name`, as its Edit window knows it: the
/// plugin's `findModules`.
pub(super) fn find_modules(
    bridge: &BridgeServer,
    name: &str,
    member: Option<&str>,
) -> Option<Value> {
    let asked = json!({ "name": name, "member": member });
    let edit = request_edit_runtime()?;
    bridge
        .call_for_runtime_with_timeout(
            "findModules",
            asked,
            BridgeTarget::Edit,
            &edit,
            Some(WAIT_LOOK_LIMIT),
        )
        .ok()
}

/// The modules of a `place` as `find_modules` tells it that are close to `name`.
pub(super) fn near_module(name: &str, place: &Value) -> Option<String> {
    let modules = strings(&place["names"]);
    let close = crate::bytecode::closest_property_names(name, modules);
    (!close.is_empty()).then(|| format!("nearest ModuleScript: {}", close.join(", ")))
}

/// The only side that has the module at `path`; None when both do.
pub(super) fn module_side(path: &str) -> Option<BridgeTarget> {
    match path.split('.').next()? {
        "ServerScriptService" | "ServerStorage" => Some(BridgeTarget::Server),
        "StarterPlayer" | "StarterGui" | "StarterPack" => Some(BridgeTarget::Client),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_the_plugin_gives_is_known() {
        let plugin = include_str!("../../../../plugin_ws_bridge/BridgePlayNames.module.luau");
        let steps = plugin.split("\nfunction steps.").skip(1);
        let steps = steps.map(|step| step.split('(').next().unwrap());
        let mut count = 0;
        for name in steps.chain(["me", "p2", "char", "PlayerGui", "server", "skip"]) {
            assert!(is_given(name), "{name}");
            count += 1;
        }
        assert!(count > 12);
    }

    #[test]
    fn only_names_that_nothing_declares_are_looked_up() {
        for (code, names) in [
            ("return DataService.get(me)", "DataService me"),
            ("local hum = hum(me) return hum.Health", "hum me"),
            ("local Coins = 1 print(Coins, workspace.Coins)", ""),
            ("return game.Players.me, shared.Coins, { p1 = 2 }", ""),
            ("local function walk(p1) return p1, walk end", ""),
            (
                "const Coins = 1 const function pay() return Coins, pay end",
                "",
            ),
            ("repeat const done = check() until done", "check"),
            ("function reset() end reset()", ""),
            ("Total = 0 Total += 1 return Total", ""),
            (
                "function Data.reset() end function Data:x() return self end",
                "Data",
            ),
            (
                "for _, item in filter(function(v) return v end) do print(item) end",
                "filter",
            ),
            ("for i = 1, #Rows do print(i) end return i", "Rows i"),
            ("repeat local done = check() until done", "check"),
            ("do local me = 1 end return `{me.Name} {p2}`", "me p2"),
            ("local x: Coins = nil type Coins = number return x", ""),
        ] {
            assert_eq!(free_names(code).join(" "), names, "{code}");
        }
        let own = crate::bytecode::edit::read_back_luau(&[], &Default::default());
        assert_eq!(free_names(&own), ["storedInstance"]);
    }

    #[test]
    fn one_bad_value_leaves_the_others() {
        let lua = mlua::Lua::new();
        let run = |code: &str| {
            let kept = keeps_good_values(code.to_string());
            lua.load(kept).eval::<mlua::MultiValue>()
        };
        let table = |code: &str| {
            let values = run(code).unwrap();
            assert_eq!(values.len(), 1);
            values[0].as_table().unwrap().clone()
        };
        let text = |table: &mlua::Table, key: &str| table.get::<String>(key).unwrap();

        let read = table(
            "local gone\nreturn {\n a = 1 + 1,\n b = gone.Name,\n deep = { c = gone.X, d = 4 },\n }",
        );
        assert_eq!(read.get::<i64>("a").unwrap(), 2);
        assert!(text(&read, "b").starts_with(FAILED));
        assert!(text(&read, "b").contains(":4: attempt to index nil"));
        let deep = read.get::<mlua::Table>("deep").unwrap();
        assert_eq!(deep.get::<i64>("d").unwrap(), 4);
        assert!(text(&deep, "c").contains(":5: "));

        let several = run("local gone\nreturn 1, gone.Name, 3").unwrap();
        assert_eq!(several.len(), 3);
        assert_eq!(several[2].as_i64(), Some(3));

        let all = table("local function both() return 1, 2 end return { 0, both() }");
        assert_eq!(all.raw_len(), 3);

        for whole in [
            "local gone return gone.Name",
            "local gone return { a = gone.Name }",
        ] {
            assert!(run(whole).is_err(), "{whole}");
            assert_eq!(keeps_good_values(whole.to_string()), whole);
        }
        let given = "local a = ... return { a = a, b = select('#', ...) }";
        assert_eq!(keeps_good_values(given.to_string()), given);
    }
}
