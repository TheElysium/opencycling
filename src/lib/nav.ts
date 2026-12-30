import type { ControllerButton } from './bindings';

export type Direction = 'up' | 'down' | 'left' | 'right';
export type Box = { left: number; top: number; right: number; bottom: number };

export type NavAction =
  | { kind: 'move'; dir: Direction }
  | { kind: 'activate' }
  | { kind: 'back' }
  | { kind: 'page'; step: 1 | -1 };

const MOVES: Partial<Record<ControllerButton, Direction>> = {
  Up: 'up',
  Down: 'down',
  Left: 'left',
  Right: 'right',
};

// The agreed mapping: D-pad moves focus, A confirms, B goes back, Plus/Minus switch
// sidebar page. Y and Z are free (reserved for later features).
export function navActionFor(button: ControllerButton): NavAction | null {
  const dir = MOVES[button];
  if (dir) return { kind: 'move', dir };
  if (button === 'A') return { kind: 'activate' };
  if (button === 'B') return { kind: 'back' };
  if (button === 'Plus') return { kind: 'page', step: 1 };
  if (button === 'Minus') return { kind: 'page', step: -1 };
  return null;
}

const center = (b: Box) => ({ x: (b.left + b.right) / 2, y: (b.top + b.bottom) / 2 });

// Distance along the travel axis plus a doubled penalty for drifting off it, so a
// slightly farther element in the same row/column beats a nearer one in another.
function cost(from: Box, to: Box, dir: Direction): number | null {
  const a = center(from);
  const b = center(to);
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const [along, across] =
    dir === 'right' ? [dx, dy] : dir === 'left' ? [-dx, dy] : dir === 'down' ? [dy, dx] : [-dy, dx];
  return along > 0 ? along + 2 * Math.abs(across) : null;
}

// Index of the best candidate in `dir`, or null when nothing lies that way.
export function nextByDirection(from: Box, candidates: Box[], dir: Direction): number | null {
  let best: number | null = null;
  let bestCost = Infinity;
  candidates.forEach((candidate, i) => {
    const c = cost(from, candidate, dir);
    if (c !== null && c < bestCost) {
      best = i;
      bestCost = c;
    }
  });
  return best;
}

// B goes back everywhere except Home (the app root, nothing meaningful behind it) and
// the session screen, where a stray press must not abandon a running workout.
export function canGoBack(pathname: string): boolean {
  return pathname !== '/' && pathname !== '/session';
}

// Same active-page rule as the sidebar: Home is exact, other sections include sub-pages.
function sectionIndex(hrefs: string[], pathname: string): number {
  return hrefs.findIndex((h) =>
    h === '/' ? pathname === '/' : pathname === h || pathname.startsWith(h + '/'),
  );
}

// Next/previous sidebar page (wrapping), or null when the current page is not one of
// them, e.g. a running session that a stray button press must not navigate away from.
export function pageHref(hrefs: string[], pathname: string, step: 1 | -1): string | null {
  const i = sectionIndex(hrefs, pathname);
  if (i < 0) return null;
  return hrefs[(i + step + hrefs.length) % hrefs.length];
}
