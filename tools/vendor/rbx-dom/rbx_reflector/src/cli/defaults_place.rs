use std::{
    fmt::{self, Write},
    fs,
    path::PathBuf,
};

use clap::Parser;
use rbx_reflection_database::dump::Dump;

use super::{parse, read};

/// Write a place with one instance of each class. Studio adds the default
/// values when it opens and saves it.
#[derive(Debug, Parser)]
pub struct DefaultsPlaceSubcommand {
    /// The Full-API-Dump.json of a Studio version.
    pub api_dump: PathBuf,
    /// Where to write the place (.rbxlx).
    pub output: PathBuf,
}

impl DefaultsPlaceSubcommand {
    pub fn run(&self) -> anyhow::Result<()> {
        let contents = read(&self.api_dump)?;
        let dump = parse(&contents)?;
        fs::write(&self.output, place_with_all_classes(&dump))?;
        Ok(())
    }
}

fn place_with_all_classes(dump: &Dump) -> String {
    let mut place_contents = String::new();

    writeln!(place_contents, "<roblox version=\"4\">").unwrap();

    for class in &dump.classes {
        let mut instance = Instance::new(&class.name);

        match &*class.name {
            // These classes can't be put into place files by default.
            "DebuggerWatch" | "DebuggerBreakpoint" | "AdvancedDragger" | "Dragger"
            | "ScriptDebugger" | "PackageLink" | "Ad" | "AdPortal" | "AdGui"
            | "InternalSyncItem" | "AuroraScript" => continue,

            // Settings singletons cannot be put into a DataModel. This changed
            // in release 653 and 657.
            "DebugSettings" | "GameSettings" | "LuaSettings" | "NetworkSettings"
            | "PhysicsSettings" | "RenderSettings" | "Studio" | "TaskScheduler"
            | "UserGameSettings" => continue,

            // This class will cause studio to crash on close.
            "VoiceSource" => continue,

            // These classes have specific parenting restrictions handled elsewhere.
            "Terrain"
            | "Attachment"
            | "Animator"
            | "StarterPlayerScripts"
            | "StarterCharacterScripts"
            | "Bone"
            | "BaseWrap"
            | "WrapLayer"
            | "WrapTarget"
            | "WrapDeformer" => continue,

            "StarterPlayer" => {
                instance.add_child(Instance::new("StarterPlayerScripts"));
                instance.add_child(Instance::new("StarterCharacterScripts"));
            }
            "Workspace" => {
                instance.add_child(Instance::new("Terrain"));
            }
            "Part" => {
                instance.add_child(Instance::new("Attachment"));
                instance.add_child(Instance::new("Bone"));
            }
            "Humanoid" => {
                instance.add_child(Instance::new("Animator"));
            }
            "MeshPart" => {
                // Without this special case, Studio will fail to open the resulting file, complaining about "BaseWrap".
                instance.add_child(Instance::new("BaseWrap"));
                instance.add_child(Instance::new("WrapLayer"));
                instance.add_child(Instance::new("WrapTarget"));
                instance.add_child(Instance::new("WrapDeformer"));
            }

            _ => {}
        }

        write!(place_contents, "{instance}").unwrap();
    }

    writeln!(place_contents, "</roblox>").unwrap();

    place_contents
}

struct Instance<'a> {
    class_name: &'a str,
    children: Vec<Instance<'a>>,
}

impl<'a> Instance<'a> {
    fn new(class_name: &'a str) -> Self {
        Self {
            class_name,
            children: Vec::new(),
        }
    }

    fn add_child(&mut self, child: Instance<'a>) {
        self.children.push(child);
    }
}

impl fmt::Display for Instance<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "<Item class=\"{}\" referent=\"{}\">",
            self.class_name, self.class_name
        )?;

        for child in &self.children {
            write!(f, "{child}")?;
        }

        writeln!(f, "</Item>")?;

        Ok(())
    }
}
