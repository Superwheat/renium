use std::ops::Range;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

#[derive(Clone, Copy, PartialEq)]
enum TokenKind {
    Open,
    Close,
    Comma,
    Colon,
    Value,
    LineComment,
    BlockComment,
}

struct Token {
    kind: TokenKind,
    text: String,
}

pub(super) fn format_jsonc(text: &str) -> Result<String> {
    let tokens = tokenize(text)?;
    let mut output = String::new();
    let mut depth = 0usize;
    let mut line_start = true;
    let mut previous = None;
    for (index, token) in tokens.iter().enumerate() {
        let next = tokens.get(index + 1).map(|token| token.kind);
        match token.kind {
            TokenKind::Open => {
                write_indent(&mut output, depth, &mut line_start);
                output.push_str(&token.text);
                depth += 1;
                if next != Some(TokenKind::Close) {
                    output.push('\n');
                    line_start = true;
                }
            }
            TokenKind::Close => {
                depth = depth.saturating_sub(1);
                if !line_start {
                    output.push('\n');
                    line_start = true;
                }
                write_indent(&mut output, depth, &mut line_start);
                output.push_str(&token.text);
            }
            TokenKind::Comma => {
                output.push(',');
                output.push('\n');
                line_start = true;
            }
            TokenKind::Colon => {
                output.push_str(": ");
                line_start = false;
            }
            TokenKind::Value => {
                let separate = previous == Some(TokenKind::Value);
                write_indent_or_space(&mut output, depth, &mut line_start, separate);
                output.push_str(&token.text);
            }
            TokenKind::LineComment => {
                let separate = !output.ends_with(' ');
                write_indent_or_space(&mut output, depth, &mut line_start, separate);
                output.push_str(token.text.trim_end());
                output.push('\n');
                line_start = true;
            }
            TokenKind::BlockComment => {
                let separate = !output.ends_with(' ');
                write_indent_or_space(&mut output, depth, &mut line_start, separate);
                output.push_str(token.text.trim());
                if matches!(
                    next,
                    Some(
                        TokenKind::Value
                            | TokenKind::Open
                            | TokenKind::LineComment
                            | TokenKind::BlockComment
                    )
                ) {
                    output.push('\n');
                    line_start = true;
                }
            }
        }
        previous = Some(token.kind);
    }
    while output.ends_with([' ', '\t', '\r', '\n']) {
        output.pop();
    }
    output.push('\n');
    Ok(output)
}

pub(super) fn has_jsonc_comments(text: &str) -> Result<bool> {
    Ok(tokenize(text)?
        .into_iter()
        .any(|token| matches!(token.kind, TokenKind::LineComment | TokenKind::BlockComment)))
}

pub(crate) fn parse_jsonc_value(text: &str) -> Result<Value> {
    let mut json = String::with_capacity(text.len());
    let mut tokens = tokenize(text)?
        .into_iter()
        .filter(|token| !matches!(token.kind, TokenKind::LineComment | TokenKind::BlockComment))
        .peekable();
    while let Some(token) = tokens.next() {
        if token.kind == TokenKind::Comma
            && tokens
                .peek()
                .is_some_and(|next| next.kind == TokenKind::Close)
        {
            continue;
        }
        json.push_str(&token.text);
    }
    serde_json::from_str(&json).context("Invalid JSON")
}

/// `text` as it holds `value`: only what differs is rewritten, in the layout
/// around it, and every comment beside it stays.
pub(crate) fn jsonc_holding(text: &str, value: &Value) -> Result<String> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let bom = &text[..text.len() - body.len()];
    let body = if body.trim().is_empty() { "{}\n" } else { body };
    let held = parse_jsonc_value(body)?;
    let start = skip_trivia(body.as_bytes(), 0)?;
    let first = matches!(held, Value::Object(_))
        .then(|| items_at(body, start))
        .transpose()?
        .and_then(|(items, _)| line_indent(body, items.first()?.start));
    let mut writer = JsoncWriter {
        text: body,
        unit: first.filter(|indent| !indent.is_empty()).unwrap_or("  "),
        newline: if body.contains("\r\n") { "\r\n" } else { "\n" },
        edits: Vec::new(),
    };
    writer.hold(
        start..value_end(body.as_bytes(), start)?,
        &held,
        value,
        true,
    )?;
    let mut edits = writer.edits;
    // What is added goes before what is cut away at the same place.
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let mut output = bom.to_string();
    let mut copied = 0;
    for (range, written) in edits {
        output.push_str(&body[copied..range.start]);
        output.push_str(&written);
        copied = range.end;
    }
    output.push_str(&body[copied..]);
    ensure!(
        json_alike(&parse_jsonc_value(&output)?, value),
        "The change would alter other values of the file"
    );
    Ok(output)
}

/// Whether two values say the same, however their numbers are written.
pub(crate) fn json_alike(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => {
            left == right || left.as_f64() == right.as_f64()
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(a, b)| json_alike(a, b))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && (left.iter()).all(|(key, a)| right.get(key).is_some_and(|b| json_alike(a, b)))
        }
        _ => left == right,
    }
}

/// What a JSON file both sides edited holds: the member of an object, or the
/// named element of an array, that one side alone changed is that side's.
/// Where both changed one it is the editor's, and `clashed` says so.
pub(crate) fn merged_json(
    base: Option<&Value>,
    editor: Option<&Value>,
    studio: Option<&Value>,
    clashed: &mut bool,
) -> Option<Value> {
    let alike = |left: Option<&Value>, right: Option<&Value>| match (left, right) {
        (Some(left), Some(right)) => json_alike(left, right),
        (left, right) => left.is_none() && right.is_none(),
    };
    if alike(editor, studio) || alike(studio, base) {
        return editor.cloned();
    }
    if alike(editor, base) {
        return studio.cloned();
    }
    if let (Some(Value::Array(base)), Some(Value::Array(mine)), Some(Value::Array(theirs))) =
        (base, editor, studio)
        && let [Some(was), Some(names), Some(others)] = [base, mine, theirs].map(|of| names_of(of))
    {
        let at = |names: &[String], name| names.iter().position(|other| other == name);
        let mut merged = Vec::new();
        for name in names
            .iter()
            .chain(others.iter().filter(|name| !names.contains(name)))
        {
            merged.extend(merged_json(
                at(&was, name).map(|index| &base[index]),
                at(&names, name).map(|index| &mine[index]),
                at(&others, name).map(|index| &theirs[index]),
                clashed,
            ));
        }
        return Some(Value::Array(merged));
    }
    let members = |value: Option<&Value>| match value {
        None => Some(Map::new()),
        Some(Value::Object(members)) if !members.contains_key("_type") => Some(members.clone()),
        _ => None,
    };
    let (Some(base), Some(mine), Some(theirs)) = (members(base), members(editor), members(studio))
    else {
        *clashed = true;
        return editor.cloned();
    };
    if editor.is_none() || studio.is_none() {
        *clashed = true;
        return editor.cloned();
    }
    let mut merged = Map::new();
    for key in mine
        .keys()
        .chain(theirs.keys().filter(|key| !mine.contains_key(*key)))
    {
        if let Some(value) = merged_json(base.get(key), mine.get(key), theirs.get(key), clashed) {
            merged.insert(key.clone(), value);
        }
    }
    Some(Value::Object(merged))
}

struct JsoncItem {
    key: Option<String>,
    start: usize,
    value: Range<usize>,
}

struct JsoncWriter<'a> {
    text: &'a str,
    unit: &'a str,
    newline: &'static str,
    edits: Vec<(Range<usize>, String)>,
}

impl JsoncWriter<'_> {
    fn hold(&mut self, at: Range<usize>, held: &Value, value: &Value, lines: bool) -> Result<()> {
        if json_alike(held, value) {
            return Ok(());
        }
        match (held, value) {
            (Value::Object(held), Value::Object(value))
                if !held.is_empty() && !value.is_empty() =>
            {
                let (items, close) = items_at(self.text, at.start)?;
                let last = |index: usize| {
                    !(items[index + 1..].iter()).any(|later| later.key == items[index].key)
                };
                let kept = (items.iter().enumerate())
                    .map(|(index, item)| {
                        let key = item.key.as_deref().filter(|_| last(index))?;
                        Some((held.get(key)?, value.get(key)?))
                    })
                    .collect::<Vec<_>>();
                let added = value
                    .iter()
                    .filter(|(key, _)| !held.contains_key(*key))
                    .map(|(key, value)| (Some(key.as_str()), value))
                    .collect::<Vec<_>>();
                self.hold_items(&at, (&items, close), &kept, &added, lines)
            }
            (Value::Array(held), Value::Array(value)) => {
                let (items, close) = items_at(self.text, at.start)?;
                match elements_kept(held, value) {
                    Some((kept, known)) if known > 0 => {
                        let kept = (kept.into_iter().zip(held))
                            .map(|(to, held)| Some((held, &value[to?])))
                            .collect::<Vec<_>>();
                        let added = value[known..].iter().map(|value| (None, value));
                        let added = added.collect::<Vec<_>>();
                        self.hold_items(&at, (&items, close), &kept, &added, lines)
                    }
                    _ => {
                        self.replace(at, &Value::Array(value.clone()), lines);
                        Ok(())
                    }
                }
            }
            _ => {
                self.replace(at, value, lines);
                Ok(())
            }
        }
    }

    fn replace(&mut self, at: Range<usize>, value: &Value, lines: bool) {
        let indent = lines.then(|| leading_whitespace(self.text, at.start));
        let written = self.rendered(value, indent);
        self.edits.push((at, written));
    }

    /// Brings the items of an object or an array to those `kept`, each with
    /// what it held and what it is to hold, and `added` after them.
    fn hold_items(
        &mut self,
        at: &Range<usize>,
        (items, close): (&[JsoncItem], usize),
        kept: &[Option<(&Value, &Value)>],
        added: &[(Option<&str>, &Value)],
        lines: bool,
    ) -> Result<()> {
        let Some(last) = kept.iter().rposition(Option::is_some) else {
            let whole = (added.iter())
                .map(|(key, value)| (key.unwrap_or_default().to_string(), (*value).clone()))
                .collect();
            self.replace(at.clone(), &Value::Object(whole), lines);
            return Ok(());
        };
        let bytes = self.text.as_bytes();
        for (item, kept) in items.iter().zip(kept) {
            if let Some((held, value)) = kept {
                let own_line = line_indent(self.text, item.start).is_some();
                self.hold(item.value.clone(), held, value, own_line)?;
            }
        }
        // The end of the line `index` is on, where nothing but a comment
        // follows on it.
        let line_end = |index: usize| {
            let end = memchr::memchr(b'\n', &bytes[index..]).map(|end| index + end)?;
            (skip_trivia(bytes, index).ok()? > end).then_some(end)
        };
        let comma_after = |item: &JsoncItem| -> Result<Option<usize>> {
            let next = skip_trivia(bytes, item.value.end)?;
            Ok((bytes.get(next) == Some(&b',')).then_some(next))
        };
        for (index, item) in items.iter().enumerate().take(last) {
            if kept[index].is_some() {
                continue;
            }
            let after = comma_after(item)?.map_or(item.value.end, |comma| comma + 1);
            let next = items[index + 1].start;
            self.edits.push(
                match (line_indent(self.text, item.start), line_end(after)) {
                    (Some(indent), Some(end)) => {
                        (item.start - indent.len()..end + 1, String::new())
                    }
                    _ => (item.start..next, String::new()),
                },
            );
        }
        let stays = &items[last];
        let comma = comma_after(stays)?;
        let own_line = line_indent(self.text, stays.start);
        let mut after = comma.map_or(stays.value.end, |comma| comma + 1);
        if let Some(gone) = items.last().filter(|_| last + 1 < items.len()) {
            let end = comma_after(gone)?.map_or(gone.value.end, |comma| comma + 1);
            let cut = match (line_end(after), line_end(end)) {
                (Some(from), Some(to)) => from..to,
                _ => after..end,
            };
            self.edits.push((cut, String::new()));
            if let Some(comma) = comma.filter(|_| added.is_empty()) {
                self.edits.push((comma..comma + 1, String::new()));
            }
        }
        if added.is_empty() {
            return Ok(());
        }
        if comma.is_none() {
            self.edits.push((after..after, ",".into()));
        }
        let end = own_line
            .and_then(|_| line_end(after))
            .filter(|end| *end < close);
        if let Some(end) = end {
            after = end - usize::from(bytes[end - 1] == b'\r');
        }
        let before = match own_line {
            Some(indent) => format!("{}{indent}", self.newline),
            None => " ".to_string(),
        };
        let mut written = String::new();
        for (index, (key, value)) in added.iter().enumerate() {
            if index > 0 {
                written.push(',');
            }
            written.push_str(&before);
            if let Some(key) = key {
                written.push_str(&format!("{}: ", Value::from(*key)));
            }
            written.push_str(&self.rendered(value, own_line));
        }
        self.edits.push((after..after, written));
        Ok(())
    }

    /// `value` as text: over lines below `indent`, or on one line. An array
    /// of plain values takes one line anywhere.
    fn rendered(&self, value: &Value, indent: Option<&str>) -> String {
        let nested = |value: &Value| matches!(value, Value::Object(_) | Value::Array(_));
        let (open, close, items) = match value {
            Value::Object(members) => (
                "{",
                "}",
                (members.iter())
                    .map(|(key, value)| (format!("{}: ", Value::from(key.as_str())), value))
                    .collect::<Vec<_>>(),
            ),
            Value::Array(elements) => (
                "[",
                "]",
                (elements.iter())
                    .map(|value| (String::new(), value))
                    .collect(),
            ),
            _ => return value.to_string(),
        };
        let indent = indent.filter(|_| {
            !items.is_empty() && (value.is_object() || items.iter().any(|(_, item)| nested(item)))
        });
        let inner = indent.map(|indent| format!("{indent}{}", self.unit));
        let items = (items.iter())
            .map(|(key, value)| format!("{key}{}", self.rendered(value, inner.as_deref())))
            .collect::<Vec<_>>();
        match (indent, inner) {
            (Some(indent), Some(inner)) => {
                let line = format!("{}{inner}", self.newline);
                let items = items.join(&format!(",{line}"));
                format!("{open}{line}{items}{}{indent}{close}", self.newline)
            }
            _ => format!("{open}{}{close}", items.join(", ")),
        }
    }
}

/// The names that tell the elements of an array apart, where they do.
fn names_of(values: &[Value]) -> Option<Vec<String>> {
    let name = |value: &Value| {
        let name = (value.as_str()).or_else(|| value.get("name").or(value.get("Name"))?.as_str());
        name.map(str::to_string)
    };
    let names = values.iter().map(name).collect::<Option<Vec<_>>>()?;
    let distinct = names.iter().collect::<std::collections::HashSet<_>>().len();
    (distinct == names.len()).then_some(names)
}

/// Where each element of `held` stands in `value`, which has those kept first
/// and in their order; the count of them. Elements are told by their name or,
/// where the arrays have the same length, by their place.
fn elements_kept(held: &[Value], value: &[Value]) -> Option<(Vec<Option<usize>>, usize)> {
    let by_name = || -> Option<(Vec<Option<usize>>, usize)> {
        let (from, to) = (names_of(held)?, names_of(value)?);
        let mut known = 0;
        let kept = (from.iter())
            .map(|name| {
                let found = to.get(known) == Some(name);
                known += usize::from(found);
                found.then(|| known - 1)
            })
            .collect::<Vec<_>>();
        let rest_is_new = !to[known..].iter().any(|name| from.contains(name));
        rest_is_new.then_some((kept, known))
    };
    by_name().or_else(|| {
        (held.len() == value.len()).then(|| ((0..held.len()).map(Some).collect(), held.len()))
    })
}

/// The members or elements between the bracket at `open` and its end.
fn items_at(text: &str, open: usize) -> Result<(Vec<JsoncItem>, usize)> {
    let bytes = text.as_bytes();
    let keyed = bytes.get(open) == Some(&b'{');
    let close = if keyed { b'}' } else { b']' };
    let mut items = Vec::new();
    let mut index = skip_trivia(bytes, open + 1)?;
    while bytes.get(index) != Some(&close) {
        let item = index;
        let mut key = None;
        if keyed {
            let key_end = string_end(bytes, index)?;
            key = Some(serde_json::from_str(&text[index..key_end])?);
            let colon = skip_trivia(bytes, key_end)?;
            ensure!(bytes.get(colon) == Some(&b':'), "Expected ':'");
            index = skip_trivia(bytes, colon + 1)?;
        }
        let end = value_end(bytes, index)?;
        items.push(JsoncItem {
            key,
            start: item,
            value: index..end,
        });
        index = skip_trivia(bytes, end)?;
        if bytes.get(index) == Some(&b',') {
            index = skip_trivia(bytes, index + 1)?;
        } else {
            ensure!(
                bytes.get(index) == Some(&close),
                "Expected ',' or a closing bracket"
            );
        }
    }
    Ok((items, index))
}

/// The whitespace before `index` when nothing else precedes it on its line.
fn line_indent(text: &str, index: usize) -> Option<&str> {
    let start = text[..index].rfind('\n').map_or(0, |newline| newline + 1);
    let prefix = &text[start..index];
    (start > 0 && prefix.bytes().all(|byte| byte == b' ' || byte == b'\t')).then_some(prefix)
}

fn leading_whitespace(text: &str, index: usize) -> &str {
    let start = text[..index].rfind('\n').map_or(0, |newline| newline + 1);
    let line = &text[start..];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

fn skip_trivia(bytes: &[u8], mut index: usize) -> Result<usize> {
    loop {
        match (bytes.get(index), bytes.get(index + 1)) {
            (Some(b' ' | b'\t' | b'\r' | b'\n'), _) => index += 1,
            (Some(b'/'), Some(b'/')) => {
                index =
                    memchr::memchr(b'\n', &bytes[index..]).map_or(bytes.len(), |end| index + end);
            }
            (Some(b'/'), Some(b'*')) => {
                index = memchr::memmem::find(&bytes[index + 2..], b"*/")
                    .map(|end| index + 2 + end + 2)
                    .context("Unterminated comment")?;
            }
            _ => return Ok(index),
        }
    }
}

fn string_end(bytes: &[u8], start: usize) -> Result<usize> {
    let mut index = start + 1;
    while let Some(byte) = bytes.get(index) {
        match byte {
            b'\\' => index += 2,
            b'"' => return Ok(index + 1),
            _ => index += 1,
        }
    }
    bail!("Unterminated string")
}

fn value_end(bytes: &[u8], start: usize) -> Result<usize> {
    match bytes.get(start) {
        Some(b'"') => string_end(bytes, start),
        Some(b'{' | b'[') => {
            let mut depth = 0usize;
            let mut index = start;
            loop {
                index = skip_trivia(bytes, index)?;
                match bytes.get(index) {
                    Some(b'"') => index = string_end(bytes, index)?,
                    Some(b'{' | b'[') => {
                        depth += 1;
                        index += 1;
                    }
                    Some(b'}' | b']') => {
                        depth -= 1;
                        index += 1;
                        if depth == 0 {
                            return Ok(index);
                        }
                    }
                    Some(_) => index += 1,
                    None => bail!("Unterminated value"),
                }
            }
        }
        Some(_) => Ok(bytes[start..]
            .iter()
            .position(|byte| {
                matches!(
                    byte,
                    b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n' | b'/'
                )
            })
            .map_or(bytes.len(), |end| start + end)),
        None => bail!("Missing value"),
    }
}

fn write_indent(output: &mut String, depth: usize, line_start: &mut bool) {
    if *line_start {
        output.push_str(&"  ".repeat(depth));
        *line_start = false;
    }
}

/// A token that starts a line takes the indent alone; the separating space
/// is only for one that follows another token on its line.
fn write_indent_or_space(output: &mut String, depth: usize, line_start: &mut bool, separate: bool) {
    if *line_start {
        write_indent(output, depth, line_start);
    } else if separate {
        output.push(' ');
    }
}

fn tokenize(text: &str) -> Result<Vec<Token>> {
    // A leading byte order mark (Windows PowerShell 5.1 writes one with
    // `-Encoding utf8`) marks the file's encoding and is not part of its JSON.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let chars = text.chars().collect::<Vec<_>>();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index].is_whitespace() {
            index += 1;
            continue;
        }
        let start = index;
        let kind = match chars[index] {
            '{' | '[' => {
                index += 1;
                TokenKind::Open
            }
            '}' | ']' => {
                index += 1;
                TokenKind::Close
            }
            ',' => {
                index += 1;
                TokenKind::Comma
            }
            ':' => {
                index += 1;
                TokenKind::Colon
            }
            '"' => {
                index += 1;
                let mut escaped = false;
                while index < chars.len() {
                    let character = chars[index];
                    index += 1;
                    if escaped {
                        escaped = false;
                    } else if character == '\\' {
                        escaped = true;
                    } else if character == '"' {
                        break;
                    }
                }
                if chars.get(index.saturating_sub(1)) != Some(&'"') {
                    bail!("Unterminated JSON string");
                }
                TokenKind::Value
            }
            '/' if chars.get(index + 1) == Some(&'/') => {
                index += 2;
                while index < chars.len() && chars[index] != '\n' {
                    index += 1;
                }
                TokenKind::LineComment
            }
            '/' if chars.get(index + 1) == Some(&'*') => {
                index += 2;
                while index + 1 < chars.len() && !(chars[index] == '*' && chars[index + 1] == '/') {
                    index += 1;
                }
                if index + 1 >= chars.len() {
                    bail!("Unterminated JSON block comment");
                }
                index += 2;
                TokenKind::BlockComment
            }
            _ => {
                index += 1;
                while index < chars.len() {
                    let character = chars[index];
                    if character.is_whitespace()
                        || matches!(character, '{' | '}' | '[' | ']' | ',' | ':')
                        || (character == '/' && matches!(chars.get(index + 1), Some('/' | '*')))
                    {
                        break;
                    }
                    index += 1;
                }
                TokenKind::Value
            }
        };
        tokens.push(Token {
            kind,
            text: chars[start..index].iter().collect(),
        });
    }
    Ok(tokens)
}
