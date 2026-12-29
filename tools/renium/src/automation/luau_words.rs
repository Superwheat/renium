//! The words of a Luau script, for what reads many scripts to find how they
//! name instances.

use std::ops::Range;

/// A word as the script writes it, a text without its quotes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Word<'a> {
    Name(&'a str),
    Text(&'a str),
    Sign(&'a str),
}

/// The signs of more than one character, the longer ones first.
const LONG_SIGNS: [&str; 17] = [
    "...", "..=", "//=", "..", "//", "==", "~=", "<=", ">=", "+=", "-=", "*=", "/=", "%=", "^=",
    "->", "::",
];
const SIGNS: &[u8] = b"=()[]:,+*/%^#<>{}.-;?@&|";

fn is_keyword(name: &str) -> bool {
    matches!(
        name,
        "and"
            | "break"
            | "do"
            | "else"
            | "elseif"
            | "end"
            | "false"
            | "for"
            | "function"
            | "if"
            | "in"
            | "local"
            | "nil"
            | "not"
            | "or"
            | "repeat"
            | "return"
            | "then"
            | "true"
            | "until"
            | "while"
    )
}

/// Whether a table can take `text` as a key without brackets and quotes.
pub(crate) fn is_name(text: &str) -> bool {
    !is_keyword(text)
        && !text.starts_with(|first: char| first.is_ascii_digit())
        && !text.is_empty()
        && (text.chars()).all(|letter| letter.is_ascii_alphanumeric() || letter == '_')
}

struct Lexer<'a> {
    source: &'a str,
    at: usize,
    /// Whether each open brace is one of a text in backticks.
    braces: Vec<bool>,
}

impl<'a> Lexer<'a> {
    fn byte(&self, ahead: usize) -> u8 {
        (self.source.as_bytes().get(self.at + ahead)).map_or(0, |byte| *byte)
    }

    fn take_while(&mut self, takes: impl Fn(u8) -> bool) {
        let rest = &self.source.as_bytes()[self.at..];
        self.at += rest.iter().take_while(|byte| takes(**byte)).count();
    }

    /// Reads on behind the next `end`, or to the end of the script, and
    /// returns where what is before it ends.
    fn past(&mut self, end: &str) -> usize {
        let found = self.source[self.at..]
            .find(end)
            .map(|found| self.at + found);
        self.at = found.map_or(self.source.len(), |found| found + end.len());
        found.unwrap_or(self.source.len())
    }

    /// The number of `=` in the bracket that opens a long text or comment here.
    fn long_bracket(&self) -> Option<usize> {
        let rest = self.source[self.at..].strip_prefix('[')?;
        let level = rest.bytes().take_while(|byte| *byte == b'=').count();
        rest[level..].starts_with('[').then_some(level)
    }

    /// Reads a text or a comment in long brackets and returns what is in them.
    fn in_brackets(&mut self, level: usize) -> Range<usize> {
        self.at += level + 2;
        let start = self.at;
        start..self.past(&format!("]{}]", "=".repeat(level)))
    }

    fn comment(&mut self) {
        self.at += 2;
        match self.long_bracket() {
            Some(level) => drop(self.in_brackets(level)),
            None => self.take_while(|byte| byte != b'\n'),
        }
    }

    /// Reads the character behind a backslash, and with `z` the space after it.
    fn escaped(&mut self) {
        self.at += 1;
        match self.byte(0) {
            b'z' => {
                self.at += 1;
                self.take_while(|byte| byte.is_ascii_whitespace());
            }
            b'\r' if self.byte(1) == b'\n' => self.at += 2,
            _ => {
                let next = self.source[self.at..].chars().next();
                self.at += next.map_or(0, char::len_utf8);
            }
        }
    }

    /// Reads a text in quotes, which ends with its line at the latest, and
    /// returns what is in it.
    fn in_quotes(&mut self, quote: u8) -> Range<usize> {
        self.at += 1;
        let start = self.at;
        loop {
            self.take_while(|byte| byte != quote && !matches!(byte, b'\\' | b'\n' | b'\r'));
            match self.byte(0) {
                b'\\' => self.escaped(),
                byte if byte == quote => {
                    self.at += 1;
                    return start..self.at - 1;
                }
                _ => return start..self.at,
            }
        }
    }

    /// Reads a text in backticks from its start or from the brace that closes
    /// a value in it, up to the next value or its end.
    fn in_backticks(&mut self) {
        self.at += 1;
        loop {
            self.take_while(|byte| !matches!(byte, b'`' | b'{' | b'\\' | b'\n' | b'\r'));
            match self.byte(0) {
                b'\\' if self.source[self.at..].starts_with("\\u{") => _ = self.past("}"),
                b'\\' => self.escaped(),
                b'{' => {
                    self.at += 1;
                    self.braces.push(true);
                    return;
                }
                b'`' => {
                    self.at += 1;
                    return;
                }
                _ => return,
            }
        }
    }

    fn number(&mut self) {
        self.take_while(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'_'));
        if matches!(self.byte(0), b'e' | b'E') {
            self.at += 1 + usize::from(matches!(self.byte(1), b'+' | b'-'));
        }
        self.take_while(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    }

    /// The word that begins here; none for a character that no script holds
    /// outside its texts and comments.
    fn word(&mut self) -> Option<Word<'a>> {
        let (source, start) = (self.source, self.at);
        match self.byte(0) {
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                self.take_while(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
                let name = &source[start..self.at];
                return Some(match is_keyword(name) {
                    true => Word::Sign(name),
                    false => Word::Name(name),
                });
            }
            quote @ (b'"' | b'\'') => return Some(Word::Text(&source[self.in_quotes(quote)])),
            b'0'..=b'9' => self.number(),
            b'.' if self.byte(1).is_ascii_digit() => self.number(),
            b'`' => self.in_backticks(),
            byte => {
                if byte == b'['
                    && let Some(level) = self.long_bracket()
                {
                    return Some(Word::Text(&source[self.in_brackets(level)]));
                }
                let goes_on = byte == b'}' && self.braces.pop() == Some(true);
                let rest = &source[start..];
                if goes_on {
                    self.in_backticks();
                } else if let Some(sign) = LONG_SIGNS.iter().find(|sign| rest.starts_with(**sign)) {
                    self.at += sign.len();
                } else {
                    self.at += rest.chars().next().map_or(1, char::len_utf8);
                    if !SIGNS.contains(&byte) {
                        return None;
                    }
                    if byte == b'{' {
                        self.braces.push(false);
                    }
                }
            }
        }
        Some(Word::Sign(&source[start..self.at]))
    }
}

/// The words of a script with their lines and bytes, without its comments. The
/// last one, without a character, is the end of the script.
pub(super) fn words(source: &str) -> Vec<(Word<'_>, usize, Range<usize>)> {
    let mut lexer = Lexer {
        source,
        at: 0,
        braces: Vec::new(),
    };
    if source.starts_with("#!") {
        lexer.take_while(|byte| byte != b'\n');
    }
    let mut words = Vec::with_capacity(source.len() / 4);
    let (mut line, mut counted) = (1, 0);
    loop {
        lexer.take_while(|byte| byte.is_ascii_whitespace());
        if source[lexer.at..].starts_with("--") {
            lexer.comment();
            continue;
        }
        let start = lexer.at;
        let passed = source[counted..start].bytes();
        line += passed.filter(|byte| *byte == b'\n').count();
        counted = start;
        if start == source.len() {
            words.push((Word::Sign(""), line, start..start));
            return words;
        }
        if let Some(word) = lexer.word() {
            words.push((word, line, start..lexer.at));
        }
    }
}

#[cfg(test)]
mod tests {
    use full_moon::tokenizer::{Lexer, LexerResult, TokenType};

    use super::{Word, words};

    /// The words the parser of whole scripts reads.
    fn parsed(source: &str) -> Vec<(char, String, usize, usize)> {
        let tokens = match Lexer::new(source, full_moon::LuaVersion::luau()).collect() {
            LexerResult::Ok(tokens) | LexerResult::Recovered(tokens, _) => tokens,
            LexerResult::Fatal(errors) => panic!("{errors:?}"),
        };
        let words = tokens.iter().filter_map(|token| {
            let (kind, text) = match token.token_type() {
                TokenType::Identifier { identifier } => ('n', identifier.to_string()),
                TokenType::StringLiteral { literal, .. } => ('t', literal.to_string()),
                TokenType::Whitespace { .. }
                | TokenType::Shebang { .. }
                | TokenType::SingleLineComment { .. }
                | TokenType::MultiLineComment { .. } => return None,
                _ => ('s', token.to_string()),
            };
            let start = token.start_position();
            Some((kind, text, start.line(), start.bytes()))
        });
        words.collect()
    }

    fn read(source: &str) -> Vec<(char, String, usize, usize)> {
        let words = words(source).into_iter().map(|(word, line, bytes)| {
            let (kind, text) = match word {
                Word::Name(text) => ('n', text),
                Word::Text(text) => ('t', text),
                Word::Sign(text) => ('s', text),
            };
            if kind != 't' {
                assert_eq!(text, &source[bytes.clone()]);
            }
            (kind, text.to_string(), line, bytes.start)
        });
        words.collect()
    }

    #[test]
    fn a_script_has_the_words_its_parser_reads() {
        let scripts = [
            "",
            "#!/usr/bin/lua\nprint(1)",
            "local a, b = script.Parent[\"Old kit\"], 'x\\'y' -- z\r\nreturn a",
            "--[[ a\n]] --[==[ ]] ]=]\n]==] x --[= y\n--[=[z]=]w",
            "a = [[\nx]] .. [=[ ]] ]=] [ [1] ] b[c[1]] [=x",
            "`a{b}c{ {d = `{e}`} }\\{f\\u{41}g` .. `` h",
            "1 0x1F_f 0b10 1e-5 1_000.5e+3 .5 a.b ... a..b a...b 3 .. 4",
            "a+=1 b-=1 c*=1 d/=1 e//=1 f%=1 g^=1 h..=1 i//j a~=b a==b a<=b a>=b a<b a>b",
            "type T<K> = (a: K?, ...any) -> {[string]: K & U | V} @native x::T; #y",
            "x = '\\z\n  a' y = \"b\\\nc\" z = \"\\\\\" .. 'é' -- ü\nw",
            "a = 'open\nb = 2",
            "a $ b ! c ü d ~ e",
            "x = `open\ny",
            "--[[ open",
            "goto continue export type and nil true false not",
        ];
        for script in scripts {
            let shown = |words: Vec<(char, String, usize, usize)>| {
                // The parser closes an open text in backticks.
                let words = words.into_iter().map(|(kind, text, line, at)| {
                    let text = text.trim_end_matches('`').to_string();
                    (kind, text, line, at)
                });
                words.collect::<Vec<_>>()
            };
            assert_eq!(shown(read(script)), shown(parsed(script)), "{script}");
        }
    }
}
