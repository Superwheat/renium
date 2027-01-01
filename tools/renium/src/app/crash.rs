use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::app::build::{GIT_HASH, TIMESTAMP_UNIX, VERSION};
use crate::app::timing::current_millis;
use crate::daemon::local_app_data_daemon_path;
use crate::project::config;
use crate::studio::target::place_filter;

pub(crate) fn install_hook() {
    std::panic::set_hook(Box::new(|info| {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("Renium panicked");
        let location = info.location().map(|location| {
            json!({
                "file": location.file(),
                "line": location.line(),
                "column": location.column(),
            })
        });
        let directory = report_directory();
        let _ = fs::create_dir_all(&directory);
        let path = directory.join(format!(
            "crash-{}-{}.json",
            std::process::id(),
            current_millis()
        ));
        let report = json!({
            "schemaVersion": 1,
            "version": VERSION,
            "gitHash": GIT_HASH,
            "buildTimestampUnix": TIMESTAMP_UNIX,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "message": message,
            "location": location,
            "backtrace": std::backtrace::Backtrace::force_capture().to_string(),
            "arguments": crate::app::report::without_secrets(std::env::args()),
            "currentDirectory": std::env::current_dir().ok(),
            "thread": std::thread::current().name(),
            "place": place_filter(),
            "daemon": std::env::var("RENIUM_DAEMON_NAME").ok(),
        });
        if let Ok(text) = serde_json::to_vec_pretty(&report) {
            let _ = fs::write(&path, text);
        }
        eprintln!("Renium crashed. Report: {}", path.display());
    }));
}

fn report_directory() -> PathBuf {
    if let Ok(current) = std::env::current_dir()
        && let Ok(project) = config::load_project(None, Some(&current))
    {
        return project
            .root
            .join(".renium")
            .join("diagnostics")
            .join("crashes");
    }
    local_app_data_daemon_path()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(std::env::temp_dir)
        .join("diagnostics")
        .join("crashes")
}

#[cfg(test)]
#[test]
fn a_crash_leaves_a_report_of_itself_in_the_project() {
    use crate::tests::support::{runs_in_its_own_process, temp_dir};

    if !runs_in_its_own_process("app::crash::a_crash_leaves_a_report_of_itself_in_the_project") {
        return;
    }
    let root = temp_dir("crash-report");
    let project = r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#;
    fs::write(root.join(config::PROJECT_FILE_NAME), project).unwrap();
    std::env::set_current_dir(&root).unwrap();
    install_hook();
    let ended = std::thread::spawn(|| panic!("the door fell off")).join();
    let _ = std::panic::take_hook();
    std::env::set_current_dir(std::env::temp_dir()).unwrap();
    assert!(ended.is_err());
    let reports = fs::read_dir(root.join(".renium/diagnostics/crashes")).unwrap();
    let reports = reports
        .map(|file| fs::read(file.unwrap().path()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(reports.len(), 1);
    let report = serde_json::from_slice::<serde_json::Value>(&reports[0]).unwrap();
    assert_eq!(report["message"], "the door fell off");
    assert_eq!(report["version"], VERSION);
    assert!(
        report["location"]["file"]
            .as_str()
            .unwrap()
            .ends_with("crash.rs")
    );
}
