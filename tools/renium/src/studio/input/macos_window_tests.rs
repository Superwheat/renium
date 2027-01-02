use super::platform;
use std::time::{Duration, Instant};

/// A window of another program, as macOS shows one to ask for something.
struct Dialog(std::process::Child);

impl Drop for Dialog {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_window_is_read_and_moved_where_macos_allows_it() {
    if !super::accessibility_granted() {
        return;
    }
    let ask = r#"display dialog "Renium asks" & return & "and waits" buttons {"Stay", "OK"} giving up after 20"#;
    let dialog = std::process::Command::new("osascript")
        .args(["-e", ask])
        .spawn();
    let dialog = Dialog(dialog.unwrap());
    let pid = dialog.0.id() as i32;
    let until = Instant::now() + Duration::from_secs(10);
    let texts = loop {
        let soon = Instant::now() + Duration::from_secs(2);
        let texts = platform::system_prompt_texts(pid, soon);
        if texts.iter().any(Option::is_some) || Instant::now() > until {
            break texts;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let [Some(text)] = &texts[..] else {
        panic!("{texts:?}")
    };
    assert!(
        text.contains("Renium asks") && text.contains("and waits"),
        "{text}"
    );
    let late = platform::system_prompt_texts(pid, Instant::now());
    assert!(late.is_empty(), "{late:?}");

    let (found, missing, places) = platform::tried_window(pid).unwrap();
    assert!(found && !missing);
    assert_eq!(places[1], [places[0][0] + 20.0, places[0][1] + 30.0]);
}
