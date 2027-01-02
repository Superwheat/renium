//! Keeps Renium's classes, properties, methods and enums as new as Studio's.
//! A release brings the list of its day. Once Roblox publishes a newer Studio,
//! what that one added is taken from the list Roblox publishes with it and kept
//! in a file, which every Renium program reads beside its own list.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use rbx_reflection::ReflectionDatabase;
use rbx_reflection_database::{Additions, dump};
use serde::Deserialize;

use crate::system::files::atomic_write_file;
use crate::system::tools::download_within;

/// The events, methods and callbacks of each class, a class a line, written
/// with the list of classes by `tools/renew-classes.sh`.
const MEMBERS: &str = include_str!("members.txt");

const NEWEST_STUDIO: &str =
    "https://clientsettingscdn.roblox.com/v2/client-version/WindowsStudio64";
const LOOK_EVERY: Duration = Duration::from_secs(60 * 60);

/// What a member of a class is that is no property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemberKind {
    Event,
    Method,
    Callback,
    /// Only plugins may use it.
    OfPlugins,
    /// Only Roblox's own scripts may.
    OfRoblox,
}

const KINDS: [MemberKind; 5] = [
    MemberKind::Event,
    MemberKind::Method,
    MemberKind::Callback,
    MemberKind::OfPlugins,
    MemberKind::OfRoblox,
];

pub(crate) type Lists<'a> = HashMap<&'a str, &'a str>;

/// The lists of each class in such lines.
pub(crate) fn lists_of(members: &str) -> Lists<'_> {
    let lines = members.lines();
    lines.filter_map(|line| line.split_once('/')).collect()
}

fn found_in(lists: &Lists<'_>, class: &str, name: &str) -> Option<MemberKind> {
    let mut kinds = lists.get(class)?.split(':').zip(KINDS);
    let of = kinds.find(|(names, _)| names.split(' ').any(|held| held == name));
    of.map(|(_, kind)| kind)
}

/// What the member `name` is that `class` itself has.
pub(crate) fn member_kind(class: &str, name: &str) -> Option<MemberKind> {
    static LISTS: OnceLock<[Lists<'_>; 2]> = OnceLock::new();
    let lists = LISTS.get_or_init(|| {
        let newer = rbx_reflection_database::additions().map_or("", |newer| newer.members);
        [lists_of(MEMBERS), lists_of(newer)]
    });
    lists.iter().find_map(|lists| found_in(lists, class, name))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Studio {
    version: String,
    client_version_upload: String,
}

/// The number in the name changes with what the file holds.
fn kept_file() -> Result<PathBuf> {
    let folder = crate::app::update::user_data_dir()?.join("cache");
    Ok(folder.join("newer-classes-1.msgpack"))
}

/// Has the list of classes read what is newer from its file.
pub(crate) fn read_newer() {
    if let Ok(file) = kept_file() {
        rbx_reflection_database::add_from(file);
    }
}

/// The list after a look for a newer Studio, for a name that this one lacks.
/// None where that was done within the hour or brought nothing.
pub(crate) fn newer_list() -> Option<&'static ReflectionDatabase<'static>> {
    static LOOKED: OnceLock<bool> = OnceLock::new();
    let is_newer = *LOOKED.get_or_init(|| {
        let before = rbx_reflection_database::additions().map(|newer| newer.database.version);
        !cfg!(test)
            && renew(Duration::from_secs(5)).is_ok()
            && rbx_reflection_database::additions().map(|newer| newer.database.version) > before
    });
    is_newer
        .then(|| rbx_reflection_database::get().ok())
        .flatten()
}

/// Fetches what a newer Studio added, once an hour at most whichever program
/// of this computer asks, and has this one use what is there. Each of its two
/// downloads gets that long.
pub(crate) fn renew(limit: Duration) -> Result<()> {
    let known = rbx_reflection_database::get()?.version;
    let file = kept_file()?;
    if is_time_to_look(&file.with_extension("looked"))? {
        let studio = serde_json::from_slice::<Studio>(&download_within(NEWEST_STUDIO, limit)?)?;
        let version = version_of(&studio.version)?;
        if version > known && Some(version) > rbx_reflection_database::kept_version() {
            let list = format!(
                "https://setup.rbxcdn.com/{}-Full-API-Dump.json",
                studio.client_version_upload
            );
            atomic_write_file(&file, &newer(&download_within(&list, limit)?, version)?)?;
        }
    }
    if rbx_reflection_database::kept_version() > Some(known) {
        rbx_reflection_database::reload();
    }
    Ok(())
}

fn is_time_to_look(looked: &std::path::Path) -> Result<bool> {
    let at = fs::metadata(looked).and_then(|looked| looked.modified());
    let passed = at.map(|at| SystemTime::now().duration_since(at));
    if matches!(passed, Ok(Ok(passed)) if passed < LOOK_EVERY) {
        return Ok(false);
    }
    fs::create_dir_all(looked.parent().context("The cache has no folder")?)?;
    // Windows leaves the time of an empty file that is emptied again.
    fs::write(looked, "\n")?;
    Ok(true)
}

fn version_of(text: &str) -> Result<[u32; 4]> {
    let parts = text.split('.').map(str::parse);
    let parts = parts.collect::<Result<Vec<u32>, _>>()?;
    let parts = parts.try_into().ok();
    parts.with_context(|| format!("{text} is no version of Studio"))
}

/// What the list `published` of that version of Studio has and this program's
/// own lacks, as the file holds it.
fn newer(published: &[u8], version: [u32; 4]) -> Result<Vec<u8>> {
    let published = serde_json::from_slice::<dump::Dump>(published)?;
    let of_studio = dump::to_database(&published);
    let own = rbx_reflection_database::bundled();
    let mut database = rbx_reflection_database::additions_to(&own, of_studio);
    database.version = version;
    let members = newer_members(MEMBERS, &dump::members(&published));
    let members = &members;
    Ok(Additions { database, members }.to_bytes()?)
}

fn newer_members(known: &str, published: &str) -> String {
    let known = lists_of(known);
    let mut lines = String::new();
    for (class, lists) in published.lines().filter_map(|line| line.split_once('/')) {
        let lists = lists.split(':').map(|names| {
            let names = names.split(' ');
            let names = names.filter(|name| found_in(&known, class, name).is_none());
            names.collect::<Vec<_>>().join(" ")
        });
        let lists = lists.collect::<Vec<_>>().join(":");
        if !lists.trim_end_matches(':').is_empty() {
            let _ = writeln!(lines, "{class}/{}", lists.trim_end_matches(':'));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use rbx_reflection::ClassDescriptor;
    use rbx_reflection_database::{Additions, add, bundled};

    use super::{
        LOOK_EVERY, MemberKind, found_in, is_time_to_look, kept_file, lists_of, newer, read_newer,
    };
    use crate::settings::equivalence::capture_may_omit;

    /// A store written before a service had a setting does not say that it is
    /// off. Of any other class a value that is missing says so.
    #[test]
    fn a_store_from_before_lacks_what_a_newer_studio_added_to_a_service() {
        let test = "roblox::classes::tests::a_store_from_before_lacks_what_a_newer_studio_added_to_a_service";
        if !crate::tests::support::runs_for_a_new_user(test) {
            return;
        }
        let class = |name: &str, above: &str, member: &str| {
            format!(
                r#"{{"Name": "{name}", "Superclass": "{above}", "Members": [
                    {{"MemberType": "Property", "Name": "{member}",
                        "Security": {{"Read": "None", "Write": "None"}},
                        "Serialization": {{"CanSave": true, "CanLoad": true}},
                        "ValueType": {{"Category": "Primitive", "Name": "int"}}}}]}}"#
            )
        };
        let classes = [
            class("Lighting", "Instance", "Haze"),
            class("Part", "FormFactorPart", "Weight"),
        ];
        let published = format!(r#"{{"Classes": [{}], "Enums": []}}"#, classes.join(","));
        let file = kept_file().unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, newer(published.as_bytes(), [99, 0, 0, 1]).unwrap()).unwrap();
        read_newer();
        rbx_reflection_database::reload();
        assert!(capture_may_omit("Lighting", "Haze"));
        assert!(!capture_may_omit("Lighting", "Weight"));
        assert!(!capture_may_omit("Part", "Weight"));
    }

    #[test]
    fn one_look_in_an_hour_serves_every_program_of_this_computer() {
        let folder = crate::tests::support::temp_dir("newer-classes");
        let looked = folder.join("cache/newer.looked");
        let look = || is_time_to_look(&looked).unwrap();
        assert_eq!([look(), look()], [true, false]);
        let file = std::fs::File::options().write(true).open(&looked).unwrap();
        file.set_modified(std::time::SystemTime::now() - LOOK_EVERY)
            .unwrap();
        assert_eq!([look(), look()], [true, false]);
    }

    #[test]
    fn a_newer_studio_adds_what_is_new_and_changes_nothing_else() {
        let published = br#"{"Classes": [
            {"Name": "Lamp", "Superclass": "Folder", "Members": [
                {"MemberType": "Event", "Name": "Lit", "Security": "None"},
                {"MemberType": "Property", "Name": "Glow", "Default": "0.5",
                    "Security": {"Read": "None", "Write": "None"},
                    "Serialization": {"CanSave": true, "CanLoad": true}, "ValueType": {"Category": "Primitive", "Name": "float"}}
            ]},
            {"Name": "Part", "Superclass": "FormFactorPart", "Members": [
                {"MemberType": "Property", "Name": "Shape", "Default": "Cone",
                    "Security": {"Read": "None", "Write": "None"},
                    "Serialization": {"CanSave": false, "CanLoad": false}, "ValueType": {"Category": "Primitive", "Name": "string"}},
                {"MemberType": "Property", "Name": "Weight",
                    "Security": {"Read": "None", "Write": "None"},
                    "Serialization": {"CanSave": true, "CanLoad": true}, "ValueType": {"Category": "Primitive", "Name": "int"}},
                {"MemberType": "Function", "Name": "Melt", "Security": "RobloxScriptSecurity"}
            ]}
        ], "Enums": [
            {"Name": "PartType", "Items": [{"Name": "Sphere", "Value": 0}, {"Name": "Knot", "Value": 900}]}
        ]}"#;
        let bytes = newer(published, [99, 0, 0, 1]).unwrap();
        let added: Additions = rmp_serde::from_slice(&bytes).unwrap();
        let lists = lists_of(added.members);
        assert_eq!(found_in(&lists, "Lamp", "Lit"), Some(MemberKind::Event));
        assert_eq!(found_in(&lists, "Part", "Melt"), Some(MemberKind::OfRoblox));

        let before = bundled();
        let mut after = bundled();
        add(&mut after, added.database);
        assert_eq!(after.version, [99, 0, 0, 1]);
        assert!(
            after.classes["Lamp"]
                .default_properties
                .contains_key("Glow")
        );
        let [was, is] = [&before, &after].map(|database| &database.classes["Part"]);
        assert!(is.properties.contains_key("Weight"));
        assert_eq!(is.properties.len(), was.properties.len() + 1);
        let shape = |class: &ClassDescriptor| format!("{:?}", class.properties["Shape"]);
        assert_eq!(shape(is), shape(was));
        assert_eq!(is.default_properties, was.default_properties);
        let [was, is] = [&before, &after].map(|database| &database.enums["PartType"].items);
        assert_eq!(is["Knot"], 900);
        assert_eq!(is.len(), was.len() + 1);
    }
}
