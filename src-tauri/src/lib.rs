use crate::ble::sim;
use crate::ble::{BleActorHandle, BleEvent, BleMetrics, ControllerSide, DeviceInfo, DeviceKind};
use crate::db::{DbActorHandle, KnownDevices, SessionCard, SessionDetail, Settings, StravaAuth};
use crate::errors::AppError;
use crate::plan::{
    EntryContent, NewEntry, NewPlan, PlanEntry, PlanWeek, TrainingPlan, introduced_file,
    normalize_entry, normalize_plan, validate_entry_content, validate_entry_date,
    validate_plan_write,
};
use crate::session::{FlatBlock, SessionActorHandle, SessionSnapshot, StateKind, flatten_workout};
use crate::strava::types::StravaStatus;
use crate::workout::{
    ParsedWorkout, WorkoutLibrary, attach_last_used, list_workouts_cached, parse_zwo,
};
use tauri::Manager;
use tauri_plugin_opener::OpenerExt;
use tracing::metadata::LevelFilter;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{EnvFilter, fmt};

// pub: the BLE sim integration tests drive the actor stack directly (tests/sim_e2e.rs).
pub mod ble;
pub mod db;
pub mod errors;
mod export;
mod metrics;
// pub: `plan_range` / `overlaps` have no consumer before the plan-entries slice,
// and `-D warnings` rejects them as dead code behind a private module.
pub mod plan;
mod session;
mod strava;
pub mod workout;

const DB_FILE: &str = "opencycling.db";

#[tauri::command]
#[specta::specta]
fn load_workout(path: String) -> Result<ParsedWorkout, AppError> {
    let content = std::fs::read_to_string(path)?;
    parse_zwo(&content)
}

#[tauri::command]
#[specta::specta]
async fn scan_devices(
    state: tauri::State<'_, BleActorHandle>,
) -> Result<Vec<DeviceInfo>, AppError> {
    state.scan().await
}

#[tauri::command]
#[specta::specta]
async fn connect_trainer(
    state: tauri::State<'_, BleActorHandle>,
    device_id: String,
) -> Result<(), AppError> {
    state.connect_trainer(device_id).await
}

#[tauri::command]
#[specta::specta]
async fn connect_hrm(
    state: tauri::State<'_, BleActorHandle>,
    device_id: String,
) -> Result<(), AppError> {
    state.connect_hrm(device_id).await
}

// A Click V2 is two separate peripherals: the frontend connects each unit on its own
// (the side comes from the scan result) and disconnects it by side.
#[tauri::command]
#[specta::specta]
async fn connect_controller(
    state: tauri::State<'_, BleActorHandle>,
    device_id: String,
) -> Result<(), AppError> {
    state.connect_controller(device_id).await
}

#[tauri::command]
#[specta::specta]
async fn disconnect_controller(
    state: tauri::State<'_, BleActorHandle>,
    side: ControllerSide,
) -> Result<(), AppError> {
    state.disconnect_controller(side).await
}

// A session that is not yet finalized (WaitingForRider / Running / Paused) still holds
// the trainer under ERG control, so disconnecting it mid-session would leave the session
// driving a phantom trainer. `Finished` is inert, so it does not block. `None` metrics
// means no session at all.
// Internal helper only (not a registered command): used by disconnect_trainer.
async fn trainer_session_active(session: &tauri::State<'_, SessionActorHandle>) -> bool {
    match session.snapshot().await {
        Ok(Some(snapshot)) => match snapshot.metrics {
            Some(metrics) => metrics.state != StateKind::Finished,
            None => false,
        },
        // No snapshot (or the query failed): treat as not active so a stuck query never
        // wedges the disconnect affordance.
        _ => false,
    }
}

#[tauri::command]
#[specta::specta]
async fn disconnect_trainer(
    ble: tauri::State<'_, BleActorHandle>,
    session: tauri::State<'_, SessionActorHandle>,
) -> Result<(), AppError> {
    // Blocked during an active session: the trainer is under ERG control, so the rider
    // must stop the session first. Decided in the command layer to keep BleActor and
    // SessionActor decoupled.
    if trainer_session_active(&session).await {
        return Err(AppError::Other(
            "Stop the current session before disconnecting the trainer".to_string(),
        ));
    }
    ble.disconnect(DeviceKind::Trainer).await
}

#[tauri::command]
#[specta::specta]
async fn disconnect_hrm(ble: tauri::State<'_, BleActorHandle>) -> Result<(), AppError> {
    // The HRM never drives session state, so disconnecting it is always allowed.
    ble.disconnect(DeviceKind::Hrm).await
}

#[tauri::command]
#[specta::specta]
async fn retry_reconnect(
    state: tauri::State<'_, BleActorHandle>,
    kind: DeviceKind,
) -> Result<(), AppError> {
    state.retry_reconnect(kind).await
}

#[tauri::command]
#[specta::specta]
async fn set_target_power(
    state: tauri::State<'_, BleActorHandle>,
    watts: i16,
) -> Result<(), AppError> {
    state.set_target_power(watts).await
}

// Simulation-mode commands: registered always, but they error out when the app runs
// on real BLE (see BleActorHandle::sim_drop_device).
#[tauri::command]
#[specta::specta]
async fn sim_available() -> bool {
    sim::is_enabled()
}

#[tauri::command]
#[specta::specta]
async fn sim_drop_device(
    state: tauri::State<'_, BleActorHandle>,
    kind: DeviceKind,
    stay_lost: bool,
) -> Result<(), AppError> {
    state.sim_drop_device(kind, stay_lost).await
}

#[tauri::command]
#[specta::specta]
async fn sim_restore_device(
    state: tauri::State<'_, BleActorHandle>,
    kind: DeviceKind,
) -> Result<(), AppError> {
    state.sim_restore_device(kind).await
}

#[tauri::command]
#[specta::specta]
async fn sim_set_pedaling(
    state: tauri::State<'_, BleActorHandle>,
    pedaling: bool,
) -> Result<(), AppError> {
    state.sim_set_pedaling(pedaling).await
}

#[tauri::command]
#[specta::specta]
async fn get_settings(state: tauri::State<'_, DbActorHandle>) -> Result<Settings, AppError> {
    state.get_settings().await
}

#[tauri::command]
#[specta::specta]
async fn update_settings(
    state: tauri::State<'_, DbActorHandle>,
    settings: Settings,
) -> Result<(), AppError> {
    state.update_settings(settings).await
}

#[tauri::command]
#[specta::specta]
async fn list_workouts_cmd(
    folder: String,
    ftp_w: u16,
    db: tauri::State<'_, DbActorHandle>,
) -> Result<WorkoutLibrary, AppError> {
    // Cache is best-effort: a DB hiccup must not turn a working disk scan into
    // an error for the frontend, so failures here are logged, not propagated.
    let cached: std::collections::HashMap<_, _> = db
        .list_workout_cache()
        .await
        .inspect_err(|e| tracing::warn!("workout cache read failed, reparsing all: {e}"))
        .unwrap_or_default()
        .into_iter()
        .map(|(name, mtime, json)| (name, (mtime, json)))
        .collect();
    let mut reconciled = list_workouts_cached(&folder, ftp_w, cached)?;
    for (file_name, mtime, json) in reconciled.to_upsert {
        if let Err(e) = db.upsert_workout(file_name, mtime, json).await {
            tracing::warn!("workout cache upsert failed: {e}");
        }
    }
    for file_name in reconciled.to_delete {
        if let Err(e) = db.delete_workout(file_name).await {
            tracing::warn!("workout cache delete failed: {e}");
        }
    }
    // Best-effort like the cache above: a DB hiccup here just means no badges.
    let last_used_rows = db
        .list_last_used()
        .await
        .inspect_err(|e| tracing::warn!("last-used read failed: {e}"))
        .unwrap_or_default();
    reconciled.result.last_used = attach_last_used(&reconciled.result.workouts, last_used_rows);
    Ok(reconciled.result)
}

// Expand a workout into the canonical flat block list (intervals unfolded, power in
// watts, labels synthesized). Single source of truth for planned-workout rendering:
// the frontend calls this instead of duplicating the flatten/zone logic.
#[tauri::command]
#[specta::specta]
fn flatten_workout_cmd(workout: ParsedWorkout, ftp_w: u16) -> Vec<FlatBlock> {
    flatten_workout(workout, ftp_w)
}

#[tauri::command]
#[specta::specta]
async fn start_session(
    state: tauri::State<'_, SessionActorHandle>,
    workout: ParsedWorkout,
    ftp_w: u16,
    stall_timeout_s: u16,
) -> Result<(), AppError> {
    state.start(workout, ftp_w, stall_timeout_s).await
}

#[tauri::command]
#[specta::specta]
async fn pause_session(state: tauri::State<'_, SessionActorHandle>) -> Result<(), AppError> {
    state.pause().await
}

#[tauri::command]
#[specta::specta]
async fn resume_session(state: tauri::State<'_, SessionActorHandle>) -> Result<(), AppError> {
    state.resume().await
}

#[tauri::command]
#[specta::specta]
async fn stop_session(state: tauri::State<'_, SessionActorHandle>) -> Result<(), AppError> {
    state.stop().await
}

#[tauri::command]
#[specta::specta]
async fn skip_block(state: tauri::State<'_, SessionActorHandle>) -> Result<(), AppError> {
    state.skip().await
}

#[tauri::command]
#[specta::specta]
async fn report_aero(
    state: tauri::State<'_, SessionActorHandle>,
    aero: Option<bool>,
) -> Result<(), AppError> {
    state.report_aero(aero).await
}

#[tauri::command]
#[specta::specta]
async fn get_session_snapshot(
    state: tauri::State<'_, SessionActorHandle>,
) -> Result<Option<SessionSnapshot>, AppError> {
    state.snapshot().await
}

#[tauri::command]
#[specta::specta]
async fn list_sessions(
    state: tauri::State<'_, DbActorHandle>,
) -> Result<Vec<SessionCard>, AppError> {
    state.list_sessions().await
}

#[tauri::command]
#[specta::specta]
async fn list_sessions_for_workout(
    state: tauri::State<'_, DbActorHandle>,
    workout_name: String,
) -> Result<Vec<SessionCard>, AppError> {
    state.list_sessions_for_workout(workout_name).await
}

#[tauri::command]
#[specta::specta]
async fn get_session(
    state: tauri::State<'_, DbActorHandle>,
    id: i64,
) -> Result<SessionDetail, AppError> {
    state.get_session(id).await
}

#[tauri::command]
#[specta::specta]
async fn delete_session(state: tauri::State<'_, DbActorHandle>, id: i64) -> Result<(), AppError> {
    state.delete_session(id).await
}

#[tauri::command]
#[specta::specta]
async fn list_plans(
    state: tauri::State<'_, DbActorHandle>,
    include_archived: bool,
) -> Result<Vec<TrainingPlan>, AppError> {
    state.list_plans(include_archived).await
}

#[tauri::command]
#[specta::specta]
async fn get_plan(
    state: tauri::State<'_, DbActorHandle>,
    id: i64,
) -> Result<TrainingPlan, AppError> {
    state.get_plan(id).await
}

#[tauri::command]
#[specta::specta]
async fn create_plan(
    state: tauri::State<'_, DbActorHandle>,
    plan: NewPlan,
) -> Result<i64, AppError> {
    let plan = normalize_plan(&plan);
    check_plan(&state, &plan, None, false).await?;
    state.insert_plan(plan).await
}

/// Every write path (create, update, unarchive) gates here; archived plans skip the
/// overlap check. Single-user app: the read-then-write race is accepted.
async fn check_plan(
    state: &tauri::State<'_, DbActorHandle>,
    plan: &NewPlan,
    editing_id: Option<i64>,
    archived: bool,
) -> Result<(), AppError> {
    let active = if archived {
        Vec::new()
    } else {
        state.list_plans(false).await?
    };
    validate_plan_write(plan, editing_id, archived, &active)
}

#[tauri::command]
#[specta::specta]
async fn update_plan(
    state: tauri::State<'_, DbActorHandle>,
    id: i64,
    plan: NewPlan,
) -> Result<(), AppError> {
    let archived = state.get_plan(id).await?.archived_at.is_some();
    let plan = normalize_plan(&plan);
    check_plan(&state, &plan, Some(id), archived).await?;
    state.update_plan(id, plan).await
}

#[tauri::command]
#[specta::specta]
async fn set_plan_archived(
    state: tauri::State<'_, DbActorHandle>,
    id: i64,
    archived: bool,
) -> Result<(), AppError> {
    if !archived {
        let existing = state.get_plan(id).await?;
        let candidate = NewPlan {
            name: existing.name,
            start_date: existing.start_date,
            weeks: existing.weeks,
        };
        check_plan(&state, &candidate, Some(id), false).await?;
    }
    state.set_plan_archived(id, archived).await
}

#[tauri::command]
#[specta::specta]
async fn delete_plan(state: tauri::State<'_, DbActorHandle>, id: i64) -> Result<(), AppError> {
    state.delete_plan(id).await
}

#[tauri::command]
#[specta::specta]
async fn get_plan_weeks(
    state: tauri::State<'_, DbActorHandle>,
    id: i64,
) -> Result<Vec<PlanWeek>, AppError> {
    let plan = state.get_plan(id).await?;
    let entries = state.list_plan_entries(id).await?;
    // Reuses the workout cache table (same rows `list_workouts_cmd` reads) instead of a
    // dedicated round-trip: only the file names are needed here.
    let cached = state.list_workout_cache().await?;
    crate::plan::build_weeks(
        &plan,
        &entries,
        &cached
            .into_iter()
            .map(|(file_name, _, _)| file_name)
            .collect(),
        chrono::Local::now().date_naive(),
    )
}

#[tauri::command]
#[specta::specta]
async fn create_plan_entry(
    state: tauri::State<'_, DbActorHandle>,
    entry: NewEntry,
) -> Result<PlanEntry, AppError> {
    let plan = state.get_plan(entry.plan_id).await?;
    reject_archived(&plan)?;
    validate_entry_date(&plan, &entry.date)?;
    let content = checked_content(&state, entry.content, None).await?;
    state
        .insert_plan_entry(NewEntry {
            plan_id: entry.plan_id,
            date: entry.date,
            content,
        })
        .await
}

#[tauri::command]
#[specta::specta]
async fn update_plan_entry(
    state: tauri::State<'_, DbActorHandle>,
    entry_id: i64,
    content: EntryContent,
) -> Result<PlanEntry, AppError> {
    let entry = state.get_plan_entry(entry_id).await?;
    let plan = state.get_plan(entry.plan_id).await?;
    reject_archived(&plan)?;
    validate_entry_date(&plan, &entry.date)?;
    let content = checked_content(&state, content, entry.file_name.as_deref()).await?;
    state.update_plan_entry(entry_id, content).await
}

#[tauri::command]
#[specta::specta]
async fn delete_plan_entry(
    state: tauri::State<'_, DbActorHandle>,
    entry_id: i64,
) -> Result<(), AppError> {
    let entry = state.get_plan_entry(entry_id).await?;
    let plan = state.get_plan(entry.plan_id).await?;
    reject_archived(&plan)?;
    state.delete_plan_entry(entry_id).await
}

#[tauri::command]
#[specta::specta]
async fn link_plan_entry_session_cmd(
    entry_id: i64,
    session_id: i64,
    db: tauri::State<'_, DbActorHandle>,
) -> Result<PlanEntry, AppError> {
    db.link_plan_entry_session(entry_id, session_id).await
}

fn reject_archived(plan: &TrainingPlan) -> Result<(), AppError> {
    if plan.archived_at.is_some() {
        return Err(AppError::PlanValidation(format!(
            "plan '{}' is archived; unarchive it to edit its days",
            plan.name
        )));
    }
    Ok(())
}

/// The single entry-content gate both write commands go through: normalize, then
/// validate shape and library membership.
/// `previous_file` is the file the entry already holds: an untouched one is not
/// re-checked, so a deleted `.zwo` never blocks a note edit.
async fn checked_content(
    state: &DbActorHandle,
    content: EntryContent,
    previous_file: Option<&str>,
) -> Result<EntryContent, AppError> {
    let content = normalize_entry(&content);
    validate_entry_content(&content)?;
    let added = introduced_file(previous_file, content.file_name.as_deref());
    reject_missing_file(state, added).await?;
    Ok(content)
}

async fn reject_missing_file(
    state: &DbActorHandle,
    file_name: Option<&str>,
) -> Result<(), AppError> {
    let Some(file_name) = file_name else {
        return Ok(());
    };
    if !state.workout_file_exists(file_name.to_string()).await? {
        return Err(AppError::PlanValidation(format!(
            "workout file `{file_name}` is not in the library"
        )));
    }
    Ok(())
}

#[tauri::command]
#[specta::specta]
async fn export_session_tcx(
    state: tauri::State<'_, DbActorHandle>,
    id: i64,
    path: String,
) -> Result<(), AppError> {
    let detail = state.get_session(id).await?;
    let tcx = export::tcx::build_tcx(&detail);
    std::fs::write(&path, tcx)?;
    Ok(())
}

#[tauri::command]
#[specta::specta]
async fn strava_status(state: tauri::State<'_, DbActorHandle>) -> Result<StravaStatus, AppError> {
    let auth = state.get_strava_auth().await?;
    let auto_upload = state.get_strava_auto_upload().await?;
    Ok(StravaStatus {
        connected: auth.is_some(),
        athlete_id: auth.as_ref().and_then(|a| a.athlete_id),
        athlete_name: auth.and_then(|a| a.athlete_name),
        auto_upload,
    })
}

#[tauri::command]
#[specta::specta]
async fn strava_connect(
    app: tauri::AppHandle,
    state: tauri::State<'_, DbActorHandle>,
) -> Result<StravaStatus, AppError> {
    let proxy_url = state.get_settings().await?.strava_proxy_url;
    // CSRF nonce: passed to Strava and verified when the callback returns.
    let csrf_state = uuid::Uuid::new_v4().to_string();
    // Bind the loopback listener before opening the browser so the callback
    // can never race ahead of us listening.
    let listener = strava::oauth::bind_loopback().await?;
    let authorize = strava::oauth::authorize_url(&proxy_url, &csrf_state).await?;
    app.opener()
        .open_url(authorize, None::<&str>)
        .map_err(|e| AppError::StravaAuth(e.to_string()))?;
    let code = strava::oauth::wait_for_code(listener, csrf_state).await?;
    let tokens = strava::oauth::exchange_code(&proxy_url, &code).await?;
    state
        .upsert_strava_auth(StravaAuth {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: tokens.expires_at,
            athlete_id: tokens.athlete_id,
            athlete_name: tokens.athlete_name.clone(),
            connected_at: chrono::Utc::now().to_rfc3339(),
        })
        .await?;
    let auto_upload = state.get_strava_auto_upload().await?;
    Ok(StravaStatus {
        connected: true,
        athlete_id: tokens.athlete_id,
        athlete_name: tokens.athlete_name,
        auto_upload,
    })
}

#[tauri::command]
#[specta::specta]
async fn strava_disconnect(state: tauri::State<'_, DbActorHandle>) -> Result<(), AppError> {
    state.delete_strava_auth().await
}

#[tauri::command]
#[specta::specta]
async fn strava_set_auto_upload(
    state: tauri::State<'_, DbActorHandle>,
    enabled: bool,
) -> Result<(), AppError> {
    state.set_strava_auto_upload(enabled).await
}

#[tauri::command]
#[specta::specta]
async fn get_known_devices(
    state: tauri::State<'_, DbActorHandle>,
) -> Result<KnownDevices, AppError> {
    state.get_known_devices().await
}

#[tauri::command]
#[specta::specta]
async fn save_known_device(
    state: tauri::State<'_, DbActorHandle>,
    kind: DeviceKind,
    id: String,
    name: String,
) -> Result<(), AppError> {
    state.set_known_device(kind, id, name).await
}

#[tauri::command]
#[specta::specta]
async fn set_auto_connect(
    state: tauri::State<'_, DbActorHandle>,
    enabled: bool,
) -> Result<(), AppError> {
    state.set_auto_connect(enabled).await
}

#[tauri::command]
#[specta::specta]
async fn upload_session_to_strava(
    state: tauri::State<'_, DbActorHandle>,
    session_id: i64,
    force: bool,
) -> Result<i64, AppError> {
    let detail = state.get_session(session_id).await?;
    if !force && let Some(existing) = detail.strava_activity_id {
        return Ok(existing); // dedup guard: already uploaded
    }
    let token = strava::ensure_fresh_token(&state).await?;
    let tcx = export::tcx::build_tcx(&detail);
    let name = format!("OpenCycling - {}", detail.workout_name);
    let description = export::tcx::workout_description(&detail);
    let activity_id = strava::api::upload_tcx(&token, tcx, &name, &description).await?;
    state
        .set_session_strava_activity(session_id, activity_id)
        .await?;
    Ok(activity_id)
}

// Single specta/tauri-specta builder describing every command that crosses the bridge.
// `run()` uses it to register the invoke handler; `export_typescript_bindings` uses it
// to generate the typed `src/lib/bindings.ts` the frontend imports. Event payload types
// (ble_metrics, session_metrics, ble_error, ble_reconnect) are pulled in with `.typ()`
// so they appear in the bindings even though the events themselves are still driven by
// manual `listen()` calls on the frontend.
fn specta_builder() -> tauri_specta::Builder<tauri::Wry> {
    use tauri_specta::{Builder, collect_commands};
    Builder::<tauri::Wry>::new()
        .commands(collect_commands![
            load_workout,
            list_workouts_cmd,
            flatten_workout_cmd,
            scan_devices,
            connect_trainer,
            connect_hrm,
            disconnect_trainer,
            disconnect_hrm,
            connect_controller,
            disconnect_controller,
            retry_reconnect,
            set_target_power,
            sim_available,
            sim_drop_device,
            sim_restore_device,
            sim_set_pedaling,
            get_settings,
            update_settings,
            start_session,
            pause_session,
            resume_session,
            stop_session,
            skip_block,
            report_aero,
            get_session_snapshot,
            list_sessions,
            list_sessions_for_workout,
            get_session,
            delete_session,
            export_session_tcx,
            strava_status,
            strava_connect,
            strava_disconnect,
            strava_set_auto_upload,
            get_known_devices,
            save_known_device,
            set_auto_connect,
            upload_session_to_strava,
            list_plans,
            get_plan,
            create_plan,
            update_plan,
            set_plan_archived,
            delete_plan,
            get_plan_weeks,
            create_plan_entry,
            update_plan_entry,
            delete_plan_entry,
            link_plan_entry_session_cmd,
        ])
        .typ::<crate::ble::BleMetrics>()
        .typ::<crate::ble::BleError>()
        .typ::<crate::ble::BleReconnect>()
        // `controller_button` payload; `controller_disconnected` carries a bare ControllerSide
        // and means every button of that side is released.
        .typ::<crate::ble::ControllerButtonEvent>()
        .typ::<crate::session::SessionMetrics>()
        // The frontend has always treated i64/u32 ids and counters as plain `number`
        // (session ids, athlete ids, durations). Emit `number` instead of `bigint` so
        // the generated bindings match the existing call sites and JSON round-trips.
        .dangerously_cast_bigints_to_number()
        // Throw, not Result-object wrapping: call sites keep the promise-rejection
        // semantics the whole frontend is written against (try/catch + toMessage).
        .error_handling(tauri_specta::ErrorHandlingMode::Throw)
        // Unified serde mode: without it, types whose serialize and deserialize JSON
        // shapes differ (e.g. skip_serializing_if fields) are split into two exported
        // types, which nothing in this frontend needs.
        .disable_serde_phases()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let specta = specta_builder();
    // Keep src/lib/bindings.ts in lock-step with the Rust bridge during development:
    // every `pnpm tauri dev` run rewrites it, so a changed command signature or shared
    // type surfaces immediately as a TypeScript error in the frontend.
    #[cfg(debug_assertions)]
    export_typescript_bindings();
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(specta.invoke_handler())
        .setup(|app| {
            let log_dir = app.path().app_log_dir().expect("no app log dir");
            std::fs::create_dir_all(&log_dir).expect("failed to create log dir");
            let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
            let file_appender =
                tracing_appender::rolling::never(&log_dir, format!("opencycling_{stamp}.log"));
            tracing_subscriber::registry()
                .with(
                    EnvFilter::builder()
                        .with_default_directive(LevelFilter::INFO.into())
                        .from_env_lossy(),
                )
                .with(fmt::layer())
                .with(fmt::layer().with_ansi(false).with_writer(file_appender))
                .init();
            tracing::info!("logging to {}", log_dir.display());

            let (ble_metrics_tx, ble_metrics_rx) = tokio::sync::mpsc::channel::<BleMetrics>(8);
            // Critical BLE lifecycle events (trainer lost/reconnected). Mirror of the
            // metrics channel but sent with send().await so they are never dropped.
            let (ble_event_tx, ble_event_rx) = tokio::sync::mpsc::channel::<BleEvent>(16);
            let sim = sim::enabled_from_env();
            sim::set_enabled(sim);
            let ble_handle = tauri::async_runtime::block_on(BleActorHandle::spawn(
                app.handle().clone(),
                ble_metrics_tx,
                ble_event_tx,
                sim,
            ))
            .expect("BLE init failed");
            let app_data_dir = app.path().app_data_dir().expect("no app data dir");
            std::fs::create_dir_all(&app_data_dir).expect("failed to create app data dir");
            // Sim sessions pollute history otherwise; recording itself stays part of the
            // tested flow (TSS, history, TCX export).
            let db_file = if sim { "opencycling-sim.db" } else { DB_FILE };
            let db_path = app_data_dir.join(db_file).to_string_lossy().to_string();
            let db_handle = tauri::async_runtime::block_on(DbActorHandle::spawn(db_path))
                .expect("DB init failed");
            let session_handle = tauri::async_runtime::block_on(SessionActorHandle::spawn(
                app.handle().clone(),
                ble_handle.clone(),
                ble_metrics_rx,
                ble_event_rx,
                db_handle.clone(),
            ));
            app.manage(ble_handle);
            app.manage(session_handle);
            app.manage(db_handle);
            Ok(())
        })
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

/// Writes the generated TypeScript bindings (commands + shared types) to
/// `src/lib/bindings.ts` at the repo root, resolved from this crate's manifest dir so
/// it works regardless of the current working directory. Called on startup in debug
/// builds (see `run()`) and by the `export_bindings` bin target for one-shot
/// regeneration (`cargo run --bin export_bindings`).
///
/// Not a `#[test]`: instantiating the Wry-typed builder inside a test executable links
/// the WebView GUI stack, which fails to load without the Windows manifest that
/// tauri-build only embeds into bin targets (STATUS_ENTRYPOINT_NOT_FOUND).
pub fn export_typescript_bindings() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../src/lib/bindings.ts");
    specta_builder()
        .export(specta_typescript::Typescript::default(), path)
        .expect("failed to export TypeScript bindings");
    // println, not tracing: this runs before the tracing subscriber is initialized
    // (debug startup) or without one at all (the export_bindings bin).
    println!("exported TypeScript bindings to {path}");
}
