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

pub(crate) fn explorer_service_order(class_name: &str) -> Option<usize> {
    DEFAULT_SYNC_SERVICES
        .iter()
        .position(|value| *value == class_name)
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
