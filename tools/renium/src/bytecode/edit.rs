use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use rbx_dom_weak::types::Ref as RbxRef;
use serde_json::{Map, Value, json};
use walkdir::WalkDir;

use crate::app::output::{print_json_output, print_json_result};
use crate::automation::reconcile::SentEdit;
use crate::automation::requires::{Placed, note_requires, placed_path};
use crate::bytecode::add_batch::StudioPrep;
use crate::bytecode::answer::{EXAMPLES, LISTED, Refusals, listed_paths, unshared};
use crate::bytecode::assign::{
    Assigned, assign, carriers, is_assignment, place_in_world, world_place,
};
use crate::bytecode::described::{DescribedMoves, Named};
use crate::bytecode::missing::{
    OpenStore, add_missing_parents, open_for_child, reject_second_container,
};
use crate::bytecode::query::parse_property_assignments;
use crate::bytecode::references::{Holder, ReferencedStores, Unresolved, WrittenReferences};
use crate::bytecode::search::unknown_class;
use crate::bytecode::store_index::StoreIndex;
use crate::bytecode::target::{
    Target, find_parent, place_store_parent, place_store_target, place_store_words,
};
use crate::bytecode::value_text::rounded_degrees;
use crate::bytecode::{
    FolderSpellings, ScriptFiles, SourcePathsBefore, collect_source_path_updates,
    lock_existing_service_stores, lock_or_create_service_store, preserve_source_path_extension,
    resolve_bytecode_cli_settings_file,
};
use crate::cli::{
    BytecodeAddInstanceArgs, BytecodeDesyncPackageLinkArgs, BytecodeParentArgs,
    BytecodeRemoveInstanceArgs,
};
use crate::cloud::assets::named::{Assets, note_settled};
use crate::editor::document::is_protected_engine_container;
use crate::editor::paths::{
    build_editor_instance_path_parts, build_editor_instance_paths,
    build_editor_instance_paths_for_indices, build_editor_source_paths_by_index,
    name_without_file_ending, script_file_names,
};
use crate::editor::review::plugin_cannot_write_property;
use crate::editor::sync::is_lua_source_class;
use crate::editor::types::{EditedValues, EditorInstancePath};
use crate::project::package_links::{
    LinkCFrame, instance_link_cframe, linked_model_property, set_stored_place,
    transform_linked_model,
};
use crate::rbx::decode::rbx_reflection_class_is_a;
use crate::rbx::encode::{json_numbers, refused_value};
use crate::rbx::model::canonicalize_settings_references_for_moves;
use crate::roblox::services::container_class;
use crate::settings::EXTERNAL_SOURCE_MARKER;
use crate::settings::bytecode::blocks::RowReader;
use crate::settings::bytecode::property_edit::RetainedPropertyColumns;
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SETTINGS_REFERENCE_SELECTOR_KEYS, SettingsBytecode,
    SettingsBytecodeInstance, encode_settings_bytecode, settings_reference_index,
    strict_reference_path,
};
use crate::settings::equivalence::reconciliation_property_values_equal;
use crate::settings::instance::{self as instance_api, AddInstanceSpec, PropertyScope};
use crate::settings::tree::settings_children_by_parent;
use crate::system::files::{ensure_existing_ancestor_inside, exact_path_key};

/// Studio cannot instantiate a class tagged NotCreatable (Player, Terrain, a
/// service); a store holding one makes every push of that service fail, and
/// an imported Player leaves the Studio window unusable. A name that is no
/// class would leave an instance Studio drops.
pub(crate) fn ensure_creatable_class(class_name: &str) -> Result<()> {
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    // The reflection database does not tag Player or Terrain; both are
    // engine-owned and break the push that carries them.
    let creatable = |class: &rbx_reflection::ClassDescriptor<'_>| {
        !matches!(class.name, "Player" | "Terrain" | "DataModel")
            && !class.tags.contains(&rbx_reflection::ClassTag::NotCreatable)
            && !class.tags.contains(&rbx_reflection::ClassTag::Service)
    };
    let Some(class) = database.classes.get(class_name) else {
        bail!(unknown_class(class_name, creatable));
    };
    if !creatable(class) {
        bail!(
            "{class_name} cannot be created in Studio (the class is not creatable); choose a creatable class such as Folder or Part"
        );
    }
    Ok(())
}

/// The values `rbx bs` would leave on a new instance of the class that is
/// given these, without a script's source. A value or a name the class does
/// not take is left out and told in `refused`.
fn assign_to_new_instance(
    class_name: &str,
    holder: Option<LinkCFrame>,
    properties: Map<String, Value>,
    attributes: Map<String, Value>,
    refused: &mut Vec<anyhow::Error>,
) -> Result<NewInstanceValues> {
    let class = class_name.to_string();
    let mut parent =
        SettingsBytecodeInstance::new(String::new(), String::new(), String::new(), None);
    if let Some(holder) = holder {
        parent.class_name = "Part".to_string();
        set_stored_place(&mut parent, "CFrame", holder.to_json(false));
    }
    let instance = SettingsBytecodeInstance::new(String::new(), class.clone(), class, Some(0));
    let mut document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances: vec![parent, instance],
    };
    for (name, given) in [
        ("Name", "`-n`, in a batch `name`"),
        ("ClassName", "`-c`, in a batch `class`"),
        ("Parent", "the path before `-n`, in a batch `parent`"),
    ] {
        if properties.keys().any(|key| key.eq_ignore_ascii_case(name)) {
            bail!("The {name} of a new instance is {given}, not a property");
        }
    }
    let given = (properties.into_iter())
        .map(|given| (given, PropertyScope::Auto))
        .chain((attributes.into_iter()).map(|given| (given, PropertyScope::Attribute)));
    let mut attribute_types = Map::new();
    for ((name, value), scope) in given {
        match assign(&mut document, &[1], &name, value, scope) {
            Ok(Assigned::Moved { .. }) => {}
            Ok(Assigned::Value {
                stored,
                value,
                scope,
                guessed,
                ..
            }) => {
                attribute_types.extend(guessed.map(|kind| (stored.clone(), json!(kind))));
                instance_api::set_instance_property(&mut document, 1, &stored, value, scope)?;
            }
            Err(error) => refused.push(error),
        }
    }
    let instance = document.instances.remove(1);
    Ok(NewInstanceValues {
        properties: instance.properties,
        attributes: instance.attributes,
        attribute_types,
        given_source: None,
    })
}

/// The CFrame property that saves the part of it `name` names, which Studio
/// never saves by itself: Position and Orientation of anything with a CFrame,
/// Rotation of a part, the axes of an Attachment, GripPos of a Tool and
/// AttachmentPos of an accessory.
pub(crate) fn cframe_of_part(class_name: &str, name: &str) -> Option<&'static str> {
    let database = rbx_reflection_database::get().ok()?;
    let cframe = match name.to_ascii_lowercase().as_str() {
        "position" | "orientation" => "CFrame",
        "rotation" if rbx_reflection_class_is_a(database, class_name, "BasePart") => "CFrame",
        "axis" | "secondaryaxis"
            if rbx_reflection_class_is_a(database, class_name, "Attachment") =>
        {
            "CFrame"
        }
        "grippos" => "Grip",
        "attachmentpos" => "AttachmentPoint",
        _ => return None,
    };
    crate::rbx::encode::rbx_property_descriptor(database, class_name, cframe).map(|_| cframe)
}

/// Lighting keeps the time of day as the string `TimeOfDay`; `ClockTime` is
/// the same value in hours and is never saved, so a stored ClockTime would
/// fail every push. This turns hours (18.25) into the saved form (18:15:00).
pub(crate) fn time_of_day_from_hours(value: &Value) -> Result<Value> {
    let [hours] = json_numbers(value, "Float64", ["value"])
        .ok_or_else(|| refused_value("ClockTime", value, "a number of hours", "18.25"))?;
    if !(0.0..=24.0).contains(&hours) {
        bail!("ClockTime must be between 0 and 24 hours, got {hours}");
    }
    let total = (hours * 3600.0).round() as u64 % 86_400;
    Ok(json!(format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        total / 60 % 60,
        total % 60
    )))
}

pub(crate) const ORIENTATION_ORDER: [usize; 3] = [1, 0, 2];

/// The stored CFrame `current` with the part of it `name` names replaced: a
/// place as a Vector3, a turn as degrees about X, Y and Z, or the direction of
/// an axis.
pub(crate) fn cframe_with_part(
    current: Option<&Value>,
    name: &str,
    value: &Value,
) -> Result<Value> {
    let mut components = current
        .and_then(|value| value.get("components"))
        .and_then(Value::as_array)
        .filter(|items| items.len() == 12)
        .map(|items| {
            let mut out = [0.0; 12];
            for (slot, item) in out.iter_mut().zip(items) {
                *slot = item.as_f64().unwrap_or(0.0);
            }
            out
        })
        .unwrap_or([0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    let order = match name.to_ascii_lowercase().as_str() {
        "orientation" => Some(ORIENTATION_ORDER),
        "rotation" => Some([0, 1, 2]),
        _ => None,
    };
    let numbers = json_numbers(value, "Vector3", ["x", "y", "z"])
        .filter(|numbers| numbers.iter().all(|number| number.is_finite()));
    let axis = ["axis", "secondaryaxis"]
        .iter()
        .position(|axis| axis.eq_ignore_ascii_case(name));
    if let Some(axis) = axis {
        let turned = numbers.and_then(|direction| {
            LinkCFrame::from_json(&json!(components))?.with_axis(axis, direction)
        });
        let needs = ["a direction", "a direction across Axis"][axis];
        let turned = turned.ok_or_else(|| refused_value(name, value, needs, "[0,1,0]"))?;
        return Ok(turned.to_json(false));
    }
    if let Some(order) = order {
        let degrees = numbers
            .ok_or_else(|| refused_value(name, value, "x, y and z in degrees", "[0,90,0]"))?;
        let rows = rotation_rows(degrees, order);
        for (slot, value) in components[3..].iter_mut().zip(rows.iter().flatten()) {
            *slot = *value;
        }
    } else {
        let place = numbers.ok_or_else(|| refused_value(name, value, "a Vector3", "[1,2,3]"))?;
        components[..3].copy_from_slice(&place);
    }
    Ok(json!({ "_type": "CFrame", "components": components }))
}

/// The name Studio has for `name`, a place as a BasePart or a Model has it; it
/// shows the pivot of a Model as its Origin.
pub(crate) fn place_name(name: &str) -> Option<&'static str> {
    ["CFrame", "Origin", "Position", "Orientation", "Rotation"]
        .into_iter()
        .find(|place| place.eq_ignore_ascii_case(name))
}

/// Whether `name` is the position and the orientation of a place in one.
pub(crate) fn is_whole_place(name: &str) -> bool {
    matches!(place_name(name), Some("CFrame" | "Origin"))
}

/// Whether `name` is a place that a Model or a Folder, which saves none, takes
/// for the parts it holds.
pub(crate) fn places_container(instance: &SettingsBytecodeInstance, name: &str) -> bool {
    place_name(name).is_some()
        && instance.parent_index.is_some()
        && (instance.class_name == "Folder"
            || rbx_reflection_database::get().is_ok_and(|database| {
                rbx_reflection_class_is_a(database, &instance.class_name, "Model")
            }))
}

/// The pivot a Model or a Folder is placed by, as a stored CFrame, and how many
/// parts it holds.
pub(crate) struct ContainerPlace {
    pub(crate) pivot: Value,
    /// It has no pivot of its own, so this is the middle of its parts.
    is_middle: bool,
    pub(crate) parts: usize,
}

/// The pivot of the Model or Folder at `rows[0]`: its PrimaryPart's pivot, its
/// WorldPivot or the middle of its parts. `rows` is its subtree with it first.
/// None for one that holds no parts.
pub(crate) fn container_place(
    document: &SettingsBytecode,
    rows: &[usize],
) -> Result<Option<ContainerPlace>> {
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let container = &document.instances[rows[0]];
    let class_of = |row: usize| document.instances[row].class_name.as_str();
    let mut parts = rows.to_vec();
    parts.retain(|row| rbx_reflection_class_is_a(database, class_of(*row), "BasePart"));
    if parts.is_empty() {
        return Ok(None);
    }
    let cframe = |row: usize| {
        let stored = instance_link_cframe(&document.instances[row])?;
        Ok::<_, anyhow::Error>(stored.unwrap_or(LinkCFrame::IDENTITY))
    };
    let primary = container
        .properties
        .get("PrimaryPart")
        .and_then(|reference| {
            let id = reference.get("settingsId").and_then(Value::as_str);
            let row = (reference.get("instanceIndex")).and_then(settings_reference_index);
            (parts.iter().copied()).find(|part| {
                row == Some(*part) || id == Some(&document.instances[*part].settings_id)
            })
        });
    let own = match primary {
        Some(part) => {
            let offset = document.instances[part].properties.get("PivotOffset");
            let offset = offset.and_then(LinkCFrame::from_json);
            let cframe = cframe(part)?;
            Some(offset.map_or(cframe, |offset| cframe.then(offset)))
        }
        None => instance_link_cframe(container)?,
    };
    let pivot = match own {
        Some(pivot) => pivot,
        None => {
            let placed = parts.iter().map(|part| Ok((*part, cframe(*part)?)));
            middle_of(document, &placed.collect::<Result<Vec<_>>>()?)
        }
    };
    Ok(Some(ContainerPlace {
        pivot: pivot.to_json(false),
        is_middle: own.is_none(),
        parts: parts.len(),
    }))
}

/// Moves the parts of the Model or Folder at `rows[0]` together, so that its
/// pivot goes from `place` to another stored CFrame. A Model keeps that pivot,
/// as it does after `PivotTo`. Returns its row and
/// every other that holds a new place.
pub(crate) fn move_container(
    document: &mut SettingsBytecode,
    rows: &[usize],
    place: &ContainerPlace,
    to: &Value,
) -> Result<Vec<usize>> {
    let container = &mut document.instances[rows[0]];
    if place.is_middle
        && let Some(property) = linked_model_property(&container.class_name)?
    {
        set_stored_place(container, property, place.pivot.clone());
    }
    let from = LinkCFrame::from_json(&place.pivot).context("The pivot is no CFrame")?;
    let to = LinkCFrame::from_json(to).context("The place is no CFrame")?;
    let mut moved = transform_linked_model(document, rows, to.then(from.inverse()), false)?;
    if moved.first() != rows.first() {
        moved.insert(0, rows[0]);
    }
    Ok(moved)
}

/// Gives each Model or Folder at `indices`, which saves no place and holds its
/// stored values, the one `rbx bs` sets, for a command that shows it.
pub(crate) fn show_container_places(
    document: &mut SettingsBytecode,
    stored: Option<&RowReader>,
    children: &[Vec<usize>],
    indices: &[usize],
) -> Result<()> {
    let mut placed = indices.to_vec();
    placed.retain(|index| places_container(&document.instances[*index], "Position"));
    for (index, pivot) in container_pivots(document, stored, children, &placed)? {
        let properties = &mut document.instances[index].properties;
        for name in ["Position", "Orientation"] {
            let value = part_of_value(&pivot, name);
            properties.extend(value.map(|value| (name.to_string(), value)));
        }
        properties.insert("Origin".to_string(), pivot.clone());
        properties.insert("CFrame".to_string(), pivot);
    }
    Ok(())
}

/// The properties `container_place` reads.
pub(crate) const PLACED_BY: [&str; 6] = [
    "CFrame",
    "Size",
    "PivotOffset",
    "PrimaryPart",
    "WorldPivot",
    "WorldPivotData",
];

/// The pivot of each Model or Folder at `indices` that holds parts. Of a store
/// that is read by its rows, the values this takes are held for a few
/// containers at a time.
pub(crate) fn container_pivots(
    document: &mut SettingsBytecode,
    stored: Option<&RowReader>,
    children: &[Vec<usize>],
    indices: &[usize],
) -> Result<HashMap<usize, Value>> {
    const ROWS_AT_ONCE: usize = 20_000;
    let mut pivots = HashMap::new();
    let mut left = indices.iter().peekable();
    while left.peek().is_some() {
        let mut containers = Vec::new();
        let mut all = BTreeSet::new();
        while let Some(index) =
            left.next_if(|index| all.len() < ROWS_AT_ONCE || all.contains(*index))
        {
            let mut rows = Vec::new();
            collect_settings_subtree_preorder(children, *index, &mut rows);
            if !all.contains(index) {
                all.extend(&rows);
            }
            containers.push(rows);
        }
        let all = all.into_iter().collect::<Vec<_>>();
        let mut held = Vec::new();
        if let Some(stored) = stored {
            let reads = |name: &str| PLACED_BY.contains(&name);
            stored.walk(document, &all, reads, |document, row| {
                held.push((row, document.instances[row].properties.clone()));
                true
            })?;
        }
        let swap = |document: &mut SettingsBytecode, held: &mut Vec<(usize, Map<_, _>)>| {
            for (row, properties) in held {
                std::mem::swap(&mut document.instances[*row].properties, properties);
            }
        };
        swap(document, &mut held);
        let places = containers.into_par_iter().map(|rows| {
            let place = container_place(document, &rows)?;
            Ok(place.map(|place| (rows[0], place.pivot)))
        });
        let places = places.collect::<Result<Vec<_>>>()?;
        pivots.extend(places.into_iter().flatten());
        swap(document, &mut held);
    }
    Ok(pivots)
}

/// The middle of the box around `parts`, along the axes of the world.
fn middle_of(document: &SettingsBytecode, parts: &[(usize, LinkCFrame)]) -> LinkCFrame {
    let mut low = [f64::INFINITY; 3];
    let mut high = [f64::NEG_INFINITY; 3];
    for (row, cframe) in parts {
        let size = document.instances[*row].properties.get("Size");
        let size = size.and_then(|size| json_numbers(size, "Vector3", ["x", "y", "z"]));
        let size = size.unwrap_or_default();
        for axis in 0..3 {
            let reach = (0..3).map(|side| cframe.rotation[axis][side].abs() * size[side] / 2.0);
            let reach = reach.sum::<f64>();
            low[axis] = low[axis].min(cframe.position[axis] - reach);
            high[axis] = high[axis].max(cframe.position[axis] + reach);
        }
    }
    LinkCFrame {
        position: [0, 1, 2].map(|axis| (low[axis] + high[axis]) / 2.0),
        ..LinkCFrame::IDENTITY
    }
}

/// Where the part `instance` stands.
pub(crate) fn place_of(instance: &SettingsBytecodeInstance) -> LinkCFrame {
    let place = instance.properties.get("CFrame");
    place
        .and_then(LinkCFrame::from_json)
        .unwrap_or(LinkCFrame::IDENTITY)
}

/// Whether `instance` is a joint of two parts that lacks a C0 or a C1.
pub(crate) fn is_unseated_joint(instance: &SettingsBytecodeInstance) -> bool {
    let has = |name| instance.properties.contains_key(name);
    has("Part0")
        && has("Part1")
        && !(has("C0") && has("C1"))
        && rbx_reflection_database::get().is_ok_and(|database| {
            rbx_reflection_class_is_a(database, &instance.class_name, "JointInstance")
        })
}

/// Gives a joint the C0 or C1 it lacks so that its parts stay where they are.
pub(crate) fn seat_joint(
    joint: &mut SettingsBytecodeInstance,
    part0: LinkCFrame,
    part1: LinkCFrame,
) {
    let given = |name| joint.properties.get(name).and_then(LinkCFrame::from_json);
    let between = part0.inverse().then(part1);
    let (name, place) = match given("C0") {
        Some(c0) => ("C1", between.inverse().then(c0)),
        None => (
            "C0",
            between.then(given("C1").unwrap_or(LinkCFrame::IDENTITY)),
        ),
    };
    (joint.properties).insert(name.to_string(), place.to_json(false));
}

/// The rows of the rotation matrix of Euler angles in degrees about X, Y and
/// Z, applied in `order`.
pub(crate) fn rotation_rows([rx, ry, rz]: [f64; 3], order: [usize; 3]) -> [[f64; 3]; 3] {
    let (sx, cx) = rx.to_radians().sin_cos();
    let (sy, cy) = ry.to_radians().sin_cos();
    let (sz, cz) = rz.to_radians().sin_cos();
    let y = [[cy, 0.0, sy], [0.0, 1.0, 0.0], [-sy, 0.0, cy]];
    let x = [[1.0, 0.0, 0.0], [0.0, cx, -sx], [0.0, sx, cx]];
    let z = [[cz, -sz, 0.0], [sz, cz, 0.0], [0.0, 0.0, 1.0]];
    let multiply = |a: [[f64; 3]; 3], b: [[f64; 3]; 3]| {
        let mut out = [[0.0; 3]; 3];
        for (i, row) in out.iter_mut().enumerate() {
            for (j, cell) in row.iter_mut().enumerate() {
                *cell = (0..3).map(|k| a[i][k] * b[k][j]).sum();
            }
        }
        out
    };
    let [first, second, third] = order.map(|axis| [x, y, z][axis]);
    let mut rows = multiply(multiply(first, second), third);
    for cell in rows.iter_mut().flatten() {
        if cell.abs() < 1e-9 {
            *cell = 0.0;
        }
    }
    rows
}

/// Studio's Orientation of a rotation matrix given by its rows, in degrees
/// (`CFrame:ToOrientation`): the inverse of `rotation_rows` for one.
/// Looking straight up or down leaves Y and Z one shared turn, reported as Y.
pub(crate) fn orientation_from_rotation_rows(rows: [[f64; 3]; 3]) -> [f64; 3] {
    let rx = (-rows[1][2]).clamp(-1.0, 1.0).asin();
    let (ry, rz) = if rows[1][2].abs() > 0.999_999 {
        ((-rows[2][0]).atan2(rows[0][0]), 0.0)
    } else {
        (rows[0][2].atan2(rows[2][2]), rows[1][0].atan2(rows[1][1]))
    };
    [rx.to_degrees(), ry.to_degrees(), rz.to_degrees()]
}

/// The saved property that holds the one `name` names, which is never saved by
/// itself: a CFrame (`cframe_of_part`), or TimeOfDay for Lighting's ClockTime.
pub(crate) fn part_of_property(class_name: &str, name: &str) -> Option<&'static str> {
    let clock = class_name == "Lighting" && name.eq_ignore_ascii_case("clocktime");
    cframe_of_part(class_name, name).or(clock.then_some("TimeOfDay"))
}

/// The value of a property out of the saved one `part_of_property` names: the
/// inverse of `cframe_with_part` and `time_of_day_from_hours`.
pub(crate) fn part_of_value(whole: &Value, name: &str) -> Option<Value> {
    if name.eq_ignore_ascii_case("clocktime") {
        let parts = whole.as_str()?.split(':').map(str::parse::<f64>);
        let [hours, minutes, seconds] = parts.collect::<Result<Vec<_>, _>>().ok()?[..] else {
            return None;
        };
        return Some(json!(hours + minutes / 60.0 + seconds / 3600.0));
    }
    let numbers = whole.get("components")?.as_array()?.iter();
    let numbers = numbers.map(Value::as_f64).collect::<Option<Vec<_>>>()?;
    let [x, y, z, a, b, c, d, e, f, g, h, i] = numbers[..] else {
        return None;
    };
    let rows = [[a, b, c], [d, e, f], [g, h, i]];
    let [x, y, z] = match name.to_ascii_lowercase().as_str() {
        "position" | "grippos" | "attachmentpos" => [x, y, z],
        "axis" => [a, d, g],
        "secondaryaxis" => [b, e, h],
        "orientation" => orientation_from_rotation_rows(rows).map(rounded_degrees),
        "rotation" => [(-f).atan2(i), c.clamp(-1.0, 1.0).asin(), (-b).atan2(a)]
            .map(|angle| rounded_degrees(angle.to_degrees())),
        _ => return None,
    };
    Some(json!({ "_type": "Vector3", "x": x, "y": y, "z": z }))
}

/// What a new store instance needs; the CLI and script imports both build it.
pub(crate) struct StoreInstanceRequest {
    pub(crate) settings_file: PathBuf,
    pub(crate) service_hint: String,
    pub(crate) name: String,
    pub(crate) class_name: String,
    pub(crate) settings_id: Option<String>,
    pub(crate) parent: BytecodeParentArgs,
    /// The names of new folders below `parent`, each inside the one before,
    /// that hold the instance.
    pub(crate) folders: Vec<String>,
    pub(crate) properties: Vec<String>,
    pub(crate) attributes: Vec<String>,
    pub(crate) override_packages: bool,
}

pub(crate) fn bytecode_add_instance(mut args: BytecodeAddInstanceArgs) -> Result<()> {
    let assigned = (args.parent.parent).take_if(|word| is_assignment(word));
    args.properties.extend(assigned);
    let service = args.service_hint.as_deref();
    place_store_parent(&mut args.input, service, &mut args.parent)?;
    if let Some(batch) = args.batch.as_deref() {
        if args.parent.parent.is_some() {
            bail!("--batch takes the service alone; put the rest of the path in each op");
        }
        return crate::bytecode::add_batch::bytecode_add_batch(
            batch,
            args.input.service_or_file.as_deref(),
            args.pretty,
            args.push,
            args.override_packages,
        );
    }
    let (Some(name), Some(class_name)) = (args.name, args.class_name) else {
        bail!("Give -n NAME and -c CLASS, or --batch with JSON ops");
    };
    let (settings_file, service_hint) = resolve_bytecode_cli_settings_file(
        args.input.settings_file.as_deref(),
        args.input.service_or_file.as_deref(),
        args.service_hint.as_deref(),
    )?;
    let name_of = |item: &String| {
        let name = item.split('=').next().unwrap_or(item);
        name.trim().to_string()
    };
    let (attribute_names, property_names): (Vec<_>, Vec<_>) = (args.properties.iter())
        .map(name_of)
        .partition(|name| name.starts_with('@'));
    let attribute_names = (attribute_names.iter())
        .map(|name| name[1..].to_string())
        .chain(args.attributes.iter().map(name_of))
        .collect::<Vec<_>>();
    let property_names = (property_names.iter())
        .map(|name| name.split('.').next().unwrap_or(name).to_string())
        .collect::<Vec<_>>();
    let parent = args.parent.typed();
    let store = open_for_child(&settings_file, &service_hint, parent, args.push)?;
    let request = StoreInstanceRequest {
        settings_file,
        service_hint,
        name,
        class_name,
        settings_id: args.settings_id,
        parent: args.parent,
        folders: Vec::new(),
        properties: args.properties,
        attributes: args.attributes,
        override_packages: args.override_packages,
    };
    let (mut result, document) = add_store_instance(store, request)?;
    if args.push {
        let read = ReadBack {
            properties: property_names,
            attributes: attribute_names,
            ..ReadBack::default()
        };
        push_stored_instance_reading(&mut result, &document, &read, EditPush::default())?;
    }
    rayon::spawn(move || drop(document));
    let beside = second_of_its_name(&mut result);
    note_requires(&mut result, &beside, args.push)?;
    print_json_output(&result, args.pretty)
}

/// What is read of pushed instances in the open place.
#[derive(Default)]
pub(crate) struct ReadBack {
    pub(crate) properties: Vec<String>,
    pub(crate) attributes: Vec<String>,
    /// The pivots of placed Models and Folders, whose places a store holds in
    /// their parts, by their ids.
    pub(crate) places: HashMap<String, Value>,
}

impl ReadBack {
    /// Adds the property or attribute `name`; the path read of an instance
    /// tells its name, class and parent, and the push itself checks a script's text.
    pub(crate) fn add(&mut self, name: &str, attribute: bool) {
        let names = match attribute {
            true => &mut self.attributes,
            false if matches!(name, "Name" | "ClassName" | "Parent" | "Source") => return,
            false => &mut self.properties,
        };
        if !names.iter().any(|held| held == name) {
            names.push(name.to_string());
        }
    }
}

/// The path of the instance an edit added or copied, which stands last in its
/// parent, where a sibling had its name before.
pub(crate) fn second_of_its_name(result: &mut Value) -> Vec<Placed> {
    let mut placed = placed_path(result, true);
    let ordinals = result["pathOrdinals"].as_array();
    let ordinal = ordinals.and_then(|ordinals| ordinals.last()?.as_u64());
    placed.retain(|_| ordinal > Some(1));
    placed
}

/// What an edit of a store has Studio take: first what `studio` renames and
/// moves, then the `edited` values.
#[derive(Default)]
pub(crate) struct EditPush {
    pub(crate) studio: StudioPrep,
    pub(crate) edited: Vec<EditedValues>,
    pub(crate) slow_import: bool,
}

impl EditPush {
    /// Whether it gives the instances their names, and their parents.
    pub(crate) fn places(&self) -> [bool; 2] {
        ["Name", "Parent"].map(|place| {
            let mut names = self.edited.iter().flat_map(|edit| &edit.names);
            self.edited.is_empty() || names.any(|name| name == place)
        })
    }

    /// Sends the edit of the store at `settings_file`, which wrote `document`,
    /// and notes under `studioApplied` and `push` what Studio took. The
    /// instances `whole` go with what stands below them. An edit of names and
    /// parents alone is done once Studio found each instance. Gives what
    /// Studio then holds of the instances at `paths`
    /// (`read_back_many_from_studio`).
    pub(crate) fn send(
        self,
        result: &mut Value,
        (settings_file, document): (&Path, &SettingsBytecode),
        whole: Vec<String>,
        (paths, read): (&[EditorInstancePath], &ReadBack),
    ) -> Result<Option<Value>> {
        let read_back = || read_back_many_from_studio(paths, read).ok();
        let places = EditedValues::are_places(&self.edited);
        let file = settings_file.to_path_buf();
        let mut args = stored_instances_push(file, Some(document), whole, self.edited);
        if !self.studio.is_empty() {
            let pushed = (!places).then_some(settings_file);
            let read_with = places.then(|| read_back_luau(paths, read));
            let mut applied = (self.studio).apply_in_studio(pushed.as_slice(), read_with)?;
            let read = (applied.as_object_mut()).and_then(|applied| applied.remove("readBack"));
            if let Some(taken) = applied["ok"].as_bool() {
                crate::app::output::drop_empty(&mut applied, &["missing"]);
                result["push"] = applied;
                result["ok"] = json!(taken);
                return Ok(taken.then(read_back).flatten());
            }
            result["studioApplied"] = applied;
            if places && result["studioApplied"]["missing"] == json!([]) {
                return Ok(read.or_else(read_back));
            }
            settles_changed_paths(&mut args, result);
        }
        args.read_back = Some(read_back_luau(paths, read));
        let mut push = push_stored_instances(args, self.slow_import)?;
        let read = push
            .as_object_mut()
            .and_then(|push| push.remove("readBack"));
        let taken = push["pushed"] != false && push["ok"] != false;
        result["ok"] = json!(push["ok"] != false);
        result["push"] = push;
        Ok(if !taken {
            None
        } else {
            read.or_else(read_back)
        })
    }
}

/// Pushes the instance a store edit just wrote (its `settingsFile` and
/// `settingsId`, which `document` has with its values) to the open place
/// without a review: the edited values, or without any the instance with what
/// stands below it, for one that was added or copied. Then it reads the
/// instance back from the open place: `studio` carries its live path, class
/// and what `read` names, so the caller needs no separate read to confirm the
/// edit.
pub(crate) fn push_stored_instance_reading(
    result: &mut Value,
    document: &SettingsBytecode,
    read: &ReadBack,
    edit: EditPush,
) -> Result<()> {
    let settings_file = result
        .get("settingsFile")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .context("The store edit did not name its file")?;
    let settings_id = result
        .get("settingsId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .context("The store edit did not name its instance; push the store file with `rbx ps`")?;
    let mut rows = document.instances.iter();
    let index = (rows.position(|instance| instance.settings_id == settings_id))
        .context("The store edit named an instance it did not write")?;
    let places = edit.places();
    let whole = edit.edited.is_empty().then_some(settings_id);
    let whole = whole.into_iter().collect();
    let path = studio_paths(document, &settings_file, &[index]).remove(&index);
    let paths = path.as_slice();
    let rows = edit.send(result, (&settings_file, document), whole, (paths, read))?;
    let Some(mut rows) = rows else {
        return Ok(());
    };
    if let Some(path) = &path {
        let studio = rows.get_mut(0).map(Value::take).unwrap_or_default();
        let refuted = result["push"]["verified"] == false;
        if let Some(verified) = read_back_verifies(
            &studio,
            (&path.path_segments, places),
            &document.instances[index],
            read,
        ) {
            result["verified"] = json!(verified && !refuted);
            // One verdict: the read-back supersedes the push's own flag.
            if let Some(push) = result.get_mut("push").and_then(Value::as_object_mut) {
                push.remove("verified");
            }
        }
        note_elsewhere(
            result,
            std::slice::from_ref(&studio),
            std::slice::from_ref(path),
        );
        result["studio"] = studio;
    }
    note_unread(
        result,
        &document.instances[index].class_name,
        &read.properties,
    );
    Ok(())
}

/// Says where Studio has the first instance of the read-back `rows` that is not
/// at its place in `paths`, where the files have it.
pub(crate) fn note_elsewhere(result: &mut Value, rows: &[Value], paths: &[EditorInstancePath]) {
    let mut there = (rows.iter().zip(paths)).filter_map(|(row, path)| {
        let there = row["path"].as_str().filter(|_| row["missing"] != true)?;
        (there != path.path_segments.join(".")).then_some(there)
    });
    if let Some(there) = there.next()
        && let Some(result) = result.as_object_mut()
    {
        crate::automation::reconcile::add_note(
            result,
            format!(
                "Studio has it at {there}: a rename or move is not synced yet; `rbx cmp studio` shows it."
            ),
        );
    }
}

/// Names under `unverified` the pushed properties that no plugin can read,
/// where the push wrote none: nothing says that Studio has their values.
pub(crate) fn note_unread(result: &mut Value, class_name: &str, properties: &[String]) {
    if result["push"].get("savedFieldsApplied").is_some() {
        return;
    }
    let Ok(database) = rbx_reflection_database::get() else {
        return;
    };
    let unread = (properties.iter())
        .filter(|name| plugin_cannot_write_property(database, class_name, name))
        .collect::<Vec<_>>();
    if !unread.is_empty() {
        result["unverified"] = json!(unread);
    }
}

/// Studio has the other files an edit changed once its renames and moves are
/// applied there.
fn settles_changed_paths(args: &mut crate::cli::PushEditorChangesArgs, result: &Value) {
    args.moved_paths = (result["changedPaths"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .map(PathBuf::from)
        .filter(|path| !args.changed_paths.contains(path))
        .collect();
    if let Some(edit) = &mut args.sent_edit {
        edit.follows(&result["studioApplied"]);
    }
}

/// Whether a read-back row shows the pushed instance: `Some(true)` when it has
/// the stored class and every requested property and attribute equal to the
/// store's value as a push counts it, `Some(false)` when it is missing or a
/// value differs, `None` when a live value's shape cannot be compared. Where the edit gave it its
/// name or its parent, these count too; of an instance elsewhere than at the
/// path nothing tells the parent.
pub(crate) fn read_back_verifies(
    row: &Value,
    (path, [names, parents]): (&[String], [bool; 2]),
    stored: &SettingsBytecodeInstance,
    read: &ReadBack,
) -> Option<bool> {
    let there = row["path"].as_str().unwrap_or_default();
    let stands = there == path.join(".");
    let is_named = |name: &String| there.ends_with(&format!(".{name}"));
    if row.get("missing").and_then(Value::as_bool) == Some(true)
        || names && !stands && !path.last().is_some_and(is_named)
        || row.get("class").and_then(Value::as_str) != Some(stored.class_name.as_str())
    {
        return Some(false);
    }
    let mut verified = (stands || !parents).then_some(true);
    let class_name = &stored.class_name;
    let mut compare = |name: &str, expected: Option<&Value>, live: Option<&Value>| {
        let Some(expected) = expected else {
            return;
        };
        let agrees = |live: &Value| {
            let (left, right) = (Some(expected), Some(live));
            match reconciliation_property_values_equal(class_name, name, left, right) {
                true => Some(true),
                false => live_value_agrees(expected, live),
            }
        };
        match live.and_then(agrees) {
            Some(true) => {}
            Some(false) => verified = Some(false),
            None => {
                if verified == Some(true) {
                    verified = None;
                }
            }
        }
    };
    for name in &read.properties {
        let part = || {
            let whole = match part_of_property(&stored.class_name, name) {
                Some(whole) => stored.properties.get(whole)?,
                None => read.places.get(&stored.settings_id)?,
            };
            match is_whole_place(name) {
                true => Some(whole.clone()),
                false => part_of_value(whole, name),
            }
        };
        let expected = stored.properties.get(name).cloned().or_else(part);
        // Two sets of angles can say one rotation.
        let place = |value: &Value| match name.as_str() {
            "Position" | "Orientation" | "Rotation" => cframe_with_part(None, name, value).ok(),
            _ => None,
        };
        let form = |value: &Value| place(value).unwrap_or_else(|| value.clone());
        compare(
            name,
            expected.as_ref().map(form).as_ref(),
            row.get(name).map(form).as_ref(),
        );
    }
    for name in &read.attributes {
        let key = format!("@{name}");
        compare(&key, stored.attributes.get(name), row.get(&key));
    }
    verified
}

/// Compares a stored value with the shape Studio returns for it: numbers
/// within float tolerance, enum items by name whichever field names them,
/// typed objects field by field; `None` when the shapes do not line up.
fn live_value_agrees(expected: &Value, live: &Value) -> Option<bool> {
    match (expected, live) {
        (Value::Number(a), Value::Number(b)) => {
            let (a, b) = (a.as_f64()?, b.as_f64()?);
            Some((a - b).abs() <= 1e-3_f64.max(a.abs().max(b.abs()) * 1e-4))
        }
        (Value::Bool(a), Value::Bool(b)) => Some(a == b),
        (Value::String(a), Value::String(b)) => Some(a == b),
        (Value::Null, Value::Null) => Some(true),
        (Value::Object(a), Value::Object(b)) => {
            if a.get("_type") != b.get("_type") {
                return None;
            }
            if a.get("_type").and_then(Value::as_str) == Some("EnumItem") {
                let expected = a.get("name").and_then(Value::as_str)?;
                let live = b.get("name").and_then(Value::as_str).or_else(|| {
                    b.get("value")
                        .and_then(Value::as_str)
                        .and_then(|value| value.rsplit('.').next())
                })?;
                return Some(expected == live);
            }
            let mut agree = Some(true);
            for (key, value) in a {
                if key == "_type" || key == "enumType" {
                    continue;
                }
                match live_value_agrees(value, b.get(key)?) {
                    Some(true) => {}
                    Some(false) => return Some(false),
                    None => agree = None,
                }
            }
            agree
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                return Some(false);
            }
            let mut agree = Some(true);
            for (value, other) in a.iter().zip(b) {
                match live_value_agrees(value, other) {
                    Some(true) => {}
                    Some(false) => return Some(false),
                    None => agree = None,
                }
            }
            agree
        }
        _ => None,
    }
}

/// The paths of stored instances in the place, from the service down.
pub(crate) fn studio_paths(
    document: &SettingsBytecode,
    settings_file: &Path,
    indices: &[usize],
) -> HashMap<usize, EditorInstancePath> {
    let service = bytecode_service_name(document, settings_file, "");
    let above = crate::project::storage::names_above(settings_file);
    let mut paths = build_editor_instance_paths_for_indices(document, &service, indices);
    for (index, path) in &mut paths {
        path.put_below(&above);
        path.settings_id = Some(document.instances[*index].settings_id.clone());
    }
    paths
}

/// The names on the way to the instances with these settings ids, by id.
pub(crate) fn stored_paths(
    document: &SettingsBytecode,
    settings_file: &Path,
    ids: &HashSet<&String>,
) -> HashMap<String, Vec<String>> {
    let rows = document.instances.iter().enumerate();
    let rows = rows.filter(|(_, instance)| ids.contains(&instance.settings_id));
    let rows = rows.map(|(row, _)| row).collect::<Vec<_>>();
    let paths = studio_paths(document, settings_file, &rows).into_iter();
    let id = |row: usize| document.instances[row].settings_id.clone();
    paths
        .map(|(row, path)| (id(row), path.path_segments))
        .collect()
}

/// `studio_paths` of the instance with a settings id.
pub(crate) fn stored_instance_path(
    document: &SettingsBytecode,
    settings_file: &Path,
    settings_id: &str,
) -> Option<EditorInstancePath> {
    let index = document
        .instances
        .iter()
        .position(|instance| instance.settings_id == settings_id)?;
    studio_paths(document, settings_file, &[index]).remove(&index)
}

/// Luau that defines `at(target)`, the live instance a store path names, and
/// `label(target)`, that path as text. A target is `{ names, ordinals, id }`
/// with the service first, found as a service before a child of that name.
/// `storedInstance` knows an instance that a pull or push met by its id. For
/// any other an ordinal above 1 picks that one of the children that share the
/// name, in the place's current child order, which names the same instance
/// only while the place keeps the order of the store. `lost` gets those that
/// `placed` wants where their names say and that are not there; of one that is
/// `anywhere` the last name counts. Those that the names of the last sync led
/// to are known by their ids from then on.
pub(crate) const LUAU_AT: &str = "local lost = {} local function at(target, optional, anywhere) local names, ordinals, id = target[1], target[2], target[3] local ok, inst = pcall(game.FindService, game, names[1]) if not ok or not inst then inst = game:FindFirstChild(names[1]) end local wanted = placed and not optional and (placed == true or placed[id or '']) local known = storedInstance and id and storedInstance(names[1], id) if known then local top = known for i = #names, 2, -1 do top = if top and top.Name == names[i] then top.Parent else nil end if top and top == inst or (anywhere or not wanted) and known.Name == names[#names] then return known end if wanted then inst = nil end end for i = 2, #names do if not inst then break end local want = ordinals[i] or 1 if want <= 1 then inst = inst:FindFirstChild(names[i]) else local seen, found = 0, nil for _, child in inst:GetChildren() do if child.Name == names[i] then seen += 1 if seen == want then found = child break end end end inst = found end end if wanted and not inst then table.insert(lost, { names[1], id }) elseif wanted and placed ~= true and storedInstance then storedInstance(names[1], id, inst) end return inst end local function label(target) local parts = {} for i, name in target[1] do local ordinal = target[2][i] or 1 parts[i] = if ordinal > 1 or name == '' then name .. '[' .. ordinal .. ']' else name end return table.concat(parts, '.') end ";

/// Which targets of a chunk have to stand where they say: where one does not,
/// the chunk changes nothing and returns the `lost` ones.
#[derive(Default)]
pub(crate) enum Standing {
    #[default]
    AsFound,
    All,
    Of(BTreeSet<String>),
}

/// A chunk of Renium's own for the Edit window, which has `given` as its `...`.
pub(crate) struct StudioChunk {
    pub(crate) code: String,
    pub(crate) given: Value,
    pub(crate) placed: Standing,
    /// Luau whose result the answer has as `readBack`.
    pub(crate) read_back: Option<String>,
}

impl StudioChunk {
    /// The one that the `parameters` of a request bring.
    pub(crate) fn of(parameters: &Value) -> Option<Self> {
        Some(Self {
            code: parameters["code"].as_str()?.to_owned(),
            given: parameters.get("given")?.clone(),
            placed: Standing::AsFound,
            read_back: parameters["readBack"].as_str().map(str::to_owned),
        })
    }

    /// The chunk with what it is given as one string, so that nobody reads
    /// thousands of names as code. `made` gets the ids of what it makes, by
    /// which the answer names those that `jumped`. The plugin of an older
    /// Renium has no `ownEdit`.
    pub(crate) fn text(&self) -> String {
        // Nothing in a name may end the string.
        let given = self.given.to_string().replace("]=", "\\u005d=");
        let placed = match &self.placed {
            Standing::AsFound => "nil".into(),
            Standing::All => "true".into(),
            Standing::Of(ids) => {
                let ids = ids.iter().map(|id| format!("[{id:?}] = true"));
                format!("{{{}}}", ids.collect::<Vec<_>>().join(", "))
            }
        };
        let read_back = (self.read_back.as_ref()).map(|code| {
            format!("if type(answer) == 'table' and not (answer.lost or answer.refused) then local was, held = pcall(function() {code} end) answer.readBack = if was then held else nil end ")
        });
        format!(
            "local ownEdit = ownEdit or {{ rename = function(inst, name) inst.Name = name end, move = function(inst, parent) inst.Parent = parent end, destroy = function(inst) inst:Destroy() end }} \
             local placed, made = {placed}, {{}} local function run(...) {} end \
             local answer = run(table.unpack(game:GetService('HttpService'):JSONDecode([=[{given}]=]))) \
             if ownEdit.jumped and type(answer) == 'table' then answer.jumped = ownEdit.jumped(made) end \
             {}return answer",
            self.code,
            read_back.unwrap_or_default()
        )
    }
}

/// The target `at` resolves for a store path, as a chunk is `given` it.
pub(crate) fn given_target(path: &EditorInstancePath) -> Value {
    let mut target = vec![json!(path.path_segments), json!(path.path_ordinals)];
    target.extend(path.settings_id.as_ref().map(|id| json!(id)));
    target.into()
}

/// The Luau literal of the target `at` resolves for a store path.
pub(crate) fn luau_target(path: &EditorInstancePath) -> String {
    let ordinals = path
        .path_ordinals
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let id = (path.settings_id.as_ref()).map_or(String::new(), |id| format!(", {id:?}"));
    format!(
        "{{ {}, {{{ordinals}}}{id} }}",
        luau_string_list(&path.path_segments)
    )
}

fn luau_targets(paths: &[EditorInstancePath]) -> String {
    paths.iter().map(luau_target).collect::<Vec<_>>().join(", ")
}

pub(crate) fn luau_string_list(items: &[String]) -> String {
    let items = items
        .iter()
        .map(|item| format!("{item:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{{items}}}")
}

/// Luau that defines `read(inst, name)`: a property, or of a Model, which has
/// none as a property, the place of its pivot.
const LUAU_READ: &str = "local function read(inst, name) if name == 'Tags' then return inst:GetTags() end if inst:IsA('Model') then local pivot = inst:GetPivot() if name == 'CFrame' or name == 'Origin' then return pivot elseif name == 'Position' then return pivot.Position elseif name == 'Orientation' or name == 'Rotation' then local x, y, z if name == 'Rotation' then x, y, z = pivot:ToEulerAnglesXYZ() else x, y, z = pivot:ToOrientation() end return Vector3.new(math.deg(x), math.deg(y), math.deg(z)) end end return inst[name] end ";

/// The Edit window chunk behind `read_back_many_from_studio`.
pub(crate) fn read_back_luau(paths: &[EditorInstancePath], read: &ReadBack) -> String {
    let targets = luau_targets(paths);
    format!(
        "local placed {LUAU_AT}{LUAU_READ}local rows = {{}} for _, target in {{{targets}}} do local inst = storedInstance and target[3] and storedInstance(target[1][1], target[3]) or at(target) if not inst then table.insert(rows, {{ missing = true, path = label(target) }}) else local full = inst:GetFullName() local ok, service = pcall(game.FindService, game, target[1][1]) if ok and service then full = target[1][1] .. string.sub(full, #service.Name + 1) end local row = {{ path = full, class = inst.ClassName }} for _, name in {} do local ok, value = pcall(read, inst, name) if ok then row[name] = value end end for _, name in {} do row['@' .. name] = inst:GetAttribute(name) end table.insert(rows, row) end end return rows",
        luau_string_list(&read.properties),
        luau_string_list(&read.attributes),
    )
}

/// One live read of several instances in the Edit window, as an array of rows
/// in the order of `paths`: each row has the full name, class, the properties
/// and attributes to read, or `missing` with the path that was not found.
pub(crate) fn read_back_many_from_studio(
    paths: &[EditorInstancePath],
    read: &ReadBack,
) -> Result<Value> {
    let code = read_back_luau(paths, read);
    let result = crate::daemon::daemon_control_request(
        crate::automation::op::LUAU,
        None,
        json!({ "code": code, "edit": true, "bridgeWaitSeconds": 8.0, "bridgePorts": "8781,8782" }),
        false,
    )?;
    Ok(result
        .get("results")
        .and_then(Value::as_array)
        .and_then(|results| results.first())
        .cloned()
        .unwrap_or_else(|| json!([])))
}

/// One scoped push of the given instances of one store, without a review;
/// the summary is the push result.
pub(crate) fn push_stored_instances(
    mut args: crate::cli::PushEditorChangesArgs,
    slow_import: bool,
) -> Result<Value> {
    args.slow_import = slow_import;
    crate::project::workflows::map_meanwhile();
    unless_closed(crate::editor::sync::push_editor_changes_result(args)).map_err(|error| {
        let refused = format!("{error:#}").contains("(wanted ");
        error.context(match refused {
            true => "The files have the edit, but Roblox does not keep its value; set one it keeps, or take the edit back with `rbx rev --sync latest`",
            false => "The store was written but the push failed; push it with `rbx ps`",
        })
    })
}

/// Studio's answer to the push of an edit the files have, or, where none could
/// be asked, that nothing was pushed and why.
pub(crate) fn unless_closed(answer: Result<Value>) -> Result<Value> {
    answer.or_else(
        |error| match crate::automation::script_edit::why_not_asked(&error) {
            Some(why) => Ok(json!({ "pushed": false, "reason": why })),
            None => Err(error),
        },
    )
}

/// The push `push_stored_instances` sends, for the project in the working
/// directory: the instances `whole` with what stands below them, and the
/// `edited` values of others. Studio makes one anew that got another class, so
/// it goes whole too. `document` is the store as an edit wrote it, each Script
/// with its RunContext; without one the store is read.
pub(crate) fn stored_instances_push(
    settings_file: PathBuf,
    document: Option<&SettingsBytecode>,
    mut whole: Vec<String>,
    edited: Vec<EditedValues>,
) -> crate::cli::PushEditorChangesArgs {
    let (remade, edited): (Vec<_>, Vec<_>) =
        (edited.into_iter()).partition(|edit| edit.names.contains("ClassName"));
    let remade = (remade.into_iter().flat_map(|edit| edit.ids)).collect::<Vec<_>>();
    whole.extend_from_slice(&remade);
    let mut args = crate::cli::PushEditorChangesArgs::new(
        crate::cli::ProjectSourceArgs::current(),
        crate::cli::BridgeConnectionArgs::default_connection(),
    );
    // A scoped push creates the instances from the store; a script's text
    // travels as its file, so the files of the pushed scripts go along.
    let exact = whole.is_empty();
    let edited_ids = (edited.iter().flat_map(|edit| edit.ids.iter().cloned())).collect::<Vec<_>>();
    let scripts = match document {
        Some(document) => {
            let scripts = pushed_scripts(document, &whole, &edited_ids);
            script_files_of(&settings_file, document, &scripts)
        }
        None => pushed_script_files(&settings_file, &whole, &edited_ids).unwrap_or_default(),
    };
    let mut changed_paths = vec![settings_file.clone()];
    changed_paths.extend(scripts);
    let mut settings_ids = whole;
    settings_ids.extend(edited_ids);
    args.changed_paths = changed_paths;
    args.target_settings_ids = settings_ids;
    args.sent_edit = SentEdit::of(&settings_file, &[]);
    args.previous_class_names = (args.sent_edit.as_ref())
        .and_then(|edit| edit.classes(&settings_file, &remade).ok())
        .unwrap_or_default();
    args.exact_target_ids = exact;
    args.edited_values = edited;
    args.yes = true;
    args.verify_sources = true;
    args
}

/// The scripts of a store that are in the instances `whole` or among the
/// instances `alone`.
fn pushed_scripts(document: &SettingsBytecode, whole: &[String], alone: &[String]) -> Vec<usize> {
    let whole = whole.iter().collect::<HashSet<_>>();
    let alone = alone.iter().collect::<HashSet<_>>();
    let is_pushed = |index: usize| {
        let at = |index: usize| &document.instances[index];
        alone.contains(&at(index).settings_id)
            || std::iter::successors(Some(index), |index| at(*index).parent_index)
                .any(|index| whole.contains(&at(index).settings_id))
    };
    (0..document.instances.len())
        .filter(|index| {
            let instance = &document.instances[*index];
            is_lua_source_class(&instance.class_name) && is_pushed(*index)
        })
        .collect()
}

/// The files there are of the scripts at `scripts`.
fn script_files_of(
    settings_file: &Path,
    document: &SettingsBytecode,
    scripts: &[usize],
) -> Vec<PathBuf> {
    let service = bytecode_service_name(document, settings_file, "");
    let service_dir = crate::project::storage::source_directory(settings_file);
    let paths =
        crate::editor::paths::standing_source_paths(document, &service, &service_dir, scripts);
    let paths = paths.into_iter().flatten();
    paths.filter(|path| path.is_file()).collect()
}

/// The files of the scripts of a store that are in the instances `whole` or
/// among the instances `alone`.
/// A script's file is named by its own values and by the names of the
/// instances above it, so only the scripts and the instances above them are
/// given their values (`SettingsBytecode::read_by_rows`).
pub(crate) fn pushed_script_files(
    settings_file: &Path,
    whole: &[String],
    alone: &[String],
) -> Result<Vec<PathBuf>> {
    let (mut document, mut reader) = SettingsBytecode::read_by_rows(settings_file)?;
    let scripts = pushed_scripts(&document, whole, alone);
    if scripts.is_empty() {
        return Ok(Vec::new());
    }
    let mut rows = BTreeSet::new();
    for &script in &scripts {
        let mut row = Some(script);
        while let Some(at) = row.filter(|at| rows.insert(*at)) {
            row = document
                .instances
                .get(at)
                .and_then(|instance| instance.parent_index);
        }
    }
    let rows = rows.into_iter().collect::<Vec<_>>();
    crate::bytecode::fill_rows(&mut document, reader.as_mut(), &rows)?;
    Ok(script_files_of(settings_file, &document, &scripts))
}

/// A script file imported with `--path-json` into a project whose service is
/// store-backed gets its store instance too, so builds and pushes see it.
pub(crate) fn register_imported_script(
    loaded: &crate::project::config::LoadedProject,
    segments: &[String],
    destination: &Path,
) -> Result<Option<Value>> {
    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .context("Import destination has no file name")?;
    register_script_file(
        loaded,
        ScriptFileEntry {
            segments,
            file_name,
            source: None,
            pushes: false,
        },
    )
}

/// A script file and the store instance it stands for.
pub(crate) struct ScriptFileEntry<'a> {
    /// The service, the parents below it and the script's name.
    pub(crate) segments: &'a [String],
    /// Names the class, as the project's script suffixes read it.
    pub(crate) file_name: &'a str,
    /// The text of a script whose file is written with its store instance,
    /// into a store that is created when the service has none; without it
    /// the file is there already and a service without a store is left alone.
    pub(crate) source: Option<&'a str>,
    pub(crate) pushes: bool,
}

/// Adds the store instance of a script file through `add_store_instance`, as
/// `rbx ba` adds one; None when nothing was added (a service without a store,
/// or a script that is in the store already).
pub(crate) fn register_script_file(
    loaded: &crate::project::config::LoadedProject,
    entry: ScriptFileEntry,
) -> Result<Option<Value>> {
    let ScriptFileEntry {
        segments,
        file_name,
        source,
        pushes,
    } = entry;
    if segments.len() < 2 {
        return Ok(None);
    }
    let mut mapped = crate::project::storage::mapped_stores(&loaded.root);
    mapped.retain(|(target, _)| segments.len() > target.len() && segments.starts_with(target));
    let mapped = mapped.into_iter().max_by_key(|(target, _)| target.len());
    let segments = match &mapped {
        Some((target, _)) => &segments[target.len() - 1..],
        None => segments,
    };
    let (settings_file, service_hint) = crate::bytecode::resolve_bytecode_settings_file(
        mapped.as_ref().map(|(_, store)| store.as_path()),
        mapped.is_none().then_some(segments[0].as_str()),
        None,
        &loaded.root,
        &loaded.root.join(&loaded.project.source_root),
    )?;
    if source.is_none() && !settings_file.is_file() {
        return Ok(None);
    }
    crate::project::config::cache_script_naming(&loaded.root, loaded);
    let naming = crate::project::config::project_script_naming(&loaded.project);
    let Some((class_name, stem, run_context)) =
        crate::editor::paths::infer_source_script(file_name, &naming)
    else {
        return Ok(None);
    };
    if stem.is_none() {
        bail!(
            "{file_name} names its parent instance; register that instance with `rbx ba` and its class, then import the file"
        );
    }
    let mut parents = segments[..segments.len() - 1].to_vec();
    if source.is_some() {
        if settings_file.is_file() {
            let (document, _) = super::read_store(&settings_file)?;
            spell_as_stored(&document, &mut parents[1..]);
        }
        let path = json!(parents).to_string();
        add_missing_parents(&settings_file, &[path.as_str()], pushes)?;
    }
    let lock = lock_or_create_service_store(&settings_file, &service_hint)?;
    let (document, _) = super::read_store(&settings_file)?;
    let (parent_index, folders) = store_index_at_segments(&document, &parents[1..])?;
    if source.is_none() && !folders.is_empty() {
        bail!(
            "{} is not in the {} store",
            parents[1..].join("."),
            parents[0]
        );
    }
    let name = &segments[segments.len() - 1];
    let existing = document
        .instances
        .iter()
        .filter(|instance| {
            folders.is_empty()
                && instance.parent_index == Some(parent_index)
                && instance.name == *name
        })
        .collect::<Vec<_>>();
    match existing.as_slice() {
        [] => {}
        [instance] if is_lua_source_class(&instance.class_name) && source.is_none() => {
            let (name, class) = (name, &instance.class_name);
            if taken_in_script(&settings_file, &document, parent_index, name, class)?.is_none() {
                return Ok(None);
            }
        }
        [instance] => bail!(
            "{} already exists in the store as a {}; remove it with `rbx br` or choose another name",
            segments.join("."),
            instance.class_name
        ),
        _ => bail!("{} names several store instances", segments.join(".")),
    }
    let mut properties = Vec::new();
    if class_name == "Script"
        && let Some(context) = run_context
        && context != "Legacy"
    {
        properties.push(format!("RunContext=\"{context}\""));
    }
    if let Some(source) = source {
        properties.push(format!("Source={}", serde_json::to_string(source)?));
    }
    let request = StoreInstanceRequest {
        settings_file,
        service_hint,
        name: name.clone(),
        class_name: class_name.to_string(),
        settings_id: None,
        parent: BytecodeParentArgs {
            parent_index: Some(parent_index),
            ..BytecodeParentArgs::default()
        },
        folders: folders.to_vec(),
        properties,
        attributes: Vec::new(),
        // An import has written the script file by now, so read-only links
        // do not guard `ip`; a script created here is refused inside one as
        // any added instance is.
        override_packages: source.is_none(),
    };
    let store = super::read_store_for_structure(&request.settings_file, ScriptFiles::TakenIn)?;
    let (result, document) = add_store_instance((lock, store), request)?;
    rayon::spawn(move || drop(document));
    Ok(Some(result))
}

/// Gives the names of a path below the service root the letter case the store
/// has them in, where one sibling alone differs from a name in nothing else.
fn spell_as_stored(document: &SettingsBytecode, names: &mut [String]) {
    let mut parent = (document.instances.iter()).position(|one| one.parent_index.is_none());
    for name in names {
        let children = document.instances.iter().enumerate();
        let alike = children
            .filter(|(_, child)| child.parent_index.is_some() && child.parent_index == parent)
            .filter(|(_, child)| child.name.to_lowercase() == name.to_lowercase())
            .collect::<Vec<_>>();
        let exact = alike.iter().find(|(_, child)| child.name == *name);
        let Some((index, child)) = exact.or(alike.first().filter(|_| alike.len() == 1)) else {
            return;
        };
        name.clone_from(&child.name);
        parent = Some(*index);
    }
}

/// The store instance a path below the service root names, by exact name at
/// each level, or the last one the store holds on the way there with the
/// names it lacks; a level with several such instances is refused.
pub(super) fn store_index_at_segments<'a>(
    document: &SettingsBytecode,
    segments: &'a [String],
) -> Result<(usize, &'a [String])> {
    let mut current = document
        .instances
        .iter()
        .position(|instance| instance.parent_index.is_none())
        .context("Store has no root")?;
    for (depth, segment) in segments.iter().enumerate() {
        let matches = document
            .instances
            .iter()
            .enumerate()
            .filter(|(_, instance)| {
                instance.parent_index == Some(current) && instance.name == *segment
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        current = match matches.as_slice() {
            [] => return Ok((current, &segments[depth..])),
            [one] => *one,
            _ => bail!(
                "{segment} names {} instances in the store; register with `rbx ba -x INDEX`",
                matches.len()
            ),
        };
    }
    Ok((current, &segments[segments.len()..]))
}

/// The property and attribute maps a new instance is stored with, and the
/// script source its file receives when one was given.
pub(crate) struct NewInstanceValues {
    pub(crate) properties: Map<String, Value>,
    pub(crate) attributes: Map<String, Value>,
    /// The types of the attributes whose text could mean another.
    pub(crate) attribute_types: Map<String, Value>,
    pub(crate) given_source: Option<String>,
}

/// Validates and canonicalizes the values a new instance is created with.
/// A script stores the external-source marker and keeps the given source for
/// its file. References are left as written; the caller completes them
/// against the stores it works on. A value that cannot be stored is left out
/// and told in `refused`. `holder` is where its parent is in the world.
pub(crate) fn prepare_new_instance_values(
    class_name: &str,
    holder: Option<LinkCFrame>,
    properties: Map<String, Value>,
    attributes: Map<String, Value>,
    refused: &mut Vec<anyhow::Error>,
) -> Result<NewInstanceValues> {
    if class_name == "PackageLink" {
        bail!("PackageLink instances can only be created by Roblox package workflows");
    }
    ensure_creatable_class(class_name)?;
    let mut values = assign_to_new_instance(class_name, holder, properties, attributes, refused)?;
    if is_lua_source_class(class_name) {
        let marker = Value::String(EXTERNAL_SOURCE_MARKER.to_string());
        values.given_source = match values.properties.insert("Source".to_string(), marker) {
            Some(Value::String(source)) => Some(source),
            Some(_) => bail!("Source must be a string"),
            None => None,
        };
    }
    if class_name == "MeshPart" {
        // Every capture states it: the default changes from one Studio to the next.
        let name = "CollisionFidelity";
        let default = crate::editor::native_roots::default_value(class_name, name)?;
        (values.properties.entry(name)).or_insert(default);
    }
    Ok(values)
}

/// Makes the folders that the path of a parent lacks, and tells them.
pub(crate) fn make_parent_folders(settings_file: &Path, path: &str) -> Result<()> {
    let service_hint = crate::project::storage::store_service_name(settings_file);
    let service_hint = service_hint.unwrap_or_default();
    let lock = lock_or_create_service_store(settings_file, &service_hint)?;
    // A script file may give what the store lacks.
    let (document, _) = super::read_store(settings_file)?;
    let Some((parent, mut folders)) = Target::path(path).new_place(&document, settings_file) else {
        return Ok(());
    };
    let request = StoreInstanceRequest {
        settings_file: settings_file.to_path_buf(),
        service_hint,
        name: folders.pop().unwrap_or_default(),
        class_name: "Folder".to_string(),
        settings_id: None,
        parent: BytecodeParentArgs {
            parent_index: Some(parent),
            ..Default::default()
        },
        folders,
        properties: Vec::new(),
        attributes: Vec::new(),
        override_packages: false,
    };
    let store = super::read_store_for_structure(settings_file, ScriptFiles::TakenIn)?;
    add_store_instance((lock, store), request)?;
    eprintln!("[renium] made the folder {path}, which was missing");
    Ok(())
}

/// Adds the instance to its store, and gives the store as that wrote it.
fn add_store_instance(
    (_lock, (mut document, mut stored)): OpenStore,
    request: StoreInstanceRequest,
) -> Result<(Value, SettingsBytecode)> {
    let StoreInstanceRequest {
        settings_file,
        service_hint,
        name,
        class_name,
        settings_id,
        parent,
        folders,
        properties: raw_properties,
        attributes: raw_attributes,
        override_packages,
    } = request;
    let mut properties = parse_property_assignments(&raw_properties)?;
    let mut attributes = parse_property_assignments(&raw_attributes)?;
    let told = Assets::settle_all(
        (properties
            .iter_mut()
            .map(|(name, value)| (name.clone(), value)))
        .chain(
            attributes
                .iter_mut()
                .map(|(name, value)| (format!("@{name}"), value)),
        ),
    )?;
    let service = bytecode_service_name(&document, &settings_file, &service_hint);
    let service_directory = crate::project::storage::source_directory(&settings_file);
    let service_dir = service_directory.as_path();
    let name = name_without_file_ending(&class_name, name, service_dir)?;
    let files_before = build_editor_source_paths_by_index(&document, &service, service_dir);
    let sources_before = SourcePathsBefore::capture(&document, &files_before);
    let mut parent_index = find_parent(&parent, &document, &settings_file)?;
    if let Some(parent_index) = parent_index {
        let links = super::store_link_enforcement(&settings_file, override_packages)?;
        super::reject_read_only_link_edit(&links, &document, &settings_file, parent_index)?;
    }
    let mut created_folders = Vec::with_capacity(folders.len());
    for name in folders {
        let parent = parent_index.map_or("", |index| &document.instances[index].class_name);
        let class = container_class(parent, &name).to_string();
        let spec = AddInstanceSpec::new(None, name, class, parent_index);
        let added = instance_api::add_instance(&mut document, spec)?;
        parent_index = Some(added.index);
        created_folders.push(added.settings_id);
    }
    if let Some(parent) = parent_index {
        reject_second_container(&document, parent, &name, &class_name)?;
    }
    let mut holder = None;
    if (properties.keys()).any(|name| place_in_world(&class_name, name).is_some()) {
        let rows = carriers(&document, parent_index);
        stored.materialize(&mut document, &rows)?;
        holder = world_place(&document, parent_index);
    }
    let mut refused = Vec::new();
    let NewInstanceValues {
        mut properties,
        attributes,
        attribute_types,
        given_source,
    } = prepare_new_instance_values(&class_name, holder, properties, attributes, &mut refused)?;
    let references = (properties.iter())
        .filter(|(_, value)| !WrittenReferences::of(value).is_empty())
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    let standing = match (&settings_id, parent_index) {
        (None, Some(parent)) => standing_script(
            &settings_file,
            (&document, &files_before),
            parent,
            (&name, &class_name),
            given_source.as_deref(),
        )?,
        _ => None,
    };
    let added = if let Some(index) = standing {
        stored.materialize(&mut document, &[index])?;
        properties.remove("Source");
        let instance = &mut document.instances[index];
        instance.properties.extend(properties);
        instance.attributes.extend(attributes);
        instance_api::AddedInstance {
            index,
            settings_id: instance.settings_id.clone(),
        }
    } else {
        instance_api::add_instance(
            &mut document,
            AddInstanceSpec {
                settings_id,
                name,
                class_name,
                parent_index,
                properties,
                attributes,
            },
        )?
    };
    // With the instance in place, a path may also start at it or lead to it.
    let mut referenced = ReferencedStores::default();
    for name in references {
        let holder = Holder {
            row: added.index,
            property: &name,
            early: false,
        };
        let mut value = document.instances[added.index].properties[&name].clone();
        let qualified = referenced.qualify(&mut value, (&settings_file, &document), holder);
        refused.extend(qualified.and_then(Unresolved::check).err());
        document.instances[added.index]
            .properties
            .insert(name, value);
    }
    if is_unseated_joint(&document.instances[added.index]) {
        let parts = ["Part0", "Part1"].map(|name| {
            let part = document.instances[added.index].properties[name]["settingsId"].as_str()?;
            (document.instances.iter()).position(|instance| instance.settings_id == part)
        });
        if let [Some(part0), Some(part1)] = parts {
            stored.materialize(&mut document, &[part0, part1])?;
            let [part0, part1] = [part0, part1].map(|part| place_of(&document.instances[part]));
            seat_joint(&mut document.instances[added.index], part0, part1);
        }
    }
    let mut refusals = Refusals::default();
    refused.iter().for_each(|error| refusals.add(0, "", error));
    refusals.check()?;
    let mut writes = BTreeMap::new();
    let mut removals = Vec::new();
    let source_paths = collect_source_path_updates(
        &sources_before,
        &document,
        &service,
        service_dir,
        &mut writes,
        &mut removals,
    )?;
    writes.insert(
        settings_file.clone(),
        stored.encode_restructured(&document)?,
    );
    let mut adopted_source = None;
    if is_lua_source_class(&document.instances[added.index].class_name)
        && let Some(Some(source_path)) = source_paths.get(added.index)
    {
        match new_script_source(source_path, given_source.as_deref().map(str::as_bytes))? {
            Some(bytes) => {
                writes.insert(source_path.clone(), bytes);
            }
            None => adopted_source = Some(source_path.clone()),
        }
    }
    let read = adopted_source.as_deref().into_iter().collect::<Vec<_>>();
    let folders = FolderSpellings::respell(&writes, &removals, &read);
    let changed_paths = folders.changed_paths(&writes, &removals);
    let source_writes = changed_paths
        .iter()
        .filter(|path| *path != &settings_file)
        .cloned()
        .collect::<Vec<_>>();
    let adopted_source = adopted_source.map(|path| folders.spelled(&path, true));
    folders.apply(&writes, &removals)?;
    let path = studio_paths(&document, &settings_file, &[added.index]).remove(&added.index);
    let mut result = json!({
        "ok": true,
        "settingsFile": settings_file,
        "index": added.index,
        "settingsId": added.settings_id,
        "createdFolders": created_folders,
        "pathSegments": path.as_ref().map(|path| &path.path_segments),
        "pathOrdinals": path.as_ref().map(|path| &path.path_ordinals),
        "changedPaths": changed_paths,
        "sourceWrites": source_writes,
    });
    if let Some(adopted) = adopted_source {
        result["adoptedSource"] = json!(adopted);
    }
    crate::app::output::drop_empty(&mut result, &["createdFolders", "sourceWrites"]);
    if !attribute_types.is_empty() {
        result["attributeTypes"] = Value::Object(attribute_types);
    }
    note_settled(&mut result, told);
    rayon::spawn(move || drop((stored, sources_before)));
    Ok((result, document))
}

/// The script `name` of a class under a parent that `document` has from its
/// file alone: the store at `settings_file` does not hold it yet.
pub(crate) fn taken_in_script(
    settings_file: &Path,
    document: &SettingsBytecode,
    parent_index: usize,
    name: &str,
    class_name: &str,
) -> Result<Option<usize>> {
    let mut alike = (document.instances.iter().enumerate())
        .filter(|(_, instance)| {
            instance.parent_index == Some(parent_index)
                && instance.name == name
                && instance.class_name == class_name
        })
        .peekable();
    if alike.peek().is_none() || !is_lua_source_class(class_name) {
        return Ok(None);
    }
    let stored = SettingsBytecode::read_structure_file(settings_file)?.instances;
    let taken_in = alike.find(|(_, instance)| {
        !(stored.iter()).any(|stored| stored.settings_id == instance.settings_id)
    });
    Ok(taken_in.map(|(index, _)| index))
}

/// The script that an add of one stands for: `taken_in_script`, or else the
/// only one of that name and class there, which an earlier command or Live Sync
/// took in from its file. A name that is the class, or another text than
/// `source`, asks for one more.
pub(crate) fn standing_script(
    settings_file: &Path,
    (document, files): (&SettingsBytecode, &[Option<PathBuf>]),
    parent_index: usize,
    (name, class_name): (&str, &str),
    source: Option<&str>,
) -> Result<Option<usize>> {
    let taken_in = taken_in_script(settings_file, document, parent_index, name, class_name)?;
    if taken_in.is_some() || !is_lua_source_class(class_name) || name == class_name {
        return Ok(taken_in);
    }
    let alike = |(_, instance): &(usize, &SettingsBytecodeInstance)| {
        instance.parent_index == Some(parent_index)
            && instance.name == name
            && instance.class_name == class_name
    };
    let mut alike = (document.instances.iter().enumerate()).filter(alike);
    let (Some((index, _)), None) = (alike.next(), alike.next()) else {
        return Ok(None);
    };
    let file = files.get(index).and_then(Option::as_deref);
    let has_text = file.is_some_and(|file| {
        new_script_source(file, source.map(str::as_bytes)).is_ok_and(|bytes| bytes.is_none())
    });
    Ok(has_text.then_some(index))
}

/// The bytes a new script's file receives, or None when a file already at
/// its path is adopted as the source. A file that exists is never replaced
/// by an empty source, and a given source that differs from it is refused.
pub(crate) fn new_script_source(
    source_path: &Path,
    given: Option<&[u8]>,
) -> Result<Option<Vec<u8>>> {
    let existing = source_path
        .is_file()
        .then(|| fs::read(source_path))
        .transpose()
        .with_context(|| format!("Failed to read {}", source_path.display()))?;
    match (existing, given) {
        (None, given) => Ok(Some(given.unwrap_or_default().to_vec())),
        (Some(_), None) => Ok(None),
        (Some(existing), Some(given)) if existing == given => Ok(None),
        (Some(_), Some(_)) => bail!(
            "{} already exists with different contents; omit the Source property to adopt the file, or change the file first",
            source_path.display()
        ),
    }
}

/// Copies the instance `source_id` of a store, `(file, service)`, with its
/// subtree and script files, under `parent_id` in a store. In the result
/// `rootSettingsId` names the copy and `settingsIds` every copied instance.
/// The caller applies the read-only link check.
///
/// With `name`, the copy then takes that name as `rbx bs` renames it (see
/// `renamed_copy`), and the store is written once, with the name; the
/// result is the copy's, with the name and the path it gives. Beside it is the
/// store as that wrote it.
pub(crate) fn clone_stored_instance(
    (source_file, source_service): (&Path, &str),
    source_id: &str,
    (settings_file, service): (&Path, &str),
    parent_id: &str,
    name: Option<&str>,
) -> Result<(Value, SettingsBytecode)> {
    let (settings_file, service_hint) =
        resolve_bytecode_cli_settings_file(Some(settings_file), None, Some(service))?;
    let across = source_file != settings_file;
    let mut project_stores = match name {
        Some(_) => super::project_store_files(&settings_file)?,
        None => BTreeSet::from([settings_file.clone()]),
    };
    if across {
        project_stores.insert(source_file.to_path_buf());
    }
    let locks = lock_existing_service_stores(project_stores.iter().map(PathBuf::as_path))?;
    let (mut document, mut stored) =
        super::read_store_for_structure(&settings_file, ScriptFiles::TakenIn)?;
    let service = bytecode_service_name(&document, &settings_file, &service_hint);
    let index_of = |document: &SettingsBytecode, settings_id: &str| {
        let mut instances = document.instances.iter();
        instances.position(|instance| instance.settings_id == settings_id)
    };
    let target_parent_index =
        index_of(&document, parent_id).context("Parent instance was not found")?;
    let mut index = StoreIndex::new(&document);
    let mut original = match across {
        true => {
            let (document, stored) =
                super::read_store_for_structure(source_file, ScriptFiles::TakenIn)?;
            let index = StoreIndex::new(&document);
            Some((document, stored, index))
        }
        false => None,
    };
    let (from, values, rows) = match &mut original {
        Some((document, stored, index)) => (document, stored, &*index),
        None => (&mut document, &mut stored, &index),
    };
    let source_index = index_of(from, source_id).context("Source instance was not found")?;
    if from.instances[source_index].parent_index.is_none() {
        bail!("Service roots cannot be copied");
    }
    let came_from = studio_paths(from, source_file, &[source_index]).remove(&source_index);
    let came_from = came_from.map(|path| path.path_segments);
    values.materialize(from, &rows.subtree(source_index))?;
    let mut original = original.map(|(document, _, index)| (document, index));
    let original_paths = original.as_ref().map(|(document, _)| {
        let source_dir = crate::project::storage::source_directory(source_file);
        build_editor_source_paths_by_index(document, source_service, &source_dir)
    });

    let service_dir = crate::project::storage::source_directory(&settings_file);
    let source_paths_before = build_editor_source_paths_by_index(&document, &service, &service_dir);
    let sources_before = SourcePathsBefore::capture(&document, &source_paths_before);
    let _cloning = crate::app::profile::span("subtree copy");
    let cloned = clone_store_subtree(
        (&mut document, &mut index),
        (
            source_service,
            (original.as_mut()).map(|(document, index)| (&*document, index)),
        ),
        (source_index, target_parent_index),
        None,
    )?;
    let cloned_settings_ids = cloned
        .copies
        .iter()
        .map(|&(_, new_index)| document.instances[new_index].settings_id.clone())
        .collect::<Vec<_>>();
    let root_settings_id = document.instances[cloned.root_index].settings_id.clone();

    let mut writes = BTreeMap::new();
    let mut removals = Vec::new();
    let mut source_paths_after = collect_source_path_updates(
        &sources_before,
        &document,
        &service,
        &service_dir,
        &mut writes,
        &mut removals,
    )?;
    let mut source_copies = Vec::new();
    let original_paths = original_paths.as_ref().unwrap_or(&source_paths_before);
    for &(old_index, new_index) in &cloned.copies {
        if script_file_names(&document.instances[new_index].class_name).is_none() {
            continue;
        }
        let Some(Some(from)) = original_paths.get(old_index) else {
            continue;
        };
        let Some(Some(to)) = source_paths_after.get_mut(new_index) else {
            continue;
        };
        preserve_source_path_extension(from, to);
        if from == to || !from.exists() {
            continue;
        }
        let bytes = fs::read(from).with_context(|| format!("Failed to read {}", from.display()))?;
        super::check_new_source_file(to, &bytes)?;
        writes.insert(to.clone(), bytes);
        source_copies.push((from.clone(), to.clone()));
    }
    let answer = |document: &SettingsBytecode,
                  root_index: usize,
                  changed_paths: Vec<PathBuf>,
                  source_copies: Vec<(PathBuf, PathBuf)>| {
        let _answer = crate::app::profile::span("copy answer");
        let root = &document.instances[root_index];
        let path = studio_paths(document, &settings_file, &[root_index]).remove(&root_index);
        let source_copies = (source_copies.into_iter())
            .map(|(from, to)| json!({ "from": from, "to": to }))
            .collect::<Vec<_>>();
        json!({
            "ok": true,
            "settingsFile": settings_file,
            "service": service,
            "rootSettingsId": root_settings_id,
            "name": root.name,
            "className": root.class_name,
            "pathSegments": path.as_ref().map(|path| &path.path_segments),
            "pathOrdinals": path.as_ref().map(|path| &path.path_ordinals),
            "from": came_from,
            "settingsIds": cloned_settings_ids,
            "instances": cloned_settings_ids.len(),
            "sourceCopies": source_copies,
            "changedPaths": changed_paths,
        })
    };
    let source_dir = crate::project::storage::source_directory(source_file);
    let copy_described = |document: &SettingsBytecode, root: usize, writes: &mut _| {
        let from = original.as_ref().map_or(document, |(from, _)| from);
        let was = Named::new(from, &source_dir);
        let copies = cloned_settings_ids.iter().zip(&cloned.copies);
        let copies = copies.map(|(id, (original, _))| (id.as_str(), *original));
        let copies = copies.collect::<HashMap<_, _>>();
        let of = |id: &str| Some((&was, *copies.get(id)?));
        let now = Named::new(document, &service_dir);
        DescribedMoves::default().copied(&of, (&now, root), writes)
    };
    let Some(name) = name else {
        copy_described(&document, cloned.root_index, &mut writes)?;
        writes.insert(
            settings_file.clone(),
            stored.encode_restructured(&document)?,
        );
        let read = (source_copies.iter().map(|(from, _)| from.as_path())).collect::<Vec<_>>();
        let folders = FolderSpellings::respell(&writes, &removals, &read);
        let changed_paths = folders.changed_paths(&writes, &removals);
        let source_copies = folders.landed(source_copies);
        folders.apply(&writes, &removals)?;
        locks.release();
        let result = answer(&document, cloned.root_index, changed_paths, source_copies);
        rayon::spawn(move || drop(stored));
        return Ok((result, document));
    };
    // The copy and its rename are planned whole, and nothing is written until
    // the store is encoded: a copy refused or failed leaves every file as it was.
    let root_index = cloned.root_index;
    let copy_rows = cloned
        .copies
        .iter()
        .map(|&(_, row)| row)
        .collect::<Vec<_>>();
    let names =
        super::references::names_of_moved((&settings_file, &service), &document, &copy_rows);
    let others = project_stores.iter().filter(|file| **file != settings_file);
    let referring =
        super::references::read_with_referring((&mut document, &mut stored), &names, others)?;
    super::reject_owned_instance(&document, root_index)?;
    let copied = document.copied();
    let (root_index, moves) = renamed_copy(
        (&settings_file, &service, &service_dir),
        (&mut document, &copied),
        (root_index, referring),
        (name, &mut writes, &mut removals),
    )?;
    copy_described(&document, root_index, &mut writes)?;
    writes.insert(
        settings_file.clone(),
        stored.encode_restructured(&document)?,
    );
    let mut moved_to = HashMap::with_capacity(moves.len());
    for (from, to) in &moves {
        moved_to.entry(exact_path_key(from)).or_insert(to);
    }
    let moved = |path: PathBuf| match moved_to.get(&exact_path_key(&path)) {
        Some(&to) => to.clone(),
        None => path,
    };
    let source_copies = (source_copies.into_iter())
        .map(|(from, to)| (moved(from), moved(to)))
        .collect::<Vec<_>>();
    let read = (source_copies.iter().map(|(from, _)| from.as_path())).collect::<Vec<_>>();
    let folders = FolderSpellings::respell(&writes, &removals, &read);
    let changed_paths = folders.changed_paths(&writes, &removals);
    let source_copies = folders.landed(source_copies);
    folders.apply(&writes, &removals)?;
    locks.release();
    let result = answer(&document, root_index, changed_paths, source_copies);
    rayon::spawn(move || drop((copied, stored)));
    Ok((result, document))
}

/// The rename `rbx cp -n` gives the copy at `root` of a store, as `rbx bs`
/// renames an instance of a store `copied` holds as the copy left it: the
/// script files of the copy and of any instance whose path the name changes
/// move from where the copy put them, and the references of the store and of
/// the `referring` stores follow the copy and the instances whose path the
/// name changes. `writes` and `removals` are the copy's file changes, not yet
/// made; they come out as the copy and the rename make them together.
/// Returns where the copy stands and the script files the rename moves, each
/// from where the copy leaves it.
fn renamed_copy(
    (settings_file, service, service_dir): (&Path, &str, &Path),
    (document, copied): (&mut SettingsBytecode, &SettingsBytecode),
    (root, referring): (usize, BTreeMap<String, super::references::ReferringStore>),
    (name, writes, removals): (&str, &mut BTreeMap<PathBuf, Vec<u8>>, &mut Vec<PathBuf>),
) -> Result<(usize, Vec<(PathBuf, PathBuf)>)> {
    let _span = crate::app::profile::span("copy renamed");
    let class_name = &document.instances[root].class_name;
    let name = name_without_file_ending(class_name, name.to_string(), service_dir)?;
    let mut value = Value::String(name);
    let scope = instance_api::PropertyScope::Metadata;
    let (stored, ..) = super::stored_property_edit(document, root, "Name", &mut value, scope)?;
    if is_protected_engine_container(document, root) {
        bail!("{} metadata is read-only", document.instances[root].name);
    }
    let children = settings_children_by_parent(document);
    let mut moved = Vec::new();
    collect_settings_subtree_preorder(&children, root, &mut moved);
    let paths_before = build_editor_source_paths_by_index(copied, service, service_dir);
    instance_api::set_instance_property(document, root, &stored, value, scope)?;
    let mut root = root;
    if let Some(moved_to) = instance_api::order_reparented_instances_last(document, copied) {
        moved = moved.iter().map(|index| moved_to[*index]).collect();
        root = moved_to[root];
    }
    let paths_before = (paths_before.into_iter())
        .map(|path| path.map(|path| as_copy_leaves(path, writes, removals)))
        .collect::<Vec<_>>();
    let before = SourcePathsBefore::capture(copied, &paths_before);
    let mut moves = Vec::new();
    let after = build_editor_source_paths_by_index(document, service, service_dir);
    for (instance, to) in document.instances.iter().zip(after) {
        if let (Some(mut to), Some(from)) = (to, before.files.get(&instance.settings_id)) {
            preserve_source_path_extension(from, &mut to);
            moves.push((from.clone(), to));
        }
    }
    moved_after_copy(&moves, writes, removals)?;
    let own = crate::project::storage::store_key(settings_file)
        .context("Service settings path has no service name")?;
    let placed = super::references::PlacedStores::beside(settings_file);
    let version = document.version;
    let instances = std::mem::take(&mut document.instances);
    let mut documents = BTreeMap::from([(own.clone(), SettingsBytecode { version, instances })]);
    let mut stores = BTreeMap::new();
    for (service, store) in referring {
        documents.insert(service.clone(), store.document);
        stores.insert(service, (store.file, store.stored));
    }
    let edited = BTreeMap::from([(own.clone(), copied)]);
    let mut changed = super::references::follow_edited_references(&edited, &mut documents, &placed);
    let moved = super::references::MovedRows::within(&own, moved.into_iter().collect());
    changed.extend(canonicalize_settings_references_for_moves(
        &mut documents,
        &moved,
        &placed,
    ));
    for changed in changed {
        if let Some((file, stored)) = stores.get(&changed) {
            writes.insert(file.clone(), stored.encode(&documents[&changed])?);
        }
    }
    *document = (documents.remove(&own)).context("The copied store went missing")?;
    rayon::spawn(move || drop((documents, stores)));
    Ok((root, moves))
}

/// The file a copy whose file changes are `writes` and `removals` leaves
/// where the project's files hold it: the extension a script file keeps is
/// the one of the file the project has, after the copy, as script paths are
/// found from the files there.
fn as_copy_leaves(
    path: PathBuf,
    writes: &BTreeMap<PathBuf, Vec<u8>>,
    removals: &[PathBuf],
) -> PathBuf {
    let naming = path
        .parent()
        .map(crate::project::config::cached_script_naming);
    let preserved = naming.is_some_and(|naming| {
        naming.extension == crate::project::config::ScriptExtensionPolicy::Preserve
    });
    let scripted = (path.extension().and_then(|extension| extension.to_str()))
        .is_some_and(|extension| matches!(extension, "luau" | "lua"));
    if !preserved || !scripted {
        return path;
    }
    let held = |path: &PathBuf| match copy_wrote(writes, path) {
        Some(_) => true,
        None => path.is_file() && !copy_removed(removals, path),
    };
    let found = ["luau", "lua"].map(|extension| path.with_extension(extension));
    found.into_iter().find(held).unwrap_or(path)
}

fn copy_wrote<'w>(writes: &'w BTreeMap<PathBuf, Vec<u8>>, path: &Path) -> Option<&'w Vec<u8>> {
    let key = exact_path_key(path);
    (writes.iter()).find_map(|(written, bytes)| (exact_path_key(written) == key).then_some(bytes))
}

fn copy_removed(removals: &[PathBuf], path: &Path) -> bool {
    (removals.iter()).any(|gone| exact_path_key(gone) == exact_path_key(path))
}

/// Adds to the file changes of a copy, `writes` and `removals`, the script
/// moves `moves` that follow it, each reading its file as the copy leaves
/// it: the changes come out as the copy's made and then the moves'.
fn moved_after_copy(
    moves: &[(PathBuf, PathBuf)],
    writes: &mut BTreeMap<PathBuf, Vec<u8>>,
    removals: &mut Vec<PathBuf>,
) -> Result<()> {
    let mut moved = BTreeMap::new();
    let mut left = Vec::new();
    let wrote = (writes.iter()).map(|(path, bytes)| (exact_path_key(path), bytes));
    let wrote = wrote.collect::<HashMap<_, _>>();
    let removed = exact_keys(removals.iter());
    for (from, to) in moves {
        let key = exact_path_key(from);
        if key == exact_path_key(to) {
            continue;
        }
        let bytes = match wrote.get(&key) {
            Some(bytes) => (*bytes).clone(),
            None if from.is_file() && !removed.contains(&key) => {
                fs::read(from).with_context(|| format!("Failed to read {}", from.display()))?
            }
            None => continue,
        };
        moved.insert(to.clone(), bytes);
        left.push(from.clone());
    }
    let landed = exact_keys(moved.keys());
    left.retain(|from| !landed.contains(&exact_path_key(from)));
    let gone = exact_keys(&left);
    writes.retain(|written, _| !gone.contains(&exact_path_key(written)));
    writes.extend(moved);
    removals.extend(left);
    let written = exact_keys(writes.keys());
    removals.retain(|path| path.is_file() && !written.contains(&exact_path_key(path)));
    removals.sort_by_key(|path| exact_path_key(path));
    removals.dedup_by(|left, right| exact_path_key(left) == exact_path_key(right));
    Ok(())
}

/// The exact keys of `paths`, to look many paths up in without going through
/// them for each.
fn exact_keys<'p>(paths: impl IntoIterator<Item = &'p PathBuf>) -> HashSet<String> {
    paths.into_iter().map(|path| exact_path_key(path)).collect()
}

/// A copied subtree: the copy's root and, in subtree order, each original's
/// index paired with its copy's.
pub(crate) struct ClonedSubtree {
    pub(crate) root_index: usize,
    pub(crate) copies: Vec<(usize, usize)>,
}

/// Copies the subtree at `source_index`, of `document` or of the store `from`
/// of another service, under `parent_index` of `document` in memory, and
/// `index` takes the copies in. The copy's root takes `name`, or a name unique
/// among its new siblings; every copy gets a fresh id, scripts drop their
/// stored source, no copy keeps the UniqueId of its original, and references
/// inside the subtree point at the copies. `service` is that of the original.
pub(crate) fn clone_store_subtree(
    (document, index): (&mut SettingsBytecode, &mut StoreIndex),
    (service, mut from): (&str, Option<(&SettingsBytecode, &mut StoreIndex)>),
    (source_index, parent_index): (usize, usize),
    name: Option<&str>,
) -> Result<ClonedSubtree> {
    let _span = crate::app::profile::span("subtree copy in memory");
    let (source, held) = match &mut from {
        Some((source, held)) => (*source, &mut **held),
        None => (&*document, &mut *index),
    };
    let source_subtree = held.subtree(source_index);
    reject_package_link_subtree_mutation(source, &source_subtree, "copied")?;
    let paths_before = (source_subtree.iter())
        .map(|&row| (row, held.path(source, row)))
        .collect::<HashMap<_, _>>();
    let from = from.map(|(source, _)| source);
    if from.is_none() && source_subtree.contains(&parent_index) {
        bail!("Cannot copy an instance into itself or one of its descendants");
    }
    let root_name = name.map_or_else(
        || {
            let requested = &from.unwrap_or(&*document).instances[source_index].name;
            unique_editor_child_name(requested, &mut 0, |name| {
                let named = index.named(document, (Some(parent_index), name), None, false);
                named.iter().any(|&row| {
                    let sibling = &document.instances[row];
                    sibling.name == name && sibling.parent_index == Some(parent_index)
                })
            })
        },
        str::to_string,
    );
    let mut old_to_new_index = HashMap::<usize, usize>::with_capacity(source_subtree.len());
    let mut copies = Vec::with_capacity(source_subtree.len());
    for old_index in source_subtree.iter().copied() {
        let old_instance = from.unwrap_or(&*document).instances[old_index].clone();
        let new_parent_index = if old_index == source_index {
            Some(parent_index)
        } else {
            Some(
                old_instance
                    .parent_index
                    .and_then(|parent_index| old_to_new_index.get(&parent_index).copied())
                    .ok_or_else(|| {
                        anyhow::anyhow!("Clone source subtree is missing a parent mapping")
                    })?,
            )
        };
        let settings_id = index.fresh_id(document);
        let new_index = document.instances.len();
        let name = if old_index == source_index {
            root_name.clone()
        } else {
            old_instance.name
        };
        let mut properties = old_instance.properties;
        properties.remove("Source");
        properties.remove("LinkedSource");
        properties.remove("UniqueId");
        document.instances.push(SettingsBytecodeInstance {
            settings_id,
            name,
            class_name: old_instance.class_name,
            parent_index: new_parent_index,
            properties,
            attributes: old_instance.attributes,
        });
        index.added(document);
        old_to_new_index.insert(old_index, new_index);
        copies.push((old_index, new_index));
    }
    let mut ref_map = build_clone_ref_map(
        from.unwrap_or(&*document),
        CloneRefMapInput {
            source_subtree: &source_subtree,
            old_to_new_index: &old_to_new_index,
            path_before: &|row| {
                let path = paths_before.get(&row)?;
                Some((&path.path_segments, Some(&path.path_ordinals)))
            },
        },
    );
    ref_map.store_service = Some(service.to_string());
    for new_index in old_to_new_index.values().copied() {
        if let Some(instance) = document.instances.get_mut(new_index) {
            remap_internal_clone_refs_in_record(&mut instance.properties, &ref_map);
            remap_internal_clone_refs_in_record(&mut instance.attributes, &ref_map);
        }
    }
    Ok(ClonedSubtree {
        root_index: old_to_new_index[&source_index],
        copies,
    })
}

pub(crate) struct BytecodeCloneRefMap {
    /// The service of the store the instances are copied from. With it, a
    /// reference whose path leads into another service is not one to a
    /// copied instance, even when its settings id matches one: ids are
    /// unique within a store only.
    pub(crate) store_service: Option<String>,
    pub(crate) new_index_by_old: HashMap<usize, usize>,
    pub(crate) old_index_by_settings_id: HashMap<String, usize>,
    pub(crate) old_index_by_debug_id: HashMap<String, usize>,
    pub(crate) old_index_by_path_key: HashMap<String, Option<usize>>,
    pub(crate) old_index_by_path_parts_key: HashMap<String, usize>,
}

pub(crate) fn collect_settings_subtree_preorder(
    children_by_parent: &[Vec<usize>],
    index: usize,
    out: &mut Vec<usize>,
) {
    let mut stack = vec![index];
    let mut visited = HashSet::new();
    while let Some(current) = stack.pop() {
        if !visited.insert(current) {
            continue;
        }
        out.push(current);
        if let Some(children) = children_by_parent.get(current) {
            stack.extend(children.iter().rev().copied());
        }
    }
}

pub(crate) fn bytecode_service_name(
    document: &SettingsBytecode,
    settings_file: &Path,
    service: &str,
) -> String {
    if !service.is_empty() && crate::project::storage::names_above(settings_file).is_empty() {
        return service.to_string();
    }
    document
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none())
        .map(|instance| instance.name.clone())
        .or_else(|| crate::project::storage::store_service_name(settings_file))
        .unwrap_or_default()
}

pub(crate) fn reject_package_link_instance_mutation(
    document: &SettingsBytecode,
    index: usize,
    action: &str,
) -> Result<()> {
    let instance = document
        .instances
        .get(index)
        .with_context(|| format!("Invalid instance index {index}"))?;
    if instance.class_name == "PackageLink" {
        bail!(
            "PackageLink instances cannot be {action}; use upl on the package root to remove its link"
        );
    }
    Ok(())
}

pub(crate) fn reject_package_link_subtree_mutation(
    document: &SettingsBytecode,
    indices: &[usize],
    action: &str,
) -> Result<()> {
    if indices.iter().any(|index| {
        document
            .instances
            .get(*index)
            .is_some_and(|instance| instance.class_name == "PackageLink")
    }) {
        bail!("Package-bearing instances cannot be {action}; use upl on the package root first");
    }
    Ok(())
}

/// The name of a new instance among siblings of which none has it yet.
/// `copies` is how many copies of that name are known to be `taken`.
pub(crate) fn unique_editor_child_name(
    requested: &str,
    copies: &mut usize,
    mut taken: impl FnMut(&str) -> bool,
) -> String {
    let base = match requested.trim() {
        "" => "Instance",
        base => base,
    };
    if !taken(base) {
        return base.to_string();
    }
    loop {
        *copies += 1;
        let candidate = match *copies {
            1 => format!("{base} Copy"),
            copy => format!("{base} Copy {copy}"),
        };
        if !taken(&candidate) {
            return candidate;
        }
    }
}

/// Where the numbers of the new ids of an edit start: anywhere. Counted from
/// the store, the id of a removed instance, or one another branch gave,
/// would come back on something else, and a merge would take the two for one.
/// The tests name the ids they expect, so there the count stays.
pub(crate) fn fresh_id_start(rows: usize) -> usize {
    if cfg!(test) {
        return rows;
    }
    let mut start = [0; 5];
    match getrandom::fill(&mut start) {
        Ok(()) => start
            .iter()
            .fold(1, |start, byte| start << 8 | usize::from(*byte)),
        Err(_) => rows,
    }
}

pub(crate) fn next_editor_settings_id_fast(
    existing: &mut HashSet<String>,
    next_seed: &mut usize,
) -> String {
    loop {
        let candidate = format!("editor:{:x}", *next_seed);
        *next_seed += 1;
        if existing.insert(candidate.clone()) {
            return candidate;
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CloneRefMapInput<'a, 'p> {
    pub(crate) source_subtree: &'a [usize],
    pub(crate) old_to_new_index: &'a HashMap<usize, usize>,
    pub(crate) path_before: &'a PathAt<'p>,
}

/// The names of a path and their numbers.
type PathParts<'a> = (&'a Vec<String>, Option<&'a Vec<usize>>);

/// The path of the instance at a row.
pub(crate) type PathAt<'a> = dyn Fn(usize) -> Option<PathParts<'a>> + 'a;

/// `CloneRefMapInput::path_before` of the paths `build_editor_instance_path_parts`
/// gives.
pub(crate) fn path_at<'a>(
    segments: &'a [Option<Vec<String>>],
    ordinals: &'a [Option<Vec<usize>>],
) -> impl Fn(usize) -> Option<PathParts<'a>> + 'a {
    |row| {
        let segments = segments.get(row)?.as_ref()?;
        Some((segments, ordinals.get(row).and_then(Option::as_ref)))
    }
}

pub(crate) fn build_clone_ref_map(
    document: &SettingsBytecode,
    input: CloneRefMapInput<'_, '_>,
) -> BytecodeCloneRefMap {
    let mut old_index_by_settings_id = HashMap::with_capacity(input.source_subtree.len());
    let mut old_index_by_debug_id = HashMap::new();
    let mut old_index_by_path_key = HashMap::with_capacity(input.source_subtree.len());
    let mut old_index_by_path_parts_key = HashMap::with_capacity(input.source_subtree.len());
    for old_index in input.source_subtree.iter().copied() {
        if let Some(instance) = document.instances.get(old_index) {
            old_index_by_settings_id.insert(instance.settings_id.clone(), old_index);
            if let Some(debug_id) = instance.settings_id.strip_prefix("debug:") {
                old_index_by_debug_id.insert(debug_id.to_string(), old_index);
            }
        }
        if let Some((path_segments, path_ordinals)) = (input.path_before)(old_index) {
            let path_key = instance_path_key(path_segments);
            old_index_by_path_key
                .entry(path_key)
                .and_modify(|existing| *existing = None)
                .or_insert(Some(old_index));
            if let Some(path_ordinals) = path_ordinals {
                old_index_by_path_parts_key.insert(
                    instance_path_parts_key(path_segments, path_ordinals),
                    old_index,
                );
            }
        }
    }
    BytecodeCloneRefMap {
        store_service: None,
        new_index_by_old: input.old_to_new_index.clone(),
        old_index_by_settings_id,
        old_index_by_debug_id,
        old_index_by_path_key,
        old_index_by_path_parts_key,
    }
}

pub(crate) fn remap_internal_clone_refs_in_record(
    record: &mut Map<String, Value>,
    refs: &BytecodeCloneRefMap,
) {
    for value in record.values_mut() {
        remap_internal_clone_refs(value, refs);
    }
}

fn remap_internal_clone_refs(value: &mut Value, refs: &BytecodeCloneRefMap) -> bool {
    match value {
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed = remap_internal_clone_refs(item, refs) || changed;
            }
            changed
        }
        Value::Object(object) => {
            if object.get("_type").and_then(Value::as_str) == Some("Ref") {
                return remap_ref_object(object, refs);
            }
            let mut changed = false;
            if let Some(Value::Object(ref_object)) = object.get_mut("Ref") {
                changed = remap_ref_object(ref_object, refs) || changed;
            }
            for nested in object.values_mut() {
                changed = remap_internal_clone_refs(nested, refs) || changed;
            }
            changed
        }
        _ => false,
    }
}

fn remap_ref_object(object: &mut Map<String, Value>, refs: &BytecodeCloneRefMap) -> bool {
    let Some(old_index) = ref_old_index(object, refs) else {
        return false;
    };
    let Some(new_index) = refs.new_index_by_old.get(&old_index).copied() else {
        return false;
    };
    for selector in SETTINGS_REFERENCE_SELECTOR_KEYS {
        object.remove(selector);
    }
    object.insert("instanceIndex".to_string(), json!((new_index + 1) as u64));
    true
}

pub(crate) fn ref_old_index(
    object: &Map<String, Value>,
    refs: &BytecodeCloneRefMap,
) -> Option<usize> {
    let path_service = object
        .get("pathSegments")
        .and_then(Value::as_array)
        .and_then(|segments| segments.first())
        .and_then(Value::as_str);
    if let (Some(path_service), Some(store_service)) = (path_service, &refs.store_service)
        && path_service != store_service
    {
        return None;
    }
    object
        .get("settingsId")
        .or_else(|| object.get("instanceId"))
        .and_then(Value::as_str)
        .and_then(|settings_id| refs.old_index_by_settings_id.get(settings_id).copied())
        .or_else(|| {
            object
                .get("instanceIndex")
                .and_then(settings_reference_index)
                .and_then(|index| refs.new_index_by_old.contains_key(&index).then_some(index))
        })
        .or_else(|| {
            object
                .get("debugId")
                .and_then(Value::as_str)
                .and_then(|debug_id| refs.old_index_by_debug_id.get(debug_id).copied())
        })
        .or_else(|| {
            let segments = object
                .get("pathSegments")
                .and_then(path_segments_from_value)?;
            if let Some(ordinals) = object
                .get("pathOrdinals")
                .and_then(path_ordinals_from_value)
            {
                return refs
                    .old_index_by_path_parts_key
                    .get(&instance_path_parts_key(&segments, &ordinals))
                    .copied();
            }
            refs.old_index_by_path_key
                .get(&instance_path_key(&segments))
                .copied()
                .flatten()
        })
}

pub(crate) fn strict_ref_old_index(
    object: &Map<String, Value>,
    refs: &BytecodeCloneRefMap,
) -> Result<Option<usize>> {
    let mut resolved = None;
    let mut accept = |selector: &str, candidate: Option<usize>| -> Result<()> {
        let candidate =
            candidate.with_context(|| format!("Ref {selector} does not identify an instance"))?;
        if let Some(existing) = resolved
            && existing != candidate
        {
            bail!("Ref selectors disagree at {selector}");
        }
        resolved = Some(candidate);
        Ok(())
    };

    if let Some(value) = object.get("instanceIndex") {
        accept(
            "instanceIndex",
            settings_reference_index(value)
                .filter(|index| refs.new_index_by_old.contains_key(index)),
        )?;
    }
    for selector in ["settingsId", "instanceId", "referent", "ref"] {
        if let Some(value) = object.get(selector) {
            let id = value
                .as_str()
                .with_context(|| format!("Ref {selector} must be a string"))?;
            accept(selector, refs.old_index_by_settings_id.get(id).copied())?;
        }
    }
    if let Some(value) = object.get("debugId") {
        let debug_id = value.as_str().context("Ref debugId must be a string")?;
        accept("debugId", refs.old_index_by_debug_id.get(debug_id).copied())?;
    }
    if let Some((segments, ordinals)) = strict_reference_path(object)? {
        let candidate = if let Some(ordinals) = ordinals {
            refs.old_index_by_path_parts_key
                .get(&instance_path_parts_key(&segments, &ordinals))
                .copied()
        } else {
            refs.old_index_by_path_key
                .get(&instance_path_key(&segments))
                .copied()
                .flatten()
        };
        accept("pathSegments", candidate)?;
    }
    if object.contains_key("path") {
        bail!("Ref path is unsupported; use pathSegments and pathOrdinals");
    }
    Ok(resolved)
}

pub(crate) fn validate_settings_model_internal_references(
    document: &SettingsBytecode,
    owner: &str,
) -> Result<()> {
    fn visit(value: &Value, refs: &BytecodeCloneRefMap, owner: &str, location: &str) -> Result<()> {
        match value {
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    visit(item, refs, owner, &format!("{location}[{}]", index + 1))?;
                }
            }
            Value::Object(object) => {
                if object.get("_type").and_then(Value::as_str) == Some("Ref") {
                    strict_ref_old_index(object, refs).with_context(|| {
                        format!(
                            "Model owner {owner} has an external or invalid reference at {location}"
                        )
                    })?;
                    return Ok(());
                }
                if let Some(reference) = object.get("Ref").and_then(Value::as_object) {
                    strict_ref_old_index(reference, refs).with_context(|| {
                        format!(
                            "Model owner {owner} has an external or invalid reference at {location}.Ref"
                        )
                    })?;
                }
                for (key, nested) in object {
                    if key == "Ref" {
                        continue;
                    }
                    visit(nested, refs, owner, &format!("{location}.{key}"))?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    let service = document
        .instances
        .iter()
        .find(|instance| instance.parent_index.is_none())
        .map_or("", |instance| instance.name.as_str());
    let (path_segments, path_ordinals) = build_editor_instance_path_parts(document, service);
    let indexes = (0..document.instances.len()).collect::<Vec<_>>();
    let identity = indexes
        .iter()
        .copied()
        .map(|index| (index, index))
        .collect::<HashMap<_, _>>();
    let refs = build_clone_ref_map(
        document,
        CloneRefMapInput {
            source_subtree: &indexes,
            old_to_new_index: &identity,
            path_before: &path_at(&path_segments, &path_ordinals),
        },
    );
    for instance in &document.instances {
        for (name, value) in &instance.properties {
            visit(
                value,
                &refs,
                owner,
                &format!(
                    "{} ({}) property {name}",
                    instance.name, instance.class_name
                ),
            )?;
        }
        for (name, value) in &instance.attributes {
            visit(
                value,
                &refs,
                owner,
                &format!(
                    "{} ({}) attribute {name}",
                    instance.name, instance.class_name
                ),
            )?;
        }
    }
    Ok(())
}

pub(crate) fn path_segments_from_value(value: &Value) -> Option<Vec<String>> {
    value.as_array().map(|items| {
        items
            .iter()
            .filter_map(|item| item.as_str().map(ToString::to_string))
            .collect::<Vec<_>>()
    })
}

pub(crate) fn instance_path_key(path_segments: &[String]) -> String {
    path_segments.join("\0")
}

pub(crate) fn instance_path_parts_key(path_segments: &[String], path_ordinals: &[usize]) -> String {
    let mut key = instance_path_key(path_segments);
    key.push('\u{1}');
    for ordinal in path_ordinals {
        key.push_str(&ordinal.to_string());
        key.push('\0');
    }
    key
}

pub(crate) fn insert_unique_rbx_path(
    paths: &mut HashMap<String, Option<RbxRef>>,
    key: String,
    referent: RbxRef,
) {
    match paths.entry(key) {
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert(Some(referent));
        }
        std::collections::hash_map::Entry::Occupied(mut entry) => {
            if entry.get().is_some_and(|existing| existing != referent) {
                entry.insert(None);
            }
        }
    }
}

pub(crate) fn path_ordinals_from_value(value: &Value) -> Option<Vec<usize>> {
    value
        .as_array()?
        .iter()
        .map(|item| {
            item.as_u64()
                .filter(|ordinal| *ordinal > 0)
                .and_then(|ordinal| usize::try_from(ordinal).ok())
        })
        .collect()
}

/// Removes `start` and the folders above it, up to `service_dir`, that hold
/// no file at any depth.
pub(crate) fn prune_empty_source_dirs(service_dir: &Path, start: &Path) -> Result<()> {
    let mut current = start.to_path_buf();
    while current != service_dir && current.starts_with(service_dir) {
        let holds_file = current.exists()
            && WalkDir::new(&current)
                .into_iter()
                .any(|entry| entry.map_or(true, |entry| !entry.file_type().is_dir()));
        if holds_file {
            break;
        }
        match fs::remove_dir_all(&current) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Failed to remove empty {}", current.display()));
            }
        }
        let Some(parent) = current.parent() else {
            break;
        };
        current = parent.to_path_buf();
    }
    Ok(())
}

pub(crate) fn prune_removed_source_dirs(root: &Path, removals: &[PathBuf]) {
    let mut directories = removals
        .iter()
        .filter_map(|path| path.parent().filter(|path| path.starts_with(root)))
        .collect::<Vec<_>>();
    directories.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    directories.dedup();
    for directory in directories {
        let _ = prune_empty_source_dirs(root, directory);
    }
}

pub(crate) fn plan_editor_source_file_removals(
    service_dir: &Path,
    source_paths_by_index: &[Option<PathBuf>],
    removed_indexes: &[usize],
) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for index in removed_indexes {
        let Some(Some(source_path)) = source_paths_by_index.get(*index) else {
            continue;
        };
        ensure_existing_ancestor_inside(service_dir, source_path, "removed source file")?;
        if fs::symlink_metadata(source_path).is_ok() && !source_path.is_dir() {
            paths.push(source_path.clone());
        }
    }
    paths.sort_by_key(|path| exact_path_key(path));
    paths.dedup_by(|left, right| exact_path_key(left) == exact_path_key(right));
    Ok(paths)
}

pub(crate) fn bytecode_remove_instance(mut args: BytecodeRemoveInstanceArgs) -> Result<()> {
    let words = args.selector.target.take().into_iter();
    let words = words.chain(std::mem::take(&mut args.more_targets));
    let more_targets = place_store_words(&mut args.input, None, words, true)?;
    if args.where_query.is_none()
        && !args.no_recursive
        && let Some(result) = super::add_batch::run_across_services(
            args.input.service_or_file.as_deref(),
            &more_targets,
            |path| json!({ "op": "remove", "path": path }),
            (args.push, args.override_packages),
        )?
    {
        return print_json_output(&result, args.pretty);
    }
    let (settings_file, service_hint) = resolve_bytecode_cli_settings_file(
        args.input.settings_file.as_deref(),
        args.input.service_or_file.as_deref(),
        None,
    )?;
    let store_files = super::project_store_files(&settings_file)?;
    let locks = lock_existing_service_stores(store_files.iter().map(PathBuf::as_path))?;
    let (mut document, mut stored) =
        super::read_store_for_structure(&settings_file, ScriptFiles::TakenIn)?;
    let keeping = crate::app::profile::span("removal before kept");
    let before_document = document.copied();
    drop(keeping);
    let service = bytecode_service_name(&document, &settings_file, &service_hint);
    let source_paths_by_index = build_editor_source_paths_by_index(
        &document,
        &service,
        &crate::project::storage::source_directory(&settings_file),
    );
    let mut targets = more_targets
        .iter()
        .map(|target| Target::id(target))
        .collect::<Vec<_>>();
    let selected = Target::of(&args.selector)?;
    if selected.is_given() && !targets.is_empty() {
        bail!("Give the targets after the service or one with an option, not both");
    }
    if targets.is_empty() {
        targets.push(selected);
    }
    let mut refusals = Refusals::default();
    let indices = if let Some(query) = args.where_query.as_deref() {
        let [scope] = &targets[..] else {
            bail!("--where removes what matches under one target; give one");
        };
        let scope = scope.find_or_service(&document, &settings_file)?;
        // A query compares values, which this read of the store lacks.
        let (mut whole, rows) = super::read_whole_store(&settings_file)?;
        super::where_matches(&mut whole, rows, &service, scope, query)?
    } else {
        let mut indices = Vec::new();
        for target in &targets {
            match target.find(&document, &settings_file) {
                Ok(index) if indices.contains(&index) => {}
                Ok(index) => indices.push(index),
                Err(error) => refusals.add(indices.len(), "", &error),
            }
        }
        indices
    };
    let links = super::store_link_enforcement(&settings_file, args.override_packages)?;
    let children_by_parent = settings_children_by_parent(&document);
    let in_studio = super::instance_paths(&before_document, &settings_file, &indices);
    for (index, path) in indices.iter().zip(&in_studio) {
        let mut subtree = Vec::new();
        collect_settings_subtree_preorder(&children_by_parent, *index, &mut subtree);
        let check = || {
            super::check_link_path(&links, path, true)?;
            super::target::reject_mapped_root(&document, &settings_file, *index)?;
            reject_package_link_subtree_mutation(&document, &subtree, "removed")?;
            if is_protected_engine_container(&document, *index) {
                bail!("{} cannot be removed", document.instances[*index].name);
            }
            Ok(())
        };
        if let Err(error) = check() {
            refusals.add(*index, "", &error);
        }
    }
    refusals.check()?;
    let removed_instance_paths = (in_studio.iter())
        .map(|path| path.path_segments.clone())
        .collect::<Vec<_>>();
    let referring = super::references::read_for_removal(
        &settings_file,
        (&mut document, &mut stored),
        &removed_instance_paths,
        store_files.iter().filter(|path| **path != settings_file),
    )?;
    let mut cleared = super::assign::Edits::new(args.push);
    if args.push {
        let mut gone = Vec::new();
        for index in &indices {
            match args.no_recursive {
                true => gone.push(*index),
                false => {
                    collect_settings_subtree_preorder(&children_by_parent, *index, &mut gone);
                }
            }
        }
        let gone = gone.into_iter().collect::<HashSet<_>>();
        let holders =
            (0..document.instances.len()).filter(|row| stored.holds(*row) && !gone.contains(row));
        for (id, name) in super::references::values_naming(&document, holders, &gone) {
            cleared.note(&id, [name]);
        }
    }
    let removing = crate::app::profile::span("instances removed in memory");
    let removed =
        instance_api::remove_instances_at_indices(&mut document, &indices, !args.no_recursive)?;
    drop(removing);
    if args.no_recursive {
        instance_api::order_reparented_instances_last(&mut document, &before_document);
    }
    let kept_moves = (args.no_recursive && args.push)
        .then(|| kept_instance_moves(&before_document, &document, &settings_file));
    let removed_paths = removed
        .iter()
        .filter_map(|index| source_paths_by_index.get(*index).and_then(Option::as_ref))
        .filter(|path| path.is_file())
        .cloned()
        .collect::<Vec<_>>();
    let service_directory = crate::project::storage::source_directory(&settings_file);
    let service_dir = service_directory.as_path();
    let mut writes = BTreeMap::new();
    let mut removals = Vec::new();
    let (mut cleared, after) = clear_references_to_removed(
        cleared,
        (&settings_file, &stored),
        &before_document,
        document,
        referring,
        &mut writes,
    )?;
    document = after;
    collect_source_path_updates(
        &SourcePathsBefore::of_edit(
            (&before_document, &document),
            service_dir,
            &source_paths_by_index,
        )?,
        &document,
        &service,
        service_dir,
        &mut writes,
        &mut removals,
    )?;
    removals.extend(removed_paths);
    let written = exact_keys(writes.keys());
    removals.retain(|path| !written.contains(&exact_path_key(path)));
    removals.sort_by_key(|path| exact_path_key(path));
    removals.dedup_by(|left, right| exact_path_key(left) == exact_path_key(right));
    let removed_source_paths = removals.clone();
    let removed_settings_file = document.instances.is_empty();
    if removed_settings_file {
        removals.push(settings_file.clone());
    }
    let folders = FolderSpellings::respell(&writes, &removals, &[]);
    let changed_paths = folders.changed_paths(&writes, &removals);
    folders.apply(&writes, &removals)?;
    locks.release();
    let mut own = cleared.iter_mut();
    if let Some(own) = own.find(|store| store.settings_file == settings_file) {
        own.document = std::mem::take(&mut document);
    }
    let read = (document, before_document, stored);
    rayon::spawn(move || drop((read, source_paths_by_index, children_by_parent)));
    let removed_source_paths_json = removed_source_paths
        .iter()
        .map(|path| folders.spelled(path, false).to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    if removed_settings_file && let Some(source_root) = service_dir.parent() {
        prune_empty_source_dirs(source_root, service_dir)?;
    }
    let most = args.where_query.as_ref().map_or(LISTED, |_| EXAMPLES);
    let (listed, left_out) = listed_paths(&in_studio, most, unshared);
    let mut result = json!({
        "ok": true,
        "settingsFile": settings_file,
        "storeRemoved": removed_settings_file,
        "removed": listed,
        "removedInstances": removed.len(),
        "removedSourcePaths": removed_source_paths_json,
        "changedPaths": changed_paths,
    });
    if let Some(query) = args.where_query.as_deref() {
        result["where"] = json!(query);
        result["matched"] = json!(in_studio.len());
    }
    if left_out > 0 {
        result["truncated"] = json!(true);
        result["leftOut"] = json!(left_out);
    }
    if args.push {
        let later = cleared.iter().map(|store| store.settings_file.as_path());
        let edit = SentEdit::of(&settings_file, &later.collect::<Vec<_>>());
        let chunk = destroy_luau(&in_studio, kept_moves.as_deref());
        let studio = change_in_studio(chunk, Some(&settings_file), edit)
            .context("The store was updated but Studio could not remove the instances; push the store with `rbx ps`")?;
        let destroyed = studio.get("destroyed").and_then(Value::as_u64).unwrap_or(0);
        let missing = studio
            .get("missing")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty);
        let is_open = studio["pushed"] != false;
        let merged = studio["ok"].as_bool();
        result["studio"] = studio;
        let verified = if let Some(taken) = merged {
            result["ok"] = json!(taken);
            taken
        } else {
            let sent =
                !is_open || super::add_batch::push_stores(&cleared, &mut Vec::new(), &mut result)?;
            destroyed as usize == in_studio.len() && missing && sent
        };
        result["verified"] = json!(verified);
    }
    crate::app::output::drop_empty(&mut result, &["removedSourcePaths"]);
    note_requires(&mut result, &[], args.push)?;
    print_json_result(&result, args.pretty)
}

/// After instances were removed from the store at `settings_file`, clears the
/// references the project's other stores hold to them and renumbers those to
/// same-named siblings whose ordinal the removal shifted. `before` and
/// `after` are the store's document around the removal; `after` is returned
/// with its own references brought up to date. A reference carries its
/// target's path, so only the stores that hold every name of a removed path
/// are read (`read_for_removal` gives them as `referring`), and those that
/// change are added to `writes`. Also returns the values it cleared and those
/// `cleared` in the store itself, as a push sends them.
fn clear_references_to_removed(
    cleared: super::assign::Edits,
    (settings_file, own_stored): (&Path, &RetainedPropertyColumns),
    before: &SettingsBytecode,
    after: SettingsBytecode,
    referring: BTreeMap<String, super::references::ReferringStore>,
    writes: &mut BTreeMap<PathBuf, Vec<u8>>,
) -> Result<(Vec<super::add_batch::StorePush>, SettingsBytecode)> {
    let own_service = crate::project::storage::store_key(settings_file)
        .context("Service settings path has no service name")?;
    let mut cleared = BTreeMap::from([(own_service.clone(), cleared)]);
    let mut stores = BTreeMap::new();
    let mut documents = BTreeMap::new();
    for (service, store) in referring {
        documents.insert(service.clone(), store.document);
        stores.insert(service, (store.file, store.stored));
    }
    documents.insert(own_service.clone(), after);
    if !stores.is_empty() {
        let followed = super::references::follow_edits_of_steps(
            &BTreeMap::from([(own_service.clone(), before)]),
            &BTreeMap::new(),
            &mut documents,
            &super::references::PlacedStores::beside(settings_file),
        );
        for service in followed.changed {
            if let Some((file, stored)) = stores.get(&service) {
                writes.insert(file.clone(), stored.encode(&documents[&service])?);
            }
        }
        for (service, values) in followed.cleared {
            let instances = &documents[&service].instances;
            let edits = (cleared.entry(service)).or_insert_with(|| super::assign::Edits::new(true));
            for (row, name) in values {
                edits.note(&instances[row].settings_id, [name]);
            }
        }
    }
    let mut after = documents
        .remove(&own_service)
        .context("The edited store left the reference update")?;
    if !after.instances.is_empty() {
        let (written, cut) = own_stored.encode_cutting(&after)?;
        writes.insert(settings_file.to_path_buf(), written);
        (cleared.entry(own_service).or_default()).note_cut(&mut after, cut);
    }
    let cleared = cleared.into_iter().map(|(service, edits)| {
        let file = stores.get(&service).map(|(file, _)| file.as_path());
        super::add_batch::StorePush {
            settings_file: file.unwrap_or(settings_file).to_path_buf(),
            document: documents.remove(&service).unwrap_or_default(),
            service: service.replace('/', "."),
            settings_ids: Vec::new(),
            edited: edits.split().0,
            late: Vec::new(),
        }
    });
    let cleared = cleared.filter(|push| !push.edited.is_empty()).collect();
    Ok((cleared, after))
}

/// The Edit window chunk that destroys the instances at `paths`. Every path
/// is found before the first removal: a removal shifts the ordinals of the
/// same-named siblings after it. `kept` is given for a removal without
/// descendants: each kept instance with the parent it moves up to, in the
/// order the store appends them, so the place ends with the store's sibling
/// order; a child the store does not hold moves to its parent's parent.
pub(crate) fn destroy_luau(
    paths: &[EditorInstancePath],
    kept: Option<&[(EditorInstancePath, EditorInstancePath)]>,
) -> StudioChunk {
    let keep = match kept {
        Some(_) => "for _, child in inst:GetChildren() do ownEdit.move(child, inst.Parent) end ",
        None => "",
    };
    let code = format!(
        "{LUAU_AT}local targets, kept = ... local found = {{}} for i, target in targets do found[i] = at(target) end for _, move in kept do move[1], move[2] = at(move[1]), at(move[2], false, true) end if #lost > 0 then return {{ lost = lost }} end for _, move in kept do if move[1] and move[2] then ownEdit.move(move[1], move[2]) end end local destroyed, missing = 0, {{}} for i, target in targets do local inst = found[i] if inst then {keep}ownEdit.destroy(inst) destroyed += 1 else table.insert(missing, label(target)) end end return {{ destroyed = destroyed, missing = missing }}"
    );
    let targets = paths.iter().map(given_target).collect::<Vec<_>>();
    let moves = kept.unwrap_or_default().iter();
    let moves = moves.map(|(child, parent)| [child, parent].map(given_target));
    StudioChunk {
        code,
        given: json!([targets, moves.collect::<Vec<_>>()]),
        placed: Standing::AsFound,
        read_back: None,
    }
}

/// The instances a removal without descendants moved up, each with its new
/// parent, as paths of `before` in the order `before` holds them.
pub(crate) fn kept_instance_moves(
    before: &SettingsBytecode,
    after: &SettingsBytecode,
    settings_file: &Path,
) -> Vec<(EditorInstancePath, EditorInstancePath)> {
    let parent_id = |document: &SettingsBytecode, index: usize| {
        let parent = document.instances[index].parent_index?;
        Some(document.instances.get(parent)?.settings_id.clone())
    };
    let before_by_id = before
        .instances
        .iter()
        .enumerate()
        .map(|(index, instance)| (instance.settings_id.as_str(), index))
        .collect::<HashMap<_, _>>();
    let mut moves = Vec::new();
    for (now, instance) in after.instances.iter().enumerate() {
        let Some(&index) = before_by_id.get(instance.settings_id.as_str()) else {
            continue;
        };
        let parent = parent_id(after, now);
        if parent != parent_id(before, index)
            && let Some(&parent) = parent.as_deref().and_then(|id| before_by_id.get(id))
        {
            moves.push((index, parent));
        }
    }
    moves.sort_unstable();
    let indices = moves
        .iter()
        .flat_map(|&(index, parent)| [index, parent])
        .collect::<Vec<_>>();
    let paths = studio_paths(before, settings_file, &indices);
    moves
        .into_iter()
        .filter_map(|(index, parent)| {
            Some((paths.get(&index)?.clone(), paths.get(&parent)?.clone()))
        })
        .collect()
}

/// Has Studio take `edit`, which `chunk` does there, in the place of the
/// project of `store` or of the working directory. The answer has `ok` where a
/// merge took all of the edit, or refused it. Studio's undo keeps out of it, as of every
/// push: it would take back one part of a command. So would a short limit of
/// its time.
pub(crate) fn change_in_studio(
    chunk: StudioChunk,
    store: Option<&Path>,
    edit: Option<SentEdit>,
) -> Result<Value> {
    let project = store.and_then(crate::project::storage::project_of);
    let project = project.map(|(root, ..)| root);
    let answer = unless_closed(
        crate::daemon::daemon_control_request(
            crate::automation::op::LUAU,
            project.as_deref(),
            json!({ "code": chunk.code, "given": chunk.given, "readBack": chunk.read_back, "edit": true, "changesPlace": true, "timeout": super::add_batch::LONGEST_PUSH_SECONDS, "sentEdit": edit, "bridgeWaitSeconds": 8.0, "bridgePorts": "8781,8782" }),
            false,
        )
        .map(|result| result["results"][0].clone()),
    )?;
    if answer[crate::automation::runtime::TAKEN_BY_A_MERGE] != true {
        return Ok(answer);
    }
    let project = project.as_deref().map_or_else(
        crate::cli::ProjectSourceArgs::current,
        crate::cli::ProjectSourceArgs::at,
    );
    let mut push = crate::cli::PushEditorChangesArgs::new(
        project,
        crate::cli::BridgeConnectionArgs::default_connection(),
    );
    push.sent_edit = edit.map(SentEdit::merging);
    push.yes = true;
    let mut answer = unless_closed(crate::editor::sync::push_editor_changes_result(push))?;
    if answer["ok"] == true {
        answer["missing"] = json!([]);
    }
    Ok(answer)
}

pub(crate) fn bytecode_desync_package_link(mut args: BytecodeDesyncPackageLinkArgs) -> Result<()> {
    place_store_target(
        &mut args.input,
        Some(args.service.as_str()),
        &mut args.selector.target,
    )?;
    let explicit_service = (!args.service.trim().is_empty()).then_some(args.service.as_str());
    let (settings_file, service_hint) = resolve_bytecode_cli_settings_file(
        args.input.settings_file.as_deref(),
        args.input.service_or_file.as_deref(),
        explicit_service,
    )?;
    let _lock = lock_existing_service_stores([settings_file.as_path()])?;
    let mut document = super::read_decoded_store(&settings_file)?;
    let service = bytecode_service_name(&document, &settings_file, &service_hint);
    let service_directory = crate::project::storage::source_directory(&settings_file);
    let service_dir = service_directory.as_path();
    let sources_before = SourcePathsBefore::capture(
        &document,
        &build_editor_source_paths_by_index(&document, &service, service_dir),
    );
    let target_index = Target::of(&args.selector)?.find(&document, &settings_file)?;
    let path_segments_by_index = build_editor_instance_paths(&document, &service)
        .into_iter()
        .map(|path| path.map(|path| path.path_segments))
        .collect::<Vec<_>>();
    let children_by_parent = settings_children_by_parent(&document);
    let package_link_indices =
        package_link_indices_for_desync(&document, &children_by_parent, target_index)?;
    let removed_package_links = package_link_indices
        .iter()
        .map(|index| {
            let instance = &document.instances[*index];
            json!({
                "index": *index,
                "settingsId": instance.settings_id.clone(),
                "name": instance.name.clone(),
                "className": instance.class_name.clone(),
                "pathSegments": path_segments_by_index.get(*index).and_then(std::clone::Clone::clone),
            })
        })
        .collect::<Vec<_>>();
    let target_path = path_segments_by_index
        .get(target_index)
        .and_then(std::clone::Clone::clone);
    let removed =
        instance_api::remove_instances_at_indices(&mut document, &package_link_indices, true)?;
    let mut writes = BTreeMap::new();
    let mut removals = Vec::new();
    collect_source_path_updates(
        &sources_before,
        &document,
        &service,
        service_dir,
        &mut writes,
        &mut removals,
    )?;
    writes.insert(settings_file.clone(), encode_settings_bytecode(&document)?);
    let folders = FolderSpellings::respell(&writes, &removals, &[]);
    let changed_paths = folders.changed_paths(&writes, &removals);
    folders.apply(&writes, &removals)?;
    print_json_output(
        &json!({
            "ok": true,
            "settingsFile": settings_file,
            "service": service,
            "targetIndex": target_index,
            "targetPathSegments": target_path,
            "removedIndexes": removed,
            "removedPackageLinks": removed_package_links,
            "changedPaths": changed_paths,
        }),
        args.pretty,
    )
}

fn package_link_indices_for_desync(
    document: &SettingsBytecode,
    children_by_parent: &[Vec<usize>],
    target_index: usize,
) -> Result<Vec<usize>> {
    let target = document
        .instances
        .get(target_index)
        .ok_or_else(|| anyhow::anyhow!("Invalid target index {target_index}"))?;
    if target.class_name == "PackageLink" {
        return Ok(vec![target_index]);
    }
    let links = children_by_parent
        .get(target_index)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .copied()
        .filter(|index| {
            document
                .instances
                .get(*index)
                .is_some_and(|instance| instance.class_name == "PackageLink")
        })
        .collect::<Vec<_>>();
    if links.is_empty() {
        bail!(
            "{} has no direct PackageLink child",
            path_segments_for_error(document, target_index)
        );
    }
    Ok(links)
}

pub(crate) fn has_direct_package_link_child(
    document: &SettingsBytecode,
    children_by_parent: &[Vec<usize>],
    target_index: usize,
) -> bool {
    children_by_parent
        .get(target_index)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .any(|index| {
            document
                .instances
                .get(*index)
                .is_some_and(|instance| instance.class_name == "PackageLink")
        })
}

fn path_segments_for_error(document: &SettingsBytecode, index: usize) -> String {
    let Some(instance) = document.instances.get(index) else {
        return format!("#{index}");
    };
    let mut names = vec![instance.name.clone()];
    let mut current = instance.parent_index;
    while let Some(parent_index) = current {
        let Some(parent) = document.instances.get(parent_index) else {
            break;
        };
        names.push(parent.name.clone());
        current = parent.parent_index;
    }
    names.reverse();
    names.join(".")
}

#[cfg(test)]
mod read_back_tests {
    use super::*;

    fn stored() -> SettingsBytecodeInstance {
        let mut instance =
            SettingsBytecodeInstance::new("id".into(), "Pad".into(), "Part".into(), None);
        instance.properties.insert("Anchored".into(), json!(true));
        instance
            .properties
            .insert("Transparency".into(), json!(0.5));
        instance.properties.insert(
            "Color".into(),
            json!({"_type": "Color3", "r": 0.2, "g": 1.0, "b": 0.3}),
        );
        instance.properties.insert(
            "Material".into(),
            json!({"_type": "EnumItem", "enumType": "Material", "name": "Neon"}),
        );
        instance.properties.insert(
            "CFrame".into(),
            json!({"_type": "CFrame", "components": [30.0, 0.5, 0.0, 1, 0, 0, 0, 1, 0, 0, 0, 1]}),
        );
        (instance.properties).insert("Tags".into(), json!(["Shop", "Sale"]));
        instance.attributes.insert("MaxSpeed".into(), json!(16));
        instance
    }

    fn row(material: &str, transparency: f64) -> Value {
        json!({
            "path": "Workspace.Lobby.Pad",
            "class": "Part",
            "Anchored": true,
            "Transparency": transparency,
            "Color": {"_type": "Color3", "r": 0.2, "g": 1, "b": 77.0 / 255.0},
            "Material": {"_type": "EnumItem", "value": format!("Enum.Material.{material}")},
            "CFrame": {"_type": "CFrame", "position": [30, 0.5, 0]},
            "Tags": ["Sale", "Shop"],
            "@MaxSpeed": 16,
        })
    }

    #[test]
    fn a_read_back_verifies_the_pushed_values_and_names_a_value_studio_did_not_take() {
        let path = ["Workspace", "Lobby", "Pad"].map(String::from);
        let read = |names: &[&str]| ReadBack {
            properties: names.iter().map(|name| (*name).to_string()).collect(),
            attributes: vec!["MaxSpeed".to_string()],
            places: HashMap::new(),
        };
        let all = read(&["Anchored", "Transparency", "Color", "Material", "Tags"]);
        let stored = stored();
        let verifies = |row: &Value, read: &ReadBack| {
            read_back_verifies(row, (&path, [true; 2]), &stored, read)
        };
        assert_eq!(verifies(&row("Neon", 0.5), &all), Some(true));
        assert_eq!(
            verifies(&row("Plastic", 0.5), &all),
            Some(false),
            "an enum Studio kept at its old value is a mismatch"
        );
        assert_eq!(verifies(&row("Neon", 0.0), &all), Some(false));
        assert_eq!(
            verifies(&row("Neon", 0.5), &read(&["CFrame"])),
            None,
            "a live shape that does not line up with the stored one is not judged"
        );
        assert_eq!(
            verifies(&row("Neon", 0.5), &read(&["Parent"])),
            Some(true),
            "a property the store does not hold is not compared"
        );
        let missing = json!({"missing": true, "path": "Workspace.Lobby.Pad"});
        assert_eq!(verifies(&missing, &all), Some(false));
        let moved = json!({"path": "Workspace.Props.Pad", "class": "Part"});
        assert_eq!(verifies(&moved, &ReadBack::default()), None);

        // A place of a part, which its store holds as a CFrame, and one a
        // Model was given.
        let vector = |[x, y, z]: [f64; 3]| json!({"_type": "Vector3", "x": x, "y": y, "z": z});
        for (class, name, given, live, agrees) in [
            ("Part", "Position", None, [30.0, 0.5, 0.0], true),
            ("Part", "Position", None, [31.0, 0.5, 0.0], false),
            (
                "Model",
                "Position",
                Some(json!([7, 8, 9])),
                [7.0, 8.0, 9.0],
                true,
            ),
            (
                "Model",
                "Position",
                Some(json!([7, 8, 9])),
                [7.0, 8.0, 0.0],
                false,
            ),
            (
                "Model",
                "Orientation",
                Some(json!([0, 180, 0])),
                [0.0, -180.0, 0.0],
                true,
            ),
            (
                "Model",
                "Orientation",
                Some(json!([0, 90, 0])),
                [0.0, -90.0, 0.0],
                false,
            ),
        ] {
            let mut held = stored.clone();
            held.class_name = class.to_string();
            if class == "Model" {
                held.properties.clear();
            }
            let read = ReadBack {
                properties: vec![name.to_string()],
                places: given
                    .map(|given| cframe_with_part(None, name, &given).unwrap())
                    .map(|pivot| (held.settings_id.clone(), pivot))
                    .into_iter()
                    .collect(),
                ..ReadBack::default()
            };
            let mut row = json!({"path": "Workspace.Lobby.Pad", "class": class});
            row[name] = vector(live);
            let verified = read_back_verifies(&row, (&path, [true; 2]), &held, &read);
            assert_eq!(verified, Some(agrees), "{class}.{name} {live:?}");
        }
    }
    #[test]
    fn a_live_value_agrees_within_what_a_float_keeps() {
        for (stored, live, agrees) in [
            (json!(1.0), json!(1.0005), Some(true)),
            (json!(1.0), json!(1.01), Some(false)),
            (json!(50000.0), json!(50004.0), Some(true)),
            (json!([1, 2]), json!([1, 2]), Some(true)),
            (json!([1, 2]), json!([1, 2, 3]), Some(false)),
            (
                json!({"_type": "A", "enumType": "B", "x": 1}),
                json!({"_type": "A", "x": 1}),
                Some(true),
            ),
            (
                json!({"_type": "A", "x": 1}),
                json!({"_type": "A", "x": 2}),
                Some(false),
            ),
            (json!({"x": 1}), json!({"y": 1}), None),
        ] {
            assert_eq!(live_value_agrees(&stored, &live), agrees, "{stored} {live}");
        }
    }

    #[test]
    fn an_orientation_is_read_back_as_it_was_given() {
        for given in [[30.0, 40.0, 50.0], [-20.0, 170.0, -95.0], [90.0, 35.0, 0.0]] {
            let read = orientation_from_rotation_rows(rotation_rows(given, [1, 0, 2]));
            let apart = read
                .iter()
                .zip(given)
                .map(|(read, given)| (read - given).abs());
            assert!(
                apart.into_iter().all(|apart| apart < 1e-3),
                "{given:?} {read:?}"
            );
        }
    }
}

#[cfg(test)]
mod add_instance_tests {
    use std::path::PathBuf;

    use super::*;
    use crate::cli::{BytecodeAddInstanceArgs, BytecodeFileArgs, BytecodeParentArgs};

    #[test]
    fn non_creatable_classes_are_refused_before_a_store_is_touched() {
        for class_name in ["Player", "Terrain", "Workspace", "Players"] {
            let error = ensure_creatable_class(class_name).unwrap_err().to_string();
            assert!(error.contains("cannot be created"), "{class_name}: {error}");
        }
        for (class_name, nearest) in [("part", "nearest: Part"), ("Prat", "Part"), ("Xyzzy", "")] {
            let error = ensure_creatable_class(class_name).unwrap_err().to_string();
            let told = error.strip_prefix(&format!("Roblox has no class {class_name}"));
            assert!(told.is_some_and(|told| told.contains(nearest)), "{error}");
        }
        for class_name in ["Folder", "Part", "Script"] {
            ensure_creatable_class(class_name).unwrap();
        }
    }

    fn add(root: &Path, name: &str, properties: Vec<String>) -> Result<Value> {
        crate::app::output::capture_json_output(|| {
            bytecode_add_instance(BytecodeAddInstanceArgs {
                input: BytecodeFileArgs {
                    service_or_file: None,
                    settings_file: Some(root.join("instances").join("ServerScriptService.renium")),
                },
                service_hint: Some("ServerScriptService".into()),
                name: Some(name.into()),
                class_name: Some("ModuleScript".into()),
                settings_id: None,
                batch: None,
                push: false,
                parent: BytecodeParentArgs {
                    no_parent: true,
                    ..BytecodeParentArgs::default()
                },
                properties,
                attributes: Vec::new(),
                override_packages: false,
                pretty: false,
            })
        })
    }

    #[test]
    fn adding_a_script_adopts_an_existing_source_file() {
        let root = crate::system::files::create_unique_directory(
            &std::env::temp_dir(),
            "renium-ba-adopt-",
        )
        .unwrap();
        let service_dir = crate::project::storage::source_directory(
            &root.join("instances").join("ServerScriptService.renium"),
        );
        fs::create_dir_all(&service_dir).unwrap();
        let file = service_dir.join("RaceRounds.luau");
        fs::write(&file, "return { rounds = 3 }\n").unwrap();
        let result = add(&root, "RaceRounds", Vec::new()).unwrap();
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "return { rounds = 3 }\n"
        );
        assert!(
            result["adoptedSource"]
                .as_str()
                .is_some_and(|path| path.ends_with("RaceRounds.luau")),
            "{result}"
        );
        let other = service_dir.join("Other.luau");
        fs::write(&other, "return 9").unwrap();
        let refused = add(&root, "Other", vec!["Source=\"return 1\"".into()]);
        assert!(refused.is_err() || refused.unwrap()["ok"] == false);
        assert_eq!(fs::read_to_string(&other).unwrap(), "return 9");
        let created = add(&root, "Fresh", vec!["Source=\"return 2\"".into()]).unwrap();
        assert_eq!(created["ok"], true, "{created}");
        assert_eq!(
            fs::read_to_string(service_dir.join("Fresh.luau")).unwrap(),
            "return 2"
        );
        let _ = fs::remove_dir_all(&root);
        let _ = PathBuf::new();
    }
}
