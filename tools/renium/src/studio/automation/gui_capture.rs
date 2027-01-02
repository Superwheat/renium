use super::*;
use crate::editor::sync::keeps_out_of_undo;
use crate::snapshot::export::fetch_text_chunks;
use crate::system::picture;

const PICTURE_CHUNK_BYTES: usize = 4 * 1024 * 1024;

impl ShotArgs {
    /// The part of the picture that `--crop` names, or the element on the screen.
    pub(super) fn crop_kind(&self) -> (Option<&str>, Option<&str>) {
        let crop = self.crop.as_deref();
        let is_part = |crop: &&str| picture::is_part(crop);
        (crop.filter(is_part), crop.filter(|crop| !is_part(crop)))
    }
}

/// What a picture is taken from: Studio's window, or the 3D view the plugin
/// reads where the system lets no process copy a window.
pub(super) enum Source {
    Window(Box<input_inject::StudioWindow>),
    View,
}

impl Source {
    pub(super) fn label(&self) -> &str {
        match self {
            Self::Window(window) => &window.label,
            Self::View => "3D view",
        }
    }

    /// Hides the views that are taken from who works in Studio, if it can.
    pub(super) fn keep_still(&mut self) {
        if let Self::Window(window) = self
            && let Err(error) = window.keep_still()
        {
            log_global(
                5,
                format_args!("[renium] The view was not kept still: {error:#}"),
            );
        }
    }

    pub(super) fn let_go(&mut self) {
        if let Self::Window(window) = self {
            window.let_go();
        }
    }

    pub(super) fn pixels(
        &self,
        bridge: &BridgeServer,
        target: BridgeTarget,
        player: Option<&str>,
        preview: &Value,
    ) -> Result<(u32, u32, Vec<u8>)> {
        match self {
            Self::Window(window) => {
                let drawn_size = || drawn_viewport_size(bridge, target, player);
                input_inject::capture_window_rgba(window, &drawn_size, !preview.is_null())
            }
            Self::View => drawn_view(bridge, target, player, preview),
        }
    }
}

fn drawn_view(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
    preview: &Value,
) -> Result<(u32, u32, Vec<u8>)> {
    if target == BridgeTarget::Edit && !preview.is_null() {
        keeps_out_of_undo(bridge);
    }
    let taken =
        bridge.call_for_selector("takePicture", json!({"preview":preview}), target, player)?;
    ensure_plugin_api_ok(&taken)?;
    let edit = bridge
        .runtime_pin_for_selector(BridgeTarget::Edit, None)?
        .runtime_id;
    let (text, _) = fetch_text_chunks(PICTURE_CHUNK_BYTES, |start, max_len| {
        bridge.call_chunk_for_runtime(
            "readPicture",
            json!({"content":taken["content"],"chunkStart":start,"maxLen":max_len}),
            BridgeTarget::Edit,
            &edit,
        )
    })?;
    unpack_view(&text)
}

/// The picture in the plugin's text: its size, then its compressed pixels.
fn unpack_view(text: &str) -> Result<(u32, u32, Vec<u8>)> {
    let (size, packed) = text.split_once('\n').context("The picture has no size")?;
    let (width, height) = size.split_once(' ').context("The picture has no size")?;
    let (width, height) = (width.parse::<u32>()?, height.parse::<u32>()?);
    let bytes = width as usize * height as usize * 4;
    let pixels = zstd::bulk::decompress(&base64::decode(packed)?, bytes)?;
    anyhow::ensure!(
        pixels.len() == bytes && bytes > 0,
        "The {width}x{height} picture has {} bytes",
        pixels.len()
    );
    Ok((width, height, pixels))
}

pub(super) struct Picture {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) gui: Option<Value>,
    /// Whether a point read off the picture is a point on the client's
    /// screen, at one scale both ways.
    pub(super) shows_the_screen: bool,
    pub(super) wrong: Vec<(f64, String)>,
    /// What `--like` measured.
    pub(super) likeness: Option<Value>,
    /// What each language does to a preview.
    pub(super) languages: Option<Value>,
}

/// `see` tells what the captured runtime sees, in the preview a token names;
/// `view` is kept in the picture, which is `still` where that was taken.
pub(super) fn capture(
    args: &ShotArgs,
    bridge: &BridgeServer,
    target: BridgeTarget,
    (source, still): (&Source, Option<crate::system::picture_diff::Picture>),
    output: &Path,
    view: Option<&str>,
    see: impl Fn(Option<&Value>) -> Value,
) -> Result<Picture> {
    let player = args.player.as_deref();
    let pixels = |preview: &Value| match &still {
        Some(still) if args.preview.is_none() && args.wait_assets.is_none() => {
            Ok((still.width as u32, still.height as u32, still.rgba.clone()))
        }
        _ => source.pixels(bridge, target, player, preview),
    };
    if args.preview.is_none()
        && args.crop.is_none()
        && args.annotate.is_none()
        && args.wait_assets.is_none()
        && args.like.is_none()
        && args.size.is_none()
    {
        let (width, height, pixels) = pixels(&Value::Null)?;
        let (written, seen) = thread::scope(|scope| {
            let writing =
                scope.spawn(|| input_inject::write_png(output, width, height, &pixels, view));
            let seen = see(None);
            (writing.join(), seen)
        });
        written.map_err(|_| anyhow!("Writing the picture panicked"))??;
        return Ok(Picture {
            width,
            height,
            gui: None,
            shows_the_screen: has_its_shape(&seen, (width, height)),
            wrong: looks::lines(&seen, Some((width, height, &pixels))),
            likeness: None,
            languages: None,
        });
    }
    let size = args.size.as_deref().map(device::resolution).transpose()?;
    let (part, on_screen) = args.crop_kind();
    let wait = args.wait_assets.unwrap_or_default();
    anyhow::ensure!(
        (0.0..=60.).contains(&wait),
        "Use `rbx sc --wait-assets 5` (0 to 60 seconds)"
    );
    let pin = bridge.runtime_pin_for_selector(target, player)?;
    let call = |parameters: Value| {
        bridge.call_for_selector_runtime_with_timeout(
            "captureGui",
            parameters,
            target,
            player,
            Some(&pin.runtime_id),
            Some(Duration::from_secs_f64(wait + 5.)),
        )
    };
    let mut info = call(
        json!({"preview":args.preview,"overrides":args.preview_set,"crop":on_screen,"annotate":args.annotate,"waitAssets":args.wait_assets}),
    )?;
    ensure_plugin_api_ok(&info)?;
    let languages = in_languages(&args.languages, &info["token"], &call, &see)?;
    let pixels = pixels(&info["token"]);
    let token = info.as_object_mut().and_then(|o| o.remove("token"));
    let seen = see(token.as_ref());
    if let Some(token) = token {
        let restored=call(json!({"remove":token})).context("Preview cleanup could not be confirmed. The clone expires automatically. Check `rbx ro --check`")?;
        ensure_plugin_api_ok(&restored)?;
    }
    let (width, height, mut pixels) = pixels?;
    let (wrong, languages) = match languages {
        Some((wrong, languages)) => (wrong, Some(languages)),
        None => {
            let picture = (width, height, &pixels[..]);
            (looks::lines(&seen, Some(picture)), None)
        }
    };
    let drawn = (args.like.as_ref())
        .map(|file| crate::rbx::design::picture(file, (width, height)))
        .transpose()?;
    let screen = (width, height, &pixels[..]);
    let likeness =
        (drawn.as_ref()).map(|design| likeness::off(&seen, screen, (width, height, design)));
    let cropped = |pixels: &mut Vec<u8>| {
        let cropped = crop(&info, width, height, pixels)?;
        let Some(part) = part else {
            return anyhow::Ok(cropped);
        };
        let size = (width as usize, height as usize);
        let part = picture::region(picture::shares(part, size)?, size);
        *pixels = picture::cut(pixels, (size.0, 4), part).into_owned();
        Ok((part[2] as u32, part[3] as u32))
    };
    let (mut w, mut h) = cropped(&mut pixels)?;
    if let Some(mut design) = drawn {
        cropped(&mut design)?;
        (pixels, (w, h)) = likeness::together((w, h, &pixels), &design);
    }
    let shows_the_screen = args.crop.is_none()
        && size.is_none()
        && w == width
        && has_its_shape(&info, (width, height));
    let said = info.as_object_mut().context("The capture gave no answer")?;
    said.retain(|key, _| matches!(key.as_str(), "opened" | "assets" | "crop" | "annotate"));
    if let Some(size) = size {
        let to = (size.0 as usize, size.1 as usize);
        let (cut, times) = picture::cut_to(&pixels, (w as usize, h as usize), to);
        if times > 1.01 {
            let enlarged = format!(
                "{times:.2} times, the view has {w}x{h} pixels: a larger Studio window gives a sharper picture"
            );
            said.insert("enlarged".into(), json!(enlarged));
        }
        (pixels, (w, h)) = (cut, size);
    }
    input_inject::write_png(output, w, h, &pixels, view.filter(|_| size.is_none()))?;
    Ok(Picture {
        width: w,
        height: h,
        shows_the_screen,
        gui: (!said.is_empty()).then_some(info),
        wrong,
        likeness,
        languages,
    })
}

type Lines = Vec<(f64, String)>;

/// Shows a preview in one language after the other: what is wrong with it as
/// it is, and what each language adds to that.
fn in_languages(
    languages: &[String],
    token: &Value,
    call: &impl Fn(Value) -> Result<Value>,
    see: &impl Fn(Option<&Value>) -> Value,
) -> Result<Option<(Lines, Value)>> {
    if languages.is_empty() {
        return Ok(None);
    }
    let kind = |line: &str| line.replace(|letter: char| letter.is_ascii_digit(), "");
    let wrong = looks::lines(&see(Some(token)), None);
    let known = wrong.iter().map(|(_, line)| kind(line)).collect::<Vec<_>>();
    let mut told = Map::new();
    for language in languages {
        let shown = call(json!({ "token": token, "language": language }))?;
        ensure_plugin_api_ok(&shown)?;
        let mut lines = looks::lines(&see(Some(token)), None);
        lines.retain(|(_, line)| !known.contains(&kind(line)));
        lines.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut lines = lines.into_iter().map(|(_, line)| line).collect::<Vec<_>>();
        let (texts, untranslated) = (&shown["texts"], &shown["untranslated"]);
        if *untranslated != 0 {
            let named = shown["named"].as_array().into_iter().flatten();
            let named = named.filter_map(Value::as_str).collect::<Vec<_>>();
            lines.push(format!(
                "no LocalizationTable has {untranslated} of its {texts} texts: {}",
                named.join(", ")
            ));
        }
        let lines = if lines.is_empty() {
            json!("nothing wrong")
        } else {
            json!(lines)
        };
        told.insert(language.clone(), lines);
    }
    Ok(Some((wrong, Value::Object(told))))
}

fn has_its_shape(screen: &Value, (width, height): (u32, u32)) -> bool {
    let side = |name: &str| screen[name].as_f64().unwrap_or_default();
    let across = f64::from(width) / side("viewportWidth");
    let down = f64::from(height) / side("viewportHeight");
    (across / down - 1.).abs() < 0.02
}

fn crop(info: &Value, width: u32, height: u32, rgba: &mut Vec<u8>) -> Result<(u32, u32)> {
    let sx = f64::from(width) / info["viewportWidth"].as_f64().unwrap_or_default();
    let sy = f64::from(height) / info["viewportHeight"].as_f64().unwrap_or_default();
    anyhow::ensure!(
        sx.is_finite() && sy.is_finite() && sx > 0. && sy > 0.,
        "Empty viewport. Check `rbx device status`"
    );
    for key in ["annotate", "crop"] {
        let rect = &info[key];
        if rect.is_null() {
            continue;
        }
        let coord = |name: &str| rect[name].as_f64().unwrap_or_default();
        let x = (coord("left") * sx).floor() as u32;
        let y = (coord("top") * sy).floor() as u32;
        let right = (((coord("left") + coord("width")) * sx).ceil() as u32).min(width);
        let bottom = (((coord("top") + coord("height")) * sy).ceil() as u32).min(height);
        anyhow::ensure!(
            right > x && bottom > y,
            "The selected GUI is offscreen. Check `rbx ui --include visibility`"
        );
        let (w, h) = (right - x, bottom - y);
        if key == "annotate" {
            for j in y..bottom {
                for i in x..right {
                    if i - x < 2 || right - i <= 2 || j - y < 2 || bottom - j <= 2 {
                        let at = ((j * width + i) * 4) as usize;
                        rgba[at..at + 4].copy_from_slice(&[255, 55, 80, 255]);
                    }
                }
            }
        } else {
            for j in 0..h {
                let start = (((y + j) * width + x) * 4) as usize;
                rgba.copy_within(start..start + (w * 4) as usize, (j * w * 4) as usize);
            }
            rgba.truncate((w * h * 4) as usize);
            return Ok((w, h));
        }
    }
    Ok((width, height))
}

#[test]
fn a_capture_of_the_whole_screen_gives_click_points() {
    for (screen, captured, shows) in [
        ([1759.2, 708.8], (2199, 886), true),
        ([874., 402.], (1654, 760), true),
        ([800., 600.], (800, 600), true),
        ([800., 600.], (1200, 1000), false),
        ([0., 0.], (800, 600), false),
    ] {
        let info = json!({"viewportWidth":screen[0],"viewportHeight":screen[1]});
        assert_eq!(has_its_shape(&info, captured), shows, "{screen:?}");
    }
    assert!(!has_its_shape(&json!({"ok":false}), (800, 600)));
}

#[test]
fn a_language_tells_only_what_it_makes_wrong() {
    let shown = std::cell::RefCell::new(String::new());
    let call = |request: Value| {
        shown.replace(request["language"].as_str().unwrap().to_string());
        let lacks = request["language"] == "ar";
        Ok(json!({
            "ok": true, "texts": 9, "untranslated": i32::from(lacks),
            "named": if lacks { json!(["Buy"]) } else { json!([]) },
        }))
    };
    let see = |_: Option<&Value>| {
        let own = json!({ "t": "Shop.Close: 20x20 px, too small to tap", "w": 50 });
        let title = json!({ "t": "Shop.Title: text is cut off", "w": 80 });
        let close = json!({ "t": "Shop.Close: 21x20 px, too small to tap", "w": 50 });
        match shown.borrow().as_str() {
            "de" => json!({ "lines": [close, title] }),
            _ => json!({ "lines": [own] }),
        }
    };
    let languages = ["de", "ar", "fr"].map(str::to_string);
    let (wrong, told) = in_languages(&languages, &json!("t"), &call, &see)
        .unwrap()
        .unwrap();
    assert_eq!(wrong.len(), 1);
    assert_eq!(
        told,
        json!({
            "de": ["Shop.Title: text is cut off"],
            "ar": ["no LocalizationTable has 1 of its 9 texts: Buy"],
            "fr": "nothing wrong",
        })
    );
    assert!(
        in_languages(&[], &json!("t"), &call, &see)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_picture_of_the_view_is_unpacked_at_its_size() {
    let packed = base64::encode(zstd::bulk::compress(&[9; 8], 1).unwrap());
    let picture = unpack_view(&format!("2 1\n{packed}")).unwrap();
    assert_eq!(picture, (2, 1, vec![9; 8]));
    assert!(unpack_view(&format!("2 2\n{packed}")).is_err());
}

#[test]
fn scaled_clipped_gui_crop() {
    let info = json!({"viewportWidth":4,"viewportHeight":4,"crop":{"left":-1,"top":2,"width":3,"height":3}});
    let mut pixels = (0..=255).collect::<Vec<u8>>();
    assert_eq!(crop(&info, 8, 8, &mut pixels).unwrap(), (4, 4));
    assert_eq!(pixels.len(), 64);
    assert_eq!(pixels[0], 128);
}

#[test]
fn a_crop_names_a_part_of_the_picture_or_an_element() {
    use clap::Parser;
    let kind = |crop: &[&str]| {
        let args = ShotArgs::parse_from(["sc"].iter().chain(crop));
        let (part, element) = args.crop_kind();
        (part.map(str::to_string), element.map(str::to_string))
    };
    let named = |name: &str| Some(name.to_string());
    assert_eq!(kind(&[]), (None, None));
    assert_eq!(kind(&["--crop", "Shop.Buy"]), (None, named("Shop.Buy")));
    let part = "0.25,0,0.5,1";
    assert_eq!(kind(&["--crop", part]), (named(part), None));
}

#[test]
fn a_view_that_no_process_may_copy_is_read_through_the_plugin() {
    use crate::studio::bridge::routing_tests::{edit_info, fixture};
    let packed = base64::encode(zstd::bulk::compress(&[9; 8], 1).unwrap());
    let text = format!("2 1\n{packed}");
    let bridge = fixture();
    play_state_tests::data_model(&bridge, edit_info("edit", 20), move |asked| {
        if asked["preview"] == "shop" {
            return json!({ "ok": true, "content": "picture-1" });
        }
        assert_eq!(asked["content"], "picture-1");
        json!({ "ok": true, "chunk": text, "start": 1, "nextStart": text.len() + 1, "total": text.len() })
    });
    assert_eq!(Source::View.label(), "3D view");
    let taken = Source::View.pixels(&bridge, BridgeTarget::Edit, None, &json!("shop"));
    assert_eq!(taken.unwrap(), (2, 1, vec![9; 8]));
}
