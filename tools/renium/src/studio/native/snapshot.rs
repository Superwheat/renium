use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};

use crate::app::timing::current_millis;

#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct NativeSnapshot {
    pub instance_count: usize,
    pub output_size: u64,
    pub trace_ms: f64,
    pub discover_ms: f64,
    pub helper_ms: f64,
    pub invoke_ms: f64,
    pub validate_ms: f64,
    pub context_ms: f64,
    pub collect_ms: f64,
    pub serialize_ms: f64,
    pub write_ms: f64,
    pub elapsed_ms: f64,
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
#[derive(Clone, Copy)]
pub(crate) struct NativeSnapshotRoots<'a> {
    pub exact_service: Option<&'a str>,
    pub containing_service: Option<&'a str>,
}

pub(crate) fn temporary_output_path(output: &Path, pid: u32) -> Result<PathBuf> {
    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("Could not create {}", parent.display()))?;
    let name = output
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("place.rbxl");
    Ok(parent.join(format!(
        ".{name}.renium-native-{pid}-{}.rbxl",
        current_millis()
    )))
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn validate_native_snapshot(
    path: &Path,
    expected_roots: NativeSnapshotRoots<'_>,
) -> Result<(usize, f64)> {
    let started = Instant::now();
    let file = File::open(path).with_context(|| format!("Could not read {}", path.display()))?;
    let flat = rbx_binary::Deserializer::new()
        .deserialize_flat_structure(BufReader::new(file))
        .context("Studio native serializer returned an invalid RBXL")?;
    if expected_roots.exact_service.is_none()
        && flat
            .metadata
            .get("ExplicitAutoJoints")
            .is_some_and(|value| value == "true")
    {
        bail!("Studio native serializer returned an instance model instead of a place");
    }
    if let Some(service) = expected_roots.exact_service {
        if flat.root_indices.len() != 1
            || flat
                .instances
                .get(flat.root_indices[0])
                .is_none_or(|instance| instance.class.as_str() != service)
        {
            bail!("Studio native RBXL did not contain exactly one {service} root");
        }
    } else {
        let root_classes = flat
            .root_indices
            .iter()
            .filter_map(|index| flat.instances.get(*index))
            .map(|instance| instance.class.as_str())
            .collect::<Vec<_>>();
        if !["Workspace", "Players", "MaterialService"]
            .iter()
            .all(|required| root_classes.iter().any(|class| class == required))
        {
            bail!("Studio native RBXL omitted required service roots");
        }
        if let Some(service) = expected_roots.containing_service
            && !root_classes.iter().any(|class| class == &service)
        {
            bail!("Studio native RBXL omitted the {service} service root");
        }
    }
    Ok((
        flat.instances.len(),
        started.elapsed().as_secs_f64() * 1000.0,
    ))
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn finalize_native_snapshot(
    temporary: &Path,
    output: &Path,
    reported_size: u64,
    expected_roots: NativeSnapshotRoots<'_>,
) -> Result<(usize, f64)> {
    let written_size = fs::metadata(temporary)
        .with_context(|| format!("Studio did not create {}", temporary.display()))?
        .len();
    if reported_size == 0 || written_size != reported_size {
        bail!("Studio native serializer reported {reported_size} bytes but wrote {written_size}");
    }
    let validated = validate_native_snapshot(temporary, expected_roots)?;
    fs::rename(temporary, output).with_context(|| {
        format!(
            "Could not move validated native snapshot from {} to {}",
            temporary.display(),
            output.display()
        )
    })?;
    Ok(validated)
}

#[test]
fn a_place_studio_wrote_in_part_replaces_no_file() {
    use rbx_dom_weak::{InstanceBuilder, WeakDom};
    let folder = crate::tests::support::temp_dir("native-snapshot");
    let output = folder.join("Shop.rbxl");
    fs::write(&output, "the place of before").unwrap();
    let wrote = |services: &[&str], short: u64| {
        let temporary = temporary_output_path(&output, 7).unwrap();
        assert!(temporary.starts_with(&folder) && temporary != output);
        let services = services.iter().map(|class| InstanceBuilder::new(*class));
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_children(services));
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
        fs::write(&temporary, &bytes).unwrap();
        let roots = NativeSnapshotRoots {
            exact_service: None,
            containing_service: Some("Lighting"),
        };
        let told = finalize_native_snapshot(&temporary, &output, bytes.len() as u64 - short, roots);
        told.map(|(instances, _)| instances)
            .map_err(|error| error.to_string())
    };
    let whole = ["Workspace", "Players", "MaterialService", "Lighting"];
    for (services, short, why) in [
        (&whole[..], 1, "bytes but wrote"),
        (&whole[1..], 0, "omitted required service roots"),
        (&whole[..3], 0, "omitted the Lighting service root"),
    ] {
        let told = wrote(services, short).unwrap_err();
        assert!(told.contains(why), "{told}");
        assert_eq!(fs::read(&output).unwrap(), b"the place of before");
    }
    assert_eq!(wrote(&whole, 0), Ok(4));
    assert!(fs::read(&output).unwrap().starts_with(b"<roblox!"));
}
