import type { ControllerButton, ControllerSide, DeviceInfo } from './bindings';

export const SIDES: ControllerSide[] = ['Left', 'Right'];

// Buttons each physical unit carries, in on-device reading order, for the live display.
export const UNIT_BUTTONS: Record<ControllerSide, ControllerButton[]> = {
  Left: ['Up', 'Left', 'Right', 'Down', 'Minus'],
  Right: ['Y', 'Z', 'A', 'B', 'Plus'],
};

export const BUTTON_SYMBOLS: Record<ControllerButton, string> = {
  Up: '↑',
  Down: '↓',
  Left: '←',
  Right: '→',
  Minus: '−',
  Plus: '+',
  Y: 'Y',
  Z: 'Z',
  A: 'A',
  B: 'B',
};

// First advertised unit per side wins: a duplicate is a second Click nearby, and the
// backend keeps one live connection per side anyway.
export function pickUnits(devices: DeviceInfo[]): Partial<Record<ControllerSide, DeviceInfo>> {
  const units: Partial<Record<ControllerSide, DeviceInfo>> = {};
  for (const device of devices) {
    if (device.controller && !units[device.controller]) units[device.controller] = device;
  }
  return units;
}

// Fold one `controller_button` edge into the set of buttons currently held.
export function pressedAfter(
  pressed: ControllerButton[],
  event: { button: ControllerButton; pressed: boolean },
): ControllerButton[] {
  const without = pressed.filter((b) => b !== event.button);
  return event.pressed ? [...without, event.button] : without;
}
