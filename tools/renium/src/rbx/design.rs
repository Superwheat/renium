//! A design, an HTML page or a picture, as Roblox would draw it: the browser
//! that is installed lays the page out with the fonts of Roblox Studio.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use crate::system::files::{create_unique_directory, discard_directory};
use crate::system::tools::hidden_command;

/// The size a page is laid out at that does not set its own.
const PAGE: (u32, u32) = (1280, 720);
const SCRIPT: &str = include_str!("design.js");
/// What pages call the fonts that Roblox has under another name.
const STAND_INS: [(&str, &str); 8] = [
    ("arial", "Arimo"),
    ("helvetica", "Arimo"),
    ("sans-serif", "Arimo"),
    ("system-ui", "Arimo"),
    ("serif", "Merriweather"),
    ("monospace", "Roboto Mono"),
    ("cursive", "Kalam"),
    ("fredoka", "Fredoka One"),
];

pub(crate) fn is_page(file: &Path) -> bool {
    let extension = file.extension().and_then(|extension| extension.to_str());
    extension.is_some_and(|extension| ["html", "htm"].contains(&&*extension.to_ascii_lowercase()))
}

/// The ops of `rbx ba` that build a page, and what Roblox cannot show of it.
#[derive(Deserialize)]
pub(crate) struct Built {
    pub(crate) ops: Vec<Value>,
    pub(crate) notes: Vec<String>,
}

/// Builds the page in `file` as a ScreenGui `name` in `parent`.
pub(crate) fn build(file: &Path, name: &str, parent: &str) -> Result<Built> {
    let shown = browse(
        &page(file, &json!({ "name": name, "parent": parent }))?,
        &framed(r#"document.documentElement.textContent = ["RENIUM", data, ""].join(":")"#),
        PAGE,
        "--dump-dom",
    )?;
    let shown = String::from_utf8_lossy(&shown);
    let told = shown
        .split_once("RENIUM:")
        .and_then(|(_, told)| told.split_once(':'));
    let (told, _) =
        told.with_context(|| format!("{} was not laid out within 20 seconds", file.display()))?;
    let told = base64::decode(told).context("The browser gave a broken answer")?;
    let mut told = serde_json::from_slice::<Value>(&told)?;
    if let Some(problem) = told["problem"].take().as_str() {
        bail!("{} could not be read: {problem}", file.display());
    }
    Ok(serde_json::from_value(told)?)
}

/// The design in `file` as large as it fits in the middle of a screen of
/// `size`, in RGBA.
pub(crate) fn picture(file: &Path, size: (u32, u32)) -> Result<Vec<u8>> {
    let (width, height) = size;
    let (page, shown) = if is_page(file) {
        let fitted = format!(
            r#"const {{ x, y, w, h, back }} = data, scale = Math.min({width} / w, {height} / h);
            document.body.style.background = back;
            style.transform = `translate(${{({width} - w * scale) / 2 - x * scale}}px, ${{({height} - h * scale) / 2 - y * scale}}px) scale(${{scale}})`;"#
        );
        (page(file, &json!({ "picture": true }))?, framed(&fitted))
    } else {
        let shown = format!(
            r#"<img src="{}" style="position:fixed;left:0;top:0;width:{width}px;height:{height}px;object-fit:contain">"#,
            address(file)?
        );
        (String::new(), shown)
    };
    let png = browse(&page, &shown, size, "--screenshot")?;
    let (rgba, (across, _)) = crate::system::picture::rgba(&png)?;
    let row = across * 4;
    Ok((0..height as usize)
        .flat_map(|y| &rgba[y * row..][..width as usize * 4])
        .copied()
        .collect())
}

/// A page around the one of the design, as large as that asks to be, which
/// does `shown` with the `data` its script tells at the end.
fn framed(shown: &str) -> String {
    let (width, height) = PAGE;
    format!(
        r#"<iframe src="page.html" style="position:fixed;left:0;top:0;border:0;transform-origin:0 0;width:{width}px;height:{height}px"></iframe>
        <script>onmessage = ({{ data, source }}) => {{
          const frame = document.querySelector("iframe"), {{ style }} = frame;
          if (data.grow) return Object.assign(style, data.grow), source.postMessage(frame.offsetWidth, "*");
          {shown}
        }}</script>"#
    )
}

fn address(path: &Path) -> Result<Url> {
    let path = crate::system::files::canonical_path(path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    Url::from_file_path(&path).map_err(|()| anyhow::anyhow!("{} has no address", path.display()))
}

/// The page in `file` with Studio's fonts and the script that reads it.
fn page(file: &Path, asked: &Value) -> Result<String> {
    let text = fs::read(file).with_context(|| format!("Failed to read {}", file.display()))?;
    let text = String::from_utf8_lossy(&text);
    let home = address(file)?;
    let mut named = text.to_lowercase();
    for sheet in STYLE_SHEET.captures_iter(&text) {
        if let Ok(path) = home.join(&sheet[1]).map(|sheet| sheet.to_file_path())
            && let Ok(style) = path
                .map(fs::read_to_string)
                .unwrap_or_else(|()| Ok(String::new()))
        {
            named += &style.to_lowercase();
        }
    }
    let (styles, fonts) = fonts(&studio_fonts()?, &named)?;
    let mut asked = asked.clone();
    asked["fonts"] = fonts;
    let asked = asked.to_string().replace('<', "\\u003c");
    let added = format!(
        r#"<meta charset="utf-8"><base href="{home}">{styles}<script>{{ const ASKED = {asked};
{SCRIPT}}}</script>"#
    );
    let at = HEAD.find(&text).map_or(0, |head| head.end());
    Ok(format!("{}{added}{}", &text[..at], &text[at..]))
}

static HEAD: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"(?is)^.*?<head\b[^>]*>|^\s*<!doctype[^>]*>(\s*<html\b[^>]*>)?")
        .expect("head pattern")
});

static STYLE_SHEET: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r#"(?i)["'(]([^"'()<>\s]+\.css)\b"#).expect("style sheet pattern")
});

/// The styles that give a page the fonts of `folder` whose names `text` has,
/// and for the script what a Font of each takes, by the names pages use.
fn fonts(folder: &Path, text: &str) -> Result<(String, Value)> {
    #[derive(Deserialize)]
    struct Family {
        name: String,
        faces: Vec<Face>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Face {
        weight: u16,
        style: String,
        asset_id: String,
    }
    let stands_in = STAND_INS.iter().filter(|(name, _)| text.contains(name));
    let stands_in = stands_in.collect::<Vec<_>>();
    let mut styles = String::new();
    let mut fonts = BTreeMap::new();
    let families = folder.join("families");
    let listed = fs::read_dir(&families)
        .with_context(|| format!("Failed to read Studio's fonts in {}", families.display()))?;
    for file in listed {
        let file = file?;
        let family = serde_json::from_slice::<Family>(&fs::read(file.path())?);
        let Ok(Family { name, faces }) = family else {
            continue;
        };
        let known = name.to_lowercase();
        let called = stands_in.iter().filter(|(_, font)| *font == name);
        let called = called.map(|(called, _)| (*called).to_string());
        let mut called = called.collect::<Vec<_>>();
        if text.contains(&known) || known == "arimo" {
            called.push(known);
        }
        let here = |face: &Face| face.asset_id.starts_with("rbxasset://fonts/");
        if called.is_empty() || !faces.iter().any(here) {
            continue;
        }
        let weights = faces
            .iter()
            .map(|face| face.weight)
            .collect::<BTreeSet<_>>();
        // Studio loads the other weights when they are first drawn.
        if !faces.iter().all(here) {
            let weights = weights.iter().map(u16::to_string).collect::<Vec<_>>();
            styles += &format!(
                r#"<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family={}:wght@{}&display=block">"#,
                name.replace(' ', "+"),
                weights.join(";")
            );
        }
        for face in faces.iter().filter(|face| here(face)) {
            let path = folder.join(&face.asset_id["rbxasset://fonts/".len()..]);
            let bytes =
                fs::read(&path).with_context(|| format!("Failed to read {}", path.display()))?;
            styles += &format!(
                r#"<style>@font-face{{font-family:"{name}";font-weight:{};font-style:{};src:url(data:font/ttf;base64,{})}}</style>"#,
                face.weight,
                face.style,
                base64::encode(bytes)
            );
        }
        let font = json!({
            "name": name,
            "family": format!("rbxasset://fonts/families/{}", file.file_name().to_string_lossy()),
            "weights": weights,
        });
        fonts.extend(called.into_iter().map(|called| (called, font.clone())));
    }
    Ok((styles, json!(fonts)))
}

fn studio_fonts() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    let content =
        crate::studio::native::serializer::source_studio_path()?.join("Contents/Resources/content");
    #[cfg(not(target_os = "macos"))]
    let content = crate::project::workflows::installed_studio()?.with_file_name("content");
    Ok(content.join("fonts"))
}

/// Shows `shown`, which may frame `page`, in a browser that opens no window,
/// and returns what `wanted` makes it write.
fn browse(page: &str, shown: &str, (width, height): (u32, u32), wanted: &str) -> Result<Vec<u8>> {
    let browser = browser()?;
    let folder = create_unique_directory(&std::env::temp_dir(), "renium-design-")?;
    let read = || {
        let shown = format!(r#"<!doctype html><meta charset="utf-8"><body>{shown}"#);
        fs::write(folder.join("page.html"), page)?;
        fs::write(folder.join("shown.html"), shown)?;
        let picture = folder.join("picture.png");
        let wanted = match wanted {
            "--screenshot" => format!("--screenshot={}", picture.display()),
            _ => wanted.to_string(),
        };
        let ran = hidden_command(&browser)
            .args([
                "--headless=new",
                "--disable-gpu",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-extensions",
                "--edge-skip-compat-layer-relaunch",
                "--mute-audio",
                // Else it opens the wallet of KDE or GNOME or the Mac's
                // keychain, which may ask for its password.
                "--password-store=basic",
                "--use-mock-keychain",
                "--hide-scrollbars",
                "--force-device-scale-factor=1",
                "--force-color-profile=srgb",
                "--virtual-time-budget=10000",
                "--timeout=20000",
            ])
            // A window has a frame of its own, also one that is not shown.
            .arg(format!("--window-size={},{}", width + 200, height + 300))
            .arg(format!(
                "--user-data-dir={}",
                folder.join("profile").display()
            ))
            .arg(wanted)
            .arg(address(&folder.join("shown.html"))?.as_str())
            .output()
            .with_context(|| format!("Failed to start {}", browser.display()))?;
        if picture.exists() {
            return Ok(fs::read(&picture)?);
        }
        if ran.stdout.is_empty() {
            let told = String::from_utf8_lossy(&ran.stderr);
            let last = told.lines().last().unwrap_or("it wrote nothing");
            bail!("{} did not draw the design: {last}", browser.display());
        }
        Ok(ran.stdout)
    };
    let read = read();
    discard_directory(&folder);
    read
}

fn browser() -> Result<PathBuf> {
    #[cfg(windows)]
    let (roots, names) = (
        ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(std::env::var_os)
            .collect::<Vec<_>>(),
        [
            "Google/Chrome/Application/chrome.exe",
            "Microsoft/Edge/Application/msedge.exe",
            "Chromium/Application/chrome.exe",
            "BraveSoftware/Brave-Browser/Application/brave.exe",
        ],
    );
    #[cfg(target_os = "macos")]
    let (roots, names) = (
        ["/Applications".into()]
            .into_iter()
            .chain(std::env::home_dir().map(|home| home.join("Applications").into_os_string()))
            .collect::<Vec<_>>(),
        [
            "Google Chrome.app/Contents/MacOS/Google Chrome",
            "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "Chromium.app/Contents/MacOS/Chromium",
            "Brave Browser.app/Contents/MacOS/Brave Browser",
        ],
    );
    #[cfg(target_os = "linux")]
    let (roots, names) = (
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(PathBuf::into_os_string)
            .collect::<Vec<_>>(),
        [
            "google-chrome",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
            "brave-browser",
        ],
    );
    names
        .iter()
        .flat_map(|name| roots.iter().map(move |root| Path::new(root).join(name)))
        .find(|browser| browser.is_file())
        .context("A design needs a browser to lay it out, and Chrome, Edge, Chromium and Brave are not installed. Install one of them")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_gets_the_fonts_it_names_ahead_of_its_own_head() {
        for (page, before) in [
            (
                "<!doctype html>\n<html lang=en><HEAD class=a><title>",
                "<!doctype html>\n<html lang=en><HEAD class=a>",
            ),
            ("<!DOCTYPE html>\n<html>\n<body>", "<!DOCTYPE html>\n<html>"),
            ("<div>", ""),
        ] {
            let head = HEAD.find(page).map_or(0, |head| head.end());
            assert_eq!(&page[..head], before);
        }
        let folder = create_unique_directory(&std::env::temp_dir(), "renium-fonts-").unwrap();
        fs::create_dir(folder.join("families")).unwrap();
        fs::write(folder.join("A.ttf"), "letters").unwrap();
        let face = |weight: u16, asset: &str| json!({ "name": "x", "weight": weight, "style": "normal", "assetId": asset });
        for (name, faces) in [
            ("Arimo", json!([face(400, "rbxasset://fonts/A.ttf")])),
            (
                "Roboto Mono",
                json!([
                    face(400, "rbxasset://fonts/A.ttf"),
                    face(700, "rbxassetid://7")
                ]),
            ),
            ("Kalam", json!([face(400, "rbxasset://fonts/A.ttf")])),
            ("Far", json!([face(400, "rbxassetid://8")])),
        ] {
            let file = folder.join(format!("families/{}.json", name.replace(' ', "")));
            fs::write(file, json!({ "name": name, "faces": faces }).to_string()).unwrap();
        }
        let (styles, known) = fonts(&folder, "font-family: far, monospace").unwrap();
        let mono = json!({
            "name": "Roboto Mono",
            "family": "rbxasset://fonts/families/RobotoMono.json",
            "weights": [400, 700],
        });
        assert_eq!(known["monospace"], mono);
        let names = known.as_object().unwrap().keys().collect::<Vec<_>>();
        assert_eq!(names, ["arimo", "monospace"]);
        assert!(styles.contains("css2?family=Roboto+Mono:wght@400;700&"));
        assert_eq!(styles.matches("base64,bGV0dGVycw==").count(), 2);
        discard_directory(&folder);
    }
}
