// The two writers of the full-screen flag: what each sets, and what each
// leaves alone. The flag is view state the browser owns — nothing on the
// server knows it — so these are the whole of its behaviour.

import { describe, it, expect } from 'vitest';
import { closeFullscreen, openFullscreen } from './fullscreen';
import { createStore } from '../store/store';

/** Awaits the microtask a store write needs before it can be read back. */
async function settled(): Promise<void> {
  await Promise.resolve();
}

describe('openFullscreen', () => {
  it('sets the flag', async () => {
    // Given a fresh store, out of the mode.
    const store = createStore();

    // When entering full-screen.
    openFullscreen(store);
    await settled();

    // Then the flag is set.
    expect(store.state.fullscreen).toBe(true);
  });

  it('touches nothing else in the store', async () => {
    // Given a store with a draft, an open dash, and a session.
    const store = createStore();
    store.set((s) => {
      s.draft = 'unsent text';
      s.dashOpen = true;
      s.sessionId = 's1';
    });
    await settled();

    // When entering full-screen.
    openFullscreen(store);
    await settled();

    // Then each of those is exactly as it was.
    expect(store.state.draft).toBe('unsent text');
    expect(store.state.dashOpen).toBe(true);
    expect(store.state.sessionId).toBe('s1');
  });

  it('is idempotent while the mode is already on', async () => {
    // Given the mode already on, and a snapshot of the whole state.
    const store = createStore();
    openFullscreen(store);
    await settled();
    const before = JSON.stringify(store.state);

    // When entering again.
    openFullscreen(store);
    await settled();

    // Then nothing in the store moved.
    expect(JSON.stringify(store.state)).toBe(before);
  });
});

describe('closeFullscreen', () => {
  it('clears the flag', async () => {
    // Given the mode on.
    const store = createStore();
    openFullscreen(store);
    await settled();

    // When leaving full-screen.
    closeFullscreen(store);
    await settled();

    // Then the flag is cleared.
    expect(store.state.fullscreen).toBe(false);
  });

  it('is idempotent while the mode is already off', async () => {
    // Given the mode off, and a snapshot of the whole state.
    const store = createStore();
    await settled();
    const before = JSON.stringify(store.state);

    // When leaving while already out.
    closeFullscreen(store);
    await settled();

    // Then nothing in the store moved.
    expect(JSON.stringify(store.state)).toBe(before);
  });
});
