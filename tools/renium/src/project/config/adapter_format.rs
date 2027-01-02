use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use serde_yaml::Value as Data;

use crate::automation::luau_words::is_name;
use crate::system::files::{atomic_write_file, ends_with_ignore_ascii_case, reach};

use super::projection::target_segments;
use super::{
    AdapterSpec, LoadedProject, ScriptExtensionPolicy, load_nested_project, parse_jsonc_value,
    read_saved,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) enum AdapterFormat {
    Text,
    Csv,
    Json,
    Jsonc,
    Toml,
    Yaml,
    Msgpack,
    Markdown,
    ModelJson,
    Rbxm,
    Rbxmx,
    NestedProject,
}

impl AdapterFormat {
    pub(super) fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "txt" | "text" => Some(Self::Text),
            "csv" => Some(Self::Csv),
            "json" => Some(Self::Json),
            "jsonc" => Some(Self::Jsonc),
            "toml" => Some(Self::Toml),
            "yaml" | "yml" => Some(Self::Yaml),
            "msgpack" | "mpk" | "mpack" => Some(Self::Msgpack),
            "markdown" | "md" => Some(Self::Markdown),
            "model-json" | "model_json" | "modeljson" => Some(Self::ModelJson),
            "rbxm" => Some(Self::Rbxm),
            "rbxmx" => Some(Self::Rbxmx),
            "nested-project" | "nested_project" | "nestedproject" | "project" => {
                Some(Self::NestedProject)
            }
            _ => None,
        }
    }

    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "txt",
            Self::Csv => "csv",
            Self::Json => "json",
            Self::Jsonc => "jsonc",
            Self::Toml => "toml",
            Self::Yaml => "yaml",
            Self::Msgpack => "msgpack",
            Self::Markdown => "markdown",
            Self::ModelJson => "model-json",
            Self::Rbxm => "rbxm",
            Self::Rbxmx => "rbxmx",
            Self::NestedProject => "nested-project",
        }
    }

    pub(super) const fn is_reversible(self) -> bool {
        matches!(self, Self::Text | Self::Csv | Self::ModelJson)
    }

    pub(super) const fn generates_module(self) -> bool {
        matches!(
            self,
            Self::Json | Self::Jsonc | Self::Toml | Self::Yaml | Self::Msgpack | Self::Markdown
        )
    }
}

pub(super) fn render_adapter(source: &Path, format: AdapterFormat) -> Result<Vec<u8>> {
    let source_bytes =
        fs::read(source).with_context(|| format!("Failed to read {}", source.display()))?;
    let source_text = |bytes| {
        String::from_utf8(bytes).with_context(|| format!("{} is not UTF-8", source.display()))
    };
    let value: Data = match format {
        AdapterFormat::Text => {
            let text = source_text(source_bytes)?;
            let mut rendered = String::from("return ");
            write_luau_string(&mut rendered, &text);
            rendered.push('\n');
            return Ok(rendered.into_bytes());
        }
        AdapterFormat::Markdown => {
            let text = source_text(source_bytes)?;
            let rich_text = markdown_to_roblox_rich_text(&text);
            let mut rendered = String::from("return ");
            write_luau_string(&mut rendered, &rich_text);
            rendered.push('\n');
            return Ok(rendered.into_bytes());
        }
        AdapterFormat::Csv => {
            let text = source_text(source_bytes)?;
            let rows = csv_to_value(&text)
                .with_context(|| format!("Invalid CSV in {}", source.display()))?;
            serde_yaml::to_value(rows)?
        }
        AdapterFormat::Json | AdapterFormat::Jsonc | AdapterFormat::ModelJson => {
            let text = source_text(source_bytes)?;
            let value = parse_jsonc_value(&text)
                .or_else(|_| read_saved(source)?.1)
                .with_context(|| format!("Invalid JSON in {}", source.display()))?;
            if format == AdapterFormat::ModelJson {
                return Ok((serde_json::to_string_pretty(&value)? + "\n").into_bytes());
            }
            serde_yaml::to_value(value)?
        }
        AdapterFormat::Toml => {
            let text = source_text(source_bytes)?;
            let mut parsed: toml::Value = toml::from_str(&text)
                .with_context(|| format!("Invalid TOML in {}", source.display()))?;
            write_dates_as_text(&mut parsed);
            serde_yaml::to_value(parsed)?
        }
        AdapterFormat::Yaml => serde_yaml::from_slice(&source_bytes)
            .with_context(|| format!("Invalid YAML in {}", source.display()))?,
        AdapterFormat::Msgpack => rmp_serde::from_slice(&source_bytes)
            .with_context(|| format!("Invalid MessagePack in {}", source.display()))?,
        other => bail!("Unsupported adapter format '{}'", other.as_str()),
    };
    let mut rendered = String::from("return ");
    write_value_to_luau(&mut rendered, &value, 0, 0)?;
    Ok(rendered.into_bytes())
}

fn write_dates_as_text(value: &mut toml::Value) {
    match value {
        toml::Value::Datetime(date) => *value = toml::Value::String(date.to_string()),
        toml::Value::Array(values) => values.iter_mut().for_each(write_dates_as_text),
        toml::Value::Table(values) => {
            values
                .iter_mut()
                .for_each(|(_, value)| write_dates_as_text(value));
        }
        _ => {}
    }
}

fn markdown_to_roblox_rich_text(markdown: &str) -> String {
    fn escape(output: &mut String, text: &str) {
        for character in text.chars() {
            match character {
                '&' => output.push_str("&amp;"),
                '<' => output.push_str("&lt;"),
                '>' => output.push_str("&gt;"),
                '"' => output.push_str("&quot;"),
                '\'' => output.push_str("&apos;"),
                _ => output.push(character),
            }
        }
    }

    fn block_break(output: &mut String, lines: usize) {
        if output.is_empty() {
            return;
        }
        let existing = output
            .chars()
            .rev()
            .take_while(|character| *character == '\n')
            .count();
        for _ in existing..lines {
            output.push('\n');
        }
    }

    fn heading_size(level: HeadingLevel) -> u8 {
        match level {
            HeadingLevel::H1 => 28,
            HeadingLevel::H2 => 24,
            HeadingLevel::H3 => 21,
            HeadingLevel::H4 => 18,
            HeadingLevel::H5 => 16,
            HeadingLevel::H6 => 14,
        }
    }

    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_FOOTNOTES);
    let mut output = String::new();
    let mut links = Vec::new();
    let mut lists = Vec::<Option<u64>>::new();
    // Where the mark of a quote or an item ends, whose text goes on behind it.
    let mut marked = None;
    for event in Parser::new_ext(markdown, options) {
        match event {
            Event::Start(Tag::Paragraph) if marked == Some(output.len()) => {}
            Event::End(TagEnd::Paragraph | TagEnd::BlockQuote(_)) => {
                block_break(&mut output, 2);
            }
            Event::Start(Tag::Heading { level, .. }) => {
                block_break(&mut output, 1);
                let _ = write!(&mut output, "<font size=\"{}\"><b>", heading_size(level));
            }
            Event::End(TagEnd::Heading(_)) => {
                output.push_str("</b></font>");
                block_break(&mut output, 2);
            }
            Event::Start(Tag::Emphasis) => output.push_str("<i>"),
            Event::End(TagEnd::Emphasis) => output.push_str("</i>"),
            Event::Start(Tag::Strong) => output.push_str("<b>"),
            Event::End(TagEnd::Strong) => output.push_str("</b>"),
            Event::Start(Tag::Strikethrough) => output.push_str("<s>"),
            Event::End(TagEnd::Strikethrough) => output.push_str("</s>"),
            Event::Start(Tag::CodeBlock(kind)) => {
                block_break(&mut output, 1);
                output.push_str("<font face=\"RobotoMono\">");
                if let CodeBlockKind::Fenced(language) = kind
                    && !language.is_empty()
                {
                    output.push('[');
                    escape(&mut output, &language);
                    output.push_str("]\n");
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                output.push_str("</font>");
                block_break(&mut output, 2);
            }
            Event::Start(Tag::BlockQuote(_)) => {
                block_break(&mut output, 1);
                output.push_str("&gt; ");
                marked = Some(output.len());
            }
            Event::Start(Tag::List(start)) => {
                block_break(&mut output, 1);
                lists.push(start);
            }
            Event::End(TagEnd::List(_)) => {
                lists.pop();
                block_break(&mut output, 1);
            }
            Event::Start(Tag::Item) => {
                block_break(&mut output, 1);
                for _ in 1..lists.len() {
                    output.push_str("  ");
                }
                if let Some(Some(next)) = lists.last_mut() {
                    let _ = write!(&mut output, "{next}. ");
                    *next += 1;
                } else {
                    output.push_str("• ");
                }
                marked = Some(output.len());
            }
            Event::Start(Tag::Paragraph | Tag::Table(_) | Tag::TableHead | Tag::TableRow)
            | Event::End(TagEnd::Item | TagEnd::Table | TagEnd::TableHead | TagEnd::TableRow) => {
                block_break(&mut output, 1)
            }
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                links.push(dest_url.into_string());
            }
            Event::End(TagEnd::Link | TagEnd::Image) => {
                if let Some(url) = links.pop() {
                    output.push_str(" (");
                    escape(&mut output, &url);
                    output.push(')');
                }
            }
            Event::Start(Tag::TableCell) if !output.ends_with('\n') && !output.is_empty() => {
                output.push_str(" | ");
            }
            Event::Text(text) => escape(&mut output, &text),
            Event::Code(text) => {
                output.push_str("<font face=\"RobotoMono\">");
                escape(&mut output, &text);
                output.push_str("</font>");
            }
            Event::Html(html) | Event::InlineHtml(html) => escape(&mut output, &html),
            Event::SoftBreak => output.push('\n'),
            Event::HardBreak => output.push_str("<br />"),
            Event::Rule => {
                block_break(&mut output, 1);
                output.push_str("────────");
                block_break(&mut output, 2);
            }
            Event::FootnoteReference(label) => {
                output.push('[');
                escape(&mut output, &label);
                output.push(']');
            }
            Event::TaskListMarker(checked) => {
                output.push_str(if checked { "☑ " } else { "☐ " });
            }
            Event::InlineMath(value) | Event::DisplayMath(value) => escape(&mut output, &value),
            _ => {}
        }
    }
    output.trim_end_matches('\n').to_string()
}

pub(super) fn validate_adapter_source(source: &Path, format: AdapterFormat) -> Result<()> {
    if !source.is_file() {
        bail!("Adapter input does not exist: {}", source.display());
    }
    if matches!(format, AdapterFormat::Rbxm | AdapterFormat::Rbxmx) {
        let bytes = reach(source, |at| fs::read(at))?;
        if !bytes.starts_with(b"<roblox") {
            let kind = if format == AdapterFormat::Rbxm {
                "a recognized Roblox model"
            } else {
                "a Roblox XML model"
            };
            bail!("{} is not {kind}", source.display());
        }
    }
    if format == AdapterFormat::NestedProject {
        load_nested_project(source)?;
    }
    Ok(())
}

/// Whether `path` is a data file whose contents are not what its name says.
pub(crate) fn is_unreadable_data(path: &Path) -> bool {
    let Some(format) = format_of_file(path).filter(|_| path.is_file()) else {
        return false;
    };
    validate_adapter_source(path, format).is_err()
        || !matches!(
            format,
            AdapterFormat::NestedProject | AdapterFormat::Rbxm | AdapterFormat::Rbxmx
        ) && render_adapter(path, format).is_err()
}

/// The format a file name says its contents have.
pub(super) fn format_of_file(path: &Path) -> Option<AdapterFormat> {
    let name = path.file_name().and_then(OsStr::to_str)?;
    let ends_with = |suffix| ends_with_ignore_ascii_case(name, suffix);
    if ends_with(".project.json") || ends_with(".project.jsonc") {
        return Some(AdapterFormat::NestedProject);
    }
    if ends_with(".model.json") || ends_with(".model.jsonc") || ends_with(".model.renium.jsonc") {
        return Some(AdapterFormat::ModelJson);
    }
    AdapterFormat::parse(path.extension()?.to_str()?)
}

pub(super) fn adapter_format(adapter: &AdapterSpec) -> Result<AdapterFormat> {
    let format = match adapter.format.as_deref() {
        Some(format) => AdapterFormat::parse(format),
        None => format_of_file(&adapter.source),
    };
    format.with_context(|| {
        format!(
            "Could not infer a supported format for {}; set format explicitly",
            adapter.source.display()
        )
    })
}

pub(super) fn adapter_output_path(
    loaded: &LoadedProject,
    adapter: &AdapterSpec,
    format: AdapterFormat,
) -> Result<Option<PathBuf>> {
    if let Some(output) = adapter.output.as_deref() {
        return Ok(Some(loaded.root.join(output)));
    }
    if !format.generates_module() {
        return Ok(None);
    }
    let target = target_segments(&adapter.target)?;
    let extension = match loaded.project.script_extension {
        ScriptExtensionPolicy::Lua => "lua",
        ScriptExtensionPolicy::Preserve | ScriptExtensionPolicy::Luau => "luau",
    };
    let leaf = target
        .last()
        .context("Adapter target must include an instance name")?;
    let parent = target[..target.len().saturating_sub(1)].iter().fold(
        loaded.root.join(&loaded.project.source_root),
        |path, segment| path.join(segment),
    );
    Ok(Some(parent.join(format!(
        "{}{}.{}",
        leaf, loaded.project.export_naming.module_suffix, extension
    ))))
}

pub(super) fn compare_or_write(
    path: &Path,
    bytes: &[u8],
    check: bool,
    changed: &mut Vec<String>,
) -> Result<()> {
    if fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    changed.push(path.display().to_string());
    if !check {
        atomic_write_file(path, bytes)?;
    }
    Ok(())
}

/// Writes a value the way Rojo does, so that a module made from a data file is
/// the same text for everybody who works on the place.
fn write_value_to_luau(
    output: &mut String,
    value: &Data,
    depth: usize,
    tables: usize,
) -> Result<()> {
    if depth > 128 {
        bail!("Adapter data is nested too deeply");
    }
    match value {
        Data::Null => output.push_str("nil"),
        Data::Bool(value) => write!(output, "{value}")?,
        Data::Number(value) => {
            const MAX_EXACT_INTEGER: u64 = 9_007_199_254_740_992;
            let integer = (value.as_u64()).or(value.as_i64().map(i64::unsigned_abs));
            if integer.is_some_and(|integer| integer > MAX_EXACT_INTEGER) {
                bail!("Adapter integer {value} cannot be represented exactly by Luau");
            }
            match value.as_f64().context("Adapter number has no value")? {
                number if number.is_nan() => output.push_str("0/0"),
                f64::INFINITY => output.push_str("math.huge"),
                f64::NEG_INFINITY => output.push_str("-math.huge"),
                number => write!(output, "{number}")?,
            }
        }
        Data::String(value) => write_luau_string(output, value),
        Data::Sequence(values) => {
            output.push('{');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    output.push_str(", ");
                }
                write_value_to_luau(output, value, depth + 1, tables)?;
            }
            output.push('}');
        }
        Data::Mapping(values) => {
            output.push_str("{\n");
            for (key, value) in values {
                output.push_str(&"\t".repeat(tables + 1));
                match key {
                    Data::String(name) if is_name(name) => output.push_str(name),
                    Data::Null => bail!("Adapter data has a key without a value"),
                    key => {
                        output.push('[');
                        write_value_to_luau(output, key, depth + 1, tables + 1)?;
                        output.push(']');
                    }
                }
                output.push_str(" = ");
                write_value_to_luau(output, value, depth + 1, tables + 1)?;
                output.push_str(",\n");
            }
            output.push_str(&"\t".repeat(tables));
            output.push('}');
        }
        Data::Tagged(tagged) => write_value_to_luau(output, &tagged.value, depth, tables)?,
    }
    Ok(())
}

fn write_luau_string(output: &mut String, value: &str) {
    output.push('"');
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            other => output.push(other),
        }
    }
    output.push('"');
}

fn csv_to_value(text: &str) -> Result<Value> {
    let rows = parse_csv(text)?;
    let Some(headers) = rows.first() else {
        return Ok(Value::Array(Vec::new()));
    };
    let mut output = Vec::new();
    for (row_index, row) in rows.iter().enumerate().skip(1) {
        if row.len() != headers.len() {
            bail!(
                "CSV row {} has {} columns; expected {}",
                row_index + 1,
                row.len(),
                headers.len()
            );
        }
        let object = headers
            .iter()
            .cloned()
            .zip(row.iter().cloned().map(Value::String))
            .collect::<Map<_, _>>();
        output.push(Value::Object(object));
    }
    Ok(Value::Array(output))
}

pub(crate) fn localization_csv_to_json(text: &str) -> Result<String> {
    let rows = parse_csv(text)?;
    let Some(headers) = rows.first() else {
        return Ok("[]".to_string());
    };
    let mut entries = Vec::new();
    for (index, row) in rows.iter().enumerate().skip(1) {
        if row.len() > headers.len() {
            bail!(
                "Row {} of the CSV file, {:?}, has {} columns and the first row {}. A text with a comma stands in quotes",
                index + 1,
                row[0],
                row.len(),
                headers.len()
            );
        }
        let mut entry = Map::new();
        let mut values = Map::new();
        for (index, header) in headers.iter().enumerate() {
            let value = row.get(index).map_or("", String::as_str);
            if header.is_empty() || value.is_empty() {
                continue;
            }
            match header.as_str() {
                "Key" => {
                    entry.insert("key".to_string(), Value::String(value.to_string()));
                }
                "Source" => {
                    entry.insert("source".to_string(), Value::String(value.to_string()));
                }
                "Context" => {
                    entry.insert("context".to_string(), Value::String(value.to_string()));
                }
                "Example" | "Examples" => {
                    entry.insert("example".to_string(), Value::String(value.to_string()));
                }
                "Location" => {}
                _ => {
                    values.insert(header.clone(), Value::String(value.to_string()));
                }
            }
        }
        if !entry.contains_key("key") && !entry.contains_key("source") {
            continue;
        }
        entry.insert("values".to_string(), Value::Object(values));
        entries.push(Value::Object(entry));
    }
    serde_json::to_string(&entries).context("Failed to encode LocalizationTable contents")
}

/// The CSV file of a table, with the columns and the order of rows that the
/// file had `before`.
pub(crate) fn localization_json_to_csv(contents: &str, before: &str) -> Result<Vec<u8>> {
    let mut entries = serde_json::from_str::<Vec<Map<String, Value>>>(contents)
        .context("LocalizationTable Contents is not valid JSON")?;
    let mut rows = parse_csv(before)?.into_iter();
    let mut headers = rows.next().unwrap_or_else(|| {
        ["Key", "Source", "Context", "Example"]
            .map(String::from)
            .into()
    });
    let languages = (entries.iter())
        .filter_map(|entry| entry.get("values")?.as_object())
        .flat_map(Map::keys)
        .collect::<BTreeSet<_>>();
    for name in ["Key", "Source", "Context", "Example"] {
        let known = |header: &String| header.trim_end_matches('s') == name;
        if !headers.iter().any(known) && entries.iter().any(|held| cell(held, name) != Some("")) {
            headers.push(name.to_string());
        }
    }
    for language in languages {
        if !headers.contains(language) {
            headers.push(language.clone());
        }
    }
    let mut output = String::new();
    if before.starts_with('\u{feff}') {
        output.push('\u{feff}');
    }
    write_csv_row(&mut output, headers.iter().map(String::as_str));
    for row in rows {
        let had = |name: &str| {
            let column = headers.iter().position(|header| header == name);
            column
                .and_then(|column| row.get(column))
                .map_or("", String::as_str)
        };
        let same = |entry: &Map<String, Value>| match had("Key") {
            "" => ["Source", "Context"]
                .iter()
                .all(|name| cell(entry, name) == Some(had(name))),
            key => cell(entry, "Key") == Some(key),
        };
        if let Some(index) = entries.iter().position(same) {
            let entry = entries.remove(index);
            let cells = headers
                .iter()
                .map(|name| cell(&entry, name).unwrap_or_else(|| had(name)));
            write_csv_row(&mut output, cells);
        }
    }
    for entry in entries {
        let cells = headers.iter().map(|name| cell(&entry, name).unwrap_or(""));
        write_csv_row(&mut output, cells);
    }
    Ok(output.into_bytes())
}

/// What an entry has in a column of the CSV file, or nothing for a column no
/// table holds.
fn cell<'a>(entry: &'a Map<String, Value>, column: &str) -> Option<&'a str> {
    let held = match column {
        "" | "Location" => return None,
        "Key" => entry.get("key"),
        "Source" => entry.get("source"),
        "Context" => entry.get("context"),
        "Example" | "Examples" => entry.get("example").or_else(|| entry.get("examples")),
        language => entry.get("values").and_then(|values| values.get(language)),
    };
    Some(held.and_then(Value::as_str).unwrap_or(""))
}

fn write_csv_row<'a>(output: &mut String, values: impl IntoIterator<Item = &'a str>) {
    let mut first = true;
    for value in values {
        if !first {
            output.push(',');
        }
        first = false;
        if value.contains(',')
            || value.contains('"')
            || value.contains('\n')
            || value.contains('\r')
        {
            output.push('"');
            output.push_str(&value.replace('"', "\"\""));
            output.push('"');
        } else {
            output.push_str(value);
        }
    }
    output.push('\n');
}

fn parse_csv(text: &str) -> Result<Vec<Vec<String>>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    let mut quoted = false;
    while let Some(ch) = chars.next() {
        if quoted {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(ch);
            }
            continue;
        }
        match ch {
            '"' if field.is_empty() => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            other => field.push(other),
        }
    }
    if quoted {
        bail!("CSV ends inside a quoted field");
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

#[cfg(test)]
mod luau_writer_tests {
    use super::*;

    fn rendered(name: &str, text: &str) -> String {
        let file = crate::tests::support::temp_dir("data-text").join(name);
        fs::write(&file, text).unwrap();
        let bytes = render_adapter(&file, format_of_file(&file).unwrap()).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    // The expected texts are what Rojo 7.6.1 builds from the same files.
    #[test]
    fn a_data_file_becomes_the_text_rojo_makes_of_it() {
        let json = r#"{
            // a comment
            "zeta": 1.0, "alpha": [1, {"b": 2, "a": {}}, []], "a b": null, "big": 1e21,
            "small": 1e-7, "u": "h\u00e9\u0001/\"", "end": {"x": true}, "continue": 1,
        }"#;
        assert_eq!(
            rendered("j.json", json),
            "return {\n\t[\"a b\"] = nil,\n\talpha = {1, {\n\t\ta = {\n\t\t},\n\t\tb = 2,\n\t}, {}},\n\
             \tbig = 1000000000000000000000,\n\tcontinue = 1,\n\t[\"end\"] = {\n\t\tx = true,\n\t},\n\
             \tsmall = 0.0000001,\n\tu = \"h\u{e9}\u{1}/\\\"\",\n\tzeta = 1,\n}"
        );
        assert_eq!(
            rendered("t.toml", "zeta = 1.0\nwhen = 2020-01-01\n[t]\nb=1\na=2\n"),
            "return {\n\tt = {\n\t\ta = 2,\n\t\tb = 1,\n\t},\n\twhen = \"2020-01-01\",\n\tzeta = 1,\n}"
        );
        assert_eq!(
            rendered(
                "y.yaml",
                "zeta: 1.0\nalpha: [1, 2]\nt:\n  b: yes\n  a: ~\n2: two\ntrue: x\n"
            ),
            "return {\n\tzeta = 1,\n\talpha = {1, 2},\n\tt = {\n\t\tb = \"yes\",\n\t\ta = nil,\n\t},\n\
             \t[2] = \"two\",\n\t[true] = \"x\",\n}"
        );
    }

    #[test]
    fn markdown_becomes_the_rich_text_a_label_shows() {
        for (markdown, rich) in [
            (
                "# A & B\n\nOne\n",
                "<font size=\"28\"><b>A &amp; B</b></font>\n\nOne",
            ),
            (
                "*a* **b** ~~c~~ `x<y`\nnext [at](https://a.b)",
                "<i>a</i> <b>b</b> <s>c</s> <font face=\"RobotoMono\">x&lt;y</font>\nnext at (https://a.b)",
            ),
            ("3. one\n4. two\n   - in\n", "3. one\n4. two\n  • in"),
            ("- [x] done\n- [ ] open\n", "• ☑ done\n• ☐ open"),
            ("- one\n\n- two\n", "• one\n\n• two"),
            ("> said\n\nafter", "&gt; said\n\nafter"),
            (
                "```lua\nprint(1)\n```\n",
                "<font face=\"RobotoMono\">[lua]\nprint(1)\n</font>",
            ),
            ("| H | I |\n|---|---|\n| a | b |\n", "H | I\na | b"),
            (
                "a\n\n---\n\n<i>b</i>",
                "a\n\n────────\n\n&lt;i&gt;b&lt;/i&gt;",
            ),
        ] {
            assert_eq!(markdown_to_roblox_rich_text(markdown), rich, "{markdown}");
        }
    }

    #[test]
    fn a_table_of_an_adapter_becomes_a_row_per_line() {
        let file = crate::tests::support::temp_dir("csv-text").join("t.csv");
        let render = |text: &str| {
            fs::write(&file, text).unwrap();
            render_adapter(&file, AdapterFormat::Csv)
                .map(|bytes| String::from_utf8(bytes).unwrap())
                .map_err(|error| format!("{error:#}"))
        };
        assert_eq!(
            render("id,say\n1,\"a, \"\"b\"\"\"\n").unwrap(),
            "return {{\n\tid = \"1\",\n\tsay = \"a, \\\"b\\\"\",\n}}"
        );
        assert_eq!(render("").unwrap(), "return {}");
        let refused = render("a,b\n1\n").unwrap_err();
        assert!(
            refused.contains("CSV row 2 has 1 columns; expected 2"),
            "{refused}"
        );
    }
}
