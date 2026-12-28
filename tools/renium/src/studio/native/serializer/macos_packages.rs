//! A Roblox package in Studio on a Mac: what its link holds is read and set as
//! properties, and PackageUIService publishes and updates it.
use super::super::super::packages::{self, Link, Package};
use super::super::super::{PackageAction, PackageActionResult, PackageTarget};
use super::*;
use field_batch::NativeField;

struct RunningPackage<'a> {
    pid: u32,
    title: &'a str,
    target: &'a PackageTarget,
    timeout: Duration,
    /// Looked up once until another package takes its place.
    found: Option<NativePropertyBatch>,
}

impl RunningPackage<'_> {
    /// Reads fields of the link, or sets those that come with a text.
    fn fields<const N: usize>(&mut self, fields: [(&str, Option<&str>); N]) -> Result<[String; N]> {
        let found = match &mut self.found {
            Some(found) => found,
            none => {
                let path = NativePropertyPath {
                    segments: &self.target.path_segments,
                    ordinals: &self.target.path_ordinals,
                };
                let package =
                    NativePropertyBatch::package(self.pid, self.title, path, self.timeout)?;
                none.insert(package)
            }
        };
        let fields = fields.map(|(property, text)| NativeField {
            target: 1,
            class: "PackageLink",
            property,
            text,
        });
        let held = found.run_fields(&fields, None, self.timeout)?.into_iter();
        let held = held
            .map(|held| Ok(held?.text))
            .collect::<Result<Vec<_>>>()?;
        (held.try_into()).map_err(|_| anyhow::anyhow!("Studio left out fields of the PackageLink"))
    }

    fn call(&self, name: &str, timeout: Duration) -> Result<()> {
        let PackageTarget {
            path_segments,
            path_ordinals,
            ..
        } = self.target;
        let started = Instant::now();
        prepare_task_context(self.pid, self.title, timeout)?;
        let mut native = prepare_property(
            self.pid,
            self.title,
            path_segments,
            path_ordinals,
            "Name",
            timeout,
        )?;
        let memory = &native.memory;
        let service = resolve_path(memory, &["PackageUIService".into()], &[])?[0].0;
        let member = memory.reflected(memory.member(service, name)?)?;
        let methods = memory.in_file(memory.pointer(service)?);
        let call = memory.build.package_call(name, &member, Some(methods))?;
        let input = super::super::super::functions::package_input(name, service);
        native.put_call(input, &member, call)?;
        let remaining = macos_deadline::remaining(started + timeout, Instant::now())?;
        let answer = native.call_function_answer(remaining)?;
        anyhow::ensure!(
            answer["httpError"] == false,
            "Studio did not change the package: {}",
            answer["text"].as_str().unwrap_or_default()
        );
        Ok(())
    }
}

impl Package for RunningPackage<'_> {
    fn link(&mut self) -> Result<Link> {
        let [modified, new_version, version] = self
            .fields(["ModifiedState", "HasNewVersion", "VersionNumber"].map(|name| (name, None)))?;
        Ok(Link {
            modified: modified.parse()?,
            new_version: new_version == "true",
            version: version.parse()?,
        })
    }

    fn act(&mut self, action: PackageAction, timeout: Duration) -> Result<()> {
        match action {
            PackageAction::Desync => drop(self.fields([("ModifiedState", Some("1"))])?),
            PackageAction::Restore => drop(self.fields([("ModifiedState", Some("-1"))])?),
            PackageAction::Publish => self.call("PublishPackage", timeout)?,
            PackageAction::Update => {
                self.call("SetPackageVersion", timeout)?;
                self.found = None;
            }
        }
        Ok(())
    }
}

pub(in super::super::super) fn platform_package_status(
    pid: u32,
    title: &str,
    target: &PackageTarget,
) -> Result<PackageActionResult> {
    let mut package = RunningPackage {
        pid,
        title,
        target,
        timeout: field_batch::NATIVE_LIMIT,
        found: None,
    };
    packages::status(&mut package, target)
}

pub(in super::super::super) fn platform_package_action(
    pid: u32,
    title: &str,
    target: &PackageTarget,
    action: PackageAction,
    timeout: Duration,
) -> Result<PackageActionResult> {
    let mut package = RunningPackage {
        pid,
        title,
        target,
        timeout: timeout.min(field_batch::NATIVE_LIMIT),
        found: None,
    };
    packages::run(&mut package, target, action, timeout)
}
