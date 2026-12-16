use crate::errors::AppError;
use btleplug::api::Characteristic;
use btleplug::platform::{Adapter, Manager, Peripheral};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::sync::Arc;
use std::time::Instant;
use tauri::{AppHandle, Runtime};
use tokio::sync::mpsc::{Receiver, Sender};
use tokio::sync::{Mutex, oneshot};
use tokio::task::AbortHandle;

#[derive(Serialize, Clone, Type)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub kind: Option<DeviceKind>,
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Type)]
pub enum DeviceKind {
    Trainer,
    Hrm,
    /// External cadence sensor (BLE Cycling Speed and Cadence profile).
    Cadence,
}

impl DeviceKind {
    /// Lowercase wire label used in the `ble_reconnect` / `ble_disconnected` events.
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceKind::Trainer => "trainer",
            DeviceKind::Hrm => "hrm",
            DeviceKind::Cadence => "cadence",
        }
    }
}

#[derive(Serialize, Clone, Type)]
pub struct BleMetrics {
    pub power_w: Option<i16>,
    pub hr_bpm: Option<u16>,
    pub cadence_rpm: Option<u16>,
}

#[derive(Serialize, Clone, Type)]
pub struct BleError {
    pub device: String,
    pub message: String,
}

/// Structured payload for the `ble_reconnect` event. `attempt` is only meaningful
/// while `status == "reconnecting"`.
#[derive(Serialize, Clone, Type)]
pub struct BleReconnect {
    pub device: String,
    pub status: String, // "reconnecting" | "reconnected" | "failed"
    // Serialized as an explicit null when absent (no skip_serializing_if): consumers
    // read it with `attempt ?? 0`, and a single JSON shape keeps the generated
    // TypeScript type from splitting into serialize/deserialize variants.
    pub attempt: Option<u32>,
}

/// Critical BLE lifecycle events forwarded to the SessionActor (send().await, never
/// dropped). Only the trainer participates: losing the HRM has no bearing on session
/// state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BleEvent {
    TrainerLost,
    TrainerReconnected,
}

/// Internal message: a reconnect task → the actor. The task only detects that the
/// device is reachable again; the actor owns the actual (re)connect so the tested
/// `do_connect_*` path is reused and there is no notification-loss window.
pub enum ReconnectMsg {
    Reachable { kind: DeviceKind, device_id: String },
    Failed { kind: DeviceKind },
}

// Commands sent from Tauri command handlers → BleActor over the cmd channel.
// Variants with `reply` use a oneshot channel for request-reply: the caller awaits
// the oneshot receiver while the actor processes the command, then sends back the result.
// SetTargetPower has no reply, fire-and-forget is enough for ERG writes.
pub enum BleCommand {
    Scan {
        reply: oneshot::Sender<Result<Vec<DeviceInfo>, AppError>>,
    },
    ConnectTrainer {
        device_id: String,
        reply: oneshot::Sender<Result<(), AppError>>,
    },
    ConnectHrm {
        device_id: String,
        reply: oneshot::Sender<Result<(), AppError>>,
    },
    ConnectCadence {
        device_id: String,
        reply: oneshot::Sender<Result<(), AppError>>,
    },
    SetTargetPower {
        watts: i16,
    },
    /// Manual reconnect requested from the UI (issue 17). The device id is not known
    /// to the frontend, so the actor relaunches a reconnect task for the retained
    /// `last_trainer_id` / `last_hrm_id`.
    RetryReconnect {
        kind: DeviceKind,
    },
    /// The session ended (Stop/Finished). Clears `last_target_w` so the ERG keep-alive
    /// cannot push a stale target onto a trainer that reconnects after the session is
    /// over (issue 17).
    SessionEnded,
    /// Explicit user-initiated disconnect from the UI. Tears the device down for good:
    /// aborts its notif task, disconnects the peripheral (best effort), clears cached
    /// metrics and the retained id so auto-reconnect cannot resurrect it, and aborts any
    /// running reconnect task. For the trainer it also clears `last_target_w`.
    Disconnect {
        kind: DeviceKind,
        reply: oneshot::Sender<Result<(), AppError>>,
    },
}

pub struct BleActor<R: Runtime> {
    pub app_handle: AppHandle<R>,
    // Receives BleCommands from BleActorHandle (Tauri command handlers → actor).
    pub cmd_rx: Receiver<BleCommand>,
    // Per-device notification tasks clone notif_tx and forward parsed BLE values.
    // The actor holds notif_rx and drains it in the select! loop.
    // Two channels are needed because btleplug streams cannot be polled directly
    // inside select! while &mut self is borrowed elsewhere.
    pub notif_tx: Sender<ParsedNotifications>,
    pub notif_rx: Receiver<ParsedNotifications>,
    pub adapter: Adapter,
    pub _manager: Manager,
    pub trainer: Option<Peripheral>,
    // FTMS control-point characteristic for the connected trainer, cached at connect
    // time so send_erg / the keep-alive do not rescan characteristics() on every write.
    // Kept in lock-step with `trainer`: set together, cleared together.
    pub trainer_control_point: Option<Characteristic>,
    pub hrm: Option<Peripheral>,
    pub cadence_sensor: Option<Peripheral>,
    pub trainer_task: Option<AbortHandle>,
    pub hrm_task: Option<AbortHandle>,
    pub cadence_task: Option<AbortHandle>,
    pub last_target_w: Option<i16>, // ERG command sent to trainer (outgoing)
    // Consecutive failed ERG writes. WinRT surfaces a dropped trainer through write
    // errors long before DeviceDisconnected (and is_connected() also lags, staying true
    // ~40 s), so repeated failures are the only timely signal. After a small threshold
    // the trainer is declared lost. Reset to 0 on any successful write.
    pub consecutive_erg_failures: u32,
    pub last_power_w: Option<i16>, // actual power measured by trainer (incoming notification)
    pub last_cadence_rpm: Option<u16>,
    pub last_hr_bpm: Option<u16>,
    // Cadence from the external sensor, kept apart from `last_cadence_rpm` (the trainer's)
    // so emit_metrics can prefer the sensor while it is fresh and fall back otherwise.
    pub last_sensor_cadence_rpm: Option<u16>,
    // Timestamp of the last parsed notification per device, set when the actor drains
    // the parsed value off notif_rx. Used by emit_metrics to null out frozen values
    // once a connected-but-silent device exceeds STALE_AFTER. Reset to None whenever
    // the device is torn down so a reconnect starts fresh.
    pub last_trainer_notif: Option<Instant>,
    pub last_hrm_notif: Option<Instant>,
    pub last_cadence_notif: Option<Instant>,
    pub metrics_tx: Sender<BleMetrics>, // fan-out to SessionActor every second
    // Critical lifecycle events (trainer lost/reconnected) → SessionActor.
    pub ble_event_tx: Sender<BleEvent>,
    // Last connected device ids, retained so a manual retry can relaunch a reconnect
    // without the frontend knowing the id (issue 17).
    pub last_trainer_id: Option<String>,
    pub last_hrm_id: Option<String>,
    pub last_cadence_id: Option<String>,
    // Abort handles for the running per-device reconnect tasks. `Some` doubles as the
    // "reconnect in progress" guard against duplicate DeviceDisconnected events (18).
    pub trainer_reconnect_task: Option<AbortHandle>,
    pub hrm_reconnect_task: Option<AbortHandle>,
    pub cadence_reconnect_task: Option<AbortHandle>,
    // Reconnect tasks report reachability back through this channel.
    pub reconnect_tx: Sender<ReconnectMsg>,
    pub reconnect_rx: Receiver<ReconnectMsg>,
    // Serializes scanning between the UI-triggered scan() and the reconnect tasks so
    // one's stop_scan cannot cut the other's scan (issue 18).
    pub scan_lock: Arc<Mutex<()>>,
}

// Internal message type used on the notif channel (spawned task → actor).
// Values are already parsed; the actor just writes them into its last_* fields.
pub enum ParsedNotifications {
    TrainerData {
        power_w: Option<i16>,
        cadence_rpm: Option<u16>,
    },
    HRMData {
        hr_bpm: u16,
    },
    CadenceData {
        cadence_rpm: u16,
    },
    ParseError {
        device_kind: DeviceKind,
        error: AppError,
    },
}
