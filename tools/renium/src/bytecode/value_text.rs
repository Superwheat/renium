//! Stored values as the text forms of `rbx tr`, `rbx f` and `rbx in` print
//! them.

use rbx_dom_weak::types::{BrickColor, Color3uint8, TerrainMaterials};
use serde_json::{Map, Number, Value, json};

use crate::bytecode::edit::orientation_from_rotation_rows;
use crate::bytecode::explorer::compact_path_string;
use crate::project::place_diff_values::{ALL_TERRAIN_MATERIALS, decode_material_colors};
use crate::rbx::encode::curve_points;
use crate::rbx::given::names_constructor;
use crate::settings::bytecode::canonical_attribute_value;

/// Where a value prints: in a row of fields, where a space ends it, or alone
/// up to the end of its line.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Place {
    Row,
    Line,
}

const CORNER_RADII: [&str; 4] = [
    "BottomLeftRadius",
    "BottomRightRadius",
    "TopLeftRadius",
    "TopRightRadius",
];

/// The shown fields of one instance in print order: `Name=value` for each
/// property, `@Name=value` for each attribute and, in one last entry, its
/// tags as `#tag` words. Four equal corner radii print as one CornerRadius.
pub(crate) fn field_texts(
    properties: Option<&Value>,
    attributes: Option<&Value>,
    place: Place,
) -> Vec<String> {
    let mut texts = Vec::new();
    let mut tags = None;
    let radius = |name: &str| properties.and_then(|properties| properties.get(name));
    let one_radius = radius(CORNER_RADII[0]).is_some()
        && CORNER_RADII
            .iter()
            .all(|name| radius(name) == radius(CORNER_RADII[0]));
    for (name, value) in entries(properties) {
        if one_radius && CORNER_RADII.contains(&name.as_str()) {
            if name == CORNER_RADII[0] {
                texts.push(format!("CornerRadius={}", value_text(value, place)));
            }
            continue;
        }
        if name == "Tags"
            && let Some(words) = tag_words(value)
        {
            tags = Some(words);
            continue;
        }
        texts.push(format!("{}={}", field_name(name), value_text(value, place)));
    }
    for (name, value) in entries(attributes) {
        texts.push(format!(
            "@{}={}",
            field_name(name),
            value_text(value, place)
        ));
    }
    texts.extend(tags.filter(|words| !words.is_empty()));
    texts
}

fn entries(record: Option<&Value>) -> impl Iterator<Item = (&String, &Value)> {
    record.and_then(Value::as_object).into_iter().flatten()
}

/// One stored value in the shortest text that still reads as that value:
/// a trimmed number, a string quoted only when it would not read as one,
/// `x,y,z`, a UDim as `scale,offset` and a UDim2 as `{xs,xo},{ys,yo}`, a
/// color as `#rrggbb`, a CFrame as `x,y,z;rx,ry,rz` (position, then
/// Orientation in degrees), an enum by its item name, a font as
/// `GothamSSm,Bold`, a BrickColor by its name, a Rect, a range and physical
/// properties as the list of their numbers, a sequence as the list of its
/// values, with their times unless those are even, a reference as the dotted
/// path of its target or `nil`, a binary payload as its type and size, and
/// anything else as compact JSON. `-p NAME=TEXT` takes each of these texts but
/// that of a payload.
pub(crate) fn value_text(value: &Value, place: Place) -> String {
    let typed = canonical_attribute_value(value).or_else(|| shown_payload(value));
    let value = typed.as_ref().unwrap_or(value);
    match value {
        Value::Null => "nil".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number_text(number),
        Value::String(text) => string_text(text, place),
        Value::Object(object) => font_text(object, place)
            .or_else(|| typed_text(object, place))
            .unwrap_or_else(|| json_text(value)),
        Value::Array(_) => json_text(value),
    }
}

/// What a reader is shown of a binary payload: the colors of the terrain's
/// materials by their names, the points of a sound's falloff, or else its type
/// and its size.
pub(crate) fn shown_payload(value: &Value) -> Option<Value> {
    let held = crate::settings::held::resolve(value);
    let payload = held.as_object()?.get("base64")?.as_str()?;
    if held["_type"] == "MaterialColors"
        && let Some(colors) = decode_material_colors(&held)
    {
        let color = |material: TerrainMaterials| {
            let Color3uint8 { r, g, b } = colors.get_color(material);
            let color = format!("#{r:02x}{g:02x}{b:02x}");
            (format!("{material:?}"), Value::String(color))
        };
        return Some(Value::Object(
            ALL_TERRAIN_MATERIALS.into_iter().map(color).collect(),
        ));
    }
    if let Some(points) = curve_points(&held) {
        let number = |part: f32| match part.fract() == 0.0 {
            true => json!(part as i64),
            false => json!(part.to_string().parse::<f64>().unwrap_or_default()),
        };
        return Some(json!(
            points
                .iter()
                .map(|point| point.map(number))
                .collect::<Vec<_>>()
        ));
    }
    let padding = payload.bytes().rev().take_while(|byte| *byte == b'=');
    let bytes = (payload.len() / 4 * 3).saturating_sub(padding.count());
    Some(json!({ "_type": held["_type"], "bytes": bytes }))
}

fn part_text(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(component_text)
}

fn list_text(object: &Map<String, Value>, names: &[&str]) -> Option<String> {
    let parts = names.iter().map(|name| part_text(object, name));
    Some(format!(
        "[{}]",
        parts.collect::<Option<Vec<_>>>()?.join(",")
    ))
}

fn sequence_text(
    object: &Map<String, Value>,
    text: impl Fn(&Map<String, Value>) -> Option<String>,
) -> Option<String> {
    let keypoints = object.get("keypoints")?.as_array()?;
    let last = keypoints.len().checked_sub(1)?.max(1) as f64;
    let envelope = |keypoint: &Map<String, Value>| {
        part_text(keypoint, "envelope").filter(|envelope| envelope != "0")
    };
    let even = keypoints.iter().enumerate().all(|(index, keypoint)| {
        let time = keypoint.get("time").and_then(Value::as_f64);
        time.is_some_and(|time| (time - index as f64 / last).abs() < 1e-6)
            && keypoint
                .as_object()
                .is_some_and(|keypoint| envelope(keypoint).is_none())
    });
    let texts = keypoints.iter().map(|keypoint| {
        let keypoint = keypoint.as_object()?;
        let value = text(keypoint)?;
        if even {
            return Some(value);
        }
        let time = part_text(keypoint, "time")?;
        let envelope = envelope(keypoint).map_or_else(String::new, |height| format!(",{height}"));
        Some(format!("[{time},{value}{envelope}]"))
    });
    Some(format!(
        "[{}]",
        texts.collect::<Option<Vec<_>>>()?.join(",")
    ))
}

fn physical_text(object: &Map<String, Value>) -> Option<String> {
    if object.get("customPhysics").and_then(Value::as_bool) == Some(false) {
        return Some("Default".to_string());
    }
    let names = [
        "density",
        "friction",
        "elasticity",
        "frictionWeight",
        "elasticityWeight",
        "acousticAbsorption",
    ];
    let shown = match part_text(object, names[5]).is_none_or(|absorption| absorption == "1") {
        true => 5,
        false => 6,
    };
    list_text(object, &names[..shown])
}

fn typed_text(object: &Map<String, Value>, place: Place) -> Option<String> {
    let part = |key: &str| part_text(object, key);
    let kind = object.get("_type")?.as_str()?;
    match kind {
        "Vector3" | "Vector3int16" => Some(format!("{},{},{}", part("x")?, part("y")?, part("z")?)),
        "Vector2" | "Vector2int16" => Some(format!("{},{}", part("x")?, part("y")?)),
        "UDim" => Some(format!("{},{}", part("scale")?, part("offset")?)),
        "UDim2" => Some(format!(
            "{{{},{}}},{{{},{}}}",
            part("xScale")?,
            part("xOffset")?,
            part("yScale")?,
            part("yOffset")?
        )),
        "Color3" => color_text(object),
        "CFrame" => cframe_text(object.get("components")?.as_array()?),
        "Rect" => list_text(object, &["minX", "minY", "maxX", "maxY"]),
        "NumberRange" => list_text(object, &["min", "max"]),
        "NumberSequence" => sequence_text(object, |keypoint| part_text(keypoint, "value")),
        "ColorSequence" => sequence_text(object, |keypoint| {
            color_text(keypoint.get("value")?.as_object()?)
        }),
        "PhysicalProperties" => physical_text(object),
        "BrickColor" => {
            let number = u16::try_from(object.get("number")?.as_u64()?).ok()?;
            Some(string_text(
                &BrickColor::from_number(number)?.to_string(),
                place,
            ))
        }
        "EnumItem" => Some(string_text(object.get("name")?.as_str()?, place)),
        "Ref" => reference_text(object, place),
        _ => wrapped_text(kind, object, place),
    }
}

/// A typed object that only wraps one scalar prints as that scalar, and a
/// binary payload as `<Type N bytes>`.
fn wrapped_text(kind: &str, object: &Map<String, Value>, place: Place) -> Option<String> {
    if object.len() != 2 {
        return None;
    }
    if let Some(bytes) = object.get("bytes") {
        return Some(format!("<{kind} {bytes} bytes>"));
    }
    match object.get("value")? {
        Value::String(text)
            if kind == "Float" && matches!(text.as_str(), "inf" | "-inf" | "nan") =>
        {
            Some(text.clone())
        }
        inner @ (Value::String(_) | Value::Number(_) | Value::Bool(_)) => {
            Some(value_text(inner, place))
        }
        _ => None,
    }
}

/// One number of a composite value; a non-finite one is stored as a marker
/// object.
fn component_text(value: &Value) -> Option<String> {
    match value {
        Value::Number(number) => Some(number_text(number)),
        Value::Object(object) if object.get("_type").and_then(Value::as_str) == Some("Float") => {
            wrapped_text("Float", object, Place::Row)
        }
        _ => None,
    }
}

fn color_text(object: &Map<String, Value>) -> Option<String> {
    let channel = |key: &str| {
        let value = object.get(key)?.as_f64()?;
        (0.0..=1.0)
            .contains(&value)
            .then(|| (value * 255.0).round() as u8)
    };
    Some(format!(
        "#{:02x}{:02x}{:02x}",
        channel("r")?,
        channel("g")?,
        channel("b")?
    ))
}

fn font_text(object: &Map<String, Value>, place: Place) -> Option<String> {
    let item = |key: &str| {
        let text = object.get(key)?.as_str()?;
        Some(text.rsplit('.').next().unwrap_or(text))
    };
    let family = object.get("family")?.as_str()?;
    let family = family
        .strip_prefix("rbxasset://fonts/families/")
        .and_then(|file| file.strip_suffix(".json"))
        .unwrap_or(family);
    let mut text = format!("{family},{}", item("weight")?);
    let style = item("style")?;
    if style != "Normal" {
        text.push_str(&format!(",{style}"));
    }
    Some(string_text(&text, place))
}

fn cframe_text(components: &[Value]) -> Option<String> {
    let numbers = components
        .iter()
        .map(Value::as_f64)
        .collect::<Option<Vec<_>>>()?;
    let [x, y, z, rotation @ ..] = numbers.as_slice() else {
        return None;
    };
    let rotation: &[f64; 9] = rotation.try_into().ok()?;
    let [rx, ry, rz] = orientation_from_rotation_rows([
        [rotation[0], rotation[1], rotation[2]],
        [rotation[3], rotation[4], rotation[5]],
        [rotation[6], rotation[7], rotation[8]],
    ]);
    Some(format!(
        "{},{},{};{},{},{}",
        float_text(*x),
        float_text(*y),
        float_text(*z),
        float_text(rounded_degrees(rx)),
        float_text(rounded_degrees(ry)),
        float_text(rounded_degrees(rz))
    ))
}

fn reference_text(object: &Map<String, Value>, place: Place) -> Option<String> {
    if object.len() == 1 {
        return Some("nil".to_string());
    }
    if let Some(path) = object.get("path") {
        return Some(string_text(path.as_str()?, place));
    }
    let segments = object
        .get("pathSegments")?
        .as_array()?
        .iter()
        .map(|segment| segment.as_str().map(str::to_string))
        .collect::<Option<Vec<_>>>()?;
    let ordinals = object
        .get("pathOrdinals")
        .and_then(Value::as_array)
        .and_then(|ordinals| {
            ordinals
                .iter()
                .map(|ordinal| ordinal.as_u64().map(|ordinal| ordinal as usize))
                .collect::<Option<Vec<_>>>()
        });
    compact_path_string(&segments, ordinals.as_deref()).map(|path| string_text(&path, place))
}

fn tag_words(value: &Value) -> Option<String> {
    let word = |tag: &str| match tag.contains(',') {
        true => Value::from(tag).to_string(),
        false => string_text(tag, Place::Row),
    };
    let words = value
        .as_array()?
        .iter()
        .map(|tag| Some(format!("#{}", word(tag.as_str()?))))
        .collect::<Option<Vec<_>>>()?;
    Some(words.join(" "))
}

fn field_name(name: &str) -> String {
    if !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.'))
    {
        name.to_string()
    } else {
        Value::String(name.to_string()).to_string()
    }
}

fn string_text(text: &str, place: Place) -> String {
    if reads_as_itself(text, place) {
        text.to_string()
    } else {
        Value::String(text.to_string()).to_string()
    }
}

/// Whether a string printed without quotes reads back as the same string:
/// nothing in it ends the value early or reads as a line break, and it is not
/// the text of a value of another kind (`nil`, a boolean, numbers, a quoted or
/// bracketed form, an enum item, a Luau constructor).
fn reads_as_itself(text: &str, place: Place) -> bool {
    let ends_value = |ch: char| ch.is_control() || (place == Place::Row && ch.is_whitespace());
    !text.is_empty()
        && text.trim() == text
        && !text.contains(ends_value)
        && !text.starts_with(['"', '#', '@', '{', '[', '<'])
        && !text.contains("\\n")
        && !text.starts_with("Enum.")
        && !names_constructor(text)
        && !matches!(text, "nil" | "null" | "true" | "false")
        && !text
            .split([',', ';'])
            .all(|part| part.trim().parse::<f64>().is_ok())
}

fn number_text(number: &Number) -> String {
    match number.as_f64() {
        Some(float) if number.is_f64() => float_text(float),
        _ => number.to_string(),
    }
}

/// A float without a leading zero: whole where six digits write it (`1`,
/// `-12.5`, `1.0004`), as a value set by hand, else to three decimals (`.582`).
/// One too small or too large for decimals has an exponent (`3.12e-4`) and else
/// three digits, so only zero prints as `0`.
fn float_text(value: f64) -> String {
    if value == 0.0 {
        return "0".to_string();
    }
    let single = value as f32;
    let shortest = match f64::from(single) == value {
        true => format!("{single:e}"),
        false => format!("{value:e}"),
    };
    let digits = shortest.split('e').next().unwrap_or_default();
    let is_short = digits.bytes().filter(u8::is_ascii_digit).count() <= 6;
    let value = shortest.parse().unwrap_or(value);
    if !(0.0005..1e15).contains(&value.abs()) {
        let text = match is_short {
            true => shortest,
            false => format!("{value:.2e}"),
        };
        return match text.split_once('e') {
            Some((mantissa, exponent)) => format!("{}e{exponent}", trim_decimals(mantissa)),
            None => text,
        };
    }
    let text = match is_short {
        true => value.to_string(),
        false => format!("{value:.3}"),
    };
    let trimmed = trim_decimals(&text);
    match trimmed.strip_prefix("-0.") {
        Some(decimals) => format!("-.{decimals}"),
        None => trimmed
            .strip_prefix("0.")
            .map_or_else(|| trimmed.to_string(), |decimals| format!(".{decimals}")),
    }
}

/// Whether two numbers are the same, or print the same. Two that lie further
/// apart than a print rounds never do.
pub(crate) fn same_number(left: f64, right: f64) -> bool {
    let apart = (left - right).abs() > 0.002 + 0.02 * left.abs().max(right.abs());
    left as f32 == right as f32 || !apart && float_text(left) == float_text(right)
}

fn trim_decimals(text: &str) -> &str {
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        text
    }
}

/// An angle in degrees to three decimals, with float noise around zero
/// dropped and a half turn always positive, so equal rotations are alike.
pub(crate) fn rounded_degrees(degrees: f64) -> f64 {
    let rounded = (degrees * 1000.0).round() / 1000.0;
    if rounded == -180.0 {
        180.0
    } else {
        rounded + 0.0
    }
}

fn json_text(value: &Value) -> String {
    let mut shortened = value.clone();
    crate::app::output::shorten_single_precision_floats(&mut shortened);
    shortened.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_prints_as_it_was_set_or_to_three_decimals() {
        for (value, text) in [
            (0.0, "0"),
            (1.0, "1"),
            (-12.5, "-12.5"),
            (f64::from(1.0004_f32), "1.0004"),
            (0.10004, ".10004"),
            (-0.0625, "-.0625"),
            (f64::from(0.333_333_34_f32), ".333"),
            (12.345_678, "12.346"),
            (1_234_567.0, "1234567"),
            (0.000_123_45, "1.2345e-4"),
            (0.000_123_456_78, "1.23e-4"),
        ] {
            assert_eq!(float_text(value), text, "{value}");
        }
    }

    #[test]
    fn a_text_and_a_whole_number_print_as_they_are() {
        assert_eq!(value_text(&json!(""), Place::Line), "\"\"");
        let whole = json!(9_007_199_254_740_993_i64);
        assert_eq!(value_text(&whole, Place::Line), "9007199254740993");
        let texts = field_texts(Some(&json!({"Names": ["a", "b"]})), None, Place::Row);
        assert!(texts.concat().starts_with("Names="), "{texts:?}");
    }

    #[test]
    fn fonts_and_equal_corner_radii_print_in_their_short_form() {
        let radius = |offset: i64| json!({"_type": "UDim", "scale": 0, "offset": offset});
        let texts = |properties: Value| field_texts(Some(&properties), None, Place::Row).join(" ");
        let mut corners = json!({
            "BottomLeftRadius": radius(12),
            "BottomRightRadius": radius(12),
            "FontFace": {"family": "rbxasset://fonts/families/GothamSSm.json", "weight": "Bold", "style": "Normal"},
            "TopLeftRadius": radius(12),
            "TopRightRadius": radius(12),
        });
        assert_eq!(
            texts(corners.clone()),
            "CornerRadius=0,12 FontFace=GothamSSm,Bold"
        );
        corners["TopLeftRadius"] = radius(0);
        corners["FontFace"] = json!({"_type": "Font", "family": "rbxassetid://12187365364", "weight": "Enum.FontWeight.Medium", "style": "Enum.FontStyle.Italic"});
        assert_eq!(
            texts(corners),
            "BottomLeftRadius=0,12 BottomRightRadius=0,12 FontFace=rbxassetid://12187365364,Medium,Italic TopLeftRadius=0,0 TopRightRadius=0,12"
        );
    }
}
