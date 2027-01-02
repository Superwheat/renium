//! What sounds are like that are no recording: files, assets of Roblox's
//! library and the saved Sounds of a project at the volume they play with.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};

use crate::app::output::print_json_output;
use crate::bytecode::find_records;
use crate::cloud::assets::named::{Asset, asset_id, listed, not_public};
use crate::cloud::assets::staged_files;
use crate::cloud::{API_ROOT, CloudAuth, DEFAULT_KEY_ENV, agent, read_many, read_response};
use crate::studio::sound::{Heard, listen};

const FETCHED_AT_ONCE: usize = 16;
const LARGEST: u64 = 64 << 20;
/// A sound longer than this many seconds is music or ambience, which plays
/// under the effects.
const LONG: f64 = 10.0;

/// A sound of Roblox's library: its name and what it is like, or why it could
/// not be heard here.
pub(crate) struct LibrarySound {
    asset: Option<Asset>,
    heard: Result<Heard>,
}

fn body(answer: std::result::Result<ureq::Response, ureq::Error>) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    let answer = answer.map_err(|error| match error {
        ureq::Error::Status(status, _) => anyhow::anyhow!("HTTP {status}"),
        error => anyhow::anyhow!("{error}"),
    })?;
    answer.into_reader().take(LARGEST).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The file of an asset, which Roblox gives anyone for a part of its library,
/// and for the rest to a key with the right to read assets.
fn file(id: u64) -> Result<Vec<u8>> {
    let public = agent().get(&format!(
        "https://assetdelivery.roblox.com/v1/asset?id={id}"
    ));
    let refused = match public.call() {
        Err(ureq::Error::Status(status @ (401 | 403), _)) => status,
        answer => return body(answer),
    };
    let Ok(key) = CloudAuth::from_env(false, DEFAULT_KEY_ENV, None, "rf") else {
        bail!("HTTP {refused}");
    };
    let place = format!("{API_ROOT}/asset-delivery-api/v1/assetId/{id}");
    let place = read_response(CloudAuth::follow("GET", key.request("GET", &place).call())?);
    let place = place.map_err(anyhow::Error::msg)?.body;
    let place = place["location"]
        .as_str()
        .context("Roblox gave no address")?;
    body(agent().get(place).call())
}

pub(crate) fn library(ids: impl IntoIterator<Item = u64>) -> HashMap<u64, LibrarySound> {
    let ids = Vec::from_iter(std::collections::BTreeSet::from_iter(ids));
    let sounds = read_many(FETCHED_AT_ONCE, &ids, |id| {
        let asset = Asset::of(*id)?;
        let heard = match &asset {
            Some(asset) if asset.is_sound() => file(*id).and_then(listen),
            _ => Err(anyhow::anyhow!("no sound")),
        };
        Ok(LibrarySound { asset, heard })
    });
    (sounds.filter_map(|(id, sound)| Some((*id, sound.ok()?)))).collect()
}

impl LibrarySound {
    /// What it is like at `gain` dB, or what is known of one that Roblox gives
    /// no file of here.
    pub(crate) fn told(&self, gain: f64) -> Option<String> {
        let heard = self.heard.as_ref().ok()?;
        let clicks = heard.clicks().map(|clicks| format!(", {clicks}"));
        Some(heard.told(gain) + &clicks.unwrap_or_default())
    }
}

/// A sound to tell of: what it is called, and the asset and volume of one that
/// is saved in the project.
struct Asked {
    title: String,
    id: Option<u64>,
    /// The file of one that is staged for a test.
    file: Option<PathBuf>,
    /// Whether a script names it, among other assets.
    written: bool,
    gain: f64,
    volume: f64,
}

fn decibels(factor: f64) -> f64 {
    20.0 * factor.max(1e-4).log10()
}

/// The path of the instance a reference of a record names.
fn referred(value: &Value) -> Option<String> {
    let names = value["pathSegments"].as_array()?;
    let names = names.iter().filter_map(Value::as_str).collect::<Vec<_>>();
    Some(names.join("."))
}

/// The Sounds and AudioPlayers saved at `place` or below, and the faults seen
/// without hearing them.
fn saved(place: &str) -> Result<(Vec<Asked>, Vec<String>)> {
    let fields = "AudioContent,Volume,SoundGroup";
    let records = find_records(Some(place), "is:Sound or is:AudioPlayer", fields)?;
    if records.is_empty() {
        bail!(
            "{place} is no sound file or asset ID, and no Sound is saved there. `rbx f is:Sound` lists the saved ones; for sounds that a script names give its file: `rbx rf src/PATH/Sounds.luau`"
        );
    }
    let groups = find_records(Some("SoundService"), "is:SoundGroup", "Volume").unwrap_or_default();
    let volume = |record: &Value| record["props"]["Volume"].as_f64().unwrap_or(1.0);
    let path = |record: &Value| record["path"].as_str().unwrap_or_default().to_string();
    let groups =
        (groups.iter().map(|group| (path(group), volume(group)))).collect::<HashMap<_, _>>();
    let above = |path: &str| {
        let ends = path.match_indices('.').map(|(at, _)| at);
        let above = ends.map(|end| path[..end].to_string()).collect::<Vec<_>>();
        above
            .into_iter()
            .filter(|path| groups.contains_key(path))
            .collect::<Vec<_>>()
    };
    let staged = std::cell::LazyCell::new(staged_files);
    let mut asked = Vec::new();
    let mut ungrouped = BTreeMap::<String, Vec<String>>::new();
    for record in &records {
        let (title, name) = (path(record), record["n"].as_str().unwrap_or_default());
        let content = record["props"]["AudioContent"].as_str().unwrap_or_default();
        let mut file = None;
        if content.starts_with("rbxasset://") {
            let Some((_, staged)) = staged.get(content) else {
                continue;
            };
            file = Some(staged.clone());
        }
        let group = referred(&record["props"]["SoundGroup"]);
        if group.is_none()
            && record["c"] == "Sound"
            && let Some(group) = above(&title).pop()
        {
            ungrouped.entry(group).or_default().push(name.to_string());
        }
        let led = group.iter().flat_map(|group| above(&format!("{group}.")));
        let led = led.map(|group| groups[&group]).product::<f64>();
        let volume = volume(record);
        asked.push(Asked {
            title,
            id: asset_id(content),
            file,
            written: false,
            gain: decibels(volume * led),
            volume,
        });
    }
    if asked.is_empty() {
        bail!(
            "{place} holds only sounds that come with Studio (rbxasset://), which play in every game; `rbx rf` hears files and uploaded sounds"
        );
    }
    let faults = ungrouped.into_iter().map(|(group, names)| {
        format!(
            "{group}: its volume and effects do not reach {}, whose SoundGroup is not set",
            listed(&names)
        )
    });
    Ok((asked, faults.collect()))
}

/// Names the sounds much louder or quieter than the middle of their kind, with
/// the volume that evens each.
fn uneven<'a>(sounds: impl Iterator<Item = (&'a Asked, &'a Heard)>) -> Vec<String> {
    const TOLD: usize = 10;
    let (music, effects) = sounds.partition::<Vec<_>, _>(|(_, heard)| heard.seconds > LONG);
    let mut told = Vec::new();
    for (kind, sounds, apart_from) in [("effects", effects, 8.0), ("long sounds", music, 5.0)] {
        let level = |(asked, heard): &(&Asked, &Heard)| heard.lufs + asked.gain;
        let mut levels = sounds.iter().map(level).collect::<Vec<_>>();
        levels.sort_by(f64::total_cmp);
        if levels.len() < 4 {
            continue;
        }
        let middle = levels[levels.len() / 2];
        for sound in &sounds {
            let apart = level(sound) - middle;
            if apart.abs() < apart_from || sound.0.gain <= -60.0 {
                continue;
            }
            let even = sound.0.volume * 10f64.powf(-apart / 20.0);
            let digits = 10f64.powf(1.0 - even.max(1e-4).log10().floor());
            let line = format!(
                "{}: {} dB {} than the middle of these {} {kind} ({} LUFS); Volume={} evens it",
                sound.0.title,
                apart.abs().round(),
                if apart > 0.0 { "louder" } else { "quieter" },
                sounds.len(),
                middle.round(),
                (even * digits).round() / digits,
            );
            told.push((apart.abs(), line));
        }
    }
    told.sort_by(|left, right| right.0.total_cmp(&left.0));
    let more = told.len().saturating_sub(TOLD);
    let told = told.into_iter().take(TOLD).map(|(_, line)| line);
    let more = (more > 0).then(|| format!("{more} more stand out less"));
    told.chain(more).collect()
}

/// The numbers in a script that may be IDs of sounds and the uris of `staged`
/// ones, each with the key it is written under.
fn written(script: &str, staged: &HashMap<String, (String, PathBuf)>) -> Vec<Asked> {
    static STAGED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"rbxasset://Renium-\w+/\w+\.\w+").expect("valid uri of a staged file")
    });
    static NAMED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b\d{7,}\b").expect("valid asset numbers"));
    static KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^\s*(?:(?:local|const)\s+)?(?:\["?)?([\w.]+)"?\]?\s*="#).expect("valid key")
    });
    let mut sounds = Vec::<Asked>::new();
    for line in script.lines() {
        let key = KEY.captures(line).map(|key| format!("{} ", &key[1]));
        for id in NAMED.find_iter(line) {
            let Ok(id) = id.as_str().parse::<u64>() else {
                continue;
            };
            if sounds.iter().any(|sound| sound.id == Some(id)) {
                continue;
            }
            sounds.push(Asked {
                title: format!("{}{id}", key.as_deref().unwrap_or_default()),
                id: Some(id),
                file: None,
                written: true,
                gain: 0.0,
                volume: 1.0,
            });
        }
        for uri in STAGED.find_iter(line) {
            let Some((source, file)) = staged.get(uri.as_str()) else {
                continue;
            };
            if sounds.iter().any(|sound| sound.file.as_ref() == Some(file)) {
                continue;
            }
            sounds.push(Asked {
                title: format!("{}{source}", key.as_deref().unwrap_or_default()),
                id: None,
                file: Some(file.clone()),
                written: true,
                gain: 0.0,
                volume: 1.0,
            });
        }
    }
    sounds
}

/// `rbx rf` on sounds: files, asset IDs and what is saved at a path.
pub(crate) fn command(words: &[String]) -> Result<()> {
    let mut asked = Vec::new();
    let mut files = HashMap::new();
    let mut faults = Vec::new();
    for word in words {
        let one = |id| Asked {
            title: word.clone(),
            id,
            file: None,
            written: false,
            gain: 0.0,
            volume: 1.0,
        };
        if let Some("luau" | "lua") = Path::new(word).extension().and_then(OsStr::to_str) {
            let script = fs::read_to_string(word);
            let script = script.with_context(|| format!("Could not read {word}"))?;
            let sounds = written(&script, &staged_files());
            if sounds.is_empty() {
                bail!("{word} names no asset ID");
            }
            asked.extend(sounds);
        } else if Path::new(word).is_file() {
            let heard = fs::read(word).map_err(Into::into).and_then(listen);
            files.insert(
                word.clone(),
                heard.with_context(|| format!("Could not read {word}"))?,
            );
            asked.push(one(None));
        } else if let Some(id) = asset_id(word) {
            asked.push(one(Some(id)));
        } else {
            let (sounds, seen) = saved(word)?;
            asked.extend(sounds);
            faults.extend(seen);
        }
    }
    let staged = asked
        .iter()
        .filter_map(|sound| Some((&sound.title, sound.file.as_ref()?)))
        .collect::<Vec<_>>();
    let staged = read_many(FETCHED_AT_ONCE, &staged, |(_, file)| {
        listen(fs::read(file)?)
    });
    files.extend(staged.filter_map(|((title, _), heard)| Some((title.to_string(), heard.ok()?))));
    let library = library(asked.iter().filter_map(|sound| sound.id));
    let mut lines = Vec::new();
    let mut heard = Vec::new();
    let mut unheard = BTreeMap::<String, Vec<String>>::new();
    let mut owned = BTreeMap::<&str, Vec<String>>::new();
    for sound in &asked {
        let found = sound.id.and_then(|id| library.get(&id));
        let asset = found.and_then(|found| found.asset.as_ref());
        let is_sound = asset.is_some_and(Asset::is_sound);
        if sound.written && found.is_some() && !is_sound {
            continue;
        }
        let title = match (asset, sound.id) {
            (Some(asset), Some(id)) if asset_id(&sound.title) == Some(id) => {
                format!("{id} {:?}", asset.name)
            }
            _ => sound.title.clone(),
        };
        let owner = asset.and_then(|asset| asset.private_to.as_deref());
        if let Some(owner) = owner {
            owned.entry(owner).or_default().push(title.clone());
        }
        let known = files.get(&sound.title);
        let error = match (known, found.map(|found| &found.heard)) {
            (Some(known), _) | (None, Some(Ok(known))) => {
                lines.push(format!("{title}: {}", known.told(sound.gain)));
                faults.extend(known.clicks().map(|clicks| format!("{title}: {clicks}")));
                heard.push((sound, known));
                continue;
            }
            (None, Some(Err(error))) => format!("{error:#}"),
            (None, None) if sound.file.is_some() => {
                "its staged file is gone; `rbx iu --stage` puts it back".to_string()
            }
            (None, None) => "Roblox did not answer".to_string(),
        };
        let why = match (sound.id, asset) {
            (None, _) if sound.file.is_some() => error,
            (None, _) => "names no sound of Roblox's library".to_string(),
            (Some(id), None) if found.is_some() => format!("Roblox has no asset {id}"),
            (_, Some(asset)) if !is_sound => format!("no sound but of type {}", asset.kind),
            _ if owner.is_some() => continue,
            _ if error == "HTTP 401" => UNREAD.to_string(),
            _ => format!("Roblox gives no file of it: {error}"),
        };
        unheard.entry(why).or_default().push(title);
    }
    let unread = unheard.remove(UNREAD);
    let unheard = unheard.into_iter();
    faults.extend(unheard.map(|(why, titles)| format!("{}: {why}", listed(&titles))));
    faults.extend(uneven(heard.into_iter()));
    let mut result = json!({ "sounds": lines });
    if !faults.is_empty() {
        result["soundsWrong"] = json!(faults);
    }
    if !owned.is_empty() {
        let owned = owned
            .iter()
            .map(|(owner, titles)| not_public(titles, owner));
        result["notPublic"] = owned.collect();
    }
    if let Some(titles) = unread {
        result["notHeard"] = json!(format!("{}: {UNREAD}", listed(&titles)));
    }
    print_json_output(&result, false)
}

const UNREAD: &str = "Roblox gives the file only to an API key that may read assets (`rbx oc key add NAME`, scope legacy-asset:manage); the sound plays in every game, and a recording of Play tells how loud it is";

#[cfg(test)]
mod tests {
    #[test]
    fn a_script_names_its_sounds_by_their_keys() {
        let script = r#"local Theme = "rbxassetid://1837863083"
	const Rain = "rbxassetid://1837863084"
	[Enum.Material.Grass] = { 9118685591, 9118686853 },
	["Boss Roar"] = 9118685591,
	{ Key = "Duck", SoundId = 99644023500630, Price = 3000 },
	Horn = "rbxasset://Renium-0a/1b.ogg",
	Step = "rbxasset://sounds/step.mp3","#;
        let horn = ("audio/horn.ogg".to_string(), "horn".into());
        let staged = [("rbxasset://Renium-0a/1b.ogg".to_string(), horn)].into();
        let sounds = super::written(script, &staged).into_iter();
        assert_eq!(
            Vec::from_iter(sounds.map(|sound| sound.title)),
            [
                "Theme 1837863083",
                "Rain 1837863084",
                "Enum.Material.Grass 9118685591",
                "Enum.Material.Grass 9118686853",
                "99644023500630",
                "Horn audio/horn.ogg"
            ]
        );
    }

    /// The volume and the group's volume count, and a few sounds have no middle.
    #[test]
    fn the_sound_that_stands_out_is_told_with_the_volume_that_evens_it() {
        use crate::studio::sound::{listen, tests::wav};
        let tone = |peak: f64| {
            let turn = std::f64::consts::TAU / 48.0;
            let wave = (0..48_000).map(|at| [(peak * (turn * f64::from(at)).sin()) as f32; 2]);
            listen(wav(&wave.collect::<Vec<_>>())).unwrap()
        };
        let asked = |title: &str, volume: f64| super::Asked {
            title: title.into(),
            id: None,
            file: None,
            written: false,
            gain: super::decibels(volume),
            volume,
        };
        let mut sounds =
            Vec::from(["Step", "Coin", "Click"].map(|name| (asked(name, 0.5), tone(0.1))));
        sounds.push((asked("Boss", 0.5), tone(0.7)));
        let told = |sounds: &[(super::Asked, crate::studio::sound::Heard)]| {
            super::uneven(sounds.iter().map(|(asked, heard)| (asked, heard)))
        };
        let of_boss = told(&sounds);
        assert_eq!(of_boss.len(), 1, "{of_boss:?}");
        assert!(
            of_boss[0].starts_with("Boss: 17 dB louder than the middle of these 4 effects (")
                && of_boss[0].ends_with("; Volume=0.071 evens it"),
            "{of_boss:?}"
        );
        assert!(told(&sounds[1..]).is_empty());
        sounds[3].0 = asked("Boss", 0.0);
        assert!(told(&sounds).is_empty(), "a silent one is meant");
    }
}
