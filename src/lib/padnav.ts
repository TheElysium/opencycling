import type { ControllerButton } from './bindings';
import { navActionFor, nextByDirection, pageHref, type Direction } from './nav';

// Thin DOM glue around the pure logic in nav.ts: not unit-tested, exercised by hand.

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

export type PadNavHost = { hrefs: string[]; go: (href: string) => void };

const openModal = () => document.querySelector<HTMLElement>('[aria-modal="true"]');

function focusables(root: ParentNode): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
    (el) => el.getClientRects().length > 0 && getComputedStyle(el).visibility !== 'hidden',
  );
}

// With a modal open, navigation is confined to it so focus cannot reach the page behind.
function scopeElements(): HTMLElement[] {
  return focusables(openModal() ?? document);
}

// First focus prefers the page content over the sidebar, unless a modal is open.
function focusFirst(): void {
  const root = openModal() ?? document.querySelector('main') ?? document;
  (focusables(root)[0] ?? scopeElements()[0])?.focus();
}

function moveFocus(dir: Direction): void {
  const elements = scopeElements();
  const current = elements.find((el) => el === document.activeElement);
  if (!current) return focusFirst();
  const others = elements.filter((el) => el !== current);
  const index = nextByDirection(
    current.getBoundingClientRect(),
    others.map((el) => el.getBoundingClientRect()),
    dir,
  );
  if (index !== null) others[index].focus();
}

function activate(): void {
  const active = document.activeElement;
  if (active instanceof HTMLElement && scopeElements().includes(active)) active.click();
  else focusFirst();
}

// Escape closes an open modal (components listen for it). Without one, go back a page,
// except on the session screen where a stray press must not abandon a running workout.
function goBack(): void {
  const modal = openModal();
  if (modal) {
    modal.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  } else if (window.location.pathname !== '/session') {
    window.history.back();
  }
}

// Marks controller navigation as the active input method so the focus ring shows even
// after a mouse click (programmatic focus does not always trigger :focus-visible).
export function installPadNavReset(): () => void {
  const reset = () => delete document.documentElement.dataset.padNav;
  window.addEventListener('pointerdown', reset);
  return () => window.removeEventListener('pointerdown', reset);
}

export function handlePad(button: ControllerButton, host: PadNavHost): void {
  // The Click keeps sending while another app is in front: do not navigate a hidden window.
  if (!document.hasFocus()) return;
  const action = navActionFor(button);
  if (!action) return;
  document.documentElement.dataset.padNav = '';
  switch (action.kind) {
    case 'move':
      return moveFocus(action.dir);
    case 'activate':
      return activate();
    case 'back':
      return goBack();
    case 'page': {
      if (openModal()) return;
      const href = pageHref(host.hrefs, window.location.pathname, action.step);
      if (href) host.go(href);
    }
  }
}
