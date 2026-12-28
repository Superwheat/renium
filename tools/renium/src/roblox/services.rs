use rbx_dom_weak::types::{Enum, Variant};

pub(crate) const DEFAULT_SYNC_SERVICES: [&str; 18] = [
    "Workspace",
    "Players",
    "Lighting",
    "MaterialService",
    "ReplicatedFirst",
    "ReplicatedStorage",
    "ServerScriptService",
    "ServerStorage",
    "StarterGui",
    "StarterPack",
    "StarterPlayer",
    "Teams",
    "SoundService",
    "VoiceChatService",
    "TextChatService",
    "TestService",
    "LocalizationService",
    "VRService",
];

/// A path from its service down, without the `game.` Luau begins it with.
pub(crate) fn without_game(path: &str) -> &str {
    let below = path.trim().strip_prefix("game.").filter(|below| {
        let service = below.split(['.', '/', '[']).next().unwrap_or_default();
        explorer_service_order(service).is_some()
    });
    below.unwrap_or(path)
}

pub(crate) fn explorer_service_order(class_name: &str) -> Option<usize> {
    DEFAULT_SYNC_SERVICES
        .iter()
        .position(|value| *value == class_name)
}

/// The instances Roblox makes in a service itself, each named by its class.
pub(crate) fn engine_containers(service: &str) -> &'static [&'static str] {
    match service {
        "Workspace" => &["Terrain"],
        "StarterPlayer" => &["StarterPlayerScripts", "StarterCharacterScripts"],
        "TextChatService" => &[
            "ChatWindowConfiguration",
            "ChatInputBarConfiguration",
            "BubbleChatConfiguration",
            "ChannelTabsConfiguration",
        ],
        _ => &[],
    }
}

/// The class of an instance that so far is only a directory or a part of a
/// path below a `parent_class`.
pub(crate) fn container_class(parent_class: &str, name: &str) -> &'static str {
    let containers = engine_containers(parent_class).iter();
    containers
        .copied()
        .find(|class| *class == name)
        .unwrap_or("Folder")
}

/// What Studio gives a service that a place file lacks, where reflection has
/// the default of a place from before the value.
pub(crate) fn values_of_new_service(class_name: &str) -> Vec<(&'static str, Variant)> {
    match class_name {
        "Lighting" => vec![
            ("Brightness", Variant::Float32(1.0)),
            ("PrioritizeLightingQuality", Variant::Bool(true)),
        ],
        // Enum.ChatVersion.TextChatService
        "TextChatService" => vec![("ChatVersion", Variant::Enum(Enum::from_u32(1)))],
        _ => Vec::new(),
    }
}

pub(crate) fn is_engine_managed_container(service: &str, class_name: &str) -> bool {
    engine_containers(service).contains(&class_name)
}
