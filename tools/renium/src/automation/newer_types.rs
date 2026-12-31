//! Adds to the types that the type checker reads what a newer Studio has than
//! the one they are of. What its methods take and give is not told there, so
//! any use of them passes.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;

use rbx_dom_weak::types::VariantType;
use rbx_reflection::{ClassDescriptor, ClassTag, DataType, Scriptability};
use rbx_reflection_database::Additions;

use crate::roblox::classes::lists_of;

const ENUMS: &str = "\ntype ENUM_LIST = {\n";
const CREATABLE: &str = "\"CREATABLE_INSTANCES\": [";
const SERVICES: &str = "\"SERVICES\": [";

/// The line of each member by its name.
type Lines<'a> = BTreeMap<&'a str, String>;

pub(super) fn add(types: &mut String, newer: &Additions<'_>) {
    for (name, known) in &newer.database.enums {
        let items = known.items.keys().filter(|item| is_word(item));
        let items = items.map(|item| (*item, format!("{item}: Enum{name}")));
        add_enum(types, name, items.collect());
    }
    let members = lists_of(newer.members);
    let classes = &newer.database.classes;
    let mut names = BTreeSet::from_iter(members.keys().chain(classes.keys()).copied());
    let mut left = names.len();
    // A new class comes after the one it extends.
    while left > 0 {
        names.retain(|name| {
            let class = classes.get(name);
            let above = class.and_then(|class| class.superclass);
            if above.is_some_and(|above| !is_known(types, above)) {
                return true;
            }
            let lists = members.get(name).copied().unwrap_or_default();
            add_class(types, name, class, lines_of(lists, class));
            false
        });
        left = if names.len() < left { names.len() } else { 0 };
    }
}

fn is_word(name: &str) -> bool {
    let mut signs = name.chars();
    signs.all(|sign| sign.is_ascii_alphanumeric() || sign == '_')
}

fn is_known(types: &str, name: &str) -> bool {
    types.contains(&format!("\ndeclare extern type {name} "))
}

fn lines_of<'a>(lists: &'a str, class: Option<&'a ClassDescriptor<'_>>) -> Lines<'a> {
    let mut lines = Lines::new();
    let forms = ["", "function ", ""].into_iter().zip([
        ": RBXScriptSignal<...any>",
        "(self, ...: any): ...any",
        ": (...any) -> ...any",
    ]);
    for (list, (before, after)) in lists.split(':').zip(forms) {
        let names = list.split_whitespace();
        lines.extend(names.map(|name| (name, format!("{before}{name}{after}"))));
    }
    let properties = class
        .into_iter()
        .flat_map(|class| class.properties.values());
    let properties = properties.filter(|property| {
        !matches!(property.scriptability, Scriptability::None) && is_word(property.name)
    });
    lines.extend(properties.map(|property| {
        let line = format!("{}: {}", property.name, type_of(&property.data_type));
        (property.name, line)
    }));
    lines
}

fn type_of(kind: &DataType<'_>) -> String {
    use VariantType as Of;
    let kind = match kind {
        DataType::Enum(name) => return format!("Enum{name}"),
        DataType::Value(kind) => kind,
        _ => return "any".into(),
    };
    match kind {
        Of::Bool => "boolean".into(),
        Of::Int32 | Of::Int64 | Of::Float32 | Of::Float64 => "number".into(),
        Of::String | Of::ContentId => "string".into(),
        Of::CFrame | Of::Color3 | Of::Content | Of::Font | Of::UDim | Of::UDim2 | Of::Vector2 => {
            format!("{kind:?}")
        }
        Of::Vector3 | Of::NumberRange | Of::NumberSequence | Of::ColorSequence => {
            format!("{kind:?}")
        }
        _ => "any".into(),
    }
}

fn body(lines: &Lines<'_>) -> String {
    lines.values().fold(String::new(), |mut body, line| {
        let _ = writeln!(body, "\t{line}");
        body
    })
}

/// Adds the lines whose member the type `name` lacks, or says that there is no
/// such type.
fn add_to_known(types: &mut String, name: &str, lines: &mut Lines<'_>) -> bool {
    let Some(at) = types.find(&format!("\ndeclare extern type {name} ")) else {
        return false;
    };
    let Some(start) = types[at..].find(" with").map(|with| at + with + 5) else {
        return false;
    };
    let held = types[start..].split("\nend").next().unwrap_or_default();
    let held = held.lines().take_while(|line| line.trim() != "end");
    let held = held.filter_map(|line| {
        let line = line.trim_start().trim_start_matches("function ");
        line.split([':', '(']).next()
    });
    let held = held.collect::<HashSet<_>>();
    lines.retain(|name, _| !held.contains(name));
    let new = format!("\n{}", body(lines));
    types.insert_str(start, &new);
    true
}

fn add_enum(types: &mut String, name: &str, mut items: Lines<'_>) {
    let list = format!("Enum{name}_INTERNAL");
    if add_to_known(types, &list, &mut items) {
        return;
    }
    if let Some(at) = types.find(ENUMS) {
        types.insert_str(at + ENUMS.len(), &format!("\t{name}: {list},\n"));
        let items = body(&items);
        types.insert_str(
            at,
            &format!(
                "\ndeclare extern type Enum{name} extends EnumItem with end\ndeclare extern type {list} extends Enum with\n{items}end\n"
            ),
        );
    }
}

fn add_class(
    types: &mut String,
    name: &str,
    class: Option<&ClassDescriptor<'_>>,
    mut lines: Lines<'_>,
) {
    if add_to_known(types, name, &mut lines) {
        return;
    }
    let Some((class, above)) = class.and_then(|class| Some((class, class.superclass?))) else {
        return;
    };
    let _ = write!(
        types,
        "\ndeclare extern type {name} extends {above} with\n{}end\n",
        body(&lines)
    );
    let is_service = class.tags.contains(&ClassTag::Service);
    let list = if is_service {
        SERVICES
    } else if class.tags.contains(&ClassTag::NotCreatable) {
        return;
    } else {
        CREATABLE
    };
    if let Some(at) = types.find(list) {
        types.insert_str(at + list.len(), &format!("\"{name}\", "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_studio_adds_its_classes_members_and_enum_items() {
        let published = r#"{"Classes": [
            {"Name": "Lamp", "Superclass": "Thing", "Members": [
                {"MemberType": "Event", "Name": "Lit", "Security": "None"},
                {"MemberType": "Property", "Name": "Glow", "Security": {"Read": "None", "Write": "None"},
                    "Serialization": {"CanSave": true, "CanLoad": true}, "ValueType": {"Category": "Enum", "Name": "Glow"}}
            ]},
            {"Name": "Thing", "Superclass": "Object", "Tags": ["NotCreatable"], "Members": []},
            {"Name": "Part", "Superclass": "Object", "Members": [
                {"MemberType": "Function", "Name": "Bend", "Security": "None"},
                {"MemberType": "Function", "Name": "Move", "Security": "None"},
                {"MemberType": "Function", "Name": "Melt", "Security": "RobloxScriptSecurity"}
            ]}
        ], "Enums": [
            {"Name": "Glow", "Items": [{"Name": "Dim", "Value": 0}]},
            {"Name": "Shape", "Items": [{"Name": "Ball", "Value": 0}, {"Name": "Cone", "Value": 1}]}
        ]}"#;
        let published = serde_json::from_str(published).unwrap();
        let newer = Additions {
            database: rbx_reflection_database::dump::to_database(&published),
            members: &rbx_reflection_database::dump::members(&published),
        };
        let mut types = String::from(
            r#"--#METADATA#{"CREATABLE_INSTANCES": ["Part"], "SERVICES": ["Debris"]}

declare extern type EnumShape extends EnumItem with end
declare extern type EnumShape_INTERNAL extends Enum with
	Ball: EnumShape
end

type ENUM_LIST = {
	Shape: EnumShape_INTERNAL,
}
declare extern type Object with
end
declare extern type Part extends Object with
	function Move(self, by: Vector3): nil
end
"#,
        );
        add(&mut types, &newer);
        let expected = r#"--#METADATA#{"CREATABLE_INSTANCES": ["Lamp", "Part"], "SERVICES": ["Debris"]}

declare extern type EnumShape extends EnumItem with end
declare extern type EnumShape_INTERNAL extends Enum with
	Cone: EnumShape

	Ball: EnumShape
end

declare extern type EnumGlow extends EnumItem with end
declare extern type EnumGlow_INTERNAL extends Enum with
	Dim: EnumGlow
end

type ENUM_LIST = {
	Glow: EnumGlow_INTERNAL,
	Shape: EnumShape_INTERNAL,
}
declare extern type Object with
end
declare extern type Part extends Object with
	function Bend(self, ...: any): ...any

	function Move(self, by: Vector3): nil
end

declare extern type Thing extends Object with
end

declare extern type Lamp extends Thing with
	Glow: EnumGlow
	Lit: RBXScriptSignal<...any>
end
"#;
        assert_eq!(types, expected);
    }
}
