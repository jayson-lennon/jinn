// The dash's statistics: what a frame carries into the store. A decision
// record's frame is the case worth a test — its flag must survive the copy,
// or the page would draw conversation rows for something that never took a
// turn.

import { describe, it, expect } from 'vitest';
import { applySessionStats } from './dash';
import { createStore } from '../store/store';
import type { ServerMsg } from '../protocol/protocol';

type StatsFrame = Extract<ServerMsg, { type: 'session_stats' }>;

/** The store batches its writes; one microtask lets them land. */
async function settled(): Promise<void> {
  await Promise.resolve();
}

function frame(over: Partial<StatsFrame> = {}): StatsFrame {
  return {
    type: 'session_stats',
    session_id: 's1',
    cwd: '~/code',
    cache_hit_percent: null,
    tokens_sent: '286',
    tokens_received: '21',
    context_label: '',
    cost: '$0.00001',
    turn_count: 0,
    working: '00:00:00',
    model: '(typesafe)/jev-1.14 <t>',
    tree: null,
    ...over,
  };
}

describe('applySessionStats: the canvas row', () => {
  it('carries a served canvas URL into the dash state', async () => {
    // Given a stats frame carrying a canvas URL for the viewed session.
    const store = createStore();

    // When the frame is applied.
    applySessionStats(store, frame({ canvas: 'http://127.0.0.1:4000/canvas/s1' }));
    await Promise.resolve();

    // Then the dash state holds that URL, and the row will draw.
    expect(store.state.dashStats?.canvas).toBe('http://127.0.0.1:4000/canvas/s1');
  });

  it('reads a frame with no canvas as no row, not a stale one', async () => {
    // Given a dash that showed a canvas, and a later frame without one —
    // the canvas was cleared or its file vanished.
    const store = createStore();
    applySessionStats(store, frame({ canvas: 'http://127.0.0.1:4000/canvas/s1' }));

    // When the later frame is applied.
    applySessionStats(store, frame({}));
    await Promise.resolve();

    // Then the row is gone: the dash never offers a dead link.
    expect(store.state.dashStats?.canvas).toBeNull();
  });
});

describe('applySessionStats', () => {
  it('carries a decision record flag into the store', async () => {
    // Given a page with no statistics yet.
    const store = createStore();

    // When a record's stats frame lands.
    applySessionStats(store, frame({ is_record: true }));
    await settled();

    // Then the store's figures say it is a record.
    expect(store.state.dashStats?.is_record).toBe(true);
  });

  it('reads a frame with no flag as a conversation', async () => {
    // Given a page, and a frame from an older server that never sent the
    // flag.
    const store = createStore();
    const older = frame();
    delete (older as { is_record?: boolean }).is_record;

    // When the frame lands.
    applySessionStats(store, older);
    await settled();

    // Then it reads as a conversation, not as a record.
    expect(store.state.dashStats?.is_record).toBe(false);
  });
});
