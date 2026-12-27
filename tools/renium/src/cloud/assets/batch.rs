use super::*;
use crate::project::{config, storage};
use crate::studio::sound::listen;
use crate::system::files::{atomic_write_file, read_json_file, sha256_hex, write_json_file};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;

#[derive(clap::Args, Default)]
pub(crate) struct BatchOptions {
    #[arg(
        long,
        help = "JSON array of source, name, assetType and groupId or userId"
    )]
    manifest: Option<PathBuf>,
    #[arg(
        long,
        help = "Checkpoint and resume by source hash (default .renium/uploads.json)"
    )]
    journal: Option<PathBuf>,
    #[arg(
        long,
        help = "Upload again the files whose earlier upload got no answer"
    )]
    resubmit: bool,
    #[arg(long,conflicts_with_all=["stage","clean","audit","replace"],help="Check uploaded metadata against the manifest without uploading")]
    verify: bool,
    #[arg(
        long,
        value_name = "SECONDS",
        help = "Wait independently for moderation"
    )]
    moderation_wait: Option<u64>,
    #[arg(long, help = "Include operation responses")]
    details: bool,
    #[arg(long,conflicts_with_all=["clean","audit","replace"],help="Stage project assets in Studio content without uploading")]
    stage: bool,
    #[arg(long,conflicts_with_all=["audit","replace"],help="Remove unchanged staged assets owned by this project")]
    clean: bool,
    #[arg(
        long,
        conflicts_with = "replace",
        help = "Find temporary rbxasset:// references in saved data"
    )]
    audit: bool,
    #[arg(
        long,
        help = "Replace tracked local asset URIs using the completed upload journal"
    )]
    replace: bool,
}

impl BatchOptions {
    pub(crate) fn enabled(&self) -> bool {
        self.manifest.is_some()
            || self.details
            || self.journal.is_some()
            || self.resubmit
            || self.verify
            || self.moderation_wait.is_some()
            || self.stage
            || self.clean
            || self.audit
            || self.replace
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Batch {
    files: Vec<Item>,
    journal: PathBuf,
    #[serde(default)]
    resubmit: bool,
    verify: bool,
    moderation_wait: Option<u64>,
    details: bool,
}

#[derive(Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Item {
    source: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    asset_type: String,
    #[serde(default)]
    description: String,
    group_id: Option<u64>,
    user_id: Option<u64>,
    #[serde(default)]
    sha256: String,
    asset_id: Option<String>,
}

/// Whether a journal row records an upload of this file: the same bytes as
/// the same asset type for the same creator. A new name or description is
/// not a new upload.
fn same_upload(row: &Value, file: &Item) -> bool {
    let item = &row["item"];
    item["sha256"] == file.sha256
        && item["assetType"] == file.asset_type
        && item["groupId"] == json!(file.group_id)
        && item["userId"] == json!(file.user_id)
}

fn read_map(path: &Path) -> Result<Map<String, Value>> {
    if path.try_exists()? {
        read_json_file(path)
    } else {
        Ok(Map::new())
    }
}

pub(crate) fn prepare_batch(
    project: &config::LoadedProject,
    options: &BatchOptions,
    parameters: &mut Value,
) -> Result<Option<Value>> {
    let root = &project.root;
    let journal = options
        .journal
        .as_ref()
        .map_or_else(|| root.join(".renium/uploads.json"), |p| root.join(p));
    if options.audit || options.replace {
        return audit(project, &journal, options.replace).map(Some);
    }
    if options.clean {
        return stage(root, &[], true).map(Some);
    }
    let mut files: Vec<Item> = if let Some(path) = &options.manifest {
        read_json_file(&root.join(path))?
    } else if options.verify && parameters["images"].as_array().is_none_or(Vec::is_empty) {
        read_map(&journal)?
            .into_values()
            .map(|mut row| serde_json::from_value(row["item"].take()))
            .collect::<serde_json::Result<_>>()?
    } else {
        parameters["images"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|p| Item {
                source: p.into(),
                ..Default::default()
            })
            .collect()
    };
    ensure!(
        !files.is_empty(),
        "Choose files with `rbx iu --manifest FILE`"
    );
    let mut seen = std::collections::HashSet::new();
    for file in &mut files {
        ensure!(
            seen.insert(file.source.clone()),
            "Duplicate source {}. Check `rbx iu --manifest FILE`",
            file.source
        );
        if file.asset_type.is_empty() {
            file.asset_type = "Image".into();
        }
        ensure!(
            file.asset_id.is_none() || options.verify,
            "Existing asset IDs require `rbx iu --verify --manifest FILE`"
        );
        if file.name.is_empty() {
            file.name = parameters["name"]
                .as_str()
                .or_else(|| Path::new(&file.source).file_stem()?.to_str())
                .context("Supply an asset name")?
                .into();
        }
        if file.description.is_empty() {
            file.description = parameters["description"]
                .as_str()
                .unwrap_or_default()
                .into();
        }
        if file.user_id.is_none() && file.group_id.is_none() {
            file.user_id = parameters["userId"].as_u64();
            file.group_id = parameters["groupId"].as_u64();
        }
        ensure!(
            options.stage
                || (file.user_id.is_some() ^ file.group_id.is_some())
                    && file.user_id.or(file.group_id).is_some_and(|id| id > 0),
            "Specify one creator with `rbx iu --manifest FILE --group ID` or --user ID"
        );
        if !options.verify || file.sha256.is_empty() && file.asset_id.is_none() {
            let bytes = fs::read(root.join(&file.source))?;
            let digest = sha256_hex(&bytes);
            ensure!(
                file.sha256.is_empty() || file.sha256 == digest,
                "Fingerprint mismatch for {}. Check `rbx iu --manifest FILE`",
                file.source
            );
            file.sha256 = digest;
            media(file, &bytes)?;
        }
    }
    if options.stage {
        return stage(root, &files, false).map(Some);
    }
    parameters["batch"] = json!(Batch {
        files,
        journal,
        resubmit: options.resubmit,
        verify: options.verify,
        moderation_wait: options.moderation_wait,
        details: options.details
    });
    Ok(None)
}

fn media(file: &Item, bytes: &[u8]) -> Result<(&'static str, &'static str)> {
    ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= MAX_UPLOAD_BYTES,
        "Check size of {} (1 byte through 20 MiB)",
        file.source
    );
    let ext = Path::new(&file.source)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    Ok(match (file.asset_type.as_str(), ext.as_str()) {
        ("Model", "rbxm") => ("application/octet-stream", "rbxm"),
        ("Model", "rbxmx") => ("application/xml", "rbxmx"),
        ("Audio", "ogg") => ("audio/ogg", "ogg"),
        ("Audio", "mp3") => ("audio/mpeg", "mp3"),
        ("Audio", "wav") => ("audio/wav", "wav"),
        ("Image", _) => image_type(bytes, &file.source)
            .context("Use a supported image with `rbx iu --manifest FILE`")?,
        _ => bail!(
            "Check type and extension of {} with `rbx iu --help`",
            file.source
        ),
    })
}

impl Item {
    fn creator(&self) -> Value {
        match self.group_id {
            Some(group) => json!({"groupId":group.to_string()}),
            None => json!({"userId":self.user_id.unwrap_or_default().to_string()}),
        }
    }
    fn check(&self, asset: &Value) -> Value {
        let creator = &asset["creationContext"]["creator"];
        let expected = self.creator();
        let correct = expected.as_object().unwrap().iter().all(|(k, v)| {
            creator[k] == *v
                || creator[k]
                    .as_u64()
                    .is_some_and(|id| v.as_str().is_some_and(|s| s == id.to_string()))
        });
        let approved = asset["moderationResult"]["moderationState"]
            .as_str()
            .or_else(|| asset["moderationState"].as_str());
        let available = asset["assetId"].is_string() || asset["assetId"].is_number();
        json!({"available":available,"typeMatches":asset["assetType"]==self.asset_type,"nameMatches":asset["displayName"]==self.name,"creatorMatches":correct,"moderation":approved,"ok":available && correct && asset["assetType"]==self.asset_type && asset["displayName"]==self.name && approved==Some("Approved")})
    }
}

fn asset_id(response: &Value) -> Option<String> {
    response
        .pointer("/response/assetId")
        .or_else(|| response.get("assetId"))
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
}

impl UploadRoute<'_> {
    fn metadata(&self, id: &str) -> Result<Value, Failure> {
        match self {
            Self::OpenCloud(auth) => checked_response(
                auth.apply(agent().get(&format!("{API_ROOT}/assets/v1/assets/{id}")))
                    .call(),
                auth,
                "iu --verify",
            ),
            Self::Login(login) => {
                login_answer(login.get(&format!("{API_ROOT}/assets/user-auth/v1/assets/{id}")))
            }
        }
    }
}

impl Batch {
    /// Sends a file that was not sent before, and gives what a player will hear
    /// as wrong in a sound.
    fn submit(
        &self,
        root: &Path,
        route: &UploadRoute<'_>,
        file: &Item,
        records: &mut Map<String, Value>,
    ) -> Result<Option<&'static str>> {
        if let Some(row) = records.get(&file.source)
            && same_upload(row, file)
            && !(self.resubmit && row["state"] == "submitting")
        {
            ensure!(
                row["state"] != "submitting",
                "The earlier upload of {} got no answer, so it may exist. Check the creator's inventory: pass its id as assetId in the manifest, or upload it again with `rbx iu --resubmit` and the same flags",
                file.source
            );
            return Ok(None);
        }
        let bytes = fs::read(root.join(&file.source))?;
        ensure!(
            sha256_hex(&bytes) == file.sha256,
            "Source changed. Rerun `rbx iu --manifest FILE`"
        );
        let (mime, extension) = media(file, &bytes)?;
        let metadata = json!({"assetType":file.asset_type,"displayName":file.name,"description":file.description,"creationContext":{"creator":file.creator()}});
        let (boundary, body) =
            multipart_body(&metadata, &format!("asset.{extension}"), mime, &bytes);
        records.insert(
            file.source.clone(),
            json!({"item":file,"state":"submitting"}),
        );
        write_json_file(&self.journal, records, true)?;
        let (created, wrong) = thread::scope(|scope| {
            let sound = (file.asset_type == "Audio").then(|| scope.spawn(move || listen(bytes)));
            let created = route.create(&boundary, &body);
            let heard = sound.and_then(|sound| sound.join().ok()?.ok());
            (created, heard.and_then(|heard| heard.clicks()))
        });
        let created = match created {
            Ok(created) => created,
            Err(refusal) => {
                if refusal.0.m.contains("HTTP 4") {
                    records.remove(&file.source);
                    write_json_file(&self.journal, records, true)?;
                }
                return Err(crate::cloud::command::cloud_error(refusal));
            }
        };
        let id = operation_path(&created)
            .map(|p| p.trim_start_matches("operations/"))
            .or_else(|| created["operationId"].as_str());
        records.insert(file.source.clone(),json!({"item":file,"state":"submitted","operationId":id,"assetId":asset_id(&created),"operation":created}));
        write_json_file(&self.journal, records, true)?;
        Ok(wrong)
    }

    pub(super) fn run(&self, root: &Path, route: &UploadRoute<'_>, wait: f64) -> Result<Value> {
        ensure!(
            wait.is_finite() && wait >= 0.,
            "Use `rbx iu --upload-wait-seconds SECONDS`"
        );
        if let Some(dir) = self.journal.parent() {
            fs::create_dir_all(dir)?;
        }
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.journal.with_extension("upload-lock"))?;
        lock.try_lock().context(
            "This journal is in use. Resume with `rbx iu --manifest FILE` after it finishes",
        )?;
        let mut records = read_map(&self.journal)?;
        let mut result = Map::new();
        let mut errors = Map::new();
        let mut wrong = Vec::new();
        for file in self.files.iter().filter(|_| !self.verify) {
            match self.submit(root, route, file, &mut records) {
                Ok(heard) => wrong.extend(heard.map(|heard| format!("{}: {heard}", file.source))),
                Err(error) => {
                    errors.insert(file.source.clone(), json!(format!("{error:#}")));
                }
            }
        }
        let mut pending = Vec::new();
        let todo = self
            .files
            .iter()
            .filter(|file| !errors.contains_key(&file.source))
            .map(|file| {
                let row = records
                    .get(&file.source)
                    .filter(|row| same_upload(row, file))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                (file, row)
            })
            .collect::<Vec<_>>();
        let uploaded_by = Instant::now() + Duration::from_secs_f64(wait.min(120.));
        let deadline =
            Instant::now() + Duration::from_secs(self.moderation_wait.unwrap_or(0).min(600));
        let check = |(file, original): &(&Item, Value)| -> Result<(Value, Option<Value>)> {
            let mut row = original.clone();
            if !self.verify
                && row["assetId"].is_null()
                && let Some(op) = row["operationId"].as_str()
            {
                let left = uploaded_by.saturating_duration_since(Instant::now());
                let response = wait_for_upload(op, route, left.as_secs_f64())
                    .map_err(crate::cloud::command::cloud_error)?;
                row["assetId"] = json!(asset_id(&response));
                row["operation"] = response;
            }
            let Some(id) = file.asset_id.as_deref().or_else(|| row["assetId"].as_str()) else {
                return Ok((row, None));
            };
            ensure!(
                id.parse::<u64>().is_ok(),
                "Check asset IDs with `rbx iu --verify`"
            );
            let mut value = json!({"assetId":id});
            if self.verify || self.moderation_wait.is_some() {
                loop {
                    match route.metadata(id) {
                        Ok(metadata) => value["verification"] = file.check(&metadata),
                        Err(error) => {
                            value["verification"] =
                                json!({"available":false,"ok":false,"error":error.0.m});
                            break;
                        }
                    }
                    if !matches!(
                        value["verification"]["moderation"].as_str(),
                        Some("Reviewing" | "Pending")
                    ) || Instant::now() >= deadline
                    {
                        break;
                    }
                    thread::sleep(
                        Duration::from_secs(2)
                            .min(deadline.saturating_duration_since(Instant::now())),
                    );
                }
            }
            if self.details {
                value["operation"] = row["operation"].clone();
            }
            Ok((row, Some(value)))
        };
        for ((file, original), response) in crate::cloud::read_many(4, &todo, check) {
            match response {
                Ok((row, asset)) => {
                    if &row != original {
                        records.insert(file.source.clone(), row);
                        write_json_file(&self.journal, &records, true)?;
                    }
                    if let Some(value) = asset {
                        result.insert(file.source.clone(), value);
                    } else {
                        pending.push(file.source.clone());
                    }
                }
                Err(error) => {
                    errors.insert(file.source.clone(), json!(format!("{error:#}")));
                }
            }
        }
        if result.is_empty()
            && pending.is_empty()
            && let Some(error) = errors.values().next().and_then(Value::as_str)
        {
            bail!(
                "None of the {} files went through: {error}",
                self.files.len()
            );
        }
        let mut told = json!({"assets":result,"errors":errors,"pending":pending,"journal":self.journal,"next":(!pending.is_empty()).then_some("Resume by running the same command again (same --manifest, --journal, --name and creator flags); finished files are not uploaded twice")});
        if !wrong.is_empty() {
            told["soundsWrong"] = json!(wrong);
        }
        Ok(told)
    }
}

fn preview_name(root: &Path) -> String {
    format!(
        "Renium-{}",
        &sha256_hex(root.to_string_lossy().as_bytes())[..16]
    )
}

fn stage(root: &Path, files: &[Item], clean: bool) -> Result<Value> {
    use std::io::Write;
    ensure!(
        cfg!(windows),
        "Local staging requires a Windows Studio content directory. Check `rbx iu --help`"
    );
    let exe = crate::project::workflows::studio_executable()?;
    let version = exe
        .parent()
        .context("Studio version folder is unavailable")?;
    let versions = version
        .parent()
        .context("Studio versions folder is unavailable")?;
    let folder = preview_name(root);
    let path = root.join(".renium/staged-assets.json");
    let mut tracked = read_map(&path)?;
    if clean {
        let mut removed = Vec::new();
        tracked.retain(|_, entry| {
            let (Some(file), Some(hash)) = (entry["file"].as_str(), entry["sha256"].as_str())
            else {
                return true;
            };
            let file = Path::new(file);
            let Some(directory) = file.parent() else {
                return true;
            };
            let Some(version) = directory.parent().and_then(Path::parent) else {
                return true;
            };
            if version.parent() != Some(versions)
                || directory != version.join("content").join(&folder)
                || file.file_stem().is_none_or(|s| s != hash)
                || directory.is_symlink()
                || version.is_symlink()
                || version.join("content").is_symlink()
            {
                return true;
            }
            if fs::read(file).is_ok_and(|bytes| sha256_hex(&bytes) == hash)
                && fs::remove_file(file).is_ok()
            {
                removed.push(file.to_owned());
                let _ = fs::remove_dir(directory);
                false
            } else {
                file.exists()
            }
        });
        write_json_file(&path, &tracked, true)?;
        return Ok(json!({"removed":removed,"kept":tracked.len()}));
    }
    let dir = version.join("content").join(&folder);
    ensure!(
        version.join("content").is_dir()
            && !dir.is_symlink()
            && !version.join("content").is_symlink(),
        "Missing or redirected Studio content. Check `rbx iu --help`"
    );
    fs::create_dir_all(&dir)?;
    let mut uris = Map::new();
    for file in files {
        let bytes = fs::read(root.join(&file.source))?;
        ensure!(
            sha256_hex(&bytes) == file.sha256,
            "Source changed. Rerun `rbx iu --stage --manifest FILE`"
        );
        let (_, ext) = media(file, &bytes)?;
        let name = format!("{}.{ext}", file.sha256);
        let target = dir.join(&name);
        let uri = format!("rbxasset://{folder}/{name}");
        let key = target.display().to_string();
        if target.try_exists()? {
            ensure!(
                tracked.contains_key(&key) && !target.is_symlink() && fs::read(&target)? == bytes,
                "Unowned or edited local asset {}. Inspect `rbx iu --audit`",
                target.display()
            );
        } else {
            fs::File::create_new(&target)?.write_all(&bytes)?;
        }
        tracked.insert(
            key,
            json!({"file":target,"sha256":file.sha256,"uri":uri,"source":file.source}),
        );
        write_json_file(&path, &tracked, true)?;
        uris.insert(file.source.clone(), json!(uri));
    }
    Ok(json!({"uris":uris,"manifest":path}))
}

fn visit_refs(value: &mut Value, visit: &mut impl FnMut(&mut String)) {
    match value {
        Value::String(s) if s.starts_with("rbxasset://") => visit(s),
        Value::Array(values) => {
            for v in values {
                visit_refs(v, visit)
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                visit_refs(v, visit)
            }
        }
        _ => (),
    }
}

fn audit(project: &config::LoadedProject, journal: &Path, replace: bool) -> Result<Value> {
    use crate::settings::bytecode::{SettingsBytecode, encode_settings_bytecode};
    let root = &project.root;
    let tracked = read_map(&root.join(".renium/staged-assets.json"))?;
    let records = if replace {
        read_map(journal)?
    } else {
        Map::new()
    };
    let mut targets = Map::new();
    let prefix = format!("rbxasset://{}/", preview_name(root));
    for staged in tracked.values() {
        let (Some(source), Some(uri)) = (staged["source"].as_str(), staged["uri"].as_str()) else {
            continue;
        };
        if let Some(hash) = staged["sha256"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
            && uri.starts_with(&format!("{prefix}{hash}."))
            && let Some(record) = records.get(source)
            && record["item"]["sha256"] == staged["sha256"]
            && let Some(id) = record["assetId"].as_str()
            && id.parse::<u64>().is_ok()
        {
            targets.insert(uri.into(), json!(format!("rbxassetid://{id}")));
        }
    }
    let source = root.join(&project.project.source_root);
    let mut references = Vec::new();
    let mut replaced = 0usize;
    for path in storage::stores_beside(&source)? {
        let _lock = replace
            .then(|| crate::bytecode::acquire_settings_file_lock(&path))
            .transpose()?;
        let mut doc = SettingsBytecode::read_file(&path)?;
        let mut changed = false;
        for row in &mut doc.instances {
            for (name, value) in row.properties.iter_mut().chain(row.attributes.iter_mut()) {
                visit_refs(value, &mut |uri| {
                    if let Some(to) = targets.get(uri).and_then(Value::as_str) {
                        *uri = to.to_owned();
                        changed = true;
                        replaced += 1;
                    } else if uri.starts_with("rbxasset://Renium-") {
                        references.push(json!({"store":path,"id":row.settings_id,"name":row.name,"field":name,"uri":uri}));
                    }
                });
            }
        }
        if changed {
            ensure!(
                !path.is_symlink(),
                "{} is a link; replace in the project it leads to",
                path.display()
            );
            atomic_write_file(&path, &encode_settings_bytecode(&doc)?)?;
        }
    }
    Ok(json!({"replaced":replaced,"remainingTemporary":references.len(),"references":references}))
}

#[test]
fn resume_does_not_resubmit_an_operation_or_an_uncertain_upload() {
    let batch = Batch {
        files: Vec::new(),
        journal: PathBuf::from("journal.json"),
        resubmit: false,
        verify: false,
        moderation_wait: None,
        details: false,
    };
    let route = UploadRoute::OpenCloud(CloudAuth::Anonymous);
    let file = Item {
        source: "missing.png".into(),
        ..Default::default()
    };
    let mut records = Map::new();
    records.insert(
        file.source.clone(),
        json!({"item":file,"state":"submitted","operationId":"op"}),
    );
    batch
        .submit(Path::new(""), &route, &file, &mut records)
        .unwrap();
    assert_eq!(records[&file.source]["operationId"], "op");
    records.get_mut(&file.source).unwrap()["state"] = json!("submitting");
    let error = batch
        .submit(Path::new(""), &route, &file, &mut records)
        .unwrap_err();
    assert!(error.to_string().contains("got no answer"));
}

#[test]
fn verify_checks_creator_and_moderation_and_local_refs_are_exact() {
    let item = Item {
        group_id: Some(42),
        name: "Test".into(),
        asset_type: "Image".into(),
        ..Default::default()
    };
    let mut asset = json!({"assetId":"3","creationContext":{"creator":{"groupId":"42"}},"displayName":"Test","assetType":"Image","moderationResult":{"moderationState":"Reviewing"}});
    assert_eq!(item.check(&asset)["ok"], false);
    asset["moderationResult"]["moderationState"] = json!("Approved");
    assert_eq!(item.check(&asset)["ok"], true);
    let mut data = json!({"uri":"rbxasset://owned","other":"rbxassetid://4"});
    visit_refs(&mut data, &mut |uri| *uri = "rbxassetid://3".into());
    assert_eq!(
        data,
        json!({"uri":"rbxassetid://3","other":"rbxassetid://4"})
    );
}
