import { commands } from './bindings';
import type { ControllerButton, ControllerButtonEvent, ControllerSide, DeviceInfo } from './bindings';
import type { DeviceStatus } from './ble.svelte';
import { SIDES, pickUnits, pressedAfter } from './controller';
import { toMessage } from '#lib/format';

export type Unit = {
  id: string | null;
  name: string | null;
  status: DeviceStatus;
  pressed: ControllerButton[];
  lastPressed: ControllerButton | null;
};

const emptyUnit = (): Unit => ({ id: null, name: null, status: 'scanning', pressed: [], lastPressed: null });

// Zwift Click V2 state: two independent units (left/right) shown on one Home card.
// Status values are shared with the trainer/HRM cards so the UI reads the same.
class ControllerState {
  Left = $state<Unit>(emptyUnit());
  Right = $state<Unit>(emptyUnit());
  error = $state<string | null>(null);

  unit(side: ControllerSide): Unit {
    return side === 'Left' ? this.Left : this.Right;
  }

  // Connected units keep their state across a rescan; the rest go back to "scanning".
  beginScan(): void {
    this.error = null;
    for (const side of SIDES) {
      const unit = this.unit(side);
      if (unit.status === 'connected') continue;
      Object.assign(unit, emptyUnit());
    }
  }

  applyScan(devices: DeviceInfo[]): void {
    const found = pickUnits(devices);
    for (const side of SIDES) {
      const unit = this.unit(side);
      if (unit.status === 'connected') continue;
      const device = found[side];
      unit.id = device?.id ?? null;
      unit.name = device?.name ?? null;
      unit.status = device ? 'detected' : 'not_found';
    }
  }

  // Connects every detected unit; one failing never blocks the other.
  async connectAll(): Promise<void> {
    this.error = null;
    await Promise.all(SIDES.filter((s) => this.unit(s).status === 'detected').map((s) => this.#connect(s)));
  }

  async disconnectAll(): Promise<void> {
    this.error = null;
    await Promise.all(SIDES.filter((s) => this.unit(s).status === 'connected').map((s) => this.#disconnect(s)));
  }

  async #connect(side: ControllerSide): Promise<void> {
    const unit = this.unit(side);
    if (!unit.id) return;
    unit.status = 'connecting';
    try {
      await commands.connectController(unit.id);
      unit.status = 'connected';
    } catch (e) {
      unit.status = 'error';
      this.error = `${side} unit: ${toMessage(e)}`;
    }
  }

  async #disconnect(side: ControllerSide): Promise<void> {
    const unit = this.unit(side);
    try {
      await commands.disconnectController(side);
    } catch (e) {
      this.error = `${side} unit: ${toMessage(e)}`;
      return;
    }
    Object.assign(unit, emptyUnit(), { status: 'disconnected' satisfies DeviceStatus });
  }

  ingestButton(event: ControllerButtonEvent): void {
    const unit = this.unit(event.side);
    unit.pressed = pressedAfter(unit.pressed, event);
    if (event.pressed) unit.lastPressed = event.button;
  }

  // `controller_disconnected` also means every button of that side is released.
  markDisconnected(side: ControllerSide): void {
    const unit = this.unit(side);
    unit.status = 'disconnected';
    unit.pressed = [];
  }
}

export const controllers = new ControllerState();
