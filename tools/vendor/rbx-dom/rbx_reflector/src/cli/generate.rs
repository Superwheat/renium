use std::{
    fs::File,
    io::{BufWriter, Write},
    path::PathBuf,
};

use anyhow::{anyhow, bail, Context};
use clap::Parser;
use rbx_reflection::{
    DataType, PropertyDescriptor, PropertyKind, PropertySerialization, PropertyTag,
    ReflectionDatabase,
};
use rbx_reflection_database::dump;
use rmp_serde::Serializer;
use serde::Serialize;

use crate::{defaults::apply_defaults, patches::PatchSources};

use super::{parse, read};

/// Generate a reflection database from the API dump of a Studio version and a
/// place that this Studio saved, and write it to disk.
#[derive(Debug, Parser)]
pub struct GenerateSubcommand {
    /// The version of that Studio, such as 0.751.0.7511608.
    #[clap(long)]
    pub studio: String,
    /// Its Full-API-Dump.json.
    #[clap(long)]
    pub api_dump: PathBuf,
    /// The place of `defaults-place` as that Studio saved it (.rbxlx).
    #[clap(long)]
    pub defaults_place: PathBuf,
    #[clap(long)]
    pub patches: Option<PathBuf>,
    /// Where to output the reflection database. The output format is inferred
    /// from the file path and supports JSON (.json) and MessagePack (.msgpack).
    /// A text file (.txt) gets the methods, events and callbacks.
    pub output: Vec<PathBuf>,
    /// Whether to pretty-print the JSON output. This has no effect on MessagePack.
    #[clap(long)]
    pub no_pretty: bool,
    /// Whether to serialize MessagePack in a human readable format. This has no effect on JSON.
    #[clap(long)]
    pub human_readable: bool,
}

impl GenerateSubcommand {
    pub fn run(&self) -> anyhow::Result<()> {
        let contents = read(&self.api_dump)?;
        let dump = parse(&contents)?;
        let before = rbx_reflection_database::bundled();
        let mut database = dump::to_database(&dump);
        // The place has them for all classes, also for what they inherit.
        for class in database.classes.values_mut() {
            class.default_properties.clear();
        }

        let patch_sources;
        let patches;
        if let Some(patches_path) = &self.patches {
            patch_sources = PatchSources::load(patches_path)?;
            patches = patch_sources.parse()?;

            patches.apply_pre_default(&mut database)?;
            apply_defaults(&mut database, &self.defaults_place)?;
            patches.apply_post_default(&mut database)?;
        } else {
            apply_defaults(&mut database, &self.defaults_place)?;
        }
        keep_saved_properties(&mut database, &before);

        let version = self.studio.split('.').map(str::parse);
        let version = version.collect::<Result<Vec<u32>, _>>()?;
        database.version = version
            .try_into()
            .map_err(|_| anyhow!("{} is no version of Studio", self.studio))?;

        for path in &self.output {
            let extension = path.extension().unwrap_or_default().to_str();

            let mut file = BufWriter::new(File::create(path)?);

            match extension {
                Some("json") => {
                    let result = if self.no_pretty {
                        serde_json::to_writer(&mut file, &database)
                    } else {
                        serde_json::to_writer_pretty(&mut file, &database)
                    };

                    result.context("Could not serialize reflection database as JSON")?;
                }
                Some("msgpack") => {
                    let buf = if self.human_readable {
                        let mut slice = Vec::with_capacity(128);
                        let mut serializer = Serializer::new(&mut slice)
                            .with_human_readable()
                            .with_struct_map();

                        database.serialize(&mut serializer).context(
                            "Could not serialize reflection database as human readable MessagePack",
                        )?;

                        slice
                    } else {
                        rmp_serde::to_vec(&database)
                            .context("Could not serialize reflection database as MessagePack")?
                    };

                    file.write_all(&buf)?;
                }
                Some("txt") => file.write_all(dump::members(&dump).as_bytes())?,
                _ => bail!(
                    "Unknown output for path {} -- \
                    Supported formats are JSON (.json), MessagePack (.msgpack) and text (.txt)",
                    path.display()
                ),
            }

            file.flush()?;
        }

        Ok(())
    }
}

/// Keeps saved what Studio stopped to save or dropped since the database
/// before: projects and places of older versions still hold it. What Studio
/// only hides now (`Lighting.Technology` in 0.751) stays shown, as hidden
/// properties are left out of a sync.
fn keep_saved_properties<'db>(
    database: &mut ReflectionDatabase<'db>,
    before: &ReflectionDatabase<'db>,
) {
    let is_saved = |property: &PropertyDescriptor| {
        !matches!(
            property.kind,
            PropertyKind::Canonical {
                serialization: PropertySerialization::DoesNotSerialize
            }
        )
    };
    for (name, class) in &mut database.classes {
        let Some(before) = before.classes.get(name) else {
            continue;
        };
        for (name, property) in &before.properties {
            if !is_saved(property) {
                continue;
            }
            let mut held = class.properties.get_mut(name);
            if let Some(held) = &mut held {
                let hides = [
                    PropertyTag::Deprecated,
                    PropertyTag::Hidden,
                    PropertyTag::NotBrowsable,
                ];
                held.tags
                    .retain(|tag| !hides.contains(tag) || property.tags.contains(tag));
                if is_saved(held) {
                    continue;
                }
            }
            log::info!("Kept {}.{name}, which Studio no longer saves", class.name);
            match held {
                Some(held) => held.kind = property.kind.clone(),
                None => drop(class.properties.insert(name, property.clone())),
            }
        }
        for (name, value) in &before.default_properties {
            class
                .default_properties
                .entry(name)
                .or_insert_with(|| value.clone());
        }
    }
    for class in database.classes.values() {
        for property in class.properties.values() {
            if let DataType::Enum(name) = property.data_type {
                if let Some(known) = before.enums.get(name) {
                    database.enums.entry(name).or_insert_with(|| known.clone());
                }
            }
        }
    }
}
