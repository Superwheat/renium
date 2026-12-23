//! Which part of a wait's condition kept it from holding, and where the
//! condition has to run.
use std::sync::LazyLock;

use full_moon::ast::{
    BinOp, Call, Expression, FunctionCall, LastStmt, Prefix, Suffix, VarExpression,
};
use full_moon::visitors::{Visit, Visitor};
use regex::Regex;
use serde_json::Value;

/// A condition taken apart for one look after its wait ended: the statements
/// ahead of the returned expression, and that expression's `and` operands in
/// order.
pub(super) struct ConditionParts {
    prefix: String,
    lookups: String,
    parts: Vec<Part>,
}

/// An operand, the left side of its comparison when it is one, and Luau that
/// finds the GUI element it reads and the child it looks up and does not find.
struct Part {
    text: String,
    side: Option<String>,
    element: String,
    lookups: String,
}

/// What a look found: the operand that does not hold with its value, the GUI
/// element it reads and the parent and name of the child that is missing.
#[derive(Default)]
pub(super) struct Stopped {
    pub(super) said: Option<String>,
    pub(super) element: Option<String>,
    pub(super) missing: Option<(String, String)>,
}

#[derive(Default)]
struct Reads {
    objects: Vec<String>,
    lookups: Vec<(String, String)>,
}

impl Reads {
    fn chain<'a>(&mut self, prefix: &Prefix, suffixes: impl Iterator<Item = &'a Suffix>) {
        let mut read = prefix.to_string();
        let mut objects = vec![read.clone()];
        for suffix in suffixes {
            if let Suffix::Call(Call::MethodCall(call)) = suffix
                && matches!(
                    call.name().token().to_string().as_str(),
                    "FindFirstChild" | "WaitForChild"
                )
            {
                self.lookups.push((read.clone(), call.args().to_string()));
            }
            read.push_str(&suffix.to_string());
            objects.push(read.clone());
        }
        self.objects.extend(objects.into_iter().rev());
    }

    fn element(&self) -> String {
        self.objects
            .iter()
            .map(|object| format!("__try(function() local object = ({object}\n) return object:IsA('GuiObject') and object:FindFirstAncestorOfClass('PlayerGui') and object end) or "))
            .collect()
    }

    fn missing(&self) -> String {
        self.lookups
            .iter()
            .map(|(owner, arguments)| format!("__try(function() local __owner = ({owner}\n) return (function(name, deep) return __owner:FindFirstChild(name, deep == true) == nil and {{ __owner:GetFullName(), name }} end){arguments} end) or "))
            .collect()
    }
}

impl Visitor for Reads {
    fn visit_var_expression(&mut self, node: &VarExpression) {
        self.chain(node.prefix(), node.suffixes());
    }

    fn visit_function_call(&mut self, node: &FunctionCall) {
        self.chain(node.prefix(), node.suffixes());
    }
}

pub(super) fn unwrapped(mut expression: &Expression) -> &Expression {
    while let Expression::Parentheses {
        expression: inner, ..
    } = expression
    {
        expression = inner;
    }
    expression
}

fn operands<'a>(expression: &'a Expression, found: &mut Vec<&'a Expression>) {
    match unwrapped(expression) {
        Expression::BinaryOperator {
            lhs,
            binop: BinOp::And(_),
            rhs,
        } => {
            operands(lhs, found);
            operands(rhs, found);
        }
        operand => found.push(operand),
    }
}

fn compared_side(operand: &Expression) -> Option<String> {
    let Expression::BinaryOperator { lhs, binop, .. } = operand else {
        return None;
    };
    matches!(
        binop,
        BinOp::TwoEqual(_)
            | BinOp::TildeEqual(_)
            | BinOp::LessThan(_)
            | BinOp::LessThanEqual(_)
            | BinOp::GreaterThan(_)
            | BinOp::GreaterThanEqual(_)
    )
    .then(|| lhs.to_string().trim().to_string())
}

impl ConditionParts {
    /// The parts of a wait's probe body, `return (EXPRESSION)` or a chunk that
    /// returns one.
    pub(super) fn of(body: &str) -> Option<Self> {
        let parsed = full_moon::parse_fallible(body, full_moon::LuaVersion::luau());
        if !parsed.errors().is_empty() {
            return None;
        }
        let ast = parsed.into_ast();
        let block = ast.nodes();
        let Some(LastStmt::Return(returned)) = block.last_stmt() else {
            return None;
        };
        let mut found = Vec::new();
        operands(returned.returns().iter().next()?, &mut found);
        let parts = found
            .into_iter()
            .map(|operand| {
                let mut reads = Reads::default();
                operand.visit(&mut reads);
                Part {
                    text: operand.to_string().trim().to_string(),
                    side: compared_side(operand),
                    element: reads.element(),
                    lookups: reads.missing(),
                }
            })
            .collect();
        let mut ahead = Reads::default();
        let prefix = block
            .stmts()
            .map(|statement| {
                statement.visit(&mut ahead);
                statement.to_string().trim().to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        Some(Self {
            prefix,
            lookups: ahead.missing(),
            parts,
        })
    }

    /// Luau that evaluates the operands in order and returns `true`, the
    /// number of the first that does not hold (0 when all do), its value, the
    /// value of its compared side, the element it reads and the parent and
    /// name of the child it did not find.
    pub(super) fn probe(&self) -> String {
        let mut code = format!(
            "{}\nlocal function __read(read)\n\tlocal ok, value = pcall(read)\n\tif not ok then return false, 'error: ' .. tostring(value) end\n\treturn value, tostring(value)\nend\nlocal function __try(read)\n\tlocal ok, value = pcall(read)\n\treturn ok and value\nend\n",
            self.prefix
        );
        for (index, part) in self.parts.iter().enumerate() {
            let side = match &part.side {
                Some(side) => format!("(select(2, __read(function() return ({side}\n) end)))"),
                None => "nil".to_string(),
            };
            code.push_str(&format!(
                "do\n\tlocal __holds, __text = __read(function() return ({}\n) end)\n\tif not __holds then return true, {}, __text, {side}, {}false, {}__text == 'nil' and ({}false) end\nend\n",
                part.text,
                index + 1,
                part.element,
                part.lookups,
                self.lookups,
            ));
        }
        code.push_str("return true, 0");
        code
    }

    /// What the probe's results say. A condition that is one plain value has
    /// no operand to name.
    pub(super) fn stopped_at(&self, results: &[Value]) -> Option<Stopped> {
        const SHOWN: usize = 120;
        let shown = |value: Option<&Value>| {
            let text = value.and_then(Value::as_str)?;
            Some(match text.char_indices().nth(SHOWN) {
                Some((end, _)) => format!("{}...", &text[..end]),
                None => text.to_string(),
            })
        };
        let number = results.get(1).and_then(Value::as_u64)? as usize;
        let Part { text, side, .. } = self.parts.get(number.checked_sub(1)?)?;
        let value = shown(results.get(2))?;
        let said = match (side, shown(results.get(3))) {
            (Some(side), Some(side_value)) if !value.starts_with("error: ") => {
                Some(format!("`{text}` does not hold: `{side}` is {side_value}"))
            }
            (None, _) if self.parts.len() == 1 => None,
            _ => Some(format!("`{text}` is {value}")),
        };
        let found = |index: usize| results.get(index).unwrap_or(&Value::Null);
        Some(Stopped {
            said,
            element: found(4)["path"]
                .as_str()
                .and_then(|path| path.split_once(".PlayerGui."))
                .map(|(_, path)| path.to_string()),
            missing: found(5)[0]
                .as_str()
                .zip(found(5)[1].as_str())
                .map(|(parent, name)| (parent.to_string(), name.to_string())),
        })
    }
}

/// The words a condition in Luau starts with.
const LUAU_STARTS: &[&str] = &[
    "Enum",
    "Workspace",
    "_G",
    "bit32",
    "buffer",
    "coroutine",
    "debug",
    "do",
    "false",
    "for",
    "function",
    "game",
    "if",
    "local",
    "math",
    "nil",
    "os",
    "p1",
    "p2",
    "p3",
    "p4",
    "p5",
    "p6",
    "p7",
    "p8",
    "plugin",
    "repeat",
    "return",
    "script",
    "shared",
    "string",
    "table",
    "task",
    "true",
    "utf8",
    "vector",
    "while",
    "workspace",
];

const COMPARISONS: [char; 5] = ['=', '~', '<', '>', '!'];

/// `text` at each `separator` that another path follows: a label may hold the
/// word too.
fn split_paths<'a>(text: &'a str, separator: &str) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let mut from = 0;
    for (at, _) in text.match_indices(separator) {
        let rest = &text[at + separator.len()..];
        let path_follows = rest.trim_start().starts_with("not ")
            || rest
                .split_whitespace()
                .take(2)
                .any(|word| word.contains(['.', '@', '=', '<', '>', '~']));
        if path_follows {
            parts.push(&text[from..at]);
            from = at + separator.len();
        }
    }
    parts.push(&text[from..]);
    parts
}

/// Whether a condition is written in paths, which a client reads from its
/// screen, and not in Luau: `Trade.Window`, `not Trade.Window`,
/// `Trade.Ask.Text~="" and me@Coins>=50`, `Menu.Play|Menu.Resume`.
pub(crate) fn screen_condition(condition: &str) -> bool {
    let mut parts = condition
        .split('|')
        .flat_map(|alternative| split_paths(alternative, " or "))
        .flat_map(|alternative| split_paths(alternative, " and "));
    parts.all(|part| {
        let part = part.trim();
        let part = part.strip_prefix("not ").unwrap_or(part).trim_start();
        let (path, value) = part
            .find(COMPARISONS)
            .map_or((part, ""), |at| part.split_at(at));
        let value = value.trim_start_matches(COMPARISONS).trim();
        let root = path
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .next()
            .unwrap_or_default();
        let named = root.starts_with(|c: char| c.is_alphabetic() || c == '_')
            || path
                .strip_prefix('#')
                .is_some_and(|id| id.starts_with(|c: char| c.is_ascii_digit()));
        named
            && (!LUAU_STARTS.contains(&root) || path.contains('@') || path.contains("::"))
            && (!path.contains(" or ") || path.contains("::"))
            && !path
                .replace("::", "")
                .contains(['(', ')', '{', '}', '"', '\'', ':', '+', '*', '/', '\n'])
            && (value.starts_with(['"', '\''])
                || value.starts_with("Enum.")
                || value.parse::<f64>().is_ok()
                || !value.contains(['(', ')', '.', '\n']))
    })
}

/// The client a condition has to run on, by name or number: the one whose
/// PlayerGui it looks into, or the first when it is written in paths or reads
/// LocalPlayer.
pub(crate) fn condition_client(condition: &str) -> Option<String> {
    if screen_condition(condition) {
        return Some("1".to_string());
    }
    static NEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"\bPlayerGui\b(?:["']\s*(?:,\s*[\w.]+\s*)?)?[)\]\s]*([A-Za-z]+|[~=]=|[^\s\w]?)"#,
        )
        .expect("valid PlayerGui pattern")
    });
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:^|[^\w.:])p([1-8])\s*[.:]\s*(?:(?:FindFirst|WaitFor)Child(?:OfClass|WhichIsA)?\(\s*["'])?PlayerGui\b"#)
            .expect("valid player number pattern")
    });
    static OWNER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"\bPlayers(?:\.|\[\s*["']|:(?:FindFirst|WaitFor)Child\(\s*["'])(\w+)["'\])\s]*[.:]\s*(?:(?:FindFirst|WaitFor)Child(?:OfClass|WhichIsA)?\(\s*["'])?PlayerGui\b"#,
        )
        .expect("valid player pattern")
    });
    let looks_in = NEXT
        .captures_iter(condition)
        .any(|found| !matches!(&found[1], "" | "~=" | "==" | "and" | "or" | "then" | ","));
    if !looks_in && !condition.contains("LocalPlayer") {
        return None;
    }
    Some(
        OWNER
            .captures(condition)
            .or_else(|| NUMBER.captures(condition))
            .map(|found| found[1].to_string())
            .filter(|name| name != "LocalPlayer")
            .unwrap_or_else(|| "1".to_string()),
    )
}

/// The parent's class and full name and the child's name in a Luau error about
/// a missing member.
pub(super) fn missing_member(error: &str) -> Option<(String, String, String)> {
    let (name, owner) = error.split_once(" is not a valid member of ")?;
    let (class, path) = owner.split_once('"')?;
    let (path, _) = path.rsplit_once('"')?;
    Some((
        class.trim().to_string(),
        path.to_string(),
        name.rsplit(": ").next()?.to_string(),
    ))
}

/// The names a body indexes with the key of an "attempt to index nil" error
/// and never declares or assigns. `p2` is no such name: he may still join.
pub(super) fn undeclared_names(body: &str, error: &str) -> Vec<String> {
    let Some((_, key)) = error.split_once("attempt to index nil with '") else {
        return Vec::new();
    };
    let key = regex::escape(key.split('\'').next().unwrap_or_default());
    let mut names = Regex::new(&format!(
        r"(?:^|[^\w.:])([A-Za-z_]\w*)\s*[.:]\s*{key}(?:\W|$)"
    ))
    .map(|read| {
        read.captures_iter(body)
            .map(|found| found[1].to_string())
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();
    names.retain(|name| {
        !matches!(name.as_bytes(), b"me" | [b'p', b'1'..=b'8'])
            && Regex::new(&format!(
                r"\b(?:local|for|function)\b[^=]*\b{name}\b|\b{name}\b\s*(?:=[^=]|,)"
            ))
            .is_ok_and(|declared| !declared.is_match(body))
    });
    names
}

/// Whether an error comes from the expression itself, whatever the game does.
pub(super) fn always_fails(error: &str) -> bool {
    static FIXED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"is not a valid member of "Enum|is not a valid Service name|lacking capability|attempt to (?:compare|perform arithmetic|concatenate|call) .*\b(?:Instance|Vector[23]|CFrame|EnumItem|Color3|UDim2?)\b"#,
        )
        .expect("valid error pattern")
    });
    FIXED.is_match(error) && !error.contains("nil")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_names_the_operand_the_element_and_the_child_that_stop_a_wait() {
        let lua = mlua::Lua::new();
        lua.load(
            r#"
            local function object(class, name, parent, props)
                local made = props or {}
                made.path = if parent then parent.path .. '.' .. name else name
                made.GetFullName = function() return made.path end
                made.IsA = function(_, asked) return asked == class end
                made.FindFirstAncestorOfClass = function(_, asked) return string.find(made.path, asked, 1, true) ~= nil end
                made.FindFirstChild = function(self, child) return rawget(self, child) end
                if parent then parent[name] = made end
                return made
            end
            workspace = object('Workspace', 'Workspace')
            object('Folder', 'Lobby', workspace)
            gui = object('PlayerGui', 'PlayerGui', object('Player', 'Ann', object('Players', 'Players')))
            local news = object('GuiObject', 'News', object('LayerCollector', 'Main', gui), { Visible = false })
            object('TextLabel', 'Title', news, { Text = { Size = 4 } })
            "#,
        )
        .exec()
        .unwrap();
        let look = |condition: &str| {
            let parts = ConditionParts::of(condition).unwrap();
            let results: mlua::Table = lua
                .load(format!(
                    "return table.pack((function()\n{}\nend)())",
                    parts.probe()
                ))
                .eval()
                .unwrap();
            let results = (1..=6)
                .map(|index| match results.get::<mlua::Value>(index).unwrap() {
                    mlua::Value::Table(table) => table.get::<String>("path").map_or_else(
                        |_| {
                            serde_json::json!([
                                table.get::<String>(1).unwrap(),
                                table.get::<String>(2).unwrap()
                            ])
                        },
                        |path| serde_json::json!({ "path": path }),
                    ),
                    value => serde_json::to_value(value).unwrap(),
                })
                .collect::<Vec<_>>();
            parts.stopped_at(&results)
        };
        let plain = look("return (gui.Main.News.Visible\n)").unwrap();
        assert_eq!(plain.said, None);
        assert_eq!(plain.element.as_deref(), Some("Main.News"));
        assert_eq!(plain.missing, None);
        let deep =
            look("local main = gui.Main return workspace.Lobby and main.News.Title.Text.Size == 5")
                .unwrap();
        assert_eq!(
            deep.said.as_deref(),
            Some(
                "`main.News.Title.Text.Size == 5` does not hold: `main.News.Title.Text.Size` is 4"
            )
        );
        assert_eq!(deep.element.as_deref(), Some("Main.News"));
        let ads = Some(("Workspace.Lobby".to_string(), "Rewarded Ads".to_string()));
        for condition in [
            "return workspace.Lobby:FindFirstChild(\"Rewarded Ads\") ~= nil",
            "local ads = workspace.Lobby:FindFirstChild('Rewarded Ads', true) return ads and ads.Open",
        ] {
            let lookup = look(condition).unwrap();
            assert_eq!(lookup.missing, ads, "{condition}");
            assert_eq!(lookup.element, None);
        }
        assert!(look("return workspace.Lobby ~= nil").is_none());
    }

    #[test]
    fn a_condition_in_paths_is_read_from_a_client() {
        for condition in [
            "Trade.Window",
            "MainMenu",
            "not Trade.Window",
            "Trade.Window.Countdown.Text~=\"\"",
            "Trade.Ask.Text ~= 'a (b)' and LocalPlayer@Coins >= 50",
            "Trade.Window or not Trade.Ask and me@Coins >= 50",
            "me.leaderstats.Coins >= 5",
            "Trade::This or that",
            "Trade.Ask.Text~\"won and lost\"",
            "Menu.Play|Menu.Resume",
            "Menu::Terms and Conditions",
            "Shop.List.Row[2].Price.Text=1.5",
            "Shop.List.Visible == true",
            "Workspace.Door@Open",
            "Players.LocalPlayer.leaderstats.Coins > 10",
            "Shop.Buy.AutomaticSize=Enum.AutomaticSize.XY",
        ] {
            assert!(screen_condition(condition), "{condition}");
            assert_eq!(condition_client(condition).as_deref(), Some("1"));
        }
        for condition in [
            "workspace.Door.Open.Value",
            "workspace:GetAttribute('Ready') ~= nil",
            "game.Players.LocalPlayer.PlayerGui.Main.Shop.Visible",
            "local gui = Main return gui.Shop.Visible",
            "return Main.Shop",
            "Players:GetPlayers()[1] ~= nil",
            "Trade.Window and workspace.Door.Open.Value",
            "Trade.Window or workspace.Door.Open.Value",
            "p2.PlayerGui.Main.Shop.Visible",
            "#game.Players:GetPlayers() > 1",
            "ready()",
            "true",
            "30s",
        ] {
            assert!(!screen_condition(condition), "{condition}");
        }
    }

    #[test]
    fn a_condition_that_looks_into_a_player_gui_belongs_to_that_client() {
        for (condition, client) in [
            ("game.Players.LocalPlayer.PlayerGui.Main.Shop.Visible", "1"),
            ("game.Players.LocalPlayer:GetAttribute('Ready')", "1"),
            (
                "game.Players:GetPlayers()[1].PlayerGui.Main.Shop.Visible",
                "1",
            ),
            ("game.Players.Ann.PlayerGui.Main.Shop.Visible", "Ann"),
            ("me.PlayerGui.Main.Shop.Visible", "1"),
            ("p2.PlayerGui.Main.Shop.Visible", "2"),
            (
                "game.Players['Ann']:WaitForChild('PlayerGui', 5).Main.Shop.Visible",
                "Ann",
            ),
            (
                "game.Players:FindFirstChild(\"Ann\").PlayerGui:FindFirstChild('Main')",
                "Ann",
            ),
            (
                "local gui = game.Players.Ann.PlayerGui return gui.Main.Enabled",
                "Ann",
            ),
        ] {
            assert_eq!(
                condition_client(condition).as_deref(),
                Some(client),
                "{condition}"
            );
        }
        for condition in [
            "workspace.Door.Open.Value",
            "game.Players.Ann:FindFirstChild('PlayerGui')",
            "game.Players.Ann:FindFirstChild('PlayerGui') ~= nil and shared.Ready",
            "game.Players.Ann:FindFirstChildOfClass(\"PlayerGui\") and workspace.Door",
        ] {
            assert_eq!(condition_client(condition), None, "{condition}");
        }
    }

    #[test]
    fn only_what_no_game_changes_makes_an_error_last() {
        let missing = |error| missing_member(error).unwrap();
        assert_eq!(
            missing(
                "ServerScriptService.Runner_3:45: Buy Button is not a valid member of Folder \"Workspace.Lobby\""
            ),
            (
                "Folder".to_string(),
                "Workspace.Lobby".to_string(),
                "Buy Button".to_string()
            )
        );
        let names = |body: &str| {
            undeclared_names(body, "Runner:3: attempt to index nil with 'LocalPlayer'")
        };
        assert_eq!(names("return (Players.LocalPlayer.Name\n)"), ["Players"]);
        assert_eq!(names("return (not Players:LocalPlayer())"), ["Players"]);
        for body in [
            "local Players = shared.Players return Players.LocalPlayer",
            "local Players: any = shared.Players return Players.LocalPlayer",
            "local function first(Players) return Players.LocalPlayer end return first(nil)",
            "Players = shared.Players return Players.LocalPlayer",
            "return shared.Players.LocalPlayer",
            "return Players.LocalPlayers",
            "return p2.LocalPlayer",
        ] {
            assert!(names(body).is_empty(), "{body}");
        }
        for error in [
            "Leg is not a valid member of \"Enum.Material\"",
            "'Player' is not a valid Service name",
            "The current thread cannot access 'Source' (lacking capability Plugin)",
            "attempt to compare number < Vector3",
        ] {
            assert!(always_fails(error), "{error}");
        }
        for error in [
            "attempt to compare nil < number",
            "attempt to perform arithmetic (add) on nil and Vector3",
            "attempt to compare string < number",
            "Lobby is not a valid member of Workspace \"Workspace\"",
        ] {
            assert!(!always_fails(error), "{error}");
        }
    }
}
