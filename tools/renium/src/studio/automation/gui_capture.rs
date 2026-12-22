use super::*;

pub(super) struct Picture {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) gui: Option<Value>,
    pub(super) click_size: Option<Value>,
    pub(super) wrong: Vec<(f64, String)>,
}

/// `look` is what to ask the captured runtime about its picture.
pub(super) fn capture(
    args: &ShotArgs,
    bridge: &BridgeServer,
    target: BridgeTarget,
    window: &input_inject::StudioWindow,
    output: &Path,
    mut look: Value,
) -> Result<Picture> {
    let player = args.player.as_deref();
    let drawn_size = || drawn_viewport_size(bridge, target, player);
    let mut see = |token: Option<&Value>| {
        if let Some(token) = token {
            look["token"] = token.clone();
        }
        looks::ask(bridge, target, player, look.take())
    };
    if args.preview.is_none()
        && args.crop.is_none()
        && args.annotate.is_none()
        && args.wait_assets.is_none()
    {
        let (width, height, pixels) =
            input_inject::capture_window_png(window, output, &drawn_size)?;
        let seen = see(None);
        return Ok(Picture {
            width,
            height,
            gui: None,
            click_size: scaled_click_size(&seen, width, height),
            wrong: looks::lines(&seen, pixels.as_deref().map(|rgba| (width, height, rgba))),
        });
    }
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
    let started = Instant::now();
    let mut info = call(
        json!({"preview":args.preview,"overrides":args.preview_set,"crop":args.crop,"annotate":args.annotate,"waitAssets":args.wait_assets}),
    )?;
    ensure_plugin_api_ok(&info)?;
    let prepared = Instant::now();
    let pixels = input_inject::capture_window_rgba(window, &drawn_size);
    let captured = Instant::now();
    let token = info.as_object_mut().and_then(|o| o.remove("token"));
    let seen = see(token.as_ref());
    if let Some(token) = token {
        let restored=call(json!({"remove":token})).context("Preview cleanup could not be confirmed. The clone expires automatically. Check `rbx ro --check`")?;
        ensure_plugin_api_ok(&restored)?;
        info["removed"] = json!(true);
    }
    let (width, height, mut pixels) = pixels?;
    let wrong = looks::lines(&seen, cfg!(windows).then_some((width, height, &pixels[..])));
    let (w, h) = crop(&mut info, width, height, &mut pixels)?;
    input_inject::write_png(output, w, h, &pixels)?;
    info["phasesMs"] = json!({"prepare":prepared.duration_since(started).as_millis(),"capture":captured.duration_since(prepared).as_millis(),"finish":captured.elapsed().as_millis()});
    Ok(Picture {
        width: w,
        height: h,
        click_size: args
            .crop
            .is_none()
            .then(|| scaled_click_size(&info, width, height))
            .flatten(),
        gui: Some(info),
        wrong,
    })
}

fn scaled_click_size(info: &Value, width: u32, height: u32) -> Option<Value> {
    let screen_width = info["viewportWidth"].as_f64()?;
    let screen_height = info["viewportHeight"].as_f64()?;
    let across = f64::from(width) / screen_width;
    let down = f64::from(height) / screen_height;
    ((across / down - 1.).abs() < 0.02 && (across - 1.).abs() > 0.01)
        .then(|| json!([screen_width.round() as u32, screen_height.round() as u32]))
}

fn crop(info: &mut Value, width: u32, height: u32, rgba: &mut Vec<u8>) -> Result<(u32, u32)> {
    let sx = f64::from(width) / info["viewportWidth"].as_f64().unwrap_or_default();
    let sy = f64::from(height) / info["viewportHeight"].as_f64().unwrap_or_default();
    anyhow::ensure!(
        sx.is_finite() && sy.is_finite() && sx > 0. && sy > 0.,
        "Empty viewport. Check `rbx device status`"
    );
    info["scale"] = json!([(sx * 1000.).round() / 1000., (sy * 1000.).round() / 1000.]);
    info["captured"] = json!([width, height]);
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
fn a_scaled_capture_gives_its_size_in_click_units() {
    for (screen, captured, clicks) in [
        ([1759.2, 708.8], (2199, 886), Some(json!([1759, 709]))),
        ([874., 402.], (1654, 760), Some(json!([874, 402]))),
        ([800., 600.], (800, 600), None),
        ([800., 600.], (1200, 1000), None),
        ([0., 0.], (800, 600), None),
    ] {
        let info = json!({"viewportWidth":screen[0],"viewportHeight":screen[1]});
        assert_eq!(scaled_click_size(&info, captured.0, captured.1), clicks);
    }
    assert_eq!(scaled_click_size(&json!({"ok":false}), 800, 600), None);
}

#[test]
fn scaled_clipped_gui_crop() {
    let mut info = json!({"viewportWidth":4,"viewportHeight":4,"crop":{"left":-1,"top":2,"width":3,"height":3}});
    let mut pixels = (0..=255).collect::<Vec<u8>>();
    assert_eq!(crop(&mut info, 8, 8, &mut pixels).unwrap(), (4, 4));
    assert_eq!(pixels.len(), 64);
    assert_eq!(pixels[0], 128);
}
