use super::*;

pub(super) fn capture(
    args: &ShotArgs,
    bridge: &BridgeServer,
    target: BridgeTarget,
    window: &input_inject::StudioWindow,
    output: &Path,
) -> Result<(u32, u32, Option<Value>)> {
    let drawn_size = || drawn_viewport_size(bridge, target, args.player.as_deref());
    if args.preview.is_none()
        && args.crop.is_none()
        && args.annotate.is_none()
        && args.wait_assets.is_none()
    {
        let (w, h) = input_inject::capture_window_png(window, output, &drawn_size)?;
        return Ok((w, h, None));
    }
    let player = args.player.as_deref();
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
    if let Some(token) = info.as_object_mut().and_then(|o| o.remove("token")) {
        let restored=call(json!({"remove":token})).context("Preview cleanup could not be confirmed. The clone expires automatically. Check `rbx ro --check`")?;
        ensure_plugin_api_ok(&restored)?;
        info["removed"] = json!(true);
    }
    let (width, height, mut pixels) = pixels?;
    let (w, h) = crop(&mut info, width, height, &mut pixels)?;
    input_inject::write_png(output, w, h, &pixels)?;
    info["phasesMs"] = json!({"prepare":prepared.duration_since(started).as_millis(),"capture":captured.duration_since(prepared).as_millis(),"finish":captured.elapsed().as_millis()});
    Ok((w, h, Some(info)))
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
fn scaled_clipped_gui_crop() {
    let mut info = json!({"viewportWidth":4,"viewportHeight":4,"crop":{"left":-1,"top":2,"width":3,"height":3}});
    let mut pixels = (0..=255).collect::<Vec<u8>>();
    assert_eq!(crop(&mut info, 8, 8, &mut pixels).unwrap(), (4, 4));
    assert_eq!(pixels.len(), 64);
    assert_eq!(pixels[0], 128);
}
