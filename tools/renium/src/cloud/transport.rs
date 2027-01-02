use std::env;
use std::fs::{self};
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::automation::Failure;
use crate::system::files::atomic_write_file;
use crate::system::tools::unreachable;

pub(crate) const API_ROOT: &str = "https://apis.roblox.com";
pub(crate) const DEFAULT_KEY_ENV: &str = "ROBLOX_API_KEY";
const MAX_BODY_BYTES: u64 = 5 * 1024 * 1024;
const MAX_MULTIPART_FILE_BYTES: u64 = 100 * 1024 * 1024;
const MAX_RAW_FILE_BYTES: u64 = 200 * 1024 * 1024;
const RETRIES: u32 = 3;
static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
static KEYED_AGENT: OnceLock<ureq::Agent> = OnceLock::new();

#[derive(Clone, Copy, Default)]
pub(crate) struct CloudIdentity {
    pub(crate) game_id: Option<i64>,
    pub(crate) place_id: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CloudBatch {
    #[serde(default = "default_key_env")]
    key_env: String,
    oauth_env: Option<String>,
    #[serde(default)]
    anonymous: bool,
    requests: Vec<CloudRequest>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CloudRequest {
    id: Option<Value>,
    method: String,
    path: String,
    #[serde(default)]
    path_params: Map<String, Value>,
    #[serde(default)]
    query: Map<String, Value>,
    body: Option<Value>,
    #[serde(default)]
    form: Map<String, Value>,
    #[serde(default)]
    json_parts: Map<String, Value>,
    #[serde(default)]
    files: Map<String, Value>,
    #[serde(default)]
    url_encoded: Map<String, Value>,
    raw_file: Option<String>,
    content_type: Option<String>,
    output_file: Option<String>,
    #[serde(default)]
    headers: Map<String, Value>,
    if_match: Option<String>,
    if_none_match: Option<String>,
    timeout_seconds: Option<u64>,
}

pub(crate) struct CloudResponse {
    pub(crate) status: u16,
    pub(crate) headers: Map<String, Value>,
    pub(crate) body: Value,
}

pub(crate) enum CloudAuth {
    Anonymous,
    ApiKey {
        secret: String,
        name: String,
    },
    OAuth {
        token: String,
        name: String,
    },
    /// Studio sends the request, with what the user allows an agent there.
    Studio,
}

impl CloudAuth {
    pub(crate) fn from_env(
        anonymous: bool,
        key_env: &str,
        oauth_env: Option<&str>,
        next: &str,
    ) -> Result<Self, Failure> {
        if anonymous && oauth_env.is_some() {
            return Err(Failure::new(
                "bad_req",
                "Use either anonymous access or OAuth, not both",
                false,
                next,
            ));
        }
        if anonymous {
            Ok(Self::Anonymous)
        } else if let Some(oauth_env) = oauth_env {
            Ok(Self::OAuth {
                token: required_secret(oauth_env, next)?,
                name: format!("the OAuth token in {oauth_env}"),
            })
        } else {
            match api_key(key_env, next)? {
                Some((secret, name)) => Ok(Self::ApiKey { secret, name }),
                None if super::studio::offered() => Ok(Self::Studio),
                None => Err(no_key(key_env, next)),
            }
        }
    }

    /// A request with the credential, for the address it names and no other:
    /// where that one points elsewhere, `follow` goes.
    pub(crate) fn request(&self, method: &str, url: &str) -> ureq::Request {
        let keyed = KEYED_AGENT.get_or_init(|| agent_builder().redirects(0).build());
        let request = keyed.request(method, url);
        match self {
            Self::Anonymous | Self::Studio => request,
            Self::ApiKey { secret, .. } => request.set("x-api-key", secret),
            Self::OAuth { token, .. } => request.set("Authorization", &format!("Bearer {token}")),
        }
    }

    /// What is where a read was sent on to, asked for without the credential.
    pub(crate) fn follow(
        method: &str,
        answer: Result<ureq::Response, ureq::Error>,
    ) -> Result<ureq::Response, Box<ureq::Error>> {
        let answer = answer.map_err(Box::new)?;
        let moved = matches!(answer.status(), 301 | 302 | 303 | 307 | 308);
        let to = answer.header("location").filter(|_| moved);
        let from = url::Url::parse(answer.get_url()).ok();
        match to.and_then(|to| from?.join(to).ok()) {
            Some(to) => agent()
                .request(method, to.as_str())
                .call()
                .map_err(Box::new),
            None => Ok(answer),
        }
    }

    /// What the credential goes by, never its value: a stored key's name or
    /// the environment variable it was read from.
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Anonymous => "no credential",
            Self::Studio => "the permissions of the open Studio",
            Self::ApiKey { name, .. } | Self::OAuth { name, .. } => name,
        }
    }

    fn secret(&self) -> Option<&str> {
        match self {
            Self::Anonymous | Self::Studio => None,
            Self::ApiKey { secret, .. } => Some(secret.as_str()),
            Self::OAuth { token, .. } => Some(token.as_str()),
        }
    }
}

pub(crate) fn transport_error_is_retryable(error: &ureq::Transport) -> bool {
    !matches!(
        error.kind(),
        ureq::ErrorKind::BadHeader | ureq::ErrorKind::InvalidUrl | ureq::ErrorKind::UnknownScheme
    )
}

pub(crate) fn format_transport_error(error: &ureq::Transport, auth: &CloudAuth) -> String {
    if error.kind() == ureq::ErrorKind::BadHeader {
        return match auth {
            CloudAuth::Anonymous => {
                "Bad Header: invalid request header (check custom headers for non-ASCII or control characters)".to_string()
            }
            _ => format!(
                "Bad Header: invalid request header (check {} or custom headers for non-ASCII or control characters)",
                auth.name()
            ),
        };
    }
    let mut text = unreachable(error);
    if let Some(secret) = auth.secret() {
        let cleaned = super::keys::clean_secret(secret);
        for candidate in [secret, cleaned] {
            if !candidate.is_empty() && text.contains(candidate) {
                text = text.replace(candidate, "[REDACTED]");
            }
        }
    }
    text
}

fn default_key_env() -> String {
    DEFAULT_KEY_ENV.to_string()
}

fn agent_builder() -> ureq::AgentBuilder {
    crate::system::tools::web()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(30))
        .timeout_write(Duration::from_secs(30))
}

pub(crate) fn agent() -> &'static ureq::Agent {
    AGENT.get_or_init(|| agent_builder().build())
}

/// An API key's secret and the name it goes by. `--key NAME` wins, then the
/// environment variable, then the stored default key, so a key added once
/// with `rbx oc key add` works from any shell. `None` where there is no key.
fn api_key(env_name: &str, next: &str) -> Result<Option<(String, String)>, Failure> {
    let stored = |name: Option<&str>| {
        super::keys::secret(name)
            .map_err(|error| Failure::new("cloud_auth", format!("{error:#}"), false, next))
    };
    if let Some(name) = super::keys::selected() {
        let (name, secret) = stored(Some(&name))?.ok_or_else(|| {
            Failure::new(
                "cloud_auth",
                format!("No stored key named {name}"),
                false,
                next,
            )
        })?;
        return Ok(Some((secret, format!("the stored key {name}"))));
    }
    if let Some(value) = environment_value(env_name)
        .map(|value| super::keys::clean_secret(&value).to_string())
        .filter(|value| !value.is_empty())
    {
        return Ok(Some((value, format!("the key in {env_name}"))));
    }
    // A caller that names its own variable chose that key; never substitute the
    // stored default, which may reach other experiences.
    if env_name != DEFAULT_KEY_ENV {
        return Err(Failure::new(
            "cloud_auth",
            format!("No Open Cloud API key: {env_name} is not set"),
            false,
            next,
        ));
    }
    let stored = stored(None)?;
    Ok(stored.map(|(name, secret)| (secret, format!("the stored default key {name}"))))
}

fn no_key(env_name: &str, next: &str) -> Failure {
    Failure::new(
        "cloud_auth",
        format!(
            "No Open Cloud API key: {env_name} is not set and no key is stored; add one with `rbx oc key add NAME`"
        ),
        false,
        next,
    )
}

/// Whether `rbx oc` has to do without an API key.
pub(super) fn keyless(key_env: &str) -> bool {
    matches!(api_key(key_env, "cloud"), Ok(None))
}

/// A public Roblox endpoint (no credentials), parsed as JSON.
pub(crate) fn fetch_public_json(url: &str, next: &str) -> Result<Value, Failure> {
    let response = match patiently(false, || agent().get(url).call().map_err(Box::new)) {
        Ok(response) => response,
        Err(error) => match *error {
            ureq::Error::Status(_, response) => response,
            ureq::Error::Transport(error) => {
                return Err(Failure::new("cloud_http", unreachable(&error), true, next));
            }
        },
    };
    let response = read_response(response)
        .map_err(|message| Failure::new("cloud_http", message, false, next))?;
    if !(200..300).contains(&response.status) {
        return Err(Failure::new(
            "cloud_http",
            format!("{url} returned HTTP {}", response.status),
            false,
            next,
        )
        .detail(json!({ "status": response.status, "body": response.body })));
    }
    Ok(response.body)
}

/// Writes what a download location holds to a file and returns its size. A
/// download that breaks off leaves the file as it was.
pub(crate) fn download_to_file(url: &str, path: &Path, next: &str) -> Result<u64, Failure> {
    // Whoever has what follows the `?` can download the file.
    let shown = url.split('?').next().unwrap_or(url);
    let failed = |reason: String| {
        let text = format!("The download from {shown} failed: {reason}");
        Failure::new("cloud_http", text, true, next)
    };
    let download = || {
        let response = patiently(true, || agent().get(url).call().map_err(Box::new));
        let response = response.map_err(|error| match *error {
            ureq::Error::Status(status, _) => failed(format!("HTTP {status}")),
            ureq::Error::Transport(error) => failed(unreachable(&error)),
        })?;
        Ok(read_response_bytes(response, MAX_RAW_FILE_BYTES))
    };
    let bytes = match download()? {
        Ok(bytes) => bytes,
        Err(_) => download()?.map_err(failed)?,
    };
    atomic_write_file(path, &bytes).map_err(|error| {
        let text = format!("Failed to write {}: {error}", path.display());
        Failure::new("io", text, false, next)
    })?;
    Ok(bytes.len() as u64)
}

fn required_secret(env_name: &str, next: &str) -> Result<String, Failure> {
    let value = environment_value(env_name).ok_or_else(|| {
        Failure::new(
            "cloud_auth",
            format!("{env_name} is not set in this process environment"),
            false,
            next,
        )
    })?;
    let cleaned = super::keys::clean_secret(&value);
    if cleaned.is_empty() {
        return Err(Failure::new(
            "cloud_auth",
            format!("{env_name} is empty"),
            false,
            next,
        ));
    }
    Ok(cleaned.to_string())
}

fn environment_value(name: &str) -> Option<String> {
    env::var(name).ok().or_else(|| user_environment_value(name))
}

#[cfg(not(windows))]
fn user_environment_value(_name: &str) -> Option<String> {
    None
}

#[cfg(windows)]
fn user_environment_value(name: &str) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
    };

    if name.contains('\0') {
        return None;
    }
    let subkey = std::ffi::OsStr::new("Environment")
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let name = std::ffi::OsStr::new(name)
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let mut bytes = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            flags,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    if status != ERROR_SUCCESS || bytes < 2 {
        return None;
    }
    let mut value = vec![0_u16; bytes as usize / 2];
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            flags,
            std::ptr::null_mut(),
            value.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let end = value
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(value.len());
    String::from_utf16(&value[..end]).ok()
}

pub(crate) fn execute_with_identity(
    identity: CloudIdentity,
    parameters: &Value,
) -> Result<Value, Failure> {
    let batch: CloudBatch = serde_json::from_value(parameters.clone()).map_err(|error| {
        Failure::new(
            "bad_req",
            format!("The batch is not as `rbx oc batch --help` shows it: {error}"),
            false,
            "cloud",
        )
    })?;
    if batch.requests.is_empty() {
        return Err(Failure::new(
            "bad_req",
            "The batch has no requests",
            false,
            "cloud",
        ));
    }
    // A wrong address is told before a missing key.
    for request in &batch.requests {
        address(identity, request)?;
    }
    // Only Open Cloud itself is asked with a credential, so the public addresses
    // of Roblox need none.
    let public = |request: &CloudRequest| split_host(request.path.trim()).0 != API_ROOT;
    let auth = CloudAuth::from_env(
        batch.anonymous || batch.requests.iter().all(public),
        &batch.key_env,
        batch.oauth_env.as_deref(),
        "cloud",
    )?;
    let total = batch.requests.len();
    let mut responses = Vec::with_capacity(total);
    for request in &batch.requests {
        match execute_request(identity, &auth, request) {
            Ok(response) => responses.push(response),
            Err(failure) if total == 1 => return Err(failure),
            Err(Failure(mut error)) => {
                let (at, method, path) = (responses.len() + 1, &request.method, &request.path);
                error.m = format!("Request {at} of {total}, {method} {path}: {}", error.m);
                error.d.get_or_insert_default()["responses"] = json!(responses);
                return Err(Failure(error));
            }
        }
    }
    Ok(json!({ "responses": responses }))
}

pub(crate) fn execute_one(
    identity: CloudIdentity,
    key_env: &str,
    oauth_env: Option<&str>,
    anonymous: bool,
    request: Value,
) -> Result<Value, Failure> {
    let result = execute_with_identity(
        identity,
        &json!({
            "keyEnv": key_env,
            "oauthEnv": oauth_env,
            "anonymous": anonymous,
            "requests": [request],
        }),
    )?;
    result
        .get("responses")
        .and_then(Value::as_array)
        .and_then(|responses| responses.first())
        .cloned()
        .ok_or_else(|| {
            Failure::new(
                "cloud_http",
                "Open Cloud returned no response",
                false,
                "cloud",
            )
        })
}

/// One request with credentials resolved once by the caller, for commands that
/// send many requests in a row.
pub(crate) fn execute_authorized(
    identity: CloudIdentity,
    auth: &CloudAuth,
    request: Value,
) -> Result<Value, Failure> {
    let request: CloudRequest = serde_json::from_value(request).map_err(|error| {
        Failure::new(
            "bad_req",
            format!("Invalid cloud request: {error}"),
            false,
            "cloud",
        )
    })?;
    execute_request(identity, auth, &request)
}

pub(crate) fn introspect_key(key_env: &str) -> Result<Value, Failure> {
    let (key, name) = api_key(key_env, "cloud key")?.ok_or_else(|| no_key(key_env, "cloud key"))?;
    let auth = CloudAuth::ApiKey {
        secret: key.clone(),
        name,
    };
    let result = agent()
        .post(&format!("{API_ROOT}/api-keys/v1/introspect"))
        .send_json(json!({ "apiKey": key }));
    let response = match result {
        Ok(response) | Err(ureq::Error::Status(_, response)) => read_response(response)
            .map_err(|message| Failure::new("cloud_http", message, false, "cloud key"))?,
        Err(ureq::Error::Transport(error)) => {
            return Err(Failure::new(
                "cloud_http",
                format!(
                    "Open Cloud key introspection failed: {}",
                    format_transport_error(&error, &auth)
                ),
                transport_error_is_retryable(&error),
                "cloud key",
            ));
        }
    };
    if !(200..300).contains(&response.status) {
        return Err(Failure::new(
            "cloud_auth",
            format!(
                "Open Cloud key introspection returned HTTP {}",
                response.status
            ),
            false,
            "cloud key",
        )
        .detail(json!({ "status": response.status, "body": response.body })));
    }
    Ok(response.body)
}

fn execute_request(
    identity: CloudIdentity,
    auth: &CloudAuth,
    request: &CloudRequest,
) -> Result<Value, Failure> {
    let method = request.method.trim().to_ascii_uppercase();
    if !matches!(
        method.as_str(),
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE"
    ) {
        return Err(bad_request(format!("Unsupported method {method}")));
    }
    let (host, path) = address(identity, request)?;
    let auth = match takes_credential(host, &path) {
        true => auth,
        false => &CloudAuth::Anonymous,
    };
    let mut url = url::Url::parse(&format!("{host}{path}"))
        .map_err(|error| bad_request(format!("Invalid path: {error}")))?;
    {
        let mut pairs = url.query_pairs_mut();
        for (name, value) in &request.query {
            for value in query_values(name, value).map_err(bad_request)? {
                pairs.append_pair(name, &value);
            }
        }
    }
    let has_multipart =
        !request.form.is_empty() || !request.json_parts.is_empty() || !request.files.is_empty();
    let body_count = usize::from(request.body.is_some())
        + usize::from(has_multipart)
        + usize::from(!request.url_encoded.is_empty())
        + usize::from(request.raw_file.is_some());
    if body_count > 1 {
        return Err(bad_request(
            "The request has more than one body".to_string(),
        ));
    }
    if request.content_type.is_some()
        && request.raw_file.is_none()
        && request.body.is_none()
        && request.files.is_empty()
    {
        return Err(bad_request(
            "The request has a contentType without a body or file".to_string(),
        ));
    }
    let multipart =
        if request.form.is_empty() && request.json_parts.is_empty() && request.files.is_empty() {
            None
        } else {
            Some(
                multipart_body(
                    &request.form,
                    &request.json_parts,
                    &request.files,
                    request.content_type.as_deref(),
                )
                .map_err(bad_request)?,
            )
        };
    let url_encoded = if request.url_encoded.is_empty() {
        None
    } else {
        Some(url_encoded_body(&request.url_encoded).map_err(bad_request)?)
    };
    let raw = upload_body(
        &method,
        url.path(),
        request.raw_file.as_deref(),
        request.content_type.as_deref(),
    )
    .map_err(bad_request)?;
    let url = url.to_string();
    let custom_json = request
        .body
        .as_ref()
        .zip(request.content_type.as_deref())
        .map(|(body, content_type)| {
            serde_json::to_vec(body)
                .map(|body| (content_type, body))
                .map_err(|error| bad_request(error.to_string()))
        })
        .transpose()?;
    let headers = request
        .headers
        .iter()
        .map(|(name, value)| {
            let normalized = name.to_ascii_lowercase();
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                || matches!(
                    normalized.as_str(),
                    "authorization" | "content-length" | "content-type" | "host" | "x-api-key"
                )
            {
                return Err(bad_request(format!("Invalid or reserved header {name}")));
            }
            let value = scalar(value).ok_or_else(|| {
                bad_request(format!(
                    "Header {name} must be a string, number, or boolean"
                ))
            })?;
            if value
                .chars()
                .any(|character| matches!(character, '\r' | '\n'))
            {
                return Err(bad_request(format!("Header {name} contains a line break")));
            }
            Ok((name.as_str(), value))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let timeout = request
        .timeout_seconds
        .map(|seconds| {
            if !(1..=600).contains(&seconds) {
                return Err(bad_request(
                    "timeoutSeconds must be between 1 and 600".to_string(),
                ));
            }
            Ok(Duration::from_secs(seconds))
        })
        .transpose()?;
    let studio = matches!(auth, CloudAuth::Studio);
    let send = || {
        let mut outgoing = auth.request(&method, &url);
        if let Some(timeout) = timeout {
            outgoing = outgoing.timeout(timeout);
        }
        if let Some(value) = request.if_match.as_deref() {
            outgoing = outgoing.set("If-Match", value);
        }
        if let Some(value) = request.if_none_match.as_deref() {
            outgoing = outgoing.set("If-None-Match", value);
        }
        for (name, value) in &headers {
            outgoing = outgoing.set(name, value);
        }
        let answer = match (
            &request.body,
            &multipart,
            &url_encoded,
            &raw,
            custom_json.as_ref(),
        ) {
            (Some(_), _, _, _, Some((content_type, body))) => {
                outgoing.set("Content-Type", content_type).send_bytes(body)
            }
            (Some(body), _, _, _, None) => outgoing.send_json(body.clone()),
            (None, Some((boundary, body)), _, _, _) => outgoing
                .set(
                    "Content-Type",
                    &format!("multipart/form-data; boundary={boundary}"),
                )
                .send_bytes(body),
            (None, None, Some(body), _, _) => outgoing
                .set("Content-Type", "application/x-www-form-urlencoded")
                .send_bytes(body),
            (None, None, None, Some((content_type, body)), _) => {
                outgoing.set("Content-Type", content_type).send_bytes(body)
            }
            (None, None, None, None, _) => outgoing.call(),
        };
        match method.as_str() {
            reads @ ("GET" | "HEAD") => CloudAuth::follow(reads, answer),
            _ => answer.map_err(Box::new),
        }
    };
    let reads = matches!(method.as_str(), "GET" | "HEAD");
    let answer = if studio {
        let unfit = [
            (method == "HEAD", "HEAD request"),
            (!headers.is_empty(), "headers"),
            (
                request.if_match.is_some() || request.if_none_match.is_some(),
                "ETag",
            ),
            (raw.is_some(), "file as the whole body"),
            (url_encoded.is_some(), "URL-encoded body"),
            (custom_json.is_some(), "content type of its own"),
        ];
        if let Some((_, what)) = unfit.iter().find(|(unfit, _)| *unfit) {
            return Err(super::studio::unsent(&format!("Studio takes no {what}")));
        }
        let form = multipart
            .is_some()
            .then_some([&request.form, &request.json_parts]);
        Ok(super::studio::send(
            &method,
            &url,
            request.body.as_ref(),
            form,
            &request.files,
        )?)
    } else {
        patiently(reads, send)
    };
    let response = match answer {
        Ok(response) => response,
        Err(error) => match *error {
            ureq::Error::Status(_, response) => response,
            ureq::Error::Transport(error) => {
                return Err(Failure::new(
                    "cloud_http",
                    format!(
                        "The request to Roblox failed: {}",
                        format_transport_error(&error, auth)
                    ),
                    transport_error_is_retryable(&error),
                    "cloud",
                ));
            }
        },
    };
    let refused = studio && matches!(response.status(), 401 | 403);
    let success = (200..300).contains(&response.status());
    let response = if success {
        if let Some(path) = request.output_file.as_deref() {
            write_response(response, Path::new(path))
        } else {
            read_response(response)
        }
    } else {
        read_response(response)
    }
    .map_err(|message| Failure::new("cloud_http", message, false, "cloud"))?;
    if !(200..300).contains(&response.status) {
        let (code, retry) = match response.status {
            401 | 403 => ("cloud_auth", false),
            409 | 412 => ("conflict", false),
            429 | 500..=599 => ("cloud_http", true),
            _ => ("cloud_http", false),
        };
        let status = response.status;
        let message = match refused {
            true => super::studio::refusal(status),
            false => format!("Roblox returned HTTP {status}"),
        };
        return Err(Failure::new(code, message, retry, "cloud").detail(json!({
            "status": response.status,
            "headers": response.headers,
            "body": response.body,
        })));
    }
    let mut value = json!({
        "status": response.status,
        "body": response.body,
    });
    if !response.headers.is_empty() {
        value["headers"] = Value::Object(response.headers);
    }
    if let Some(id) = &request.id {
        value["id"] = id.clone();
    }
    Ok(value)
}

type Sent = Result<ureq::Response, Box<ureq::Error>>;

/// Sends a request, and sends it again after a failure that passes. A
/// rate-limited one was not carried out, so any is sent again; one that failed
/// in transit or on the server only where it `reads`.
pub(super) fn patiently(reads: bool, send: impl Fn() -> Sent) -> Sent {
    let mut result = send();
    for attempt in 0..RETRIES {
        let Some(wait) = result
            .as_ref()
            .err()
            .and_then(|error| transient_wait(error, reads, attempt))
        else {
            break;
        };
        if wait >= Duration::from_secs(5) {
            let seconds = wait.as_secs();
            crate::log_global(
                3,
                format_args!("[renium] Roblox is busy or limits requests; going on in {seconds} s"),
            );
        }
        std::thread::sleep(wait);
        result = send();
    }
    result
}

/// How long to wait before sending a request again that failed; None where the
/// failure is final.
fn transient_wait(error: &ureq::Error, reads: bool, attempt: u32) -> Option<Duration> {
    let least = Duration::from_millis(500 << attempt);
    let told = |response: &ureq::Response, most: u64| {
        let seconds = |name| response.header(name)?.trim().parse::<u64>().ok();
        let spent = seconds("x-ratelimit-remaining") == Some(0);
        let reset = seconds("x-ratelimit-reset").filter(|_| spent);
        let told = seconds("retry-after").max(reset)?;
        Some(Duration::from_secs(told.clamp(1, most)))
    };
    match error {
        ureq::Error::Transport(error) => {
            (reads && transport_error_is_retryable(error)).then_some(least)
        }
        // Roblox counts requests by the minute.
        ureq::Error::Status(429, response) => Some(told(response, 60).unwrap_or(least)),
        ureq::Error::Status(500.., response) if reads => Some(told(response, 10).unwrap_or(least)),
        ureq::Error::Status(..) => None,
    }
}

pub(crate) fn placeholder_hint(name: &str) -> String {
    match name {
        "universe" | "universe_id" | "universeId" | "game" | "game_id" | "gameId" => {
            "pass --universe ID (`rbx oc games` lists what the key reaches) or run inside a Renium experience".to_string()
        }
        "place" | "place_id" | "placeId" => {
            "pass --place-id ID or run inside a Renium project bound to a place".to_string()
        }
        "scope_id" => "pass --scope NAME".to_string(),
        other => format!("pass --param {other}=VALUE"),
    }
}

fn url_encoded_body(fields: &Map<String, Value>) -> Result<Vec<u8>, String> {
    let mut body = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in fields {
        for value in query_values(name, value)? {
            body.append_pair(name, &value);
        }
    }
    Ok(body.finish().into_bytes())
}

/// Shared by project publishing, resource commands and raw Open Cloud requests.
/// Validate the actual buffer that send_bytes receives, for Saved and Published.
pub(super) fn upload_body(
    method: &str,
    path: &str,
    raw_file: Option<&str>,
    content_type: Option<&str>,
) -> Result<Option<(String, Vec<u8>)>, String> {
    let place_upload = method == "POST" && is_place_version_path(path);
    if !place_upload {
        return raw_file
            .map(|path| raw_body(path, content_type))
            .transpose();
    }
    let file = raw_file.ok_or("Place uploads require a raw .rbxl or .rbxlx file")?;
    let (format, bytes) = super::place_file::read_validated(Path::new(file))
        .map_err(|error| format!("Place validation failed before upload: {error:#}"))?;
    let expected = super::place_file::content_type(format);
    if let Some(actual) = content_type {
        validate_content_type(actual)?;
        if !actual
            .split(';')
            .next()
            .unwrap_or(actual)
            .trim()
            .eq_ignore_ascii_case(expected)
        {
            return Err(format!(
                "Place file is {}; contentType must be {expected}, not {actual}",
                format.label()
            ));
        }
    }
    Ok(Some((expected.to_string(), bytes)))
}

/// Percent-encoded spellings name the same endpoint, so the place-version
/// check compares each segment after decoding it. Other routes keep their
/// encoded parameters (a data-store key with `%2F`) untouched.
fn is_place_version_path(path: &str) -> bool {
    let segments: Vec<String> = path
        .trim_matches('/')
        .split('/')
        .map(|segment| decode_path_segment(segment).unwrap_or_else(|| segment.to_string()))
        .collect();
    let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
    matches!(
        segments.as_slice(),
        ["universes", "v1", _, "places", _, "versions"]
    )
}

fn decode_path_segment(segment: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(segment.len());
    let mut rest = segment.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            let hex = tail
                .get(..2)
                .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())?;
            bytes.push(hex);
            rest = &tail[2..];
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}

fn raw_body(path: &str, content_type: Option<&str>) -> Result<(String, Vec<u8>), String> {
    let path = Path::new(path);
    let metadata = fs::metadata(path)
        .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    if metadata.len() > MAX_RAW_FILE_BYTES {
        return Err(format!(
            "{} exceeds the {} MiB raw body limit",
            path.display(),
            MAX_RAW_FILE_BYTES / 1024 / 1024
        ));
    }
    let content_type = content_type.unwrap_or_else(|| file_content_type(path));
    validate_content_type(content_type)?;
    let body =
        fs::read(path).map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
    Ok((content_type.to_string(), body))
}

fn validate_content_type(content_type: &str) -> Result<(), String> {
    if content_type.is_empty()
        || content_type
            .chars()
            .any(|character| matches!(character, '\r' | '\n'))
    {
        return Err("contentType is invalid".to_string());
    }
    Ok(())
}

fn multipart_body(
    fields: &Map<String, Value>,
    json_parts: &Map<String, Value>,
    files: &Map<String, Value>,
    file_type: Option<&str>,
) -> Result<(String, Vec<u8>), String> {
    if let Some(file_type) = file_type {
        validate_content_type(file_type)?;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let boundary = format!("renium-{stamp:x}");
    let mut body = Vec::new();
    for (name, value) in fields {
        validate_part_name(name)?;
        for value in scalar_values("form", name, value)? {
            push_part(&mut body, &boundary, name, None, None, value.as_bytes());
        }
    }
    for (name, value) in json_parts {
        validate_part_name(name)?;
        let value = serde_json::to_vec(value)
            .map_err(|error| format!("jsonParts.{name} is invalid: {error}"))?;
        push_part(
            &mut body,
            &boundary,
            name,
            None,
            Some("application/json"),
            &value,
        );
    }
    for (name, value) in files {
        validate_part_name(name)?;
        for path in file_values(name, value)? {
            let path = Path::new(path);
            let metadata = fs::metadata(path)
                .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
            if !metadata.is_file() {
                return Err(format!("{} is not a file", path.display()));
            }
            if metadata.len() > MAX_MULTIPART_FILE_BYTES {
                return Err(format!(
                    "{} exceeds the {} MiB multipart limit",
                    path.display(),
                    MAX_MULTIPART_FILE_BYTES / 1024 / 1024
                ));
            }
            let bytes = fs::read(path)
                .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
            let filename = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("file");
            if filename
                .chars()
                .any(|character| matches!(character, '\r' | '\n' | '"'))
            {
                return Err(format!("{} has an unsupported file name", path.display()));
            }
            push_part(
                &mut body,
                &boundary,
                name,
                Some(filename),
                Some(file_type.unwrap_or_else(|| file_content_type(path))),
                &bytes,
            );
        }
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    Ok((boundary, body))
}

fn validate_part_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name
            .chars()
            .any(|character| matches!(character, '\r' | '\n' | '"'))
    {
        return Err(format!("Invalid multipart field name '{name}'"));
    }
    Ok(())
}

fn push_part(
    body: &mut Vec<u8>,
    boundary: &str,
    name: &str,
    filename: Option<&str>,
    content_type: Option<&str>,
    value: &[u8],
) {
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"").as_bytes(),
    );
    if let Some(filename) = filename {
        body.extend_from_slice(format!("; filename=\"{filename}\"").as_bytes());
    }
    body.extend_from_slice(b"\r\n");
    if let Some(content_type) = content_type {
        body.extend_from_slice(format!("Content-Type: {content_type}\r\n").as_bytes());
    }
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(value);
    body.extend_from_slice(b"\r\n");
}

/// The media type an uploaded file is sent with. Open Cloud refuses an asset
/// whose file part arrives as a plain octet stream ("Creating Model from a
/// application/octet-stream file is not supported"), so the common asset
/// formats are named; `--content-type` overrides the choice.
fn file_content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("bmp") => "image/bmp",
        Some("tga") => "image/tga",
        Some("json") => "application/json",
        Some("rbxl") => "application/octet-stream",
        Some("rbxlx" | "xml") => "application/xml",
        Some("rbxm") => "model/x-rbxm",
        Some("rbxmx") => "model/x-rbxmx",
        Some("fbx") => "model/fbx",
        Some("glb") => "model/gltf-binary",
        Some("gltf") => "model/gltf+json",
        Some("obj") => "model/obj",
        Some("mp3") => "audio/mpeg",
        Some("ogg") => "audio/ogg",
        Some("wav") => "audio/wav",
        Some("flac") => "audio/flac",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        _ => "application/octet-stream",
    }
}

pub(crate) fn read_response(response: ureq::Response) -> Result<CloudResponse, String> {
    let status = response.status();
    let headers = response_headers(&response);
    let bytes = read_response_bytes(response, MAX_BODY_BYTES)?;
    let body = if bytes.is_empty() {
        Value::Null
    } else if let Ok(value) = serde_json::from_slice(&bytes) {
        value
    } else if let Ok(text) = String::from_utf8(bytes) {
        Value::String(text)
    } else {
        return Err("Open Cloud returned a non-text response; use --output FILE".to_string());
    };
    Ok(CloudResponse {
        status,
        headers,
        body,
    })
}

/// Turns a cloud failure into the error the CLI prints. Text mode keeps the
/// status, the server's title or message and its field errors; json mode
/// carries the whole response detail.
pub(crate) fn cloud_failure_error(failure: crate::automation::Failure) -> anyhow::Error {
    let crate::automation::Failure(error) = failure;
    let Some(detail) = error.d else {
        return anyhow::anyhow!("{}", error.m);
    };
    if !crate::app::output::compact_text_output() {
        return anyhow::anyhow!(
            "{}
{}", error.m, detail
        );
    }
    match compact_cloud_detail(&detail) {
        Some(summary) => anyhow::anyhow!("{}: {summary}", error.m),
        None => anyhow::anyhow!(
            "{}
{}", error.m, detail
        ),
    }
}

fn compact_cloud_detail(detail: &Value) -> Option<String> {
    let body = detail.get("body")?;
    let mut parts = Vec::new();
    if let Some(body) = body.as_object() {
        let texts = ["title", "message", "error", "detail"].map(|key| body.get(key));
        let listed = (body.get("errors").and_then(Value::as_array).into_iter())
            .flatten()
            .map(Some);
        let said = texts.into_iter().chain(listed).flatten().find_map(|said| {
            let text = said.as_str().or_else(|| said.get("message")?.as_str());
            text.map(|text| text.trim_end_matches('.'))
                .filter(|text| !text.is_empty())
        });
        parts.extend(said.map(str::to_string));
        for (field, messages) in body
            .get("errors")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            let messages = match messages {
                Value::Array(items) => items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .map_or_else(|| item.to_string(), str::to_string)
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
                other => other
                    .as_str()
                    .map_or_else(|| other.to_string(), str::to_string),
            };
            parts.push(format!("{field}: {messages}"));
        }
        for item in body
            .get("errorDetails")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(text) = item.get("message").and_then(Value::as_str) {
                parts.push(text.to_string());
            }
        }
    } else if let Some(text) = body.as_str() {
        parts.push(text.chars().take(200).collect());
    }
    if detail["status"] == 429 {
        let limit = detail["headers"]["x-ratelimit-limit"].as_str();
        let limit = limit.map(|limit| format!(" ({limit})")).unwrap_or_default();
        parts.push(format!(
            "still over Roblox's rate limit{limit} after waiting"
        ));
    }
    if parts.is_empty() {
        return None;
    }
    let retry = &detail["headers"]["retry-after"];
    let seconds = retry.as_str().map(str::to_string);
    if let Some(retry) = seconds.or_else(|| retry.as_u64().map(|seconds| seconds.to_string())) {
        parts.push(format!("retry after {retry}s"));
    }
    Some(parts.join("; "))
}

fn write_response(response: ureq::Response, path: &Path) -> Result<CloudResponse, String> {
    let status = response.status();
    let headers = response_headers(&response);
    let bytes = read_response_bytes(response, MAX_RAW_FILE_BYTES)?;
    atomic_write_file(path, &bytes)
        .map_err(|error| format!("Failed to write {}: {error}", path.display()))?;
    Ok(CloudResponse {
        status,
        headers,
        body: json!({
            "file": path,
            "bytes": bytes.len(),
        }),
    })
}

fn response_headers(response: &ureq::Response) -> Map<String, Value> {
    let mut headers = Map::new();
    for name in [
        "etag",
        "last-modified",
        "retry-after",
        "x-ratelimit-limit",
        "x-ratelimit-remaining",
        "x-ratelimit-reset",
    ] {
        if let Some(value) = response.header(name) {
            headers.insert(name.to_string(), Value::String(value.to_string()));
        }
    }
    headers
}

fn read_response_bytes(response: ureq::Response, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Failed to read Open Cloud response: {error}"))?;
    if bytes.len() as u64 > limit {
        return Err(format!(
            "Open Cloud response exceeds the {} MiB limit",
            limit / 1024 / 1024
        ));
    }
    Ok(bytes)
}

/// The Roblox host an address names and the path on it; a path alone is Open
/// Cloud's.
fn split_host(address: &str) -> (&str, &str) {
    const DOMAIN: &str = ".roblox.com";
    let host = address.strip_prefix("https://").and_then(|rest| {
        let name = rest.split('/').next()?.strip_suffix(DOMAIN)?;
        let plain = name.bytes().all(|byte| byte.is_ascii_alphanumeric());
        plain.then_some("https://".len() + name.len() + DOMAIN.len())
    });
    host.map_or((API_ROOT, address), |end| address.split_at(end))
}

/// Whether Roblox reads the credential there: Open Cloud does, and so do the
/// 3D thumbnails, which only their own host has.
fn takes_credential(host: &str, path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    host == API_ROOT || host == "https://thumbnails.roblox.com" && path.ends_with("-3d")
}

/// Whether anybody is answered there, without a credential.
pub(super) fn is_public(address: &str) -> bool {
    let (host, path) = split_host(address.trim());
    !takes_credential(host, path)
}

/// The host that a request goes to and the path on it.
fn address(identity: CloudIdentity, request: &CloudRequest) -> Result<(&str, String), Failure> {
    let (host, path) = split_host(request.path.trim());
    let path = expand_path(identity, path, &request.path_params).map_err(bad_request)?;
    Ok((host, path))
}

fn expand_path(
    identity: CloudIdentity,
    template: &str,
    parameters: &Map<String, Value>,
) -> Result<String, String> {
    let mut path = template.to_string();
    if !path.starts_with('/') || path.starts_with("//") || path.contains('#') {
        return Err(format!(
            "{path} is not an API path; write it like /cloud/v2/universes/{{universe}}, or as a whole address on roblox.com (Git Bash rewrites such a path unless MSYS_NO_PATHCONV=1 is set)"
        ));
    }
    for (name, value) in parameters {
        let value = scalar(value)
            .ok_or_else(|| format!("pathParams.{name} must be a string, number, or boolean"))?;
        path = path.replace(&format!("{{{name}}}"), &encode_segment(&value));
    }
    if let Some(id) = identity.game_id {
        for name in [
            "universe",
            "universe_id",
            "universeId",
            "game",
            "game_id",
            "gameId",
        ] {
            path = path.replace(&format!("{{{name}}}"), &id.to_string());
        }
    }
    if let Some(id) = identity.place_id {
        for name in ["place", "place_id", "placeId"] {
            path = path.replace(&format!("{{{name}}}"), &id.to_string());
        }
    }
    if let Some(name) = path
        .split('{')
        .nth(1)
        .and_then(|rest| rest.split_once('}'))
        .map(|(name, _)| name)
    {
        return Err(format!(
            "path has an unresolved placeholder {{{name}}} in {path}: {}",
            placeholder_hint(name)
        ));
    }
    if path.contains('{') || path.contains('}') {
        return Err(format!("path has an unbalanced brace: {path}"));
    }
    Ok(path)
}

fn query_values(name: &str, value: &Value) -> Result<Vec<String>, String> {
    scalar_values("query", name, value)
}

fn scalar_values(kind: &str, name: &str, value: &Value) -> Result<Vec<String>, String> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Array(values) => values
            .iter()
            .map(|value| {
                scalar(value).ok_or_else(|| {
                    format!("{kind}.{name} must contain only strings, numbers, or booleans")
                })
            })
            .collect(),
        value => scalar(value)
            .map(|value| vec![value])
            .ok_or_else(|| format!("{kind}.{name} must be a string, number, boolean, or array")),
    }
}

fn file_values<'a>(name: &str, value: &'a Value) -> Result<Vec<&'a str>, String> {
    match value {
        Value::String(path) => Ok(vec![path]),
        Value::Array(paths) => paths
            .iter()
            .map(|path| {
                path.as_str()
                    .ok_or_else(|| format!("files.{name} must contain only file path strings"))
            })
            .collect(),
        _ => Err(format!(
            "files.{name} must be a file path string or an array of paths"
        )),
    }
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}

fn encode_segment(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(b"0123456789ABCDEF"[(byte >> 4) as usize]));
            encoded.push(char::from(b"0123456789ABCDEF"[(byte & 0x0f) as usize]));
        }
    }
    encoded
}

fn bad_request(message: String) -> Failure {
    Failure::new("bad_req", message, false, "cloud")
}

#[cfg(test)]
mod tests {
    /// A key that `setx` put there after this program began is in no
    /// environment of its own. Every user's variables hold `TEMP`.
    #[cfg(windows)]
    #[test]
    fn a_key_is_also_read_from_the_variables_of_the_windows_user() {
        let kept = super::user_environment_value("TEMP").unwrap_or_default();
        assert!(kept.to_lowercase().ends_with("temp"), "{kept:?}");
        assert!(!kept.contains(['%', '\0']), "{kept:?}");
        for none in ["RENIUM_TEST_NO_SUCH_KEY", "TEMP\0"] {
            assert_eq!(super::user_environment_value(none), None, "{none:?}");
        }
    }

    #[test]
    fn a_batch_that_names_no_key_is_sent_with_the_usual_one() {
        let batch = serde_json::from_value::<CloudBatch>(json!({ "requests": [] })).unwrap();
        assert_eq!(batch.key_env, DEFAULT_KEY_ENV);
    }

    #[test]
    fn a_named_key_variable_never_falls_back_to_the_stored_default() {
        let failure = super::api_key("RENIUM_TEST_UNSET_SANDBOX_KEY", "cloud").unwrap_err();
        assert!(
            failure
                .0
                .m
                .contains("RENIUM_TEST_UNSET_SANDBOX_KEY is not set")
        );
    }

    use super::*;

    fn identity() -> CloudIdentity {
        CloudIdentity {
            place_id: Some(456),
            game_id: Some(123),
        }
    }

    #[test]
    fn a_form_is_sent_with_every_part_and_its_end() {
        let folder = crate::tests::support::temp_dir("multipart");
        let picture = folder.join("icon.png");
        fs::write(&picture, "pixels").unwrap();
        let none = Map::new();
        let part = |name: &str, value: Value| Map::from_iter([(name.to_string(), value)]);
        let (fields, values, files) = (
            part("name", json!("Sword")),
            part("price", json!({ "robux": 5 })),
            part("image", json!(picture)),
        );
        let (boundary, body) = multipart_body(&fields, &values, &files, None).unwrap();
        let body = String::from_utf8(body).unwrap().replace(&boundary, "B");
        let parts = [
            "--B\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nSword\r\n",
            "--B\r\nContent-Disposition: form-data; name=\"price\"\r\nContent-Type: application/json\r\n\r\n{\"robux\":5}\r\n",
            "--B\r\nContent-Disposition: form-data; name=\"image\"; filename=\"icon.png\"\r\nContent-Type: image/png\r\n\r\npixels\r\n",
            "--B--\r\n",
        ];
        assert_eq!(body, parts.concat());
        for (fields, values, files) in [
            (&part("a\"b", json!("x")), &none, &none),
            (&none, &part("a\r\nb", json!("x")), &none),
            (&none, &none, &part("", json!(picture))),
        ] {
            let error = multipart_body(fields, values, files, None).unwrap_err();
            assert!(error.starts_with("Invalid multipart field name"), "{error}");
        }
    }

    #[test]
    fn place_upload_body_checks_raw_requests_and_holds_the_validated_bytes() {
        let root = crate::tests::support::temp_dir("place-upload-buffer");
        let file = root.join("place.rbxlx");
        let file = file.to_str().unwrap();
        let path = "/universes/v1/123/places/456/versions";
        let xml = b"<roblox version=\"4\"><Item class=\"UnionOperation\" referent=\"RBX1\"><Properties/></Item></roblox>";
        fs::write(file, xml).unwrap();
        assert!(upload_body("POST", path, None, None).is_err());
        assert!(upload_body("POST", path, Some(file), Some("application/octet-stream")).is_err());
        let (mime, bytes) = upload_body("POST", path, Some(file), None)
            .unwrap()
            .unwrap();
        fs::write(file, b"broken replacement").unwrap();
        assert_eq!(mime, "application/xml");
        assert_eq!(bytes, xml);
        assert!(upload_body("POST", path, Some(file), None).is_err());
        // Asset uploads and other endpoints retain their ordinary raw body handling.
        assert!(upload_body("POST", "/assets/v1/assets", Some(file), None).is_ok());
        assert!(upload_body("GET", path, None, None).unwrap().is_none());
        // Encoded spellings of the endpoint still validate.
        for encoded in [
            "/universes/v1/123/places/456/%76ersions",
            "/%75niverses/v1/123/%70laces/456/versions",
            "/universes/v1/123/places/456/%56ERSIONS%2F",
        ] {
            let outcome = upload_body("POST", encoded, Some(file), None);
            if encoded.ends_with("%2F") {
                assert!(outcome.is_ok(), "{outcome:?}");
            } else {
                let error = outcome.unwrap_err();
                assert!(error.contains("Place validation failed"), "{error}");
            }
        }
        // Other routes keep encoded parameters and their ordinary handling.
        for (method, other) in [
            (
                "GET",
                "/cloud/v2/universes/1/data-stores/PlayerData/scopes/global/entries/user%2F1",
            ),
            (
                "PATCH",
                "/cloud/v2/universes/1/data-stores/PlayerData/scopes/global/entries/user%5C1",
            ),
            ("POST", "/universes/v1/123/places/456/versions%ZZ"),
            ("POST", "/universes/v1/123/places/456/versions%+0"),
        ] {
            assert!(
                upload_body(method, other, None, None).unwrap().is_none(),
                "{other}"
            );
        }
        assert_eq!(decode_path_segment("%2B%2b+").as_deref(), Some("+++"));
        assert!(decode_path_segment("%+0").is_none());
        assert!(decode_path_segment("%F").is_none());
    }

    #[test]
    fn transport_errors_never_leak_api_key_or_oauth_token_and_bad_header_is_not_retried() {
        let request: CloudRequest = serde_json::from_value(json!({
            "method": "GET",
            "path": "/cloud/v2/universes/123",
            "timeoutSeconds": 1,
        }))
        .unwrap();

        let auth = CloudAuth::ApiKey {
            secret: "\u{feff}SUPER_SECRET_API_KEY_12345".to_string(),
            name: "the stored key test".to_string(),
        };
        let err = execute_request(identity(), &auth, &request).unwrap_err();
        assert!(
            !err.0.m.contains("SUPER_SECRET_API_KEY_12345"),
            "API key leaked in error message: {}",
            err.0.m
        );
        assert_eq!(err.0.rt, 0, "invalid header must not be marked retryable");

        let oauth = CloudAuth::OAuth {
            token: "\u{feff}SUPER_SECRET_OAUTH_TOKEN_999".to_string(),
            name: "the OAuth token in ROBLOX_OAUTH_TOKEN".to_string(),
        };
        let err = execute_request(identity(), &oauth, &request).unwrap_err();
        assert!(
            !err.0.m.contains("SUPER_SECRET_OAUTH_TOKEN_999"),
            "OAuth token leaked in error message: {}",
            err.0.m
        );
        assert_eq!(err.0.rt, 0, "invalid header must not be marked retryable");
    }

    #[test]
    fn only_open_cloud_is_the_host_of_a_path_and_others_are_roblox() {
        for (address, host, path) in [
            ("/cloud/v2/x", API_ROOT, "/cloud/v2/x"),
            ("https://apis.roblox.com/x", API_ROOT, "/x"),
            (
                "https://badges.roblox.com/v1/x",
                "https://badges.roblox.com",
                "/v1/x",
            ),
            (
                "https://evil.com/.roblox.com/x",
                API_ROOT,
                "https://evil.com/.roblox.com/x",
            ),
            (
                "https://evil.com#.roblox.com/x",
                API_ROOT,
                "https://evil.com#.roblox.com/x",
            ),
        ] {
            assert_eq!(split_host(address), (host, path));
        }
    }

    #[test]
    fn a_request_waits_as_long_as_roblox_says_and_is_sent_again_where_that_is_safe() {
        let answer = |status: u16, headers: &str| {
            let text = format!("HTTP/1.1 {status} X\r\n{headers}\r\n");
            ureq::Error::Status(status, text.parse().unwrap())
        };
        for (status, headers, read, write) in [
            (429, "retry-after: 5\r\n", Some(5000), Some(5000)),
            (
                429,
                "retry-after: 5\r\nx-ratelimit-remaining: 0\r\nx-ratelimit-reset: 25\r\n",
                Some(25_000),
                Some(25_000),
            ),
            (
                429,
                "retry-after: 5\r\nx-ratelimit-remaining: 3\r\nx-ratelimit-reset: 25\r\n",
                Some(5000),
                Some(5000),
            ),
            (429, "retry-after: 900\r\n", Some(60_000), Some(60_000)),
            (429, "", Some(1000), Some(1000)),
            (503, "retry-after: 30\r\n", Some(10_000), None),
            (503, "", Some(1000), None),
            (404, "", None, None),
        ] {
            let waits = |reads| {
                let wait = transient_wait(&answer(status, headers), reads, 1);
                wait.map(|wait| wait.as_millis())
            };
            assert_eq!(
                (waits(true), waits(false)),
                (read, write),
                "{status} {headers}"
            );
        }
    }

    #[test]
    fn a_download_outlasts_a_bad_moment_and_never_shows_its_token() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/place?token=SECRET",
            listener.local_addr().unwrap()
        );
        let server = std::thread::spawn(move || {
            for answer in [
                "503 Busy\r\ncontent-length: 0\r\n\r\n",
                "200 OK\r\ncontent-length: 9\r\n\r\nhalf",
                "200 OK\r\ncontent-length: 5\r\n\r\nplace",
                "404 Gone\r\ncontent-length: 0\r\n\r\n",
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut asked = [0; 1024];
                let _ = stream.read(&mut asked).unwrap();
                let answer = format!(
                    "HTTP/1.1 {}",
                    answer.replacen("\r\n", "\r\nconnection: close\r\n", 1)
                );
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        let file = crate::tests::support::temp_dir("download").join("place.rbxl");
        assert_eq!(download_to_file(&url, &file, "cloud fetch").ok(), Some(5));
        let refused = download_to_file(&url, &file, "cloud fetch")
            .unwrap_err()
            .0
            .m;
        assert!(refused.ends_with("/place failed: HTTP 404"), "{refused}");
        assert_eq!(fs::read(&file).unwrap(), b"place");
        server.join().unwrap();
    }

    #[test]
    fn a_failed_request_of_a_batch_is_named() {
        let batch = json!({ "anonymous": true, "requests": [
            { "method": "LOOK", "path": "/cloud/v2/users/1" },
            { "method": "GET", "path": "/cloud/v2/users/2" },
        ] });
        let failure = execute_with_identity(identity(), &batch).unwrap_err().0;
        assert_eq!(
            failure.m,
            "Request 1 of 2, LOOK /cloud/v2/users/1: Unsupported method LOOK"
        );
        assert_eq!(failure.d, Some(json!({ "responses": [] })));
    }

    #[test]
    fn a_refusal_says_what_roblox_said() {
        for (detail, said) in [
            (
                json!({ "status": 400, "body": { "done": true, "error": { "code": 2001, "message": "No such metric." } } }),
                "No such metric",
            ),
            (
                json!({ "status": 404, "body": { "errors": [{ "code": 0, "message": "" }, { "code": 5, "message": "No such badge" }] } }),
                "No such badge",
            ),
            (
                json!({ "status": 429, "headers": { "retry-after": "5", "x-ratelimit-limit": "30;w=60" }, "body": { "errors": [{ "code": 0, "message": "" }] } }),
                "still over Roblox's rate limit (30;w=60) after waiting; retry after 5s",
            ),
        ] {
            assert_eq!(compact_cloud_detail(&detail).as_deref(), Some(said));
        }
    }

    #[test]
    fn explicit_path_parameters_win_over_the_project_identity() {
        let games = expand_path(
            identity(),
            "/v1/games?universeIds={universe}&a=%20",
            &Map::new(),
        );
        assert_eq!(games.unwrap(), "/v1/games?universeIds=123&a=%20");
        let parameters = Map::from_iter([("place".to_string(), json!(789))]);
        assert_eq!(
            expand_path(
                identity(),
                "/place-version-history-api/v1/{place}/history",
                &parameters
            )
            .unwrap(),
            "/place-version-history-api/v1/789/history"
        );
    }

    #[test]
    fn a_credential_goes_by_where_it_came_from_and_never_by_its_value() {
        let name = |anonymous, oauth| match CloudAuth::from_env(anonymous, "PATH", oauth, "cloud") {
            Ok(auth) => auth.name().to_string(),
            Err(failure) => failure.0.m,
        };
        assert_eq!(name(false, None), "the key in PATH");
        assert_eq!(name(false, Some("PATH")), "the OAuth token in PATH");
        assert_eq!(name(true, None), "no credential");
    }

    #[test]
    fn expands_context_and_escaped_path_parameters() {
        let parameters = Map::from_iter([
            ("store".to_string(), json!("Player Data")),
            ("entry".to_string(), json!("user/1")),
        ]);
        assert_eq!(
            expand_path(
                identity(),
                "/cloud/v2/universes/{universe}/data-stores/{store}/entries/{entry}",
                &parameters,
            )
            .unwrap(),
            "/cloud/v2/universes/123/data-stores/Player%20Data/entries/user%2F1"
        );
    }

    #[test]
    fn a_redirect_is_followed_without_the_key() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}/asset", listener.local_addr().unwrap());
        let moved = format!("HTTP/1.1 302 Found\r\nLocation: {at}\r\nContent-Length: 0\r\n\r\n");
        let answers = [
            moved,
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_string(),
        ];
        let server = std::thread::spawn(move || {
            answers.map(|answer| {
                let mut stream = listener.accept().unwrap().0;
                let lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let lines = lines
                    .map(Result::unwrap)
                    .take_while(|line| !line.is_empty());
                let has_key = lines.filter(|line| line.contains("the-key")).count() > 0;
                stream.write_all(answer.as_bytes()).unwrap();
                has_key
            })
        });
        let auth = CloudAuth::ApiKey {
            secret: "the-key".into(),
            name: "a key".into(),
        };
        let answer = CloudAuth::follow("GET", auth.request("GET", &at).call());
        assert_eq!(answer.unwrap().status(), 200);
        assert_eq!(server.join().unwrap(), [true, false]);
    }
}
