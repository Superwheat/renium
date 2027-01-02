use std::path::Path;

use anyhow::Result;

use crate::app::setup::setup_command;
use crate::app::update;
use crate::automation::commands;
use crate::automation::op;
use crate::automation::tools::{
    asset_insert_command, asset_search_command, generate_model_command, job_status_command,
    script_grep_command, script_read_command, script_search_command,
};
use crate::bytecode::edit::{bytecode_add_instance, bytecode_remove_instance};
use crate::bytecode::explorer::{bytecode_explorer_batch, explorer_daemon};
use crate::bytecode::{
    bytecode_apply_property_batch, bytecode_get_property, bytecode_set_property,
    bytecode_set_source, find_command, inspect_command, remove_unused_stores, tree_command,
};
use crate::cli::{Commands, rojo};
use crate::daemon::{bridge_daemon, cursor_poll};
use crate::editor::history::editor_revert;
use crate::editor::sync::{apply_editor_delete, apply_editor_property, push_editor_changes};
use crate::project::commands::{
    clone_instance_command, create_instance_command, desync_package_link_command,
    export_model_command, import_model_command, import_path_command, move_instances_command,
    remove_instance_command, rename_instance_command,
};
use crate::project::config;
use crate::project::package_links::{
    link_add, link_apply, link_break, link_delete_package, link_move_target, link_pack,
    link_status, sync_wally_packages,
};
use crate::project::sourcemap::{generate_sourcemap_command, rojo_sourcemap_command};
use crate::project::version_control::{vc_init, vc_merge, vc_textconv, view_command};
use crate::project::workflows;
use crate::rbx::model::{
    bytecode_export_model, bytecode_export_place, bytecode_import_model, bytecode_repack,
};
use crate::snapshot::export::pull_from_studio;
use crate::studio::automation::{
    editor_review_decision_command, execute_luau_command, get_console_output_command, goto_command,
    list_clients_command, package_action_command, press_command, record_end_command,
    record_start_command, shot_command, start_stop_play_command, studio_change_state_command,
    studio_change_state_operation_command, type_command, ui_command, wait_until_command,
};
use crate::system::listing::ListedOnce;

pub(crate) fn dispatch(command: Commands, project: Option<&Path>) -> Result<()> {
    let reads = matches!(
        command,
        Commands::CheckLuau(_)
            | Commands::ScriptSearch(_)
            | Commands::ScriptGrep(_)
            | Commands::ScriptRead(_)
            | Commands::Find(_)
            | Commands::Tree(_)
            | Commands::Inspect(_)
            | Commands::BytecodeGetProperty(_)
            | Commands::ExplainPath(_)
            | Commands::ExportModel(_)
    );
    let listed = reads.then(ListedOnce::begin);
    let result = run(command, project);
    drop(listed);
    remove_unused_stores();
    result
}

fn run(command: Commands, project: Option<&Path>) -> Result<()> {
    match command {
        Commands::Plugin(args) => crate::plugins::manage(args),
        Commands::External(args) => crate::plugins::run(args, project),
        Commands::CheckLuau(args) => crate::cli::syntax::run(args, project),
        Commands::FmtProject(args) => config::run_fmt_project(args, project),
        Commands::ProjectValidate(args) => config::run_validate_project(args, project),
        Commands::ExplainPath(args) => config::run_explain_path(args, project),
        Commands::Config(args) => config::run_config(args),
        Commands::Adapters(args) => config::run_adapters(args, project),
        Commands::ImportRojo(args) => config::run_import_rojo(args),
        Commands::Init(args) => workflows::run_init(args),
        Commands::Build(args) => workflows::run_build(args, project),
        Commands::Publish(args) => crate::project::publish::run(args, project),
        Commands::QueryPlace(args) => crate::project::place_file::query_place(args),
        Commands::ComparePlace(args) => crate::project::place_file::compare_place(args, project),
        Commands::Doctor(args) => workflows::run_doctor(args, project),
        Commands::Report(args) => crate::app::report::run(args, project),
        Commands::Docs(args) => workflows::run_docs(args),
        Commands::Daemon(args) => workflows::run_daemon(args),
        Commands::Studio(args) => workflows::run_studio(args, project),
        Commands::StudioReopen(args) => commands::studio_reopen(args, project),
        Commands::StudioSave(args) => commands::studio_save(args, project),
        Commands::StudioClose(args) => commands::studio_close(args, project),
        Commands::StudioStatus(args) => commands::studio_status(args, project),
        Commands::Update(args) => update::run_update(args),
        Commands::OpenCloud(args) => crate::cloud::command::run(args, project),
        Commands::UpdateHelper(args) => update::run_update_helper(args),
        Commands::NativeProbe(args) => crate::studio::native::serializer::probes::command(args),
        Commands::NativePatch(args) => crate::studio::native::patches::command(args),
        Commands::ImportPath(args) => import_path_command(args, project),
        Commands::ImportPlace(args) => crate::snapshot::place_import::import_place_file(args),
        Commands::Create(args) => create_instance_command(args, project),
        Commands::Clone(args) => clone_instance_command(args, project),
        Commands::Move(args) => move_instances_command(args, project),
        Commands::Rename(args) => rename_instance_command(args, project),
        Commands::Remove(args) => remove_instance_command(args, project),
        Commands::DesyncPackageLink(args) => desync_package_link_command(args, project),
        Commands::PackageDesync(args) => package_action_command(args, project, op::PACKAGE_DESYNC),
        Commands::PackagePublish(args) => {
            package_action_command(args, project, op::PACKAGE_PUBLISH)
        }
        Commands::PackageUpdate(args) => package_action_command(args, project, op::PACKAGE_UPDATE),
        Commands::ImportModel(args) => import_model_command(args, project),
        Commands::ExportModel(args) => export_model_command(args, project),
        Commands::Pull(args) => pull_from_studio(args),
        Commands::BridgeDaemon(args) => bridge_daemon(args),
        Commands::ExplorerDaemon(args) => explorer_daemon(args),
        Commands::GetConsoleOutput(args) => get_console_output_command(args),
        Commands::ExecuteLuau(args) => execute_luau_command(args),
        Commands::ExecuteClientLuau(args) => execute_luau_command(args.into_luau_args()?),
        Commands::StudioDevice(args) => crate::studio::automation::device::command(args),
        Commands::NetworkSimulation(args) => crate::studio::automation::network::command(args),
        Commands::RenderQuality(args) => crate::studio::automation::render_quality::command(args),
        Commands::PropertyAccess(args) => crate::studio::automation::property_access::command(args),
        Commands::PerformanceMonitor(args) => crate::studio::automation::monitor::command(args),
        Commands::PerformanceProfile(args) => crate::cli::performance::run(args),
        Commands::StudioAudio(args) => crate::studio::audio::run(args, project),
        Commands::AudioWorker(args) => crate::studio::audio::run_worker(args),
        Commands::AudioGlobalWorker => crate::studio::audio::global::run_worker(),
        Commands::StudioFps(args) => crate::studio::fps::run(args, project),
        Commands::FpsWorker(args) => crate::studio::fps::run_worker(args),
        Commands::FpsGlobalWorker => crate::studio::fps::global::run_worker(),
        Commands::PerformanceWorker => crate::studio::performance::run_worker(),
        Commands::PerformanceHolder(args) => {
            crate::studio::performance::run_holder(args.pid, &args.identity, &args.locator)
        }
        Commands::AssetSearch(args) => asset_search_command(args),
        Commands::AssetInsert(args) => asset_insert_command(args, project),
        Commands::GenerateModel(args) => generate_model_command(args, project),
        Commands::JobStatus(args) => job_status_command(args, project),
        Commands::Tool(args) => crate::automation::studio_tool::tool_command(args, project),
        Commands::ImageUpload(args) => commands::image_upload(args, project),
        Commands::ScriptSearch(args) => script_search_command(args, project),
        Commands::ScriptGrep(args) => script_grep_command(args, project),
        Commands::ScriptRead(args) => script_read_command(args, project),
        Commands::ScriptEdit(args) => {
            crate::automation::script_edit::script_edit_command(args, project)
        }
        Commands::StartStopPlay(args) => {
            let ends = args.stop && !args.restart;
            start_stop_play_command(args).or_else(|error| match ends {
                true => crate::automation::presence::end_tests_left(None, error),
                false => Err(error),
            })
        }
        Commands::Test(args) => match &args.offline {
            Some(asked) => crate::project::unit_tests::run(asked, &args.with, project),
            None => start_stop_play_command(args.into_play_args()),
        },
        Commands::ListClients(args) => list_clients_command(args),
        Commands::EditorReviewDecision(args) => editor_review_decision_command(args),
        Commands::Press(args) => press_command(args),
        Commands::Ui(args) => ui_command(args),
        Commands::Type(args) => type_command(args),
        Commands::WaitUntil(args) => wait_until_command(args),
        Commands::Goto(args) => goto_command(args),
        Commands::Turn(args) => crate::automation::turn::command(args, project),
        Commands::Shot(args) => shot_command(args),
        Commands::Input(args) => commands::input(args, project),
        Commands::StudioPlugins(args) => crate::studio::automation::plugins::command(args, project),
        Commands::RecordStart(args) => record_start_command(args),
        Commands::RecordEnd(args) => record_end_command(args),
        Commands::RecordReview(args) => crate::studio::automation::record_review_command(args),
        Commands::Setup(args) => setup_command(args),
        Commands::Mcp(args) => crate::app::mcp::run(args),
        Commands::Do(args) => crate::app::mcp::run_checks(args),
        Commands::StudioChangeState(args) => studio_change_state_command(args, project),
        Commands::LiveStart(args) => {
            studio_change_state_operation_command(args.into(), op::LIVE_START, project)
        }
        Commands::LiveStop(args) => {
            studio_change_state_operation_command(args.into(), op::LIVE_STOP, project)
        }
        Commands::LiveStatus(args) => {
            studio_change_state_operation_command(args.into(), op::LIVE_STATUS, project)
        }
        Commands::Collab(args) => crate::collab::command::collab_command(args, project),
        Commands::RetryPending(args) => {
            studio_change_state_operation_command(args.into(), op::RETRY_PENDING, project)
        }
        Commands::DiscardPending(args) => {
            studio_change_state_operation_command(args.into(), op::DISCARD_PENDING, project)
        }
        Commands::PushEditorChanges(args) => push_editor_changes(args),
        Commands::ApplyEditorProperty(args) => apply_editor_property(args),
        Commands::ApplyEditorDelete(args) => apply_editor_delete(args),
        Commands::EditorRevert(args) => editor_revert(args),
        Commands::MultiEdit(args) => commands::multi_edit(args, project),
        Commands::Find(args) => find_command(args),
        Commands::Tree(args) => tree_command(args),
        Commands::Inspect(args) => inspect_command(args),
        Commands::BytecodeGetProperty(args) => bytecode_get_property(args),
        Commands::BytecodeSetProperty(args) => bytecode_set_property(args),
        Commands::BytecodeApplyPropertyBatch(args) => bytecode_apply_property_batch(args),
        Commands::BytecodeSetSource(args) => bytecode_set_source(args),
        Commands::BytecodeExplorerBatch(args) => bytecode_explorer_batch(args),
        Commands::BytecodeAddInstance(args) => bytecode_add_instance(args),
        Commands::Terrain(args) => crate::terrain::run(&args),
        Commands::BytecodeRemoveInstance(args) => bytecode_remove_instance(args),
        Commands::BytecodeExportModel(args) => bytecode_export_model(args),
        Commands::BytecodeExportPlace(args) => bytecode_export_place(args),
        Commands::BytecodeImportModel(args) => bytecode_import_model(args),
        Commands::SyncWallyPackages(args) => sync_wally_packages(args),
        Commands::LinkApply(args) => link_apply(args),
        Commands::LinkBreak(args) => link_break(args),
        Commands::LinkStatus(args) => link_status(args),
        Commands::LinkAdd(args) => link_add(args),
        Commands::LinkMoveTarget(args) => link_move_target(args),
        Commands::LinkPack(args) => link_pack(args),
        Commands::LinkDeletePackage(args) => link_delete_package(args),
        Commands::BytecodeRepack(args) => bytecode_repack(args),
        Commands::GenerateSourcemap(args) => generate_sourcemap_command(args, project),
        Commands::RojoServe(args) => rojo::serve(args, project),
        Commands::RojoSourcemap(args) => rojo_sourcemap_command(args, project),
        Commands::RojoSyncback(args) => rojo::syncback(args, project),
        Commands::RojoUpload(args) => rojo::upload(args, project),
        Commands::VcInit(args) => vc_init(args),
        Commands::VcTextconv(args) => vc_textconv(args),
        Commands::VcFilter => crate::project::git_filter::serve(),
        Commands::View(args) => view_command(args),
        Commands::VcMerge(args) => vc_merge(args),
        Commands::CursorPoll(args) => cursor_poll(args),
        Commands::PlaceAdd(args) => commands::place_add(args, project),
        Commands::PlaceRename(args) => commands::place_rename(args, project),
        Commands::PlaceReorder(args) => commands::place_reorder(args, project),
        Commands::Help(args) => crate::cli::run_help(args),
    }
}

#[cfg(test)]
#[test]
fn what_a_path_stands_for_is_told_from_one_listing() {
    use crate::system::listing::LISTED;
    let root = crate::tests::support::temp_dir("explained-once");
    std::fs::create_dir_all(root.join("src/shared/In")).unwrap();
    let script = root.join("src/shared/In/A.luau");
    std::fs::write(&script, "return 1").unwrap();
    let tree = r#"{"name":"x","tree":{"$className":"DataModel","ReplicatedStorage":{"Shared":{"$path":"src/shared"}}}}"#;
    std::fs::write(root.join("default.project.json"), tree).unwrap();
    let asked = config::ExplainPathArgs {
        path: script,
        project: Some(root.join("default.project.json")),
        pretty: false,
    };
    LISTED.take();
    dispatch(Commands::ExplainPath(asked), None).unwrap();
    let mut listed = LISTED.take();
    listed.retain(|folder| folder.starts_with(root.join("src")));
    let times = listed.len();
    listed.sort();
    listed.dedup();
    assert!(times > 0 && times == listed.len(), "{times} for {listed:?}");
}
