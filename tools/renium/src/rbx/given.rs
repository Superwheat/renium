//! The value of an edit as a caller writes it: the text of `NAME=VALUE`, or a
//! JSON value of a batch. The type of what it is given to says how it reads.

use std::cell::OnceCell;

use anyhow::{Result, anyhow, bail};
use mlua::LuaSerdeExt;
use rbx_dom_weak::types::VariantType as RbxVariantType;
use rbx_reflection::DataType as RbxDataType;
use serde_json::{Value, json};

use crate::rbx::encode::{rbx_logical_property_name, rbx_property_descriptor};

/// How the text of a value reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Reads {
    /// As it stands, with `\n` as a line break where it is no JSON.
    Text,
    /// As it stands.
    Source,
    /// As JSON, a Luau constructor or a short form of the type.
    Typed,
    /// As `Typed`, but what is quoted stays text: no type is known.
    Open,
}

impl Reads {
    pub(crate) fn of_property(class_name: &str, name: &str) -> Self {
        if name.eq_ignore_ascii_case("Source") {
            return Self::Source;
        }
        if name.eq_ignore_ascii_case("Parent") {
            return Self::Open;
        }
        let database = rbx_reflection_database::get().ok();
        let descriptor = database.and_then(|database| {
            let known = |name: &str| rbx_property_descriptor(database, class_name, name);
            known(name).or_else(|| known(rbx_logical_property_name(database, class_name, name)?))
        });
        match descriptor.map(|descriptor| &descriptor.data_type) {
            Some(RbxDataType::Value(RbxVariantType::String)) => Self::Text,
            Some(_) => Self::Typed,
            None => Self::Open,
        }
    }

    /// The JSON of a value given as text; a JSON value of a batch is one
    /// already, but for the text of a property that holds none.
    pub(crate) fn read(self, value: Value) -> Result<Value> {
        let text = match (given_text(&value), value.as_str(), self) {
            (Some(text), ..) | (None, Some(text), Self::Typed) => text,
            (None, Some(text), Self::Open) => return Ok(constructed(text)?.unwrap_or(value)),
            _ => return Ok(value),
        };
        let json = serde_json::from_str::<Value>(text);
        if text.starts_with('"') && !matches!(json, Ok(Value::String(_))) {
            bail!("{text} is no whole JSON string; write the text without quotes, or \"text\"");
        }
        match (self, json) {
            _ if text == "nil" => Ok(Value::Null),
            (Self::Typed, Ok(value @ Value::String(_))) => self.read(value),
            (_, Ok(value @ (Value::Null | Value::String(_)))) => Ok(value),
            (Self::Typed | Self::Open, Ok(value)) => Ok(value),
            (Self::Typed | Self::Open, Err(_)) => {
                Ok(constructed(text)?.unwrap_or_else(|| text.into()))
            }
            (Self::Text, Err(_)) => Ok(with_line_breaks(text).into()),
            (Self::Text | Self::Source, _) => Ok(text.into()),
        }
    }
}

/// The value of `NAME=TEXT`, kept as the text until the type is known.
pub(crate) fn given(text: &str) -> Value {
    json!({ "_type": "Text", "value": text })
}

/// The text of a value `given` made.
pub(crate) fn given_text(value: &Value) -> Option<&str> {
    let object = value.as_object()?;
    (object.get("_type")? == "Text").then(|| object.get("value")?.as_str())?
}

pub(crate) fn with_line_breaks(text: &str) -> String {
    text.replace("\\n", "\n")
}

/// Whether `text` is a Luau constructor call, as `UDim2.fromScale(0.5, 1)`, a
/// constant such as `Vector3.zero`, or a product of CFrames.
pub(crate) fn names_constructor(text: &str) -> bool {
    const TYPES: [&str; 20] = [
        "Axes",
        "BrickColor",
        "CFrame",
        "Color3",
        "ColorSequence",
        "ColorSequenceKeypoint",
        "Content",
        "Faces",
        "Font",
        "NumberRange",
        "NumberSequence",
        "NumberSequenceKeypoint",
        "PhysicalProperties",
        "Ray",
        "Rect",
        "UDim",
        "UDim2",
        "Vector2",
        "Vector3",
        "math",
    ];
    const CONSTANTS: [&str; 8] = [
        "zero", "one", "identity", "xAxis", "yAxis", "zAxis", "huge", "pi",
    ];
    let Some((kind, rest)) = text.trim_start_matches('-').split_once('.') else {
        return false;
    };
    let calls = text.ends_with(')')
        && rest
            .split_once('(')
            .is_some_and(|(name, _)| name.chars().all(char::is_alphanumeric));
    TYPES.contains(&kind) && (calls || CONSTANTS.contains(&rest))
}

/// The value that a Luau constructor with constant arguments makes; None for
/// other text.
pub(crate) fn constructed(text: &str) -> Result<Option<Value>> {
    let text = text.trim();
    if !names_constructor(text) {
        return Ok(None);
    }
    thread_local! {
        static LIBRARY: OnceCell<Library> = const { OnceCell::new() };
    }
    let made = LIBRARY.with(|library| {
        if library.get().is_none() {
            let _ = library.set(Library::load()?);
        }
        library
            .get()
            .map_or(Ok(Value::Null), |library| library.evaluate(text))
    });
    made.map(Some).map_err(|error| {
        let error = error.to_string();
        let reason = error.lines().next().unwrap_or_default();
        let reason = reason
            .rsplit_once(":1: ")
            .map_or(reason, |(_, reason)| reason)
            .trim_start_matches("runtime error: ");
        anyhow!("`{text}` does not read: {reason}")
    })
}

struct Library {
    lua: mlua::Lua,
    constructors: mlua::Table,
    plain: mlua::Function,
}

impl Library {
    fn load() -> mlua::Result<Self> {
        let lua = mlua::Lua::new();
        // Each value is read once: machine code of it would never pay off.
        lua.enable_jit(false);
        let (constructors, plain) = lua.load(include_str!("constructors.luau")).eval()?;
        Ok(Self {
            lua,
            constructors,
            plain,
        })
    }

    fn evaluate(&self, text: &str) -> mlua::Result<Value> {
        let chunk = self.lua.load(format!("return {text}"));
        let made = chunk
            .set_environment(self.constructors.clone())
            .eval::<mlua::Value>()?;
        self.lua.from_value(self.plain.call(made)?)
    }
}
