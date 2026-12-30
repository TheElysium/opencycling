import { describe, it, expect } from 'vitest';
import { pickUnits, pressedAfter } from './controller';
import type { ControllerButton, DeviceInfo } from './bindings';

function dev(id: string, controller: DeviceInfo['controller'], kind: DeviceInfo['kind'] = null): DeviceInfo {
  return { id, name: `dev-${id}`, kind, controller };
}

describe('pickUnits', () => {
  it('finds the left and right unit among unrelated devices', () => {
    const devices = [dev('t', null, 'Trainer'), dev('r', 'Right'), dev('h', null, 'Hrm'), dev('l', 'Left')];
    const units = pickUnits(devices);
    expect(units.Left?.id).toBe('l');
    expect(units.Right?.id).toBe('r');
  });

  it('leaves a side out when its unit was not seen', () => {
    const units = pickUnits([dev('r', 'Right')]);
    expect(units.Left).toBeUndefined();
    expect(units.Right?.id).toBe('r');
  });

  it('returns nothing when no controller is present', () => {
    expect(pickUnits([dev('t', null, 'Trainer')])).toEqual({});
  });

  it('keeps the first unit when a side is advertised twice', () => {
    const units = pickUnits([dev('first', 'Left'), dev('second', 'Left')]);
    expect(units.Left?.id).toBe('first');
  });
});

describe('pressedAfter', () => {
  it('adds a pressed button', () => {
    expect(pressedAfter([], { button: 'A', pressed: true })).toEqual(['A']);
  });

  it('does not duplicate a button that is pressed again', () => {
    expect(pressedAfter(['A'], { button: 'A', pressed: true })).toEqual(['A']);
  });

  it('removes a released button and keeps the others', () => {
    expect(pressedAfter(['A', 'B'], { button: 'A', pressed: false })).toEqual(['B']);
  });

  it('ignores the release of a button that was not held', () => {
    expect(pressedAfter(['A'], { button: 'Z', pressed: false })).toEqual(['A']);
  });

  it('does not mutate its input', () => {
    const held = Object.freeze(['A' as ControllerButton]) as ControllerButton[];
    expect(pressedAfter(held, { button: 'B', pressed: true })).toEqual(['A', 'B']);
    expect(held).toEqual(['A']);
  });
});
