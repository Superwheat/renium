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

fn write_if_changed(path: &Path, content: &str, label: &str) {
    if std::fs::read_to_string(path).ok().as_deref() != Some(content) {
        std::fs::write(path, content)
            .unwrap_or_else(|error| panic!("failed to write {label}: {error}"));
    }
}

fn collect_files_sorted(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_files_sorted(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

fn native_tree_digest(extra_salt: &[&str]) -> String {
    let mut hash = Sha256::new();
    hash.update(env::var("TARGET").unwrap_or_default().as_bytes());
    hash.update([0]);
    for salt in extra_salt {
        hash.update(salt.as_bytes());
        hash.update([0]);
    }
    if let Ok(bytes) = std::fs::read("build.rs") {
        hash.update(b"build.rs");
        hash.update([0]);
        hash.update(bytes);
        hash.update([0]);
    }
    let mut files = Vec::new();
    collect_files_sorted(Path::new("native"), &mut files);
    for path in files {
        hash.update(path.to_string_lossy().replace('\\', "/").as_bytes());
        hash.update([0]);
        if let Ok(bytes) = std::fs::read(&path) {
            hash.update(bytes);
        }
        hash.update([0]);
    }
    format!("{:x}", hash.finalize())
}

fn cached_native_step(
    out_dir: &Path,
    key: &str,
    digest: &str,
    outputs: &[&Path],
    build: impl FnOnce(),
) {
    let stamp = out_dir.join(format!(".native-cache-{key}.sha256"));
    if std::fs::read_to_string(&stamp).ok().as_deref() == Some(digest)
        && outputs.iter().all(|path| path.is_file())
    {
        return;
    }
    build();
    let _ = std::fs::write(&stamp, digest);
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

fn build_windows(out_dir: &Path, native_digest: &str) {
    println!("cargo:rustc-link-arg=/STACK:4194304");
    // Wine copies a program into the memory of each process that runs it, unless
    // its parts lie in the file as they do in memory.
    println!("cargo:rustc-link-arg-bins=/FILEALIGN:4096");
    load_system_libraries_when_used();
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let versioned_digest = native_tree_digest(&[&version]);
    let renium_res = out_dir.join("renium.res");
    let mut has_renium_res = renium_res.is_file();
    cached_native_step(
        out_dir,
        "win-renium-res",
        &versioned_digest,
        &[&renium_res],
        || {
            has_renium_res = compile_windows_version_resource(
                out_dir,
                "renium",
                "Renium CLI for Roblox Studio",
                "renium.exe",
                false,
            )
            .is_some();
        },
    );
    if has_renium_res && renium_res.is_file() {
        println!("cargo:rustc-link-arg-bin=renium={}", renium_res.display());
    }
    let source = PathBuf::from("native").join("renium_studio_helper.cpp");
    let launch_source = PathBuf::from("native").join("renium_launch_windows.cpp");
    let audio_source = PathBuf::from("native/renium_audio_windows.cpp");
    let audio_test = PathBuf::from("native/tests/audio_windows.cpp");
    let film_source = PathBuf::from("native/renium_film_windows.cpp");
    let fps_source = PathBuf::from("native/renium_fps_windows.cpp");
    let fps_test = PathBuf::from("native/tests/fps_windows.cpp");
    let pace_source = PathBuf::from("native/renium_pace_windows.cpp");
    let pace_test = PathBuf::from("native/tests/pace_windows.cpp");
    let weak_source = PathBuf::from("native/renium_weak_windows.cpp");
    let saves_source = PathBuf::from("native/renium_saves_windows.cpp");
    let saves_test = PathBuf::from("native/tests/saves_windows.cpp");
    let launch_test = PathBuf::from("native/tests/launch_policy_windows.cpp");
    let capture_test = PathBuf::from("native/tests/capture_context_windows.cpp");
    let function_test = PathBuf::from("native/tests/functions_windows.cpp");
    let signal_test = PathBuf::from("native/tests/signal_append_windows.cpp");
    let allocator_engine = PathBuf::from("native/tests/allocator_engine_windows.cpp");
    let allocator_test = PathBuf::from("native/tests/allocator_windows.cpp");
    let allocator_dir = out_dir.join("allocator-test");
    std::fs::create_dir_all(&allocator_dir).expect("allocator fixture directory");

    let compiler = cc::Build::new().cpp(true).static_crt(true).get_compiler();

    std::thread::scope(|scope| {
        scope.spawn(|| {
            let output = out_dir.join("renium-studio-helper.dll");
            cached_native_step(
                out_dir,
                "win-studio-helper",
                &versioned_digest,
                &[&output],
                || {
                    let helper_res = compile_windows_version_resource(
                        out_dir,
                        "renium-studio-helper",
                        "Renium Studio Native Helper",
                        "renium-studio-helper.dll",
                        true,
                    );
                    let mut command = compiler.to_command();
                    command.args([
                        "/nologo",
                        "/LD",
                        "/O2",
                        "/EHs",
                        "/EHc-",
                        "/std:c++20",
                        "/MT",
                        "/DUNICODE",
                        "/D_UNICODE",
                    ]);
                    command.arg(&source);
                    command.arg(format!(
                        "/Fo{}",
                        out_dir.join("renium_studio_helper.obj").display()
                    ));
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
                },
            );
        });

        scope.spawn(|| {
            let output = out_dir.join("renium-launch.dll");
            cached_native_step(
                out_dir,
                "win-launch-guard",
                &versioned_digest,
                &[&output],
                || {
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
                        "/EHs",
                        "/EHc-",
                        "/std:c++20",
                        "/MT",
                        "/DUNICODE",
                        "/D_UNICODE",
                    ]);
                    launch_command.arg(&launch_source);
                    launch_command.arg(format!(
                        "/Fo{}",
                        out_dir.join("renium_launch_windows.obj").display()
                    ));
                    launch_command.arg(format!("/Fe{}", output.display()));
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
                },
            );
        });

        scope.spawn(|| {
            let output = out_dir.join("renium-audio.dll");
            cached_native_step(
                out_dir,
                "win-audio-dll",
                &versioned_digest,
                &[&output],
                || {
                    let audio_res = compile_windows_version_resource(
                        out_dir,
                        "renium-audio",
                        "Renium Studio Audio Helper",
                        "renium-audio.dll",
                        true,
                    );
                    let mut command = compiler.to_command();
                    command.args(["/nologo", "/O2", "/EHa", "/std:c++20", "/MT", "/LD"]);
                    command.arg(&audio_source);
                    command.arg(format!(
                        "/Fo{}",
                        out_dir.join("renium_audio_windows.obj").display()
                    ));
                    command.arg(format!("/Fe{}", output.display()));
                    command.args([
                        "/link",
                        "/INCREMENTAL:NO",
                        "/Brepro",
                        "user32.lib",
                        "ole32.lib",
                        "uuid.lib",
                    ]);
                    if let Some(res) = &audio_res {
                        command.arg(res);
                    }
                    run(&mut command, "Windows process audio build");
                },
            );
        });

        for (name, description, source, library) in [
            ("fps", "FPS Helper", &fps_source, "user32.lib"),
            (
                "saves",
                "Separate Saves Helper",
                &saves_source,
                "ws2_32.lib",
            ),
            ("film", "Recording Helper", &film_source, "user32.lib"),
            ("pace", "Test Clock Helper", &pace_source, "user32.lib"),
            ("weak", "Weak Player Helper", &weak_source, "user32.lib"),
        ] {
            let (compiler, digest) = (&compiler, &versioned_digest);
            scope.spawn(move || {
                let stem = format!("renium-{name}");
                let output = out_dir.join(format!("{stem}.dll"));
                let step = format!("win-{name}-dll");
                cached_native_step(out_dir, &step, digest, &[&output], || {
                    let description = format!("Renium Studio {description}");
                    let file = format!("{stem}.dll");
                    let resource =
                        compile_windows_version_resource(out_dir, &stem, &description, &file, true);
                    let object = out_dir.join(format!("renium_{name}_windows.obj"));
                    let mut command = compiler.to_command();
                    command.args([
                        "/nologo",
                        "/O2",
                        "/EHs",
                        "/EHc-",
                        "/std:c++20",
                        "/MT",
                        "/LD",
                    ]);
                    command.arg(source);
                    command.arg(format!("/Fo{}", object.display()));
                    command.arg(format!("/Fe{}", output.display()));
                    command.args(["/link", "/INCREMENTAL:NO", "/Brepro", library]);
                    command.args(resource);
                    run(&mut command, &format!("Windows {description} build"));
                });
            });
        }

        scope.spawn(|| {
            let output = out_dir.join("renium-saves-test.exe");
            cached_native_step(out_dir, "win-saves-test", native_digest, &[&output], || {
                let mut command = compiler.to_command();
                command.args(["/nologo", "/O2", "/EHs", "/EHc-", "/std:c++20", "/MT"]);
                command.arg(&saves_test);
                command.arg(format!(
                    "/Fo{}",
                    out_dir.join("renium_saves_test.obj").display()
                ));
                command.arg(format!("/Fe{}", output.display()));
                command.args([
                    "/link",
                    "/INCREMENTAL:NO",
                    "/Brepro",
                    "ws2_32.lib",
                    "ole32.lib",
                ]);
                run(&mut command, "Windows separate saves test build");
            });
        });

        scope.spawn(|| {
            let output = out_dir.join("renium-audio-test.exe");
            cached_native_step(out_dir, "win-audio-test", native_digest, &[&output], || {
                let mut command = compiler.to_command();
                command.args(["/nologo", "/O2", "/EHa", "/std:c++20", "/MT"]);
                command.arg(&audio_test);
                command.arg(format!(
                    "/Fo{}",
                    out_dir.join("renium_audio_test.obj").display()
                ));
                command.arg(format!("/Fe{}", output.display()));
                command.args([
                    "/link",
                    "/INCREMENTAL:NO",
                    "/Brepro",
                    "user32.lib",
                    "ole32.lib",
                    "uuid.lib",
                ]);
                run(&mut command, "Windows process audio test build");
            });
        });

        scope.spawn(|| {
            let output = out_dir.join("renium-fps-test.exe");
            cached_native_step(out_dir, "win-fps-test", native_digest, &[&output], || {
                let mut command = compiler.to_command();
                command.args(["/nologo", "/O2", "/EHs", "/EHc-", "/std:c++20", "/MT"]);
                command.arg(&fps_test);
                command.arg(format!(
                    "/Fo{}",
                    out_dir.join("renium_fps_test.obj").display()
                ));
                command.arg(format!("/Fe{}", output.display()));
                command.args(["/link", "/INCREMENTAL:NO", "/Brepro", "user32.lib"]);
                run(&mut command, "Windows Studio FPS test build");
            });
        });

        scope.spawn(|| {
            let output = out_dir.join("renium-pace-test.exe");
            cached_native_step(out_dir, "win-pace-test", native_digest, &[&output], || {
                let mut command = compiler.to_command();
                command.args(["/nologo", "/O2", "/EHs", "/EHc-", "/std:c++20", "/MD"]);
                command.arg(&pace_test);
                command.arg(format!(
                    "/Fo{}",
                    out_dir.join("renium_pace_test.obj").display()
                ));
                command.arg(format!("/Fe{}", output.display()));
                command.args(["/link", "/INCREMENTAL:NO", "/Brepro", "user32.lib"]);
                run(&mut command, "Windows test clock test build");
            });
        });

        scope.spawn(|| {
            let output = out_dir.join("renium-launch-policy-test.exe");
            cached_native_step(
                out_dir,
                "win-launch-policy-test",
                native_digest,
                &[&output],
                || {
                    let mut test_command = compiler.to_command();
                    test_command.args([
                        "/nologo",
                        "/O2",
                        "/EHs",
                        "/EHc-",
                        "/std:c++20",
                        "/MT",
                        "/DUNICODE",
                        "/D_UNICODE",
                    ]);
                    test_command.arg(&launch_test);
                    test_command.arg(format!(
                        "/Fo{}",
                        out_dir.join("renium_launch_policy_test.obj").display()
                    ));
                    test_command.arg(format!("/Fe{}", output.display()));
                    test_command.args(["/link", "/INCREMENTAL:NO", "user32.lib", "comctl32.lib"]);
                    run(
                        &mut test_command,
                        "Windows background launch regression build",
                    );
                },
            );
        });

        scope.spawn(|| {
            let output = out_dir.join("renium-capture-context-test.exe");
            cached_native_step(
                out_dir,
                "win-capture-context-test",
                native_digest,
                &[&output],
                || {
                    let mut capture_command = compiler.to_command();
                    capture_command.args(["/nologo", "/O2", "/EHs", "/EHc-", "/std:c++20", "/MT"]);
                    capture_command.arg(&capture_test);
                    capture_command.arg(format!(
                        "/Fo{}",
                        out_dir.join("renium_capture_context_test.obj").display()
                    ));
                    capture_command.arg(format!("/Fe{}", output.display()));
                    capture_command.args(["/link", "/INCREMENTAL:NO"]);
                    run(
                        &mut capture_command,
                        "Windows capture context regression build",
                    );
                },
            );
        });

        scope.spawn(|| {
            let output = out_dir.join("renium-functions-test.exe");
            cached_native_step(
                out_dir,
                "win-functions-test",
                native_digest,
                &[&output],
                || {
                    let mut function_test_command = compiler.to_command();
                    function_test_command.args([
                        "/nologo",
                        "/O2",
                        "/EHs",
                        "/EHc-",
                        "/std:c++20",
                        "/MT",
                    ]);
                    function_test_command.arg(&function_test);
                    function_test_command.arg(format!(
                        "/Fo{}",
                        out_dir.join("renium_functions_test.obj").display()
                    ));
                    function_test_command.arg(format!("/Fe{}", output.display()));
                    function_test_command.args(["/link", "/INCREMENTAL:NO"]);
                    run(
                        &mut function_test_command,
                        "Windows function ABI regression build",
                    );
                },
            );
        });

        scope.spawn(|| {
            let output = out_dir.join("renium-signal-append-test.exe");
            cached_native_step(
                out_dir,
                "win-signal-append-test",
                native_digest,
                &[&output],
                || {
                    let mut signal_command = compiler.to_command();
                    signal_command.args(["/nologo", "/O2", "/EHs", "/EHc-", "/std:c++20", "/MT"]);
                    signal_command.arg(&signal_test);
                    signal_command.arg(format!(
                        "/Fo{}",
                        out_dir.join("renium_signal_append_test.obj").display()
                    ));
                    signal_command.arg(format!("/Fe{}", output.display()));
                    signal_command.args(["/link", "/INCREMENTAL:NO"]);
                    run(
                        &mut signal_command,
                        "Windows signal append ownership regression build",
                    );
                },
            );
        });

        scope.spawn(|| {
            let dll_out = allocator_dir.join("mimalloc.dll");
            let exe_out = allocator_dir.join("renium-allocator-test.exe");
            cached_native_step(
                out_dir,
                "win-allocator-test",
                native_digest,
                &[&dll_out, &exe_out],
                || {
                    for (source, name, library) in [
                        (&allocator_engine, "mimalloc.dll", true),
                        (&allocator_test, "renium-allocator-test.exe", false),
                    ] {
                        let mut command = compiler.to_command();
                        command.args(["/nologo", "/O2", "/EHs", "/EHc-", "/std:c++20", "/MT"]);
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
                    }
                },
            );
        });
    });

    for path in [
        audio_source.display().to_string(),
        audio_test.display().to_string(),
        "native/renium_audio_policy.h".to_string(),
        film_source.display().to_string(),
        "native/renium_film.h".to_string(),
        "native/renium_film_shader.h".to_string(),
        fps_source.display().to_string(),
        fps_test.display().to_string(),
        "native/renium_fps_policy.h".to_string(),
        pace_source.display().to_string(),
        pace_test.display().to_string(),
        weak_source.display().to_string(),
        saves_source.display().to_string(),
        saves_test.display().to_string(),
        launch_test.display().to_string(),
        capture_test.display().to_string(),
        "native/renium_capture_context.h".to_string(),
        "native/renium_capture_roots.h".to_string(),
        "native/renium_reader_mutations.h".to_string(),
        function_test.display().to_string(),
        signal_test.display().to_string(),
        "native/renium_signal_append.h".to_string(),
        allocator_engine.display().to_string(),
        allocator_test.display().to_string(),
        "native/renium_engine_allocator_windows.h".to_string(),
        "native/renium_continuation_windows.h".to_string(),
        "native/tests/continuation_windows.h".to_string(),
        launch_source.display().to_string(),
        "native/renium_layout_policy.h".to_string(),
        "native/renium_layout_windows.h".to_string(),
        "native/renium_memory_areas_windows.h".to_string(),
        "native/renium_mesh_wait.h".to_string(),
        "native/renium_mesh_wait_windows.h".to_string(),
        "native/renium_panels.h".to_string(),
        "native/renium_panels_windows.h".to_string(),
        "native/renium_players.h".to_string(),
        "native/renium_players_windows.h".to_string(),
        "native/renium_settings_wait.h".to_string(),
        "native/renium_test_copy.h".to_string(),
        "native/renium_player_input.h".to_string(),
        "native/renium_sign_in_windows.h".to_string(),
        "native/renium_slot_windows.h".to_string(),
        "native/renium_shader_cache_windows.h".to_string(),
        source.display().to_string(),
        "native/renium_studio_reader.h".to_string(),
        "native/renium_studio_plugins.h".to_string(),
        "native/renium_studio_windows.h".to_string(),
        "native/renium_studio_observation.h".to_string(),
        "native/renium_studio_history.h".to_string(),
        "native/renium_studio_terrain.h".to_string(),
        "native/renium_terrain_observation.h".to_string(),
        "native/renium_terrain_grid.h".to_string(),
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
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

/// Studio's own, which nothing here is linked with.
const STUDIO_CALLS: [&str; 2] = [
    "-Wl,-U,__ZN11QDataStream17commitTransactionEv",
    "-Wl,-U,__ZN12QLocalSocket15connectToServerERK7QString6QFlagsIN9QIODevice12OpenModeFlagEE",
];

fn build_macos(out_dir: &Path, native_digest: &str) {
    let arch = macos_arch_flags();
    let helper_source = PathBuf::from("native").join("renium_studio_helper_macos.cpp");
    let launch_guard_source = PathBuf::from("native").join("renium_launch_macos.mm");
    let launcher_source = PathBuf::from("native").join("renium_studio_launcher_macos.c");
    let shield_source = PathBuf::from("native").join("renium_input_shield_macos.m");
    let helper = out_dir.join("renium-studio-helper.dylib");
    let launcher = out_dir.join("renium-studio-launcher");
    let shield = out_dir.join("renium-input-shield");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            cached_native_step(out_dir, "macos-helper", native_digest, &[&helper], || {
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
                    "-framework",
                    "Metal",
                    "-framework",
                    "QuartzCore",
                    "-Wl,-dead_strip",
                ]);
                helper_command
                    .args(STUDIO_CALLS)
                    .arg("-o")
                    .arg(&helper)
                    .arg(&helper_source)
                    .arg(&launch_guard_source)
                    .arg("native/renium_sign_in_macos.mm")
                    .arg("native/renium_studio_window_macos.mm")
                    .arg("native/renium_audio_macos.mm")
                    .arg("native/renium_film_macos.mm")
                    .arg("native/renium_pace_macos.mm")
                    .arg("native/renium_weak_macos.cpp");
                run(&mut helper_command, "macOS Studio helper build");
            });
        });
        scope.spawn(|| {
            cached_native_step(
                out_dir,
                "macos-launcher",
                native_digest,
                &[&launcher],
                || {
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
                },
            );
        });
        scope.spawn(|| {
            cached_native_step(out_dir, "macos-shield", native_digest, &[&shield], || {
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
            });
        });
    });
    println!("cargo:rerun-if-changed={}", helper_source.display());
    println!("cargo:rerun-if-changed=native/renium_audio_macos.mm");
    println!("cargo:rerun-if-changed=native/renium_film_macos.mm");
    println!("cargo:rerun-if-changed=native/renium_players.h");
    println!("cargo:rerun-if-changed=native/renium_players_macos.h");
    println!("cargo:rerun-if-changed=native/renium_panels.h");
    println!("cargo:rerun-if-changed=native/renium_panels_macos.h");
    println!("cargo:rerun-if-changed=native/renium_mesh_wait.h");
    println!("cargo:rerun-if-changed=native/renium_mesh_wait_macos.h");
    println!("cargo:rerun-if-changed=native/renium_settings_wait.h");
    println!("cargo:rerun-if-changed=native/renium_test_copy.h");
    println!("cargo:rerun-if-changed=native/renium_player_input.h");
    println!("cargo:rerun-if-changed=native/renium_saves.h");
    println!("cargo:rerun-if-changed=native/renium_saves_macos.h");
    println!("cargo:rerun-if-changed=native/renium_pace_macos.mm");
    println!("cargo:rerun-if-changed=native/renium_weak_macos.cpp");
    println!("cargo:rerun-if-changed=native/renium_imports_macos.h");
    println!("cargo:rerun-if-changed=native/renium_sign_in_macos.mm");
    println!("cargo:rerun-if-changed=native/renium_studio_window_macos.mm");
    println!("cargo:rerun-if-changed=native/renium_studio_plugins.h");
    println!("cargo:rerun-if-changed=native/renium_studio_windows.h");
    println!("cargo:rerun-if-changed={}", launch_guard_source.display());
    println!("cargo:rerun-if-changed={}", launcher_source.display());
    println!("cargo:rerun-if-changed={}", shield_source.display());
    println!("cargo:rerun-if-changed=native/renium_studio_history.h");
    println!("cargo:rerun-if-changed=native/renium_studio_terrain.h");
    println!("cargo:rerun-if-changed=native/renium_terrain_observation.h");
    println!("cargo:rerun-if-changed=native/renium_terrain_grid.h");
    println!("cargo:rerun-if-changed=native/renium_attribute_observation_macos.h");
}

/// What a Mac made of `native` before, for a build on another system
/// (tools/cargo-macos.sh).
fn take_macos_parts(parts: &Path, out_dir: &Path) {
    println!("cargo:rerun-if-changed={}", parts.display());
    println!("cargo:rerun-if-env-changed=RENIUM_MACOS_PARTS");
    let mut files = Vec::new();
    collect_files_sorted(parts, &mut files);
    assert!(!files.is_empty(), "no macOS parts in {}", parts.display());
    for file in files {
        std::fs::copy(&file, out_dir.join(file.file_name().unwrap()))
            .unwrap_or_else(|error| panic!("failed to take {}: {error}", file.display()));
    }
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
    let mut guides = ["renium-guides", "renium-guides/best-practices"]
        .into_iter()
        .flat_map(|folder| std::fs::read_dir(folder).expect("failed to read agent guides"))
        .map(|entry| entry.expect("failed to read an agent guide").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .collect::<Vec<_>>();
    guides.sort_by_key(|path| path.to_string_lossy().replace('\\', "/"));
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
    write_if_changed(
        &out_dir.join("operations.rs"),
        &source,
        "generated operations",
    );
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
            "agentGuides".to_string(),
            "string".to_string(),
            Some("\"auto\"".to_string()),
            vec![
                "auto".to_string(),
                "always".to_string(),
                "never".to_string(),
            ],
        ),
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
            "liveSync.changesThreshold".to_string(),
            "integer".to_string(),
            Some("5".to_string()),
            vec![],
        ),
        (
            "outputMode".to_string(),
            "string".to_string(),
            Some("\"text\"".to_string()),
            vec!["text".to_string(), "json".to_string(), "pretty".to_string()],
        ),
        ("place".to_string(), "string".to_string(), None, vec![]),
        (
            "trustedProjects".to_string(),
            "array".to_string(),
            Some("[]".to_string()),
            vec![],
        ),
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
    write_if_changed(
        &out_dir.join("config_settings.rs"),
        &source,
        "generated setting metadata",
    );
    println!("cargo:rerun-if-changed={}", path.display());
}

/// Loaded with the program, these cost every start time and every idle MCP
/// server memory.
fn load_system_libraries_when_used() {
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
    for library in [
        "advapi32", "bcrypt", "crypt32", "gdi32", "iphlpapi", "ole32", "oleaut32", "pdh", "psapi",
        "rstrtmgr", "shell32", "shlwapi", "user32", "version", "ws2_32",
    ] {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{library}.dll");
    }
}

/// A process that inherits no console gets none, from Windows 11 24H2 on: a
/// hidden one takes twice as long to start as Renium itself, one that Explorer
/// asks for five times. `main` still opens one that somebody is to see.
fn embed_windows_manifest(out_dir: &Path) {
    let manifest_path = out_dir.join("renium.exe.manifest");
    let manifest = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings xmlns:ws2="http://schemas.microsoft.com/SMI/2016/WindowsSettings" xmlns:ws4="http://schemas.microsoft.com/SMI/2024/WindowsSettings">
      <ws2:longPathAware>true</ws2:longPathAware>
      <ws4:consoleAllocationPolicy>detached</ws4:consoleAllocationPolicy>
    </windowsSettings>
  </application>
</assembly>
"#;
    write_if_changed(&manifest_path, manifest, "Windows manifest");
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
        manifest_path.display()
    );
}

fn build_native_test(out_dir: &Path, name: &str, source: &Path, native_digest: &str) {
    let compiler = cc::Build::new().cpp(true).static_crt(true).get_compiler();
    let output = if compiler.is_like_msvc() {
        out_dir.join(format!("renium-{name}-test.exe"))
    } else {
        out_dir.join(format!("renium-{name}-test"))
    };
    cached_native_step(
        out_dir,
        &format!("test-{name}"),
        native_digest,
        &[&output],
        || {
            let mut command = compiler.to_command();
            if compiler.is_like_msvc() {
                command.args(["/nologo", "/O2", "/EHs", "/EHc-", "/std:c++20", "/MT"]);
                command.arg(source).arg(format!(
                    "/Fo{}",
                    out_dir.join(format!("renium-{name}-test.obj")).display()
                ));
                command.arg(format!("/Fe{}", output.display()));
                command.args(["/link", "/INCREMENTAL:NO"]);
            } else {
                command.args(["-O2", "-std=c++20", "-pthread"]);
                if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
                    command.args(macos_arch_flags());
                    command.args(["-ObjC++", "-framework", "AppKit"]);
                    command.args(["-framework", "QuartzCore", "-Wl,-headerpad,0x200"]);
                    command.args(STUDIO_CALLS);
                }
                command.arg(source).arg("-o").arg(&output);
            }
            run(&mut command, "Native regression build");
        },
    );
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-changed=native/renium_terrain_observation.h");
    println!("cargo:rerun-if-changed=native/renium_attribute_observation_macos.h");
    println!("cargo:rerun-if-changed=native/renium_studio_terrain.h");
    println!("cargo:rerun-if-changed=native/renium_studio_history.h");
}

fn main() {
    // The native tests are asserts, which the flag for Luau in .cargo/config.toml takes out.
    // SAFETY: no other thread runs yet.
    unsafe { env::remove_var("CXXFLAGS") };
    println!("cargo:rerun-if-changed=native/renium_studio_functions.h");
    println!("cargo:rerun-if-changed=native/renium_requests_macos.h");
    println!("cargo:rerun-if-changed=native/renium_connection_macos.h");
    println!("cargo:rerun-if-changed=native/renium_game_mouse.h");
    println!("cargo:rerun-if-changed=native/renium_game_mouse_qt.h");
    println!("cargo:rerun-if-changed=native/renium_package_call.h");
    println!("cargo:rerun-if-changed=native/renium_main_thread_release.h");
    println!("cargo:rerun-if-changed=native/renium_task_context_macos.h");
    println!("cargo:rerun-if-changed=native/renium_code_patch_macos.h");
    println!("cargo:rerun-if-changed=native/renium_fps_policy.h");
    println!("cargo:rerun-if-changed=native/renium_tagged_callback.h");
    println!("cargo:rerun-if-changed=native/renium_property_many.h");
    println!("cargo:rerun-if-changed=native/renium_property_task.h");
    println!("cargo:rerun-if-changed=native/renium_batch_pacer.h");
    println!("cargo:rerun-if-changed=native/renium_pace.h");
    println!("cargo:rerun-if-changed=native/renium_pace_process.h");
    println!("cargo:rerun-if-changed=native/renium_weak.h");
    println!("cargo:rerun-if-changed=native/tests/pace.h");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    emit_build_metadata();
    emit_instruction_revision();
    let target_os = env::var("CARGO_CFG_TARGET_OS").expect("CARGO_CFG_TARGET_OS is missing");
    let host = env::var("HOST").expect("HOST is missing");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is missing"));
    generate_operations(&out_dir);
    generate_config_settings(&out_dir);
    let native_digest = native_tree_digest(&[]);
    if target_os == "macos"
        && let Some(parts) = env::var_os("RENIUM_MACOS_PARTS")
    {
        take_macos_parts(
            &Path::new(&parts).join(env::var("TARGET").unwrap()),
            &out_dir,
        );
        return;
    }
    if target_os != "macos" || host.contains("apple-darwin") {
        let mut tests: Vec<(&str, &Path)> = vec![
            (
                "terrain-observation",
                Path::new("native/tests/terrain_observation.cpp"),
            ),
            (
                "macos-attribute-observation",
                Path::new("native/tests/attribute_observation_macos.cpp"),
            ),
            (
                "macos-task-context",
                Path::new("native/tests/task_context_macos.cpp"),
            ),
            ("property-many", Path::new("native/tests/property_many.cpp")),
            ("property-task", Path::new("native/tests/property_task.cpp")),
            ("game-mouse", Path::new("native/tests/game_mouse.cpp")),
        ];
        if target_os == "windows" {
            tests.extend([
                (
                    "attribute-observation",
                    Path::new("native/tests/observation_windows.cpp"),
                ),
                (
                    "batch-pacer",
                    Path::new("native/tests/batch_pacer_windows.cpp"),
                ),
                (
                    "property-exception",
                    Path::new("native/tests/property_exception_windows.cpp"),
                ),
                ("layout", Path::new("native/tests/layout_windows.cpp")),
                ("panels", Path::new("native/tests/panels.cpp")),
            ]);
        }
        if target_os == "macos" {
            tests.push(("launch", Path::new("native/tests/launch_macos.mm")));
            tests.push(("sign-in", Path::new("native/tests/sign_in_macos.mm")));
            tests.push(("players", Path::new("native/tests/players.cpp")));
            tests.push(("pace", Path::new("native/tests/pace_macos.mm")));
            tests.push(("code-patch", Path::new("native/tests/code_patch_macos.cpp")));
            tests.push(("panels", Path::new("native/tests/panels.cpp")));
            tests.push(("panels-studio", Path::new("native/tests/panels_macos.mm")));
            tests.push(("saves", Path::new("native/tests/saves_macos.mm")));
            tests.push(("requests", Path::new("native/tests/requests_macos.cpp")));
            tests.push(("mesh-wait", Path::new("native/tests/mesh_wait.cpp")));
            tests.push(("test-copy", Path::new("native/tests/test_copy.cpp")));
            tests.push(("player-input", Path::new("native/tests/player_input.cpp")));
        }
        if matches!(target_os.as_str(), "windows" | "macos") {
            tests.push(("weak", Path::new("native/tests/weak.cpp")));
            tests.push(("film", Path::new("native/tests/film.cpp")));
            tests.push((
                "terrain-transaction",
                Path::new("native/tests/terrain_transaction.cpp"),
            ));
        }
        std::thread::scope(|scope| {
            for (name, source) in tests {
                let out_dir = &out_dir;
                let native_digest = &native_digest;
                scope.spawn(move || {
                    build_native_test(out_dir, name, source, native_digest);
                });
            }
        });
    }
    match target_os.as_str() {
        "windows" => {
            let sign_in = Path::new("native/tests/sign_in_windows.cpp");
            build_native_test(&out_dir, "sign-in", sign_in, &native_digest);
            let shader_cache = Path::new("native/tests/shader_cache_windows.cpp");
            build_native_test(&out_dir, "shader-cache", shader_cache, &native_digest);
            let players = Path::new("native/tests/players.cpp");
            build_native_test(&out_dir, "players", players, &native_digest);
            let mesh_wait = Path::new("native/tests/mesh_wait.cpp");
            build_native_test(&out_dir, "mesh-wait", mesh_wait, &native_digest);
            let test_copy = Path::new("native/tests/test_copy.cpp");
            build_native_test(&out_dir, "test-copy", test_copy, &native_digest);
            let player_input = Path::new("native/tests/player_input.cpp");
            build_native_test(&out_dir, "player-input", player_input, &native_digest);
            build_windows(&out_dir, &native_digest);
            embed_windows_manifest(&out_dir);
        }
        "macos" if host.contains("apple-darwin") => build_macos(&out_dir, &native_digest),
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
        _ => {}
    }
}
