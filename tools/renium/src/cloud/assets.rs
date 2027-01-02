use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::app::output::ensure_plugin_api_ok;
use crate::automation::Failure;
use crate::cloud::{API_ROOT, CloudAuth, agent, read_response};
use crate::studio::automation::studio_login::StudioLogin;
use crate::studio::bridge::{BridgeServer, BridgeTarget};
use crate::system::tools::unreachable;

mod batch;
pub(crate) mod named;
pub(crate) mod pictures;
mod staged;
pub(crate) use batch::{BatchOptions, kind_of, prepare_batch};
#[cfg_attr(not(windows), allow(unused_imports))]
pub(crate) use staged::{restage, staged_files};

const MAX_UPLOAD_BYTES: u64 = 20 * 1024 * 1024;

/// The code of a failure that came before the request left this computer.
const UNSENT: &str = "unsent";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ImageUpload {
    #[serde(alias = "imagePaths")]
    images: Vec<String>,
    user_id: Option<u64>,
    group_id: Option<u64>,
    name: Option<String>,
    #[serde(default)]
    description: String,
    #[serde(default = "default_key_env")]
    key_env: String,
    oauth_env: Option<String>,
    #[serde(default = "default_upload_wait")]
    wait_seconds: f64,
    via: Option<String>,
    batch: Option<batch::Batch>,
}

fn default_key_env() -> String {
    crate::cloud::transport::DEFAULT_KEY_ENV.to_string()
}

fn default_upload_wait() -> f64 {
    30.0
}

fn failure(code: &str, message: impl Into<String>, retry: bool, next: &str) -> Failure {
    Failure::new(code, message.into(), retry, next)
}

fn checked_response(
    result: Result<ureq::Response, ureq::Error>,
    auth: &CloudAuth,
    next: &str,
) -> Result<Value, Failure> {
    let response = match result {
        Ok(response) | Err(ureq::Error::Status(_, response)) => read_response(response)
            .map_err(|message| failure("cloud_http", message, false, next))?,
        Err(ureq::Error::Transport(error)) => {
            use ureq::ErrorKind::{BadHeader, ConnectionFailed, Dns, InvalidUrl};
            let unsent = matches!(
                error.kind(),
                BadHeader | ConnectionFailed | Dns | InvalidUrl
            );
            return Err(failure(
                if unsent { UNSENT } else { "cloud_http" },
                format!(
                    "Roblox request failed: {}",
                    super::transport::format_transport_error(&error, auth)
                ),
                next == "asset-search" && super::transport::transport_error_is_retryable(&error),
                next,
            ));
        }
    };
    if !(200..300).contains(&response.status) {
        let code = if matches!(response.status, 401 | 403) {
            "cloud_auth"
        } else {
            "cloud_http"
        };
        return Err(failure(
            code,
            format!(
                "Roblox returned HTTP {}: {}",
                response.status, response.body
            ),
            next == "asset-search" && matches!(response.status, 429 | 500..=599),
            next,
        ));
    }
    Ok(response.body)
}

/// Who is signed in to the open Studio.
fn studio_user_id(bridge: Option<&BridgeServer>) -> Result<u64, Failure> {
    let bridge = bridge.ok_or_else(|| {
        let text = "No Studio is open to say who is signed in; name the creator with --user ID or --group ID";
        failure("no_studio", text, false, "studios")
    })?;
    let result = bridge
        .call_for_target("getCreatorContext", json!({}), BridgeTarget::Edit)
        .map_err(|error| failure("no_studio", format!("{error:#}"), false, "studios"))?;
    ensure_plugin_api_ok(&result)
        .map_err(|error| failure("unsupported", format!("{error:#}"), false, "image-upload"))?;
    result
        .get("userId")
        .and_then(Value::as_u64)
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            failure(
                "unsupported",
                "Studio did not provide the signed-in creator user ID",
                false,
                "image-upload",
            )
        })
}

/// One page of the Creator Store.
pub(crate) fn search<'a>(
    query: impl Iterator<Item = (&'a str, &'a str)>,
) -> Result<Value, Failure> {
    let url = format!("{API_ROOT}/toolbox-service/v2/assets:search");
    let url = url::Url::parse_with_params(&url, query).expect("static Creator Store URL is valid");
    let body = checked_response(
        agent().get(url.as_str()).call(),
        &CloudAuth::Anonymous,
        "asset-search",
    )?;
    Ok(json!({
        "scope": "creator-store",
        "results": body.get("creatorStoreAssets").cloned().unwrap_or_else(|| body.clone()),
        "nextPageCursor": body.get("nextPageCursor").or_else(|| body.get("nextPageToken")).cloned(),
    }))
}

fn resolve_image_path(root: &Path, path: &str) -> PathBuf {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        path
    } else {
        root.join(path)
    }
}

fn image_type(bytes: &[u8], path: &str) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("image/png", "png"))
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(("image/jpeg", "jpg"))
    } else if bytes.starts_with(b"BM") {
        Some(("image/bmp", "bmp"))
    } else if path.to_ascii_lowercase().ends_with(".tga") {
        Some(("image/tga", "tga"))
    } else {
        None
    }
}

fn read_bounded(
    mut reader: impl Read,
    limit: u64,
    label: &str,
    next: &str,
) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            failure(
                "bad_req",
                format!("Failed to read {label}: {error}"),
                false,
                next,
            )
        })?;
    if bytes.len() as u64 > limit {
        return Err(failure(
            "bad_req",
            format!("{label} exceeds {} MiB", limit / 1024 / 1024),
            false,
            next,
        ));
    }
    Ok(bytes)
}

fn load_image(root: &Path, source: &str) -> Result<(Vec<u8>, String), Failure> {
    if source.starts_with("https://") || source.starts_with("http://") {
        let response = match agent().get(source).call() {
            Ok(response) => response,
            Err(ureq::Error::Status(status, _)) => {
                return Err(failure(
                    "cloud_http",
                    format!("Image download returned HTTP {status}: {source}"),
                    false,
                    "image-upload",
                ));
            }
            Err(ureq::Error::Transport(error)) => {
                return Err(failure(
                    "cloud_http",
                    format!("Failed to download {source}: {}", unreachable(&error)),
                    true,
                    "image-upload",
                ));
            }
        };
        let bytes = read_bounded(
            response.into_reader(),
            MAX_UPLOAD_BYTES,
            source,
            "image-upload",
        )?;
        return Ok((bytes, source.to_string()));
    }
    let path = resolve_image_path(root, source);
    let file = fs::File::open(&path).map_err(|error| {
        let path = path.display();
        failure(
            "bad_req",
            match error.kind() {
                std::io::ErrorKind::NotFound => format!("{path} not found"),
                _ => format!("Failed to open {path}: {error}"),
            },
            false,
            "image-upload",
        )
    })?;
    let bytes = read_bounded(
        file,
        MAX_UPLOAD_BYTES,
        &path.display().to_string(),
        "image-upload",
    )?;
    Ok((bytes, path.display().to_string()))
}

fn typed_image(
    root: &Path,
    source: &str,
) -> Result<(Vec<u8>, &'static str, &'static str), Failure> {
    let (bytes, label) = load_image(root, source)?;
    let (mime, extension) = image_type(&bytes, &label).ok_or_else(|| {
        failure(
            "bad_req",
            format!("{label} is not a supported PNG, JPEG, BMP, or TGA image"),
            false,
            "image-upload",
        )
    })?;
    Ok((bytes, mime, extension))
}

/// Refuses an image file that is missing or of another type, before an upload
/// looks for its Studio or its credential.
pub(crate) fn check_images(root: &Path, images: &[String]) -> Result<(), Failure> {
    images
        .iter()
        .filter(|source| !is_web(source))
        .try_for_each(|source| typed_image(root, source).map(drop))
}

pub(crate) fn multipart_body(
    metadata: &Value,
    name: &str,
    mime: &str,
    bytes: &[u8],
) -> (String, Vec<u8>) {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let boundary = format!("renium-{stamp:x}");
    let mut body = Vec::with_capacity(bytes.len() + 1024);
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"request\"\r\nContent-Type: application/json\r\n\r\n{metadata}\r\n").as_bytes());
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"fileContent\"; filename=\"{name}\"\r\nContent-Type: {mime}\r\n\r\n").as_bytes());
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (boundary, body)
}

fn operation_path(body: &Value) -> Option<&str> {
    body.get("path")
        .and_then(Value::as_str)
        .filter(|path| path.starts_with("operations/"))
}

/// Reads an address of Open Cloud's for an upload.
fn read_with(auth: &CloudAuth, url: &str) -> Result<Value, Failure> {
    let read = || auth.request("GET", url).call().map_err(Box::new);
    let answer = super::transport::patiently(true, read);
    checked_response(answer.map_err(|error| *error), auth, "image-upload")
}

/// How an upload reaches Roblox: with an Open Cloud credential, or without
/// one under the login of the connected Studio.
enum UploadRoute<'a> {
    OpenCloud(CloudAuth),
    Login(StudioLogin<'a>),
}

/// Whether a request that names no credential may go under the Studio login:
/// it asked for neither Open Cloud nor a key or token of its own, and no
/// default key is stored (`default_stored`), which it would have gone with.
fn login_allowed(request: &ImageUpload, default_stored: bool) -> bool {
    request.via.as_deref() != Some("open-cloud")
        && request.oauth_env.is_none()
        && request.key_env == crate::cloud::transport::DEFAULT_KEY_ENV
        && crate::cloud::keys::selected().is_none()
        && !default_stored
}

impl<'a> UploadRoute<'a> {
    fn choose(request: &ImageUpload, bridge: Option<&'a BridgeServer>) -> Result<Self, Failure> {
        let login = |reason: &str| {
            let refused = |error: String| {
                let hint = if request.via.as_deref() == Some("login") {
                    "; open Studio with `rbx ro` or pass `--key NAME` for Open Cloud upload"
                } else {
                    ""
                };
                let text =
                    format!("{reason} the upload goes under the Studio login: {error}{hint}");
                failure("cloud_auth", text, false, "image-upload")
            };
            let bridge = bridge.ok_or_else(|| refused("no Studio is connected".into()))?;
            StudioLogin::connect(bridge)
                .map(Self::Login)
                .map_err(|error| refused(format!("{error:#}")))
        };
        if request.via.as_deref() == Some("login") {
            return login("As asked,");
        }
        match CloudAuth::from_env(
            false,
            &request.key_env,
            request.oauth_env.as_deref(),
            "image-upload",
        ) {
            Ok(auth) => Ok(Self::OpenCloud(auth)),
            Err(missing)
                if bridge.is_some()
                    && login_allowed(request, crate::cloud::keys::default_stored()) =>
            {
                login(&format!("{}; without a key", missing.0.m))
            }
            Err(missing) => Err(missing),
        }
    }

    /// Sends one multipart upload and returns what Roblox answered.
    fn create(&self, boundary: &str, body: &[u8]) -> Result<Value, Failure> {
        let content_type = format!("multipart/form-data; boundary={boundary}");
        match self {
            Self::OpenCloud(auth) => {
                let created = super::transport::patiently(false, || {
                    auth.request("POST", &format!("{API_ROOT}/assets/v1/assets"))
                        .set("Content-Type", &content_type)
                        .send_bytes(body)
                        .map_err(Box::new)
                });
                checked_response(created.map_err(|error| *error), auth, "image-upload")
            }
            Self::Login(login) => login_answer(login.post(
                &format!("{API_ROOT}/assets/user-auth/v1/assets"),
                &content_type,
                body,
            )),
        }
    }

    /// Reads the upload operation `id`.
    fn operation(&self, id: &str) -> Result<Value, Failure> {
        match self {
            Self::OpenCloud(auth) => {
                read_with(auth, &format!("{API_ROOT}/assets/v1/operations/{id}"))
            }
            Self::Login(login) => {
                login_answer(login.get(&format!("{API_ROOT}/assets/user-auth/v1/operations/{id}")))
            }
        }
    }

    /// The wait between two reads of an operation; a read under the Studio
    /// login is a task on Studio's main thread.
    fn poll(&self) -> Duration {
        match self {
            Self::OpenCloud(_) => Duration::from_millis(200),
            Self::Login(_) => Duration::from_secs(1),
        }
    }

    /// Puts the route, the creator and the credential's name in front of
    /// what Roblox answered: a refusal such as "User is moderated" names none
    /// of them.
    fn refusal(&self, refusal: Failure, creator: &str) -> Failure {
        let stored = if matches!(self, Self::OpenCloud(_)) && refusal.0.c == "cloud_auth" {
            stored_key_names()
        } else {
            Vec::new()
        };
        self.refusal_with_keys(refusal, creator, &stored)
    }

    fn refusal_with_keys(
        &self,
        mut refusal: Failure,
        creator: &str,
        stored_keys: &[String],
    ) -> Failure {
        refusal.0.m = match self {
            Self::OpenCloud(auth) => format_open_cloud_refusal(
                creator,
                auth.name(),
                &refusal.0.m,
                &refusal.0.c,
                stored_keys,
            ),
            Self::Login(_) => format!(
                "Upload for {creator} under the Studio login: {}",
                refusal.0.m
            ),
        };
        refusal
    }
}

pub(super) fn stored_key_names() -> Vec<String> {
    crate::cloud::keys::list()
        .ok()
        .and_then(|value| value.get("keys")?.as_array().cloned())
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("name")?.as_str().map(str::to_string))
        .collect()
}

fn format_open_cloud_refusal(
    creator: &str,
    auth_name: &str,
    message: &str,
    code: &str,
    stored_keys: &[String],
) -> String {
    let base = format!("Open Cloud upload for {creator} with {auth_name}: {message}");
    if code != "cloud_auth" {
        return base;
    }
    let used_stored = auth_name
        .strip_prefix("the stored default key ")
        .or_else(|| auth_name.strip_prefix("the stored key "));
    let alternatives: Vec<&str> = stored_keys
        .iter()
        .map(String::as_str)
        .filter(|name| Some(*name) != used_stored)
        .collect();
    if alternatives.is_empty() {
        return base;
    }
    format!(
        "{base}; pass `--key NAME` to use another stored key (available: {})",
        alternatives.join(", ")
    )
}

/// The JSON a request under the Studio login was answered with.
fn login_answer(answer: anyhow::Result<String>) -> Result<Value, Failure> {
    let text = answer.map_err(|error| {
        let message = format!("{error:#}");
        let code = if message.contains("HTTP 401") || message.contains("HTTP 403") {
            "cloud_auth"
        } else if error
            .downcast_ref::<crate::studio::native::serializer::FunctionFailure>()
            .is_some_and(|failure| failure.sent == Some(false))
        {
            UNSENT
        } else {
            "cloud_http"
        };
        failure(code, message, false, "image-upload")
    })?;
    serde_json::from_str(&text).map_err(|_| {
        failure(
            "cloud_http",
            format!("Roblox answered with text that is not JSON: {text}"),
            false,
            "image-upload",
        )
    })
}

fn wait_for_upload(
    path: &str,
    route: &UploadRoute<'_>,
    wait_seconds: f64,
) -> Result<Value, Failure> {
    let operation_id = path.trim_start_matches("operations/");
    let deadline = Instant::now() + Duration::from_secs_f64(wait_seconds.clamp(0.0, 120.0));
    loop {
        let operation = route.operation(operation_id)?;
        if operation.get("done").and_then(Value::as_bool) == Some(true) {
            if let Some(error) = operation.get("error") {
                return Err(failure(
                    "rejected",
                    format!("Roblox rejected the image: {error}"),
                    false,
                    "image-upload",
                ));
            }
            return Ok(operation);
        }
        if Instant::now() >= deadline {
            return Ok(operation);
        }
        thread::sleep(route.poll());
    }
}

pub(crate) fn upload(
    root: &Path,
    parameters: &Value,
    bridge: Option<&BridgeServer>,
) -> Result<Value, Failure> {
    // A request that came through the daemon carries how the command line
    // reaches Studio.
    let mut parameters = parameters.clone();
    if let Some(options) = parameters.as_object_mut() {
        options.remove("bridgePorts");
        options.remove("bridgeWaitSeconds");
    }
    let mut request: ImageUpload = serde_json::from_value(parameters).map_err(|error| {
        failure(
            "bad_req",
            format!("Invalid image-upload payload: {error}"),
            false,
            "image-upload",
        )
    })?;
    if let Some(batch) = &mut request.batch {
        batch.name_creators(|| studio_user_id(bridge))?;
    }
    if let Some(batch) = &request.batch {
        let route = UploadRoute::choose(&request, bridge)?;
        return batch
            .run(root, &route, request.wait_seconds)
            .map_err(|e| failure("asset_batch", format!("{e:#}"), false, "iu --manifest FILE"));
    }
    if request.images.is_empty() || request.images.len() > 20 {
        return Err(failure(
            "bad_req",
            "image-upload requires 1 through 20 images",
            false,
            "image-upload",
        ));
    }
    if request.user_id.is_some() && request.group_id.is_some() {
        return Err(failure(
            "bad_req",
            "image-upload accepts either userId or groupId, not both",
            false,
            "image-upload",
        ));
    }
    if !request.wait_seconds.is_finite() || request.wait_seconds < 0.0 {
        return Err(failure(
            "bad_req",
            "image-upload waitSeconds must be a non-negative finite number",
            false,
            "image-upload",
        ));
    }
    check_images(root, &request.images)?;
    let (creator, creator_name) = if let Some(group_id) = request.group_id.filter(|id| *id > 0) {
        (
            json!({ "groupId": group_id.to_string() }),
            format!("group {group_id}"),
        )
    } else {
        let user_id = match request.user_id.filter(|id| *id > 0) {
            Some(id) => id,
            None => studio_user_id(bridge)?,
        };
        (
            json!({ "userId": user_id.to_string() }),
            format!("user {user_id}"),
        )
    };
    let route = UploadRoute::choose(&request, bridge)?;
    let refused = |refusal| route.refusal(refusal, &creator_name);
    upload_images_with(&request.images, |index, source| {
        let (bytes, mime, extension) = typed_image(root, source)?;
        let display_name = request
            .name
            .as_deref()
            .map(|name| {
                if request.images.len() == 1 {
                    name.to_string()
                } else {
                    format!("{name} {}", index + 1)
                }
            })
            .unwrap_or_else(|| format!("Renium image {}", index + 1));
        let metadata = json!({
            "assetType": "Image",
            "displayName": display_name,
            "description": request.description,
            "creationContext": { "creator": creator },
        });
        let filename = format!("image-{}.{}", index + 1, extension);
        let (boundary, body) = multipart_body(&metadata, &filename, mime, &bytes);
        let created = route.create(&boundary, &body).map_err(refused)?;
        Ok(match operation_path(&created) {
            Some(path) => wait_for_upload(path, &route, request.wait_seconds).map_err(refused)?,
            None => created,
        })
    })
}

fn upload_images_with<F>(images: &[String], mut send: F) -> Result<Value, Failure>
where
    F: FnMut(usize, &str) -> Result<Value, Failure>,
{
    let total = images.len();
    let mut results = Vec::with_capacity(total);
    let mut failures: Vec<(usize, &str, Failure)> = Vec::new();
    for (index, source) in images.iter().enumerate() {
        match send(index, source) {
            Ok(operation) => {
                let asset_id = operation
                    .pointer("/response/assetId")
                    .or_else(|| operation.get("assetId"))
                    .cloned();
                let asset_id_text = asset_id.as_ref().and_then(|id| {
                    id.as_str()
                        .map(str::to_string)
                        .or_else(|| id.as_u64().map(|id| id.to_string()))
                });
                let mut entry = json!({
                    "source": source,
                    "assetId": asset_id,
                    "uri": asset_id_text.map(|id| format!("rbxassetid://{id}")),
                    "operation": operation,
                });
                if entry["operation"]["done"] == false
                    && let Some(id) = entry["operation"]
                        .get("operationId")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            operation_path(&entry["operation"])
                                .map(|p| p.trim_start_matches("operations/"))
                        })
                {
                    entry["next"] = json!(format!("rbx oc asset operation {id} --wait"));
                }
                if total > 1 {
                    entry["ok"] = Value::Bool(true);
                }
                results.push(entry);
            }
            Err(refusal) => {
                results.push(json!({
                    "source": source,
                    "ok": false,
                    "code": refusal.0.c,
                    "error": refusal.0.m,
                }));
                failures.push((index, source.as_str(), refusal));
            }
        }
    }
    if failures.is_empty() {
        return Ok(json!({ "images": results }));
    }
    if total == 1 {
        return Err(failures.into_iter().next().unwrap().2);
    }
    let uploaded = total - failures.len();
    let reasons = failures
        .iter()
        .map(|(index, source, refusal)| format!("Image {} ({source}): {}", index + 1, refusal.0.m))
        .collect::<Vec<_>>()
        .join("; ");
    let code = failures[0].2.0.c.clone();
    Err(failure(
        &code,
        format!(
            "{} of {total} images refused ({uploaded} uploaded): {reasons}",
            failures.len()
        ),
        false,
        "image-upload",
    )
    .detail(json!({ "images": results })))
}

#[test]
fn each_image_of_several_says_whether_it_went_up() {
    let send = |index: usize, _: &str| match index {
        1 => Err(failure("cloud_http", "moderated", false, "image-upload")),
        _ => Ok(json!({ "assetId": "7" })),
    };
    let images = ["a.png", "b.png"].map(String::from);
    let refused = upload_images_with(&images, send).unwrap_err().0;
    let told = refused.d.unwrap();
    assert_eq!(told["images"][0]["ok"], true, "{told}");
    assert_eq!(
        told["images"][1],
        json!({ "source": "b.png", "ok": false, "code": "cloud_http", "error": "moderated" })
    );
    let one = upload_images_with(&images[..1], send).ok().unwrap();
    assert!(one["images"][0].get("ok").is_none(), "{one}");
}

fn is_web(source: &str) -> bool {
    source.starts_with("https://") || source.starts_with("http://")
}

/// Whether an upload says for whom it is; else it is for who is signed in to
/// Studio.
pub(crate) fn names_creator(parameters: &Value) -> bool {
    let named = |of: &Value| !of["userId"].is_null() || !of["groupId"].is_null();
    let files = parameters["batch"]["files"].as_array();
    named(parameters) || files.is_some_and(|files| files.iter().all(named))
}

pub(crate) fn studio_upload(parameters: &Value) -> bool {
    let Some(images) = parameters
        .get("images")
        .or_else(|| parameters.get("imagePaths"))
        .and_then(Value::as_array)
    else {
        return false;
    };
    // The command line sends every option, the unset ones as null.
    let unset = |name: &str| parameters.get(name).is_none_or(Value::is_null);
    parameters.get("via").and_then(Value::as_str) != Some("open-cloud")
        && unset("batch")
        && unset("userId")
        && unset("groupId")
        && images
            .iter()
            .all(|source| source.as_str().is_some_and(is_web))
}

#[test]
fn only_a_request_that_names_no_credential_may_use_the_studio_login() {
    let request = |options: Value| {
        let mut request = json!({ "images": ["a.png"] });
        request
            .as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        serde_json::from_value::<ImageUpload>(request).unwrap()
    };
    assert!(login_allowed(&request(json!({})), false));
    assert!(login_allowed(
        &request(json!({ "groupId": 7, "keyEnv": "ROBLOX_API_KEY" })),
        false
    ));
    assert!(
        !login_allowed(&request(json!({})), true),
        "a stored default key that could not be read"
    );
    for named in [
        json!({ "via": "open-cloud" }),
        json!({ "oauthEnv": "TOKEN" }),
        json!({ "keyEnv": "OTHER_KEY" }),
    ] {
        assert!(!login_allowed(&request(named.clone()), false), "{named}");
    }
    // With a Studio connection at hand, a request that names its own key
    // fails on that key; only one that asks for the login reaches for it.
    let bridge = crate::studio::bridge::routing_tests::fixture();
    let refused = |options: Value, bridge: Option<&BridgeServer>| {
        UploadRoute::choose(&request(options), bridge)
            .err()
            .map(|refusal| refusal.0.m)
            .unwrap_or_default()
    };
    let own = refused(
        json!({ "keyEnv": "RENIUM_TEST_NO_SUCH_KEY" }),
        Some(&bridge),
    );
    assert!(own.contains("RENIUM_TEST_NO_SUCH_KEY is not set"), "{own}");
    assert!(!own.contains("Studio login"), "{own}");
    let asked = refused(json!({ "via": "login" }), None);
    assert!(
        asked.contains("under the Studio login: no Studio is connected"),
        "{asked}"
    );
    let stores = crate::tests::support::temp_dir("upload-keys");
    let store = stores.join("keys.json");
    assert!(!crate::cloud::keys::default_stored_in(&store));
    std::fs::write(&store, "not a store").unwrap();
    assert!(crate::cloud::keys::default_stored_in(&store));
    let _ = std::fs::remove_dir_all(stores);
    let created = login_answer(Ok(r#"{"path":"operations/1"}"#.into())).ok();
    assert_eq!(created, Some(json!({ "path": "operations/1" })));
    for answer in [
        Ok("<html>".to_string()),
        Err(anyhow::anyhow!("Roblox answered HTTP 400")),
    ] {
        assert_eq!(login_answer(answer).unwrap_err().0.c, "cloud_http");
    }
    let unprepared = crate::studio::native::serializer::not_sent(anyhow::anyhow!("no place"));
    assert_eq!(login_answer(Err(unprepared)).unwrap_err().0.c, UNSENT);
}

/// Without any key an upload goes under the login of its Studio; where a
/// default key is stored that cannot be read, it was meant to go with that.
#[test]
fn an_upload_without_a_key_goes_under_the_login_where_no_default_key_is_stored() {
    if !crate::tests::support::runs_for_a_new_user(
        "cloud::assets::an_upload_without_a_key_goes_under_the_login_where_no_default_key_is_stored",
    ) {
        return;
    }
    let bridge = crate::studio::bridge::routing_tests::fixture();
    let request = serde_json::from_value::<ImageUpload>(json!({ "images": ["a.png"] })).unwrap();
    let refused = || {
        UploadRoute::choose(&request, Some(&bridge))
            .err()
            .unwrap()
            .0
            .m
    };
    let login = "without a key the upload goes under the Studio login";
    let told = refused();
    assert!(told.contains(login), "{told}");

    let store = crate::app::update::lifecycle_state_dir()
        .unwrap()
        .join(crate::cloud::keys::KEYS_FILE);
    std::fs::create_dir_all(store.parent().unwrap()).unwrap();
    std::fs::write(&store, "not a store").unwrap();
    let told = refused();
    assert!(!told.contains(login), "{told}");
}

/// Whether an upload request finds an Open Cloud credential where it runs;
/// without one it goes to the daemon, for the login of its Studio.
pub(crate) fn has_credential(key_env: &str, oauth_env: Option<&str>) -> bool {
    CloudAuth::from_env(false, key_env, oauth_env, "image-upload").is_ok()
}
