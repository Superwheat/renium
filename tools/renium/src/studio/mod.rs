/// Scanline filter for every PNG Renium writes (screenshots, recording
/// review sheets). A fixed Paeth filter measured 2-7% smaller than Sub and
/// 2-4% smaller than Up on three Studio captures (a 2223x895 editor, a
/// 1345x639 client, a 1440x1108 review sheet), and a fixed choice keeps the
/// files byte-identical across png crate versions, whose default filter has
/// changed before.
pub(crate) const CAPTURE_PNG_FILTER: png::FilterType = png::FilterType::Paeth;

pub(crate) mod audio;
pub(crate) mod automation;
pub(crate) mod bridge;
pub(crate) mod diagnosis;
pub(crate) mod ending;
pub(crate) mod film;
pub(crate) mod fps;
pub(crate) mod game_mouse;
pub(crate) mod hang_box;
pub(crate) mod headless;
pub(crate) mod input;
pub(crate) mod line;
pub(crate) mod native;
pub(crate) mod performance;
pub(crate) mod renium;
#[cfg(windows)]
pub(crate) mod shader_cache_windows;
pub(crate) mod sound;
pub(crate) mod target;

#[cfg(any(not(target_os = "linux"), test))]
pub(crate) fn is_studio(program: &std::path::Path) -> bool {
    let name = program.file_name().and_then(|name| name.to_str());
    name.is_some_and(is_studio_program)
}

/// Whether a program is Studio, or the engine that Renium runs without its
/// window. On the Mac the installed launcher becomes the `.bin` beside it.
pub(crate) fn is_studio_program(name: &str) -> bool {
    [
        "RobloxStudioBeta.exe",
        "RobloxStudio.exe",
        "renium-engine.exe",
        "RobloxStudio",
        "RobloxStudio.bin",
        "ReniumEngine",
    ]
    .iter()
    .any(|own| name.eq_ignore_ascii_case(own))
}
