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

/// The class of an instance that so far is only a directory or a part of a
/// path below a `parent_class`: Roblox runs the scripts of a player from two
/// containers of their own.
pub(crate) fn container_class(parent_class: &str, name: &str) -> &'static str {
    match (parent_class, name) {
        ("StarterPlayer", "StarterPlayerScripts") => "StarterPlayerScripts",
        ("StarterPlayer", "StarterCharacterScripts") => "StarterCharacterScripts",
        _ => "Folder",
    }
}

pub(crate) fn is_engine_managed_container(service: &str, class_name: &str) -> bool {
    matches!(
        (service, class_name),
        ("Workspace", "Terrain")
            | (
                "StarterPlayer",
                "StarterPlayerScripts" | "StarterCharacterScripts"
            )
            | (
                "TextChatService",
                "ChatWindowConfiguration"
                    | "ChatInputBarConfiguration"
                    | "BubbleChatConfiguration"
                    | "ChannelTabsConfiguration"
            )
    )
}
