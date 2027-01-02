//! Whether two pictures of one view show the same, and where they do not.
use std::ops::Range;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::picture::area_average;
use crate::cli::CameraArgs;

/// The PNG text that holds the view a picture was taken from.
pub(crate) const VIEW: &str = "Renium view";
const CHANNELS: usize = 4;
const MOST_PLACES: usize = 6;
/// Squares that differ within this many squares of each other are one place.
const REACH: usize = 3;

pub(crate) struct Picture {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) rgba: Vec<u8>,
}

impl Picture {
    /// A picture `rbx sc` took, with its view where one was chosen for it.
    pub(crate) fn read(path: &Path) -> Result<(Self, Option<CameraArgs>)> {
        let unread = || {
            format!(
                "Cannot read {0}. Take it first: `rbx sc --look-at PATH {0}`",
                path.display()
            )
        };
        let png = std::fs::read(path).with_context(unread)?;
        let (rgba, (width, height)) = super::picture::rgba(&png).with_context(unread)?;
        let reader = png::Decoder::new(&png[..]).read_info()?;
        let mut texts = reader.info().uncompressed_latin1_text.iter();
        let view = texts
            .find(|text| text.keyword == VIEW)
            .and_then(|text| serde_json::from_str(&text.text).ok());
        let picture = Self {
            width,
            height,
            rgba,
        };
        Ok((picture, view))
    }

    fn part(&self, across: Range<usize>, down: Range<usize>) -> Self {
        let rows = down.clone().flat_map(|row| {
            let row = &self.rgba[row * self.width * CHANNELS..];
            &row[across.start * CHANNELS..across.end * CHANNELS]
        });
        Self {
            width: across.len(),
            height: down.len(),
            rgba: rows.copied().collect(),
        }
    }

    fn resized(&self, to: (usize, usize)) -> Vec<u8> {
        area_average(&self.rgba, (self.width, self.height), to, CHANNELS)
    }
}

/// A picture held against others of the same view, in squares of a few pixels.
pub(crate) struct Comparison {
    before: Picture,
    pub(crate) after: Picture,
    squares: (usize, usize),
    tolerance: u8,
    resized: Option<String>,
    old: Vec<u8>,
    new: Vec<u8>,
    lowest: Vec<u8>,
    highest: Vec<u8>,
}

struct Place {
    squares: usize,
    left: usize,
    right: usize,
    top: usize,
    bottom: usize,
    most: (u8, usize),
}

fn farthest(a: &[u8], b: &[u8]) -> Vec<u8> {
    let channels = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b));
    let channels = channels.collect::<Vec<_>>();
    let squares = channels.chunks(CHANNELS);
    squares
        .map(|by| by.iter().copied().max().unwrap_or_default())
        .collect()
}

impl Comparison {
    /// A window that changed its size by a few pixels shows the same view a
    /// little larger or wider: then only the common middle is compared, in
    /// larger squares.
    pub(crate) fn new(before: Picture, after: Picture) -> Self {
        let size = |of: &Picture| format!("{}x{}", of.width, of.height);
        let (was, is) = (size(&before), size(&after));
        let same_size = was == is;
        let (side, tolerance) = if same_size { (8, 8) } else { (24, 10) };
        let shape = |of: &Picture| of.width as f64 / of.height as f64;
        let common = shape(&before).min(shape(&after));
        let middle = |of: Picture| {
            let width = ((common * of.height as f64).round() as usize).clamp(1, of.width);
            let left = (of.width - width) / 2;
            of.part(left..left + width, 0..of.height)
        };
        let (before, after) = (middle(before), middle(after));
        let height = before.height.min(after.height);
        let across = (common * height as f64 / side as f64).round() as usize;
        let squares = (across.max(1), (height / side).max(1));
        let old = before.resized(squares);
        let new = after.resized(squares);
        Self {
            before,
            after,
            squares,
            tolerance,
            resized: (!same_size).then(|| {
                format!("the window was {was} and is {is}, which moves the interface at its edges; `--no-ui` pictures leave it out")
            }),
            old,
            lowest: new.clone(),
            highest: new.clone(),
            new,
        }
    }

    /// Another picture of the view as it is now: what is not alike in all of
    /// them moves by itself.
    pub(crate) fn look_again(&mut self, after: Picture) {
        if (after.width, after.height) != (self.after.width, self.after.height) {
            return;
        }
        self.new = after.resized(self.squares);
        self.after = after;
        for (square, value) in self.new.iter().enumerate() {
            self.lowest[square] = self.lowest[square].min(*value);
            self.highest[square] = self.highest[square].max(*value);
        }
    }

    fn around(&self, square: usize, reach: usize) -> impl Iterator<Item = usize> + use<> {
        let (across, down) = self.squares;
        let (x, y) = (square % across, square / across);
        let rows = y.saturating_sub(reach)..(y + reach + 1).min(down);
        rows.flat_map(move |y| {
            let columns = x.saturating_sub(reach)..(x + reach + 1).min(across);
            columns.map(move |x| y * across + x)
        })
    }

    /// The squares that differ by far more than they move by themselves.
    fn changed(&self) -> Vec<bool> {
        let moves = farthest(&self.lowest, &self.highest);
        let by = farthest(&self.old, &self.new);
        (by.iter().enumerate())
            .map(|(square, by)| {
                let moves = self.around(square, 1).map(|near| moves[near]).max();
                *by > self.tolerance.max(moves.unwrap_or(0).saturating_mul(3))
            })
            .collect()
    }

    fn places(&self) -> Vec<Place> {
        let by = farthest(&self.old, &self.new);
        let mut left = self.changed();
        let mut places = Vec::new();
        for first in 0..left.len() {
            if !std::mem::take(&mut left[first]) {
                continue;
            }
            let (x, y) = (first % self.squares.0, first / self.squares.0);
            let mut place = Place {
                squares: 0,
                left: x,
                right: x + 1,
                top: y,
                bottom: y + 1,
                most: (0, first),
            };
            let mut open = vec![first];
            while let Some(square) = open.pop() {
                let (x, y) = (square % self.squares.0, square / self.squares.0);
                place.squares += 1;
                place.left = place.left.min(x);
                place.right = place.right.max(x + 1);
                place.top = place.top.min(y);
                place.bottom = place.bottom.max(y + 1);
                place.most = place.most.max((by[square], square));
                open.extend(
                    self.around(square, REACH)
                        .filter(|near| std::mem::take(&mut left[*near])),
                );
            }
            places.push(place);
        }
        places.sort_by_key(|place| std::cmp::Reverse(place.squares));
        places
    }

    pub(crate) fn is_same(&self) -> bool {
        self.places().is_empty()
    }

    /// The squares that differ.
    pub(crate) fn differing(&self) -> Vec<bool> {
        let by = farthest(&self.old, &self.new);
        by.iter().map(|by| *by > self.tolerance).collect()
    }

    /// Whether what differs is at or beside the squares `known`.
    pub(crate) fn differs_only_in(&self, known: &[bool]) -> bool {
        let is_known = |square| {
            self.around(square, REACH)
                .any(|near| known.get(near) == Some(&true))
        };
        (self.differing().iter().enumerate()).all(|(square, by)| !by || is_known(square))
    }

    /// What a reply tells, and where they differ a picture of those places in
    /// both, the earlier one above or on the left. `name` tells what stands at
    /// points given as their share of the width and height.
    pub(crate) fn told(
        &self,
        name: impl Fn(&[[f64; 2]]) -> Result<Vec<String>>,
    ) -> Result<(Value, Option<Picture>)> {
        let mut places = self.places();
        let (across, down) = self.squares;
        let percent = |squares: usize| {
            let share = squares as f64 * 100. / (across * down) as f64;
            format!("{}%", (share * 10.).ceil() / 10.)
        };
        let mut told = json!({ "same": places.is_empty() });
        let count = |squares: Vec<bool>| squares.iter().filter(|is| **is).count();
        let moving = count(self.differing()) - count(self.changed());
        if moving > 0 {
            told["note"] = json!(format!(
                "{} of the picture moves by itself and was left out",
                percent(moving)
            ));
        }
        if places.is_empty() {
            return Ok((told, None));
        }
        if let Some(resized) = &self.resized {
            told["window"] = json!(resized);
        }
        let more = places.len().saturating_sub(MOST_PLACES);
        places.truncate(MOST_PLACES);
        let points = places.iter().map(|place| {
            let (x, y) = (place.most.1 % across, place.most.1 / across);
            [
                (x as f64 + 0.5) / across as f64,
                (y as f64 + 0.5) / down as f64,
            ]
        });
        let names = name(&points.collect::<Vec<_>>())?;
        let mut lines = (places.iter().zip(names))
            .map(|(place, name)| format!("{} at {name}", percent(place.squares)))
            .collect::<Vec<_>>();
        if more > 0 {
            lines.push(format!("{more} smaller places"));
        }
        told["differs"] = json!(lines);
        let span = |from: usize, to: usize, squares: usize| {
            let room = (squares / 3).saturating_sub(to - from).div_ceil(2) + 2;
            from.saturating_sub(room)..(to + room).min(squares)
        };
        let left = places.iter().map(|place| place.left).min().unwrap_or(0);
        let right = places
            .iter()
            .map(|place| place.right)
            .max()
            .unwrap_or(across);
        let top = places.iter().map(|place| place.top).min().unwrap_or(0);
        let bottom = places
            .iter()
            .map(|place| place.bottom)
            .max()
            .unwrap_or(down);
        let (both, shows) = self.both(span(left, right, across), span(top, bottom, down));
        told["shows"] = json!(shows);
        Ok((told, Some(both)))
    }

    fn both(&self, columns: Range<usize>, rows: Range<usize>) -> (Picture, &'static str) {
        let part = |of: &Picture| {
            let scale = |at: usize, squares: usize, pixels: usize| at * pixels / squares;
            let across = |at| scale(at, self.squares.0, of.width);
            let down = |at| scale(at, self.squares.1, of.height);
            of.part(
                across(columns.start)..across(columns.end),
                down(rows.start)..down(rows.end),
            )
        };
        let after = part(&self.after);
        let (width, height) = (after.width, after.height);
        let before = part(&self.before).resized((width, height));
        const LINE: usize = 6;
        if width > height {
            let line = [255; CHANNELS].repeat(width * LINE);
            return (
                Picture {
                    width,
                    height: 2 * height + LINE,
                    rgba: [before, line, after.rgba].concat(),
                },
                "before above, now below",
            );
        }
        let row = width * CHANNELS;
        let rows = before.chunks(row).zip(after.rgba.chunks(row));
        let line = [255; CHANNELS * LINE];
        (
            Picture {
                width: 2 * width + LINE,
                height,
                rgba: rows.flat_map(|(a, b)| [a, &line, b].concat()).collect(),
            },
            "before on the left, now on the right",
        )
    }
}

/// How often a view that differs is looked at again, to leave out what moves.
pub(crate) const LOOKS_AGAIN: usize = 3;

/// What comes into view with the camera loads its textures and details first.
/// A picture that is kept to be compared with later ones is taken once nothing
/// changes but what did before, which moves by itself.
pub(crate) fn still_view(look: impl Fn() -> Result<Picture>) -> Result<Picture> {
    let mut last = look()?;
    let mut moving = Vec::new();
    for _ in 0..LOOKS_AGAIN {
        let comparison = Comparison::new(last, look()?);
        let is_still = comparison.differs_only_in(&moving);
        moving = comparison.differing();
        last = comparison.after;
        if is_still {
            break;
        }
    }
    Ok(last)
}

#[test]
fn a_picture_is_the_same_where_nothing_but_what_moves_by_itself_changed() {
    type Spot = (usize, usize, u8);
    type Size = (usize, usize);
    type Row<'a> = (&'a [Spot], Size, &'a [&'a [Spot]], &'a [&'a str]);
    fn picture(size: Size, spots: &[Spot]) -> Picture {
        let mut rgba = [90, 120, 60, 255].repeat(size.0 * size.1);
        for (left, top, value) in spots {
            for y in *top..top + 40 {
                for x in *left..left + 40 {
                    rgba[(y * size.0 + x) * CHANNELS] = *value;
                }
            }
        }
        Picture {
            width: size.0,
            height: size.1,
            rgba,
        }
    }
    const HD: Size = (1280, 720);
    const FLAME: [&[Spot]; 3] = [&[(600, 400, 200)], &[(600, 400, 0)], &[(604, 400, 150)]];
    let place = "0.2% at 0.03,0.05";
    let loads: [&[Spot]; 2] = [&[(0, 0, 200)], &[(0, 0, 212)]];
    let rows: [Row; 8] = [
        (&[], HD, &[&[]], &[]),
        (&[], HD, &[&[(0, 0, 95)]], &[]),
        (&[], HD, &[&[(0, 0, 200)]], &[place]),
        (&[], HD, &FLAME, &[]),
        (&[(0, 0, 200)], HD, &FLAME, &[place]),
        (&[], HD, &loads, &[place]),
        (&[(616, 340, 200)], (1280, 716), &[&[(616, 338, 200)]], &[]),
        (
            &[],
            (1280, 716),
            &[&[(616, 340, 200)]],
            &["0.5% at 0.50,0.50"],
        ),
    ];
    for (row, (before, size, after, expected)) in rows.into_iter().enumerate() {
        let mut after = after.iter().map(|spots| picture(size, spots));
        let mut comparison = Comparison::new(picture(HD, before), after.next().unwrap());
        after.for_each(|after| comparison.look_again(after));
        let (told, both) = comparison
            .told(|points| {
                let named = points.iter().map(|[x, y]| format!("{x:.2},{y:.2}"));
                Ok(named.collect())
            })
            .unwrap();
        assert_eq!(told["same"], expected.is_empty(), "row {row}: {told}");
        let moves = [3, 4].contains(&row);
        let note = "0.3% of the picture moves by itself and was left out";
        assert_eq!(told["note"], json!(moves.then_some(note)), "row {row}");
        assert_eq!(both.is_none(), expected.is_empty(), "row {row}");
        if !expected.is_empty() {
            assert_eq!(told["differs"], json!(expected), "row {row}");
            assert_eq!(told["shows"], json!("before above, now below"), "row {row}");
        }
    }
    let portrait = (360, 440);
    let comparison = Comparison::new(
        picture(portrait, &[]),
        picture(portrait, &[(0, 0, 200), (320, 400, 200)]),
    );
    let (told, _) = comparison.told(|p| Ok(vec!["x".into(); p.len()])).unwrap();
    assert_eq!(told["shows"], json!("before on the left, now on the right"));
    let views: [(&[&[Spot]], usize); 4] = [
        (&[&[], &[]], 2),
        (&[&[], &[(0, 0, 200)], &[(0, 0, 200)]], 3),
        (&FLAME, 3),
        (&[&[], &[(0, 0, 200)], &[(600, 400, 200)], &[]], 4),
    ];
    for (row, (looks, taken)) in views.into_iter().enumerate() {
        let next = std::cell::Cell::new(0);
        let look = || Ok(picture(HD, looks[next.replace(next.get() + 1)]));
        assert!(still_view(look).unwrap().rgba == picture(HD, looks[taken - 1]).rgba);
        assert_eq!(next.get(), taken, "view {row}");
    }
}
