// The slow-link bookkeeping: which requests are waited on, which frames
// answer them, and when the link reads as slow.
//
// Every test drives the same two functions the page does — `markPending`
// on send, `clearPending` on a frame — against a real store, and reads back
// the one rule the banner and the modals share.

import { afterEach, beforeEach, describe, it, expect, vi } from 'vitest';
import { createStore, type ClientStore } from './store';
import { clearPending, isPending, isSlowLink, markPending, SLOW_LINK_AFTER_MS } from './pending';
import type { ClientMsg, ServerMsg } from '../protocol/protocol';

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(0);
});

afterEach(() => {
  vi.useRealTimers();
});

/** Awaits the microtask a store write needs before it can be read back. */
async function settled(): Promise<void> {
  await Promise.resolve();
}

describe('markPending', () => {
  it('stamps an answer-bearing request with when it was asked', async () => {
    // Given a page with nothing outstanding.
    const store = createStore();
    vi.setSystemTime(1_000);

    // When the page asks for the applet rows.
    markPending(store, { type: 'applet_rows', filter: '' });
    await settled();

    // Then that wait is outstanding, stamped at the time it was asked.
    expect(store.state.pending['rows:applet_rows']).toBe(1_000);
  });

  it.each([
    ['a toggle', { type: 'toggle_pin', entry_id: 'e1' } as ClientMsg],
    ['a rename', { type: 'rename', title: 'x' } as ClientMsg],
    ['a send', { type: 'send', text: 'hi', images: [], clips: [] } as ClientMsg],
    ['a theme change', { type: 'set_theme', theme: 'dark' } as ClientMsg],
  ])('does not wait on %s, which nothing answers', async (_label, msg) => {
    // Given a page with nothing outstanding.
    const store = createStore();

    // When the command leaves.
    markPending(store, msg);
    await settled();

    // Then nothing is outstanding: the wait would never end.
    expect(store.state.pending).toEqual({});
  });
});

describe('clearPending', () => {
  it('ends the wait a frame answers', async () => {
    // Given a page waiting on the applet rows.
    const store = createStore();
    markPending(store, { type: 'applet_rows', filter: '' });
    await settled();

    // When the rows arrive.
    clearPending(store, appletRows());
    await settled();

    // Then the wait is over.
    expect(store.state.pending['rows:applet_rows']).toBeUndefined();
  });

  it('ends every wait a frame answers — the header answers both hello and a switch', async () => {
    // Given a page waiting on hello and on a session switch at once.
    const store = createStore();
    markPending(store, { type: 'hello', last_entry_id: null, revision: null });
    markPending(store, { type: 'activate_session', session_id: 's2' });
    await settled();

    // When the session header lands.
    clearPending(store, sessionMeta());
    await settled();

    // Then both waits are over.
    expect(store.state.pending).toEqual({});
  });

  it('ends both a scroll-up and a hello when a page of entries lands', async () => {
    // Given a page waiting on older entries and on hello.
    const store = createStore();
    markPending(store, { type: 'more_entries', before: 'e0' });
    markPending(store, { type: 'hello', last_entry_id: null, revision: null });
    await settled();

    // When a page of entries arrives.
    clearPending(store, { type: 'entries_page', session_id: 's1', entries: [], entries_before: 0 });
    await settled();

    // Then both waits are over.
    expect(store.state.pending).toEqual({});
  });

  it('leaves a wait the frame does not answer', async () => {
    // Given a page waiting on the applet rows.
    const store = createStore();
    markPending(store, { type: 'applet_rows', filter: '' });
    await settled();

    // When an unrelated pushed frame lands.
    clearPending(store, { type: 'title', session_id: 's1', title: 'x' });
    await settled();

    // Then the applet wait is still outstanding.
    expect(store.state.pending['rows:applet_rows']).toBeDefined();
  });
});

describe('isSlowLink', () => {
  it('is false with nothing outstanding', () => {
    // Given no waits.
    // When asking at any time.
    const slow = isSlowLink({}, 10_000);

    // Then the link is not slow.
    expect(slow).toBe(false);
  });

  it('is false before a wait reaches the threshold', async () => {
    // Given a wait asked at t=0.
    const store = createStore();
    markPending(store, { type: 'applet_rows', filter: '' });
    await settled();

    // When asking just before the threshold.
    const slow = isSlowLink(store.state.pending, SLOW_LINK_AFTER_MS - 1);

    // Then the link is not slow yet.
    expect(slow).toBe(false);
  });

  it('is true once a wait reaches the threshold', async () => {
    // Given a wait asked at t=0.
    const store = createStore();
    markPending(store, { type: 'applet_rows', filter: '' });
    await settled();

    // When asking exactly at the threshold.
    const slow = isSlowLink(store.state.pending, SLOW_LINK_AFTER_MS);

    // Then the link reads as slow.
    expect(slow).toBe(true);
  });

  it('is false again once the answer lands', async () => {
    // Given a wait that has grown past the threshold.
    const store = createStore();
    markPending(store, { type: 'applet_rows', filter: '' });
    await settled();
    expect(isSlowLink(store.state.pending, SLOW_LINK_AFTER_MS + 1)).toBe(true);

    // When the answer lands.
    clearPending(store, appletRows());
    await settled();

    // Then the link no longer reads as slow.
    expect(isSlowLink(store.state.pending, SLOW_LINK_AFTER_MS + 1)).toBe(false);
  });
});

describe('isPending', () => {
  it('reports the wait the modals read', async () => {
    // Given a page that asked for the new-session options.
    const store: ClientStore = createStore();
    markPending(store, { type: 'new_session_options' });
    await settled();

    // When the modal asks whether its rows are still outstanding.
    const outstanding = isPending(store.state.pending, 'options');

    // Then they are, until the options frame lands.
    expect(outstanding).toBe(true);
  });
});

/** An `applet_rows` frame, empty. */
function appletRows(): ServerMsg {
  return { type: 'applet_rows', filter: '', serving: false, origin: '', rows: [] };
}

/** A `session_meta` frame for the store's default session. */
function sessionMeta(): ServerMsg {
  return {
    type: 'session_meta',
    protocol: 6,
    session_id: 's1',
    phase: { session_id: 's1', phase: 'Idle', queue_len: 0 },
    model_label: 'model',
    title: 'Title',
    persona: 'persona',
    context_label: '',
    profile_name: '',
    revision: 1,
    theme: 'dark',
    prompt_templates: [],
  };
}
