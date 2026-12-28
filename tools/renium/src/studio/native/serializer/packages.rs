//! What Renium does with a Roblox package, the same on every system.
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

use super::{PackageAction, PackageActionResult, PackageTarget};

/// What the link of a package says of it.
#[derive(Clone, Copy)]
pub(super) struct Link {
    /// 1 while the package differs from its version. Studio leaves 0 until a
    /// first change and sets -1 once the last one is undone.
    pub(super) modified: i64,
    pub(super) new_version: bool,
    pub(super) version: i64,
}

impl Link {
    fn is_changed(self) -> bool {
        self.modified == 1
    }

    /// Studio's own words for it.
    fn status(self) -> &'static str {
        match (self.is_changed(), self.new_version) {
            (false, false) => "Up To Date",
            (true, false) => "Changed",
            (false, true) => "New Version Available",
            (true, true) => "Changed + New Version Available",
        }
    }
}

/// A package in a running Studio.
pub(super) trait Package {
    fn link(&mut self) -> Result<Link>;
    /// Marks the package, or has Studio publish it or put its latest version
    /// in its place.
    fn act(&mut self, action: PackageAction, timeout: Duration) -> Result<()>;
}

fn told(target: &PackageTarget, action: &str, changed: bool, link: Link) -> PackageActionResult {
    PackageActionResult {
        action: action.into(),
        changed,
        path: target.path_segments.join("."),
        status: link.status().into(),
        version: link.version,
    }
}

pub(super) fn status(
    package: &mut impl Package,
    target: &PackageTarget,
) -> Result<PackageActionResult> {
    Ok(told(target, "status", false, package.link()?))
}

pub(super) fn run(
    package: &mut impl Package,
    target: &PackageTarget,
    action: PackageAction,
    timeout: Duration,
) -> Result<PackageActionResult> {
    use PackageAction::{Desync, Publish, Restore, Update};
    let started = Instant::now();
    let path = target.path_segments.join(".");
    let name = match action {
        Desync => "desync",
        Restore => "restore",
        Publish => "publish",
        Update => "update",
    };
    let before = package.link()?;
    ensure!(
        before.version == target.expected_version,
        "Package '{path}' changed while Renium was preparing the action; expected version {}, found {}",
        target.expected_version,
        before.version
    );
    let is_done = |link: Link| match action {
        Desync => link.is_changed(),
        Restore => !link.is_changed(),
        Publish => !link.is_changed() && link.version >= before.version,
        Update => !link.is_changed() && !link.new_version && link.version >= before.version,
    };
    ensure!(
        action != Publish || before.is_changed(),
        "Package '{path}' is '{}'; publishing requires the Changed state",
        before.status()
    );
    if is_done(before) {
        return Ok(told(target, name, false, before));
    }
    let remaining = || {
        timeout.checked_sub(started.elapsed()).with_context(|| {
            format!(
                "Package '{path}' did not finish its {name} within {:.1}s",
                timeout.as_secs_f64()
            )
        })
    };
    package.act(action, remaining()?)?;
    loop {
        match package.link() {
            Ok(link) if is_done(link) => {
                let changed = action != Publish || link.version > before.version;
                return Ok(told(target, name, changed, link));
            }
            // The latest version comes as another instance in the same place.
            Err(error) if action != Update => return Err(error),
            _ => {}
        }
        ensure!(
            matches!(action, Publish | Update),
            "Studio left package '{path}' as it was"
        );
        remaining()?;
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A package that shows each of these links in turn, the last one for good.
    struct Shown(Vec<Option<Link>>, Vec<PackageAction>);

    impl Package for Shown {
        fn link(&mut self) -> Result<Link> {
            let link = match self.0.len() {
                1 => self.0[0],
                _ => self.0.remove(0),
            };
            link.context("The package is gone")
        }
        fn act(&mut self, action: PackageAction, _: Duration) -> Result<()> {
            self.1.push(action);
            Ok(())
        }
    }

    #[test]
    fn an_action_ends_once_studio_shows_its_result_and_does_nothing_without_need() {
        use PackageAction::{Desync, Publish, Restore, Update};
        let link = |modified, new_version, version| {
            Some(Link {
                modified,
                new_version,
                version,
            })
        };
        let target = PackageTarget {
            path_segments: vec!["Workspace".into(), "Pack".into()],
            path_ordinals: Vec::new(),
            expected_version: 3,
        };
        let changed = link(1, false, 3);
        for (action, shown, expected) in [
            (
                Desync,
                vec![link(0, true, 3), link(1, true, 3)],
                Ok((true, "Changed + New Version Available", 1)),
            ),
            (Desync, vec![changed], Ok((false, "Changed", 0))),
            (Desync, vec![link(-1, false, 3)], Err("left package")),
            (
                Desync,
                vec![link(0, false, 4)],
                Err("expected version 3, found 4"),
            ),
            (
                Restore,
                vec![changed, link(-1, false, 3)],
                Ok((true, "Up To Date", 1)),
            ),
            (
                Restore,
                vec![link(0, false, 3)],
                Ok((false, "Up To Date", 0)),
            ),
            (
                Publish,
                vec![changed, changed, link(-1, false, 4)],
                Ok((true, "Up To Date", 1)),
            ),
            (
                Publish,
                vec![link(0, false, 3)],
                Err("requires the Changed state"),
            ),
            (Publish, vec![changed, None], Err("gone")),
            (
                Update,
                vec![changed, None, link(0, true, 4), link(0, false, 4)],
                Ok((true, "Up To Date", 1)),
            ),
            (
                Update,
                vec![link(0, true, 3), link(0, false, 4)],
                Ok((true, "Up To Date", 1)),
            ),
            (
                Update,
                vec![link(-1, false, 3)],
                Ok((false, "Up To Date", 0)),
            ),
            (Update, vec![changed], Err("did not finish its update")),
        ] {
            let mut package = Shown(shown, Vec::new());
            let result = run(&mut package, &target, action, Duration::from_millis(300));
            match (result, expected) {
                (Ok(result), Ok((changed, status, acts))) => {
                    assert_eq!((result.changed, &*result.status), (changed, status));
                    assert_eq!(package.1.len(), acts);
                }
                (Err(error), Err(part)) => assert!(error.to_string().contains(part), "{error}"),
                (result, _) => panic!(
                    "{} instead",
                    result.map_or_else(|e| e.to_string(), |r| r.status)
                ),
            }
        }
    }
}
