//! Which frames of a capture a question is about, what they are put together by
//! and by what the worst are chosen.
use super::study::PARTS;
use anyhow::{Result, bail, ensure};

/// A time in a recording: between two edges, or the frames in which a scope ran.
pub(in crate::studio::automation) struct Moment {
    from: Edge,
    to: Option<Edge>,
}

enum Edge {
    /// Where the recording begins or ends.
    Recording,
    /// Seconds since the recording began.
    At(f64),
    /// Seconds since the other edge.
    After(f64),
    /// A frame in which a scope of this name ran.
    Ran(String),
}

impl Edge {
    fn read(text: &str) -> Self {
        let text = text.trim();
        let number = |text: &str| {
            let seconds = text.strip_suffix('s').unwrap_or(text).trim_end().parse();
            seconds.ok().filter(|seconds: &f64| seconds.is_finite())
        };
        match (text.strip_prefix('+').and_then(number), number(text)) {
            (Some(after), _) => Self::After(after),
            (None, Some(at)) => Self::At(at),
            _ if text.is_empty() => Self::Recording,
            _ => Self::Ran(text.to_owned()),
        }
    }
}

/// How far a moment has come while the frames go by.
#[derive(Default)]
pub(super) struct Open {
    /// When the time that is open now began.
    since: Option<f64>,
    /// How many there were.
    pub times: usize,
}

impl Moment {
    pub fn read(text: &str) -> Result<Self> {
        const FORMS: &str = "--during takes a scope or label (`boom`), or two edges, each a label, seconds or nothing: `2..4.5`, `boom..boomOver`, `boom..+2`";
        ensure!((1..=256).contains(&text.len()), FORMS);
        let moment = match text.split_once("..") {
            Some((from, to)) => Self {
                from: Edge::read(from),
                to: Some(Edge::read(to)),
            },
            None => Self {
                from: Edge::read(text),
                to: None,
            },
        };
        match (&moment.from, &moment.to) {
            (Edge::Ran(_), None) => {}
            (_, None) | (Edge::After(_), _) => bail!(FORMS),
            (Edge::At(from), Some(Edge::At(to))) if from >= to => {
                bail!("--during {text} ends before it begins")
            }
            _ => {}
        }
        Ok(moment)
    }

    /// The names of scopes it depends on.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        let edges = [Some(&self.from), self.to.as_ref()].into_iter().flatten();
        edges.filter_map(|edge| match edge {
            Edge::Ran(name) => Some(name.as_str()),
            _ => None,
        })
    }

    /// Whether the next frame, which lasts from `begin` to `end`, belongs to it.
    pub(super) fn holds(
        &self,
        open: &mut Open,
        (begin, end): (f64, f64),
        ran: impl Fn(&str) -> bool,
    ) -> bool {
        let begins = match &self.from {
            Edge::Ran(name) => ran(name),
            Edge::At(at) => open.times == 0 && end > *at,
            _ => open.times == 0,
        };
        let Some(to) = &self.to else {
            open.times += usize::from(begins);
            return begins;
        };
        if begins {
            open.times += usize::from(open.since.is_none());
            // Seconds count from the last time that it ran.
            if open.since.is_none() || matches!(to, Edge::After(_)) {
                open.since = Some(begin);
            }
        }
        let Some(since) = open.since else {
            return false;
        };
        let over = match to {
            Edge::Recording => false,
            Edge::At(at) => begin >= *at,
            Edge::After(seconds) => begin >= since + seconds && !begins,
            Edge::Ran(name) => {
                if ran(name) {
                    open.since = None;
                }
                false
            }
        };
        if over {
            open.since = None;
        }
        !over
    }
}

/// What has a line of its own in a table over time.
pub(in crate::studio::automation) enum Each {
    Frame,
    Seconds(f64),
    /// Every label or scope of a name that ran in the frames.
    Ran(String),
}

impl Each {
    pub fn read(text: &str) -> Result<Self> {
        ensure!(
            (1..=256).contains(&text.len()),
            "--each takes `frame`, `second`, seconds (0.5) or the name of a label"
        );
        let number = if text == "second" {
            "1"
        } else {
            text.strip_suffix('s').unwrap_or(text)
        };
        Ok(match number.parse::<f64>() {
            _ if text == "frame" => Self::Frame,
            Ok(seconds) => {
                ensure!(
                    (0.001..=60.0).contains(&seconds),
                    "--each takes 0.001–60 seconds"
                );
                Self::Seconds(seconds)
            }
            Err(_) => Self::Ran(text.to_owned()),
        })
    }
}

/// What the worst frames have the most of.
pub(in crate::studio::automation) enum Worst {
    Frame,
    /// The work of the CPU without Studio's own and Renium's.
    Game,
    Gpu,
    /// A part of the split, by its place in it.
    Part(usize),
    /// A scope, a script or a label.
    Scope(String),
}

impl Worst {
    pub fn read(text: &str) -> Result<Self> {
        ensure!(
            (1..=256).contains(&text.len()),
            "--worst takes game, scripts, another part of splitMs, gpu, frame or the name of a scope"
        );
        let part = PARTS.iter().position(|(_, name)| *name == text);
        Ok(match (text, part) {
            ("frame", _) => Self::Frame,
            ("game", _) => Self::Game,
            ("gpu", _) => Self::Gpu,
            (_, Some(part)) => Self::Part(part),
            _ => Self::Scope(text.to_owned()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moment_begins_and_ends_where_it_says() {
        // Frames of half a second; the label `boom` runs in some and `over` in one.
        let held = |moment: &str, boom: &[usize], over: usize| {
            let moment = Moment::read(moment).unwrap();
            let mut open = Open::default();
            let frames = (0..10usize).filter(|index| {
                let begin = *index as f64 / 2.0;
                moment.holds(&mut open, (begin, begin + 0.5), |name| match name {
                    "boom" => boom.contains(index),
                    _ => *index == over,
                })
            });
            let frames = Vec::from_iter(frames);
            (frames, open.times)
        };
        for (moment, boom, over, frames, times) in [
            ("boom", &[2, 3][..], 0, &[2, 3][..], 2),
            ("1..2.2", &[], 0, &[2, 3, 4], 1),
            ("4..", &[], 0, &[8, 9], 1),
            ("..1s", &[], 0, &[0, 1], 1),
            ("boom..over", &[2, 3], 5, &[2, 3, 4, 5], 1),
            ("boom..+1", &[1, 2, 7], 0, &[1, 2, 3, 7, 8], 2),
            ("boom..4", &[6], 0, &[6, 7], 1),
            ("boom..", &[7], 0, &[7, 8, 9], 1),
            ("boom..over", &[], 5, &[], 0),
        ] {
            assert_eq!(held(moment, boom, over), (frames.into(), times), "{moment}");
        }
        for wrong in ["", "3", "+2", "+2..4", "4..2"] {
            assert!(Moment::read(wrong).is_err(), "{wrong}");
        }
    }
}
