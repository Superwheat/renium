//! What an expression of a script gives whatever runs before it: a number or a
//! text, also one made of locals, arithmetic and the functions that put text
//! together.
use std::cell::Cell;
use std::ops::Range;

use full_moon::ast::{self, BinOp, Expression, Prefix, Suffix, UnOp};
use full_moon::tokenizer::{StringLiteralQuoteType, Token, TokenType};

use super::luau_names::{Names, bytes};

/// No id and no word in hiding takes more steps or is longer.
const STEPS: usize = 4096;
const LENGTH: usize = 64 * 1024;
const RETURN: &str = "return ";

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Constant {
    Number(f64),
    /// Each byte is a letter of its own.
    Text(String),
}

impl Constant {
    pub(super) fn number(&self) -> Option<f64> {
        match self {
            Self::Number(number) => Some(*number),
            Self::Text(text) => number(text.trim()),
        }
    }

    pub(super) fn text(self) -> String {
        match self {
            Self::Number(number) => number.to_string(),
            Self::Text(text) => text,
        }
    }
}

fn number(text: &str) -> Option<f64> {
    let text = text.replace('_', "").to_lowercase();
    let digits = |digits: &str, base| u64::from_str_radix(digits, base).ok();
    match (text.strip_prefix("0x"), text.strip_prefix("0b")) {
        (Some(hex), _) => digits(hex, 16).map(|number| number as f64),
        (_, Some(bits)) => digits(bits, 2).map(|number| number as f64),
        _ if text.contains(['i', 'n']) => None,
        _ => text.parse().ok(),
    }
}

/// The text a string of a script spells, and how many of its letters it gives
/// by their codes.
pub(super) fn spelled(token: &Token) -> Option<(String, usize)> {
    let TokenType::StringLiteral {
        literal,
        quote_type,
        ..
    } = token.token_type()
    else {
        return None;
    };
    let (mut text, mut codes) = (String::new(), 0);
    if *quote_type == StringLiteralQuoteType::Brackets {
        return Some((literal.bytes().map(char::from).collect(), codes));
    }
    let mut letters = literal.bytes().map(char::from).peekable();
    while let Some(letter) = letters.next() {
        if letter != '\\' {
            text.push(letter);
            continue;
        }
        let (mut digits, most, base) = match letters.next()? {
            'x' => (String::new(), 2, 16),
            digit @ '0'..='9' => (digit.to_string(), 3, 10),
            'z' => {
                while letters.next_if(char::is_ascii_whitespace).is_some() {}
                continue;
            }
            other => {
                text.push(match other {
                    'n' => '\n',
                    't' => '\t',
                    other => other,
                });
                continue;
            }
        };
        while digits.len() < most && letters.peek().is_some_and(|next| next.is_digit(base)) {
            digits.extend(letters.next());
        }
        codes += 1;
        text.push(char::from(
            u32::from_str_radix(&digits, base).unwrap_or(0) as u8
        ));
    }
    Some((text, codes))
}

/// Reads the constants of one script.
pub(super) struct Constants<'a> {
    source: &'a str,
    names: &'a Names,
    /// Takes a field of a table for what the script gives it, which something
    /// else may change.
    fields: bool,
    steps: Cell<usize>,
}

impl<'a> Constants<'a> {
    pub(super) fn new(source: &'a str, names: &'a Names, fields: bool) -> Self {
        Self {
            source,
            names,
            fields,
            steps: Cell::new(0),
        }
    }

    pub(super) fn at(&self, place: &Range<usize>) -> Option<Constant> {
        self.steps.set(0);
        self.with(place, |read, from| self.value(read, from))
    }

    /// Runs `work` on the expression at `place` and the byte its positions
    /// count from.
    pub(super) fn with<T>(
        &self,
        place: &Range<usize>,
        work: impl FnOnce(&Expression, usize) -> Option<T>,
    ) -> Option<T> {
        self.steps.set(self.steps.get() + 1);
        if self.steps.get() > STEPS {
            return None;
        }
        let text = format!("{RETURN}{}", &self.source[place.clone()]);
        let parsed = crate::studio::automation::parse_compiled_luau(&text);
        let ast::LastStmt::Return(given) = parsed.ast().nodes().last_stmt()? else {
            return None;
        };
        let (true, Some(read)) = (parsed.errors().is_empty(), given.returns().iter().next()) else {
            return None;
        };
        work(read, place.start)
    }

    /// The byte of the script an expression begins at.
    pub(super) fn place(&self, read: &Expression, from: usize) -> usize {
        bytes(read).start + from - RETURN.len()
    }

    /// The value the local named at `at` is given, if it gets no other.
    pub(super) fn given(&self, at: usize) -> Option<Range<usize>> {
        let used = self.names.uses.iter().find(|used| used.start == at)?;
        let definition = used.definition?;
        let is_one = !self.names.is_set_again(definition);
        let value = self.names.definitions[definition].value.clone();
        value.filter(|_| is_one)
    }

    fn value(&self, read: &Expression, from: usize) -> Option<Constant> {
        let first = self.place(read, from);
        match read {
            Expression::Number(token) => number(&token.token().to_string()).map(Constant::Number),
            Expression::String(token) => {
                spelled(token.token()).map(|(text, _)| Constant::Text(text))
            }
            Expression::Parentheses { expression, .. }
            | Expression::TypeAssertion { expression, .. } => self.value(expression, from),
            Expression::UnaryOperator { unop, expression } => {
                let value = self.value(expression, from)?;
                match (unop, value) {
                    (UnOp::Minus(_), value) => Some(Constant::Number(-value.number()?)),
                    (UnOp::Hash(_), Constant::Text(text)) => {
                        Some(Constant::Number(text.chars().count() as f64))
                    }
                    _ => None,
                }
            }
            Expression::BinaryOperator { lhs, binop, rhs } => {
                let (left, right) = (self.value(lhs, from)?, self.value(rhs, from)?);
                if let BinOp::TwoDots(_) = binop {
                    let text = left.text() + &right.text();
                    return (text.len() <= LENGTH).then_some(Constant::Text(text));
                }
                let (left, right) = (left.number()?, right.number()?);
                Some(Constant::Number(match binop {
                    BinOp::Plus(_) => left + right,
                    BinOp::Minus(_) => left - right,
                    BinOp::Star(_) => left * right,
                    BinOp::Slash(_) => left / right,
                    BinOp::DoubleSlash(_) => (left / right).floor(),
                    BinOp::Percent(_) => left - (left / right).floor() * right,
                    BinOp::Caret(_) => left.powf(right),
                    _ => return None,
                }))
            }
            Expression::Var(ast::Var::Name(_)) => {
                let given = self.given(first)?;
                self.with(&given, |read, from| self.value(read, from))
            }
            Expression::Var(ast::Var::Expression(field)) if self.fields => {
                self.field(field, first, from)
            }
            Expression::FunctionCall(call) => self.called(call, from),
            _ => None,
        }
    }

    /// `T.Id` where the script says `T.Id = 5` or `local T = { Id = 5 }`.
    fn field(&self, field: &ast::VarExpression, first: usize, from: usize) -> Option<Constant> {
        let suffixes = field.suffixes().collect::<Vec<_>>();
        let [Suffix::Index(ast::Index::Dot { name, .. })] = suffixes[..] else {
            return None;
        };
        let named = &self.source[first..bytes(field).end + from - RETURN.len()];
        let mut set = self.names.given.iter();
        if let Some(set) = set.find(|set| &self.source[set.target.clone()] == named) {
            return self.with(&set.value, |read, from| self.value(read, from));
        }
        self.with(&self.given(first)?, |read, from| {
            let Expression::TableConstructor(table) = read else {
                return None;
            };
            table.fields().iter().find_map(|held| match held {
                ast::Field::NameKey { key, value, .. }
                    if key.token().to_string() == name.token().to_string() =>
                {
                    self.value(value, from)
                }
                _ => None,
            })
        })
    }

    /// Every value of a table or of a call that takes one apart.
    fn all(&self, read: &Expression, from: usize) -> Option<Vec<Constant>> {
        let first = self.place(read, from);
        match read {
            Expression::TableConstructor(table) => {
                let held = table.fields().iter().map(|held| match held {
                    ast::Field::NoKey(value) => self.value(value, from),
                    _ => None,
                });
                held.collect()
            }
            Expression::Var(ast::Var::Name(_)) => {
                let given = self.given(first)?;
                self.with(&given, |read, from| self.all(read, from))
            }
            Expression::FunctionCall(call) => {
                let (path, arguments) = plain_call(call)?;
                let is_unpack = matches!(&*path, "unpack" | "table.unpack");
                let table = arguments.iter().next().filter(|_| is_unpack)?;
                self.all(table, from)
            }
            _ => None,
        }
    }

    fn called(&self, call: &ast::FunctionCall, from: usize) -> Option<Constant> {
        let one = |given: &Expression| self.value(given, from);
        if let Some((path, arguments)) = plain_call(call) {
            if self.names.redefines(path.split('.').next()?) {
                return None;
            }
            let mut given = Vec::new();
            let between = arguments.iter().nth(1).filter(|_| path == "table.concat");
            if between.is_some_and(|between| one(between) != Some(Constant::Text(String::new()))) {
                return None;
            }
            for argument in arguments {
                match self.all(argument, from) {
                    Some(all) => given.extend(all),
                    None => given.push(one(argument)?),
                }
            }
            return built(&path, given);
        }
        let mut suffixes = call.suffixes();
        let (Some(Suffix::Call(ast::Call::MethodCall(method))), None) =
            (suffixes.next(), suffixes.next())
        else {
            return None;
        };
        let text = match call.prefix() {
            Prefix::Expression(text) => one(text)?,
            Prefix::Name(name) => {
                let at = name.token().start_position().bytes() + from - RETURN.len();
                self.with(&self.given(at)?, |read, from| self.value(read, from))?
            }
            _ => return None,
        };
        let ast::FunctionArgs::Parentheses { arguments, .. } = method.args() else {
            return None;
        };
        let given = arguments.iter().map(one).collect::<Option<Vec<_>>>()?;
        let given = std::iter::once(text).chain(given).collect();
        built(&format!("string.{}", method.name().token()), given)
    }
}

/// `string.char` and the arguments of `string.char(1, 2)`.
fn plain_call(
    call: &ast::FunctionCall,
) -> Option<(String, &ast::punctuated::Punctuated<Expression>)> {
    let Prefix::Name(name) = call.prefix() else {
        return None;
    };
    let mut path = name.token().to_string();
    let mut suffixes = call.suffixes().peekable();
    while let Some(Suffix::Index(ast::Index::Dot { name, .. })) = suffixes.peek() {
        path = format!("{path}.{}", name.token());
        suffixes.next();
    }
    let Some(Suffix::Call(ast::Call::AnonymousCall(ast::FunctionArgs::Parentheses {
        arguments,
        ..
    }))) = suffixes.next()
    else {
        return None;
    };
    suffixes.next().is_none().then_some((path, arguments))
}

/// What one of the functions that put text and numbers together gives.
fn built(function: &str, given: Vec<Constant>) -> Option<Constant> {
    let text = match (function, &given[..]) {
        ("tonumber", [value]) => return value.number().map(Constant::Number),
        ("tonumber", [digits, base]) => {
            let digits = digits.clone().text();
            let base = base.number().filter(|base| (2. ..=36.).contains(base))?;
            let read = u64::from_str_radix(digits.trim(), base as u32).ok()?;
            return Some(Constant::Number(read as f64));
        }
        ("tostring", [value]) => value.clone().text(),
        ("string.reverse", [value]) => value.clone().text().chars().rev().collect(),
        ("string.lower", [value]) => value.clone().text().to_ascii_lowercase(),
        ("string.char", codes) => {
            let letters = codes
                .iter()
                .map(|code| Some(char::from(code.number()? as u8)));
            letters.collect::<Option<String>>()?
        }
        ("table.concat", pieces) => {
            let pieces = pieces.iter().map(|piece| piece.clone().text());
            pieces.collect::<String>()
        }
        _ => return None,
    };
    (text.len() <= LENGTH).then_some(Constant::Text(text))
}
