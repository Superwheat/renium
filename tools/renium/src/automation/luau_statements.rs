/// A statement outside every block and bracket of a script.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Statement {
    /// Its bytes up to the next statement, in the script.
    pub(crate) from: usize,
    pub(crate) to: usize,
    pub(crate) first_line: usize,
    pub(crate) last_line: usize,
    /// Whether a function is in it.
    pub(crate) function: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    Block,
    Repeat,
    If,
    /// An `if` that is a value.
    Choice,
    Bracket(u8),
    /// The braces of a value in a text between backticks.
    Text,
}

/// What the last token leaves behind.
#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    /// A complete value or statement: a name that follows starts a statement.
    Complete,
    /// Something that a value or a name has to follow.
    Needs,
    /// A `>`, which ends a type or compares two values.
    Angle,
    /// A word such as `type` or `const`, which is a name or belongs to what follows.
    Word,
}

struct Scanner<'a> {
    bytes: &'a [u8],
    at: usize,
    line: usize,
    open: Vec<Open>,
    after: After,
    statements: Vec<Statement>,
}

/// The statements of a script in source order, read from its tokens alone in
/// a fraction of the time a parse takes. `None` for a script whose blocks do
/// not close, or where the tokens do not tell a value from a statement.
/// Now and then two statements come as one.
pub(crate) fn statements(source: &str) -> Option<Vec<Statement>> {
    let mut scanner = Scanner {
        bytes: source.as_bytes(),
        at: 0,
        line: 1,
        open: Vec::new(),
        after: After::Complete,
        statements: Vec::new(),
    };
    scanner.begin();
    while let Some(byte) = scanner.byte(0) {
        match byte {
            b' ' | b'\t' | b'\r' | b'\n' => scanner.pass(1),
            b'-' if scanner.byte(1) == Some(b'-') => scanner.comment()?,
            _ => {
                scanner.token(byte)?;
                scanner.statements.last_mut()?.last_line = scanner.line;
            }
        }
    }
    scanner.statements.last_mut()?.to = source.len();
    scanner.open.is_empty().then_some(scanner.statements)
}

impl Scanner<'_> {
    fn byte(&self, ahead: usize) -> Option<u8> {
        self.bytes.get(self.at + ahead).copied()
    }

    /// Goes over `count` bytes, counting their lines.
    fn pass(&mut self, count: usize) {
        let to = (self.at + count).min(self.bytes.len());
        let passed = &self.bytes[self.at..to];
        self.line += passed.iter().filter(|byte| **byte == b'\n').count();
        self.at = to;
    }

    /// Starts a statement at the next token where one can start.
    fn begin(&mut self) {
        if !self.open.is_empty() {
            return;
        }
        if let Some(before) = self.statements.last_mut() {
            before.to = self.at;
        }
        self.statements.push(Statement {
            from: self.at,
            to: self.at,
            first_line: self.line,
            last_line: self.line,
            function: false,
        });
    }

    fn close(&mut self, wanted: impl Fn(Open) -> bool) -> Option<Open> {
        self.open.pop().filter(|open| wanted(*open))
    }

    fn comment(&mut self) -> Option<()> {
        self.at += 2;
        if let Some(level) = self.long_bracket() {
            return self.long_text(level);
        }
        let rest = &self.bytes[self.at..];
        let end = rest.iter().position(|byte| *byte == b'\n');
        self.at += end.unwrap_or(rest.len());
        Some(())
    }

    /// The number of `=` in a `[==[` at the current byte.
    fn long_bracket(&self) -> Option<usize> {
        let rest = self.bytes[self.at..].strip_prefix(b"[")?;
        let level = rest.iter().take_while(|byte| **byte == b'=').count();
        (rest.get(level) == Some(&b'[')).then_some(level)
    }

    fn long_text(&mut self, level: usize) -> Option<()> {
        let closing = format!("]{}]", "=".repeat(level));
        let start = level + 2;
        let rest = &self.bytes[self.at + start..];
        let end = rest
            .windows(closing.len())
            .position(|part| part == closing.as_bytes())?;
        self.pass(start + end + closing.len());
        Some(())
    }

    /// Goes over a text through its closing quote, and between backticks to
    /// the first value in it. A line ends such a text only after a backslash.
    fn text(&mut self, quote: u8) -> Option<()> {
        loop {
            match self.byte(0)? {
                b'\\' if self.byte(1) == Some(b'z') => {
                    self.at += 2;
                    while self.byte(0).is_some_and(|byte| byte.is_ascii_whitespace()) {
                        self.pass(1);
                    }
                }
                b'\\' if self.byte(1) == Some(b'\r') => self.pass(3),
                b'\\' => self.pass(2),
                b'\n' => return None,
                b'{' if quote == b'`' => {
                    self.at += 1;
                    self.open.push(Open::Text);
                    self.after = After::Needs;
                    return Some(());
                }
                byte => {
                    self.at += 1;
                    if byte == quote {
                        self.after = After::Complete;
                        return Some(());
                    }
                }
            }
        }
    }

    fn token(&mut self, byte: u8) -> Option<()> {
        match byte {
            b'"' | b'\'' | b'`' => {
                self.at += 1;
                return self.text(byte);
            }
            b'0'..=b'9' => self.number(),
            b'.' if self.byte(1).is_some_and(|next| next.is_ascii_digit()) => self.number(),
            b'_' | b'A'..=b'Z' | b'a'..=b'z' | 0x80.. => return self.word(),
            b'[' if self.long_bracket().is_some() => {
                self.long_text(self.long_bracket()?)?;
                self.after = After::Complete;
            }
            b'(' => self.bracket(b')'),
            b'[' => self.bracket(b']'),
            b'{' => self.bracket(b'}'),
            b')' | b']' | b'}' => {
                self.at += 1;
                self.after = After::Complete;
                let closes = |open| open == Open::Bracket(byte) || open == Open::Text;
                if self.close(closes)? == Open::Text {
                    return (byte == b'}').then(|| self.text(b'`')).flatten();
                }
            }
            _ => self.sign(byte),
        }
        Some(())
    }

    fn bracket(&mut self, closing: u8) {
        self.at += 1;
        self.open.push(Open::Bracket(closing));
        self.after = After::Needs;
    }

    fn number(&mut self) {
        while let Some(byte) = self.byte(0) {
            let exponent = matches!(byte, b'e' | b'E') && matches!(self.byte(1), Some(b'+' | b'-'));
            let hex = self.at > 0 && matches!(byte, b'e' | b'E') && self.in_hex_number();
            match byte {
                _ if exponent && !hex => self.at += 2,
                b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => self.at += 1,
                _ => break,
            }
        }
        self.after = After::Complete;
    }

    fn in_hex_number(&self) -> bool {
        let before = self.bytes[..self.at].iter().rev();
        let digits = before.take_while(|byte| byte.is_ascii_alphanumeric() || **byte == b'_');
        let start = self.at - digits.count();
        self.bytes[start..].starts_with(b"0x") || self.bytes[start..].starts_with(b"0X")
    }

    fn sign(&mut self, byte: u8) {
        let rest = &self.bytes[self.at..];
        let (length, after) = match byte {
            b'.' if rest.starts_with(b"...") => (3, After::Complete),
            b'-' if rest.starts_with(b"->") => (2, After::Needs),
            b'>' if rest.starts_with(b">=") => (2, After::Needs),
            b'>' => (1, After::Angle),
            b'?' => (1, After::Complete),
            b';' if !matches!(self.open.last(), Some(Open::Bracket(_))) => (1, After::Complete),
            _ => (1, After::Needs),
        };
        if byte == b'@' && self.after == After::Complete {
            self.begin();
        }
        self.at += length;
        self.after = after;
    }

    fn word(&mut self) -> Option<()> {
        let rest = &self.bytes[self.at..];
        let part = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte >= 0x80;
        let length = rest.iter().take_while(|byte| part(byte)).count();
        let word = &rest[..length];
        let attribute = self.at > 0 && self.bytes[self.at - 1] == b'@';
        let starts = self.after == After::Complete;
        self.after = match word {
            b"function" => {
                if starts {
                    self.begin();
                }
                self.statements.last_mut()?.function = true;
                self.open.push(Open::Block);
                After::Needs
            }
            b"if" => {
                if self.after == After::Angle {
                    return None;
                }
                let value = self.after == After::Needs;
                if starts {
                    self.begin();
                }
                self.open.push(if value { Open::Choice } else { Open::If });
                After::Needs
            }
            b"local" | b"while" | b"for" | b"return" => {
                if starts || self.after == After::Angle {
                    self.begin();
                }
                After::Needs
            }
            b"do" => {
                self.open.push(Open::Block);
                After::Complete
            }
            b"repeat" => {
                if starts {
                    self.begin();
                }
                self.open.push(Open::Repeat);
                After::Complete
            }
            b"then" | b"elseif" | b"else" | b"end" | b"until" => self.go_on(word)?,
            b"and" | b"or" | b"not" | b"in" => After::Needs,
            b"break" | b"true" | b"false" | b"nil" => After::Complete,
            _ => {
                if starts {
                    self.begin();
                }
                let goes_on = attribute || matches!(word, b"type" | b"export" | b"const");
                if goes_on {
                    After::Word
                } else {
                    After::Complete
                }
            }
        };
        self.at += length;
        Some(())
    }

    /// A word that goes on with an open block or ends it.
    fn go_on(&mut self, word: &[u8]) -> Option<After> {
        let open = *self.open.last()?;
        let branch = open == Open::If || open == Open::Choice;
        let (fits, after) = match word {
            b"end" => (matches!(open, Open::Block | Open::If), After::Complete),
            b"until" => (open == Open::Repeat, After::Needs),
            b"elseif" => (branch, After::Needs),
            _ if open == Open::If => (true, After::Complete),
            _ => (branch, After::Needs),
        };
        // What follows the `else` of a value is a value, and nothing ends it.
        if matches!(word, b"end" | b"until") || word == b"else" && open == Open::Choice {
            self.open.pop();
        }
        fits.then_some(after)
    }
}
