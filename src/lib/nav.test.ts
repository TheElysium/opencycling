import { describe, it, expect } from 'vitest';
import { canGoBack, navActionFor, nextByDirection, pageHref, type Box } from './nav';

function box(left: number, top: number, w = 100, h = 40): Box {
  return { left, top, right: left + w, bottom: top + h };
}

describe('navActionFor', () => {
  it('maps the D-pad to focus moves', () => {
    expect(navActionFor('Up')).toEqual({ kind: 'move', dir: 'up' });
    expect(navActionFor('Down')).toEqual({ kind: 'move', dir: 'down' });
    expect(navActionFor('Left')).toEqual({ kind: 'move', dir: 'left' });
    expect(navActionFor('Right')).toEqual({ kind: 'move', dir: 'right' });
  });

  it('maps A to activate and B to back', () => {
    expect(navActionFor('A')).toEqual({ kind: 'activate' });
    expect(navActionFor('B')).toEqual({ kind: 'back' });
  });

  it('maps Plus and Minus to the next and previous page', () => {
    expect(navActionFor('Plus')).toEqual({ kind: 'page', step: 1 });
    expect(navActionFor('Minus')).toEqual({ kind: 'page', step: -1 });
  });

  it('leaves Y and Z unassigned', () => {
    expect(navActionFor('Y')).toBeNull();
    expect(navActionFor('Z')).toBeNull();
  });
});

describe('nextByDirection', () => {
  const from = box(100, 100);

  it('picks the nearest element in the requested direction', () => {
    const candidates = [box(400, 100), box(220, 100), box(0, 100)];
    expect(nextByDirection(from, candidates, 'right')).toBe(1);
    expect(nextByDirection(from, candidates, 'left')).toBe(2);
  });

  it('goes down to the row below and up to the row above', () => {
    const candidates = [box(100, 20), box(100, 180), box(100, 300)];
    expect(nextByDirection(from, candidates, 'down')).toBe(1);
    expect(nextByDirection(from, candidates, 'up')).toBe(0);
  });

  it('prefers an aligned element over a closer one that is far off-axis', () => {
    // Right of `from`: a button in the same row, and a nearer-in-x one two rows down.
    const sameRow = box(260, 100);
    const offRow = box(210, 400);
    expect(nextByDirection(from, [offRow, sameRow], 'right')).toBe(1);
  });

  it('returns null when nothing lies in that direction', () => {
    expect(nextByDirection(from, [box(100, 300)], 'up')).toBeNull();
    expect(nextByDirection(from, [], 'right')).toBeNull();
  });

  it('never selects the element itself', () => {
    expect(nextByDirection(from, [from], 'right')).toBeNull();
  });
});

describe('canGoBack', () => {
  it('allows going back from ordinary pages and sub-pages', () => {
    expect(canGoBack('/workouts')).toBe(true);
    expect(canGoBack('/history/12')).toBe(true);
  });

  it('does not go back from Home, the app root', () => {
    expect(canGoBack('/')).toBe(false);
  });

  it('does not leave a running session', () => {
    expect(canGoBack('/session')).toBe(false);
  });
});

describe('pageHref', () => {
  const hrefs = ['/', '/workouts', '/plans', '/history', '/settings'];

  it('steps forward and backward', () => {
    expect(pageHref(hrefs, '/workouts', 1)).toBe('/plans');
    expect(pageHref(hrefs, '/workouts', -1)).toBe('/');
  });

  it('wraps around at both ends', () => {
    expect(pageHref(hrefs, '/settings', 1)).toBe('/');
    expect(pageHref(hrefs, '/', -1)).toBe('/settings');
  });

  it('treats sub-pages as their section', () => {
    expect(pageHref(hrefs, '/workouts/detail', 1)).toBe('/plans');
    expect(pageHref(hrefs, '/history/12', -1)).toBe('/plans');
  });

  it('matches Home only on the root path', () => {
    expect(pageHref(hrefs, '/', 1)).toBe('/workouts');
  });

  it('does nothing outside the sidebar pages (e.g. a running session)', () => {
    expect(pageHref(hrefs, '/session', 1)).toBeNull();
  });
});
