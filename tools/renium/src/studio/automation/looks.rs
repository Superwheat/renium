//! Says what looks wrong in a picture that was just taken. The plugin judges
//! boxes and parts; this measures the letters and icons it asks about in the
//! picture itself, and tells a fault in full once.
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use super::*;
use crate::system::LockRecover;

pub(super) const MOST_LINES: usize = 6;
/// Of a thing, or of a whole folder of things, seen from every side.
pub(super) const MOST_AROUND: usize = 30;
pub(super) const REMEMBERED: Duration = Duration::from_secs(600);

pub(super) type Pixels<'a> = (u32, u32, &'a [u8]);
type Line = (f64, String);

/// Asks one runtime what it sees. A picture is worth having without this, so
/// a runtime that does not answer only makes a line.
pub(super) fn ask(
    bridge: &BridgeServer,
    target: BridgeTarget,
    player: Option<&str>,
    parameters: Value,
) -> Value {
    bridge
        .call_for_selector_with_timeout(
            "looks",
            parameters,
            target,
            player,
            Some(Duration::from_secs(3)),
        )
        .unwrap_or_else(|error| json!({ "problem": error.to_string() }))
}

/// Asks the server which of the parts that look solid to a player and let them
/// through are solid there. Around the same parts as a moment ago it is not
/// asked again.
pub(super) fn let_through(bridge: &BridgeServer, soft: Value) -> Option<Line> {
    static LAST: Mutex<Option<(Instant, Value, Option<Line>)>> = Mutex::new(None);
    let parts = soft.as_array()?;
    if let Some((at, asked, line)) = &*LAST.lock_recover()
        && at.elapsed() < Duration::from_secs(30)
        && *asked == soft
    {
        return line.clone();
    }
    let solid = ask(bridge, BridgeTarget::Server, None, json!({ "soft": soft }));
    let line = through_line(parts, &solid["solid"]);
    if solid["ok"] == true {
        *LAST.lock_recover() = Some((Instant::now(), soft, line.clone()));
    }
    line
}

fn through_line(parts: &[Value], solid: &Value) -> Option<Line> {
    let solid = solid.as_array()?;
    let first = parts.get(solid.first()?.as_u64()? as usize - 1)?[3].as_str()?;
    let more = match solid.len() - 1 {
        0 => String::new(),
        more => format!(" and through {more} more parts around it"),
    };
    Some((
        77.,
        format!(
            "{first}: players walk through it{more}: CanCollide is on on the server and off on the client"
        ),
    ))
}

/// The faults in what a runtime saw, and Edit under `edit` with it.
pub(super) fn lines(seen: &Value, picture: Option<Pixels<'_>>) -> Vec<Line> {
    let mut lines = Vec::new();
    for part in [seen, &seen["edit"]] {
        let told = ["world", "lines"]
            .iter()
            .filter_map(|key| part[*key].as_array())
            .flatten();
        lines.extend(
            told.filter_map(|line| Some((line["w"].as_f64()?, line["t"].as_str()?.to_string()))),
        );
        if let Some(problem) = part["problem"].as_str() {
            lines.push((0., format!("could not look at everything: {problem}")));
        }
    }
    if let Some(picture) = picture {
        off_center(seen, picture, &mut lines);
        if seen["shown"].is_null() {
            lines.extend(glaring(picture));
        }
        if let Some(thing) = seen["shown"].as_str() {
            let white = share_of_middle(picture, |pixel| pixel.iter().all(|part| *part >= 252));
            if share_of_middle(picture, |pixel| pixel.iter().any(|part| *part >= 28)) < 0.01 {
                lines.push((
                    64.,
                    format!("{thing}: almost black in this picture; add --lit to see it in light"),
                ));
            } else if white > 0.3 {
                lines.push((
                    62.,
                    format!(
                        "{thing}: {:.0}% of the middle of this picture is pure white with no color left; less LightEmission, Brightness, Neon or Bloom",
                        white * 100.
                    ),
                ));
            }
        }
    }
    lines
}

/// Takes what a view says about motion out of it: the faults, and the facts.
pub(super) fn judged(said: &mut Value) -> (Vec<Line>, Value) {
    let wrong = lines(&json!({ "lines": said["lines"].take() }), None);
    let motion = said["motion"].take();
    *said = compact_json(said.take());
    (wrong, motion)
}

/// One strong color without a pattern that fills much of a picture: a floor, a
/// wall or a window that shouts over everything else in it.
fn glaring((width, height, rgba): Pixels<'_>) -> Option<Line> {
    const SHARE: f64 = 0.35;
    let (width, height) = (width as usize, height as usize);
    // Pixels and their summed colors for each twelfth of the color circle.
    let mut hues = [(0_usize, [0_usize; 3]); 12];
    let mut all = 0_usize;
    for y in (0..height).step_by(6) {
        for x in (0..width).step_by(6) {
            all += 1;
            let start = (y * width + x) * 4;
            let [red, green, blue] = [0, 1, 2].map(|part| i32::from(rgba[start + part]));
            let (most, least) = (red.max(green).max(blue), red.min(green).min(blue));
            // The colors of grass, sky and wood stay below this.
            if most < 120 || (most - least) * 100 < most * 88 {
                continue;
            }
            let spread = f64::from(most - least);
            let turn = if most == red {
                (f64::from(green - blue) / spread).rem_euclid(6.)
            } else if most == green {
                f64::from(blue - red) / spread + 2.
            } else {
                f64::from(red - green) / spread + 4.
            };
            let (count, sums) = &mut hues[(turn * 2.).round() as usize % 12];
            *count += 1;
            for (sum, part) in sums.iter_mut().zip([red, green, blue]) {
                *sum += part as usize;
            }
        }
    }
    let (count, sums) = hues.into_iter().max_by_key(|(count, _)| *count)?;
    let share = count as f64 / all.max(1) as f64;
    (share >= SHARE).then(|| {
        let [red, green, blue] = sums.map(|sum| sum / count);
        (
            35.,
            format!(
                "the picture: {:.0}% of it is one glaring color, #{red:02x}{green:02x}{blue:02x}; keep strong colors for small things and give what is large a calmer one or a material",
                share * 100.
            ),
        )
    })
}

/// How much of the middle of a picture looks like `is`.
fn share_of_middle((width, height, rgba): Pixels<'_>, is: impl Fn(&[u8]) -> bool) -> f64 {
    let (width, height) = (width as usize, height as usize);
    let (mut alike, mut all) = (0, 0);
    for y in (height / 4..height * 3 / 4).step_by(4) {
        for x in (width / 4..width * 3 / 4).step_by(4) {
            let start = (y * width + x) * 4;
            alike += usize::from(is(&rgba[start..start + 3]));
            all += 1;
        }
    }
    alike as f64 / all.max(1) as f64
}

/// The lines for a reply, worst first, what is new before what is not. One
/// that this Studio was told in the last minutes is only named again, unless
/// the call asked for it and for up to `named` lines. What has the same fault
/// shares a line.
pub(super) fn told(
    bridge: &BridgeServer,
    mut lines: Vec<Line>,
    named: Option<usize>,
) -> Option<Vec<String>> {
    static TOLD: Mutex<Vec<(Instant, String, String)>> = Mutex::new(Vec::new());
    if lines.is_empty() {
        return None;
    }
    lines.sort_by(|a, b| b.0.total_cmp(&a.0));
    // Edit and a client name the same fault of what both have, each with its
    // own numbers.
    let mut named_now = HashSet::new();
    lines.retain(|(_, line)| {
        let (place, fault) = line.split_once(": ").unwrap_or((line, ""));
        named_now.insert(format!("{place}: {}", play_news::without_numbers(fault)))
    });
    let studio = edit_runtime(bridge);
    let mut memory = TOLD.lock_recover();
    memory.retain(|(at, _, _)| at.elapsed() < REMEMBERED);
    let (mut faults, mut again, mut more) = (Vec::<(Vec<String>, String)>::new(), Vec::new(), 0);
    for (_, line) in lines {
        let (place, fault) = line.split_once(": ").unwrap_or((&line, ""));
        let known = memory
            .iter()
            .any(|(_, place, told)| *place == studio && *told == line);
        if known && named.is_none() {
            if again.len() < MOST_LINES {
                again.push(end_of(place).to_string());
            }
            continue;
        }
        let alike = (faults.iter()).position(|(_, told)| told == fault && !fault.is_empty());
        if alike.is_none() && faults.len() == named.unwrap_or(MOST_LINES) {
            more += 1;
            continue;
        }
        match alike {
            Some(alike) => faults[alike].0.push(place.to_string()),
            None => faults.push((vec![place.to_string()], fault.to_string())),
        }
        if !known {
            memory.push((Instant::now(), studio.clone(), line));
        }
    }
    let mut full = faults
        .into_iter()
        .map(|(places, fault)| {
            let mut line = places[..places.len().min(MOST_LINES)].join(", ");
            if places.len() > MOST_LINES {
                line += &format!(" and {} more", places.len() - MOST_LINES);
            }
            if fault.is_empty() {
                line
            } else {
                format!("{line}: {fault}")
            }
        })
        .collect::<Vec<_>>();
    if more > 0 {
        full.push(format!("and {more} less serious"));
    }
    if !again.is_empty() {
        full.push(format!("as told before: {}", again.join(", ")));
    }
    Some(full)
}

/// The last two names of a path, enough for whoever was told the whole.
fn end_of(path: &str) -> &str {
    let dots = path.rmatch_indices('.').map(|(at, _)| at);
    let mut dots = dots.filter(|at| !path[..*at].ends_with('\\'));
    dots.nth(1).map_or(path, |at| &path[at + 1..])
}

struct Area {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

impl Area {
    fn read(value: &Value, across: f64, down: f64) -> Option<Self> {
        let part = |index: usize| value.get(index)?.as_f64();
        Some(Self {
            left: part(0)? * across,
            top: part(1)? * down,
            width: part(2)? * across,
            height: part(3)? * down,
        })
    }
}

/// Letters and icons that sit a few pixels beside the middle of their button
/// although their boxes are centered: the empty rim of an image, a font that
/// draws low.
fn off_center(seen: &Value, (width, height, rgba): Pixels<'_>, lines: &mut Vec<Line>) {
    let (Some(across), Some(down)) = (
        seen["viewportWidth"].as_f64().map(|w| f64::from(width) / w),
        seen["viewportHeight"]
            .as_f64()
            .map(|h| f64::from(height) / h),
    ) else {
        return;
    };
    if !(across.is_finite() && down.is_finite()) || (across / down - 1.).abs() > 0.02 {
        return;
    }
    let mut alike: HashMap<(String, String), (usize, usize)> = HashMap::new();
    for ink in seen["inks"].as_array().into_iter().flatten() {
        if ink["bare"] == true {
            lines.extend(faint(ink, (across, down), (width, height, rgba)));
            continue;
        }
        let (Some(path), Some(frame), Some(expected)) = (
            ink["p"].as_str(),
            Area::read(&ink["box"], across, down),
            Area::read(&ink["ink"], across, down),
        ) else {
            continue;
        };
        let prefix = format!("{path}: ");
        if lines.iter().any(|(_, line)| line.starts_with(&prefix)) {
            continue;
        }
        let color = ink["color"]
            .as_array()
            .map(|channels| std::array::from_fn(|i| channels[i].as_u64().unwrap_or(0) as u8));
        let Some((right, low)) = drawn_offset(&frame, &expected, color, (width, height, rgba))
        else {
            continue;
        };
        let (right, low) = (right / across, low / down);
        if ink["even"] == true {
            lines.extend(uneven_sign(path, &frame, (right, low), (across, down)));
            continue;
        }
        let text = ink["text"].as_str();
        let slack = |outer: f64, inner: f64, scale: f64| (outer - inner).max(0.) / scale;
        let least_right = (0.06 * slack(frame.width, expected.width, across))
            .max(0.015 * frame.width / across)
            .max(if text.is_some() { 2. } else { 3. });
        let least_low = (0.07 * frame.height / down).max(if text.is_some() { 2. } else { 3. });
        let level = text.is_none_or(|text| {
            text.chars().count() == 1
                || text
                    .chars()
                    .any(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || "bdfhklt".contains(c))
                    && !text.contains(['g', 'j', 'p', 'q', 'y', 'Q', ',', ';', '_', '|', '$', '('])
        });
        let (off, side) = if ink["down"] == true && level && low.abs() >= least_low {
            (low, if low > 0. { "below" } else { "above" })
        } else if ink["across"] == true && right.abs() >= least_right {
            (right, if right > 0. { "right of" } else { "left of" })
        } else {
            continue;
        };
        let what = if text.is_some() {
            "letters are"
        } else {
            "picture is"
        };
        let said = format!(
            "its {what} drawn {} px {side} the middle",
            off.abs().round()
        );
        let name = path.rsplit('.').next().unwrap_or(path).to_string();
        let index = lines.len();
        let (_, more) = alike
            .entry((name, said.clone()))
            .and_modify(|(_, more)| *more += 1)
            .or_insert((index, 0));
        if *more == 0 {
            lines.push((39., format!("{prefix}{said}")));
        }
    }
    for (index, more) in alike.into_values().filter(|(_, more)| *more > 0) {
        lines[index].1 += &format!(" (and {more} more like it)");
    }
}

/// A cross or a plus that sits beside the middle of its button. It is the same
/// on all sides, so already a pixel or two show.
fn uneven_sign(
    path: &str,
    frame: &Area,
    (right, low): (f64, f64),
    (across, down): (f64, f64),
) -> Option<Line> {
    let side = (frame.width / across).min(frame.height / down);
    if right.hypot(low) < (0.035 * side).max(1.2) {
        return None;
    }
    let far = |off: f64, less: &str, more: &str| {
        let side = if off < 0. { less } else { more };
        (off.abs() >= 0.5).then(|| format!("{:.1} px {side}", off.abs()))
    };
    let off = [far(right, "left", "right"), far(low, "up", "down")];
    let off = off.into_iter().flatten().collect::<Vec<_>>().join(" and ");
    Some((
        40.,
        format!("{path}: its sign is drawn {off} of the middle"),
    ))
}

/// Letters with nothing drawn behind them that hardly stand out from the world
/// there.
fn faint(
    ink: &Value,
    (across, down): (f64, f64),
    (width, height, rgba): Pixels<'_>,
) -> Option<Line> {
    const LEAST: f64 = 1.7;
    let light = |pixel: &[u8]| {
        let part = |value: u8| (f64::from(value) / 255.).powf(2.2);
        0.2126 * part(pixel[0]) + 0.7152 * part(pixel[1]) + 0.0722 * part(pixel[2]) + 0.05
    };
    let letters = Area::read(&ink["ink"], across, down)?;
    let color = ink["color"].as_array()?;
    let color = [0, 1, 2].map(|part| color.get(part).and_then(Value::as_u64).unwrap_or(0) as u8);
    let own = light(&color);
    let rim = (letters.height * 0.3).max(3.);
    let side = |at: f64, most: u32| at.clamp(0., f64::from(most)) as usize;
    let (left, right) = (letters.left, letters.left + letters.width);
    let (top, bottom) = (letters.top, letters.top + letters.height);
    let mut around = Vec::new();
    for y in side(top - rim, height)..side(bottom + rim, height) {
        let beside = (y as f64) < top - 1. || y as f64 > bottom + 1.;
        for x in side(left - rim, width)..side(right + rim, width) {
            if beside || (x as f64) < left - 1. || x as f64 > right + 1. {
                let at = (y * width as usize + x) * 4;
                let ground = light(&rgba[at..at + 3]);
                around.push(own.max(ground) / own.min(ground));
            }
        }
    }
    let alike = around.iter().filter(|contrast| **contrast < LEAST).count();
    (around.len() > 20 && alike * 10 >= around.len() * 6).then(|| {
        let path = ink["p"].as_str().unwrap_or_default();
        let line = "its text hardly stands out from the world behind it in this picture; a stroke or a background makes it readable";
        (57., format!("{path}: {line}"))
    })
}

/// How far right and low of the middle of `frame` its letters or its icon are
/// drawn, in pixels of the picture. None where that cannot be told: a
/// patterned background, something else of the same color, a cut-off shape.
fn drawn_offset(
    frame: &Area,
    expected: &Area,
    color: Option<[u8; 3]>,
    (width, height, rgba): Pixels<'_>,
) -> Option<(f64, f64)> {
    let rim = (0.1 * frame.width.min(frame.height)).max(2.);
    let room = if color.is_some() {
        (0.35 * expected.height).max(4.)
    } else {
        f64::INFINITY
    };
    let left = (frame.left + rim).max(expected.left - room).ceil() as i64;
    let top = (frame.top + rim).max(expected.top - room).ceil() as i64;
    let right = (frame.left + frame.width - rim)
        .min(expected.left + expected.width + room)
        .floor() as i64;
    let bottom = (frame.top + frame.height - rim)
        .min(expected.top + expected.height + room)
        .floor() as i64;
    if left < 0
        || top < 0
        || right > i64::from(width)
        || bottom > i64::from(height)
        || right - left < 6
        || bottom - top < 6
    {
        return None;
    }
    let at = |x: i64, y: i64| {
        let start = ((y * i64::from(width) + x) * 4) as usize;
        [rgba[start], rgba[start + 1], rgba[start + 2]]
    };
    let apart = |a: [u8; 3], b: [u8; 3]| {
        (0..3)
            .map(|i| a[i].abs_diff(b[i]))
            .max()
            .unwrap_or_default()
    };
    let edge = (left..right)
        .flat_map(|x| [(x, top), (x, bottom - 1)])
        .chain((top..bottom).flat_map(|y| [(left, y), (right - 1, y)]))
        .map(|(x, y)| at(x, y))
        .collect::<Vec<_>>();
    let mut ground = [0u8; 3];
    for (channel, value) in ground.iter_mut().enumerate() {
        let mut values = edge.iter().map(|p| p[channel]).collect::<Vec<_>>();
        values.sort_unstable();
        *value = values[values.len() / 2];
    }
    let plain = edge.iter().filter(|p| apart(**p, ground) <= 40).count();
    if plain * 10 < edge.len() * 9 || color.is_some_and(|color| apart(color, ground) < 90) {
        return None;
    }
    // The frame must end in the picture where its box does: a window that was
    // still sliding when the picture was taken is beside it.
    let (middle_x, middle_y) = (frame.left + frame.width / 2., frame.top + frame.height / 2.);
    let beside = [
        (frame.left - 2., middle_y),
        (frame.left + frame.width + 1., middle_y),
        (middle_x, frame.top - 2.),
        (middle_x, frame.top + frame.height + 1.),
    ];
    if beside.iter().any(|(x, y)| {
        *x >= 0.
            && *y >= 0.
            && *x < f64::from(width)
            && *y < f64::from(height)
            && apart(at(*x as i64, *y as i64), ground) <= 12
    }) {
        return None;
    }
    let drawn = |p: [u8; 3]| match color {
        Some(color) => apart(p, color) <= 60,
        None => apart(p, ground) > 60,
    };
    let (mut low_x, mut low_y, mut high_x, mut high_y) = (right, bottom, left, top);
    let mut count = 0;
    for y in top..bottom {
        for x in left..right {
            if drawn(at(x, y)) {
                count += 1;
                (low_x, high_x) = (low_x.min(x), high_x.max(x + 1));
                (low_y, high_y) = (low_y.min(y), high_y.max(y + 1));
            }
        }
    }
    let (wide, tall) = ((high_x - low_x) as f64, (high_y - low_y) as f64);
    let whole = low_x > left && low_y > top && high_x < right && high_y < bottom;
    let meant = match color {
        Some(_) => {
            wide >= 0.75 * expected.width - 2.
                && wide <= 1.08 * expected.width + 2.
                && tall <= 1.05 * expected.height + 1.
        }
        None => wide >= 0.25 * expected.width && tall >= 0.25 * expected.height,
    };
    (count >= 8 && whole && meant).then(|| {
        (
            (low_x + high_x) as f64 / 2. - middle_x,
            (low_y + high_y) as f64 / 2. - middle_y,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::bridge::routing_tests::fixture;

    struct Canvas(u32, u32, Vec<u8>);

    impl Canvas {
        fn new(width: u32, height: u32, color: [u8; 3]) -> Self {
            let mut canvas = Self(width, height, vec![255; (width * height * 4) as usize]);
            canvas.fill([0, 0, width, height], color);
            canvas
        }

        fn fill(&mut self, [x, y, w, h]: [u32; 4], color: [u8; 3]) {
            for row in y..y + h {
                for column in x..x + w {
                    let at = ((row * self.0 + column) * 4) as usize;
                    self.2[at..at + 3].copy_from_slice(&color);
                }
            }
        }
    }

    const BLUE: [u8; 3] = [40, 90, 200];
    const WHITE: [u8; 3] = [255, 255, 255];

    fn told_of(draw: &[([u32; 4], [u8; 3])], ink: Value) -> Vec<String> {
        let mut canvas = Canvas::new(800, 600, [30, 30, 30]);
        for (area, color) in draw {
            canvas.fill(*area, *color);
        }
        let seen = json!({ "viewportWidth": 400, "viewportHeight": 300, "inks": [ink] });
        lines(&seen, Some((canvas.0, canvas.1, &canvas.2)))
            .into_iter()
            .map(|(_, line)| line)
            .collect()
    }

    #[test]
    fn what_only_the_server_holds_solid_is_named_once() {
        let part = |name: &str| json!([1.5, 2, 3, name]);
        let parts = [
            part("Workspace.Bed"),
            part("Workspace.Fern"),
            part("Workspace.Sofa"),
        ];
        assert!(through_line(&parts, &json!([])).is_none());
        assert!(through_line(&parts, &Value::Null).is_none());
        let line = |solid: Value| through_line(&parts, &solid).unwrap().1;
        assert!(line(json!([3])).starts_with("Workspace.Sofa: players walk through it: "));
        assert!(
            line(json!([1, 3]))
                .starts_with("Workspace.Bed: players walk through it and through 1 more parts")
        );
    }

    /// The picture is drawn at twice the size the boxes are given in.
    #[test]
    fn letters_and_icons_are_measured_where_they_are_drawn() {
        let button = ([200, 200, 200, 80], BLUE);
        let label = |text: &str| {
            json!({
                "p": "Hud.Play", "box": [100, 100, 100, 40], "ink": [130, 108, 40, 24],
                "color": WHITE, "text": text, "across": true, "down": true,
            })
        };
        let letters = |x, y| ([x, y, 76, 32], WHITE);
        let none: Vec<String> = Vec::new();
        assert_eq!(told_of(&[button, letters(262, 224)], label("PLAY")), none);
        assert_eq!(
            told_of(&[button, letters(262, 232)], label("PLAY")),
            ["Hud.Play: its letters are drawn 4 px below the middle"]
        );
        assert_eq!(told_of(&[button, letters(262, 232)], label("Play")), none);
        assert_eq!(
            told_of(&[button, letters(250, 224)], label("play")),
            ["Hud.Play: its letters are drawn 6 px left of the middle"]
        );
        let shine = ([204, 204, 192, 12], WHITE);
        assert_eq!(
            told_of(&[button, shine, letters(262, 232)], label("PLAY")),
            none
        );
        let sliding = ([200, 208, 200, 80], BLUE);
        assert_eq!(told_of(&[sliding, letters(262, 232)], label("PLAY")), none);
        let halves = ([200, 200, 200, 40], [220, 60, 60]);
        assert_eq!(
            told_of(&[button, halves, letters(262, 232)], label("PLAY")),
            none
        );

        let cross = |x, y| {
            let mut ink = label("X");
            ink["box"] = json!([100, 100, 40, 40]);
            ink["ink"] = json!([112, 108, 16, 24]);
            ink["even"] = json!(true);
            told_of(&[([200, 200, 80, 80], BLUE), ([x, y, 24, 24], WHITE)], ink)
        };
        assert_eq!(cross(228, 228), none);
        assert_eq!(cross(229, 227), none, "half a pixel");
        assert_eq!(
            cross(230, 225),
            ["Hud.Play: its sign is drawn 1.0 px right and 1.5 px up of the middle"]
        );

        let icon = json!({
            "p": "Hud.Bag", "box": [100, 100, 60, 60], "ink": [105, 105, 50, 50],
            "across": true, "down": true,
        });
        let square = ([200, 200, 120, 120], BLUE);
        let bag = |x, y| ([x, y, 60, 60], [250, 200, 60]);
        assert_eq!(told_of(&[square, bag(230, 230)], icon.clone()), none);
        assert_eq!(told_of(&[square, bag(234, 230)], icon.clone()), none);
        assert_eq!(
            told_of(&[square, bag(240, 230)], icon),
            ["Hud.Bag: its picture is drawn 5 px right of the middle"]
        );
    }

    #[test]
    fn letters_over_a_world_of_their_own_brightness_are_named() {
        let hud =
            json!({ "p": "Hud.Coins", "ink": [100, 100, 60, 20], "color": WHITE, "bare": true });
        let world = |color| [([0, 0, 800, 600], color), ([210, 206, 90, 28], WHITE)];
        assert_eq!(told_of(&world([40, 90, 60]), hud.clone()), [""; 0]);
        let told = told_of(&world([200, 215, 235]), hud);
        assert!(told[0].starts_with("Hud.Coins: its text hardly stands out"));
    }

    #[test]
    fn a_thing_in_a_black_picture_needs_light_and_in_a_white_one_less() {
        let told_of = |ground: u8, (lamp, lamp_color): (u32, u8), seen: Value| {
            let mut rgba = [ground, ground, ground / 2, 255].repeat(400 * 300);
            for y in 100..100 + lamp {
                for x in 150..150 + lamp {
                    let at = ((y * 400 + x) * 4) as usize;
                    rgba[at..at + 3].copy_from_slice(&[lamp_color, 9, 9]);
                    if lamp_color == 255 {
                        rgba[at..at + 3].fill(255);
                    }
                }
            }
            lines(&seen, Some((400, 300, &rgba))).len()
        };
        let cave = json!({ "shown": "Workspace.Cave" });
        assert_eq!(told_of(9, (0, 0), cave.clone()), 1);
        assert_eq!(told_of(9, (8, 200), cave.clone()), 1);
        assert_eq!(told_of(9, (40, 200), cave.clone()), 0, "a lamp shows it");
        assert_eq!(told_of(35, (0, 0), cave.clone()), 0, "night");
        assert_eq!(
            told_of(90, (100, 255), cave.clone()),
            1,
            "a glow without color"
        );
        assert_eq!(told_of(90, (40, 255), cave), 0, "a white core");
        assert_eq!(told_of(9, (0, 0), json!({})), 0);
    }

    #[test]
    fn a_large_area_in_one_strong_color_is_named_but_not_grass_or_a_small_sign() {
        let told = |floor: [u8; 3], height: u32, seen: Value| {
            let mut canvas = Canvas::new(800, 600, [120, 190, 225]);
            canvas.fill([0, 600 - height, 800, height], floor);
            lines(&seen, Some((canvas.0, canvas.1, &canvas.2)))
        };
        let red = told([224, 0, 0], 300, json!({}));
        assert_eq!(red.len(), 1);
        assert!(
            red[0]
                .1
                .starts_with("the picture: 50% of it is one glaring color, #e00000")
        );
        assert!(told([224, 0, 0], 120, json!({})).is_empty(), "a red strip");
        assert!(told([75, 151, 75], 500, json!({})).is_empty(), "grass");
        assert!(
            told([163, 162, 165], 500, json!({})).is_empty(),
            "a baseplate"
        );
        assert!(told([60, 5, 5], 500, json!({})).is_empty(), "a dark room");
        let close = json!({ "shown": "Workspace.FireTruck" });
        assert!(
            told([224, 0, 0], 500, close).is_empty(),
            "a red thing up close"
        );
    }

    #[test]
    fn a_view_is_taken_on_the_client_and_given_back() {
        let (bridge, calls) = device::tests::studio(
            |_, params| match params["action"].as_str() {
                Some("prepare") if params["path"] == "Workspace.Pet" => json!({
                    "ok": true, "token": "t", "held": true, "fov": 70,
                    "lookAt": "Workspace.Pet", "from": [1.234, 5, -9.87], "clear": true,
                }),
                Some("prepare") => json!({ "ok": true, "token": "t", "held": false }),
                _ => json!({
                    "ok": params["token"] == "t", "sounds": params["startedUnixMs"],
                }),
            },
            &["Ann"],
        );
        let look = |args: CameraArgs| {
            let watched = Watched {
                seconds: 65.,
                motion: true,
                sounds: false,
                size: None,
            };
            View::take(
                &bridge,
                BridgeTarget::Client,
                Some("Ann"),
                &args,
                Some(watched),
            )
        };
        let view = look(CameraArgs {
            look_at: Some("Workspace.Pet".into()),
            no_ui: true,
            ..Default::default()
        });
        let view = view.unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<CameraArgs>(&view.exact).unwrap(),
            CameraArgs {
                look_at: Some("Workspace.Pet".into()),
                from: Some("1.234,5,-9.87".into()),
                fov: Some(70.),
                no_ui: true,
                clear: true,
                ..Default::default()
            }
        );
        assert_eq!(
            view.give_back(&bridge, Some((9, 60.))).unwrap(),
            json!({ "lookAt": "Workspace.Pet", "from": [1.2, 5.0, -9.9], "fov": 70, "sounds": 9 })
        );
        let point = |from: &str| CameraArgs {
            look_at: Some("1,2,3".into()),
            from: Some(from.into()),
            ..Default::default()
        };
        assert_eq!(
            missing_step("Path segment 'Old Shop' not found under Workspace.Map"),
            Some(("Workspace.Map", "Old Shop"))
        );
        let lost = look(point("-4,5,6")).unwrap().unwrap();
        assert!(lost.said["note"].as_str().unwrap().contains("did not hold"));
        assert!(look(point("1,2,3")).is_err());
        let from = |from: Option<&str>, fov: Option<f64>| CameraArgs {
            from: from.map(str::to_owned),
            fov,
            ..Default::default()
        };
        look(from(Some("spawn"), None)).unwrap().unwrap();
        for (args, refusal) in [
            (from(Some("1,2,3"), None), "--from X,Z needs --look-at"),
            (from(None, Some(50.)), "--fov goes with --look-at or --from"),
        ] {
            let error = look(args).err().unwrap().to_string();
            assert!(error.starts_with(refusal), "{error}");
        }
        let calls = calls.lock().unwrap();
        assert!(calls.iter().all(|(runtime, _)| runtime == "ann"));
        let sent = &calls[0].1;
        assert_eq!(
            (&sent["hideUi"], &sent["seconds"]),
            (&json!(true), &json!(65.))
        );
        assert_eq!(
            calls[1].1,
            json!({ "action": "restore", "token": "t", "startedUnixMs": 9, "seconds": 60. })
        );
        assert_eq!(calls[2].1["lookAt"], json!([1., 2., 3.]));
        assert_eq!(calls[2].1["position"], json!([-4., 5., 6.]));
        assert_eq!(calls[3].1["stand"], "spawn");
        assert_eq!(calls.len(), 4);
    }

    #[test]
    fn what_was_told_is_named_by_the_end_of_its_path() {
        for (path, end) in [
            ("Main.Shop.List.Row[2].Buy", "Row[2].Buy"),
            (r"Main.Shop.No\. 1.Buy", r"No\. 1.Buy"),
            ("Hud.Buy", "Hud.Buy"),
            ("the light", "the light"),
        ] {
            assert_eq!(end_of(path), end);
        }
    }

    #[test]
    fn a_fault_is_told_in_full_once_worst_first() {
        let bridge = fixture();
        let seen = json!({
            "lines": (0..7).map(|i| json!({ "t": format!("Hud.B{i}: {} px, too small to tap", 9 + i), "w": 50 + i })).collect::<Vec<_>>(),
            "world": [{ "t": "Workspace.Dummy: all of its parts are black", "w": 78 }],
        });
        let first = told(&bridge, lines(&seen, None), None).unwrap();
        assert_eq!(first.len(), 7);
        assert_eq!(first[6], "and 2 less serious");
        assert_eq!(first[0], "Workspace.Dummy: all of its parts are black");
        assert_eq!(first[1], "Hud.B6: 15 px, too small to tap");
        let changed = json!({ "lines": [
            { "t": "Hud.B6: 15 px, too small to tap", "w": 56 },
            { "t": "Hud.B5: 12 px, too small to tap", "w": 55 },
        ] });
        assert_eq!(
            told(&bridge, lines(&changed, None), None).unwrap(),
            ["Hud.B5: 12 px, too small to tap", "as told before: Hud.B6"]
        );
        let rest = told(&bridge, lines(&seen, None), None).unwrap();
        assert_eq!(
            rest[..2],
            [
                "Hud.B1: 10 px, too small to tap",
                "Hud.B0: 9 px, too small to tap"
            ]
        );
        assert!(rest[2].starts_with("as told before: Workspace.Dummy, Hud.B6"));
        assert_eq!(
            told(&bridge, lines(&changed, None), Some(1)).unwrap().len(),
            2
        );
        assert_eq!(told(&bridge, lines(&json!({}), None), None), None);
        let built = json!({ "edit": {
            "world": [{ "t": "Workspace.Tree: floats 1.0 studs above Workspace.Baseplate", "w": 80 }],
            "problem": "no camera",
        } });
        assert_eq!(
            told(&bridge, lines(&built, None), None).unwrap(),
            [
                "Workspace.Tree: floats 1.0 studs above Workspace.Baseplate",
                "could not look at everything: no camera"
            ]
        );
        let steam = |share: u32| json!([{ "t": format!("Workspace.Pot.Steam: {share} % of its particles fly through Workspace.Roof"), "w": 64 }]);
        let both = json!({ "world": steam(36), "edit": { "world": steam(34) } });
        let both = told(&bridge, lines(&both, None), None).unwrap();
        assert_eq!(both.len(), 1, "{both:?}");
        let alike = json!({ "world": (0..8).map(|i| json!({ "t": format!("Workspace.Rock[{i}]: has no texture"), "w": 60 }))
            .chain([json!({ "t": "Workspace.Door: does nothing", "w": 40 })]).collect::<Vec<_>>() });
        let alike = told(&bridge, lines(&alike, None), None).unwrap();
        assert!(alike[0].ends_with("Workspace.Rock[5] and 2 more: has no texture"));
        assert_eq!(alike[1..], ["Workspace.Door: does nothing"]);
    }
}
