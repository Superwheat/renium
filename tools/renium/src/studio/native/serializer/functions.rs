use anyhow::{Context, Result, ensure};
use serde_json::Value;

#[cfg(any(windows, target_os = "macos"))]
use super::gamepad::{GamepadAction, NativeInput, VIRTUAL_DEVICE_ID};

pub(super) struct FunctionInput {
    pub mode: u32,
    pub bytes: Vec<u8>,
}
#[cfg(windows)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PostPlan {
    pub layout: u32,
    pub http_ctor: u64,
    pub http_post: u64,
    pub http_dtor: u64,
    pub status_error_vtable: u64,
    pub body_offset: u32,
    pub size_slot: u32,
    pub data_slot: u32,
    pub what_slot: u32,
}

impl FunctionInput {
    // Public RTTI and callable storage alone cannot authorize hidden callbacks:
    // the structural detector runs for each image.
    #[cfg(windows)]
    pub(super) fn qualify_yield(&mut self, qualify: impl FnOnce() -> Result<u32>) -> Result<()> {
        self.bytes[52..56].fill(0);
        let layout = qualify()?;
        self.bytes[52..56].copy_from_slice(&layout.to_le_bytes());
        Ok(())
    }

    #[cfg(windows)]
    pub(super) fn downgrade_post_to_yield(&mut self, layout: u32) -> Result<()> {
        ensure!(self.mode == 10, "post-call-contract: unexpected mode");
        self.mode = 5;
        self.bytes[20..24].copy_from_slice(&5u32.to_le_bytes());
        self.qualify_yield(|| Ok(layout))
    }

    #[cfg(windows)]
    pub(super) fn attach_post_plan(&mut self, plan: &PostPlan) -> Result<()> {
        ensure!(self.mode == 10, "post-call-contract: unexpected mode");
        self.bytes[52..56].copy_from_slice(&plan.layout.to_le_bytes());
        for value in [
            plan.http_ctor,
            plan.http_post,
            plan.http_dtor,
            plan.status_error_vtable,
        ] {
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
        for value in [
            plan.body_offset,
            plan.size_slot,
            plan.data_slot,
            plan.what_slot,
        ] {
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
        Ok(())
    }

    /// Checks the enum arguments against the items this engine declares. A
    /// post names none: before it is prepared its first word is the zero the
    /// helper sends as the request type.
    pub(super) fn validate_enums(&self, items: &Value) -> Result<()> {
        let names: &[&str] = match self.mode {
            1 => &["ThrottlingPriority", "HttpRequestType"],
            2 => &["ThrottlingPriority", "HttpContentType", "HttpRequestType"],
            5 | 10 => &["HttpRequestType"],
            _ => &[],
        };
        for (index, name) in names.iter().enumerate() {
            let value = u32::from_le_bytes(self.bytes[32 + index * 4..36 + index * 4].try_into()?);
            let declared = items[*name]
                .as_array()
                .with_context(|| format!("http-enum-items detector: engine omitted {name}"))?;
            ensure!(
                declared
                    .iter()
                    .any(|item| item.as_u64() == Some(value as u64)),
                "http-enum-items detector: {name}={value} is not declared by this engine"
            );
        }
        Ok(())
    }
}

fn roblox_https(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url
            .host_str()
            .is_some_and(|host| host == "roblox.com" || host.ends_with(".roblox.com"))
        && url.port().is_none_or(|port| port == 443)
}

/// The address an authenticated request may go to, as the engine will read it.
fn roblox_url(raw: &str) -> Result<String> {
    ensure!(
        !raw.chars()
            .any(|c| c == '\\' || c == '@' || c.is_control() || c.is_whitespace()),
        "http-url detector: raw URL contains a backslash, @, control character or whitespace"
    );
    let url = url::Url::parse(raw).context("Expected an HTTPS Roblox URL")?;
    ensure!(
        roblox_https(&url),
        "Authenticated Studio requests require an HTTPS Roblox URL"
    );
    Ok(url.to_string())
}

pub(super) fn input(class: &str, name: &str, arguments: &[Value]) -> Result<FunctionInput> {
    ensure!(
        class == "HttpRbxApiService",
        "Native function access does not yet support class {class}"
    );
    let (mode, required, maximum) = match name {
        "GetAsyncFullUrl" => (1u32, 1, 3),
        "PostAsyncFullUrl" => (2, 2, 5),
        _ => anyhow::bail!(
            "Native function access supports GetAsyncFullUrl and PostAsyncFullUrl of {class}, not {name}"
        ),
    };
    ensure!(
        (required..=maximum).contains(&arguments.len()),
        "{name} expects {required}–{maximum} arguments"
    );
    let first = arguments[0]
        .as_str()
        .context("First argument must be a string")?;
    let second = if mode == 2 {
        arguments[1].as_str().context("Body must be a string")?
    } else {
        ""
    };
    let first = roblox_url(first)?;
    ensure!(
        first.len() + second.len() <= 60 * 1024,
        "Function arguments exceed 60 KiB"
    );
    let mut bytes = vec![0; 56];
    bytes[20..24].copy_from_slice(&mode.to_le_bytes());
    for (index, argument) in arguments.iter().skip(required).enumerate() {
        let number = argument
            .as_u64()
            .filter(|value| *value <= i32::MAX as u64)
            .context("Enum arguments must be nonnegative integers")? as u32;
        bytes[32 + index * 4..36 + index * 4].copy_from_slice(&number.to_le_bytes());
    }
    bytes[44..48].copy_from_slice(&(first.len() as u32).to_le_bytes());
    bytes[48..52].copy_from_slice(&(second.len() as u32).to_le_bytes());
    bytes.extend_from_slice(first.as_bytes());
    bytes.extend_from_slice(second.as_bytes());
    Ok(FunctionInput { mode, bytes })
}

// Internal-only allowlist: DataModel.GetFastFlag for this one package notice.
// The public `input` entry point above continues to reject DataModel calls.
#[cfg(windows)]
pub(super) fn package_flag_input() -> FunctionInput {
    let flag = b"RemovePackageModificationPopupDialog";
    let mode = 4u32;
    let mut bytes = vec![0; 56];
    bytes[20..24].copy_from_slice(&mode.to_le_bytes());
    bytes[44..48].copy_from_slice(&(flag.len() as u32).to_le_bytes());
    bytes.extend_from_slice(flag);
    FunctionInput { mode, bytes }
}

// Internal-only as well: DataModel.HttpPostAsync / Http::post, the one engine request
// that takes its content type as text, for the uploads Renium makes under the
// Studio login. The body travels beside the request.
#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn post_input(url: &str, content_type: &str) -> Result<FunctionInput> {
    let url = roblox_url(url)?;
    ensure!(
        !content_type.is_empty()
            && content_type.len() <= 256
            && content_type.bytes().all(|byte| (b' '..127).contains(&byte)),
        "http-content-type detector: expected printable ASCII"
    );
    ensure!(url.len() <= 8 * 1024, "The address exceeds 8 KiB");
    let mode = 10u32;
    let mut bytes = vec![0; 56];
    bytes[20..24].copy_from_slice(&mode.to_le_bytes());
    bytes[44..48].copy_from_slice(&(url.len() as u32).to_le_bytes());
    bytes[48..52].copy_from_slice(&(content_type.len() as u32).to_le_bytes());
    bytes.extend_from_slice(url.as_bytes());
    bytes.extend_from_slice(content_type.as_bytes());
    Ok(FunctionInput { mode, bytes })
}

/// A function PackageUIService has for the target, called on that service.
#[cfg(target_os = "macos")]
pub(super) fn package_input(name: &str, service: u64) -> FunctionInput {
    let mode = if name == "PublishPackage" { 14 } else { 15u32 };
    let mut bytes = vec![0; 56];
    bytes[20..24].copy_from_slice(&mode.to_le_bytes());
    bytes[44..48].copy_from_slice(&8u32.to_le_bytes());
    bytes.extend_from_slice(&service.to_le_bytes());
    FunctionInput { mode, bytes }
}

/// A function of VirtualInputManager and what it gets.
#[cfg(any(windows, target_os = "macos"))]
pub(super) type Played = (&'static str, FunctionInput);

#[cfg(any(windows, target_os = "macos"))]
fn played(name: &'static str, mode: u32, values: [i32; 3]) -> Played {
    let mut bytes = vec![0; 56];
    bytes[20..24].copy_from_slice(&mode.to_le_bytes());
    for (index, value) in values.into_iter().enumerate() {
        bytes[32 + index * 4..36 + index * 4].copy_from_slice(&value.to_le_bytes());
    }
    (name, FunctionInput { mode, bytes })
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn gamepad_connection(connect: bool) -> Played {
    let (name, mode) = if connect {
        ("HandleGamepadConnect", 6)
    } else {
        ("HandleGamepadDisconnect", 7)
    };
    played(name, mode, [VIRTUAL_DEVICE_ID, 0, 0])
}

/// What plays an action of the gamepad, unless it only waits.
#[cfg(any(windows, target_os = "macos"))]
pub(super) fn gamepad_action(action: GamepadAction) -> Option<Played> {
    let (key_code, axes) = match action {
        GamepadAction::Button {
            key_code, pressed, ..
        } => {
            let values = [VIRTUAL_DEVICE_ID, key_code, i32::from(pressed)];
            return Some(played("HandleGamepadButtonInput", 8, values));
        }
        GamepadAction::Stick { key_code, x, y, .. } => (key_code, [x, y, 0.0]),
        GamepadAction::Trigger {
            key_code, value, ..
        } => (key_code, [0.0, 0.0, value]),
        GamepadAction::Wait { .. } => return None,
    };
    let mut axis = played(
        "HandleGamepadAxisInput",
        9,
        [VIRTUAL_DEVICE_ID, key_code, 0],
    );
    axis.1.bytes[44..48].copy_from_slice(&12u32.to_le_bytes());
    axis.1
        .bytes
        .extend(axes.into_iter().flat_map(f32::to_le_bytes));
    Some(axis)
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn native_input(input: &NativeInput, down: bool) -> Played {
    let down = i32::from(down);
    match input.at {
        None => played("SendKeyEvent", 12, [down, input.code, 0]),
        Some((x, y)) => played("SendMouseButtonEvent", 13, [x, y, input.code * 2 + down]),
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn publish_as_input(
    universe_id: i64,
    place_id: i64,
    group_id: i64,
    is_publish: bool,
    will_retry_on_conflict: bool,
    allow_opening_new_place: bool,
    void_type: u64,
) -> Result<FunctionInput> {
    ensure!(universe_id > 0, "PublishAs requires a positive universe ID");
    ensure!(place_id > 0, "PublishAs requires a positive place ID");
    ensure!(group_id >= 0, "PublishAs requires a non-negative group ID");
    ensure!(
        void_type != 0,
        "PublishAs requires a verified empty Variant type"
    );
    let mode = 11u32;
    let mut bytes = vec![0; 56];
    bytes[20..24].copy_from_slice(&mode.to_le_bytes());
    bytes[32..36].copy_from_slice(&u32::from(is_publish).to_le_bytes());
    bytes[36..40].copy_from_slice(&u32::from(will_retry_on_conflict).to_le_bytes());
    bytes[40..44].copy_from_slice(&u32::from(allow_opening_new_place).to_le_bytes());
    bytes[44..48].copy_from_slice(&32u32.to_le_bytes());
    bytes.extend_from_slice(&universe_id.to_le_bytes());
    bytes.extend_from_slice(&place_id.to_le_bytes());
    bytes.extend_from_slice(&group_id.to_le_bytes());
    bytes.extend_from_slice(&void_type.to_le_bytes());
    Ok(FunctionInput { mode, bytes })
}

#[derive(Debug)]
pub(crate) struct FunctionFailure {
    pub code: u32,
    pub sent: Option<bool>,
    pub message: String,
}
impl std::fmt::Display for FunctionFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sent = match self.sent {
            Some(true) => "true",
            Some(false) => "false",
            None => "unknown",
        };
        write!(
            f,
            "Function call failed (0x{:X}; requestSent={sent}): {}",
            self.code, self.message
        )
    }
}
impl std::error::Error for FunctionFailure {}

/// `error` as one of a call that did not begin.
pub(crate) fn not_sent(error: anyhow::Error) -> anyhow::Error {
    if error.is::<FunctionFailure>() {
        return error;
    }
    FunctionFailure {
        code: 0xE413,
        sent: Some(false),
        message: format!("{error:#}"),
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn full_url_sends_only_the_validated_normalized_address() {
        for name in ["GetAsyncFullUrl", "PostAsyncFullUrl"] {
            let arguments = |raw: &str| {
                if name.starts_with("Post") {
                    vec![json!(raw), json!("")]
                } else {
                    vec![json!(raw)]
                }
            };
            for raw in [
                "https://www.roblox.com\\@other.example/",
                "https://www.roblox.com\\x",
                "https://www.roblox.com/@x",
                "https://www.roblox.com/\t",
                "https://www.roblox.com/\n",
                "https://www.roblox.com/\0",
                "https://www.roblox.com/a b",
                "https://www.roblox.com/\u{a0}",
            ] {
                assert!(
                    input("HttpRbxApiService", name, &arguments(raw)).is_err(),
                    "{name}: {raw:?}"
                );
            }
            let request = input(
                "HttpRbxApiService",
                name,
                &arguments("HTTPS://WWW.ROBLOX.COM:443/a/../b"),
            )
            .unwrap();
            assert_eq!(&request.bytes[56..], b"https://www.roblox.com/b");
            assert_eq!(
                u32::from_le_bytes(request.bytes[44..48].try_into().unwrap()) as usize,
                request.bytes.len() - 56
            );
        }
    }

    // The request the daemon encodes is the request the helper reads: the
    // proved layout and both arguments.
    #[cfg(windows)]
    #[test]
    fn helper_reads_the_yield_request_the_daemon_encodes() {
        let helper = |arguments: &[&str]| {
            let output = crate::tests::support::native_test("renium-functions-test")
                .args(arguments)
                .output()
                .expect("run the native function test");
            assert!(output.status.success(), "{arguments:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        let hex = |request: &FunctionInput| {
            request
                .bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let request = || {
            input(
                "HttpRbxApiService",
                "PostAsyncFullUrl",
                &[json!("https://apis.roblox.com/x"), json!("{}")],
            )
            .unwrap()
        };
        let layout: u32 = helper(&["--contract"]).parse().unwrap();
        assert_ne!(layout, 0);
        assert_eq!(helper(&["--decode", &hex(&request())]), "refused");
        let mut proved = request();
        proved.qualify_yield(|| Ok(layout)).unwrap();
        assert_eq!(
            helper(&["--decode", &hex(&proved)]),
            "mode=2 first=https://apis.roblox.com/x second={}"
        );
        let mut other = request();
        other.qualify_yield(|| Ok(layout ^ 4)).unwrap();
        assert_eq!(helper(&["--decode", &hex(&other)]), "refused");
    }

    #[cfg(windows)]
    #[test]
    fn native_yield_callbacks_return_errors_and_retire_after_timeout() {
        let output = crate::tests::support::native_test("renium-functions-test")
            .arg("--yield")
            .output()
            .expect("isolated yield ABI regression");
        assert!(
            output.status.success(),
            "renium-functions-test.exe --yield failed with {:?}\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn function_arguments_preserve_types_and_restrict_authenticated_destinations() {
        assert!(
            input(
                "DataModel",
                "GetFastFlag",
                &[json!("RemovePackageModificationPopupDialog")]
            )
            .is_err()
        );
        for url in [
            "https://roblox.com.evil.test/x",
            "http://apis.roblox.com/x",
            "https://user@apis.roblox.com/x",
            "https://apis.roblox.com:8443/x",
        ] {
            assert!(input("HttpRbxApiService", "GetAsyncFullUrl", &[json!(url)]).is_err());
        }
        assert!(
            input(
                "HttpRbxApiService",
                "GetAsyncFullUrl",
                &[json!("https://apis.roblox.com/x"), json!(-1)]
            )
            .is_err()
        );
        assert!(
            input(
                "HttpRbxApiService",
                "GetAsyncFullUrl",
                &[json!("https://apis.roblox.com/x"), json!("0")]
            )
            .is_err()
        );
        assert!(
            input(
                "HttpRbxApiService",
                "PostAsyncFullUrl",
                &[json!("https://apis.roblox.com/x"), json!({})]
            )
            .is_err()
        );
        let payload = input(
            "HttpRbxApiService",
            "PostAsyncFullUrl",
            &[
                json!("https://apis.roblox.com/x"),
                json!("{}"),
                json!(0),
                json!(0),
                json!(1),
            ],
        )
        .unwrap();
        assert_eq!(payload.mode, 2);
        assert_eq!(
            u32::from_le_bytes(payload.bytes[40..44].try_into().unwrap()),
            1
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_save_to_roblox_names_its_place_and_what_it_may_do() {
        let asked = |universe, place, group, kind| {
            publish_as_input(universe, place, group, true, false, true, kind)
        };
        let others = publish_as_input(7, 8, 9, false, true, false, 10);
        for (input, may) in [(asked(7, 8, 9, 10), [1, 0, 1]), (others, [0, 1, 0])] {
            let input = input.unwrap();
            let [mode, publish, retry, open, kinds] = [20, 32, 36, 40, 44]
                .map(|at| u32::from_le_bytes(input.bytes[at..at + 4].try_into().unwrap()));
            assert_eq!((input.mode, mode, kinds), (11, 11, 32));
            assert_eq!([publish, retry, open], may);
            let named = [7u64, 8, 9, 10].map(u64::to_le_bytes).concat();
            assert_eq!(input.bytes[56..], named);
        }
        for (universe, place, group, kind) in
            [(0, 8, 9, 10), (7, 0, 9, 10), (7, 8, -1, 10), (7, 8, 9, 0)]
        {
            assert!(asked(universe, place, group, kind).is_err());
        }
    }

    /// The helper in Studio reads the function, three numbers and how many
    /// bytes come after them.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn what_is_played_to_a_client_goes_to_its_function_with_its_numbers() {
        use GamepadAction::{Button, Stick, Trigger, Wait};
        let told = |(name, input): Played| {
            let number =
                |at: usize| i32::from_le_bytes(input.bytes[at..at + 4].try_into().unwrap());
            assert_eq!(number(20), input.mode as i32);
            assert_eq!(number(44) as usize, input.bytes.len() - 56);
            let after = input.bytes[56..].chunks(4);
            let after = after.map(|axis| f32::from_le_bytes(axis.try_into().unwrap()));
            (
                name,
                input.mode,
                [32, 36, 40].map(number),
                after.collect::<Vec<_>>(),
            )
        };
        let (pad, name) = (VIRTUAL_DEVICE_ID, "a control");
        let action = |action| told(gamepad_action(action).unwrap());
        let key = |at, down| {
            let name = "Space".to_owned();
            told(native_input(&NativeInput { code: 32, name, at }, down))
        };
        for (played, function, mode, numbers, axes) in [
            (
                told(gamepad_connection(true)),
                "HandleGamepadConnect",
                6,
                [pad, 0, 0],
                vec![],
            ),
            (
                told(gamepad_connection(false)),
                "HandleGamepadDisconnect",
                7,
                [pad, 0, 0],
                vec![],
            ),
            (
                action(Button {
                    name,
                    key_code: 1000,
                    pressed: true,
                }),
                "HandleGamepadButtonInput",
                8,
                [pad, 1000, 1],
                vec![],
            ),
            (
                action(Stick {
                    name,
                    key_code: 1016,
                    x: 0.5,
                    y: -1.0,
                }),
                "HandleGamepadAxisInput",
                9,
                [pad, 1016, 0],
                vec![0.5, -1.0, 0.0],
            ),
            (
                action(Trigger {
                    name,
                    key_code: 1007,
                    value: 0.25,
                }),
                "HandleGamepadAxisInput",
                9,
                [pad, 1007, 0],
                vec![0.0, 0.0, 0.25],
            ),
            (key(None, true), "SendKeyEvent", 12, [1, 32, 0], vec![]),
            (key(None, false), "SendKeyEvent", 12, [0, 32, 0], vec![]),
            (
                key(Some((7, 9)), true),
                "SendMouseButtonEvent",
                13,
                [7, 9, 65],
                vec![],
            ),
        ] {
            assert_eq!(played, (function, mode, numbers, axes));
        }
        assert!(gamepad_action(Wait { ms: 5 }).is_none());
        #[cfg(target_os = "macos")]
        for (name, mode) in [("PublishPackage", 14), ("SetPackageVersion", 15u32)] {
            let input = package_input(name, 0x1234);
            assert_eq!(input.mode, mode);
            assert_eq!(input.bytes[20..24], mode.to_le_bytes());
            assert_eq!(input.bytes[44..48], 8u32.to_le_bytes());
            assert_eq!(input.bytes[56..], 0x1234u64.to_le_bytes());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_post_goes_the_direct_way_or_the_one_that_yields() {
        let post = || post_input("https://apis.roblox.com/a", "application/json").unwrap();
        let plan = PostPlan {
            layout: 1,
            http_ctor: 2,
            http_post: 3,
            http_dtor: 4,
            status_error_vtable: 5,
            body_offset: 6,
            size_slot: 7,
            data_slot: 8,
            what_slot: 9,
        };
        let (mut direct, asked) = (post(), post().bytes);
        direct.attach_post_plan(&plan).unwrap();
        assert_eq!(direct.mode, 10);
        assert_eq!(direct.bytes[..52], asked[..52]);
        assert_eq!(direct.bytes[52..56], 1u32.to_le_bytes());
        let functions = [2u64, 3, 4, 5].map(u64::to_le_bytes).concat();
        let slots = [6u32, 7, 8, 9].map(u32::to_le_bytes).concat();
        assert_eq!(
            direct.bytes[56..],
            [&asked[56..], &functions, &slots].concat()
        );

        let mut yields = post();
        yields.downgrade_post_to_yield(3).unwrap();
        assert_eq!(yields.mode, 5);
        assert_eq!(yields.bytes[20..24], 5u32.to_le_bytes());
        assert_eq!(yields.bytes[52..56], 3u32.to_le_bytes());
        assert_eq!(yields.bytes[56..], asked[56..]);
        assert!(yields.attach_post_plan(&plan).is_err());
        assert!(yields.downgrade_post_to_yield(3).is_err());
    }

    #[test]
    fn a_post_takes_a_roblox_address_and_a_plain_content_type() {
        let multipart = "multipart/form-data; boundary=renium-1f";
        for (url, content_type) in [
            ("https://apis.roblox.com.example.test/x", multipart),
            ("http://apis.roblox.com/x", multipart),
            ("https://apis.roblox.com/x", ""),
            ("https://apis.roblox.com/x", "text/plain\r\nCookie: a=b"),
            ("https://apis.roblox.com/x", "text/pl\u{e4}in"),
        ] {
            assert!(
                post_input(url, content_type).is_err(),
                "{url} {content_type:?}"
            );
        }
        assert!(post_input("https://apis.roblox.com/x", &"a".repeat(256)).is_ok());
        assert!(post_input("https://apis.roblox.com/x", &"a".repeat(257)).is_err());
        let long = format!("https://apis.roblox.com/{}", "a".repeat(8 * 1024));
        assert!(post_input(&long, multipart).is_err());
        let request = post_input("HTTPS://APIS.ROBLOX.COM:443/assets/../x", multipart).unwrap();
        assert_eq!(request.mode, 10);
        assert_eq!(
            &request.bytes[56..],
            format!("https://apis.roblox.com/x{multipart}").as_bytes()
        );
        assert_eq!(request.bytes[32..44], [0; 12]);
        let declared = |items: Value| request.validate_enums(&json!({ "HttpRequestType": items }));
        declared(json!([0, 2])).unwrap();
        assert!(declared(json!([2])).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn native_calls_keep_their_receiver_and_refuse_a_replaced_function() {
        assert!(
            crate::tests::support::native_test("renium-functions-test")
                .status()
                .expect("run native function ABI regression")
                .success()
        );
    }
}
