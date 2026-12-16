import { commands } from './bindings';
import type { BleMetrics, DeviceKind } from './bindings';
import { toMessage } from '#lib/format';

// Generated from the Rust types (src-tauri/src/ble/types.rs).
export type { BleMetrics, DeviceKind } from './bindings';

export type DeviceStatus = 'scanning' | 'not_found' | 'detected' | 'connecting' | 'connected' | 'disconnected' | 'error';

// Wire status of the backend `ble_reconnect` event.
export type ReconnectStatus = 'reconnecting' | 'reconnected' | 'failed';
// Live reconnect state per device; `null` when no reconnection is in flight.
export type ReconnectState = { status: ReconnectStatus; attempt: number } | null;

// Lowercase `device` field of the `ble_reconnect` / `ble_disconnected` events.
// Internally the store speaks `DeviceKind`; convert at the event boundary.
export type DeviceWire = 'trainer' | 'hrm' | 'cadence';
const KIND_FROM_WIRE: Record<DeviceWire, DeviceKind> = {
  trainer: 'Trainer',
  hrm: 'Hrm',
  cadence: 'Cadence',
};
export function kindFromWire(device: DeviceWire): DeviceKind {
  return KIND_FROM_WIRE[device];
}

// How long the "reconnected" success state lingers before the affordance clears.
const RECONNECTED_LINGER_MS = 1800;

class BleState {
  trainerStatus = $state<DeviceStatus>('scanning');
  hrmStatus     = $state<DeviceStatus>('scanning');
  cadenceStatus = $state<DeviceStatus>('scanning');
  trainerName   = $state<string | null>(null);
  hrmName       = $state<string | null>(null);
  cadenceName   = $state<string | null>(null);
  metrics       = $state<BleMetrics | null>(null);
  trainerError  = $state<string | null>(null);
  hrmError      = $state<string | null>(null);
  cadenceError  = $state<string | null>(null);

  // Reconnect affordance state. The trainer drives a blocking modal (session page);
  // the HRM and the cadence sensor only drive inline, non-blocking feedback.
  trainerReconnect = $state<ReconnectState>(null);
  hrmReconnect     = $state<ReconnectState>(null);
  cadenceReconnect = $state<ReconnectState>(null);

  // Pending timer that clears the "reconnected" success state after a short linger.
  #trainerClearTimer: ReturnType<typeof setTimeout> | null = null;
  #hrmClearTimer:     ReturnType<typeof setTimeout> | null = null;
  #cadenceClearTimer: ReturnType<typeof setTimeout> | null = null;

  markDisconnected(kind: DeviceKind): void {
    this.setStatus(kind, 'disconnected');
    if (!this.metrics) return;
    // Cadence is not cleared for the sensor: the trainer may still report it, and the
    // next `ble_metrics` tick carries the right value either way.
    if (kind === 'Trainer') this.metrics = { ...this.metrics, power_w: null, cadence_rpm: null };
    else if (kind === 'Hrm') this.metrics = { ...this.metrics, hr_bpm: null };
  }

  statusOf(kind: DeviceKind): DeviceStatus {
    if (kind === 'Trainer') return this.trainerStatus;
    return kind === 'Hrm' ? this.hrmStatus : this.cadenceStatus;
  }

  nameOf(kind: DeviceKind): string | null {
    if (kind === 'Trainer') return this.trainerName;
    return kind === 'Hrm' ? this.hrmName : this.cadenceName;
  }

  setStatus(kind: DeviceKind, status: DeviceStatus): void {
    if (kind === 'Trainer')   this.trainerStatus = status;
    else if (kind === 'Hrm')  this.hrmStatus = status;
    else                      this.cadenceStatus = status;
  }

  setName(kind: DeviceKind, name: string | null): void {
    if (kind === 'Trainer')   this.trainerName = name;
    else if (kind === 'Hrm')  this.hrmName = name;
    else                      this.cadenceName = name;
  }

  setError(kind: DeviceKind, message: string | null): void {
    if (kind === 'Trainer')   this.trainerError = message;
    else if (kind === 'Hrm')  this.hrmError = message;
    else                      this.cadenceError = message;
  }

  // Single ingress for the `ble_reconnect` event. Keeps the affordance state and the
  // connection dots coherent, and auto-clears the success state after a brief linger.
  applyReconnect(kind: DeviceKind, status: ReconnectStatus, attempt?: number): void {
    this.#clearTimer(kind);
    this.#setReconnect(kind, { status, attempt: attempt ?? 0 });
    if (status === 'reconnecting') this.setStatus(kind, 'connecting');
    else if (status === 'reconnected') {
      this.setStatus(kind, 'connected');
      this.setError(kind, null);
      this.#setTimer(kind, setTimeout(() => this.#setReconnect(kind, null), RECONNECTED_LINGER_MS));
    } else if (status === 'failed') this.setStatus(kind, 'error');
  }

  // The disconnect arrives slightly before the first `reconnecting` event; show the
  // affordance immediately so there is no blank gap.
  markReconnecting(kind: DeviceKind): void {
    this.applyReconnect(kind, 'reconnecting', 0);
  }

  async retryReconnect(kind: DeviceKind): Promise<void> {
    this.applyReconnect(kind, 'reconnecting', 0);
    await commands.retryReconnect(kind);
  }

  // Clear the reconnect affordance for a device (e.g. when the user stops the session
  // from the failed-reconnect modal).
  clearReconnect(kind: DeviceKind): void {
    this.#clearTimer(kind);
    this.#setReconnect(kind, null);
  }

  // --- per-device field accessors: keep the `$state` fields out of the logic ---
  #setReconnect(kind: DeviceKind, value: ReconnectState): void {
    if (kind === 'Trainer')   this.trainerReconnect = value;
    else if (kind === 'Hrm')  this.hrmReconnect = value;
    else                      this.cadenceReconnect = value;
  }
  #setTimer(kind: DeviceKind, timer: ReturnType<typeof setTimeout> | null): void {
    if (kind === 'Trainer')   this.#trainerClearTimer = timer;
    else if (kind === 'Hrm')  this.#hrmClearTimer = timer;
    else                      this.#cadenceClearTimer = timer;
  }
  #clearTimer(kind: DeviceKind): void {
    let timer = this.#cadenceClearTimer;
    if (kind === 'Trainer')  timer = this.#trainerClearTimer;
    else if (kind === 'Hrm') timer = this.#hrmClearTimer;
    if (timer) clearTimeout(timer);
    this.#setTimer(kind, null);
  }
}

export const ble = new BleState();

const DISCONNECT_COMMANDS: Record<DeviceKind, () => Promise<null>> = {
  Trainer: () => commands.disconnectTrainer(),
  Hrm: () => commands.disconnectHrm(),
  Cadence: () => commands.disconnectCadence(),
};

export async function disconnectDevice(kind: DeviceKind): Promise<void> {
  // The backend actually tears the device down (aborts the notif task, drops the
  // retained id so auto-reconnect cannot resurrect it). Only reset the store once it
  // resolves; on failure (e.g. trainer blocked during an active session) keep the
  // connected state and surface the error. The backend does not emit `ble_disconnected`
  // for a manual disconnect, so we update the store here.
  try {
    await DISCONNECT_COMMANDS[kind]();
  } catch (e) {
    ble.setError(kind, toMessage(e));
    return;
  }
  ble.markDisconnected(kind);
  ble.setName(kind, null);
  ble.setError(kind, null);
}
