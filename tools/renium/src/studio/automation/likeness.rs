//! Measures how far a screen is from its design: around the edges of each box
//! and text of the screen, how many pixels away the design has the same edge.
use super::looks::Pixels;
use super::*;

/// How far off an edge may be, and how far from its place it is looked for.
const CLOSE: i64 = 2;
const REACH: i64 = 48;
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
            let Some(said) = said(area, letters, screen, design) else {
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
/// it shows on the screen.
fn said(
    [left, top, right, bottom]: [i64; 4],
    letters: bool,
    screen: Pixels<'_>,
    design: Pixels<'_>,
) -> Option<String> {
    let (wide, tall) = (right - left, bottom - top);
    if wide.min(tall) < 4 {
        return None;
    }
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
            screen,
            design,
        )
    };
    let sides = if letters {
        let reach = (tall * 3 / 2).min(wide);
        let level = edge(false, top - 3, bottom + 3);
        [
            edge(true, left - 4, left + reach),
            edge(true, right - reach, right + 4),
            level,
            level,
        ]
    } else {
        let (x, y) = ((wide / 2).min(8), (tall / 2).min(8));
        [
            edge(true, left - 8, left + x),
            edge(true, right - x, right + 8),
            edge(false, top - 8, top + y),
            edge(false, bottom - y, bottom + 8),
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
    for (first, last, [less, more], [narrow, broad]) in [
        (sides[0], sides[1], ["left", "right"], ["narrow", "wide"]),
        (sides[2], sides[3], ["high", "low"], ["short", "tall"]),
    ] {
        let (first, last) = (first.or(last), last.or(first));
        let (Some(first), Some(last)) = (first, last) else {
            continue;
        };
        let grown = first - last;
        let moved = if first.abs() < last.abs() {
            first
        } else {
            last
        };
        if grown.abs() > CLOSE {
            let way = if grown > 0 { broad } else { narrow };
            said.push(format!("{} px too {way}", grown.abs()));
        }
        if moved.abs() > CLOSE {
            let far = if less == "left" { "far " } else { "" };
            let way = if moved > 0 { less } else { more };
            said.push(format!("{} px too {far}{way}", moved.abs()));
        }
    }
    if !letters && wide.min(tall) >= 16 {
        let moved = |first: Option<i64>, last: Option<i64>| first.or(last).unwrap_or_default();
        let by = (moved(sides[0], sides[1]), moved(sides[2], sides[3]));
        let rim = [left + 4, top + 4, right - 5, bottom - 5];
        let (here, there) = (color(rim, (0, 0), screen), color(rim, by, design));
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
    screen: Pixels<'_>,
    design: Pixels<'_>,
) -> Option<Option<i64>> {
    let here = profile(upright, (from, to), along, screen)?;
    let mut best = (0.8, None);
    for step in 0..=REACH * 2 {
        // 0, 1, -1, 2, -2: of two that are as alike the nearer one is meant.
        let by = if step % 2 == 1 {
            step / 2 + 1
        } else {
            -step / 2
        };
        let there = profile(upright, (from + by, to + by), along, design);
        let alike = there.map_or(0., |there| alike(&here, &there));
        if alike > best.0 + if best.1.is_some() { 0.01 } else { 0. } {
            best = (alike, Some(by));
        }
    }
    Some(best.1)
}

/// The mean color of each line across an edge, where one shows.
fn profile(
    upright: bool,
    (from, to): (i64, i64),
    (start, end): (i64, i64),
    (width, height, rgba): Pixels<'_>,
) -> Option<Vec<[f64; 3]>> {
    let (width, height) = (i64::from(width), i64::from(height));
    let (across, down) = if upright {
        (width, height)
    } else {
        (height, width)
    };
    let (start, end) = (start.max(0), end.min(down));
    if from < 0 || to > across || end <= start {
        return None;
    }
    let step = ((end - start) / 64).max(1) as usize;
    let line = |at: i64| {
        let mut sum = [0.; 3];
        let mut count = 0.;
        for beside in (start..end).step_by(step) {
            let (x, y) = if upright { (at, beside) } else { (beside, at) };
            let pixel = &rgba[(y * width + x) as usize * 4..];
            (sum.iter_mut().zip(pixel)).for_each(|(sum, value)| *sum += f64::from(*value));
            count += 1.;
        }
        sum.map(|sum| sum / count)
    };
    let lines = (from..to).map(line).collect::<Vec<_>>();
    let shows = (0..3).any(|channel| {
        let values = lines.iter().map(|color| color[channel]);
        values.clone().fold(f64::MIN, f64::max) - values.fold(f64::MAX, f64::min) >= 12.
    });
    shows.then_some(lines)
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
        let boxes = |ink: [usize; 4]| {
            json!({
                "viewportWidth": 640, "viewportHeight": 360,
                "boxes": [
                    { "p": "Shop.Window", "box": [100, 60, 400, 240] },
                    { "p": "Shop.Window.Buy1", "box": [120, 240, 120, 40] },
                    { "p": "Shop.Window.Buy2", "box": [260, 240, 120, 40] },
                    { "p": "Shop.Window.Title", "ink": ink },
                    { "p": "Shop.Nothing", "box": [520, 20, 60, 30] },
                ],
            })
        };
        let buys = [([120, 240, 120, 40], white), ([260, 240, 120, 40], white)];
        let screen = [vec![window], buys.to_vec(), word(120, 80).to_vec()].concat();
        let ink = [120, 80, 80, 14];
        let shifted = |by: usize| {
            let moved = |([x, y, w, h], color): ([usize; 4], [u8; 3])| ([x + by, y, w, h], color);
            drawn(&screen.iter().copied().map(moved).collect::<Vec<_>>())
        };
        let cases = [
            (drawn(&screen), vec![]),
            (shifted(2), vec![]),
            (shifted(9), vec!["Shop.Window: 9 px too far left"]),
            (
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
                drawn(&[window, buys[0], buys[1]]),
                vec!["Shop.Window.Title: the design has nothing like it here"],
            ),
        ];
        let screen = drawn(&screen);
        for (design, expected) in cases {
            let (width, height) = SIZE;
            let screen = (width, height, &screen[..]);
            let told = off(&boxes(ink), screen, (width, height, &design));
            assert_eq!(told, json!({ "checked": 4, "off": expected }));
            let (both, size) = together(screen, &design);
            assert_eq!((both.len(), size), (design.len() * 2, (width, height * 2)));
        }
    }
}
