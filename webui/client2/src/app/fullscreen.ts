// Full-screen transcript mode: the transcript fills the viewport and every
// other control — the rail, the title bar, the status bar, the session
// status row, the composer, the two jump buttons — is out of the layout.
// For a phone turned to landscape, to read a long reply with nothing else
// on screen.
//
// The flag is view state the browser owns and nothing else: the server is
// told nothing on either edge, nothing persists it, and no snapshot or
// frame arm resets it — which is what lets the mode survive a session
// switch and a reconnect. This file is the one place the flag is written.

import type { ClientStore } from '../store/store';

/**
 * Enters full-screen transcript mode. The chrome leaves the layout and the
 * transcript's row takes the whole column; the transcript itself never
 * moves, so its scroll position and open thinking entries stay.
 */
export function openFullscreen(store: ClientStore): void {
  if (store.state.fullscreen) return;
  store.set((s) => {
    s.fullscreen = true;
  });
}

/** Leaves full-screen transcript mode; the page returns as it was. */
export function closeFullscreen(store: ClientStore): void {
  if (!store.state.fullscreen) return;
  store.set((s) => {
    s.fullscreen = false;
  });
}
