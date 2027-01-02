//! What the names in a script mean: its locals with where they are used, its
//! functions and the calls it makes, and the names nothing defines.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;

use full_moon::ast;
use full_moon::ast::punctuated::Punctuated;
use full_moon::node::Node;
use full_moon::tokenizer::{TokenReference, TokenType};
use full_moon::visitors::Visitor;

use crate::project::unit_tests::is_test;

/// The names Luau and Roblox give every script.
const GIVEN: &str = "_G _VERSION assert collectgarbage error gcinfo getfenv getmetatable ipairs loadstring \
newproxy next pairs pcall print rawequal rawget rawlen rawset require select setfenv setmetatable tonumber \
tostring type typeof unpack xpcall ypcall bit32 buffer coroutine debug integer math os string table task \
utf8 vector game Game workspace Workspace script shared plugin delay Delay spawn Spawn wait Wait tick time \
elapsedTime ElapsedTime settings UserSettings stats Stats version Version warn printidentity \
PluginManager DebuggerManager AdReward Axes BrickColor CatalogSearchParams CFrame Color3 ColorSequence \
ColorSequenceKeypoint Content DateTime DockWidgetPluginGuiInfo Enum Faces FloatCurveKey Font Instance \
NumberRange NumberSequence NumberSequenceKeypoint OpenCloudContext OverlapParams Path2DControlPoint \
PathWaypoint PhysicalProperties PluginDrag Random Ray RaycastParams Rect Region3 Region3int16 \
RotationCurveKey Secret SecurityCapabilities SharedTable TweenInfo UDim UDim2 ValueCurveKey Vector2 \
Vector2int16 Vector3 Vector3int16";

/// A local, a parameter or a loop variable.
pub(super) struct Definition {
    pub(super) name: String,
    pub(super) start: usize,
    /// The bytes of the value it is given where it is defined.
    pub(super) value: Option<Range<usize>>,
    /// The function it is a local or a parameter of.
    pub(super) function: Option<usize>,
    /// Outside every function and block.
    pub(super) top: bool,
}

/// A name where a value is read or given, or with neither the module a type is
/// from; what else a type names is none.
pub(super) struct Use {
    pub(super) name: String,
    pub(super) start: usize,
    pub(super) line: usize,
    pub(super) definition: Option<usize>,
    pub(super) reads: bool,
    pub(super) writes: bool,
}

pub(super) struct Function {
    /// From its `function` or `local` through its `end`.
    pub(super) bytes: Range<usize>,
    pub(super) lines: (usize, usize),
    pub(super) around: Option<usize>,
    /// `f`, `T.f` for `T:f`, or the text a value is given to.
    pub(super) name: Option<String>,
    /// Whether it has a parameter.
    pub(super) takes: bool,
}

/// One call: `Remotes.Buy.OnServerEvent:Connect(f)` has that text up to the
/// arguments as its `callee`.
pub(super) struct Call {
    pub(super) bytes: Range<usize>,
    pub(super) callee: Range<usize>,
    pub(super) lines: (usize, usize),
    /// The use its first name is.
    pub(super) root: Option<usize>,
    pub(super) arguments: Vec<Range<usize>>,
    /// Nothing takes what it returns.
    pub(super) dropped: bool,
    /// All it returns is taken, not the first value alone: `f(g())`.
    pub(super) open: bool,
    pub(super) function: Option<usize>,
}

/// `T.f = value`.
pub(super) struct Given {
    pub(super) target: Range<usize>,
    pub(super) value: Range<usize>,
    pub(super) line: usize,
}

#[derive(Default)]
pub(super) struct Names {
    pub(super) definitions: Vec<Definition>,
    pub(super) uses: Vec<Use>,
    pub(super) functions: Vec<Function>,
    pub(super) calls: Vec<Call>,
    pub(super) given: Vec<Given>,
    /// The `while` and `repeat` loops.
    pub(super) loops: Vec<Range<usize>>,
    /// The statements outside every function and block.
    pub(super) statements: Vec<Range<usize>>,
    scopes: Vec<HashMap<String, usize>>,
    around: Vec<usize>,
    /// The loop variables a block begins with, by the block's first byte.
    of_loops: HashMap<usize, Vec<TokenReference>>,
    /// The blocks whose locals the `until` after them reads too.
    until: HashSet<usize>,
    written: HashSet<usize>,
    /// The first byte and the name of functions not visited yet, by their
    /// `function`.
    named: HashMap<usize, (usize, Option<String>)>,
    of_table: bool,
    dropped: Option<usize>,
    /// The first bytes of the calls all of whose values are taken.
    open: HashSet<usize>,
    in_type_function: usize,
}

fn text(token: &TokenReference) -> String {
    token.token().to_string()
}

fn start(token: &TokenReference) -> usize {
    token.token().start_position().bytes()
}

pub(super) fn bytes(node: &impl Node) -> Range<usize> {
    let first = node.start_position().map_or(0, |at| at.bytes());
    first..node.end_position().map_or(first, |at| at.bytes())
}

fn lines(node: &impl Node) -> (usize, usize) {
    let first = node.start_position().map_or(0, |at| at.line());
    (first, node.end_position().map_or(first, |at| at.line()))
}

fn variable(token: &TokenReference) -> bool {
    matches!(token.token().token_type(), TokenType::Identifier { .. })
}

impl Names {
    fn define(&mut self, token: &TokenReference, value: Option<Range<usize>>) {
        self.define_named(text(token), start(token), value);
    }

    fn define_named(&mut self, name: String, start: usize, value: Option<Range<usize>>) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.clone(), self.definitions.len());
        }
        self.definitions.push(Definition {
            name,
            start,
            value,
            function: self.around.last().copied(),
            top: self.scopes.len() == 1,
        });
    }

    /// Has the values hold the `]` of an index they end in, before which
    /// full_moon ends it.
    fn close_indexes(&mut self, source: &str) {
        let values = self
            .definitions
            .iter_mut()
            .filter_map(|it| it.value.as_mut());
        let given = self.given.iter_mut();
        let given = given.flat_map(|given| [&mut given.target, &mut given.value]);
        let taken = self.calls.iter_mut().flat_map(|call| &mut call.arguments);
        for value in values.chain(given).chain(taken) {
            while source[value.end..].trim_start().starts_with(']') {
                value.end = source.len() - source[value.end..].trim_start().len() + 1;
            }
        }
    }

    fn note(&mut self, token: &TokenReference, reads: bool, writes: bool) {
        if self.in_type_function > 0 || !variable(token) {
            return;
        }
        let name = text(token);
        let mut scopes = self.scopes.iter().rev();
        self.uses.push(Use {
            definition: scopes.find_map(|scope| scope.get(&name).copied()),
            name,
            start: start(token),
            line: token.token().start_position().line(),
            reads,
            writes,
        });
    }

    fn name_function(&mut self, function: &TokenReference, first: usize, name: Option<String>) {
        self.named.insert(start(function), (first, name));
    }

    fn name_values<T>(
        &mut self,
        names: impl Iterator<Item = T>,
        values: &Punctuated<ast::Expression>,
        name: impl Fn(T) -> String,
    ) {
        for (target, value) in names.zip(values.iter()) {
            if let ast::Expression::Function(function) = value {
                let token = function.function_token();
                self.name_function(token, start(token), Some(name(target)));
            }
        }
    }

    fn define_values(
        &mut self,
        names: &Punctuated<TokenReference>,
        values: &Punctuated<ast::Expression>,
    ) {
        let mut values = values.iter();
        for name in names {
            self.define(name, values.next().map(bytes));
        }
    }

    fn begin_function(&mut self, body: &ast::FunctionBody) {
        let (open, _) = body.parameters_parentheses().tokens();
        let before = self.named.keys().filter(|at| **at <= start(open)).max();
        let (first, name) = match before.copied() {
            Some(at) => self.named.remove(&at).unwrap_or((at, None)),
            None => (start(open), None),
        };
        let first_line = open.token().start_position().line();
        self.functions.push(Function {
            bytes: first..body.end_token().token().end_position().bytes(),
            lines: (first_line, body.end_token().token().end_position().line()),
            around: self.around.last().copied(),
            name,
            takes: !body.parameters().is_empty(),
        });
        self.around.push(self.functions.len() - 1);
        self.scopes.push(HashMap::new());
        if std::mem::take(&mut self.of_table) {
            self.define_named("self".to_string(), start(open), None);
        }
        for parameter in body.parameters() {
            if let ast::Parameter::Name(name) = parameter {
                self.define(name, None);
            }
        }
    }

    /// Whether the script gives this name a meaning of its own anywhere.
    pub(super) fn redefines(&self, name: &str) -> bool {
        let mut set = self.uses.iter().filter(|used| used.writes);
        self.definitions.iter().any(|defined| defined.name == name)
            || set.any(|used| used.name == name)
    }

    /// Whether anything but its definition gives a local a value.
    pub(super) fn is_set_again(&self, definition: usize) -> bool {
        let mut uses = self.uses.iter();
        uses.any(|used| used.writes && used.definition == Some(definition))
    }

    /// Notes the last of some values where every value a call there returns
    /// is taken.
    fn note_open(&mut self, last: Option<&ast::Expression>) {
        if let Some(call @ ast::Expression::FunctionCall(_)) = last {
            self.open.insert(bytes(call).start);
        }
    }

    fn note_open_for(&mut self, names: usize, values: &Punctuated<ast::Expression>) {
        self.note_open(values.iter().last().filter(|_| values.len() < names));
    }

    pub(super) fn holding(&self, at: usize) -> Option<usize> {
        let holding = |function: &&Function| function.bytes.contains(&at);
        let around = self.functions.iter().filter(holding);
        let inner = around.min_by_key(|function| function.bytes.len())?;
        self.functions
            .iter()
            .position(|function| std::ptr::eq(function, inner))
    }

    /// The function that starts where `value` does, past parentheses.
    pub(super) fn function_at(&self, source: &str, value: &Range<usize>) -> Option<usize> {
        let text = &source[value.clone()];
        let start = value.start + text.len() - text.trim_start_matches(['(', ' ']).len();
        (self.functions.iter()).position(|function| function.bytes.start == start)
    }
}

impl Names {
    /// Notes the calls of `whole`, a call or something read of what one
    /// returns: `game:GetService("Players").LocalPlayer`.
    fn note_calls<'a>(
        &mut self,
        whole: &impl Node,
        prefix: &ast::Prefix,
        suffixes: impl Iterator<Item = &'a ast::Suffix>,
    ) {
        let (from, line) = (bytes(whole).start, lines(whole).0);
        let is_statement = self.dropped.take_if(|at| *at == from).is_some();
        let is_open = self.open.remove(&from);
        let named = matches!(prefix, ast::Prefix::Name(_));
        let mut suffixes = suffixes.peekable();
        while let Some(suffix) = suffixes.next() {
            let ast::Suffix::Call(call) = suffix else {
                continue;
            };
            let arguments = match call {
                ast::Call::AnonymousCall(arguments) => arguments,
                ast::Call::MethodCall(method) => method.args(),
                _ => continue,
            };
            let taken = match arguments {
                ast::FunctionArgs::Parentheses { arguments, .. } => {
                    arguments.iter().map(bytes).collect()
                }
                arguments => vec![bytes(arguments)],
            };
            self.calls.push(Call {
                bytes: from..bytes(suffix).end,
                callee: from..bytes(arguments).start,
                lines: (line, lines(suffix).1),
                // The prefix is visited after this and is the next use.
                root: named.then_some(self.uses.len()),
                arguments: taken,
                dropped: is_statement && suffixes.peek().is_none(),
                open: is_open && suffixes.peek().is_none(),
                function: self.around.last().copied(),
            });
        }
    }
}

impl Visitor for Names {
    fn visit_block(&mut self, block: &ast::Block) {
        self.scopes.push(HashMap::new());
        let start = block.start_position().map(|at| at.bytes());
        for name in start
            .and_then(|start| self.of_loops.remove(&start))
            .into_iter()
            .flatten()
        {
            self.define(&name, None);
        }
        if self.scopes.len() == 1 {
            self.statements = block.stmts().map(bytes).collect();
            self.statements.extend(block.last_stmt().map(bytes));
        }
    }

    fn visit_block_end(&mut self, block: &ast::Block) {
        let start = block.start_position().map(|at| at.bytes());
        if self.scopes.len() > 1 && !start.is_some_and(|start| self.until.contains(&start)) {
            self.scopes.pop();
        }
    }

    fn visit_repeat(&mut self, repeat: &ast::Repeat) {
        let block = repeat.block().start_position();
        self.until.extend(block.map(|at| at.bytes()));
        self.loops.push(bytes(repeat));
    }

    fn visit_repeat_end(&mut self, repeat: &ast::Repeat) {
        if let Some(block) = repeat.block().start_position() {
            self.until.remove(&block.bytes());
            self.scopes.pop();
        }
    }

    fn visit_while(&mut self, node: &ast::While) {
        self.loops.push(bytes(node));
    }

    fn visit_generic_for(&mut self, node: &ast::GenericFor) {
        self.note_open(node.expressions().iter().last());
        if let Some(block) = node.block().start_position() {
            let names = node.names().iter().cloned();
            self.of_loops.insert(block.bytes(), names.collect());
        }
    }

    fn visit_numeric_for(&mut self, node: &ast::NumericFor) {
        if let Some(block) = node.block().start_position() {
            let name = node.index_variable().clone();
            self.of_loops.insert(block.bytes(), vec![name]);
        }
    }

    fn visit_function_args(&mut self, node: &ast::FunctionArgs) {
        if let ast::FunctionArgs::Parentheses { arguments, .. } = node {
            self.note_open(arguments.iter().last());
        }
    }

    fn visit_return(&mut self, node: &ast::Return) {
        self.note_open(node.returns().iter().last());
    }

    fn visit_table_constructor(&mut self, node: &ast::TableConstructor) {
        if let Some(ast::Field::NoKey(last)) = node.fields().iter().last() {
            self.note_open(Some(last));
        }
    }

    fn visit_local_assignment(&mut self, node: &ast::LocalAssignment) {
        self.note_open_for(node.names().len(), node.expressions());
        self.name_values(node.names().iter(), node.expressions(), text);
    }

    fn visit_local_assignment_end(&mut self, node: &ast::LocalAssignment) {
        self.define_values(node.names(), node.expressions());
    }

    fn visit_const_assignment(&mut self, node: &ast::luau::ConstAssignment) {
        self.note_open_for(node.names().len(), node.expressions());
        self.name_values(node.names().iter(), node.expressions(), text);
    }

    fn visit_const_assignment_end(&mut self, node: &ast::luau::ConstAssignment) {
        self.define_values(node.names(), node.expressions());
    }

    fn visit_local_function(&mut self, node: &ast::LocalFunction) {
        self.define(node.name(), Some(bytes(node)));
        let first = start(node.local_token());
        self.name_function(node.function_token(), first, Some(text(node.name())));
    }

    fn visit_const_function(&mut self, node: &ast::luau::ConstFunction) {
        self.define(node.name(), Some(bytes(node)));
        let first = start(node.const_token());
        self.name_function(node.function_token(), first, Some(text(node.name())));
    }

    fn visit_function_declaration(&mut self, node: &ast::FunctionDeclaration) {
        let name = node.name();
        let names = name.names().iter().chain(name.method_name());
        let names = names.map(text).collect::<Vec<_>>();
        if let Some(first) = name.names().iter().next() {
            self.note(first, names.len() > 1, names.len() == 1);
        }
        self.of_table = name.method_name().is_some();
        let token = node.function_token();
        self.name_function(token, start(token), Some(names.join(".")));
    }

    fn visit_anonymous_function(&mut self, node: &ast::AnonymousFunction) {
        let token = node.function_token();
        let at = start(token);
        self.named.entry(at).or_insert((at, None));
    }

    fn visit_function_body(&mut self, body: &ast::FunctionBody) {
        self.begin_function(body);
    }

    fn visit_function_body_end(&mut self, _: &ast::FunctionBody) {
        self.scopes.pop();
        self.around.pop();
    }

    fn visit_type_function(&mut self, _: &ast::luau::TypeFunction) {
        self.in_type_function += 1;
    }

    fn visit_type_function_end(&mut self, _: &ast::luau::TypeFunction) {
        self.in_type_function -= 1;
    }

    fn visit_assignment(&mut self, node: &ast::Assignment) {
        let targets = || node.variables().iter();
        self.note_open_for(node.variables().len(), node.expressions());
        for target in targets() {
            if let ast::Var::Name(name) = target {
                self.written.insert(start(name));
            }
        }
        self.name_values(targets(), node.expressions(), |target| {
            target.to_string().trim().to_string()
        });
        let line = lines(node).0;
        for (target, value) in targets().zip(node.expressions()) {
            self.given.push(Given {
                target: bytes(target),
                value: bytes(value),
                line,
            });
        }
    }

    fn visit_compound_assignment(&mut self, node: &ast::CompoundAssignment) {
        if let ast::Var::Name(name) = node.lhs() {
            self.note(name, true, true);
        }
    }

    fn visit_var(&mut self, node: &ast::Var) {
        if let ast::Var::Name(name) = node {
            let writes = self.written.remove(&start(name));
            self.note(name, !writes, writes);
        }
    }

    fn visit_prefix(&mut self, node: &ast::Prefix) {
        if let ast::Prefix::Name(name) = node {
            self.note(name, true, false);
        }
    }

    fn visit_type_info(&mut self, node: &ast::luau::TypeInfo) {
        if let ast::luau::TypeInfo::Module { module, .. } = node {
            self.note(module, false, false);
        }
    }

    fn visit_stmt(&mut self, node: &ast::Stmt) {
        if let ast::Stmt::FunctionCall(call) = node {
            self.dropped = Some(bytes(call).start);
        }
    }

    fn visit_function_call(&mut self, node: &ast::FunctionCall) {
        self.note_calls(node, node.prefix(), node.suffixes());
    }

    fn visit_var_expression(&mut self, node: &ast::VarExpression) {
        self.note_calls(node, node.prefix(), node.suffixes());
    }
}

/// The names of a script; `None` where it does not parse.
pub(super) fn names(source: &str) -> Option<Names> {
    with_names(source, |names| names)
}

/// What `work` makes of the names of a script, on a stack that parsing more
/// of it fits; `None` where the script does not parse.
pub(super) fn with_names<T: Send>(source: &str, work: impl FnOnce(Names) -> T + Send) -> Option<T> {
    mlua::chunk::Compiler::new().compile(source).ok()?;
    let read = crate::studio::automation::on_luau_parser_stack(|| {
        let mut names = Names::default();
        {
            let parsed = crate::studio::automation::parse_compiled_luau(source);
            if !parsed.errors().is_empty() {
                return None;
            }
            names.visit_ast(parsed.ast());
        }
        names.close_indexes(source);
        Some(work(names))
    });
    read.ok().flatten()
}

/// A global of a script: the lines that read it, and whether one sets it.
#[derive(Default)]
pub(crate) struct Global {
    read: Vec<usize>,
    set: bool,
}

/// The globals of a script by their names.
pub(crate) type Globals = BTreeMap<String, Global>;

/// The globals of a script. They stand in what Luau compiles it
/// to, which takes a fraction of the time `names` does. `None` where it does
/// not compile, or to a format this does not know.
pub(crate) fn globals(source: &str) -> Option<Globals> {
    const FORMAT: [u8; 2] = [7, 3];
    const GET_GLOBAL: u8 = 7;
    const SET_GLOBAL: u8 = 8;
    let compiler = mlua::chunk::Compiler::new()
        .set_optimization_level(0)
        .set_debug_level(1);
    let compiled = compiler.compile(source).ok()?;
    let mut code = Compiled(&compiled);
    if code.take(2)? != FORMAT {
        return None;
    }
    let texts = (0..code.number()?).map(|_| code.counted(1));
    let texts = texts.collect::<Option<Vec<_>>>()?;
    while code.byte()? != 0 {
        code.number()?;
    }
    let mut globals = Globals::new();
    for _ in 0..code.number()? {
        let _registers_and_flags = code.take(5)?;
        let _types = code.counted(1)?;
        let instructions = code.counted(4)?.chunks_exact(4);
        let count = instructions.len();
        let constants = (0..code.number()?).map(|_| code.constant());
        let constants = constants.collect::<Option<Vec<_>>>()?;
        for _function_in_it in 0..code.number()? {
            code.number()?;
        }
        let _line_and_name = (code.number()?, code.number()?);
        let lines = code.lines(count)?;
        let _no_locals = code.byte().filter(|locals| *locals == 0)?;
        let mut instructions = instructions.zip(lines);
        while let Some((instruction, line)) = instructions.next() {
            // These are followed by a number of their own.
            if !matches!(instruction[0], 7 | 8 | 12 | 15 | 16 | 20 | 27..=32 | 53 | 55 | 58 | 60 | 66 | 74 | 75 | 77..=80)
            {
                continue;
            }
            let (number, _) = instructions.next()?;
            if ![GET_GLOBAL, SET_GLOBAL].contains(&instruction[0]) {
                continue;
            }
            let number = u32::from_le_bytes(number.try_into().ok()?);
            let text = (*constants.get(number as usize)?)?.checked_sub(1)?;
            let name = std::str::from_utf8(texts.get(text)?).ok()?;
            let global = globals.entry(name.to_owned()).or_default();
            match instruction[0] {
                GET_GLOBAL => global.read.push(line),
                _ => global.set = true,
            }
        }
    }
    for global in globals.values_mut() {
        global.read.sort_unstable();
        global.read.dedup();
    }
    Some(globals)
}

/// What is left to read of a compiled script.
struct Compiled<'a>(&'a [u8]);

impl<'a> Compiled<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, left) = self.0.split_at_checked(count)?;
        self.0 = left;
        Some(taken)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|taken| taken[0])
    }

    fn number(&mut self) -> Option<usize> {
        let mut number = 0;
        for shift in (0..32).step_by(7) {
            let byte = self.byte()?;
            number |= usize::from(byte & 127) << shift;
            if byte < 128 {
                return Some(number);
            }
        }
        None
    }

    /// As many items of `size` bytes as the number before them says.
    fn counted(&mut self, size: usize) -> Option<&'a [u8]> {
        let count = self.number()?;
        self.take(count.checked_mul(size)?)
    }

    /// The line of each of `count` instructions: its distance from the line
    /// its span of them starts from, as what that adds to the one before.
    fn lines(&mut self, count: usize) -> Option<Vec<usize>> {
        let _has_lines = self.byte().filter(|has| *has == 1)?;
        let span = u32::from(self.byte()?);
        let distances = self.take(count)?;
        let spans = (count.checked_sub(1)?).checked_shr(span)? + 1;
        let (mut line, mut distance) = (0, 0u8);
        let starts = self.take(spans * 4)?.chunks_exact(4).map(|start| {
            line += i32::from_le_bytes(start.try_into().ok()?);
            Some(line)
        });
        let starts = starts.collect::<Option<Vec<_>>>()?;
        let lines = distances.iter().enumerate().map(|(at, more)| {
            distance = distance.wrapping_add(*more);
            usize::try_from(starts[at >> span] + i32::from(distance)).ok()
        });
        lines.collect()
    }

    /// The place of a text among the texts, from 1; `Some(None)` for a
    /// constant that is none.
    fn constant(&mut self) -> Option<Option<usize>> {
        let size = match self.byte()? {
            0 => 0,
            1 => 1,
            2 => 8,
            3 => return self.number().map(Some),
            4 => 4,
            5 => {
                for _ in 0..self.number()? {
                    self.number()?;
                }
                0
            }
            6 => {
                self.number()?;
                0
            }
            7 => 16,
            8 => {
                for _ in 0..self.number()? {
                    self.number()?;
                    self.take(4)?;
                }
                0
            }
            _ => return None,
        };
        self.take(size).map(|_| None)
    }
}

/// The names a script reads that neither it nor Roblox defines, each with the
/// lines it is read on. A script that sets its environment, or that a test
/// runner gives one, may have any.
pub(super) fn undefined(path: &str, source: &str) -> Vec<(String, Vec<usize>)> {
    undefined_among(path, source, None)
}

/// `undefined` of a script whose globals are known already.
pub(super) fn undefined_among(
    path: &str,
    source: &str,
    known_globals: Option<&Globals>,
) -> Vec<(String, Vec<usize>)> {
    if is_test(Path::new(path)) || source.contains("setfenv") || source.contains("getfenv") {
        return Vec::new();
    }
    static KNOWN: LazyLock<HashSet<&str>> = LazyLock::new(|| GIVEN.split_whitespace().collect());
    let read;
    let globals = match known_globals {
        Some(_) => known_globals,
        None => {
            read = globals(source);
            read.as_ref()
        }
    };
    if let Some(globals) = globals {
        let open = globals.iter();
        let open =
            open.filter(|(name, global)| !global.read.is_empty() && !KNOWN.contains(name.as_str()));
        let mut open = open.collect::<Vec<_>>();
        // What `x += 1` and `x = x + 1` compile to does not tell them apart.
        if open.iter().all(|(_, global)| !global.set) {
            open.sort_by_key(|(_, global)| global.read[0]);
            let open = open.into_iter();
            return open
                .map(|(name, global)| (name.clone(), global.read.clone()))
                .collect();
        }
    }
    let Some(names) = names(source) else {
        return Vec::new();
    };
    let open = names.uses.iter().filter(|name| {
        let is_value = name.reads || name.writes;
        is_value && name.definition.is_none()
    });
    let open = open.collect::<Vec<_>>();
    let set = open.iter().filter(|name| name.writes && !name.reads);
    let set = set.map(|name| name.name.as_str()).collect::<HashSet<_>>();
    let is_known = |name: &str| KNOWN.contains(name) || set.contains(name);
    let mut found: Vec<(String, Vec<usize>)> = Vec::new();
    for name in open.iter().filter(|name| !is_known(&name.name)) {
        match found.iter_mut().find(|(known, _)| *known == name.name) {
            Some((_, lines)) => lines.push(name.line),
            None => found.push((name.name.clone(), vec![name.line])),
        }
    }
    for (_, lines) in &mut found {
        lines.dedup();
    }
    found
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{globals, names, undefined};

    #[test]
    fn the_compiled_script_has_the_globals_its_names_do() {
        let long = (0..300).map(|line| format!("local a{line} = f({line})\n"));
        let long = long.collect::<String>().replace("local a", "t.a") + "\n\n\nreturn g";
        for source in [
            "",
            "print(math.floor(1.5), workspace.Part,\nvector.create(1, 2, 3))",
            "local t = { a = 1,\n[2] = b, c } t.a = d t[1] = t.e\nreturn t:f(g)",
            "local function f(a: number, ...): string?\nreturn a // 2 + h ^ 2, ... end",
            "for i, v in pairs(t) do if i == nil or v == true or v == 1 then\nx = y end end",
            "for i = 1, #n do while p ~= \"a\" do\nq += 1 end end repeat until r < s",
            "local s = `{u}` .. \"v\"\nlocal c = s and w or if z then 1 else 2.5",
            "type A = { b: B } local a: A = nil :: any a = function() return\nA1 end",
            "const a, b = c, { d = 1, e = \"f\" }\nconst function g() return b, h end",
            "game:GetService(\"Players\")\n.PlayerAdded:Connect(function(p)\nk(p, 1, 2, 3) end)",
            &long,
        ] {
            let globals = globals(source).unwrap_or_else(|| panic!("{source}"));
            let mut told = BTreeMap::<String, (Vec<usize>, bool)>::new();
            for name in names(source).unwrap().uses {
                if name.definition.is_none() && (name.reads || name.writes) {
                    let (read, set) = told.entry(name.name.to_string()).or_default();
                    read.extend(name.reads.then_some(name.line));
                    *set |= name.writes;
                }
            }
            for (read, _) in told.values_mut() {
                read.dedup();
            }
            let globals = globals.into_iter();
            let globals = globals.map(|(name, global)| (name, (global.read, global.set)));
            assert_eq!(globals.collect::<BTreeMap<_, _>>(), told, "{source}");
        }
        assert!(globals("local function").is_none());
    }

    #[test]
    fn a_name_is_undefined_where_no_scope_around_it_has_it() {
        for (source, told) in [
            ("local a = b", "b 1"),
            ("local a = a", "a 1"),
            ("local function f() return f, g end", "g 1"),
            ("function f() end f()", ""),
            ("x = 1 print(x)", ""),
            ("x += 1", "x 1"),
            ("do local a = 1 end print(a)", "a 1"),
            (
                "for i, v in next, { v } do print(i, v) end\nprint(i)",
                "v 1, i 2",
            ),
            ("for i = 1, 2 do end return i", "i 1"),
            (
                "repeat local done = f() until done\nprint(done)",
                "f 1, done 2",
            ),
            (
                "local t = {} function t:Buy(n) return self, n end print(self)",
                "self 1",
            ),
            ("local t = { key = 1 } t.other = t.key t.x.y()", ""),
            (
                "type T = { a: Foo } local a: Bar.Baz = 1 :: Qux return a",
                "",
            ),
            ("print(`{coins} of {1}`)\nprint(coins)", "coins 1 2"),
            ("setfenv(1, {}) print(any)", ""),
            ("return function(...) return ... end", ""),
            ("const a, b = c, 1 print(a, b)", "c 1"),
            ("const a = a", "a 1"),
            ("const function f(n) return f, n, g end f()", "g 1"),
            ("type function T(x) return y end\nprint(x)", "x 2"),
        ] {
            let found = undefined("A.luau", source)
                .into_iter()
                .map(|(name, lines)| {
                    let lines = lines.iter().map(usize::to_string);
                    format!("{name} {}", lines.collect::<Vec<_>>().join(" "))
                });
            assert_eq!(found.collect::<Vec<_>>().join(", "), told, "{source}");
        }
        assert!(undefined("A.spec.luau", "describe(it)").is_empty());
    }
}
