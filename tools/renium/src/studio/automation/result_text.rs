//! How a value returned by live Luau reads in text mode.
//!
//! A reader pays for every token of a result, and the shapes the bridge sends
//! are built for programs: full-precision floats, `{"_type":"Vector3",...}`
//! objects, one object per list item with its keys repeated. Text mode prints
//! the same information in the shortest form that still reads unambiguously;
//! `--output-mode json` keeps the bridge's values as they are. Text the code
//! built itself is never changed.

use std::collections::BTreeSet;

use serde_json::{Map, Number, Value};

/// Decimals a number keeps in text. Coordinates, sizes and times are read,
/// compared and typed back at this precision.
const DECIMALS: i32 = 3;

/// The most decimals a small difference is printed with.
const MOST_DECIMALS: i32 = 15;

/// A float as text mode prints it: three decimals. A value below 1 keeps
/// three significant digits instead (`0.000123`), and so does the distance of
/// a value from the whole number it would otherwise print as (`5.0001`, not
/// `5`), so a value that is not a whole number never reads as one. A
/// difference below what a double holds at that size is noise and is dropped.
fn rounded(value: f64) -> Number {
    if !value.is_finite() {
        return Number::from(0);
    }
    let whole = |value: f64| Number::from(value as i64);
    if value.abs() >= 1.0e15 {
        return Number::from_f64(value).unwrap_or_else(|| Number::from(0));
    }
    let nearest = value.round();
    let off = (value - nearest).abs();
    if off <= nearest.abs() * 1.0e-12 {
        return whole(nearest);
    }
    let vanishing = off < 0.5 * 10_f64.powi(-DECIMALS);
    let decimals = if vanishing || value.abs() < 1.0 {
        let size = if vanishing { off } else { value.abs() };
        // The first significant digit sits this many places after the point.
        let leading = (-size.log10()).ceil() as i32;
        (leading + DECIMALS - 1).clamp(DECIMALS, MOST_DECIMALS)
    } else {
        DECIMALS
    };
    let scale = 10_f64.powi(decimals);
    let short = (value * scale).round() / scale;
    if short == short.trunc() {
        return whole(short);
    }
    Number::from_f64(short).unwrap_or_else(|| Number::from(0))
}

fn number_text(value: f64) -> String {
    rounded(value).to_string()
}

fn joined(numbers: &[f64], separator: &str) -> String {
    numbers
        .iter()
        .map(|number| number_text(*number))
        .collect::<Vec<_>>()
        .join(separator)
}

/// A value the bridge sends as a `_type` object, read into what it prints as.
enum Typed {
    Nil,
    /// A value that is a few numbers, under the name it prints with.
    Numbers(&'static str, Vec<f64>),
    Instance {
        path: String,
        class: Option<String>,
    },
    /// A value the bridge sends as text that reads on its own.
    Text(String),
}

/// A pitch this close to straight up or down leaves yaw and roll as one
/// angle (the sine of 89.9 degrees).
const GIMBAL_LOCK: f64 = 0.999_998_5;

/// A CFrame as its position and, when it is rotated, its orientation in
/// degrees: the angles the Orientation property shows (applied Y, X, Z).
fn cframe_numbers(components: &[f64]) -> Option<Vec<f64>> {
    let [x, y, z, m00, m01, m02, m10, m11, m12, _, _, m22] = *components else {
        return None;
    };
    let angles = if m12.abs() >= GIMBAL_LOCK {
        // Looking straight up or down: the whole turn about Y is yaw.
        let pitch = -90_f64.copysign(m12);
        let yaw = if m12 < 0.0 {
            m01.atan2(m00)
        } else {
            (-m01).atan2(m00)
        };
        [pitch, yaw.to_degrees(), 0.0]
    } else {
        [(-m12).asin(), m02.atan2(m22), m10.atan2(m11)].map(f64::to_degrees)
    };
    // The angles are worked out from single-precision components, so what
    // lies past three decimals is the noise of that arithmetic.
    let angles = angles.map(|angle| (angle * 1000.0).round() / 1000.0);
    if angles.iter().all(|angle| *angle == 0.0) {
        return Some(vec![x, y, z]);
    }
    Some(vec![x, y, z, angles[0], angles[1], angles[2]])
}

/// What a `_type` object prints as, or None for a shape that stays an object.
fn typed(object: &Map<String, Value>) -> Option<Typed> {
    let numbers = |keys: &[&str]| {
        keys.iter()
            .map(|key| object.get(*key)?.as_f64())
            .collect::<Option<Vec<_>>>()
    };
    let text = |key: &str| Some(object.get(key)?.as_str()?.to_string());
    Some(match object.get("_type")?.as_str()? {
        "Nil" if object.len() == 1 => Typed::Nil,
        "Vector3" => Typed::Numbers("Vector3", numbers(&["x", "y", "z"])?),
        "Vector2" => Typed::Numbers("Vector2", numbers(&["x", "y"])?),
        "UDim" => Typed::Numbers("UDim", numbers(&["scale", "offset"])?),
        "UDim2" => Typed::Numbers(
            "UDim2",
            numbers(&["xScale", "xOffset", "yScale", "yOffset"])?,
        ),
        "Rect" => Typed::Numbers("Rect", numbers(&["minX", "minY", "maxX", "maxY"])?),
        "NumberRange" => Typed::Numbers("NumberRange", numbers(&["min", "max"])?),
        "BrickColor" => Typed::Numbers("BrickColor", numbers(&["number"])?),
        // Named for its 0-255 scale: `Color3(1, 1, 1)` would read as white.
        "Color3" => Typed::Numbers(
            "RGB",
            numbers(&["r", "g", "b"])?
                .into_iter()
                .map(|channel| (channel * 255.0).round())
                .collect(),
        ),
        "CFrame" => {
            let components = object
                .get("components")?
                .as_array()?
                .iter()
                .map(Value::as_f64)
                .collect::<Option<Vec<_>>>()?;
            Typed::Numbers("CFrame", cframe_numbers(&components)?)
        }
        "Instance" => {
            let path = text("path")?;
            let path = match path.strip_prefix("game.") {
                Some("") => "game",
                Some(below) => below,
                None => &path,
            };
            Typed::Instance {
                path: path.to_string(),
                class: text("className"),
            }
        }
        // `Enum.Material.Wood`, and `inf`, `-inf` or `nan`.
        "EnumItem" | "Float" if object.len() == 2 => Typed::Text(text("value")?),
        // A table the serializer gave up on keeps its marker.
        "Truncated" | "Cycle" => return None,
        // Any other type arrives as its `tostring`, which seldom names it.
        kind if object.len() == 2 => {
            let text = text("value")?;
            Typed::Text(if text.starts_with(kind) {
                text
            } else {
                format!("{kind}({text})")
            })
        }
        _ => return None,
    })
}

/// A typed value where it stands alone or inside a JSON line.
fn typed_text(value: &Typed) -> String {
    match value {
        Typed::Nil => "nil".to_string(),
        Typed::Numbers("CFrame", numbers) if numbers.len() == 6 => format!(
            "CFrame({}, rot {})",
            joined(&numbers[..3], ", "),
            joined(&numbers[3..], ", ")
        ),
        Typed::Numbers(name, numbers) => format!("{name}({})", joined(numbers, ", ")),
        Typed::Instance {
            path,
            class: Some(class),
        } => format!("{path} ({class})"),
        Typed::Instance { path, class: None } => path.clone(),
        Typed::Text(text) => text.clone(),
    }
}

/// The value with every number rounded and every typed value as its text, for
/// results that print inside a JSON line.
pub(crate) fn compact_value(value: &Value) -> Value {
    match value {
        Value::Number(number) if number.is_f64() => {
            Value::Number(rounded(number.as_f64().unwrap_or_default()))
        }
        Value::Array(items) => Value::Array(items.iter().map(compact_value).collect()),
        Value::Object(object) => match typed(object) {
            Some(Typed::Nil) => Value::Null,
            Some(value) => Value::String(typed_text(&value)),
            None => Value::Object(
                object
                    .iter()
                    .map(|(key, item)| (key.clone(), compact_value(item)))
                    .collect(),
            ),
        },
        other => other.clone(),
    }
}

/// Text in a row as it is, unless it would read as several cells, as a value
/// of another kind or as the header of a list.
fn bare(text: &str) -> bool {
    !text.is_empty()
        && !text.contains(char::is_whitespace)
        && !text.starts_with(['"', '[', '{'])
        && !text.ends_with(':')
        && !matches!(text, "nil" | "true" | "false")
        && text.parse::<f64>().is_err()
}

fn text_cell(text: &str) -> String {
    if bare(text) {
        text.to_string()
    } else {
        Value::String(text.to_string()).to_string()
    }
}

/// The type every value of a column shares, when all of them are the same few
/// numbers: the header names it once and the cells hold the numbers alone.
fn column_type(records: &[&Map<String, Value>], key: &str) -> Option<&'static str> {
    let mut shared = None;
    for record in records {
        let name = match record.get(key) {
            None | Some(Value::Null) => continue,
            Some(Value::Object(object)) => match typed(object)? {
                Typed::Nil => continue,
                Typed::Numbers(name, _) => name,
                _ => return None,
            },
            Some(_) => return None,
        };
        if *shared.get_or_insert(name) != name {
            return None;
        }
    }
    shared
}

/// One cell of a row, or None for a value a cell cannot hold.
fn cell(value: Option<&Value>, column: Option<&str>) -> Option<String> {
    Some(match value {
        None | Some(Value::Null) => "nil".to_string(),
        Some(Value::String(text)) => text_cell(text),
        Some(Value::Object(object)) => match typed(object)? {
            Typed::Nil => "nil".to_string(),
            Typed::Numbers(_, numbers) if column.is_some() => joined(&numbers, ","),
            Typed::Numbers(name, numbers) => format!("{name}({})", joined(&numbers, ",")),
            Typed::Instance { path, .. } => text_cell(&path),
            Typed::Text(text) => text_cell(&text),
        },
        Some(Value::Array(items)) => {
            if !items
                .iter()
                .all(|item| matches!(item, Value::Number(_) | Value::Bool(_)))
            {
                return None;
            }
            compact_value(&Value::Array(items.clone())).to_string()
        }
        Some(scalar) => compact_value(scalar).to_string(),
    })
}

/// A list of records as a header line and one line per record: the keys are
/// printed once. A record may lack a key another has (a nil field is no field
/// in Luau), as long as the list still reads as one table.
fn rows(items: &[Value]) -> Option<String> {
    if items.len() < 2 {
        return None;
    }
    let records = items
        .iter()
        .map(|item| {
            item.as_object()
                .filter(|record| !record.is_empty() && !record.contains_key("_type"))
        })
        .collect::<Option<Vec<_>>>()?;
    let keys = records
        .iter()
        .flat_map(|record| record.keys())
        .collect::<BTreeSet<_>>();
    if keys
        .iter()
        .any(|key| key.is_empty() || key.contains(|c: char| c.is_whitespace() || c == ':'))
    {
        return None;
    }
    let filled = records.iter().map(|record| record.len()).sum::<usize>();
    if filled * 4 < records.len() * keys.len() * 3 {
        return None;
    }
    let columns = keys
        .iter()
        .map(|key| (key.as_str(), column_type(&records, key)))
        .collect::<Vec<_>>();
    let header = columns
        .iter()
        .map(|(key, column)| match column {
            Some(name) => format!("{key}:{name}"),
            None => key.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    let mut lines = vec![header];
    for record in &records {
        let cells = columns
            .iter()
            .map(|(key, column)| cell(record.get(*key), *column))
            .collect::<Option<Vec<_>>>()?;
        lines.push(cells.join(" "));
    }
    Some(lines.join("\n"))
}

/// A list of one-line strings as those lines.
fn string_lines(items: &[Value]) -> Option<String> {
    if items.len() < 2 {
        return None;
    }
    items
        .iter()
        .map(|item| {
            item.as_str().filter(|text| {
                !text.trim().is_empty()
                    && !text.contains('\n')
                    && !text.ends_with(':')
                    && !reads_as_another_value(text)
            })
        })
        .collect::<Option<Vec<_>>>()
        .map(|lines| lines.join("\n"))
}

/// A list that prints as lines of its own instead of one JSON line.
fn block(value: &Value) -> Option<String> {
    let items = value.as_array()?;
    rows(items).or_else(|| string_lines(items))
}

/// The lines a run prints around its values. A returned string that starts
/// like one is quoted.
const LINE_MARKS: [&str; 8] = [
    "[print] ",
    "[warn] ",
    "[error] ",
    "[info] ",
    "note: ",
    "hint: ",
    "error: ",
    "... (cut: ",
];

/// Whether a returned string, printed as it is, would read as something
/// else: another value (`nil`, `true`, a number, a JSON value), the `ok` of a
/// run that returned nothing, or one of the lines a run prints around its
/// values.
fn reads_as_another_value(text: &str) -> bool {
    text.is_empty()
        || matches!(text, "nil" | "ok")
        || serde_json::from_str::<Value>(text).is_ok()
        || LINE_MARKS.iter().any(|mark| text.starts_with(mark))
}

/// One returned value as text mode prints it: a string as it is, `nil`, a
/// typed value in its short form, anything else as compact JSON. A string
/// that holds a JSON table prints as that table, without the layer of
/// escapes.
///
/// The only value of a run (`alone`) may spread over lines: a list of records
/// prints as a header and rows, a list of strings as lines, and a table that
/// holds such lists prints them under their keys, after its other fields.
/// Beside other values those forms would run into their neighbours.
pub(crate) fn value_text(value: &Value, alone: bool) -> String {
    match value {
        Value::String(text) => {
            if let Ok(table @ (Value::Array(_) | Value::Object(_))) =
                serde_json::from_str::<Value>(text)
            {
                return value_text(&table, alone);
            }
            if reads_as_another_value(text) {
                value.to_string()
            } else {
                text.clone()
            }
        }
        Value::Null => "nil".to_string(),
        Value::Array(_) if alone => {
            block(value).unwrap_or_else(|| compact_value(value).to_string())
        }
        Value::Object(object) => match typed(object) {
            Some(value) => typed_text(&value),
            None if alone => table_text(object),
            None => compact_value(value).to_string(),
        },
        other => compact_value(other).to_string(),
    }
}

fn table_text(object: &Map<String, Value>) -> String {
    let mut fields = Map::new();
    let mut blocks = Vec::new();
    for (key, item) in object {
        match block(item) {
            Some(lines) => blocks.push(format!("{key}:\n{lines}")),
            None => {
                fields.insert(key.clone(), compact_value(item));
            }
        }
    }
    if blocks.is_empty() {
        return Value::Object(fields).to_string();
    }
    if !fields.is_empty() {
        blocks.insert(0, Value::Object(fields).to_string());
    }
    blocks.join("\n")
}
