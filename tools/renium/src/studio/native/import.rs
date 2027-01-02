use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use rbx_dom_weak::types::{Ref as RbxRef, Variant as RbxVariant};
use rbx_dom_weak::{InstanceBuilder as RbxInstanceBuilder, WeakDom as RbxWeakDom};
use rbx_reflection::{ReflectionDatabase, Scriptability as RbxScriptability};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::app::timing::{log_timing, verbose_timing_logs};
use crate::bytecode::edit::{collect_settings_subtree_preorder, instance_path_parts_key};
use crate::cli::PushEditorChangesArgs;
use crate::editor::types::{
    EditorBinaryExport, EditorBinaryImport, EditorBinaryImportGroup, EditorBinaryPackageRoot,
    EditorBinaryRetainedRoot, EditorBinaryRootPath, EditorChangeSet, EditorInstanceDescriptor,
    ServiceReaderFallback, import_property_omissions,
};
use crate::rbx::decode::{
    NativeOverlayRequest, NativePropertyFilter, RbxSettingsConversionOptions, fetch_native_overlay,
    native_property_filter, overlay_property_names_value, rbx_properties_to_settings_records,
};
use crate::rbx::encode::{collect_rbx_subtree_preorder, rbx_property_descriptor};
#[cfg(test)]
use crate::rbx::model::build_rbx_place;
use crate::rbx::model::{
    BytecodeModelImportRefs, RbxPlaceDocument, rbx_dom_instance_by_path_unique,
    rbx_dom_instance_path_parts, rbx_dom_path_import_refs,
};
use crate::roblox::schema::PropertySchemaMap;
use crate::roblox::services::{explorer_service_order, is_engine_managed_container};
use crate::settings::bytecode::{
    SETTINGS_BINARY_VERSION, SettingsBytecode, SettingsBytecodeInstance,
};
use crate::settings::equivalence::{
    align_settings_ids_to_reference, holds_unread_instances, settings_documents_equivalent,
    stabilize_settings_reference_ids, unread_ids,
};
use crate::settings::held::stands_unchanged;
use crate::settings::tree::{editor_service_root_index, settings_children_by_parent};
use crate::studio::bridge::{BridgeServer, while_asking};
use crate::studio::native::editor::{
    EditorBinaryExportFinishGuard, begin_editor_binary_export, rbx_variant_referent,
    receive_editor_binary_export_bytes, serialized_service_roots,
};
use crate::system::files::{
    absolutize_under, resolve_project_root_if_present, service_settings_path,
};

#[path = "import_extremes.rs"]
mod extremes;
#[path = "import_payload.rs"]
mod payload;

#[cfg(test)]
#[path = "import_route_tests.rs"]
mod import_route_tests;

#[derive(Clone)]
struct PendingEditorBinaryGroup {
    service: String,
    additive: bool,
    target_path: Vec<String>,
    target_ordinals: Vec<usize>,
    target_settings_id: Option<String>,
    roots: Vec<RbxRef>,
    root_settings_ids: Vec<String>,
    viewport_camera: Option<EditorBinaryRootPath>,
}

struct EditorPackageGroupPlan {
    retained_roots: Vec<EditorBinaryRetainedRoot>,
    package_roots: Vec<EditorBinaryPackageRoot>,
    mutation_package_roots: Vec<EditorBinaryPackageRoot>,
    change_generation: Option<u64>,
}

fn service_import_fallback(
    plans: &[EditorPackageGroupPlan],
    reader: Option<ServiceReaderFallback>,
) -> Option<ServiceReaderFallback> {
    if plans.iter().any(|plan| {
        !plan.retained_roots.is_empty()
            || !plan.package_roots.is_empty()
            || !plan.mutation_package_roots.is_empty()
    }) {
        Some(ServiceReaderFallback::PackageRoots)
    } else {
        reader
    }
}

/// Leaves the State to a later write too where `left` has a part of a weld:
/// Studio resets it as that is set.
fn leave_weld_state(weld: &rbx_dom_weak::Instance, service: &str, left: &mut HashSet<String>) {
    let state = weld.properties.get(&rbx_dom_weak::Ustr::from("State"));
    if weld.class == "WeldConstraint"
        && state == Some(&RbxVariant::Int32(3))
        && service != "Workspace"
    {
        left.insert("State".into());
    }
}

fn externalize_imported_references(
    dom: &mut RbxWeakDom,
    imported_refs: &HashSet<RbxRef>,
    unresolved: &HashMap<RbxRef, HashSet<rbx_dom_weak::Ustr>>,
    viewport_ref: Option<RbxRef>,
) -> HashMap<String, HashSet<String>> {
    let mut removed = Vec::new();
    let mut properties_by_path = HashMap::<String, HashSet<String>>::new();
    let mut paths = crate::rbx::model::RbxDomPaths::new(dom);
    for referent in imported_refs.iter().copied() {
        let Some(instance) = dom.get_by_ref(referent) else {
            continue;
        };
        let external_names = instance
            .properties
            .iter()
            .filter_map(|(name, value)| {
                let target = rbx_variant_referent(value)?;
                (!target.is_none()
                    && (!imported_refs.contains(&target) || Some(target) == viewport_ref))
                    .then(|| name.as_str().to_string())
            })
            .collect::<Vec<_>>();
        let unresolved_names = unresolved.get(&referent);
        if external_names.is_empty() && unresolved_names.is_none() {
            continue;
        }
        let (segments, ordinals) = paths.parts(referent);
        let names = properties_by_path
            .entry(instance_path_parts_key(&segments, &ordinals))
            .or_default();
        names.extend(external_names.iter().cloned());
        if let Some(unresolved) = unresolved_names {
            names.extend(unresolved.iter().map(|name| name.as_str().to_string()));
        }
        leave_weld_state(instance, &segments[0], names);
        removed.extend(external_names.into_iter().map(|name| (referent, name)));
    }
    drop(paths);
    for (referent, name) in removed {
        if let Some(instance) = dom.get_by_ref_mut(referent) {
            instance
                .properties
                .remove(&rbx_dom_weak::Ustr::from(name.as_str()));
        }
    }
    properties_by_path
}

fn pending_editor_binary_groups(
    dom: &RbxWeakDom,
    service_roots: &[(String, RbxRef)],
) -> Result<Vec<PendingEditorBinaryGroup>> {
    let mut groups = Vec::with_capacity(service_roots.len());
    for (service, root_ref) in service_roots {
        let root = dom
            .get_by_ref(*root_ref)
            .context("Export service root is missing")?;
        let viewport = (service == "Workspace")
            .then(|| {
                root.properties
                    .get(&rbx_dom_weak::Ustr::from("CurrentCamera"))
                    .and_then(rbx_variant_referent)
            })
            .flatten();
        let mut children = Vec::new();
        let mut nested_groups = Vec::new();
        for referent in root.children().iter().copied() {
            let Some(instance) = dom.get_by_ref(referent) else {
                continue;
            };
            if is_engine_managed_container(service, instance.class.as_str()) {
                nested_groups.push((instance.name.clone(), instance.children().to_vec()));
            } else {
                children.push(referent);
            }
        }
        groups.push(PendingEditorBinaryGroup {
            service: service.clone(),
            additive: false,
            target_path: vec![service.clone()],
            target_ordinals: Vec::new(),
            target_settings_id: None,
            roots: children,
            root_settings_ids: Vec::new(),
            viewport_camera: viewport
                .filter(|referent| !referent.is_none())
                .map(|referent| {
                    let (path_segments, path_ordinals) = rbx_dom_instance_path_parts(dom, referent);
                    EditorBinaryRootPath {
                        path_segments,
                        path_ordinals,
                    }
                }),
        });
        for (target_name, nested_children) in nested_groups {
            groups.push(PendingEditorBinaryGroup {
                service: service.clone(),
                additive: false,
                target_path: vec![service.clone(), target_name],
                target_ordinals: Vec::new(),
                target_settings_id: None,
                roots: nested_children,
                root_settings_ids: Vec::new(),
                viewport_camera: None,
            });
        }
    }
    Ok(groups)
}

fn rbx_subtree_contains_class(dom: &RbxWeakDom, root: RbxRef, class_name: &str) -> bool {
    let mut pending = vec![root];
    while let Some(referent) = pending.pop() {
        let Some(instance) = dom.get_by_ref(referent) else {
            continue;
        };
        if instance.class.as_str() == class_name {
            return true;
        }
        pending.extend(instance.children().iter().rev().copied());
    }
    false
}

fn package_roots_for_groups(
    dom: &RbxWeakDom,
    groups: &[PendingEditorBinaryGroup],
) -> HashSet<RbxRef> {
    groups
        .iter()
        .flat_map(|group| group.roots.iter().copied())
        .collect::<Vec<_>>()
        .into_par_iter()
        .filter(|root| rbx_subtree_contains_class(dom, *root, "PackageLink"))
        .collect()
}

fn has_direct_package_link(dom: &RbxWeakDom, referent: RbxRef) -> bool {
    dom.get_by_ref(referent).is_some_and(|instance| {
        instance.children().iter().any(|child| {
            dom.get_by_ref(*child)
                .is_some_and(|child| child.class.as_str() == "PackageLink")
        })
    })
}

fn actual_package_roots(dom: &RbxWeakDom, roots: &[RbxRef]) -> Vec<RbxRef> {
    let mut pending = roots.to_vec();
    let mut package_roots = Vec::new();
    while let Some(referent) = pending.pop() {
        let Some(instance) = dom.get_by_ref(referent) else {
            continue;
        };
        if has_direct_package_link(dom, referent) {
            package_roots.push(referent);
        }
        pending.extend(instance.children().iter().rev().copied());
    }
    package_roots
}

fn desired_package_reference_services(
    dom: &RbxWeakDom,
    package_roots: &HashSet<RbxRef>,
    logical_properties_by_ref: &HashMap<RbxRef, HashMap<rbx_dom_weak::Ustr, RbxVariant>>,
    refs: &BytecodeModelImportRefs,
) -> Option<HashSet<String>> {
    let mut services = HashSet::new();
    for root in package_roots.iter().copied() {
        let mut subtree = Vec::new();
        collect_rbx_subtree_preorder(dom, root, &mut subtree);
        for referent in subtree {
            let instance = dom.get_by_ref(referent)?;
            for value in instance.properties.values().chain(
                logical_properties_by_ref
                    .get(&referent)
                    .into_iter()
                    .flat_map(|properties| properties.values()),
            ) {
                let Some(target) = rbx_variant_referent(value) else {
                    continue;
                };
                if target.is_none() {
                    continue;
                }
                let service = refs.path_segments_by_ref.get(&target)?.first()?.clone();
                services.insert(service);
            }
        }
    }
    Some(services)
}

fn ensure_package_fingerprint_references_resolve<'a>(
    instance: &rbx_dom_weak::Instance,
    properties: impl Iterator<Item = (&'a rbx_dom_weak::Ustr, &'a RbxVariant)>,
    refs: &BytecodeModelImportRefs,
) -> Result<()> {
    for (name, value) in properties {
        let Some(referent) = rbx_variant_referent(value) else {
            continue;
        };
        if !referent.is_none() && !refs.path_segments_by_ref.contains_key(&referent) {
            bail!(
                "Package preflight cannot resolve {}.{}",
                instance.class,
                name
            );
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct CanonicalRbxSubtree<'a> {
    dom: &'a RbxWeakDom,
    root: RbxRef,
    refs: &'a BytecodeModelImportRefs,
    logical_properties: Option<&'a HashMap<RbxRef, HashMap<rbx_dom_weak::Ustr, RbxVariant>>>,
    json_properties: Option<&'a HashMap<RbxRef, Map<String, Value>>>,
}

#[derive(Clone)]
struct CanonicalRbxSubtreePair {
    desired_root: RbxRef,
    entries: Vec<(RbxRef, RbxRef)>,
}

fn canonical_rbx_import_refs(dom: &RbxWeakDom) -> BytecodeModelImportRefs {
    let mut refs = rbx_dom_path_import_refs(dom, true);
    refs.settings_id_by_ref = refs
        .new_index_by_ref
        .iter()
        .map(|(referent, index)| (*referent, format!("debug:native:{index}")))
        .collect();
    refs
}

fn canonical_rbx_subtree_pair(
    desired: &CanonicalRbxSubtree<'_>,
    live: &CanonicalRbxSubtree<'_>,
) -> Result<Option<CanonicalRbxSubtreePair>> {
    let mut pending = vec![(desired.root, live.root)];
    let mut entries = Vec::new();
    while let Some((desired_referent, live_referent)) = pending.pop() {
        let desired_instance = desired
            .dom
            .get_by_ref(desired_referent)
            .context("Package preflight subtree contains a missing project instance")?;
        let live_instance = live
            .dom
            .get_by_ref(live_referent)
            .context("Package preflight subtree contains a missing Studio instance")?;
        if desired_instance.class != live_instance.class
            || desired_instance.children().len() != live_instance.children().len()
        {
            return Ok(None);
        }
        entries.push((desired_referent, live_referent));
        if desired_instance.children().is_empty() {
            continue;
        }
        let paired_in_order = desired_instance
            .children()
            .iter()
            .zip(live_instance.children())
            .all(|(desired_child, live_child)| {
                desired
                    .dom
                    .get_by_ref(*desired_child)
                    .map(|child| &child.name)
                    == live.dom.get_by_ref(*live_child).map(|child| &child.name)
            });
        if paired_in_order {
            pending.extend(
                desired_instance
                    .children()
                    .iter()
                    .copied()
                    .zip(live_instance.children().iter().copied()),
            );
            continue;
        }
        let mut live_ordinals = HashMap::<&str, usize>::new();
        let mut live_by_name_ordinal = HashMap::with_capacity(live_instance.children().len());
        for child_ref in live_instance.children().iter().copied() {
            let child = live
                .dom
                .get_by_ref(child_ref)
                .context("Package preflight subtree contains a missing Studio child")?;
            let ordinal = live_ordinals.entry(child.name.as_str()).or_default();
            *ordinal += 1;
            live_by_name_ordinal.insert((child.name.as_str(), *ordinal), child_ref);
        }
        let mut desired_ordinals = HashMap::<&str, usize>::new();
        for child_ref in desired_instance.children().iter().copied() {
            let child = desired
                .dom
                .get_by_ref(child_ref)
                .context("Package preflight subtree contains a missing project child")?;
            let ordinal = desired_ordinals.entry(child.name.as_str()).or_default();
            *ordinal += 1;
            let Some(live_child_ref) =
                live_by_name_ordinal.remove(&(child.name.as_str(), *ordinal))
            else {
                return Ok(None);
            };
            pending.push((child_ref, live_child_ref));
        }
    }
    Ok(Some(CanonicalRbxSubtreePair {
        desired_root: desired.root,
        entries,
    }))
}

struct CanonicalRbxInstanceRecord {
    properties: Map<String, Value>,
    attributes: Map<String, Value>,
    source: Option<String>,
}

fn canonical_rbx_instance_record(
    subtree: &CanonicalRbxSubtree<'_>,
    referent: RbxRef,
    database: &ReflectionDatabase<'_>,
    property_filters: &HashMap<String, NativePropertyFilter>,
) -> Result<CanonicalRbxInstanceRecord> {
    let instance = subtree
        .dom
        .get_by_ref(referent)
        .context("Package preflight subtree contains a missing instance")?;
    if instance.class.as_str() == "PackageLink" {
        return Ok(CanonicalRbxInstanceRecord {
            properties: Map::new(),
            attributes: Map::new(),
            source: None,
        });
    }
    let property_filter = property_filters
        .get(instance.class.as_str())
        .context("Package preflight property filter is missing")?;
    ensure_package_fingerprint_references_resolve(
        instance,
        instance.properties.iter(),
        subtree.refs,
    )?;
    let (mut properties, attributes, source) = rbx_properties_to_settings_records(
        instance.class.as_str(),
        instance
            .properties
            .iter()
            .filter(|(_, value)| !matches!(value, RbxVariant::UniqueId(_))),
        database,
        subtree.refs,
        RbxSettingsConversionOptions {
            elide_defaults: true,
            defaults_already_elided: false,
            native_properties_pre_filtered: true,
            native_filter: Some(property_filter),
        },
    );
    if let Some(logical_properties) = subtree
        .logical_properties
        .and_then(|properties_by_ref| properties_by_ref.get(&referent))
    {
        ensure_package_fingerprint_references_resolve(
            instance,
            logical_properties.iter(),
            subtree.refs,
        )?;
        let (logical, _, _) = rbx_properties_to_settings_records(
            instance.class.as_str(),
            logical_properties.iter(),
            database,
            subtree.refs,
            RbxSettingsConversionOptions {
                elide_defaults: true,
                defaults_already_elided: false,
                native_properties_pre_filtered: true,
                native_filter: Some(property_filter),
            },
        );
        properties.extend(logical);
    }
    if let Some(logical) = subtree
        .json_properties
        .and_then(|properties_by_ref| properties_by_ref.get(&referent))
    {
        properties.extend(logical.clone());
    }
    Ok(CanonicalRbxInstanceRecord {
        properties,
        attributes,
        source,
    })
}

fn canonical_rbx_subtrees_equal(
    left: CanonicalRbxSubtree<'_>,
    right: CanonicalRbxSubtree<'_>,
    _entries: &[(RbxRef, RbxRef)],
    database: &ReflectionDatabase<'_>,
    property_filters: &HashMap<String, NativePropertyFilter>,
) -> Result<bool> {
    let left = canonical_rbx_subtree_document(left, database, property_filters, "desired")?;
    let mut right = canonical_rbx_subtree_document(right, database, property_filters, "live")?;
    stabilize_settings_reference_ids(&mut right);
    align_settings_ids_to_reference(&left, &mut right);
    Ok(settings_documents_equivalent(&left, &right))
}

fn canonical_rbx_package_contents_equal(
    left: CanonicalRbxSubtree<'_>,
    right: CanonicalRbxSubtree<'_>,
    database: &ReflectionDatabase<'_>,
    property_filters: &HashMap<String, NativePropertyFilter>,
) -> Result<bool> {
    let mut left = canonical_rbx_subtree_document(left, database, property_filters, "desired")?;
    let mut right = canonical_rbx_subtree_document(right, database, property_filters, "live")?;
    for root in [left.instances.first_mut(), right.instances.first_mut()]
        .into_iter()
        .flatten()
    {
        root.name = "__ReniumPackageRoot".to_string();
        root.properties.clear();
        root.attributes.clear();
    }
    stabilize_settings_reference_ids(&mut left);
    stabilize_settings_reference_ids(&mut right);
    align_settings_ids_to_reference(&left, &mut right);
    Ok(settings_documents_equivalent(&left, &right))
}

fn canonical_rbx_subtree_document(
    subtree: CanonicalRbxSubtree<'_>,
    database: &ReflectionDatabase<'_>,
    property_filters: &HashMap<String, NativePropertyFilter>,
    id_prefix: &str,
) -> Result<SettingsBytecode> {
    let mut pending = vec![(subtree.root, None)];
    let mut instances = Vec::new();
    while let Some((referent, parent_index)) = pending.pop() {
        let instance = subtree
            .dom
            .get_by_ref(referent)
            .context("Package preflight subtree contains a missing instance")?;
        let mut record =
            canonical_rbx_instance_record(&subtree, referent, database, property_filters)?;
        if let Some(source) = record.source {
            record
                .properties
                .insert("Source".to_string(), Value::String(source));
        }
        let index = instances.len();
        instances.push(SettingsBytecodeInstance {
            settings_id: subtree
                .refs
                .settings_id_by_ref
                .get(&referent)
                .cloned()
                .unwrap_or_else(|| format!("debug:{id_prefix}:{index}")),
            name: instance.name.clone(),
            class_name: instance.class.to_string(),
            parent_index,
            properties: record.properties,
            attributes: record.attributes,
        });
        pending.extend(
            instance
                .children()
                .iter()
                .rev()
                .copied()
                .map(|child| (child, Some(index))),
        );
    }
    let mut document = SettingsBytecode {
        version: SETTINGS_BINARY_VERSION,
        instances,
    };
    stabilize_settings_reference_ids(&mut document);
    Ok(document)
}

// These canonicalization tests stay beside the comparison helpers they characterize.
#[allow(clippy::items_after_test_module)]
#[cfg(test)]
mod canonical_tests {
    use super::*;

    #[test]
    fn native_import_externalizes_only_the_retained_viewport_and_external_refs() {
        for move_viewport in [false, true] {
            let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
            let workspace = dom.insert(dom.root_ref(), RbxInstanceBuilder::new("Workspace"));
            let viewport = dom.insert(workspace, RbxInstanceBuilder::new("Camera"));
            let extra = dom.insert(workspace, RbxInstanceBuilder::new("Camera"));
            let pointer = dom.insert(
                workspace,
                RbxInstanceBuilder::new("ObjectValue")
                    .with_name("Same")
                    .with_property("Value", RbxVariant::Ref(viewport)),
            );
            let ordinary = dom.insert(
                workspace,
                RbxInstanceBuilder::new("ObjectValue")
                    .with_name("Same")
                    .with_property("Value", RbxVariant::Ref(extra)),
            );
            let content = dom.insert(
                workspace,
                RbxInstanceBuilder::new("MeshPart").with_property(
                    "MeshContent",
                    RbxVariant::Content(rbx_dom_weak::types::Content::from_referent(viewport)),
                ),
            );
            let outside = dom.insert(
                workspace,
                RbxInstanceBuilder::new("ObjectValue")
                    .with_name("Outside")
                    .with_property("Value", RbxVariant::Ref(workspace)),
            );
            let nil = dom.insert(
                workspace,
                RbxInstanceBuilder::new("ObjectValue")
                    .with_name("Nil")
                    .with_property("Value", RbxVariant::Ref(RbxRef::none())),
            );
            let package = dom.insert(
                workspace,
                RbxInstanceBuilder::new("Model").with_name("Package"),
            );
            let link = dom.insert(package, RbxInstanceBuilder::new("PackageLink"));
            for referent in [pointer, ordinary, content, outside, nil] {
                dom.transfer_within(referent, package);
            }
            let imported = HashSet::from([
                viewport, extra, package, link, pointer, ordinary, content, outside, nil,
            ]);
            let unresolved = HashMap::from([(ordinary, HashSet::from(["Unresolved".into()]))]);
            let path_key = |dom: &RbxWeakDom, target| {
                let (segments, ordinals) = rbx_dom_instance_path_parts(dom, target);
                instance_path_parts_key(&segments, &ordinals)
            };
            let pointer_key = path_key(&dom, pointer);
            let ordinary_key = path_key(&dom, ordinary);
            let content_key = path_key(&dom, content);
            let outside_key = path_key(&dom, outside);
            let plan = externalize_imported_references(
                &mut dom,
                &imported,
                &unresolved,
                move_viewport.then_some(viewport),
            );
            assert_eq!(
                plan.get(&pointer_key).is_some_and(|p| p.contains("Value")),
                move_viewport
            );
            assert_eq!(
                plan.get(&content_key)
                    .is_some_and(|p| p.contains("MeshContent")),
                move_viewport
            );
            assert_eq!(
                dom.get_by_ref(pointer)
                    .unwrap()
                    .properties
                    .contains_key(&"Value".into()),
                !move_viewport
            );
            assert_eq!(
                dom.get_by_ref(content)
                    .unwrap()
                    .properties
                    .contains_key(&"MeshContent".into()),
                !move_viewport
            );
            assert_eq!(
                dom.get_by_ref(ordinary)
                    .unwrap()
                    .properties
                    .get(&"Value".into()),
                Some(&RbxVariant::Ref(extra))
            );
            assert_eq!(
                dom.get_by_ref(nil).unwrap().properties.get(&"Value".into()),
                Some(&RbxVariant::Ref(RbxRef::none()))
            );
            assert!(
                plan[&ordinary_key].contains("Unresolved") && plan[&outside_key].contains("Value")
            );
            assert!(
                !dom.get_by_ref(outside)
                    .unwrap()
                    .properties
                    .contains_key(&"Value".into())
            );
        }
    }

    #[test]
    fn native_chat_import_retains_engine_containers_but_replaces_their_contents() {
        let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let root = dom.insert(dom.root_ref(), RbxInstanceBuilder::new("TextChatService"));
        let classes = [
            "ChatWindowConfiguration",
            "ChatInputBarConfiguration",
            "BubbleChatConfiguration",
            "ChannelTabsConfiguration",
        ];
        let mut children = Vec::new();
        for class in classes {
            let container = dom.insert(root, RbxInstanceBuilder::new(class));
            children.push(dom.insert(container, RbxInstanceBuilder::new("ObjectValue")));
            assert!(!editor_binary_group_includes_root(
                "TextChatService",
                &["TextChatService".into()],
                dom.get_by_ref(container).unwrap()
            ));
        }
        let ordinary = dom.insert(
            root,
            RbxInstanceBuilder::new("Folder").with_name(classes[0]),
        );
        let groups =
            pending_editor_binary_groups(&dom, &[("TextChatService".into(), root)]).unwrap();
        assert_eq!(groups.len(), 5);
        assert_eq!(groups[0].roots, [ordinary]);
        for ((group, class), child) in groups[1..].iter().zip(classes).zip(children) {
            assert_eq!(group.target_path, ["TextChatService", class]);
            assert_eq!(group.roots, [child]);
        }
    }

    fn package_dom(root_name: &str, root_archivable: bool, value: &str) -> (RbxWeakDom, RbxRef) {
        let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let outer = dom.insert(
            dom.root_ref(),
            RbxInstanceBuilder::new("Folder").with_name("Outer"),
        );
        let package = dom.insert(
            outer,
            RbxInstanceBuilder::new("Model")
                .with_name(root_name)
                .with_property("Archivable", RbxVariant::Bool(root_archivable)),
        );
        dom.insert(package, RbxInstanceBuilder::new("PackageLink"));
        let text = RbxInstanceBuilder::new("StringValue")
            .with_name("Value")
            .with_property("Value", RbxVariant::String(value.to_string()));
        let pointer = RbxInstanceBuilder::new("ObjectValue")
            .with_name("Pointer")
            .with_property("Value", RbxVariant::Ref(text.referent()));
        let mut inside = [text, pointer];
        if root_archivable {
            let noted = rbx_dom_weak::types::Attributes::new().with("Mark", 1.0);
            let root = dom.get_by_ref_mut(package).unwrap();
            root.properties.insert("Attributes".into(), noted.into());
            inside.reverse();
        }
        for instance in inside {
            dom.insert(package, instance);
        }
        (dom, package)
    }

    #[test]
    fn package_content_comparison_ignores_root_overrides_but_detects_descendant_edits() {
        let (desired, desired_root) = package_dom("Renamed", false, "same");
        let (live, live_root) = package_dom("Package", true, "same");
        let desired_refs = canonical_rbx_import_refs(&desired);
        let live_refs = canonical_rbx_import_refs(&live);
        let database = rbx_reflection_database::get().unwrap();
        let property_filters = ["Model", "StringValue", "ObjectValue"]
            .into_iter()
            .map(|class_name| {
                (
                    class_name.to_string(),
                    native_property_filter(database, class_name),
                )
            })
            .collect();
        let desired_subtree = CanonicalRbxSubtree {
            dom: &desired,
            root: desired_root,
            refs: &desired_refs,
            logical_properties: None,
            json_properties: None,
        };
        let live_subtree = CanonicalRbxSubtree {
            dom: &live,
            root: live_root,
            refs: &live_refs,
            logical_properties: None,
            json_properties: None,
        };
        assert!(
            canonical_rbx_package_contents_equal(
                desired_subtree,
                live_subtree,
                database,
                &property_filters,
            )
            .unwrap()
        );

        let (changed, changed_root) = package_dom("Package", true, "changed");
        let changed_refs = canonical_rbx_import_refs(&changed);
        assert!(
            !canonical_rbx_package_contents_equal(
                CanonicalRbxSubtree {
                    dom: &changed,
                    root: changed_root,
                    refs: &changed_refs,
                    logical_properties: None,
                    json_properties: None,
                },
                live_subtree,
                database,
                &property_filters,
            )
            .unwrap()
        );
    }

    /// Workspace with the package Kept and the folder Plain, a part in each, and
    /// an instance in one of them that names the part of the other.
    fn place_with_a_package(holder: &str, class: &str, property: &str) -> (RbxWeakDom, RbxRef) {
        let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let workspace = dom.insert(root, RbxInstanceBuilder::new("Workspace"));
        let [kept, plain] = [("Model", "Kept"), ("Folder", "Plain")].map(|(class, name)| {
            let root = dom.insert(workspace, RbxInstanceBuilder::new(class).with_name(name));
            (root, dom.insert(root, RbxInstanceBuilder::new("Part")))
        });
        dom.insert(kept.0, RbxInstanceBuilder::new("PackageLink"));
        let (holder, part) = match holder {
            "Kept" => (kept.0, plain.1),
            _ => (plain.0, kept.1),
        };
        let names = RbxInstanceBuilder::new(class).with_property(property, RbxVariant::Ref(part));
        dom.insert(holder, names);
        (dom, workspace)
    }

    #[test]
    fn a_reference_across_a_package_that_stays_is_refused_where_it_would_be_lost() {
        let weld = ("WeldConstraint", "Part0Internal");
        let value = ("ObjectValue", "Value");
        let database = rbx_reflection_database::get().unwrap();
        let services = HashSet::from(["Workspace".to_string()]);
        let pushed = |files: (&str, (&str, &str)), studio: (&str, (&str, &str)), stays: bool| {
            let [(desired, workspace), (live, _)] = [files, studio]
                .map(|(holder, (class, property))| place_with_a_package(holder, class, property));
            let roots = [("Workspace".to_string(), workspace)];
            let groups = pending_editor_binary_groups(&desired, &roots).unwrap();
            let kept = desired.get_by_ref(workspace).unwrap().children()[0];
            assert_eq!(
                package_roots_for_groups(&desired, &groups),
                HashSet::from([kept])
            );
            let retained = EditorBinaryRetainedRoot {
                path_segments: vec!["Workspace".into(), "Kept".into()],
                path_ordinals: vec![1, 1],
                class_name: "Model".into(),
                payload_index: 1,
                instance_count: 3,
                payload_omitted: true,
            };
            let plan = EditorPackageGroupPlan {
                retained_roots: Vec::from_iter(stays.then_some(retained)),
                package_roots: Vec::new(),
                mutation_package_roots: Vec::new(),
                change_generation: None,
            };
            let logical = HashMap::new();
            reject_unsafe_package_reference_crossings(
                &desired,
                &logical,
                &live,
                &groups,
                &[plan],
                &services,
                database,
            )
            .map_err(|error| error.to_string())
        };
        // What scripts can set is set again once the new instances stand.
        assert_eq!(pushed(("Plain", value), ("Kept", value), true), Ok(()));
        assert_eq!(
            pushed(("Plain", weld), ("Kept", value), true).unwrap_err(),
            "Native import cannot retarget WeldConstraint.Part0Internal into a retained package root"
        );
        assert_eq!(
            pushed(("Plain", value), ("Kept", weld), true).unwrap_err(),
            "Native import cannot retarget WeldConstraint.Part0Internal away from a replaced root"
        );
        assert_eq!(pushed(("Plain", weld), ("Kept", weld), false), Ok(()));
    }

    #[test]
    fn the_services_a_package_refers_to_are_read_with_it() {
        let services = |elsewhere: bool| {
            let (mut dom, workspace) = place_with_a_package("Kept", "ObjectValue", "Value");
            let kept = dom.get_by_ref(workspace).unwrap().children()[0];
            let root = dom.root_ref();
            let storage = dom.insert(root, RbxInstanceBuilder::new("ReplicatedStorage"));
            let refs = canonical_rbx_import_refs(&dom);
            let target = if elsewhere { RbxRef::new() } else { storage };
            let logical = [("Value".into(), RbxVariant::Ref(target))];
            let logical = HashMap::from([(kept, HashMap::from(logical))]);
            desired_package_reference_services(&dom, &HashSet::from([kept]), &logical, &refs)
        };
        let both = ["Workspace", "ReplicatedStorage"].map(str::to_string);
        assert_eq!(services(false), Some(HashSet::from(both)));
        assert_eq!(services(true), None);
    }

    #[test]
    fn package_comparison_remaps_internal_references_from_global_dom_ids() {
        let build = |leading_folders: usize| {
            let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
            for index in 0..leading_folders {
                let root = dom.root_ref();
                dom.insert(
                    root,
                    RbxInstanceBuilder::new("Folder").with_name(format!("Before{index}")),
                );
            }
            let root = dom.root_ref();
            let package = dom.insert(root, RbxInstanceBuilder::new("Model").with_name("Package"));
            let card = dom.insert(
                package,
                RbxInstanceBuilder::new("Model").with_name("CardRig"),
            );
            let primary = dom.insert(card, RbxInstanceBuilder::new("Part").with_name("RootPart"));
            dom.get_by_ref_mut(card)
                .unwrap()
                .properties
                .insert("PrimaryPart".into(), RbxVariant::Ref(primary));
            (dom, package)
        };
        let (desired, desired_root) = build(2);
        let (live, live_root) = build(5);
        let desired_refs = canonical_rbx_import_refs(&desired);
        let live_refs = canonical_rbx_import_refs(&live);
        let desired_subtree = CanonicalRbxSubtree {
            dom: &desired,
            root: desired_root,
            refs: &desired_refs,
            logical_properties: None,
            json_properties: None,
        };
        let live_subtree = CanonicalRbxSubtree {
            dom: &live,
            root: live_root,
            refs: &live_refs,
            logical_properties: None,
            json_properties: None,
        };
        let pair = canonical_rbx_subtree_pair(&desired_subtree, &live_subtree)
            .unwrap()
            .unwrap();
        let database = rbx_reflection_database::get().unwrap();
        let property_filters = ["Model", "Part"]
            .into_iter()
            .map(|class_name| {
                (
                    class_name.to_string(),
                    native_property_filter(database, class_name),
                )
            })
            .collect();
        assert!(
            canonical_rbx_subtrees_equal(
                desired_subtree,
                live_subtree,
                &pair.entries,
                database,
                &property_filters,
            )
            .unwrap()
        );
    }

    #[test]
    fn mixed_service_batches_select_only_full_native_replacements() {
        let mut changes = EditorChangeSet::default();
        for (service, mode, allow_deletes) in [
            ("Workspace", "reconcileService", true),
            ("TestService", "upsertInstances", false),
            ("TestService", "deleteInstances", false),
        ] {
            changes
                .instance_changes
                .push(crate::editor::types::EditorInstanceChange {
                    service: service.into(),
                    mode: mode.into(),
                    allow_deletes,
                    instances: Vec::new(),
                    preserve_instances: Vec::new(),
                });
        }
        assert_eq!(
            native_import_services(&changes, Some(&HashSet::new())).0,
            HashSet::from(["Workspace".to_string()])
        );
        changes.files_to_studio_filters_active = true;
        assert!(
            native_import_services(&changes, Some(&HashSet::new()))
                .0
                .is_empty()
        );
        changes.files_to_studio_filters_active = false;
        changes.instance_changes[0].allow_deletes = false;
        assert!(
            native_import_services(&changes, Some(&HashSet::new()))
                .0
                .is_empty()
        );
    }
}

fn collect_rbx_subtree_set(
    dom: &RbxWeakDom,
    roots: impl IntoIterator<Item = RbxRef>,
) -> HashSet<RbxRef> {
    let mut result = HashSet::new();
    for root in roots {
        let mut subtree = Vec::new();
        collect_rbx_subtree_preorder(dom, root, &mut subtree);
        result.extend(subtree);
    }
    result
}

fn package_reference_is_writable(
    database: &ReflectionDatabase<'_>,
    class_name: &str,
    property_name: &str,
) -> bool {
    rbx_property_descriptor(database, class_name, property_name).is_some_and(|descriptor| {
        matches!(
            descriptor.scriptability,
            RbxScriptability::ReadWrite | RbxScriptability::Custom
        )
    })
}

fn reject_unsafe_package_reference_crossings(
    desired_dom: &RbxWeakDom,
    desired_logical_properties_by_ref: &HashMap<RbxRef, HashMap<rbx_dom_weak::Ustr, RbxVariant>>,
    live_dom: &RbxWeakDom,
    groups: &[PendingEditorBinaryGroup],
    plans: &[EditorPackageGroupPlan],
    captured_services: &HashSet<String>,
    database: &ReflectionDatabase<'_>,
) -> Result<()> {
    if plans.iter().all(|plan| plan.retained_roots.is_empty()) {
        return Ok(());
    }
    let mut desired_retained_roots = Vec::new();
    let mut desired_swapped_roots = Vec::new();
    let mut live_retained_roots = Vec::new();
    let mut live_swapped_roots = Vec::new();
    for (group, plan) in groups.iter().zip(plans) {
        let retained_indexes = plan
            .retained_roots
            .iter()
            .map(|root| root.payload_index)
            .collect::<HashSet<_>>();
        for (index, root) in group.roots.iter().copied().enumerate() {
            if retained_indexes.contains(&(index + 1)) {
                desired_retained_roots.push(root);
            } else {
                desired_swapped_roots.push(root);
            }
        }
        for descriptor in &plan.retained_roots {
            live_retained_roots.push(rbx_dom_instance_by_path_unique(
                live_dom,
                &descriptor.path_segments,
                &descriptor.path_ordinals,
            )?);
        }
        let retained_live = live_retained_roots.iter().copied().collect::<HashSet<_>>();
        let live_target = match rbx_dom_instance_by_path_unique(
            live_dom,
            &group.target_path,
            &vec![1; group.target_path.len()],
        ) {
            Ok(target) => target,
            Err(_) if !captured_services.contains(&group.service) => continue,
            Err(error) => return Err(error),
        };
        let target = live_dom
            .get_by_ref(live_target)
            .context("Studio native import target is missing")?;
        for root in target.children().iter().copied() {
            let Some(instance) = live_dom.get_by_ref(root) else {
                continue;
            };
            if editor_binary_group_includes_root(&group.service, &group.target_path, instance)
                && !retained_live.contains(&root)
            {
                live_swapped_roots.push(root);
            }
        }
    }
    let desired_retained = collect_rbx_subtree_set(desired_dom, desired_retained_roots);
    let desired_swapped = collect_rbx_subtree_set(desired_dom, desired_swapped_roots);
    let live_swapped = collect_rbx_subtree_set(live_dom, live_swapped_roots);
    for source in desired_swapped {
        let Some(instance) = desired_dom.get_by_ref(source) else {
            continue;
        };
        let properties = instance.properties.iter().chain(
            desired_logical_properties_by_ref
                .get(&source)
                .into_iter()
                .flat_map(|properties| properties.iter()),
        );
        for (name, value) in properties {
            let Some(target) = rbx_variant_referent(value) else {
                continue;
            };
            if !target.is_none()
                && desired_retained.contains(&target)
                && !package_reference_is_writable(database, instance.class.as_str(), name.as_str())
            {
                bail!(
                    "Native import cannot retarget {}.{} into a retained package root",
                    instance.class,
                    name
                );
            }
        }
    }
    for source in live_dom.descendants() {
        let source_ref = source.referent();
        if live_swapped.contains(&source_ref) {
            continue;
        }
        for (name, value) in &source.properties {
            let Some(target) = rbx_variant_referent(value) else {
                continue;
            };
            if !target.is_none()
                && live_swapped.contains(&target)
                && !package_reference_is_writable(database, source.class.as_str(), name.as_str())
            {
                bail!(
                    "Native import cannot retarget {}.{} away from a replaced root",
                    source.class,
                    name
                );
            }
        }
    }
    Ok(())
}

fn editor_binary_group_includes_root(
    service: &str,
    target_path: &[String],
    instance: &rbx_dom_weak::Instance,
) -> bool {
    if target_path.len() != 1 {
        return true;
    }
    !is_engine_managed_container(service, instance.class.as_str())
}

fn package_preflight_overlay_property_requests(
    desired_dom: &RbxWeakDom,
    live_dom: &RbxWeakDom,
    package_pairs: &[CanonicalRbxSubtreePair],
    logical_properties_by_ref: &HashMap<RbxRef, HashMap<rbx_dom_weak::Ustr, RbxVariant>>,
    desired_refs: Option<&BytecodeModelImportRefs>,
    database: &ReflectionDatabase<'_>,
    property_filters: &HashMap<String, NativePropertyFilter>,
) -> Result<HashMap<String, HashSet<String>>> {
    package_pairs
        .par_iter()
        .map(|pair| {
            let desired_refs = desired_refs.context("Desired package paths were not prepared")?;
            pair.entries
                .par_iter()
                .try_fold(
                    HashMap::new,
                    |mut requested: HashMap<String, HashSet<String>>,
                     (desired_referent, live_referent)| {
                        let instance = desired_dom
                            .get_by_ref(*desired_referent)
                            .context("Package preflight project instance is missing")?;
                        let live_instance = live_dom
                            .get_by_ref(*live_referent)
                            .context("Package preflight Studio instance is missing")?;
                        let class_name = instance.class.to_string();
                        let filter = property_filters
                            .get(instance.class.as_str())
                            .context("Package preflight property filter is missing")?;
                        let logical = logical_properties_by_ref.get(desired_referent);
                        let represented = instance
                            .properties
                            .keys()
                            .map(|name| {
                                filter
                                    .renamed
                                    .get(name.as_str())
                                    .map_or(name.as_str(), String::as_str)
                                    .to_string()
                            })
                            .collect::<HashSet<_>>();
                        let live_represented = live_instance
                            .properties
                            .keys()
                            .map(|name| {
                                filter
                                    .renamed
                                    .get(name.as_str())
                                    .map_or(name.as_str(), String::as_str)
                            })
                            .collect::<HashSet<_>>();
                        for (name, value) in &instance.properties {
                            if matches!(value, RbxVariant::UniqueId(_)) {
                                continue;
                            }
                            let output_name = filter
                                .renamed
                                .get(name.as_str())
                                .map_or(name.as_str(), String::as_str);
                            if live_represented.contains(output_name) {
                                continue;
                            }
                            let (properties, _, _) = rbx_properties_to_settings_records(
                                instance.class.as_str(),
                                std::iter::once((name, value)),
                                database,
                                desired_refs,
                                RbxSettingsConversionOptions {
                                    elide_defaults: true,
                                    defaults_already_elided: false,
                                    native_properties_pre_filtered: true,
                                    native_filter: Some(filter),
                                },
                            );
                            requested
                                .entry(class_name.clone())
                                .or_default()
                                .extend(properties.into_iter().map(|(name, _)| name));
                        }
                        if let Some(logical) = logical {
                            for (name, value) in logical {
                                if !matches!(value, RbxVariant::UniqueId(_))
                                    && !represented.contains(name.as_str())
                                {
                                    requested
                                        .entry(class_name.clone())
                                        .or_default()
                                        .insert(name.as_str().to_string());
                                }
                            }
                        }
                        Ok(requested)
                    },
                )
                .try_reduce(HashMap::new, |mut requested, next| {
                    for (class_name, names) in next {
                        requested.entry(class_name).or_default().extend(names);
                    }
                    Ok(requested)
                })
        })
        .try_reduce(HashMap::new, |mut requested, next| {
            for (class_name, names) in next {
                requested.entry(class_name).or_default().extend(names);
            }
            Ok(requested)
        })
}

fn package_preflight_overlay_schema(
    requested: HashMap<String, HashSet<String>>,
    available: &PropertySchemaMap,
) -> Result<PropertySchemaMap> {
    let mut schema = PropertySchemaMap::new();
    let mut unavailable = Vec::new();
    for (class_name, names) in requested {
        let mut found = HashSet::new();
        if let Some(entries) = available.get(&class_name) {
            for entry in entries {
                if names.contains(&entry.name) {
                    found.insert(entry.name.clone());
                    schema
                        .entry(class_name.clone())
                        .or_default()
                        .push(entry.clone());
                }
            }
        }
        unavailable.extend(
            names
                .difference(&found)
                .map(|name| format!("{class_name}.{name}")),
        );
    }
    if verbose_timing_logs() && !unavailable.is_empty() {
        unavailable.sort();
        unavailable.truncate(12);
        eprintln!(
            "[renium] package preflight will replace roots with unreadable properties: {}",
            unavailable.join(", ")
        );
    }
    Ok(schema)
}

fn fetch_package_preflight_overlay_properties(
    bridge: &BridgeServer,
    export: &EditorBinaryExport,
    live_dom: &RbxWeakDom,
    schema: &PropertySchemaMap,
    package_services: &HashSet<String>,
) -> Result<HashMap<RbxRef, Map<String, Value>>> {
    if schema.is_empty() {
        return Ok(HashMap::new());
    }
    let export_id = export
        .export_id
        .as_deref()
        .context("Package preflight export id is missing")?;
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let filters = schema
        .keys()
        .map(|class_name| {
            (
                class_name.clone(),
                native_property_filter(database, class_name),
            )
        })
        .collect::<HashMap<_, _>>();
    let names = overlay_property_names_value(schema, &filters);
    let mut properties_by_ref = HashMap::new();
    for group in &export.groups {
        if !package_services.contains(&group.service)
            || !group
                .class_names
                .iter()
                .any(|class_name| schema.contains_key(class_name))
        {
            continue;
        }
        let marker =
            rbx_dom_instance_by_path_unique(live_dom, std::slice::from_ref(&group.service), &[1])?;
        let mut preorder = Vec::new();
        collect_rbx_subtree_preorder(live_dom, marker, &mut preorder);
        if preorder.len() != group.instance_count {
            bail!(
                "Studio package preflight index for {} contains {} instances; expected {}",
                group.service,
                preorder.len(),
                group.instance_count
            );
        }
        let overlay = fetch_native_overlay(
            bridge,
            NativeOverlayRequest {
                service: &group.service,
                instance_count: group.instance_count,
                overlay_id: export_id,
                overlay_variant: "package-preflight-defaults",
                include_debug_ids: false,
                overlay_names: &names,
                overlay_schema: schema,
                enum_value_names_by_type: &export.enum_value_names_by_type,
                class_names: &group.class_names,
            },
            None,
        )?;
        for item in overlay.items {
            if item.properties.is_empty() {
                continue;
            }
            let referent = item
                .instance_index
                .checked_sub(1)
                .and_then(|index| preorder.get(index))
                .copied()
                .context("Studio package preflight overlay index is invalid")?;
            properties_by_ref
                .entry(referent)
                .or_insert_with(Map::new)
                .extend(item.properties);
        }
    }
    Ok(properties_by_ref)
}

/// The new instances a push puts below one instance Studio holds.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct NewRoots {
    service: String,
    /// Where the instance above them is, and its settings id.
    path_segments: Vec<String>,
    path_ordinals: Vec<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings_id: Option<String>,
    /// Their names with their settings ids, so Studio can recognise a renamed
    /// root that still exists under its old name.
    roots: BTreeMap<String, Vec<String>>,
    /// How many instances of a root's name stand there already. The new ones
    /// come behind them.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    behind: BTreeMap<String, usize>,
}

impl NewRoots {
    fn holds(&self, name: &str, ordinal: usize) -> bool {
        self.roots.contains_key(name) && ordinal > self.behind.get(name).map_or(0, |before| *before)
    }

    fn is_service(&self) -> bool {
        self.path_segments.len() == 1
    }
}

struct EditorServiceChangeGenerations {
    generations: HashMap<String, u64>,
    has_package_links: Option<HashMap<String, bool>>,
    absent_roots: Vec<NewRoots>,
}

/// What a push asks of the packages around the roots it adds, with the answer
/// that came beside the one for the roots.
pub(crate) struct AskedBeside {
    pub(crate) targets: Vec<Value>,
    pub(crate) answer: Value,
}

const ROOTS_QUESTION: &str = "getEditorServiceChangeGenerations";

/// So many ids of new roots go in one request; Studio goes on between two.
const ROOT_IDS_ASKED: usize = 10_000;

/// `roots` in parts for a request each, with the number of the one each is of.
fn asked_in_parts(roots: &[NewRoots]) -> Vec<Vec<(usize, NewRoots)>> {
    let mut parts = vec![Vec::<(usize, NewRoots)>::new()];
    let mut room = ROOT_IDS_ASKED;
    for (number, above) in roots.iter().enumerate() {
        for (name, ids) in &above.roots {
            let mut ids = &ids[..];
            while !ids.is_empty() {
                if room == 0 {
                    parts.push(Vec::new());
                    room = ROOT_IDS_ASKED;
                }
                let (now, later) = ids.split_at(ids.len().min(room));
                let part = parts.last_mut().expect("there is a part");
                if part.last().is_none_or(|(last, _)| *last != number) {
                    let asked = NewRoots {
                        service: above.service.clone(),
                        path_segments: above.path_segments.clone(),
                        path_ordinals: above.path_ordinals.clone(),
                        settings_id: above.settings_id.clone(),
                        roots: BTreeMap::new(),
                        behind: BTreeMap::new(),
                    };
                    part.push((number, asked));
                }
                let (_, asked) = part.last_mut().expect("it was added");
                asked.roots.insert(name.clone(), now.to_vec());
                let behind = above.behind.get(name);
                (asked.behind).extend(behind.map(|before| (name.clone(), *before)));
                room -= now.len();
                ids = later;
            }
        }
    }
    parts
}

fn editor_service_change_generations(
    bridge: &BridgeServer,
    services: &[String],
    roots: &[NewRoots],
    beside: Option<&mut AskedBeside>,
) -> Result<EditorServiceChangeGenerations> {
    let started = Instant::now();
    let mut absent_roots = roots.to_vec();
    let mut result = Value::Null;
    let parts = asked_in_parts(roots);
    let mut beside = beside.filter(|_| parts.len() == 1);
    for part in parts {
        let (numbers, asked): (Vec<_>, Vec<_>) = part.into_iter().unzip();
        let answer = if result.is_null() {
            let mut steps = vec![(ROOTS_QUESTION, roots_question(services, &asked, true))];
            steps.extend(beside.as_ref().map(|beside| {
                let targets = json!({ "targets": beside.targets });
                (crate::editor::sync::PACKAGES_QUESTION, targets)
            }));
            let mut answers = bridge.call_in_turn(steps)?.into_iter();
            let answer = answers.next().unwrap_or_default();
            if let Some((beside, packages)) = beside.take().zip(answers.next()) {
                beside.answer = packages;
            }
            answer
        } else {
            let services = asked.iter().map(|above| above.service.clone());
            let services = Vec::from_iter(services.collect::<HashSet<_>>());
            let question = roots_question(&services, &asked, !bridge.takes_many_at_once());
            bridge.call(ROOTS_QUESTION, question)?
        };
        let absent = absent_names(&answer, &asked)?;
        for ((number, above), absent) in numbers.into_iter().zip(&asked).zip(absent) {
            for held in (above.roots.keys()).filter(|name| !absent.contains(name.as_str())) {
                absent_roots[number].roots.remove(held);
            }
        }
        if result.is_null() {
            result = answer;
        }
    }
    absent_roots.retain(|above| !above.roots.is_empty());
    log_timing("package preflight generation read", started);
    let values = result
        .get("generations")
        .and_then(Value::as_object)
        .context("Studio returned invalid service change generations")?;
    let generations = services
        .iter()
        .map(|service| {
            let generation = values
                .get(service)
                .and_then(Value::as_u64)
                .with_context(|| format!("Studio omitted the {service} change generation"))?;
            Ok((service.clone(), generation))
        })
        .collect::<Result<HashMap<_, _>>>()?;
    let has_package_links = result
        .get("hasPackageLinks")
        .and_then(Value::as_object)
        .map(|package_values| {
            services
                .iter()
                .map(|service| {
                    let has_package_link = package_values
                        .get(service)
                        .and_then(Value::as_bool)
                        .with_context(|| format!("Studio omitted the {service} package state"))?;
                    Ok((service.clone(), has_package_link))
                })
                .collect::<Result<HashMap<_, _>>>()
        })
        .transpose()?;
    Ok(EditorServiceChangeGenerations {
        generations,
        has_package_links,
        absent_roots,
    })
}

/// `for_older` plugins it also has the names and ids by service, which they
/// read instead.
fn roots_question(services: &[String], asked: &[NewRoots], for_older: bool) -> Value {
    let mut request = json!({ "services": services, "roots": asked });
    let below_services = || asked.iter().filter(|above| above.is_service());
    if for_older {
        let names = |above: &NewRoots| above.roots.keys().cloned().collect::<Value>();
        request["rootNames"] = (below_services())
            .map(|above| (above.service.clone(), names(above)))
            .collect();
        request["rootIds"] = (below_services())
            .map(|above| (above.service.clone(), json!(above.roots)))
            .collect();
    }
    request
}

/// For each of the `asked`, the names of the new roots that Studio's
/// `response` says it does not have. The plugin of an older Renium answers by
/// service, for the roots right below one alone.
fn absent_names<'a>(response: &'a Value, asked: &[NewRoots]) -> Result<Vec<HashSet<&'a str>>> {
    let reported = &response["absentRoots"];
    let by_service = reported.as_array().is_none_or(Vec::is_empty);
    let absent = asked.iter().enumerate().map(|(index, above)| {
        if by_service && !above.is_service() {
            return Ok(HashSet::new());
        }
        let names = match by_service {
            true => reported.get(&above.service),
            false => reported.get(index),
        };
        let names = (names.context("Studio omitted native root existence")?)
            .as_array()
            .context("Studio returned invalid native root names")?;
        let names = names.iter().map(|name| {
            (name.as_str())
                .filter(|name| above.roots.contains_key(*name))
                .context("Studio returned an unrequested native root name")
        });
        names.collect()
    });
    absent.collect()
}

struct EditorPackagePreflightLive<'a> {
    dom: Option<RbxWeakDom>,
    generations: HashMap<String, u64>,
    captured_services: HashSet<String>,
    export: Option<EditorBinaryExport>,
    finish_guard: Option<EditorBinaryExportFinishGuard<'a>>,
    absent_roots: Vec<NewRoots>,
}

#[derive(Default)]
struct PackagePreflightAttempt {
    number: u8,
    first: Option<EditorServiceChangeGenerations>,
}

fn capture_editor_package_preflight_live<'a>(
    bridge: &'a BridgeServer,
    service_names: &[String],
    required_reference_services: Option<&HashSet<String>>,
    force_full_snapshot: bool,
    asked: &[NewRoots],
    attempt: PackagePreflightAttempt,
) -> Result<EditorPackagePreflightLive<'a>> {
    let first = match attempt.first {
        Some(first) => first,
        None => editor_service_change_generations(bridge, service_names, asked, None)?,
    };
    // New roots replace nothing, so the packages beside them stay as they are.
    let retains = |(service, has_link): (&String, &bool)| {
        *has_link && !asked.iter().any(|group| group.service == *service)
    };
    if (first.has_package_links.as_ref()).is_some_and(|states| !states.iter().any(retains)) {
        return Ok(EditorPackagePreflightLive {
            dom: None,
            generations: first.generations,
            captured_services: HashSet::new(),
            export: None,
            finish_guard: None,
            absent_roots: first.absent_roots,
        });
    }
    let service_filter = (!force_full_snapshot)
        .then_some(first.has_package_links.as_ref())
        .flatten()
        .map(|states| {
            // None exports the whole place, not just the requested services.
            service_names
                .iter()
                .filter(|service| {
                    states.get_key_value(*service).is_some_and(retains)
                        || required_reference_services
                            .is_some_and(|required| required.contains(*service))
                })
                .cloned()
                .collect::<Vec<_>>()
        });
    let started = Instant::now();
    let export = begin_editor_binary_export(bridge, service_filter.as_deref())?;
    let mut finish_guard = EditorBinaryExportFinishGuard {
        bridge,
        export_id: export.export_id.clone(),
        #[cfg(not(target_os = "macos"))]
        attribute_guard: None,
    };
    let captured_services = export
        .groups
        .iter()
        .map(|group| group.service.clone())
        .collect::<HashSet<_>>();
    anyhow::ensure!(
        captured_services.len() == export.groups.len()
            && service_filter
                .as_ref()
                .is_none_or(|services| { captured_services == services.iter().cloned().collect() }),
        "Studio package preflight returned different services than requested; retry with a compatible plugin"
    );
    let bytes = receive_editor_binary_export_bytes(
        bridge,
        export
            .export_id
            .as_deref()
            .context("Package preflight export id is missing")?,
        None,
        None,
    )?;
    let mut dom = rbx_binary::from_reader(std::io::Cursor::new(bytes))
        .context("Studio returned an invalid package snapshot")?;
    // Package preflight receives the same identity carriers as ordinary export.
    // Decode that layout once, retaining authored roots even if they resemble carriers.
    let roots = serialized_service_roots(&mut dom, &export.groups)?;
    for (group, (marker_ref, child_refs)) in export.groups.iter().zip(roots) {
        let marker = dom
            .get_by_ref_mut(marker_ref)
            .context("Studio package snapshot lost a service marker")?;
        marker.class = group.service.as_str().into();
        marker.name.clone_from(&group.service);
        dom.transfer_all_within(&child_refs, marker_ref);
    }
    let mismatch = export.groups.iter().find_map(|group| {
        let marker =
            rbx_dom_instance_by_path_unique(&dom, std::slice::from_ref(&group.service), &[1])
                .ok()?;
        let mut preorder = Vec::new();
        collect_rbx_subtree_preorder(&dom, marker, &mut preorder);
        (preorder.len() != group.instance_count).then(|| {
            format!(
                "Studio package preflight index for {} contains {} instances; expected {}",
                group.service,
                preorder.len(),
                group.instance_count
            )
        })
    });
    if let Some(message) = mismatch {
        finish_guard.finish()?;
        if attempt.number < 2 {
            return capture_editor_package_preflight_live(
                bridge,
                service_names,
                required_reference_services,
                force_full_snapshot,
                asked,
                PackagePreflightAttempt {
                    number: attempt.number + 1,
                    first: None,
                },
            );
        }
        bail!(message);
    }
    log_timing("package preflight plugin snapshot", started);
    Ok(EditorPackagePreflightLive {
        dom: Some(dom),
        generations: first.generations,
        captured_services,
        export: Some(export),
        finish_guard: Some(finish_guard),
        absent_roots: first.absent_roots,
    })
}

fn matching_editor_package_roots(
    desired_dom: &RbxWeakDom,
    live_dom: &RbxWeakDom,
    groups: &[PendingEditorBinaryGroup],
    desired_package_roots: &HashSet<RbxRef>,
    live_package_roots: &HashSet<RbxRef>,
) -> Result<Vec<(RbxRef, RbxRef)>> {
    let mut pairs = Vec::new();
    for group in groups {
        for desired_root in &group.roots {
            if !desired_package_roots.contains(desired_root) {
                continue;
            }
            let (path_segments, path_ordinals) =
                rbx_dom_instance_path_parts(desired_dom, *desired_root);
            let Ok(live_root) =
                rbx_dom_instance_by_path_unique(live_dom, &path_segments, &path_ordinals)
            else {
                continue;
            };
            if !live_package_roots.contains(&live_root) {
                continue;
            }
            let desired_instance = desired_dom
                .get_by_ref(*desired_root)
                .context("Package-bearing project root is missing")?;
            let live_instance = live_dom
                .get_by_ref(live_root)
                .context("Package-bearing Studio root is missing")?;
            if desired_instance.class == live_instance.class {
                pairs.push((*desired_root, live_root));
            }
        }
    }
    Ok(pairs)
}

fn plan_editor_package_root_retention(
    bridge: &BridgeServer,
    desired_dom: &RbxWeakDom,
    groups: &[PendingEditorBinaryGroup],
    desired_package_roots: &HashSet<RbxRef>,
    logical_properties_by_ref: &HashMap<RbxRef, HashMap<rbx_dom_weak::Ustr, RbxVariant>>,
    live: EditorPackagePreflightLive<'_>,
    prepared_desired_refs: Option<BytecodeModelImportRefs>,
) -> Result<Vec<EditorPackageGroupPlan>> {
    let total_started = Instant::now();
    let EditorPackagePreflightLive {
        dom: live_dom,
        generations: live_generations,
        captured_services,
        export: live_export,
        mut finish_guard,
        ..
    } = live;
    let Some(live_dom) = live_dom else {
        return groups
            .iter()
            .map(|group| {
                let change_generation = live_generations
                    .get(&group.service)
                    .copied()
                    .with_context(|| {
                        format!(
                            "Studio cannot guard native import target {} against concurrent edits",
                            group.target_path.join(".")
                        )
                    })?;
                Ok(EditorPackageGroupPlan {
                    retained_roots: Vec::new(),
                    package_roots: Vec::new(),
                    mutation_package_roots: Vec::new(),
                    change_generation: Some(change_generation),
                })
            })
            .collect();
    };
    let database = rbx_reflection_database::get().context("Failed to load Roblox reflection DB")?;
    let mut live_root_candidates = Vec::new();
    for group in groups {
        let Ok(live_target) = rbx_dom_instance_by_path_unique(
            &live_dom,
            &group.target_path,
            &vec![1; group.target_path.len()],
        ) else {
            continue;
        };
        let target = live_dom
            .get_by_ref(live_target)
            .context("Studio native import target is missing")?;
        live_root_candidates.extend(target.children().iter().copied().filter(|root| {
            live_dom.get_by_ref(*root).is_some_and(|instance| {
                editor_binary_group_includes_root(&group.service, &group.target_path, instance)
            })
        }));
    }
    let live_package_roots = live_root_candidates
        .into_par_iter()
        .filter(|root| rbx_subtree_contains_class(&live_dom, *root, "PackageLink"))
        .collect::<HashSet<_>>();
    let package_pairs = matching_editor_package_roots(
        desired_dom,
        &live_dom,
        groups,
        desired_package_roots,
        &live_package_roots,
    )?;
    let mut actual_package_pairs_by_group = vec![Vec::new(); groups.len()];
    for (group_index, group) in groups.iter().enumerate() {
        for desired_root in actual_package_roots(desired_dom, &group.roots) {
            let (path_segments, path_ordinals) =
                rbx_dom_instance_path_parts(desired_dom, desired_root);
            let live_root = rbx_dom_instance_by_path_unique(
                &live_dom,
                &path_segments,
                &path_ordinals,
            )
            .with_context(|| {
                format!(
                    "Project package root {} has no matching package in Studio; ordinary push cannot create or replace package relationships",
                    path_segments.join(".")
                )
            })?;
            let desired_instance = desired_dom
                .get_by_ref(desired_root)
                .context("Project package root is missing")?;
            let live_instance = live_dom
                .get_by_ref(live_root)
                .context("Studio package root is missing")?;
            if desired_instance.class != live_instance.class
                || !has_direct_package_link(&live_dom, live_root)
            {
                bail!(
                    "Project package root {} has no matching package in Studio; ordinary push cannot create or replace package relationships",
                    path_segments.join(".")
                );
            }
            actual_package_pairs_by_group[group_index].push((desired_root, live_root));
        }
    }
    let actual_package_pairs = actual_package_pairs_by_group
        .iter()
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    let (desired_refs, live_refs) = if package_pairs.is_empty() && actual_package_pairs.is_empty() {
        (None, None)
    } else {
        let started = Instant::now();
        let desired_refs =
            prepared_desired_refs.unwrap_or_else(|| rbx_dom_path_import_refs(desired_dom, false));
        let live_refs = canonical_rbx_import_refs(&live_dom);
        log_timing("package preflight canonical paths", started);
        (Some(desired_refs), Some(live_refs))
    };
    let package_pairs_by_root = package_pairs.iter().copied().collect::<HashMap<_, _>>();
    let started = Instant::now();
    let canonical_package_pairs = package_pairs
        .par_iter()
        .map(|(desired_root, live_root)| {
            canonical_rbx_subtree_pair(
                &CanonicalRbxSubtree {
                    dom: desired_dom,
                    root: *desired_root,
                    refs: desired_refs
                        .as_ref()
                        .context("Desired package paths were not prepared")?,
                    logical_properties: None,
                    json_properties: None,
                },
                &CanonicalRbxSubtree {
                    dom: &live_dom,
                    root: *live_root,
                    refs: live_refs
                        .as_ref()
                        .context("Live package paths were not prepared")?,
                    logical_properties: None,
                    json_properties: None,
                },
            )
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let canonical_actual_package_pairs = actual_package_pairs
        .par_iter()
        .map(|(desired_root, live_root)| {
            canonical_rbx_subtree_pair(
                &CanonicalRbxSubtree {
                    dom: desired_dom,
                    root: *desired_root,
                    refs: desired_refs
                        .as_ref()
                        .context("Desired package paths were not prepared")?,
                    logical_properties: None,
                    json_properties: None,
                },
                &CanonicalRbxSubtree {
                    dom: &live_dom,
                    root: *live_root,
                    refs: live_refs
                        .as_ref()
                        .context("Live package paths were not prepared")?,
                    logical_properties: None,
                    json_properties: None,
                },
            )
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    log_timing("package preflight native package comparison", started);
    let canonical_package_pairs_by_root = canonical_package_pairs
        .iter()
        .map(|pair| (pair.desired_root, pair))
        .collect::<HashMap<_, _>>();
    let canonical_actual_package_pairs_by_root = canonical_actual_package_pairs
        .iter()
        .map(|pair| (pair.desired_root, pair))
        .collect::<HashMap<_, _>>();
    let mut package_property_filters = HashMap::new();
    if !canonical_package_pairs.is_empty() || !canonical_actual_package_pairs.is_empty() {
        for class_name in live_export
            .as_ref()
            .context("Package preflight export was not prepared")?
            .groups
            .iter()
            .flat_map(|group| &group.class_names)
        {
            package_property_filters
                .entry(class_name.clone())
                .or_insert_with(|| native_property_filter(database, class_name));
        }
    }
    let started = Instant::now();
    let mut comparison_pairs = canonical_package_pairs.clone();
    comparison_pairs.extend(canonical_actual_package_pairs.iter().cloned());
    let overlay_requests = package_preflight_overlay_property_requests(
        desired_dom,
        &live_dom,
        &comparison_pairs,
        logical_properties_by_ref,
        desired_refs.as_ref(),
        database,
        &package_property_filters,
    )?;
    log_timing("package preflight overlay property requests", started);
    let empty_schema = PropertySchemaMap::new();
    let started = Instant::now();
    let overlay_schema = package_preflight_overlay_schema(
        overlay_requests,
        live_export
            .as_ref()
            .map_or(&empty_schema, |export| &export.property_schema_by_class),
    )?;
    if verbose_timing_logs() {
        let mut properties = overlay_schema
            .iter()
            .flat_map(|(class_name, entries)| {
                entries
                    .iter()
                    .map(move |entry| format!("{class_name}.{}", entry.name))
            })
            .collect::<Vec<_>>();
        properties.sort();
        eprintln!(
            "[renium] package preflight overlay properties: {}",
            properties.join(",")
        );
    }
    log_timing("package preflight overlay schema", started);
    let started = Instant::now();
    let package_services = groups
        .iter()
        .enumerate()
        .filter(|(index, group)| {
            group
                .roots
                .iter()
                .any(|root| canonical_package_pairs_by_root.contains_key(root))
                || !actual_package_pairs_by_group[*index].is_empty()
        })
        .map(|(_, group)| group.service.clone())
        .collect::<HashSet<_>>();
    let live_properties_by_ref = if overlay_schema.is_empty() {
        HashMap::new()
    } else {
        fetch_package_preflight_overlay_properties(
            bridge,
            live_export
                .as_ref()
                .context("Package preflight export was not prepared")?,
            &live_dom,
            &overlay_schema,
            &package_services,
        )?
    };
    log_timing("package preflight overlay fetch", started);
    if let Some(guard) = finish_guard.as_mut() {
        guard.finish()?;
    }
    let services = live_generations.keys().cloned().collect::<Vec<_>>();
    let generations = editor_service_change_generations(bridge, &services, &[], None)?.generations;
    if generations != live_generations {
        bail!("Studio changed while Renium captured the package snapshot; retry the sync");
    }
    let started = Instant::now();
    let mut plans = Vec::with_capacity(groups.len());
    for (group_index, group) in groups.iter().enumerate() {
        let live_target = match rbx_dom_instance_by_path_unique(
            &live_dom,
            &group.target_path,
            &vec![1; group.target_path.len()],
        ) {
            Ok(target) => target,
            Err(_) if !captured_services.contains(&group.service) => {
                let change_generation = live_generations
                    .get(&group.service)
                    .copied()
                    .with_context(|| {
                        format!(
                            "Studio cannot guard native import target {} against concurrent edits",
                            group.target_path.join(".")
                        )
                    })?;
                plans.push(EditorPackageGroupPlan {
                    retained_roots: Vec::new(),
                    package_roots: Vec::new(),
                    mutation_package_roots: Vec::new(),
                    change_generation: Some(change_generation),
                });
                continue;
            }
            Err(_) => {
                bail!(
                    "Studio is missing the native import target {}",
                    group.target_path.join(".")
                )
            }
        };
        let live_target_instance = live_dom
            .get_by_ref(live_target)
            .context("Studio native import target is missing")?;
        let mut package_roots = Vec::new();
        for live_root in live_target_instance.children().iter().copied() {
            let Some(instance) = live_dom.get_by_ref(live_root) else {
                continue;
            };
            if !editor_binary_group_includes_root(&group.service, &group.target_path, instance)
                || !live_package_roots.contains(&live_root)
            {
                continue;
            }
            let (path_segments, path_ordinals) = rbx_dom_instance_path_parts(&live_dom, live_root);
            package_roots.push(EditorBinaryPackageRoot {
                path_segments,
                path_ordinals,
                class_name: instance.class.to_string(),
            });
        }
        let mut mutation_package_roots = Vec::new();
        for (desired_root, live_root) in &actual_package_pairs_by_group[group_index] {
            let unchanged = if canonical_actual_package_pairs_by_root.contains_key(desired_root) {
                canonical_rbx_package_contents_equal(
                    CanonicalRbxSubtree {
                        dom: desired_dom,
                        root: *desired_root,
                        refs: desired_refs
                            .as_ref()
                            .context("Desired package paths were not prepared")?,
                        logical_properties: Some(logical_properties_by_ref),
                        json_properties: None,
                    },
                    CanonicalRbxSubtree {
                        dom: &live_dom,
                        root: *live_root,
                        refs: live_refs
                            .as_ref()
                            .context("Live package paths were not prepared")?,
                        logical_properties: None,
                        json_properties: Some(&live_properties_by_ref),
                    },
                    database,
                    &package_property_filters,
                )?
            } else {
                false
            };
            if unchanged {
                continue;
            }
            let instance = live_dom
                .get_by_ref(*live_root)
                .context("Studio package root is missing")?;
            let (path_segments, path_ordinals) = rbx_dom_instance_path_parts(&live_dom, *live_root);
            mutation_package_roots.push(EditorBinaryPackageRoot {
                path_segments,
                path_ordinals,
                class_name: instance.class.to_string(),
            });
        }
        mutation_package_roots.sort_by(|left, right| {
            left.path_segments
                .cmp(&right.path_segments)
                .then_with(|| left.path_ordinals.cmp(&right.path_ordinals))
        });
        let mut retained_roots = Vec::new();
        let retained_root = |desired_root: RbxRef,
                             live_root: RbxRef,
                             payload_index: usize,
                             payload_omitted: bool|
         -> Result<EditorBinaryRetainedRoot> {
            let desired_instance = desired_dom
                .get_by_ref(desired_root)
                .context("Package-bearing project root is missing")?;
            let (path_segments, _) = rbx_dom_instance_path_parts(desired_dom, desired_root);
            let desired_matches = group
                .roots
                .iter()
                .filter_map(|referent| desired_dom.get_by_ref(*referent))
                .filter(|instance| {
                    instance.name == desired_instance.name
                        && instance.class == desired_instance.class
                })
                .count();
            let live_matches = live_target_instance
                .children()
                .iter()
                .filter_map(|referent| live_dom.get_by_ref(*referent))
                .filter(|instance| {
                    editor_binary_group_includes_root(&group.service, &group.target_path, instance)
                        && instance.name == desired_instance.name
                        && instance.class == desired_instance.class
                })
                .count();
            if desired_matches != 1 || live_matches != 1 {
                bail!(
                    "Package root {} cannot be matched uniquely between the project and Studio",
                    path_segments.join(".")
                );
            }
            let mut subtree = Vec::new();
            collect_rbx_subtree_preorder(desired_dom, desired_root, &mut subtree);
            let (live_path_segments, live_path_ordinals) =
                rbx_dom_instance_path_parts(&live_dom, live_root);
            Ok(EditorBinaryRetainedRoot {
                path_segments: live_path_segments,
                path_ordinals: live_path_ordinals,
                class_name: desired_instance.class.to_string(),
                payload_index: payload_index + 1,
                instance_count: subtree.len(),
                payload_omitted,
            })
        };
        for (payload_index, desired_root) in group.roots.iter().copied().enumerate() {
            let (path_segments, path_ordinals) =
                rbx_dom_instance_path_parts(desired_dom, desired_root);
            let desired_has_package = desired_package_roots.contains(&desired_root);
            let live_root =
                rbx_dom_instance_by_path_unique(&live_dom, &path_segments, &path_ordinals).ok();
            let live_has_package = live_root.is_some_and(|root| live_package_roots.contains(&root));
            if !desired_has_package && !live_has_package {
                continue;
            }
            if live_has_package && !desired_has_package {
                let live_root = live_root.context("Studio package root is missing")?;
                let desired_instance = desired_dom
                    .get_by_ref(desired_root)
                    .context("Project package root is missing")?;
                let live_instance = live_dom
                    .get_by_ref(live_root)
                    .context("Studio package root is missing")?;
                if desired_instance.class == live_instance.class {
                    retained_roots.push(retained_root(
                        desired_root,
                        live_root,
                        payload_index,
                        false,
                    )?);
                }
                continue;
            }
            if desired_has_package && !live_has_package {
                bail!(
                    "Project package root {} has no matching package in Studio; ordinary push cannot create or replace package relationships",
                    path_segments.join(".")
                );
            }
            if desired_has_package && live_has_package {
                let live_root = package_pairs_by_root
                    .get(&desired_root)
                    .copied()
                    .with_context(|| {
                        format!(
                            "Package root {} cannot be preserved safely",
                            path_segments.join(".")
                        )
                    })?;
                let unchanged =
                    if let Some(pair) = canonical_package_pairs_by_root.get(&desired_root) {
                        canonical_rbx_subtrees_equal(
                            CanonicalRbxSubtree {
                                dom: desired_dom,
                                root: desired_root,
                                refs: desired_refs
                                    .as_ref()
                                    .context("Desired package paths were not prepared")?,
                                logical_properties: Some(logical_properties_by_ref),
                                json_properties: None,
                            },
                            CanonicalRbxSubtree {
                                dom: &live_dom,
                                root: live_root,
                                refs: live_refs
                                    .as_ref()
                                    .context("Live package paths were not prepared")?,
                                logical_properties: None,
                                json_properties: Some(&live_properties_by_ref),
                            },
                            &pair.entries,
                            database,
                            &package_property_filters,
                        )?
                    } else {
                        false
                    };
                retained_roots.push(retained_root(
                    desired_root,
                    live_root,
                    payload_index,
                    unchanged,
                )?);
            }
        }
        let change_generation = Some(live_generations.get(&group.service).copied().with_context(
            || {
                format!(
                    "Studio cannot guard native import target {} against concurrent edits",
                    group.target_path.join(".")
                )
            },
        )?);
        plans.push(EditorPackageGroupPlan {
            retained_roots,
            package_roots,
            mutation_package_roots,
            change_generation,
        });
    }
    log_timing("package preflight package comparison", started);
    let started = Instant::now();
    reject_unsafe_package_reference_crossings(
        desired_dom,
        logical_properties_by_ref,
        &live_dom,
        groups,
        &plans,
        &captured_services,
        database,
    )?;
    log_timing("package preflight reference validation", started);
    log_timing("package preflight total", total_started);
    Ok(plans)
}

/// The places of the instances of a push that Studio does not have.
pub(crate) type MissingPlaces = HashSet<(Vec<String>, Vec<usize>)>;

/// The services a push imports whole, and the new roots it adds to others.
fn native_import_services(
    changes: &EditorChangeSet,
    missing: Option<&MissingPlaces>,
) -> (HashSet<String>, Vec<NewRoots>) {
    let additive = |services: &_| additive_native_roots(changes, services, missing);
    if changes.files_to_studio_filters_active
        || changes.instance_changes.is_empty()
        || changes
            .instance_changes
            .iter()
            .any(|change| !change.preserve_instances.is_empty())
    {
        let services = HashSet::new();
        let roots = additive(&services);
        return (services, roots);
    }
    let mut services: HashSet<String> = changes
        .instance_changes
        .iter()
        .filter(|change| change.mode == "reconcileService" && change.allow_deletes)
        .map(|change| change.service.clone())
        .collect();
    // Instance.new plus plugin setters cannot initialize saved, read-only
    // fields (notably WeldConstraint.CFrame0). Use the binary reader for those
    // additions instead of discovering lost data only after publication.
    let roots = additive(&services);
    let Ok(database) = rbx_reflection_database::get() else {
        return (services, roots);
    };
    let whole = services.len();
    let is_added = places_within(&roots);
    for change in &changes.instance_changes {
        if change.mode != "upsertInstances" {
            continue;
        }
        let Some(document) = changes.native_property_documents.get(&change.service) else {
            continue;
        };
        let additions = change
            .instances
            .iter()
            .filter(|instance| {
                !instance.anchor_only
                    && instance.previous_path_segments.is_empty()
                    && instance.previous_class_name.is_none()
            })
            .filter(|instance| !is_added(&instance.path_segments, &instance.path_ordinals))
            .map(|instance| instance.settings_id.as_str())
            .collect::<HashSet<_>>();
        if document.instances.iter().any(|instance| additions.contains(instance.settings_id.as_str())
            && instance.properties.keys().any(|name| {
                if crate::editor::native_roots::is_property(&instance.class_name, name) { return false; }
                let Some(property) = rbx_property_descriptor(database, &instance.class_name, name) else { return false; };
                !matches!(property.data_type, rbx_reflection::DataType::Value(rbx_dom_weak::types::VariantType::UniqueId))
                    && matches!(property.scriptability, RbxScriptability::Read | RbxScriptability::None)
                    && matches!(&property.kind, rbx_reflection::PropertyKind::Canonical { serialization }
                        if !matches!(serialization, rbx_reflection::PropertySerialization::DoesNotSerialize))
            })) {
            services.insert(change.service.clone());
        }
    }
    drop(is_added);
    let roots = if services.len() == whole {
        roots
    } else {
        additive(&services)
    };
    (services, roots)
}

pub(crate) struct BinaryImportSelection {
    services: HashSet<String>,
    additive_roots: Vec<NewRoots>,
    pub(crate) fallback_reason: Option<ServiceReaderFallback>,
    first_generation: Option<EditorServiceChangeGenerations>,
    beside: Option<AskedBeside>,
}

impl BinaryImportSelection {
    /// Whether the import adds instances to `service` and leaves its others.
    pub(crate) fn adds_to(&self, service: &str) -> bool {
        (self.additive_roots.iter()).any(|above| above.service == service)
    }

    /// Whether a place is in a root that Studio does not have yet.
    pub(crate) fn makes(&self) -> impl Fn(&[String], &[usize]) -> bool + '_ {
        places_within(&self.additive_roots)
    }

    /// The instances below a service that the import adds to, for a look at
    /// the packages around them.
    pub(crate) fn holders(&self) -> Vec<Value> {
        holders_of(&self.additive_roots)
    }

    /// What Studio said of these beside the roots.
    pub(crate) fn take_beside(&mut self) -> Option<AskedBeside> {
        self.beside.take()
    }
}

fn holders_of(roots: &[NewRoots]) -> Vec<Value> {
    (roots.iter().filter(|above| !above.is_service()))
        .map(|above| {
            json!({
                "service": above.service,
                "pathSegments": above.path_segments,
                "pathOrdinals": above.path_ordinals,
                "settingsId": above.settings_id,
                "includeSelf": true,
            })
        })
        .collect()
}

/// Whether a place is in one of `roots`.
fn places_within(roots: &[NewRoots]) -> impl Fn(&[String], &[usize]) -> bool + '_ {
    let above = (roots.iter())
        .map(|above| {
            let place = (&above.path_segments[..], &above.path_ordinals[..]);
            (place, above)
        })
        .collect::<HashMap<_, _>>();
    move |segments, ordinals| {
        (1..segments.len().min(ordinals.len())).any(|depth| {
            (above.get(&(&segments[..depth], &ordinals[..depth])))
                .is_some_and(|above| above.holds(&segments[depth], ordinals[depth]))
        })
    }
}

/// Leaves of the `roots` those Studio does not have, and their services.
fn read_additive_generation(
    bridge: &BridgeServer,
    services: &mut HashSet<String>,
    roots: &mut Vec<NewRoots>,
    beside: Option<&mut AskedBeside>,
) -> Result<EditorServiceChangeGenerations> {
    let mut first = editor_service_change_generations(
        bridge,
        &services.iter().cloned().collect::<Vec<_>>(),
        roots,
        beside,
    )
    .map_err(|error| {
        crate::app::output::log_global(
            2,
            format_args!(
                "[renium] Cannot check additive root existence; retry the sync: {error:#}"
            ),
        );
        error.context("Cannot check additive root existence; retry the sync")
    })?;
    roots.clone_from(&first.absent_roots);
    services.retain(|service| roots.iter().any(|above| above.service == *service));
    first
        .generations
        .retain(|service, _| services.contains(service));
    if let Some(packages) = &mut first.has_package_links {
        packages.retain(|service, _| services.contains(service));
    }
    Ok(first)
}

/// A shown review can invalidate the reused existence/fence reply. Reader
/// discovery and whole-service plans have no such reply to repeat.
pub(crate) fn refresh_import_after_review(
    selection: &mut Option<BinaryImportSelection>,
    bridge: &BridgeServer,
) -> Result<()> {
    if let Some(plan) = selection.as_mut()
        && plan.first_generation.is_some()
    {
        plan.first_generation = Some(read_additive_generation(
            bridge,
            &mut plan.services,
            &mut plan.additive_roots,
            None,
        )?);
        if plan.services.is_empty() {
            *selection = None;
        }
    }
    Ok(())
}

fn reader_fallback(
    windows: bool,
    disabled: bool,
    probe: impl FnOnce() -> Result<()>,
) -> Option<ServiceReaderFallback> {
    #[cfg(test)]
    if READER_AVAILABLE.get() {
        return None;
    }
    if !windows {
        return Some(ServiceReaderFallback::Platform);
    }
    if disabled {
        return Some(ServiceReaderFallback::Disabled);
    }
    probe()
        .err()
        .map(|error| ServiceReaderFallback::DiscoveryFailed(format!("{error:#}")))
}

#[cfg(test)]
thread_local! {
    pub(crate) static READER_AVAILABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static SELECTION_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static READER_PREFLIGHTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn service_reader_disabled(args: &PushEditorChangesArgs) -> bool {
    args.disable_service_reader
        || std::env::var_os("RENIUM_NATIVE_SERVICE_IMPORT").is_some_and(|value| value == "0")
}

pub(crate) fn select_editor_binary_import(
    args: &PushEditorChangesArgs,
    changes: &EditorChangeSet,
    missing: Option<&MissingPlaces>,
    bridge: &BridgeServer,
) -> Result<Option<BinaryImportSelection>> {
    #[cfg(test)]
    SELECTION_CALLS.set(SELECTION_CALLS.get() + 1);
    let (mut services, mut additive_roots) = native_import_services(changes, missing);
    let only_additive = services.is_empty();
    if !only_additive {
        additive_roots.retain(NewRoots::is_service);
    }
    services.extend(additive_roots.iter().map(|above| above.service.clone()));
    if services.is_empty() {
        return Ok(None);
    }
    // A root upsert is also used for edits to an existing instance. Its live
    // existence decides whether there is any binary import work at all.
    let mut beside = None;
    let first_generation = if only_additive {
        // As if Studio lacks them all; where it does not, the push asks again.
        if missing.is_none() {
            let holders = holders_of(&additive_roots);
            let makes = places_within(&additive_roots);
            beside = crate::editor::sync::asked_beside_roots(args, changes, holders, makes);
        }
        let first =
            read_additive_generation(bridge, &mut services, &mut additive_roots, beside.as_mut())?;
        if services.is_empty() {
            crate::app::output::log_global(
                5,
                format_args!(
                    "[renium] no additive root is confirmed absent; using ordinary upserts without a place build"
                ),
            );
            return Ok(None);
        }
        Some(first)
    } else {
        None
    };
    let disabled = service_reader_disabled(args);
    let nested = !additive_roots.iter().all(NewRoots::is_service);
    let nested = nested.then_some(ServiceReaderFallback::NestedRoots);
    let reader = || {
        reader_fallback(cfg!(not(target_os = "macos")), disabled, || {
            #[cfg(test)]
            READER_PREFLIGHTS.set(READER_PREFLIGHTS.get() + 1);
            #[cfg(not(target_os = "macos"))]
            {
                let started = Instant::now();
                let result = crate::editor::review::studio_pid_for_bridge(bridge)
                    .and_then(crate::studio::native::serializer::prepare_service_reader);
                log_timing("native service reader preflight", started);
                result
            }
            #[cfg(target_os = "macos")]
            {
                let _ = bridge;
                unreachable!("platform handled before probe")
            }
        })
    };
    let fallback_reason = nested.or_else(reader);
    if let Some(reason) = &fallback_reason {
        crate::app::output::log_global(
            5,
            format_args!(
                "[renium] using binary import transport: {}",
                reason.reason()
            ),
        );
    }
    Ok(Some(BinaryImportSelection {
        services,
        additive_roots,
        fallback_reason,
        first_generation,
        beside,
    }))
}

/// Transfers the prepared inputs after the caller has collected any fields it
/// needs outside the binary import. Other Arc owners remain valid, but keep
/// their documents alive; a unique owner is consumed during service conversion.
pub(crate) fn build_editor_binary_import_with_documents(
    args: &PushEditorChangesArgs,
    changes: &EditorChangeSet,
    bridge: &BridgeServer,
    selection: BinaryImportSelection,
    document_overrides: HashMap<String, RbxPlaceDocument<'_>>,
) -> Result<Option<EditorBinaryImport>> {
    let written_services = changes
        .settings_writes
        .iter()
        .filter_map(|write| {
            crate::editor::paths::service_from_changed_path(
                &args.project.project_root.join(&args.project.src_root),
                &write.path,
            )
        })
        .collect::<HashSet<_>>();
    let replaced = (changes.native_property_documents.iter()).filter(|(service, document)| {
        !selection.adds_to(service) && holds_unread_instances(document)
    });
    let added_to = changes.partly_read.iter().filter(|(service, document)| {
        let created = changes.created.ids.get(*service);
        selection.adds_to(service)
            && created.is_some_and(|created| unread_ids(document).any(|id| created.contains(id)))
    });
    let unread_rows = replaced
        .chain(added_to)
        .filter(|(service, _)| !written_services.contains(*service))
        .map(|(service, document)| {
            (
                service.clone(),
                crate::rbx::import_rows::UnreadRows::new(document),
            )
        })
        .collect::<HashMap<_, _>>();
    let mut properties =
        crate::rbx::model::PlaceImportProperties::retaining(unread_rows.keys().cloned().collect());
    properties.unread_rows = unread_rows;
    properties.virtual_files = changes.virtual_files.clone();
    build_editor_binary_import_for_services(args, selection, document_overrides, properties, bridge)
}

/// The topmost instances a push creates, each group below an instance Studio
/// has: of those it names, the ones that are `missing` there, or before that
/// is known all. Same-named siblings share one root name: the live preflight later
/// proves that Studio has no more of that name than the ones they come behind,
/// so every sibling is a fresh insertion.
/// A root that takes in an instance Studio holds elsewhere is none: the import
/// would insert a second one. Neither is one below an instance that takes the
/// place of another: it would go with that one, or below one that moves away.
fn additive_native_roots(
    changes: &EditorChangeSet,
    replaced: &HashSet<String>,
    missing: Option<&MissingPlaces>,
) -> Vec<NewRoots> {
    if changes.files_to_studio_filters_active {
        return Vec::new();
    }
    fn place(row: &EditorInstanceDescriptor, depth: usize) -> (&[String], &[usize]) {
        let ordinals = row.path_ordinals.get(..depth).unwrap_or_default();
        (&row.path_segments[..depth], ordinals)
    }
    let is_missing = |(segments, ordinals): &(&[String], &[usize])| {
        missing.is_none_or(|missing| missing.contains(&(segments.to_vec(), ordinals.to_vec())))
    };
    let upserts = (changes.instance_changes.iter())
        .filter(|change| change.mode == "upsertInstances" && !replaced.contains(&change.service))
        .filter(|change| !changes.partly_sent.contains(&change.service))
        .collect::<Vec<_>>();
    let created = (upserts.iter())
        .flat_map(|change| change.instances.iter().map(move |row| (change, row)))
        .filter(|(change, row)| {
            let depth = row.path_segments.len();
            depth > 1
                && row.previous_path_segments.is_empty()
                && row.previous_class_name.is_none()
                && !row.anchor_only
                && (depth > 2 || !is_engine_managed_container(&change.service, &row.class_name))
        })
        .map(|(_, row)| place(row, row.path_segments.len()))
        .filter(is_missing)
        .collect::<HashSet<_>>();
    let deleted = (changes.instance_changes.iter())
        .filter(|change| change.mode == "deleteInstances")
        .flat_map(|change| change.instances.iter().map(|row| &*row.path_segments))
        .collect::<HashSet<_>>();
    let left = (upserts.iter())
        .flat_map(|change| &change.instances)
        .map(|row| {
            let was = (&*row.previous_path_segments, &*row.previous_path_ordinals);
            (was, place(row, row.path_segments.len()))
        })
        .filter(|(was, now)| !was.0.is_empty() && was != now)
        .map(|(was, _)| was)
        .collect::<HashSet<_>>();
    let mut above = BTreeMap::<_, NewRoots>::new();
    let mut roots = HashSet::new();
    let mut rejected = HashSet::new();
    for change in upserts {
        for row in &change.instances {
            let depth = row.path_segments.len();
            let top = (2..depth)
                .rev()
                .map(|depth| place(row, depth))
                .take_while(|place| created.contains(place))
                .last();
            let at = place(row, depth);
            let is_created = created.contains(&at);
            let goes = || {
                (2..depth).any(|depth| {
                    let above = place(row, depth);
                    deleted.contains(above.0) || left.contains(&above)
                })
            };
            match top {
                None if is_created && goes() => {}
                None if is_created && roots.insert(at) => {
                    let parent = place(row, depth - 1);
                    let group = above.entry(parent).or_insert_with(|| NewRoots {
                        service: change.service.clone(),
                        path_segments: parent.0.to_vec(),
                        path_ordinals: parent.1.to_vec(),
                        settings_id: row.parent_settings_id.clone(),
                        roots: BTreeMap::new(),
                        behind: BTreeMap::new(),
                    });
                    let name = &row.path_segments[depth - 1];
                    let before = (row.path_ordinals.get(depth - 1)).map_or(0, |place| place - 1);
                    (group.behind.entry(name.clone()))
                        .and_modify(|held| *held = before.min(*held))
                        .or_insert(before);
                    (group.roots.entry(name.clone()).or_default()).push(row.settings_id.clone());
                }
                Some(top) if !is_created && !row.anchor_only && row.class_name != "PackageLink" => {
                    rejected.insert(top);
                }
                _ => {}
            }
        }
    }
    for (segments, ordinals) in rejected {
        if let Some((name, parent)) = segments.split_last()
            && let ordinals = ordinals.split_last().map_or(ordinals, |(_, above)| above)
            && let Some(group) = above.get_mut(&(parent, ordinals))
        {
            group.roots.remove(name);
        }
    }
    above.retain(|_, group| {
        (group.behind).retain(|name, before| *before > 0 && group.roots.contains_key(name));
        !group.roots.is_empty()
    });
    above.into_values().collect()
}

#[cfg(test)]
mod additive_import_tests {
    use super::*;

    use crate::editor::types::EditorInstanceChange;

    /// The place above and the name of each new root, where Studio lacks every
    /// instance of the push but those at `held`.
    fn roots_of(changes: &EditorChangeSet, held: &[&[&str]]) -> Vec<String> {
        let rows = (changes.instance_changes.iter()).flat_map(|change| &change.instances);
        let missing = rows
            .filter(|row| !held.iter().any(|place| *place == row.path_segments))
            .map(|row| (row.path_segments.clone(), row.path_ordinals.clone()))
            .collect();
        (additive_native_roots(changes, &HashSet::new(), Some(&missing)).iter())
            .flat_map(|above| {
                let place = above.path_segments.join(".");
                let roots = above.roots.iter();
                roots.map(move |(name, ids)| format!("{place}: {name} {}", ids.len()))
            })
            .collect()
    }

    #[test]
    fn additive_import_selects_new_ordinary_roots() {
        let root = EditorInstanceDescriptor {
            path_segments: vec!["TestService".into(), "NewCar".into()],
            path_ordinals: vec![1, 1],
            class_name: "Model".into(),
            ..Default::default()
        };
        let mut changes = EditorChangeSet {
            instance_changes: vec![EditorInstanceChange {
                service: "TestService".into(),
                mode: "upsertInstances".into(),
                allow_deletes: false,
                instances: vec![root.clone()],
                preserve_instances: Vec::new(),
            }],
            ..Default::default()
        };
        assert_eq!(roots_of(&changes, &[]), ["TestService: NewCar 1"]);
        assert!(roots_of(&changes, &[&["TestService", "NewCar"]]).is_empty());
        for invalid in [
            EditorInstanceDescriptor {
                previous_path_segments: root.path_segments.clone(),
                ..root.clone()
            },
            EditorInstanceDescriptor {
                previous_class_name: Some("Folder".into()),
                ..root.clone()
            },
            EditorInstanceDescriptor {
                anchor_only: true,
                ..root.clone()
            },
        ] {
            changes.instance_changes[0].instances = vec![invalid];
            assert!(roots_of(&changes, &[]).is_empty());
        }
        let below = |names: &[&str]| EditorInstanceDescriptor {
            path_segments: names.iter().map(ToString::to_string).collect(),
            path_ordinals: vec![1; names.len()],
            ..root.clone()
        };
        let nested = [
            below(&["TestService", "Shelf", "Box", "Lid", "Knob"]),
            below(&["TestService", "Shelf", "Box", "Lid"]),
            below(&["TestService", "Shelf", "Box"]),
            below(&["TestService", "Shelf"]),
            below(&["TestService", "Table", "Leg"]),
        ];
        changes.instance_changes[0].instances = nested.to_vec();
        assert_eq!(
            roots_of(&changes, &[&["TestService", "Shelf"]]),
            ["TestService.Shelf: Box 1", "TestService.Table: Leg 1"]
        );
        assert_eq!(
            roots_of(&changes, &[&["TestService", "Shelf", "Box", "Lid"]]),
            [
                "TestService.Shelf.Box.Lid: Knob 1",
                "TestService.Table: Leg 1"
            ],
            "a root that holds an instance Studio has is none"
        );
        let mut beside = changes.instance_changes[0].clone();
        beside.instances = vec![
            below(&["TestService", "Table"]),
            below(&["TestService", "Table", "Top"]),
        ];
        (changes.instance_changes[0].instances).push(below(&["TestService", "Table"]));
        changes.instance_changes.push(beside);
        assert_eq!(
            roots_of(&changes, &[&["TestService", "Shelf"]]),
            ["TestService: Table 1", "TestService.Shelf: Box 1"],
            "a new root is one, however many changes bring what is below it"
        );
        changes.instance_changes.truncate(1);
        let second = EditorInstanceDescriptor {
            path_ordinals: vec![1, 2],
            ambiguous_siblings: true,
            ..root.clone()
        };
        changes.instance_changes[0].instances = vec![
            EditorInstanceDescriptor {
                ambiguous_siblings: true,
                ..root.clone()
            },
            second.clone(),
        ];
        assert_eq!(roots_of(&changes, &[]), ["TestService: NewCar 2"]);
        changes.instance_changes[0].instances = vec![
            EditorInstanceDescriptor {
                anchor_only: true,
                ambiguous_siblings: true,
                ..root.clone()
            },
            second,
        ];
        assert_eq!(roots_of(&changes, &[]), ["TestService: NewCar 1"]);
        let additive = additive_native_roots(&changes, &HashSet::new(), None);
        let is_added = places_within(&additive);
        let below = ["TestService", "NewCar", "Door"].map(str::to_owned);
        assert!(is_added(&below, &[1, 2, 1]) && !is_added(&below, &[1, 1, 1]));
        assert_eq!(additive[0].behind, [("NewCar".into(), 1)].into());
        let moved_in = EditorInstanceDescriptor {
            path_segments: vec!["TestService".into(), "NewCar".into(), "Engine".into()],
            path_ordinals: vec![1, 1, 1],
            previous_path_segments: vec!["TestService".into(), "Engine".into()],
            ..root.clone()
        };
        changes.instance_changes[0].instances = vec![root.clone(), moved_in];
        assert!(roots_of(&changes, &[]).is_empty());
        let engine = EditorInstanceDescriptor {
            path_segments: vec!["TestService".into(), "NewCar".into(), "Engine".into()],
            path_ordinals: vec![1, 1, 1],
            ..root.clone()
        };
        changes.instance_changes[0].instances = vec![root.clone(), engine];
        let held: &[&[&str]] = &[&["TestService", "NewCar"]];
        assert_eq!(roots_of(&changes, held), ["TestService.NewCar: Engine 1"]);
        let mut deletes = changes.instance_changes[0].clone();
        (deletes.mode, deletes.instances) = ("deleteInstances".into(), vec![root.clone()]);
        changes.instance_changes.push(deletes);
        assert!(roots_of(&changes, held).is_empty(), "what held it goes");
        changes.instance_changes.pop();
        let renamed = EditorInstanceDescriptor {
            path_segments: vec!["TestService".into(), "OldCar".into()],
            previous_path_segments: root.path_segments.clone(),
            previous_path_ordinals: root.path_ordinals.clone(),
            ..root.clone()
        };
        changes.instance_changes[0].instances.push(renamed);
        assert!(roots_of(&changes, held).is_empty(), "what held it moves");
        changes.instance_changes[0].instances = vec![root.clone()];
        let replaced = HashSet::from(["TestService".into()]);
        let missing = HashSet::from([(root.path_segments, root.path_ordinals)]);
        assert!(additive_native_roots(&changes, &replaced, Some(&missing)).is_empty());
        changes.partly_sent = replaced;
        assert!(roots_of(&changes, &[]).is_empty());
        changes.partly_sent.clear();
        changes.files_to_studio_filters_active = true;
        assert!(roots_of(&changes, &[]).is_empty());
    }
}

/// The rows of a store an import of new roots needs, parents first.
struct AdditiveRows {
    selected: Vec<usize>,
    /// Those that only say where the roots go: what is above them, and the
    /// namesakes before that and before them, which give each its place.
    anchors: HashSet<usize>,
}

fn additive_subtree(
    document: &SettingsBytecode,
    service: &str,
    above: &[&NewRoots],
) -> Option<AdditiveRows> {
    let rows = &document.instances;
    let service = editor_service_root_index(document, service)?;
    let children = settings_children_by_parent(document);
    let wanted = (above.iter())
        .flat_map(|group| &group.roots)
        .flat_map(|(name, ids)| ids.iter().map(move |id| (id, name)))
        .collect::<HashMap<_, _>>();
    let roots = (rows.iter().enumerate())
        .filter(|(_, row)| wanted.get(&row.settings_id) == Some(&&row.name))
        .map(|(index, _)| index)
        .collect::<HashSet<_>>();
    if roots.len() != wanted.len() {
        return None;
    }
    let mut anchors = HashSet::from([service]);
    let holders = roots.iter().filter_map(|root| rows[*root].parent_index);
    for holder in holders.collect::<HashSet<_>>() {
        let mut behind = HashSet::new();
        for &row in children[holder].iter().rev() {
            if roots.contains(&row) {
                behind.insert(&rows[row].name);
            } else if behind.contains(&rows[row].name) {
                anchors.insert(row);
            }
        }
    }
    for &root in &roots {
        let mut at = rows[root].parent_index;
        while let Some(index) = at
            && anchors.insert(index)
        {
            at = rows[index].parent_index;
            let siblings = at.and_then(|parent| children.get(parent)).into_iter();
            let before = siblings.flatten().take_while(|&&sibling| sibling != index);
            anchors.extend(before.filter(|sibling| {
                rows[**sibling].name == rows[index].name && !roots.contains(sibling)
            }));
        }
    }
    let mut selected = Vec::new();
    let mut pending = vec![service];
    while let Some(index) = pending.pop() {
        if roots.contains(&index) {
            collect_settings_subtree_preorder(&children, index, &mut selected);
            continue;
        }
        selected.push(index);
        let kept = |index: &&usize| anchors.contains(index) || roots.contains(index);
        pending.extend(children[index].iter().rev().filter(kept));
    }
    Some(AdditiveRows { selected, anchors })
}

/// Whether the added rows can be imported without the rest of their store: a
/// reference that leads out of them is applied once they are there.
fn additive_references_stand_alone(
    document: &SettingsBytecode,
    service: &str,
    rows: &AdditiveRows,
) -> Result<bool> {
    use crate::rbx::encode::{
        model_references_are_told_by_selection, model_references_stay_in_selection,
    };
    use crate::rbx::model::BytecodeModelExportRefs;
    let root = rows.selected[0];
    let imported = (rows.selected.iter().copied())
        .filter(|index| !rows.anchors.contains(index))
        .collect::<HashSet<_>>();
    type Told = fn(&Value, &BytecodeModelExportRefs) -> Result<bool>;
    let all = |told: Told, refs: &BytecodeModelExportRefs| -> Result<bool> {
        for &index in &imported {
            let row = &document.instances[index];
            for value in row
                .properties
                .iter()
                .filter(|(name, _)| {
                    !crate::rbx::encode::model_property_value_is_skipped(&row.class_name, name)
                })
                .map(|(_, value)| value)
                .chain(row.attributes.values())
            {
                if !told(value, refs).with_context(|| {
                    format!(
                        "Cannot resolve an additive reference in {service}.{}",
                        row.name
                    )
                })? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    };
    let mut refs = BytecodeModelExportRefs {
        service: Some(service),
        ..Default::default()
    };
    // Most additions contain no references.
    if all(model_references_stay_in_selection, &refs)? {
        return Ok(true);
    }
    refs.by_settings_id = (imported.iter())
        .map(|index| (&*document.instances[*index].settings_id, RbxRef::none()))
        .collect();
    // The full index takes ids that are not the added rows' own and the
    // collisions of legacy separators.
    let needs_index = |(index, row): (usize, &SettingsBytecodeInstance)| {
        row.name.contains(['\0', '\u{1}'])
            || refs.by_settings_id.contains_key(&*row.settings_id) && !imported.contains(&index)
    };
    if document.instances.iter().enumerate().any(needs_index) {
        return Ok(false);
    }
    let outside = RbxRef::new();
    let target = |index: &usize| match imported.contains(index) {
        true => RbxRef::none(),
        false => outside,
    };
    refs.by_index = (rows.selected.iter())
        .map(|index| (*index, target(index)))
        .collect();
    let mut paths = crate::rbx::place_paths::PlaceReferencePaths::default();
    paths.add_service(document, root, &rows.selected, &refs.by_index);
    refs.global_paths = Some(std::sync::Arc::new(paths));
    all(model_references_are_told_by_selection, &refs)
}

fn independent_additive_document(
    document: &SettingsBytecode,
    service: &str,
    AdditiveRows { selected, anchors }: &AdditiveRows,
    service_dir: &std::path::Path,
) -> RbxPlaceDocument<'static> {
    // File stems belong to the full sibling list, even when only one root is imported.
    let source_paths = crate::editor::paths::selected_editor_source_paths(
        document,
        service,
        service_dir,
        selected,
    );
    let remap = selected
        .iter()
        .enumerate()
        .map(|(next, &old)| (old, next))
        .collect::<HashMap<_, _>>();
    RbxPlaceDocument::Selected {
        source_paths,
        document: SettingsBytecode {
            version: document.version,
            instances: selected
                .iter()
                .map(|&index| {
                    let mut row = document.instances[index].clone();
                    row.parent_index = row.parent_index.map(|parent| remap[&parent]);
                    if anchors.contains(&index) {
                        row.properties.clear();
                        row.attributes.clear();
                    } else {
                        for record in [&mut row.properties, &mut row.attributes] {
                            crate::settings::bytecode::visit_reference_objects_mut(
                                record,
                                |object| {
                                    if let Some(index) = object.get("instanceIndex").and_then(
                                        crate::settings::bytecode::settings_reference_index,
                                    ) {
                                        // One that leads out is the index of none here.
                                        let next =
                                            remap.get(&index).copied().unwrap_or(selected.len());
                                        object.insert("instanceIndex".into(), json!(next + 1));
                                    }
                                },
                            );
                        }
                    }
                    row
                })
                .collect(),
        },
    }
}

#[cfg(test)]
type AdditiveReadCounts = HashMap<std::path::PathBuf, (usize, usize, bool)>;
#[cfg(test)]
static ADDITIVE_STORE_READS: std::sync::LazyLock<std::sync::Mutex<AdditiveReadCounts>> =
    std::sync::LazyLock::new(Default::default);

fn additive_document_from_file(
    path: std::path::PathBuf,
    service: &str,
    roots: &[&NewRoots],
    service_dir: &std::path::Path,
) -> Result<RbxPlaceDocument<'static>> {
    crate::settings::bytecode::property_edit::read_row_chunks_with(
        &path,
        |mut document, mut columns, bytes| {
            #[cfg(test)]
            {
                ADDITIVE_STORE_READS
                    .lock()
                    .unwrap()
                    .entry(path.clone())
                    .or_default()
                    .0 += 1;
            }
            let selected = additive_subtree(&document, service, roots);
            let mut wanted = vec![false; document.instances.len()];
            let independent = if let Some(selected) = &selected {
                for &index in &selected.selected {
                    wanted[index] = !selected.anchors.contains(&index);
                }
                columns.materialize_references(&mut document, &wanted)?;
                // Invalid selectors are application errors, not a concurrent
                // file rewrite. Return them outside the decoder's retry.
                match additive_references_stand_alone(&document, service, selected) {
                    Ok(independent) => independent,
                    Err(error) => return Ok(Err(error)),
                }
            } else {
                false
            };
            if !independent {
                crate::app::output::log_global(
                    5,
                    format_args!(
                        "[renium] additive {service} has references that only it tells; streaming the complete store"
                    ),
                );
                drop(columns);
            } else {
                columns.materialize_selected(&mut document, &wanted)?;
            }
            #[cfg(test)]
            {
                let mut counts = ADDITIVE_STORE_READS.lock().unwrap();
                let counts = counts.get_mut(&path).unwrap();
                counts.1 += wanted
                    .iter()
                    .filter(|&&wanted| wanted && independent)
                    .count();
                counts.2 = !independent;
            }
            Ok(Ok(if independent {
                independent_additive_document(
                    &document,
                    service,
                    selected.as_ref().unwrap(),
                    service_dir,
                )
            } else {
                drop(document);
                RbxPlaceDocument::from_file_bytes(path.clone(), bytes.to_vec())?
            }))
        },
    )?
}

fn clear_import_engine_identities(dom: &mut RbxWeakDom) {
    let mut pending = vec![dom.root_ref()];
    while let Some(referent) = pending.pop() {
        let instance = dom.get_by_ref_mut(referent).unwrap();
        pending.extend_from_slice(instance.children());
        // Saved identities are reconciliation evidence, not assignments for new
        // objects. The destination can still own them (including detached undo
        // roots). Let Studio allocate identities for both native import paths.
        instance
            .properties
            .retain(|_, value| !matches!(value, RbxVariant::UniqueId(_)));
    }
}

#[test]
fn import_allocates_new_engine_identities_without_losing_saved_content() {
    let mut dom = RbxWeakDom::new(RbxInstanceBuilder::new("DataModel"));
    let service = dom.insert(dom.root_ref(), RbxInstanceBuilder::new("ServerStorage"));
    let identity = rbx_dom_weak::types::UniqueId::new(9, 8, 7);
    let root = dom.insert(
        service,
        RbxInstanceBuilder::new("Model")
            .with_name("RetainedElsewhere")
            .with_property("UniqueId", identity),
    );
    let part = dom.insert(
        root,
        RbxInstanceBuilder::new("Part")
            .with_property("UniqueId", identity)
            .with_property("HistoryId", identity)
            .with_property("Transparency", 0.375f32),
    );
    dom.get_by_ref_mut(root)
        .unwrap()
        .properties
        .insert("PrimaryPart".into(), RbxVariant::Ref(part));
    clear_import_engine_identities(&mut dom);
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &dom, &[service]).unwrap();
    let decoded = rbx_binary::from_reader(bytes.as_slice()).unwrap();
    for instance in decoded.descendants() {
        assert!(
            !instance
                .properties
                .values()
                .any(|value| matches!(value, RbxVariant::UniqueId(id) if *id == identity))
        );
    }
    let model = decoded
        .descendants()
        .find(|node| node.class.as_str() == "Model")
        .unwrap();
    let target = decoded
        .descendants()
        .find(|node| node.class.as_str() == "Part")
        .unwrap();
    assert_eq!(model.name, "RetainedElsewhere");
    assert_eq!(
        model.properties[&"PrimaryPart".into()],
        RbxVariant::Ref(target.referent())
    );
    assert_eq!(
        target.properties[&"Transparency".into()],
        RbxVariant::Float32(0.375)
    );
}

/// The groups of an import: the services it replaces and, of the `asked` new
/// roots, the `absent` ones.
fn prepare_import_groups(
    build: &mut crate::rbx::model::RbxPlaceBuild,
    asked: &[NewRoots],
    absent: &[NewRoots],
) -> Result<Vec<PendingEditorBinaryGroup>> {
    // Preserve the viewport's logical reference when serialization omits it.
    for (service, root) in &build.service_roots {
        if service == "Workspace"
            && let Some(camera) = build
                .logical_properties_by_ref
                .get(root)
                .and_then(|properties| properties.get(&rbx_dom_weak::Ustr::from("CurrentCamera")))
        {
            build
                .dom
                .get_by_ref_mut(*root)
                .context("Export Workspace root is missing")?
                .properties
                .insert("CurrentCamera".into(), camera.clone());
        }
    }
    let mut pending_groups = pending_editor_binary_groups(&build.dom, &build.service_roots)?;
    pending_groups.retain(|group| !asked.iter().any(|above| above.service == group.service));
    let wanted = (absent.iter())
        .flat_map(|above| above.roots.values().flatten())
        .collect::<HashSet<_>>();
    let service_of = |referent: RbxRef| {
        let above = |at: &RbxRef| Some(build.dom.get_by_ref(*at)?.parent());
        std::iter::successors(Some(referent), above).find_map(|at| {
            let mut roots = build.service_roots.iter();
            roots.find_map(|(service, root)| (*root == at).then_some(service))
        })
    };
    // An id is that of one instance only in its own store.
    let by_id = (build.settings_ids_by_ref.iter())
        .filter(|(_, id)| wanted.contains(id))
        .filter_map(|(referent, id)| Some(((service_of(*referent)?, id), *referent)))
        .collect::<HashMap<_, _>>();
    for above in absent {
        let ids = (above.roots.iter())
            .flat_map(|(name, ids)| ids.iter().map(move |id| (name, id)))
            .collect::<HashSet<_>>();
        let parent = (ids.iter())
            .find_map(|(_, id)| build.dom.get_by_ref(*by_id.get(&(&above.service, *id))?))
            .and_then(|root| build.dom.get_by_ref(root.parent()));
        let (roots, root_settings_ids) = (parent.into_iter())
            .flat_map(|parent| parent.children())
            .filter_map(|root| {
                let instance = build.dom.get_by_ref(*root)?;
                let id = build.settings_ids_by_ref.get(root)?;
                ids.contains(&(&instance.name, id))
                    .then(|| (*root, id.clone()))
            })
            .unzip::<_, _, Vec<_>, Vec<_>>();
        if roots.len() == above.roots.values().map(Vec::len).sum::<usize>() {
            pending_groups.push(PendingEditorBinaryGroup {
                service: above.service.clone(),
                additive: true,
                target_path: above.path_segments.clone(),
                target_ordinals: above.path_ordinals.clone(),
                target_settings_id: above.settings_id.clone(),
                roots,
                root_settings_ids,
                viewport_camera: None,
            });
        }
    }
    Ok(pending_groups)
}

fn build_editor_binary_import_for_services(
    args: &PushEditorChangesArgs,
    selection: BinaryImportSelection,
    mut document_overrides: HashMap<String, RbxPlaceDocument<'_>>,
    mut properties: crate::rbx::model::PlaceImportProperties,
    bridge: &BridgeServer,
) -> Result<Option<EditorBinaryImport>> {
    let BinaryImportSelection {
        services,
        additive_roots,
        fallback_reason,
        first_generation,
        beside: _,
    } = selection;
    let additive_roots = &additive_roots;
    let project_root = resolve_project_root_if_present(&args.project.project_root)?;
    let src_root = absolutize_under(&project_root, &args.project.src_root);
    let mut ordered_services = services.into_iter().collect::<Vec<_>>();
    ordered_services.sort_by(|a, b| {
        explorer_service_order(a)
            .unwrap_or(usize::MAX)
            .cmp(&explorer_service_order(b).unwrap_or(usize::MAX))
            .then_with(|| a.cmp(b))
    });
    let left_in_file = (properties.unread_rows.keys().cloned()).collect::<HashSet<_>>();
    let prepare = || {
        let started = Instant::now();
        let mut by_service = BTreeMap::<_, Vec<_>>::new();
        for above in additive_roots {
            by_service.entry(&above.service).or_default().push(above);
        }
        let mut additive_imported = HashMap::<String, HashSet<usize>>::new();
        let imported = |rows: &AdditiveRows| -> HashSet<usize> {
            rows.selected
                .iter()
                .copied()
                .filter(|r| !rows.anchors.contains(r))
                .collect()
        };
        for (service, roots) in by_service {
            let service_dir = src_root.join(service);
            let mut whole = false;
            if let Some(document) = document_overrides.get(service) {
                let rows = additive_subtree(document, service, &roots);
                let added = rows.as_ref().map(imported);
                if left_in_file.contains(service) {
                    // Without a document the build reads the store file.
                    additive_imported.extend(added.map(|added| (service.clone(), added)));
                    document_overrides.remove(service);
                    continue;
                }
                whole = !holds_unread_instances(document);
                // Where most of a store is new, the rest of it takes less than
                // a copy of what is.
                let most = document.instances.len() / 2;
                if let Some(rows) = rows.as_ref()
                    && let Some(added) = &added
                    && !(whole && added.len() > most)
                    && !(added.iter())
                        .any(|&row| stands_unchanged(&document.instances[row].properties))
                    && additive_references_stand_alone(document, service, rows)?
                {
                    let document =
                        independent_additive_document(document, service, rows, &service_dir);
                    document_overrides.insert(service.clone(), document);
                    continue;
                }
                if whole {
                    additive_imported.extend(added.map(|added| (service.clone(), added)));
                }
            }
            let path = service_settings_path(&service_dir);
            if whole {
                crate::app::output::log_global(
                    5,
                    format_args!(
                        "[renium] additive {service} is built from its whole prepared document"
                    ),
                );
            } else if path.is_file() {
                let document = additive_document_from_file(path, service, &roots, &service_dir)?;
                if let RbxPlaceDocument::File { structure, .. } = &document
                    && let Some(rows) = additive_subtree(structure, service, &roots)
                {
                    additive_imported.insert(service.clone(), imported(&rows));
                }
                document_overrides.insert(service.clone(), document);
            } else {
                document_overrides.remove(service);
            }
        }
        let prepared = crate::rbx::model::prepare_rbx_place(
            (&src_root).into(),
            ordered_services.clone(),
            document_overrides,
            true,
            false,
            crate::rbx::model::PlaceBuildTuning::default(),
        )?;
        let elapsed = started.elapsed();
        anyhow::Ok(
            move |mut properties: crate::rbx::model::PlaceImportProperties| {
                let started = Instant::now() - elapsed;
                properties.additive_imported_rows = additive_imported;
                let build = prepared(properties);
                log_timing("native editor import place build", started);
                build
            },
        )
    };
    let capture = |first| {
        capture_editor_package_preflight_live(
            bridge,
            &ordered_services,
            None,
            false,
            additive_roots,
            PackagePreflightAttempt { number: 0, first },
        )
    };
    let (build, live_preflight) = if properties.unread_rows.is_empty() {
        // Without supplemental readers, no conversion policy depends on Studio.
        while_asking(|| prepare()?(properties), || capture(first_generation))
    } else {
        let first = || {
            first_generation.map_or_else(
                || {
                    let services = &ordered_services;
                    editor_service_change_generations(bridge, services, additive_roots, None)
                },
                Ok,
            )
        };
        let (prepared, first) = while_asking(prepare, first);
        let prepared = prepared?;
        let first = first?;
        if first
            .has_package_links
            .as_ref()
            .is_some_and(|states| !states.values().any(|has| *has))
        {
            properties.reference_subtree_limit = Some(payload::NATIVE_IMPORT_BATCH_INSTANCES);
            properties.native_reader = fallback_reason.is_none();
        }
        while_asking(|| prepared(properties), || capture(Some(first)))
    };
    let mut build = build?;
    let mut live_preflight = live_preflight?;
    let absent = &live_preflight.absent_roots;
    let pending_groups = prepare_import_groups(&mut build, additive_roots, absent)?;
    crate::app::output::log_global(
        5,
        format_args!("[renium] additive roots: requested={additive_roots:?} absent={absent:?}"),
    );
    if pending_groups.is_empty() {
        return Ok(None);
    }
    if build.service_roots.len() != ordered_services.len() {
        return Ok(None);
    }
    let phase_started = Instant::now();
    // Canonical reference paths are only used when retaining existing packages.
    // A source containing packages does not imply that the target has any:
    // empty targets need neither this whole-place index nor a reference scan.
    let desired_refs = if build.has_package_links && live_preflight.dom.is_some() {
        let started = Instant::now();
        let refs = canonical_rbx_import_refs(&build.dom);
        log_timing("package preflight desired canonical paths", started);
        Some(refs)
    } else {
        None
    };
    let desired_reference_services = desired_refs.as_ref().and_then(|refs| {
        desired_package_reference_services(
            &build.dom,
            &package_roots_for_groups(&build.dom, &pending_groups),
            &build.logical_properties_by_ref,
            refs,
        )
    });
    let unresolved_desired_references =
        desired_refs.is_some() && desired_reference_services.is_none();
    let missing_reference_service = desired_reference_services
        .as_ref()
        .is_some_and(|required| !required.is_subset(&live_preflight.captured_services));
    if live_preflight.dom.is_some() && (unresolved_desired_references || missing_reference_service)
    {
        if let Some(guard) = live_preflight.finish_guard.as_mut() {
            guard.finish()?;
        }
        let known_services = ordered_services.iter().cloned().collect::<HashSet<_>>();
        let force_full_snapshot = unresolved_desired_references
            || desired_reference_services
                .as_ref()
                .is_some_and(|required| !required.is_subset(&known_services));
        live_preflight = capture_editor_package_preflight_live(
            bridge,
            &ordered_services,
            desired_reference_services.as_ref(),
            force_full_snapshot,
            additive_roots,
            PackagePreflightAttempt::default(),
        )?;
    }
    // Without live packages, the viewport is the only imported object replaced
    // by a retained identity. Newly imported packages do not introduce aliases.
    // Repair viewport references through the exact post-apply plan.
    let viewport_references_post_applied = live_preflight.dom.is_none();
    let viewport_ref = viewport_references_post_applied
        .then(|| {
            build
                .service_roots
                .iter()
                .find(|(service, _)| service == "Workspace")
        })
        .flatten()
        .and_then(|(_, root)| build.dom.get_by_ref(*root))
        .and_then(|root| {
            root.properties
                .get(&rbx_dom_weak::Ustr::from("CurrentCamera"))
        })
        .and_then(rbx_variant_referent);
    let mut imported_refs = HashSet::with_capacity(build.total_instances);
    for group in &pending_groups {
        for root in &group.roots {
            let mut subtree = Vec::new();
            collect_rbx_subtree_preorder(&build.dom, *root, &mut subtree);
            imported_refs.extend(subtree);
        }
    }
    let mut post_apply_properties_by_path = externalize_imported_references(
        &mut build.dom,
        &imported_refs,
        &build.unresolved_reference_properties_by_ref,
        viewport_ref,
    );
    let mut omitted_paths = crate::rbx::model::RbxDomPaths::new(&build.dom);
    for (referent, names) in std::mem::take(&mut build.omitted_properties_by_ref) {
        let (segments, ordinals) = omitted_paths.parts(referent);
        post_apply_properties_by_path
            .entry(instance_path_parts_key(&segments, &ordinals))
            .or_default()
            .extend(names);
    }
    drop(omitted_paths);
    log_timing("native editor import group preparation", phase_started);
    let replacement_groups = pending_groups
        .iter()
        .filter(|group| !group.additive)
        .cloned()
        .collect::<Vec<_>>();
    let live_generations = live_preflight.generations.clone();
    let replacement_package_roots = if build.has_package_links && live_preflight.dom.is_some() {
        package_roots_for_groups(&build.dom, &replacement_groups)
    } else {
        HashSet::new()
    };
    let mut replacement_plans = plan_editor_package_root_retention(
        bridge,
        &build.dom,
        &replacement_groups,
        &replacement_package_roots,
        &build.logical_properties_by_ref,
        live_preflight,
        desired_refs,
    )?
    .into_iter();
    let package_plans = pending_groups
        .iter()
        .map(|group| {
            if group.additive {
                Ok(EditorPackageGroupPlan {
                    retained_roots: Vec::new(),
                    package_roots: Vec::new(),
                    mutation_package_roots: Vec::new(),
                    change_generation: Some(
                        *live_generations
                            .get(&group.service)
                            .context("New-root import is missing its Studio generation")?,
                    ),
                })
            } else {
                replacement_plans
                    .next()
                    .context("Native replacement plan is missing")
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let retained_refs = pending_groups
        .iter()
        .zip(&package_plans)
        .flat_map(|(group, plan)| {
            plan.retained_roots
                .iter()
                .map(|root| group.roots[root.payload_index - 1])
        })
        .flat_map(|root| {
            let mut subtree = Vec::new();
            collect_rbx_subtree_preorder(&build.dom, root, &mut subtree);
            subtree
        })
        .collect::<HashSet<_>>();
    if !retained_refs.is_empty() {
        let mut paths = crate::rbx::model::RbxDomPaths::new(&build.dom);
        for referent in retained_refs.iter().copied() {
            let Some(instance) = build.dom.get_by_ref(referent) else {
                continue;
            };
            let names = instance
                .properties
                .iter()
                .chain(
                    build
                        .logical_properties_by_ref
                        .get(&referent)
                        .into_iter()
                        .flat_map(|properties| properties.iter()),
                )
                .filter(|(_, value)| {
                    rbx_variant_referent(value).is_some_and(|target| {
                        imported_refs.contains(&target) && !retained_refs.contains(&target)
                    })
                })
                .map(|(name, _)| name.as_str().to_string())
                .collect::<Vec<_>>();
            if names.is_empty() {
                continue;
            }
            let (segments, ordinals) = paths.parts(referent);
            post_apply_properties_by_path
                .entry(instance_path_parts_key(&segments, &ordinals))
                .or_default()
                .extend(names);
        }
        let mut retained_reference_properties = Vec::new();
        for referent in imported_refs.difference(&retained_refs).copied() {
            let Some(instance) = build.dom.get_by_ref(referent) else {
                continue;
            };
            let names = instance
                .properties
                .iter()
                .filter(|(_, value)| {
                    rbx_variant_referent(value)
                        .is_some_and(|target| retained_refs.contains(&target))
                })
                .map(|(name, _)| name.as_str().to_string())
                .collect::<Vec<_>>();
            if names.is_empty() {
                continue;
            }
            let (segments, ordinals) = paths.parts(referent);
            let left = post_apply_properties_by_path
                .entry(instance_path_parts_key(&segments, &ordinals))
                .or_default();
            left.extend(names.iter().cloned());
            leave_weld_state(instance, &segments[0], left);
            retained_reference_properties.extend(names.into_iter().map(|name| (referent, name)));
        }
        drop(paths);
        for (referent, name) in retained_reference_properties {
            if let Some(instance) = build.dom.get_by_ref_mut(referent) {
                instance
                    .properties
                    .remove(&rbx_dom_weak::Ustr::from(name.as_str()));
            }
        }
    }
    let row_paths = build.import_rows.paths(&build.dom);
    let phase_started = Instant::now();
    let identities = crate::app::profile::span("native import clear regenerated engine identities");
    clear_import_engine_identities(&mut build.dom);
    drop(identities);
    crate::rbx::encode::finish_place_dom(&mut build.dom);
    let new_roots = (pending_groups.iter()).flat_map(|group| group.roots.iter().copied());
    let extremes = extremes::extremes(
        &build.dom,
        new_roots.filter(|root| !retained_refs.contains(root)),
        &build.settings_ids_by_ref,
    );
    let fallback_reason = service_import_fallback(&package_plans, fallback_reason);
    if fallback_reason.is_none() {
        let (groups, pending_encode) = payload::encode_services(
            build.dom,
            build.service_roots,
            &build.settings_ids_by_ref,
            pending_groups,
            package_plans,
            &mut post_apply_properties_by_path,
        )?;
        let post_apply_properties_by_class =
            import_property_omissions(build.omitted_properties_by_class, true);
        let kept_rows = build.import_rows.finish(
            &row_paths,
            &post_apply_properties_by_class,
            &post_apply_properties_by_path,
        )?;
        return Ok(Some(EditorBinaryImport {
            kept_rows,
            bytes: Vec::new(),
            groups,
            native_replacement: None,
            pending_encode: Some(pending_encode),
            fallback_reason: None,
            instance_count: 0,
            post_apply_properties_by_class,
            post_apply_properties_by_path,
            external_references_post_applied: true,
            viewport_references_post_applied,
            extremes,
            imported: OnceLock::new(),
        }));
    }
    let mut groups = Vec::with_capacity(pending_groups.len());
    let mut top_level_refs = Vec::with_capacity(pending_groups.len());
    let mut instance_count = 0usize;
    let mut paths = crate::rbx::model::RbxDomPaths::new(&build.dom);
    let mut path_of = |referent: &RbxRef| {
        let (path_segments, path_ordinals) = paths.parts(*referent);
        EditorBinaryRootPath {
            path_segments,
            path_ordinals,
        }
    };
    // The payload takes the roots of one group out of the tree before the next.
    let root_paths = (pending_groups.iter())
        .map(|group| group.roots.iter().map(&mut path_of).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let pending_groups = pending_groups.into_iter().zip(root_paths);
    for ((pending, root_paths), package_plan) in pending_groups.zip(package_plans) {
        let group_index = groups.len() + 1;
        let payload_root_name = format!("__ReniumImportGroup_{group_index}");
        let payload_root_ref = build.dom.insert(
            build.dom.root_ref(),
            RbxInstanceBuilder::new("Folder").with_name(payload_root_name.as_str()),
        );
        let omitted_payloads = package_plan
            .retained_roots
            .iter()
            .filter(|root| root.payload_omitted)
            .map(|root| root.payload_index)
            .collect::<HashSet<_>>();
        let instance_identities = payload::instance_identities(
            &build.dom,
            &pending.roots,
            &build.settings_ids_by_ref,
            &omitted_payloads,
        )?;
        let mut payload_roots = Vec::with_capacity(pending.roots.len());
        for (index, referent) in pending.roots.iter().enumerate() {
            let mut subtree = Vec::new();
            collect_rbx_subtree_preorder(&build.dom, *referent, &mut subtree);
            instance_count += subtree.len();
            let payload_name = format!("__ReniumImportRoot_{}", index + 1);
            if omitted_payloads.contains(&(index + 1)) {
                let instance = build
                    .dom
                    .get_by_ref(*referent)
                    .context("Retained package payload root is missing")?;
                let class_name = instance.class;
                payload_roots.push(build.dom.insert(
                    RbxRef::none(),
                    RbxInstanceBuilder::new(class_name).with_name(payload_name),
                ));
            } else {
                build
                    .dom
                    .get_by_ref_mut(*referent)
                    .context("Native import payload root is missing")?
                    .name = payload_name;
                payload_roots.push(*referent);
            }
        }
        (build.dom).transfer_all_within(&payload_roots, payload_root_ref);
        top_level_refs.push(payload_root_ref);
        let expected_structure = if !pending.additive
            && pending.target_path.len() == 1
            && pending.viewport_camera.is_none()
            && package_plan.retained_roots.is_empty()
            && package_plan.package_roots.is_empty()
            && package_plan.mutation_package_roots.is_empty()
        {
            payload::expected_structure(&build.dom, payload_root_ref)?
        } else {
            None
        };
        groups.push(EditorBinaryImportGroup {
            service: pending.service,
            additive: pending.additive,
            target_path: pending.target_path,
            target_ordinals: pending.target_ordinals,
            target_settings_id: pending.target_settings_id,
            count: pending.roots.len(),
            payload_root_name,
            expected_structure,
            root_paths,
            root_settings_ids: pending.root_settings_ids,
            instance_identities,
            viewport_camera: pending.viewport_camera,
            retained_roots: package_plan.retained_roots,
            package_roots: package_plan.package_roots,
            mutation_package_roots: package_plan.mutation_package_roots,
            change_generation: package_plan.change_generation,
        });
    }
    log_timing("native editor import payload grouping", phase_started);
    let phase_started = Instant::now();
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &build.dom, &top_level_refs)
        .context("Failed to encode native Studio import")?;
    log_timing("native editor import binary encode", phase_started);
    let post_apply_properties_by_class =
        import_property_omissions(build.omitted_properties_by_class, false);
    let kept_rows = build.import_rows.finish(
        &row_paths,
        &post_apply_properties_by_class,
        &post_apply_properties_by_path,
    )?;
    Ok(Some(EditorBinaryImport {
        kept_rows,
        bytes,
        groups,
        native_replacement: None,
        pending_encode: None,
        fallback_reason,
        instance_count,
        post_apply_properties_by_class,
        post_apply_properties_by_path,
        external_references_post_applied: true,
        viewport_references_post_applied,
        extremes,
        imported: OnceLock::new(),
    }))
}
