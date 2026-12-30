//! Zwift Click V2 connection handling for the BleActor. Protocol parsing lives in
//! `ble/zwift.rs`; this file only owns the I/O (handshake, notification task, teardown).

use crate::ble::types::{
    BleActor, ConnectedController, ControllerButtonEvent, ParsedNotifications,
};
use crate::ble::zwift::{
    ButtonTracker, ControllerButton, ControllerSide, RIDE_ON, ZWIFT_COMPANY_ID,
    parse_controller_message, side_from_manufacturer_data,
};
use crate::errors::AppError;
use btleplug::api::{Characteristic, Peripheral as _, ValueNotification, WriteType};
use btleplug::platform::{self, PeripheralId};
use futures::StreamExt;
use std::collections::HashMap;
use tauri::{Emitter, Runtime};
use tokio::sync::mpsc::Sender as MpscSender;
use tokio::sync::oneshot::Sender;
use tracing::{debug, error, info};
use uuid::Uuid;

const ZWIFT_ASYNC: Uuid = Uuid::from_u128(0x00000002_19ca_4651_86e5_fa29dcdd09d1);
const ZWIFT_SYNC_RX: Uuid = Uuid::from_u128(0x00000003_19ca_4651_86e5_fa29dcdd09d1);
const ZWIFT_SYNC_TX: Uuid = Uuid::from_u128(0x00000004_19ca_4651_86e5_fa29dcdd09d1);

/// Identify a Click V2 unit during a scan. Logs the raw Zwift manufacturer payload
/// of every Zwift device so the unconfirmed device-type bytes can be checked on hardware.
pub(super) fn detect_controller(
    name: &str,
    manufacturer_data: &HashMap<u16, Vec<u8>>,
) -> Option<ControllerSide> {
    let raw = manufacturer_data.get(&ZWIFT_COMPANY_ID)?;
    let side = side_from_manufacturer_data(manufacturer_data);
    debug!("zwift advert from {name}: payload {raw:02x?} -> {side:?}");
    side
}

impl<R: Runtime> BleActor<R> {
    pub(super) async fn handle_connect_controller(
        &mut self,
        device_id: String,
        reply: Sender<Result<(), AppError>>,
    ) {
        let result = self.do_connect_controller(device_id).await;
        if let Err(ref e) = result {
            error!("connect_controller failed: {e}");
        }
        let _ = reply.send(result);
    }

    async fn do_connect_controller(&mut self, device_id: String) -> Result<(), AppError> {
        info!("connecting zwift controller: {device_id}");
        let peripheral = self.connect_peripheral(device_id, ZWIFT_ASYNC).await?;
        match self.start_controller(&peripheral).await {
            Ok(connected) => {
                info!("zwift controller connected ({:?})", connected.side);
                self.replace_controller(connected).await;
                Ok(())
            }
            Err(e) => {
                let _ = peripheral.disconnect().await;
                Err(e)
            }
        }
    }

    // Identify the unit, then open the indication channel and say RideOn. The
    // notification stream is taken before the write so the reply cannot be missed.
    async fn start_controller(
        &self,
        peripheral: &platform::Peripheral,
    ) -> Result<ConnectedController, AppError> {
        let side = controller_side(peripheral).await?;
        let sync_tx = find_characteristic(peripheral, ZWIFT_SYNC_TX)?;
        let sync_rx = find_characteristic(peripheral, ZWIFT_SYNC_RX)?;
        peripheral
            .subscribe(&sync_tx)
            .await
            .map_err(|e| AppError::BLEConnectError(e.to_string()))?;
        let stream = peripheral
            .notifications()
            .await
            .map_err(|e| AppError::BLEConnectError(e.to_string()))?;
        let task = tokio::spawn(forward_keypad(side, stream, self.notif_tx.clone()));
        peripheral
            .write(&sync_rx, &RIDE_ON, WriteType::WithoutResponse)
            .await
            .map_err(|e| {
                task.abort();
                AppError::BLECommandError(e.to_string())
            })?;
        Ok(ConnectedController {
            side,
            peripheral: peripheral.clone(),
            task: task.abort_handle(),
        })
    }

    pub(super) async fn handle_disconnect_controller(
        &mut self,
        side: ControllerSide,
        reply: Sender<Result<(), AppError>>,
    ) {
        info!("disconnecting zwift controller {side:?} (user request)");
        self.drop_controller(side).await;
        let _ = reply.send(Ok(()));
    }

    // One live unit per side: a new connection replaces the old entry. The old link is
    // only closed when it is a different peripheral, otherwise we would hang up the
    // connection we just opened (reconnecting the same unit).
    async fn replace_controller(&mut self, new: ConnectedController) {
        if let Some(index) = self.controllers.iter().position(|c| c.side == new.side) {
            let old = self.controllers.remove(index);
            old.task.abort();
            if old.peripheral.id() != new.peripheral.id() {
                let _ = old.peripheral.disconnect().await;
            }
        }
        self.controllers.push(new);
    }

    // Stop the notification task and disconnect (best effort) the unit on `side`, if any.
    async fn drop_controller(&mut self, side: ControllerSide) {
        let Some(index) = self.controllers.iter().position(|c| c.side == side) else {
            return;
        };
        let controller = self.controllers.remove(index);
        controller.task.abort();
        if let Err(e) = controller.peripheral.disconnect().await {
            error!("zwift controller {side:?} disconnect failed (best effort): {e}");
        }
    }

    /// Handle an adapter-level disconnect. Returns true when `id` belongs to a controller
    /// (so the caller stops looking), including a stale event for a still-live link.
    pub(super) async fn handle_controller_disconnected(&mut self, id: &PeripheralId) -> bool {
        let Some(index) = self
            .controllers
            .iter()
            .position(|c| c.peripheral.id() == *id)
        else {
            return false;
        };
        // WinRT repeats DeviceDisconnected, even after a reconnect: trust is_connected().
        if self.controllers[index]
            .peripheral
            .is_connected()
            .await
            .unwrap_or(false)
        {
            info!("ignoring stale DeviceDisconnected for still-connected controller");
            return true;
        }
        let controller = self.controllers.remove(index);
        controller.task.abort();
        info!("zwift controller {:?} disconnected", controller.side);
        // The frontend must treat this as a release of every button on that side:
        // an aborted task cannot report the edge itself.
        let _ = self
            .app_handle
            .emit("controller_disconnected", controller.side);
        true
    }
}

async fn controller_side(peripheral: &platform::Peripheral) -> Result<ControllerSide, AppError> {
    let properties = peripheral
        .properties()
        .await
        .map_err(|e| AppError::BLEConnectError(e.to_string()))?;
    properties
        .and_then(|p| side_from_manufacturer_data(&p.manufacturer_data))
        .ok_or_else(|| {
            AppError::BLEConnectError("Not a Zwift Click V2 unit (left or right)".to_string())
        })
}

fn find_characteristic(
    peripheral: &platform::Peripheral,
    uuid: Uuid,
) -> Result<Characteristic, AppError> {
    peripheral
        .characteristics()
        .into_iter()
        .find(|c| c.uuid == uuid)
        .ok_or_else(|| AppError::CharacteristicNotFound(uuid.to_string()))
}

// Owns the stream and the edge tracker: the unit repeats its pressed set while a
// button is held, the frontend only wants press/release edges. Edges use `send().await`
// (not try_send) because a dropped release would leave a button stuck down.
async fn forward_keypad<S>(side: ControllerSide, mut stream: S, tx: MpscSender<ParsedNotifications>)
where
    S: futures::Stream<Item = ValueNotification> + Unpin,
{
    let mut tracker = ButtonTracker::default();
    while let Some(notification) = stream.next().await {
        if notification.uuid != ZWIFT_ASYNC && notification.uuid != ZWIFT_SYNC_TX {
            continue;
        }
        match parse_controller_message(side, &notification.value) {
            Ok(Some(pressed)) => {
                let edges = tracker.update(&pressed);
                if !edges.is_empty() {
                    debug!("zwift {side:?} {:02x?} -> {edges:?}", notification.value);
                }
                send_edges(&tx, side, edges).await;
            }
            Ok(None) => {}
            Err(error) => {
                let _ = tx.try_send(ParsedNotifications::ControllerParseError { error });
            }
        }
    }
    // Stream ended (link closed): release whatever was still held.
    send_edges(&tx, side, tracker.update(&[])).await;
}

async fn send_edges(
    tx: &MpscSender<ParsedNotifications>,
    side: ControllerSide,
    edges: Vec<(ControllerButton, bool)>,
) {
    for (button, pressed) in edges {
        let event = ControllerButtonEvent {
            side,
            button,
            pressed,
        };
        let _ = tx.send(ParsedNotifications::ControllerInput(event)).await;
    }
}
