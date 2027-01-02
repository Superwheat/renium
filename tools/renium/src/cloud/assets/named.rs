//! What an asset id names, as Roblox tells anyone, and whether the property
//! or the command it is given to can load it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rbx_dom_weak::types::VariantType;
use rbx_reflection::DataType;
use regex::Regex;
use serde_json::{Value, json};

use crate::cloud::{API_ROOT, read_many};

pub(super) const ASKED_AT_ONCE: usize = 16;

/// The types the Creator Store searches.
#[derive(Clone, Copy, clap::ValueEnum)]
#[value(rename_all = "PascalCase")]
pub(crate) enum StoreType {
    Model,
    #[value(aliases = ["image", "picture", "texture"])]
    Decal,
    #[value(alias = "sound")]
    Audio,
    Music,
    #[value(alias = "sfx")]
    SoundEffect,
    #[value(alias = "mesh")]
    MeshPart,
    Plugin,
    Video,
    #[value(alias = "font")]
    FontFamily,
}

pub(crate) struct Asset {
    /// Its type as `Enum.AssetType` names it.
    pub(crate) kind: String,
    pub(crate) name: String,
    /// Who owns a sound or video that other games may not play.
    pub(crate) private_to: Option<String>,
    /// The image one of `SHOWS_IMAGE` shows, where the store or the open place
    /// tells it.
    image: Option<u64>,
}

/// The types whose asset is an instance that shows an image, and its property
/// that names the image.
const SHOWS_IMAGE: [(&str, &str); 5] = [
    ("Decal", "Texture"),
    ("Face", "Texture"),
    ("Shirt", "ShirtTemplate"),
    ("Pants", "PantsTemplate"),
    ("TShirt", "Graphic"),
];

impl Asset {
    fn image_property(&self) -> Option<&'static str> {
        let mut types = SHOWS_IMAGE.iter();
        types.find_map(|(kind, property)| (self.kind == *kind).then_some(*property))
    }

    pub(crate) fn is_sound(&self) -> bool {
        self.kind.ends_with("Audio")
    }

    /// The asset in a sentence: `901 is the decal "Coin"`.
    fn told(&self, id: u64) -> String {
        format!("{id} is the {} {:?}", self.kind.to_lowercase(), self.name)
    }
}

/// The id in `1818`, `rbxassetid://1818`, `roblox.com/asset/?id=1818` or a
/// link to the asset's page.
pub(crate) fn asset_id(text: &str) -> Option<u64> {
    static FORMS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)^\s*(?:rbxassetid://|(?:https?://)?(?:(?:www|create)\.)?roblox\.com/asset/?\?id=)?(\d+)\s*$|^\s*(?:https?://)?(?:www|create)\.roblox\.com/(?:[a-z-]+/)*?(?:asset|library|catalog)/(\d+)(?:[/?#].*)?$",
        )
        .expect("valid asset id forms")
    });
    let found = FORMS.captures(text)?;
    let id = found.get(1).or(found.get(2))?.as_str().parse().ok()?;
    (id > 0).then_some(id)
}

/// `asset_id` of a command line argument.
pub(crate) fn given_id(text: &str) -> Result<std::num::NonZeroU64, String> {
    (asset_id(text).and_then(std::num::NonZeroU64::new))
        .ok_or_else(|| "give the number of an asset, rbxassetid://ID or its store link".to_string())
}

fn address(id: u64) -> String {
    format!("rbxassetid://{id}")
}

/// An edit goes on without its check when that takes longer.
const ANSWER_WITHIN: Duration = Duration::from_secs(3);
/// For what does not go on without an answer, on a bad connection.
const SLOW_ANSWER: Duration = Duration::from_secs(10);

/// What `url` answers anyone, an error status included.
pub(super) fn public(url: &str) -> Result<Value> {
    public_within(url, ANSWER_WITHIN)
}

fn public_within(url: &str, limit: Duration) -> Result<Value> {
    #[cfg(test)]
    if url.contains("/assets/") && !url.contains("//127.") {
        return tests::public_within(url, limit);
    }
    let asked = std::time::Instant::now();
    let response = match crate::cloud::agent().get(url).timeout(limit).call() {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        // Windows ends a wait some milliseconds early.
        Err(_) if asked.elapsed() + Duration::from_millis(50) >= limit => {
            bail!("no answer within {} s", limit.as_secs())
        }
        Err(error) => bail!("{error}"),
    };
    let response = crate::cloud::read_response(response).map_err(anyhow::Error::msg)?;
    Ok(response.body)
}

/// What is said of sounds and videos of `owner` that other games may not play.
pub(crate) fn not_public(names: &[String], owner: &str) -> String {
    let named = listed(names);
    format!("{named}: not public, they play only in games that {owner} owns or shared them with")
}

pub(crate) fn listed(names: &[String]) -> String {
    const NAMED: usize = 8;
    let named = names[..names.len().min(NAMED)].join(", ");
    match names.len().saturating_sub(NAMED) {
        0 => named,
        more => format!("{named} and {more} more"),
    }
}

/// The Creator Store's record of the asset `id`.
fn store_record(id: u64) -> Result<Value> {
    public(&format!("{API_ROOT}/toolbox-service/v2/assets/{id}"))
}

impl Asset {
    /// The asset `id`, or None where Roblox says it has none.
    pub(crate) fn of(id: u64) -> Result<Option<Self>> {
        Self::of_within(id, ANSWER_WITHIN)
    }

    fn of_within(id: u64, limit: Duration) -> Result<Option<Self>> {
        let url = format!("https://economy.roblox.com/v2/assets/{id}/details");
        let told = public_within(&url, limit)?;
        if matches!(told["errors"][0]["code"].as_u64(), Some(5 | 20)) {
            return Ok(None);
        }
        let number = told["AssetTypeId"]
            .as_u64()
            .context("Roblox gave no asset type")?;
        let database =
            rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
        let kind = (database.enums.get("AssetType").into_iter())
            .flat_map(|types| &types.items)
            .find(|(_, value)| u64::from(**value) == number)
            .map(|(kind, _)| kind.to_string())
            .with_context(|| format!("Roblox gave the unknown asset type {number}"))?;
        let name = told["Name"].as_str().unwrap_or_default().trim().to_string();
        let is_private =
            told["IsPublicDomain"] == false && matches!(kind.as_str(), "Audio" | "Video");
        let owner = told["Creator"]["Name"].as_str().filter(|_| is_private);
        Ok(Some(Self {
            kind,
            name,
            private_to: owner.map(str::to_string),
            image: None,
        }))
    }
}

/// The image of a decal the store has with this record: it tells none for
/// most decals made before 2020.
pub(crate) fn store_image(record: &Value) -> Option<u64> {
    record["asset"]["textureId"].as_u64().filter(|id| *id > 0)
}

/// The type of asset a property of this name loads. None for a name that no
/// class gives to an asset.
fn loaded_kind(property: &str) -> Option<&'static str> {
    const KINDS: [(&str, &str); 12] = [
        ("mesh", "Mesh"),
        ("sound", "Audio"),
        ("audio", "Audio"),
        ("animation", "Animation"),
        ("video", "Video"),
        ("image", "Image"),
        ("texture", "Image"),
        ("skybox", "Image"),
        ("icon", "Image"),
        ("map", "Image"),
        ("graphic", "Image"),
        ("template", "Image"),
    ];
    let lower = property.to_ascii_lowercase();
    if lower == "asset" {
        return Some("Audio");
    }
    let (_, kind) = KINDS.iter().find(|(part, _)| lower.contains(part))?;
    let database = rbx_reflection_database::get().ok()?;
    let mut held = (database.classes.values()).flat_map(|class| &class.properties);
    held.any(|(name, descriptor)| {
        name.eq_ignore_ascii_case(property)
            && matches!(
                descriptor.data_type,
                DataType::Value(VariantType::Content | VariantType::ContentId)
            )
    })
    .then_some(*kind)
}

/// The asset a value given to `property` names, with the type of asset the
/// property loads. A name that loads none gives one only for a whole address.
fn named(property: &str, value: &Value) -> Option<(u64, Option<&'static str>)> {
    let text = value.as_str().or_else(|| value["value"].as_str());
    let addressed = text.is_some_and(|text| text.starts_with("rbxassetid://"));
    if !addressed && text.is_none_or(|text| asset_id(text).is_none()) && !value.is_u64() {
        return None;
    }
    let kind = loaded_kind(property);
    if kind.is_none() && !addressed {
        return None;
    }
    let id = text.map_or_else(|| value.as_u64(), asset_id)?;
    Some((id, kind))
}

/// The images that a connected Studio finds in `assets`, each given with the
/// property that names its image, in their order; none at all where no Studio
/// is.
fn studio_images(assets: impl Iterator<Item = (u64, &'static str)>) -> Vec<Option<u64>> {
    let assets = assets.map(|(id, property)| format!("{{ '{}', '{property}' }}", address(id)));
    let code = format!(
        "local out = {{}} for index, asset in {{ {} }} do local ok, image = pcall(function() return game:GetObjects(asset[1])[1][asset[2]] end) out[index] = ok and image or false end return out",
        assets.collect::<Vec<_>>().join(", ")
    );
    let answer = crate::bytecode::missing::edit_answer(None, || Ok(code), false);
    let images = answer.ok().flatten().unwrap_or_default();
    let images = images.as_array().into_iter().flatten();
    images.map(|image| asset_id(image.as_str()?)).collect()
}

const UNTOLD_IMAGE: &str = "which loads as no picture, and only Studio can read its image: run this again with the place open, or take a decal that `rbx as` lists with a textureId";

/// The assets `text` lists by their ids or links, or None for words to search.
pub(crate) fn listed_ids(text: &str) -> Option<Vec<u64>> {
    let words = text.split([',', ' ']).filter(|word| !word.is_empty());
    let ids = words.map(asset_id).collect::<Option<Vec<_>>>()?;
    (!ids.is_empty()).then_some(ids)
}

/// How to come by an asset of the type a property loads.
fn finds(kind: &str) -> &'static str {
    match kind {
        "Image" => "; `rbx as \"TEXT\" --type Decal` finds pictures",
        "Audio" => "; `rbx as \"TEXT\" --type Audio` finds sounds",
        "Mesh" => {
            "; `rbx as \"TEXT\" --type MeshPart` finds meshes and `rbx ai ID` inserts one as a part"
        }
        _ => "",
    }
}

/// Assets by id as Roblox told them, None for an id it has no asset for. One
/// it did not answer for is not among them.
pub(crate) struct Assets(HashMap<u64, Option<Asset>>);

impl Assets {
    /// What each of `ids` is, for a list of them.
    pub(crate) fn records(ids: &[u64]) -> Vec<Value> {
        let Self(told) = Self::asked(ids.iter().copied());
        let record = |id: &u64| {
            let Some(asset) = told.get(id) else {
                return json!({ "id": id, "problem": "Roblox did not answer" });
            };
            let Some(asset) = asset else {
                return json!({ "id": id, "problem": "Roblox has no such asset" });
            };
            let mut record = json!({ "id": id, "name": asset.name, "type": asset.kind });
            if let Some(image) = asset.image {
                record["textureId"] = json!(image);
            }
            record
        };
        ids.iter().map(record).collect()
    }

    fn asked(ids: impl IntoIterator<Item = u64>) -> Self {
        let ids = ids.into_iter().collect::<BTreeSet<_>>();
        let ids = ids.into_iter().collect::<Vec<_>>();
        let told = read_many(ASKED_AT_ONCE, &ids, |id| {
            let mut asset = Asset::of(*id)?;
            if let Some(decal) = asset.as_mut().filter(|asset| asset.kind == "Decal") {
                decal.image = store_image(&store_record(*id)?);
            }
            Ok(asset)
        });
        let mut told =
            (told.filter_map(|(id, asset)| Some((*id, asset.ok()?)))).collect::<HashMap<_, _>>();
        let mut untold = (told.iter_mut())
            .filter_map(|(id, asset)| {
                let asset = asset.as_mut().filter(|asset| asset.image.is_none())?;
                Some(((*id, asset.image_property()?), asset))
            })
            .collect::<Vec<_>>();
        if !untold.is_empty() {
            let images = studio_images(untold.iter().map(|(asked, _)| *asked));
            for ((_, asset), image) in untold.iter_mut().zip(images) {
                asset.image = image;
            }
        }
        Self(told)
    }

    /// The assets that values name, each given with its property or, as
    /// `@NAME`, its attribute.
    pub(crate) fn given<'a>(values: impl IntoIterator<Item = (String, &'a mut Value)>) -> Self {
        let named = |(property, value): (String, &mut Value)| Some(named(&property, value)?.0);
        Self::asked(values.into_iter().filter_map(named))
    }

    /// Gives `value` the form `property` loads: the image in place of the
    /// decal or shirt that shows it, which is told, and the address in place
    /// of a link. An asset the property cannot load is refused; a value that only
    /// a script reads is told of.
    pub(crate) fn settle(&self, property: &str, value: &mut Value) -> Result<Option<String>> {
        let Some((id, kind)) = named(property, value) else {
            return Ok(None);
        };
        if kind.is_some() {
            *value = json!(address(id));
        }
        let asset = match (self.0.get(&id), kind) {
            (Some(Some(asset)), _) => asset,
            (Some(None), Some(kind)) => {
                bail!("{property}: Roblox has no asset {id}{}", finds(kind))
            }
            (Some(None), None) => {
                return Ok(Some(format!("{property}: Roblox has no asset {id}")));
            }
            (None, Some(_)) => {
                return Ok(Some(format!(
                    "{property}: Roblox did not answer what asset {id} is; set unchecked"
                )));
            }
            (None, None) => return Ok(None),
        };
        let told = asset.told(id);
        if asset.image_property().is_some() && kind.is_none_or(|kind| kind == "Image") {
            let Some(image) = asset.image else {
                let fault = format!("{property}: {told}, {UNTOLD_IMAGE}");
                return match kind {
                    Some(_) => bail!(fault),
                    None => Ok(Some(fault)),
                };
            };
            *value = json!(address(image));
            return Ok(Some(format!(
                "{property}: {told}; set to its image {image}"
            )));
        }
        if let Some(kind) = kind
            && !asset.kind.ends_with(kind)
        {
            bail!(
                "{property} takes an asset of type {kind}, and {id} is of type {} ({:?}){}",
                asset.kind,
                asset.name,
                finds(kind)
            );
        }
        Ok(None)
    }

    /// The sounds and videos among them that not every game may play.
    pub(crate) fn not_public(&self) -> Vec<String> {
        let mut owned = BTreeMap::<&str, Vec<String>>::new();
        for (id, asset) in &self.0 {
            if let Some(Asset {
                private_to: Some(owner),
                name,
                ..
            }) = asset
            {
                owned
                    .entry(owner)
                    .or_default()
                    .push(format!("{name:?} {id}"));
            }
        }
        let told = owned.into_iter().map(|(owner, mut names)| {
            names.sort();
            not_public(&names, owner)
        });
        told.collect()
    }

    /// `settle` over all of `values`, with what it told.
    pub(crate) fn settle_all<'a>(
        values: impl IntoIterator<Item = (String, &'a mut Value)>,
    ) -> Result<Vec<String>> {
        let mut values = values.into_iter().collect::<Vec<_>>();
        let assets = Self::given(
            values
                .iter_mut()
                .map(|(name, value)| (name.clone(), &mut **value)),
        );
        let mut told = Vec::new();
        for (name, value) in &mut values {
            told.extend(assets.settle(name, value)?);
        }
        told.extend(assets.not_public());
        Ok(told)
    }
}

/// Notes under `assets` what `settle` told of the values of an edit.
pub(crate) fn note_settled(result: &mut Value, told: Vec<String>) {
    if !told.is_empty() {
        result["assets"] = json!(told);
    }
}

/// What is wrong with the asset addresses that scripts have now and had not
/// before, given each text as before and now: decals and clothes, which load
/// nowhere, ids of no asset, and sounds that not every game may play.
pub(crate) fn script_faults(texts: &[(&str, &str)]) -> Vec<String> {
    static ADDRESS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"rbxassetid://(\d+)").expect("valid asset address"));
    let ids = |text: &str| {
        let ids = ADDRESS.captures_iter(text);
        ids.filter_map(|id| id[1].parse::<u64>().ok())
            .collect::<BTreeSet<_>>()
    };
    let new = (texts.iter()).flat_map(|(before, now)| &ids(now) - &ids(before));
    let assets = Assets::asked(new);
    let mut faults = (assets.0.iter())
        .filter_map(|(id, asset)| {
            let Some(asset) = asset else {
                return Some(format!("Roblox has no asset {id}"));
            };
            let told = asset.told(*id);
            asset.image_property().map(|_| match asset.image {
                Some(image) => format!(
                    "{told}, which loads as no picture; its image is {}",
                    address(image)
                ),
                None => format!("{told}, {UNTOLD_IMAGE}"),
            })
        })
        .collect::<Vec<_>>();
    faults.sort();
    faults.extend(assets.not_public());
    faults
}

/// The type of the asset `id`, which an insert is to put into Studio, refused
/// where it is not the type `wanted`.
pub(crate) fn inserted_kind(id: u64, wanted: Option<&str>) -> Result<String> {
    // Without an answer nothing is inserted, so a slow one gets a second try.
    let asset = Asset::of(id)
        .or_else(|_| Asset::of_within(id, SLOW_ANSWER))
        .with_context(|| format!("Could not ask Roblox what asset {id} is"))?;
    let Some(asset) = asset else {
        bail!("Roblox has no asset {id}; `rbx as \"TEXT\"` finds ones to insert");
    };
    let is = |wanted: &str| {
        use clap::ValueEnum;
        let known = StoreType::from_str(wanted, true).ok();
        let known = known.and_then(|known| known.to_possible_value());
        let wanted = known.as_ref().map_or(wanted, |known| known.get_name());
        let shown = |kind: &str| if kind == "Image" { "Decal" } else { kind }.to_ascii_lowercase();
        shown(wanted) == shown(&asset.kind)
    };
    match wanted {
        Some(wanted) if !is(wanted) => bail!(
            "{id} is of type {} ({:?}), not {wanted}; `rbx ai {id}` without --type inserts it",
            asset.kind,
            asset.name
        ),
        _ => Ok(asset.kind),
    }
}

/// The price in a store record, None for a free asset.
pub(crate) fn price(record: &Value) -> Option<String> {
    let price = &record["creatorStoreProduct"]["purchasePrice"];
    let digits = price["quantity"]["significand"].as_f64()?;
    let exponent = i32::try_from(price["quantity"]["exponent"].as_i64()?).ok()?;
    let currency = price["currencyCode"].as_str()?;
    (digits > 0.0).then(|| format!("{:.2} {currency}", digits * 10f64.powi(exponent)))
}

/// `error`, by which Studio refused to insert the asset `id`, as what to do
/// about it where the asset has to be bought.
pub(crate) fn insert_error(id: u64, error: anyhow::Error) -> anyhow::Error {
    if !format!("{error:#}").contains("does not have permission") {
        return error;
    }
    match store_record(id).ok().as_ref().and_then(price) {
        Some(price) => anyhow::anyhow!(
            "Asset {id} costs {price}, and the account signed in to Studio has not bought it; buy it at https://create.roblox.com/store/asset/{id}, then run `rbx ai {id}` again"
        ),
        None => error.context(format!(
            "The account signed in to Studio may not use asset {id}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers in the form of Roblox's own, for a few ids.
    pub(super) fn public_within(url: &str, limit: Duration) -> Result<Value> {
        let mut ids = url.split('/').filter_map(|part| part.parse::<u64>().ok());
        let Some(id) = ids.next_back() else {
            bail!("no answer")
        };
        if url.contains("/toolbox-service/") {
            return Ok(match id {
                901 => json!({"asset": {"textureId": 911}}),
                902 => json!({"asset": {"textureId": 0}}),
                903 => {
                    json!({"creatorStoreProduct": {"purchasePrice": {"currencyCode": "USD", "quantity": {"significand": 9990000000u64, "exponent": -9}}}})
                }
                _ => json!({"status": 404}),
            });
        }
        let (number, name) = match id {
            901 => (13, "Coin "),
            902 => (13, "Hidden"),
            903 => (10, "Trees"),
            904 | 1_000_904 => (3, "Punch"),
            905 => (4, "Rock"),
            906 => (61, "Wave"),
            907 => (11, "Hoodie"),
            // Told after nine seconds.
            910 if limit > Duration::from_secs(9) => (13, "Late"),
            908 | 909 => (3, "Theme"),
            911 => (1, "Coin"),
            999 => return Ok(json!({"errors": [{"code": 20}]})),
            _ => bail!("no answer"),
        };
        Ok(json!({
            "AssetId": id, "AssetTypeId": number, "Name": name,
            "IsPublicDomain": !matches!(id, 908 | 909), "Creator": {"Name": "Studio X"},
        }))
    }

    #[test]
    fn an_insert_waits_longer_for_a_slow_answer_and_says_when_none_came() {
        assert!(Asset::of(910).is_err());
        assert_eq!(inserted_kind(910, None).unwrap(), "Decal");
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/v2/assets/1/details",
            silent.local_addr().unwrap()
        );
        let error = super::public_within(&url, Duration::from_secs(1)).unwrap_err();
        assert_eq!(error.to_string(), "no answer within 1 s");
    }

    #[test]
    fn a_list_of_ids_is_told_instead_of_searched() {
        for words in ["smoke", "smoke 4x4", "901 coin", " "] {
            assert_eq!(listed_ids(words), None, "{words}");
        }
        let ids = listed_ids("rbxassetid://901, 904 999,1").unwrap();
        assert_eq!(
            Assets::records(&ids),
            [
                json!({ "id": 901, "name": "Coin", "type": "Decal", "textureId": 911 }),
                json!({ "id": 904, "name": "Punch", "type": "Audio" }),
                json!({ "id": 999, "problem": "Roblox has no such asset" }),
                json!({ "id": 1, "problem": "Roblox did not answer" }),
            ]
        );
    }

    #[test]
    fn a_property_gets_an_asset_it_loads_or_the_reason_why_not() {
        for (property, given, stored) in [
            ("Image", json!("rbxassetid://901"), "rbxassetid://911"),
            ("image", json!(901), "rbxassetid://911"),
            (
                "Texture",
                json!("https://create.roblox.com/store/asset/901/Coin"),
                "rbxassetid://911",
            ),
            (
                "@Icon",
                json!({"_type": "Text", "value": "rbxassetid://901"}),
                "rbxassetid://911",
            ),
            (
                "SkyboxBk",
                json!("http://www.roblox.com/asset/?id=911"),
                "rbxassetid://911",
            ),
            ("SoundId", json!("904"), "rbxassetid://904"),
            ("MeshId", json!("rbxassetid://905"), "rbxassetid://905"),
            ("AnimationId", json!("rbxassetid://906"), "rbxassetid://906"),
            ("Image", json!("rbxassetid://1"), "rbxassetid://1"),
        ] {
            let mut value = given.clone();
            let told = Assets::settle_all([(property.to_string(), &mut value)]).unwrap();
            assert_eq!(value, stored, "{property}={given}");
            let tells = ["901", "//1\""]
                .iter()
                .any(|id| given.to_string().contains(id));
            assert_eq!(told.len(), usize::from(tells), "{told:?}");
        }
        for (property, given) in [
            ("Transparency", json!(901)),
            ("Text", json!("901")),
            ("ImageTransparency", json!(1)),
            ("@Image", json!(901)),
            ("Value", json!("rbxassetid://903")),
            ("Image", json!("rbxasset://textures/face.png")),
        ] {
            let mut value = given.clone();
            Assets::settle_all([(property.to_string(), &mut value)]).unwrap();
            assert_eq!(value, given);
        }
        for (property, id, reason) in [
            (
                "SoundId",
                903,
                "SoundId takes an asset of type Audio, and 903 is of type Model (\"Trees\")",
            ),
            (
                "MeshId",
                901,
                "MeshId takes an asset of type Mesh, and 901 is of type Decal",
            ),
            ("Image", 902, "only Studio can read its image"),
            (
                "ShirtTemplate",
                907,
                "ShirtTemplate: 907 is the shirt \"Hoodie\", which loads as no picture",
            ),
            ("Image", 999, "Image: Roblox has no asset 999"),
        ] {
            let refused = Assets::settle_all([(property.to_string(), &mut json!(id))]);
            let refused = refused.unwrap_err().to_string();
            assert!(refused.contains(reason), "{refused}");
        }
        crate::daemon::TEST_DAEMON.set(Some(|_, parameters| {
            let code = parameters["code"].as_str().unwrap();
            crate::studio::automation::validate_luau_syntax(code).unwrap();
            let is_shirt = code.contains("{ 'rbxassetid://907', 'ShirtTemplate' }");
            let image = if is_shirt { 917 } else { 912 };
            json!({"results": [[format!("http://www.roblox.com/asset/?id={image}")]]})
        }));
        for (property, id, image) in [("Image", 902, 912), ("ShirtTemplate", 907, 917)] {
            let mut hidden = json!(id);
            let told = Assets::settle_all([(property.to_string(), &mut hidden)]);
            assert_eq!((told.unwrap().len(), hidden), (1, json!(address(image))));
        }
        crate::daemon::TEST_DAEMON.set(None);
        let (before, now) = ("rbxassetid://999", "rbxassetid://999 rbxassetid://901");
        assert_eq!(script_faults(&[("", before)]), ["Roblox has no asset 999"]);
        let faults = script_faults(&[(before, now), ("", "rbxassetid://904")]);
        assert!(faults.len() == 1 && faults[0].ends_with("its image is rbxassetid://911"));
        let not_public = "\"Theme\" 908, \"Theme\" 909: not public, they play only in games that Studio X owns or shared them with";
        let (mut sound, mut player) = (json!(908), json!("909"));
        let values = [("SoundId", &mut sound), ("Asset", &mut player)];
        let values = values.map(|(name, value)| (name.to_string(), value));
        assert_eq!(Assets::settle_all(values).unwrap(), [not_public]);
        assert_eq!(player, "rbxassetid://909");
        let faults = script_faults(&[("", "rbxassetid://908 rbxassetid://909")]);
        assert_eq!(faults, [not_public]);
    }

    #[test]
    fn an_insert_knows_the_type_and_the_price() {
        for (id, wanted, kind) in [
            (901, Some("image"), Some("Decal")),
            (911, Some("Decal"), Some("Image")),
            (904, Some("sound"), Some("Audio")),
            (906, Some("emoteanimation"), Some("EmoteAnimation")),
            (903, None, Some("Model")),
            (903, Some("Audio"), None),
            (999, None, None),
            (1, None, None),
        ] {
            let found = inserted_kind(id, wanted);
            assert_eq!(found.as_deref().ok(), kind, "{id} {wanted:?}");
        }
        let refusal = || anyhow::anyhow!("Requester does not have permission for Asset");
        let paid = insert_error(903, refusal()).to_string();
        assert!(paid.starts_with("Asset 903 costs 9.99 USD"), "{paid}");
        for link in [
            "rbxassetid://7",
            "7",
            "https://www.roblox.com/library/7/A-b",
        ] {
            assert_eq!(asset_id(link), Some(7), "{link}");
        }
        for other in [
            "",
            "0",
            "rbxassetid://7x",
            "https://www.roblox.com/games/7/A",
        ] {
            assert_eq!(asset_id(other), None, "{other}");
        }
    }
}
