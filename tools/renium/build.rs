use std::collections::HashSet;
use std::env;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

fn hide_console(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

fn run(command: &mut Command, label: &str) {
    let status = hide_console(command)
        .status()
        .unwrap_or_else(|error| panic!("failed to start {label}: {error}"));
    assert!(status.success(), "{label} failed");
}

fn compile_windows_version_resource(
    out_dir: &Path,
    stem: &str,
    description: &str,
    original_filename: &str,
    is_dll: bool,
) -> Option<PathBuf> {
    let target = env::var("TARGET").ok()?;
    let rc = cc::windows_registry::find_tool(&target, "rc.exe")?;
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let mut parts = version
        .split(['.', '-', '+'])
        .filter_map(|part| part.parse::<u16>().ok());
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    let file_type = if is_dll { "0x00000002L" } else { "0x00000001L" };
    let rc_path = out_dir.join(format!("{stem}.rc"));
    let res_path = out_dir.join(format!("{stem}.res"));
    let rc_content = format!(
        "1 VERSIONINFO\r\n\
         FILEVERSION {major},{minor},{patch},0\r\n\
         PRODUCTVERSION {major},{minor},{patch},0\r\n\
         FILEFLAGSMASK 0x3fL\r\n\
         FILEFLAGS 0x0L\r\n\
         FILEOS 0x00040004L\r\n\
         FILETYPE {file_type}\r\n\
         FILESUBTYPE 0x0L\r\n\
         BEGIN\r\n\
           BLOCK \"StringFileInfo\"\r\n\
           BEGIN\r\n\
             BLOCK \"040904B0\"\r\n\
             BEGIN\r\n\
               VALUE \"CompanyName\", \"Renium\\0\"\r\n\
               VALUE \"FileDescription\", \"{description}\\0\"\r\n\
               VALUE \"FileVersion\", \"{version}\\0\"\r\n\
               VALUE \"InternalName\", \"{stem}\\0\"\r\n\
               VALUE \"OriginalFilename\", \"{original_filename}\\0\"\r\n\
               VALUE \"ProductName\", \"Renium\\0\"\r\n\
               VALUE \"ProductVersion\", \"{version}\\0\"\r\n\
             END\r\n\
           END\r\n\
           BLOCK \"VarFileInfo\"\r\n\
           BEGIN\r\n\
             VALUE \"Translation\", 0x0409, 1200\r\n\
           END\r\n\
         END\r\n"
    );
    if std::fs::read_to_string(&rc_path).ok().as_deref() != Some(rc_content.as_str()) {
        std::fs::write(&rc_path, rc_content).expect("write version resource script");
    }
    let mut command = rc.to_command();
    command.arg("/nologo");
    command.arg("/fo");
    command.arg(&res_path);
    command.arg(&rc_path);
    run(&mut command, &format!("Windows version resource ({stem})"));
    Some(res_path)
}

fn build_windows(out_dir: &Path) {
    println!("cargo:rustc-link-arg=/STACK:4194304");
    if let Some(res) = compile_windows_version_resource(
        out_dir,
        "renium",
        "Renium CLI for Roblox Studio",
        "renium.exe",
        false,
    ) {
        println!("cargo:rustc-link-arg-bin=renium={}", res.display());
    }
    let source = PathBuf::from("native").join("renium_studio_helper.cpp");
    let output = out_dir.join("renium-studio-helper.dll");
    let helper_res = compile_windows_version_resource(
        out_dir,
        "renium-studio-helper",
        "Renium Studio Native Helper",
        "renium-studio-helper.dll",
        true,
    );
    let mut build = cc::Build::new();
    build.cpp(true).static_crt(true);
    let compiler = build.get_compiler();
    let mut command = compiler.to_command();
    command.args([
        "/nologo",
        "/LD",
        "/O2",
        "/EHsc",
        "/std:c++20",
        "/MT",
        "/DUNICODE",
        "/D_UNICODE",
    ]);
    command.arg(&source);
    command.arg(format!("/Fo{}\\", out_dir.display()));
    command.arg(format!("/Fe{}", output.display()));
    command.args(["/link", "/INCREMENTAL:NO", "/Brepro", "user32.lib"]);
    if let Some(res) = &helper_res {
        command.arg(res);
    }
    command.arg(format!(
        "/IMPLIB:{}",
        out_dir.join("renium-studio-helper.lib").display()
    ));
    run(&mut command, "Windows Studio helper build");
    let launch_source = PathBuf::from("native").join("renium_launch_windows.cpp");
    let launch_res = compile_windows_version_resource(
        out_dir,
        "renium-launch",
        "Renium Studio Window Focus Guard",
        "renium-launch.dll",
        true,
    );
    let mut launch_command = compiler.to_command();
    launch_command.args([
        "/nologo",
        "/LD",
        "/O2",
        "/EHsc",
        "/std:c++20",
        "/MT",
        "/DUNICODE",
        "/D_UNICODE",
    ]);
    launch_command.arg(&launch_source);
    launch_command.arg(format!("/Fo{}\\", out_dir.display()));
    launch_command.arg(format!(
        "/Fe{}",
        out_dir.join("renium-launch.dll").display()
    ));
    launch_command.args([
        "/link",
        "/INCREMENTAL:NO",
        "/Brepro",
        "user32.lib",
        "comctl32.lib",
    ]);
    if let Some(res) = &launch_res {
        launch_command.arg(res);
    }
    launch_command.arg(format!(
        "/IMPLIB:{}",
        out_dir.join("renium-launch.lib").display()
    ));
    run(&mut launch_command, "Windows background launch guard build");
    let audio_source = PathBuf::from("native/renium_audio_windows.cpp");
    let audio_test = PathBuf::from("native/tests/audio_windows.cpp");
    let audio_res = compile_windows_version_resource(
        out_dir,
        "renium-audio",
        "Renium Studio Audio Helper",
        "renium-audio.dll",
        true,
    );
    for (source, name, library) in [
        (&audio_source, "renium-audio.dll", true),
        (&audio_test, "renium-audio-test.exe", false),
    ] {
        let mut command = compiler.to_command();
        command.args(["/nologo", "/O2", "/EHa", "/std:c++20", "/MT"]);
        if library {
            command.arg("/LD");
        }
        command.arg(source);
        command.arg(format!("/Fo{}\\", out_dir.display()));
        command.arg(format!("/Fe{}", out_dir.join(name).display()));
        command.args([
            "/link",
            "/INCREMENTAL:NO",
            "/Brepro",
            "user32.lib",
            "ole32.lib",
            "uuid.lib",
        ]);
        if library && let Some(res) = &audio_res {
            command.arg(res);
        }
        run(&mut command, "Windows process audio build");
        println!("cargo:rerun-if-changed={}", source.display());
    }
    println!("cargo:rerun-if-changed=native/renium_audio_policy.h");
    let fps_source = PathBuf::from("native/renium_fps_windows.cpp");
    let fps_test = PathBuf::from("native/tests/fps_windows.cpp");
    let fps_res = compile_windows_version_resource(
        out_dir,
        "renium-fps",
        "Renium Studio FPS Helper",
        "renium-fps.dll",
        true,
    );
    for (source, name, library) in [
        (&fps_source, "renium-fps.dll", true),
        (&fps_test, "renium-fps-test.exe", false),
    ] {
        let mut command = compiler.to_command();
        command.args(["/nologo", "/O2", "/EHsc", "/std:c++20", "/MT"]);
        if library {
            command.arg("/LD");
        }
        command.arg(source);
        command.arg(format!("/Fo{}\\", out_dir.display()));
        command.arg(format!("/Fe{}", out_dir.join(name).display()));
        command.args(["/link", "/INCREMENTAL:NO", "/Brepro", "user32.lib"]);
        if library && let Some(res) = &fps_res {
            command.arg(res);
        }
        run(&mut command, "Windows Studio FPS helper build");
        println!("cargo:rerun-if-changed={}", source.display());
    }
    println!("cargo:rerun-if-changed=native/renium_fps_policy.h");
    let launch_test = PathBuf::from("native/tests/launch_policy_windows.cpp");
    let mut test_command = compiler.to_command();
    test_command.args([
        "/nologo",
        "/O2",
        "/EHsc",
        "/std:c++20",
        "/MT",
        "/DUNICODE",
        "/D_UNICODE",
    ]);
    test_command.arg(&launch_test);
    test_command.arg(format!("/Fo{}\\", out_dir.display()));
    test_command.arg(format!(
        "/Fe{}",
        out_dir.join("renium-launch-policy-test.exe").display()
    ));
    test_command.args(["/link", "/INCREMENTAL:NO", "user32.lib", "comctl32.lib"]);
    run(
        &mut test_command,
        "Windows background launch regression build",
    );
    println!("cargo:rerun-if-changed={}", launch_test.display());
    let capture_test = PathBuf::from("native/tests/capture_context_windows.cpp");
    let mut capture_command = compiler.to_command();
    capture_command.args(["/nologo", "/O2", "/EHsc", "/std:c++20", "/MT"]);
    capture_command.arg(&capture_test);
    capture_command.arg(format!("/Fo{}\\", out_dir.display()));
    capture_command.arg(format!(
        "/Fe{}",
        out_dir.join("renium-capture-context-test.exe").display()
    ));
    capture_command.args(["/link", "/INCREMENTAL:NO"]);
    run(
        &mut capture_command,
        "Windows capture context regression build",
    );
    println!("cargo:rerun-if-changed={}", capture_test.display());
    println!("cargo:rerun-if-changed=native/renium_capture_context.h");
    println!("cargo:rerun-if-changed=native/renium_capture_roots.h");
    println!("cargo:rerun-if-changed=native/renium_reader_mutations.h");
    let function_test = PathBuf::from("native/tests/functions_windows.cpp");
    let mut function_test_command = compiler.to_command();
    function_test_command.args(["/nologo", "/O2", "/EHsc", "/std:c++20", "/MT"]);
    function_test_command.arg(&function_test);
    function_test_command.arg(format!("/Fo{}\\", out_dir.display()));
    function_test_command.arg(format!(
        "/Fe{}",
        out_dir.join("renium-functions-test.exe").display()
    ));
    function_test_command.args(["/link", "/INCREMENTAL:NO"]);
    run(
        &mut function_test_command,
        "Windows function ABI regression build",
    );
    println!("cargo:rerun-if-changed={}", function_test.display());
    let signal_test = PathBuf::from("native/tests/signal_append_windows.cpp");
    let mut signal_command = compiler.to_command();
    signal_command.args(["/nologo", "/O2", "/EHsc", "/std:c++20", "/MT"]);
    signal_command.arg(&signal_test);
    signal_command.arg(format!("/Fo{}\\", out_dir.display()));
    signal_command.arg(format!(
        "/Fe{}",
        out_dir.join("renium-signal-append-test.exe").display()
    ));
    signal_command.args(["/link", "/INCREMENTAL:NO"]);
    run(
        &mut signal_command,
        "Windows signal append ownership regression build",
    );
    println!("cargo:rerun-if-changed={}", signal_test.display());
    println!("cargo:rerun-if-changed=native/renium_signal_append.h");
    let allocator_engine = PathBuf::from("native/tests/allocator_engine_windows.cpp");
    let allocator_test = PathBuf::from("native/tests/allocator_windows.cpp");
    // A private fixture directory prevents the test allocator DLL from ever
    // being found by the CLI/helper or other native regression executables.
    let allocator_dir = out_dir.join("allocator-test");
    std::fs::create_dir_all(&allocator_dir).expect("allocator fixture directory");
    for (source, name, library) in [
        (&allocator_engine, "mimalloc.dll", true),
        (&allocator_test, "renium-allocator-test.exe", false),
    ] {
        let mut command = compiler.to_command();
        command.args(["/nologo", "/O2", "/EHsc", "/std:c++20", "/MT"]);
        if library {
            command.arg("/LD");
        }
        command.arg(source);
        command.arg(format!("/Fo{}\\", allocator_dir.display()));
        command.arg(format!("/Fe{}", allocator_dir.join(name).display()));
        command.args(["/link", "/INCREMENTAL:NO", "/Brepro"]);
        if library {
            command.arg(format!(
                "/IMPLIB:{}",
                allocator_dir.join("mimalloc.lib").display()
            ));
        } else {
            command.arg(allocator_dir.join("mimalloc.lib"));
            command.arg("user32.lib");
        }
        run(&mut command, "Windows allocator ownership regression build");
        println!("cargo:rerun-if-changed={}", source.display());
    }
    println!("cargo:rerun-if-changed=native/renium_engine_allocator_windows.h");
    println!("cargo:rerun-if-changed=native/renium_continuation_windows.h");
    println!("cargo:rerun-if-changed=native/tests/continuation_windows.h");
    println!("cargo:rerun-if-changed={}", launch_source.display());
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-changed=native/renium_studio_reader.h");
    println!("cargo:rerun-if-changed=native/renium_studio_observation.h");
    println!("cargo:rerun-if-changed=native/renium_studio_history.h");
    println!("cargo:rerun-if-changed=native/renium_studio_terrain.h");
    println!("cargo:rerun-if-changed=native/renium_terrain_observation.h");
    println!("cargo:rerun-if-changed=native/renium_terrain_grid.h");
}

// The helper, launcher and shield are embedded in the CLI and must match its
// architecture, which differs from the host's when cross-compiling.
fn macos_arch_flags() -> [String; 2] {
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        Ok(other) => panic!("unsupported macOS target architecture {other}"),
        Err(_) => panic!("CARGO_CFG_TARGET_ARCH is not set"),
    };
    ["-arch".to_string(), arch.to_string()]
}

fn build_macos(out_dir: &Path) {
    let arch = macos_arch_flags();
    let helper_source = PathBuf::from("native").join("renium_studio_helper_macos.cpp");
    let launch_guard_source = PathBuf::from("native").join("renium_launch_macos.mm");
    let launcher_source = PathBuf::from("native").join("renium_studio_launcher_macos.c");
    let shield_source = PathBuf::from("native").join("renium_input_shield_macos.m");
    let helper = out_dir.join("renium-studio-helper.dylib");
    let launcher = out_dir.join("renium-studio-launcher");
    let shield = out_dir.join("renium-input-shield");
    let mut helper_command = Command::new("clang++");
    helper_command.args(&arch);
    helper_command.args([
        "-dynamiclib",
        "-O2",
        "-std=c++20",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-fvisibility=hidden",
        "-pthread",
        "-framework",
        "CoreFoundation",
        "-framework",
        "AppKit",
        "-framework",
        "CoreGraphics",
        "-framework",
        "CoreAudio",
        "-Wl,-dead_strip",
        "-o",
    ]);
    helper_command
        .arg(&helper)
        .arg(&helper_source)
        .arg(&launch_guard_source)
        .arg("native/renium_studio_window_macos.mm")
        .arg("native/renium_audio_macos.mm");
    run(&mut helper_command, "macOS Studio helper build");
    let mut launcher_command = Command::new("clang");
    launcher_command.args(&arch);
    launcher_command.args([
        "-O2",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-Wl,-dead_strip",
        "-o",
    ]);
    launcher_command.arg(&launcher).arg(&launcher_source);
    run(&mut launcher_command, "macOS Studio launcher build");
    let mut shield_command = Command::new("clang");
    shield_command.args(&arch);
    shield_command.args([
        "-O2",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-fobjc-arc",
        "-framework",
        "AppKit",
        "-framework",
        "ApplicationServices",
        "-o",
    ]);
    shield_command.arg(&shield).arg(&shield_source);
    run(&mut shield_command, "macOS input shield build");
    println!("cargo:rerun-if-changed={}", helper_source.display());
    println!("cargo:rerun-if-changed=native/renium_audio_macos.mm");
    println!("cargo:rerun-if-changed=native/renium_studio_window_macos.mm");
    println!("cargo:rerun-if-changed={}", launch_guard_source.display());
    println!("cargo:rerun-if-changed={}", launcher_source.display());
    println!("cargo:rerun-if-changed={}", shield_source.display());
    println!("cargo:rerun-if-changed=native/renium_studio_history.h");
    println!("cargo:rerun-if-changed=native/renium_studio_terrain.h");
    println!("cargo:rerun-if-changed=native/renium_terrain_observation.h");
    println!("cargo:rerun-if-changed=native/renium_terrain_grid.h");
    println!("cargo:rerun-if-changed=native/renium_signed_code_macos.h");
}

fn build_linux(out_dir: &Path) {
    let source = PathBuf::from("native").join("renium_input_shield_linux.c");
    let output = out_dir.join("renium-input-shield");
    let mut command = cc::Build::new().get_compiler().to_command();
    command.args(["-O2", "-std=c11", "-Wall", "-Wextra", "-Werror", "-o"]);
    command.arg(&output).arg(&source).arg("-ldl");
    run(&mut command, "Linux input shield build");
    println!("cargo:rerun-if-changed={}", source.display());
}

fn emit_build_metadata() {
    let git_hash = hide_console(Command::new("git").args(["rev-parse", "--short=12", "HEAD"]))
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    let build_timestamp = env::var("SOURCE_DATE_EPOCH").unwrap_or_else(|_| {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or_else(
            |_| "0".to_string(),
            |duration| duration.as_secs().to_string(),
        )
    });
    println!("cargo:rustc-env=BUILD_GIT_HASH={git_hash}");
    println!("cargo:rustc-env=BUILD_TIMESTAMP_UNIX={build_timestamp}");
    // A commit changes the hash without touching any file watched above, and
    // the build would keep reporting the commit it last ran on; git appends
    // to this log on every commit, checkout and reset.
    if let Some(reflog) = head_reflog() {
        println!("cargo:rerun-if-changed={}", reflog.display());
    }
}

fn head_reflog() -> Option<PathBuf> {
    let output = hide_console(Command::new("git").args(["rev-parse", "--git-path", "logs/HEAD"]))
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let path = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
    path.is_file().then_some(path)
}

fn emit_instruction_revision() {
    let mut paths = vec![PathBuf::from("renium-agents.md")];
    let mut guides = std::fs::read_dir("renium-guides")
        .expect("failed to read agent guides")
        .map(|entry| entry.expect("failed to read an agent guide").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .collect::<Vec<_>>();
    guides.sort();
    paths.extend(guides);

    let mut hash = Sha256::new();
    for path in paths {
        hash.update(path.to_string_lossy().replace('\\', "/").as_bytes());
        hash.update([0]);
        hash.update(std::fs::read(&path).expect("failed to read agent instructions"));
        println!("cargo:rerun-if-changed={}", path.display());
    }
    println!(
        "cargo:rustc-env=RENIUM_INSTRUCTIONS_REVISION={:x}",
        hash.finalize()
    );
}

fn generate_operations(out_dir: &Path) {
    let path = Path::new("protocol").join("opcodes.json");
    let text = std::fs::read_to_string(&path).expect("failed to read opcode registry");
    let registry: serde_json::Value =
        serde_json::from_str(&text).expect("failed to parse opcode registry");
    let version = registry["version"]
        .as_u64()
        .expect("opcode registry version must be an unsigned integer");
    let version = u8::try_from(version).expect("opcode registry version must fit in u8");
    let operations = registry["operations"]
        .as_array()
        .expect("opcode registry operations must be an array");
    let mut constants = format!("pub const PROTOCOL_VERSION: u8 = {version};\n");
    let mut entries = String::new();
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    for operation in operations {
        let name = operation["name"]
            .as_str()
            .expect("opcode name must be a string");
        let id = operation["id"]
            .as_u64()
            .expect("opcode id must be an unsigned integer");
        let id = u16::try_from(id).expect("opcode id must fit in u16");
        assert!(ids.insert(id), "duplicate opcode {id}");
        assert!(names.insert(name), "duplicate operation name {name}");
        let constant = name.replace('-', "_").to_ascii_uppercase();
        writeln!(constants, "pub const {constant}: u16 = {id};")
            .expect("failed to generate opcode");
        let review = operation
            .get("review")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let runtime = operation
            .get("runtime")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let queued = operation
            .get("queued")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        writeln!(
            entries,
            "    super::Opcode {{ id: {id}, name: {name:?}, review: {review}, runtime: {runtime}, queued: {queued} }},"
        )
        .expect("failed to generate opcode metadata");
    }
    let mut source = constants;
    source.push_str("pub static REGISTRY: &[super::Opcode] = &[\n");
    source.push_str(&entries);
    source.push_str("];\n");
    std::fs::write(out_dir.join("operations.rs"), source)
        .expect("failed to write generated operations");
    println!("cargo:rerun-if-changed={}", path.display());
}

fn generate_config_settings(out_dir: &Path) {
    let path = Path::new("..")
        .join("renium-vscode-extension")
        .join("package.json");
    let package: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&path).expect("failed to read extension package"),
    )
    .expect("failed to parse extension package");
    let properties = package["contributes"]["configuration"]["properties"]
        .as_object()
        .expect("extension settings must be an object");
    let mut settings = properties
        .iter()
        .filter_map(|(name, property)| {
            let name = name.strip_prefix("renium.")?;
            if matches!(name, "automaticUpdateChecks" | "localPlaceUpdateBehavior")
                || name.starts_with("collaboration.")
            {
                return None;
            }
            let kind = property["type"].as_str().unwrap_or("value");
            let default = property
                .get("default")
                .map(serde_json::to_string)
                .transpose()
                .expect("extension setting default must be JSON");
            let values = property
                .get("enum")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .map(|value| {
                    value
                        .as_str()
                        .expect("extension setting enum values must be strings")
                        .to_string()
                })
                .collect::<Vec<_>>();
            Some((name.to_string(), kind.to_string(), default, values))
        })
        .collect::<Vec<_>>();
    settings.extend([
        (
            "backtrace".to_string(),
            "boolean".to_string(),
            Some("false".to_string()),
            vec![],
        ),
        (
            "color".to_string(),
            "string".to_string(),
            Some("\"auto\"".to_string()),
            vec![
                "auto".to_string(),
                "always".to_string(),
                "never".to_string(),
            ],
        ),
        ("daemon".to_string(), "string".to_string(), None, vec![]),
        (
            "outputMode".to_string(),
            "string".to_string(),
            Some("\"text\"".to_string()),
            vec!["text".to_string(), "json".to_string(), "pretty".to_string()],
        ),
        ("place".to_string(), "string".to_string(), None, vec![]),
        (
            "yes".to_string(),
            "boolean".to_string(),
            Some("false".to_string()),
            vec![],
        ),
    ]);
    settings.sort_by(|left, right| left.0.cmp(&right.0));

    let mut source = String::from("static CONFIG_SETTING_SPECS: &[ConfigSettingSpec] = &[\n");
    for (name, kind, default, values) in settings {
        let default = default
            .as_deref()
            .map_or_else(|| "None".to_string(), |value| format!("Some({value:?})"));
        let values = values
            .iter()
            .map(|value| format!("{value:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            source,
            "    ConfigSettingSpec {{ key: {name:?}, kind: {kind:?}, default_json: {default}, values: &[{values}] }},"
        )
        .expect("failed to generate setting metadata");
    }
    source.push_str("];\n");
    std::fs::write(out_dir.join("config_settings.rs"), source)
        .expect("failed to write generated setting metadata");
    println!("cargo:rerun-if-changed={}", path.display());
}

fn embed_windows_manifest(out_dir: &Path) {
    let manifest_path = out_dir.join("renium.exe.manifest");
    let manifest = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings xmlns:ws2="http://schemas.microsoft.com/SMI/2016/WindowsSettings">
      <ws2:longPathAware>true</ws2:longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#;
    std::fs::write(&manifest_path, manifest).expect("failed to write Windows manifest");
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
        manifest_path.display()
    );
}

fn build_native_test(out_dir: &Path, name: &str, source: &Path) {
    let compiler = cc::Build::new().cpp(true).static_crt(true).get_compiler();
    let mut command = compiler.to_command();
    if compiler.is_like_msvc() {
        command.args(["/nologo", "/O2", "/EHsc", "/std:c++20", "/MT"]);
        command
            .arg(source)
            .arg(format!("/Fo{}\\", out_dir.display()));
        command.arg(format!(
            "/Fe{}",
            out_dir.join(format!("renium-{name}-test.exe")).display()
        ));
        command.args(["/link", "/INCREMENTAL:NO"]);
    } else {
        command.args(["-O2", "-std=c++20", "-pthread"]);
        if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
            command.args(macos_arch_flags());
        }
        command
            .arg(source)
            .arg("-o")
            .arg(out_dir.join(format!("renium-{name}-test")));
    }
    run(&mut command, "Native regression build");
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-changed=native/renium_terrain_observation.h");
    println!("cargo:rerun-if-changed=native/renium_studio_terrain.h");
    println!("cargo:rerun-if-changed=native/renium_studio_history.h");
}

fn main() {
    println!("cargo:rerun-if-changed=native/renium_studio_functions.h");
    println!("cargo:rerun-if-changed=native/renium_main_thread_release.h");
    println!("cargo:rerun-if-changed=native/renium_task_context_macos.h");
    println!("cargo:rerun-if-changed=native/renium_tagged_callback.h");
    println!("cargo:rerun-if-changed=native/renium_property_task.h");
    println!("cargo:rerun-if-changed=native/renium_batch_pacer.h");
    println!("cargo:rerun-if-changed=native/tests/macos-task-context-fixture.h");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    emit_build_metadata();
    emit_instruction_revision();
    let target_os = env::var("CARGO_CFG_TARGET_OS").expect("CARGO_CFG_TARGET_OS is missing");
    let host = env::var("HOST").expect("HOST is missing");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is missing"));
    generate_operations(&out_dir);
    generate_config_settings(&out_dir);
    let target = env::var("TARGET").expect("TARGET is missing");
    if host == target || (target_os == "macos" && host.contains("apple-darwin")) {
        if target_os == "windows" {
            build_native_test(
                &out_dir,
                "attribute-observation",
                Path::new("native/tests/observation_windows.cpp"),
            );
            build_native_test(
                &out_dir,
                "batch-pacer",
                Path::new("native/tests/batch_pacer_windows.cpp"),
            );
            build_native_test(
                &out_dir,
                "property-exception",
                Path::new("native/tests/property_exception_windows.cpp"),
            );
        }
        build_native_test(
            &out_dir,
            "terrain-observation",
            Path::new("native/tests/terrain_observation.cpp"),
        );
        build_native_test(
            &out_dir,
            "macos-task-context",
            Path::new("native/tests/task_context_macos.cpp"),
        );
        build_native_test(
            &out_dir,
            "property-task",
            Path::new("native/tests/property_task.cpp"),
        );
        if matches!(target_os.as_str(), "windows" | "macos") {
            build_native_test(
                &out_dir,
                "terrain-transaction",
                Path::new("native/tests/terrain_transaction.cpp"),
            );
        }
    }
    match target_os.as_str() {
        "windows" => {
            build_windows(&out_dir);
            embed_windows_manifest(&out_dir);
        }
        "macos" if host.contains("apple-darwin") => build_macos(&out_dir),
        "macos" if env::var_os("RENIUM_SKIP_MAC_HELPER_BUILD").is_some() => {
            std::fs::write(out_dir.join("renium-studio-helper.dylib"), [])
                .expect("failed to create macOS helper placeholder");
            std::fs::write(out_dir.join("renium-studio-launcher"), [])
                .expect("failed to create macOS launcher placeholder");
            std::fs::write(out_dir.join("renium-input-shield"), [])
                .expect("failed to create macOS input shield placeholder");
        }
        "macos" => panic!(
            "macOS helper artifacts must be built on macOS; set RENIUM_SKIP_MAC_HELPER_BUILD=1 only for cross-target checking"
        ),
        "linux" if host.contains("linux") => build_linux(&out_dir),
        "linux" if env::var_os("RENIUM_SKIP_LINUX_HELPER_BUILD").is_some() => {
            std::fs::write(out_dir.join("renium-input-shield"), [])
                .expect("failed to create Linux input shield placeholder");
        }
        "linux" => panic!(
            "Linux helper artifacts must be built on Linux; set RENIUM_SKIP_LINUX_HELPER_BUILD=1 only for cross-target checking"
        ),
        _ => {}
    }
}
