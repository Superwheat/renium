//! What Renium does for a chunk before and after it runs: the names a Play
//! chunk uses without declaring them, returned values that fail one by one,
//! and what a failed read could have meant.
use std::collections::HashMap;
use std::sync::LazyLock;

use full_moon::ast::{Expression, Field, LastStmt, Parameter, Prefix, Stmt, Var};
use full_moon::node::Node;
use full_moon::tokenizer::TokenReference;
use full_moon::visitors::Visitor;
use regex::Regex;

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

const KEEP: &str = "__reniumKeep";
const LOOKUPS: usize = 4;
const SHOWN_CHILDREN: usize = 8;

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
        !self.scopes.iter().any(|scope| scope.contains(name))
            && !GLOBALS.contains(&format!(" {name} "))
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
            if let Stmt::LocalAssignment(local) = statement {
                self.declare(local.names());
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
    let parsed = parse_compiled_luau(code);
    if !parsed.errors().is_empty() {
        return Vec::new();
    }
    let mut found = FreeNames::default();
    found.visit_ast(parsed.ast());
    let FreeNames {
        mut read, assigned, ..
    } = found;
    read.retain(|name| !assigned.contains(name));
    read
}

/// Asks the plugin to declare the names the chunk of `request` uses without
/// declaring them, and tells it which saves the game has touched when one of
/// them is `saved`.
pub(super) fn add_play_names(request: &mut Value, target: BridgeTarget, bridge: &BridgeServer) {
    if target == BridgeTarget::Edit {
        return;
    }
    let names = on_luau_parser_stack(|| free_names(request["code"].as_str().unwrap_or_default()))
        .unwrap_or_default();
    if names.is_empty() {
        return;
    }
    #[cfg(windows)]
    if names.iter().any(|name| name == "saved") {
        request["stores"] = json!(saves::used_keys(bridge));
    }
    #[cfg(not(windows))]
    let _ = bridge;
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
        "{}local function {KEEP}(read) local got = table.pack(pcall(read)) if got[1] then return table.unpack(got, 2, got.n) end return \"error: \" .. tostring(got[2]) end ",
        &code[..start]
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

/// The chunk with every value of its last `return`, and every field of a
/// table there, read on its own: one that fails becomes `"error: ..."` and
/// the others stay. Lines keep their numbers.
pub(super) fn keeps_good_values(code: String) -> String {
    on_luau_parser_stack(|| keep_each_value(&code))
        .ok()
        .flatten()
        .unwrap_or(code)
}

/// Finds out what failed reads could have meant, from the runtime they ran in.
pub(super) struct Explainer<'a> {
    bridge: &'a BridgeServer,
    target: BridgeTarget,
    player: Option<&'a str>,
    unnamed: String,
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
            unnamed: String::new(),
            known: HashMap::new(),
        }
    }

    /// Explains the error of a run, or the fields of its results that failed.
    pub(super) fn explain_run(&mut self, result: &mut Value) {
        if let Some(unnamed) = result.as_object_mut().and_then(|map| map.remove("unnamed")) {
            self.unnamed = unnamed.as_str().unwrap_or_default().to_string();
        }
        if let Some(error) = result["error"].as_str() {
            if let Some(said) = self.said(error) {
                let end = error.find('\n').unwrap_or(error.len());
                result["error"] = json!(format!("{}; {said}{}", &error[..end], &error[end..]));
            }
        } else if let Some(results) = result.get_mut("results") {
            self.explain_fields(results);
        }
    }

    pub(super) fn explain_fields(&mut self, value: &mut Value) {
        match value {
            Value::String(text) if text.starts_with("error: ") => {
                static RUNNER: LazyLock<Regex> = LazyLock::new(|| {
                    Regex::new(
                        r#"^error: (?:[^\s:]*__Renium\w+|\[string "Renium\w*"\]|Renium\w*):\d+: "#,
                    )
                    .expect("valid runner pattern")
                });
                let mut error = RUNNER.replace(text, "error: ").into_owned();
                let said = self
                    .said(&error)
                    .or_else(|| crate::app::output::luau_error_hint(&error).map(str::to_string));
                if let Some(said) = said {
                    error.push_str("; ");
                    error.push_str(&said);
                }
                *text = error;
            }
            Value::Array(items) => {
                for item in items {
                    self.explain_fields(item);
                }
            }
            Value::Object(fields) => {
                for item in fields.values_mut() {
                    self.explain_fields(item);
                }
            }
            _ => {}
        }
    }

    fn said(&mut self, error: &str) -> Option<String> {
        if crate::app::output::luau_error_hint(error).is_some() {
            return None;
        }
        static NIL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"attempt to (?:index|call|perform arithmetic|compare|concatenate).*\bnil\b")
                .expect("valid nil pattern")
        });
        let first = error.lines().next()?;
        let Some((class, path, name)) = wait_parts::missing_member(first) else {
            return (!self.unnamed.is_empty() && NIL.is_match(first)).then(|| self.unnamed.clone());
        };
        let key = (path, name);
        if !self.known.contains_key(&key) && self.known.len() < LOOKUPS {
            let found = self.what_exists(&class, &key.0, &key.1);
            self.known.insert(key.clone(), found);
        }
        self.known.get(&key).cloned().flatten()
    }

    fn what_exists(&self, class: &str, path: &str, name: &str) -> Option<String> {
        let segments = if class == "DataModel" {
            Vec::new()
        } else {
            path.split('.').map(str::to_string).collect::<Vec<_>>()
        };
        let code = format!(
            "local at = game for _, name in {} do at = at:FindFirstChild(name) if at == nil then return false end end local names = {{}} for _, child in at:GetChildren() do if #names == 500 then break end table.insert(names, child.Name) end return at.ClassName == {}, names",
            crate::bytecode::edit::luau_string_list(&segments),
            luau_literal(&json!(class)),
        );
        let limit = WAIT_LOOK_LIMIT.as_secs_f64();
        let found = run_luau_task(self.bridge, self.target, self.player, &code, limit).ok()?;
        if !found.success {
            return None;
        }
        let mut children = Vec::new();
        for child in found.detail.as_array().into_iter().flatten() {
            let child = child.as_str()?;
            if !children.contains(&child) {
                children.push(child);
            }
        }
        let nearest = crate::bytecode::closest_property_names(
            name,
            children
                .iter()
                .copied()
                .chain(crate::bytecode::reflected_property_names(class)),
        );
        if !nearest.is_empty() {
            return Some(format!("nearest: {}", nearest.join(", ")));
        }
        let more = match children.len().saturating_sub(SHOWN_CHILDREN) {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        children.truncate(SHOWN_CHILDREN);
        Some(if children.is_empty() {
            "it has no children".to_string()
        } else {
            format!("it has {}{more}", children.join(", "))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_names_that_nothing_declares_are_looked_up() {
        for (code, names) in [
            ("return DataService.get(me)", "DataService me"),
            ("local hum = hum(me) return hum.Health", "hum me"),
            ("local Coins = 1 print(Coins, workspace.Coins)", ""),
            ("return game.Players.me, shared.Coins, { p1 = 2 }", ""),
            ("local function walk(p1) return p1, walk end", ""),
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
        assert!(text(&read, "b").starts_with("error: "));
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
