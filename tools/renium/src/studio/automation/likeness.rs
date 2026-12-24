//! Measures how far a screen is from its design: around the edges of each box
//! and text of the screen, how many pixels away the design has the same edge.
use super::looks::Pixels;
use super::*;

/// How far off an edge may be, and how far from its place it is looked for, in
/// pixels of the screen, of which a picture may have several to each. Roblox
/// draws letters of whole pixels, so a text may be as much wider as one pixel
/// of its height makes it.
const CLOSE: f64 = 2.;
const REACH: f64 = 48.;
const MOST_LINES: usize = 12;

/// The screen with the design below it, or beside it where the screen is
/// upright. Both have one size.
pub(super) fn together((width, height, rgba): Pixels<'_>, design: &[u8]) -> (Vec<u8>, (u32, u32)) {
    if width >= height {
        return ([rgba, design].concat(), (width, height * 2));
    }
    let row = width as usize * 4;
    let rows = rgba.chunks_exact(row).zip(design.chunks_exact(row));
    let both = rows.flat_map(|(left, right)| [left, right]);
    (both.flatten().copied().collect(), (width * 2, height))
}

/// What of the boxes in `seen` is not where the design has it.
pub(super) fn off(seen: &Value, screen: Pixels<'_>, design: Pixels<'_>) -> Value {
    let across = f64::from(screen.0) / seen["viewportWidth"].as_f64().unwrap_or(f64::NAN);
    let down = f64::from(screen.1) / seen["viewportHeight"].as_f64().unwrap_or(f64::NAN);
    let mut told: Vec<(String, String, usize)> = Vec::new();
    let mut checked = 0;
    for item in seen["boxes"].as_array().into_iter().flatten() {
        let Some(path) = item["p"].as_str() else {
            continue;
        };
        for (key, letters) in [("box", false), ("ink", true)] {
            let part = |at: usize, scale: f64| Some(item[key].get(at)?.as_f64()? * scale);
            let (Some(x), Some(y), Some(w), Some(h)) = (
                part(0, across),
                part(1, down),
                part(2, across),
                part(3, down),
            ) else {
                continue;
            };
            let area = [x, y, x + w, y + h].map(|side| side.round() as i64);
            let Some(said) = said(area, letters, across.max(1.), (screen, design)) else {
                continue;
            };
            checked += 1;
            // What a box is off, all in it is off with it.
            let inherited = |(of, line, _): &(String, String, usize)| {
                *line == said
                    && path
                        .strip_prefix(of)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
            };
            if said.is_empty() || told.iter().any(inherited) {
                continue;
            }
            let kind = |path: &str| {
                path.trim_end_matches(|c: char| c.is_ascii_digit())
                    .to_string()
            };
            let alike = |(of, line, _): &&mut (String, String, usize)| {
                *line == said && kind(of) == kind(path)
            };
            match told.iter_mut().find(alike) {
                Some((_, _, more)) => *more += 1,
                None => told.push((path.to_string(), said, 0)),
            }
        }
    }
    if checked == 0 {
        return json!(
            "no box or text of the screen shows in the picture; `rbx ui -p 1` says what covers it"
        );
    }
    let more = told.len().saturating_sub(MOST_LINES);
    let mut lines = told
        .into_iter()
        .take(MOST_LINES)
        .map(|(path, said, alike)| match alike {
            0 => format!("{path}: {said}"),
            _ => format!("{path}: {said} (and {alike} more like it)"),
        })
        .collect::<Vec<_>>();
    if more > 0 {
        lines.push(format!("and {more} more"));
    }
    json!({ "checked": checked, "off": lines })
}

/// What is wrong with one box, empty where nothing is. None where no edge of
/// it shows on the screen. `unit` is a pixel of the screen in the pictures.
fn said(
    [left, top, right, bottom]: [i64; 4],
    letters: bool,
    unit: f64,
    pictures: (Pixels<'_>, Pixels<'_>),
) -> Option<String> {
    let (wide, tall) = (right - left, bottom - top);
    if wide.min(tall) < 4 {
        return None;
    }
    let px = |count: f64| (count * unit).round() as i64;
    let edge = |upright: bool, from: i64, to: i64| {
        let (start, end) = if upright {
            (top, bottom)
        } else {
            (left, right)
        };
        // The corners may be round.
        let trim = if letters { 0 } else { (end - start) / 6 };
        distance(
            upright,
            (from, to),
            (start + trim, end - trim),
            unit,
            pictures,
        )
    };
    let sides = if letters {
        let reach = (tall * 3 / 2).min(wide);
        let level = edge(false, top - px(3.), bottom + px(3.));
        [
            edge(true, left - px(4.), left + reach),
            edge(true, right - reach, right + px(4.)),
            level,
            level,
        ]
    } else {
        let rim = px(8.);
        let (x, y) = ((wide / 2).min(rim), (tall / 2).min(rim));
        [
            edge(true, left - rim, left + x),
            edge(true, right - x, right + rim),
            edge(false, top - rim, top + y),
            edge(false, bottom - y, bottom + rim),
        ]
    };
    let shown = sides.iter().flatten().count();
    let found = sides.iter().flatten().flatten().count();
    if shown == 0 {
        return None;
    }
    if found * 2 < shown {
        return Some("the design has nothing like it here".to_string());
    }
    let mut said = Vec::new();
    let sides = sides.map(Option::flatten);
    let of_letters = if letters {
        wide as f64 / tall as f64
    } else {
        0.
    };
    for (first, last, [less, more], [narrow, broad], close) in [
        (
            sides[0],
            sides[1],
            ["far left", "far right"],
            ["narrow", "wide"],
            CLOSE.max(of_letters),
        ),
        (
            sides[2],
            sides[3],
            ["high", "low"],
            ["short", "tall"],
            CLOSE,
        ),
    ] {
        let (Some(first), Some(last)) = (first.or(last), last.or(first)) else {
            continue;
        };
        let grown = first - last;
        let moved = if first.abs() < last.abs() {
            first
        } else {
            last
        };
        if grown.abs() > close {
            let way = if grown > 0. { broad } else { narrow };
            said.push(format!("{} px too {way}", grown.abs().round()));
        }
        if moved.abs() > CLOSE {
            let way = if moved > 0. { less } else { more };
            said.push(format!("{} px too {way}", moved.abs().round()));
        }
    }
    let inset = px(4.);
    if !letters && wide.min(tall) >= 4 * inset {
        let moved = |first: Option<f64>, last: Option<f64>| px(first.or(last).unwrap_or_default());
        let by = (moved(sides[0], sides[1]), moved(sides[2], sides[3]));
        let rim = [
            left + inset,
            top + inset,
            right - inset - 1,
            bottom - inset - 1,
        ];
        let (here, there) = (color(rim, (0, 0), pictures.0), color(rim, by, pictures.1));
        if let (Some(here), Some(there)) = (here, there)
            && here.iter().zip(there).any(|(a, b)| a.abs_diff(b) > 20)
        {
            let hex = |[r, g, b]: [u8; 3]| format!("#{r:02X}{g:02X}{b:02X}");
            said.push(format!("{} where the design has {}", hex(here), hex(there)));
        }
    }
    Some(said.join(", "))
}

/// The usual color along the inside of a box.
fn color(
    [left, top, right, bottom]: [i64; 4],
    by: (i64, i64),
    (width, height, rgba): Pixels<'_>,
) -> Option<[u8; 3]> {
    let points = (1..16).flat_map(|step| {
        let (x, y) = (
            left + (right - left) * step / 16,
            top + (bottom - top) * step / 16,
        );
        [(x, top), (x, bottom), (left, y), (right, y)]
    });
    let mut seen = [const { Vec::new() }; 3];
    for (x, y) in points.map(|(x, y)| (x + by.0, y + by.1)) {
        if (0..i64::from(width)).contains(&x) && (0..i64::from(height)).contains(&y) {
            let at = (y * i64::from(width) + x) as usize * 4;
            for (values, value) in seen.iter_mut().zip(&rgba[at..]) {
                values.push(*value);
            }
        }
    }
    (seen[0].len() > 30).then(|| {
        seen.map(|mut values| {
            values.sort_unstable();
            values[values.len() / 2]
        })
    })
}

/// How many pixels right of (or below) its place on the screen the design has
/// what lies between `from` and `to` across an edge that runs from `start` to
/// `end`. None where the screen shows no edge there, and `Some(None)` where
/// the design has none like it in reach.
fn distance(
    upright: bool,
    (from, to): (i64, i64),
    along: (i64, i64),
    unit: f64,
    (screen, design): (Pixels<'_>, Pixels<'_>),
) -> Option<Option<f64>> {
    let across = i64::from(if upright { screen.0 } else { screen.1 });
    if from < 0 || to > across {
        return None;
    }
    let here = profile(upright, from..to, along, screen);
    if !shows(&here) {
        return None;
    }
    let reach = (REACH * unit) as i64;
    let first = (from - reach).max(0);
    let there = profile(upright, first..(to + reach).min(across), along, design);
    let mut best = (f64::MIN, None);
    for (at, there) in there.windows(here.len()).enumerate() {
        let by = (first + at as i64 - from) as f64 / unit;
        let alike = if shows(there) {
            alike(&here, there)
        } else {
            0.
        };
        // Of places that are about as alike the nearer one is meant, and the
        // one in the same colors.
        let pairs = here.iter().flatten().zip(there.iter().flatten());
        let apart = pairs.map(|(a, b)| (a - b).abs()).sum::<f64>() / (here.len() * 3) as f64;
        let score = alike - 0.002 * by.abs() - 0.0005 * apart;
        if alike >= 0.8 && score > best.0 {
            best = (score, Some(by));
        }
    }
    Some(best.1)
}

/// Whether anything can be told apart in a profile.
fn shows(profile: &[[f64; 3]]) -> bool {
    (0..3).any(|channel| {
        let values = profile.iter().map(|color| color[channel]);
        values.clone().fold(f64::MIN, f64::max) - values.fold(f64::MAX, f64::min) >= 12.
    })
}

/// The mean color of each line across an edge.
fn profile(
    upright: bool,
    lines: std::ops::Range<i64>,
    (start, end): (i64, i64),
    (width, height, rgba): Pixels<'_>,
) -> Vec<[f64; 3]> {
    let down = i64::from(if upright { height } else { width });
    let (start, end) = (start.max(0), end.min(down));
    let step = ((end - start) / 64).max(1) as usize;
    let line = |at: i64| {
        let mut sum = [0.; 3];
        let mut count = 0_f64;
        for beside in (start..end).step_by(step) {
            let (x, y) = if upright { (at, beside) } else { (beside, at) };
            let pixel = &rgba[(y * i64::from(width) + x) as usize * 4..];
            (sum.iter_mut().zip(pixel)).for_each(|(sum, value)| *sum += f64::from(*value));
            count += 1.;
        }
        sum.map(|sum| sum / count.max(1.))
    };
    lines.map(line).collect()
}

/// 1 for two profiles of one shape, whatever their colors, down to 0.
fn alike(here: &[[f64; 3]], there: &[[f64; 3]]) -> f64 {
    let mean = |profile: &[[f64; 3]], channel: usize| {
        profile.iter().map(|color| color[channel]).sum::<f64>() / profile.len() as f64
    };
    let (mut shared, mut all) = (0., 0.);
    for channel in 0..3 {
        let (middle, other) = (mean(here, channel), mean(there, channel));
        let (mut both, mut left, mut right) = (0_f64, 0_f64, 0_f64);
        for (here, there) in here.iter().zip(there) {
            let (a, b) = (here[channel] - middle, there[channel] - other);
            both += a * b;
            left += a * a;
            right += b * b;
        }
        shared += both.abs();
        all += (left * right).sqrt();
    }
    shared / all.max(1.)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (640, 360);

    fn drawn(things: &[([usize; 4], [u8; 3])]) -> Vec<u8> {
        let mut rgba = [30, 34, 50, 255].repeat((SIZE.0 * SIZE.1) as usize);
        for ([x, y, w, h], color) in things {
            for row in *y..y + h {
                for at in *x..x + w {
                    let at = (row * SIZE.0 as usize + at) * 4;
                    rgba[at..at + 3].copy_from_slice(color);
                }
            }
        }
        rgba
    }

    #[test]
    fn boxes_and_texts_are_told_by_how_far_off_the_design_they_are() {
        let (blue, white, red) = ([40, 90, 220], [250, 250, 250], [200, 40, 40]);
        // Letters of uneven widths, so that no two places look the same.
        let word = |x: usize, y: usize| {
            [
                (0, 9),
                (13, 3),
                (20, 12),
                (36, 6),
                (46, 10),
                (60, 4),
                (68, 12),
            ]
            .map(|(at, wide)| ([x + at, y, wide, 14], white))
        };
        let window = ([100, 60, 400, 240], blue);
        // The boxes on a screen that has a picture of `scale` pixels to each.
        let boxes = |scale: u32| {
            let area = |sides: [u32; 4]| sides.map(|side| side / scale);
            json!({
                "viewportWidth": 640 / scale, "viewportHeight": 360 / scale,
                "boxes": [
                    { "p": "Shop.Window", "box": area([100, 60, 400, 240]) },
                    { "p": "Shop.Window.Buy1", "box": area([120, 240, 120, 40]) },
                    { "p": "Shop.Window.Buy2", "box": area([260, 240, 120, 40]) },
                    { "p": "Shop.Window.Title", "ink": area([120, 80, 80, 14]) },
                    { "p": "Shop.Nothing", "box": area([520, 20, 60, 30]) },
                ],
            })
        };
        let buys = [([120, 240, 120, 40], white), ([260, 240, 120, 40], white)];
        let screen = [vec![window], buys.to_vec(), word(120, 80).to_vec()].concat();
        let shifted = |by: usize| {
            let moved = |([x, y, w, h], color): ([usize; 4], [u8; 3])| ([x + by, y, w, h], color);
            drawn(&screen.iter().copied().map(moved).collect::<Vec<_>>())
        };
        let cases = [
            (1, drawn(&screen), vec![]),
            (1, shifted(2), vec![]),
            (1, shifted(9), vec!["Shop.Window: 9 px too far left"]),
            (2, shifted(10), vec!["Shop.Window: 5 px too far left"]),
            (
                1,
                drawn(
                    &[
                        vec![
                            window,
                            ([120, 232, 126, 48], white),
                            ([260, 232, 126, 48], white),
                        ],
                        word(125, 80).to_vec(),
                    ]
                    .concat(),
                ),
                vec![
                    "Shop.Window.Buy1: 6 px too narrow, 8 px too short (and 1 more like it)",
                    "Shop.Window.Title: 5 px too far left",
                ],
            ),
            (
                1,
                drawn(
                    &[
                        vec![window, (buys[0].0, red), buys[1]],
                        word(120, 80).to_vec(),
                    ]
                    .concat(),
                ),
                vec!["Shop.Window.Buy1: #FAFAFA where the design has #C82828"],
            ),
            (
                1,
                drawn(
                    &[
                        vec![window, buys[0], buys[1]],
                        word(120, 80)[..3].to_vec(),
                        word(124, 80)[3..].to_vec(),
                    ]
                    .concat(),
                ),
                vec![],
            ),
            (
                1,
                drawn(&[window, buys[0], buys[1]]),
                vec!["Shop.Window.Title: the design has nothing like it here"],
            ),
        ];
        let screen = drawn(&screen);
        for (scale, design, expected) in cases {
            let (width, height) = SIZE;
            let screen = (width, height, &screen[..]);
            let told = off(&boxes(scale), screen, (width, height, &design));
            assert_eq!(told, json!({ "checked": 4, "off": expected }));
            let (both, size) = together(screen, &design);
            assert_eq!((both.len(), size), (design.len() * 2, (width, height * 2)));
        }
    }
}
