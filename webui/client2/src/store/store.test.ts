// The store's dispatch: every `ServerMsg` frame, applied to a real store,
// and the state it leaves behind.
//
// `apply()` is the one function every frame from the server goes through.
// Every test builds a store, feeds it one frame, awaits one microtask for
// the write to land, and reads the result back the way a component does.

import { describe, it, expect, vi } from 'vitest';
import { apply, belongsToViewedSession, createStore, isBusy, type ClientStore } from './store';
import { cancelJump, clearJump, jumpToEntry } from '../dash/dash';
import { addOptimistic } from '../transcript/transcript_entries';
import { openFullscreen } from '../app/fullscreen';
import { BUNDLE_PROTOCOL_VERSION, setReload } from '../protocol/protocol_version';
import type { ClientMsg, EntryEnvelope, Phase, PromptTemplate, ServerMsg, SessionRow } from '../protocol/protocol';

/** Awaits the microtask a store write needs before it can be read back. */
async function settled(): Promise<void> {
  await Promise.resolve();
}

/** A session row with every field defaulted, overridable by name. */
function sessionRow(overrides: Partial<SessionRow> = {}): SessionRow {
  return {
    session_id: 's1',
    title: 'Session',
    is_active: false,
    is_busy: false,
    is_tearing_down: false,
    in_library: false,
    last_settled_at: null,
    parent_session: null,
    origin: 'root',
    depth: 0,
    ...overrides,
  } as SessionRow;
}

type SessionMeta = Extract<ServerMsg, { type: 'session_meta' }>;
type TranscriptTail = Extract<ServerMsg, { type: 'transcript_tail' }>;
type SessionsFrame = Extract<ServerMsg, { type: 'sessions' }>;

/** A `session_meta` frame for `s1` with every field defaulted, overridable
 *  by name. The protocol is the bundle's own, so a built header is one the
 *  page applies rather than one it reloads on. */
function sessionMeta(overrides: Partial<SessionMeta> = {}): SessionMeta {
  return {
    type: 'session_meta',
    protocol: BUNDLE_PROTOCOL_VERSION,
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
    ...overrides,
  };
}

/** A `transcript_tail` frame for `sessionId`, empty by default. */
function transcriptTail(sessionId: string, overrides: Partial<TranscriptTail> = {}): TranscriptTail {
  return {
    type: 'transcript_tail',
    session_id: sessionId,
    entries: [],
    entries_before: 0,
    ...overrides,
  };
}

/** The three frames a page's new view arrives as, for `s1`, in the order
 *  the server sends them: the session lists, the header, the transcript
 *  tail. Every override is routed to the frame that carries it.
 *
 *  A `session_id: null` override is a header for no active session, which
 *  the server follows with no tail; the third frame is then absent. */
function snapshotFrames(overrides: {
  session_id?: string | null;
  protocol?: number;
  phase?: SessionMeta['phase'];
  model_label?: string;
  title?: string;
  persona?: string;
  context_label?: string;
  profile_name?: string;
  revision?: number;
  theme?: SessionMeta['theme'];
  prompt_templates?: SessionMeta['prompt_templates'];
  entries?: EntryEnvelope[];
  entries_before?: number;
  sessions?: SessionRow[];
  library?: SessionRow[];
  hydrating?: boolean;
} = {}): ServerMsg[] {
  const {
    entries = [],
    entries_before = 0,
    sessions = [],
    library = [],
    hydrating = false,
    ...header
  } = overrides;
  const meta = sessionMeta(header);
  return [
    { type: 'sessions', rows: sessions, library, hydrating },
    meta,
    ...(meta.session_id === null ? [] : [transcriptTail(meta.session_id, { entries, entries_before })]),
  ];
}

/** Applies each frame in order, as the socket would deliver them. */
function applyAll(store: ClientStore, frames: ServerMsg[]): void {
  for (const frame of frames) apply(store, frame);
}

/** An entry with an id, as the snapshot's transcript carries it. */
function entry(id: string): EntryEnvelope {
  return { kind: 'assistant', entry: { id, kind: { Assistant: id } } };
}

describe('snapshot', () => {
  it('sets every session fact the frame carries', async () => {
    // Given a store in its initial state.
    const store = createStore();

    // When a snapshot lands with a non-default fact in every slot.
    applyAll(store, snapshotFrames({
      session_id: 's9',
      phase: { session_id: 's9', phase: 'Working', queue_len: 2 },
      model_label: 'sonnet',
      title: 'A title',
      persona: 'reviewer',
      context_label: '41.2k/200k',
      revision: 7,
      entries: [entry('e1')],
      entries_before: 40,
      theme: 'light',
      prompt_templates: [{ name: 'plan' } as PromptTemplate],
    }));
    await settled();

    // Then every one of them is the store's.
    const s = store.state;
    expect(s.sessionId).toBe('s9');
    expect(s.phase).toBe('Working');
    expect(s.queueLen).toBe(2);
    expect(s.modelLabel).toBe('sonnet');
    expect(s.title).toBe('A title');
    expect(s.persona).toBe('reviewer');
    expect(s.contextLabel).toBe('41.2k/200k');
    expect(s.revision).toBe(7);
    expect(s.entries.map((e) => e.entry.id)).toEqual(['e1']);
    expect(s.entriesBefore).toBe(40);
    expect(s.theme).toBe('light');
    expect(s.promptTemplates.map((t) => t.name)).toEqual(['plan']);
  });

  it('is not applied when the server speaks another protocol version', async () => {
    // Given a store already viewing one session, and a reload the test can
    // see in place of the real one — the node environment has no location.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    await settled();
    const restoreReload = setReload(vi.fn());

    // When a snapshot for another session arrives from a server speaking a
    // protocol version this bundle is not.
    applyAll(store, snapshotFrames({ protocol: BUNDLE_PROTOCOL_VERSION + 1, session_id: 's2' }));
    await settled();
    setReload(restoreReload);

    // Then nothing of it landed: the page still views the first session.
    expect(store.state.sessionId).toBe('s1');
  });

  it('marks the page synced and ends the "loading more" state', async () => {
    // Given a store with a page load under way.
    const store = createStore();
    store.set((s) => {
      s.loadingMore = true;
    });
    await settled();

    // When a snapshot lands.
    applyAll(store, snapshotFrames());
    await settled();

    // Then the page is synced and no longer loading more.
    expect(store.state.synced).toBe(true);
    expect(store.state.loadingMore).toBe(false);
  });

  it('leaves the draft and the pending images as they were', async () => {
    // Given a draft and an image the user has not sent.
    const store = createStore();
    store.set((s) => {
      s.draft = 'unsent';
      s.chips = [{ name: 'a.png', data_base64: 'AA==' }];
    });
    await settled();

    // When a snapshot lands for another session.
    applyAll(store, snapshotFrames({ session_id: 's2' }));
    await settled();

    // Then the draft and the image survive the switch.
    expect(store.state.draft).toBe('unsent');
    expect(store.state.chips).toHaveLength(1);
  });

  it('lands the context figure the snapshot carries', async () => {
    // Given a page showing a previous session's figure.
    const store = createStore();
    store.set((s) => {
      s.contextLabel = '41%';
    });
    await settled();

    // When a snapshot for an idle session lands, carrying its own figure.
    applyAll(store, snapshotFrames({ session_id: 's2', context_label: '0/200k' }));
    await settled();

    // Then the bar shows the snapshot's figure at once, with no tick needed.
    expect(store.state.contextLabel).toBe('0/200k');
  });

  it('shows an empty figure when the snapshot is for no session', async () => {
    // Given a page showing a previous session's figure.
    const store = createStore();
    store.set((s) => {
      s.contextLabel = '41%';
    });
    await settled();

    // When a snapshot for no active session lands.
    applyAll(store, snapshotFrames({ session_id: null, context_label: '' }));
    await settled();

    // Then the bar is empty, so the old figure never lingers.
    expect(store.state.contextLabel).toBe('');
  });

  it('closes an open `#` completion, whose list belonged to the session left', async () => {
    // Given an open completion on the old session's templates.
    const store = createStore();
    store.set((s) => {
      s.promptCompletion = { start: 0, filter: 'pl' };
      s.promptHighlight = 1;
    });
    await settled();

    // When a snapshot lands.
    applyAll(store, snapshotFrames());
    await settled();

    // Then the popup is closed and its highlight reset.
    expect(store.state.promptCompletion).toBeNull();
    expect(store.state.promptHighlight).toBeNull();
  });

  it('replaces the session-scoped picker rows with the frame', async () => {
    // Given skill rows left over from another session.
    const store = createStore();
    store.set((s) => {
      s.skillRows = [{ name: 'old' } as never];
      s.skillFilter = 'o';
    });
    await settled();

    // When a snapshot lands.
    applyAll(store, snapshotFrames());
    await settled();

    // Then they are cleared: they were not this session's.
    expect(store.state.skillRows).toEqual([]);
    expect(store.state.skillFilter).toBe('');
  });

  it('ends the loading overlay when the snapshot names the awaited session', async () => {
    // Given a page waiting on s1.
    const store = createStore();
    store.set((s) => {
      s.loadingSessionId = 's1';
    });
    await settled();

    // When the snapshot for s1 lands.
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    await settled();

    // Then the overlay is gone.
    expect(store.state.loadingSessionId).toBeNull();
  });

  it('leaves the overlay up when the snapshot names another session', async () => {
    // Given a page waiting on s1.
    const store = createStore();
    store.set((s) => {
      s.loadingSessionId = 's1';
    });
    await settled();

    // When a snapshot for s2 lands first — the old session's, late.
    applyAll(store, snapshotFrames({ session_id: 's2' }));
    await settled();

    // Then the overlay stays until the real one lands.
    expect(store.state.loadingSessionId).toBe('s1');
  });

  it('marks the transcript loading when the header lands, before its tail', async () => {
    // Given a page already holding session s1's transcript.
    const store = await viewingS1();
    store.set((s) => {
      s.entries = [entry('old')];
    });
    await settled();

    // When a header for s2 lands, with its tail still in flight.
    apply(store, sessionMeta({ session_id: 's2', phase: { session_id: 's2', phase: 'Idle', queue_len: 0 } }));
    await settled();

    // Then the transcript is cleared and marked loading — s1's entries are
    // never shown under s2's title.
    expect(store.state.entries).toEqual([]);
    expect(store.state.transcriptLoading).toBe(true);
  });

  it('fills the transcript and ends loading when the tail lands', async () => {
    // Given a page holding s2's header, still waiting on its tail.
    const store = await viewingS1();
    apply(store, sessionMeta({ session_id: 's2', phase: { session_id: 's2', phase: 'Idle', queue_len: 0 } }));
    await settled();

    // When the tail for s2 lands.
    apply(store, transcriptTail('s2', { entries: [entry('e1')], entries_before: 40 }));
    await settled();

    // Then the transcript is the tail's, and loading is over.
    expect(store.state.entries.map((e) => e.entry.id)).toEqual(['e1']);
    expect(store.state.entriesBefore).toBe(40);
    expect(store.state.transcriptLoading).toBe(false);
  });

  it('drops a tail for a session the page has already left', async () => {
    // Given a page holding s2's header, while a tail for s1 is still in flight.
    const store = await viewingS1();
    apply(store, sessionMeta({ session_id: 's2', phase: { session_id: 's2', phase: 'Idle', queue_len: 0 } }));
    await settled();

    // When the late tail for s1 lands.
    apply(store, transcriptTail('s1', { entries: [entry('stale')] }));
    await settled();

    // Then nothing of it lands: s1's entries never show under s2's header,
    // and the transcript stays in its loading state.
    expect(store.state.entries).toEqual([]);
    expect(store.state.transcriptLoading).toBe(true);
  });

  it('takes a tail that arrives before the header write has committed', async () => {
    // Given a page whose header for s2 is applied with its tail in the same
    // tick — before Solid has committed the header's write.
    const store = createStore();
    apply(store, sessionMeta({ session_id: 's2', phase: { session_id: 's2', phase: 'Idle', queue_len: 0 } }));

    // When the tail lands at once, with no microtask in between.
    apply(store, transcriptTail('s2', { entries: [entry('e1')] }));
    await settled();

    // Then it is taken: the tail finds the session its header named, not the
    // store's still-uncommitted previous one.
    expect(store.state.entries.map((e) => e.entry.id)).toEqual(['e1']);
    expect(store.state.transcriptLoading).toBe(false);
  });

  it('drops a tail that arrives before any header', async () => {
    // Given a page that has never received a header.
    const store = createStore();

    // When a tail lands on its own.
    apply(store, transcriptTail('s1', { entries: [entry('orphan')] }));
    await settled();

    // Then it is dropped: there is no session it can belong to.
    expect(store.state.entries).toEqual([]);
    expect(store.state.transcriptLoading).toBe(true);
  });
});

/** A page already holding session s1, as a frame for s2 must find it. */
async function viewingS1(): Promise<ClientStore> {
  const store = createStore();
  applyAll(store, snapshotFrames({ session_id: 's1' }));
  await settled();
  return store;
}

describe('phase', () => {
  it('sets the phase and queue length for the viewed session', async () => {
    // Given a page holding s1.
    const store = await viewingS1();

    // When a phase frame arrives for s1.
    apply(store, { type: 'phase', session_id: 's1', phase: 'Streaming', queue_len: 3 });
    await settled();

    // Then both facts are the store's.
    expect(store.state.phase).toBe('Streaming');
    expect(store.state.queueLen).toBe(3);
  });
});

describe('profile name', () => {
  it('takes the session header\'s profile name on a session switch', async () => {
    // Given a page holding s1 on the `review` profile.
    const store = await viewingS1();
    apply(store, { type: 'context_usage', session_id: 's1', persona: 'persona', label: '41%', profile_name: 'review' });
    await settled();

    // When the page switches to s2, whose header names the `bare` profile.
    applyAll(store, snapshotFrames({ session_id: 's2', profile_name: 'bare' }));
    await settled();

    // Then the name is s2's, not s1's.
    expect(store.state.profileName).toBe('bare');
  });

  it('clears the profile name on a switch to a session that names none', async () => {
    // Given a page holding s1 on the `review` profile.
    const store = await viewingS1();
    apply(store, { type: 'context_usage', session_id: 's1', persona: 'persona', label: '41%', profile_name: 'review' });
    await settled();

    // When the page switches to s2, which names no profile.
    applyAll(store, snapshotFrames({ session_id: 's2' }));
    await settled();

    // Then no name is shown.
    expect(store.state.profileName).toBe('');
  });
});

describe('model', () => {
  it('sets the model label for the viewed session', async () => {
    // Given a page holding s1.
    const store = await viewingS1();

    // When a model frame arrives for s1.
    apply(store, { type: 'model', session_id: 's1', label: 'opus' });
    await settled();

    // Then the label is the store's.
    expect(store.state.modelLabel).toBe('opus');
  });
});

describe('context_usage', () => {
  it('sets the persona and the context figure for the viewed session', async () => {
    // Given a page holding s1.
    const store = await viewingS1();

    // When a context frame arrives for s1.
    apply(store, { type: 'context_usage', session_id: 's1', persona: 'planner', label: '41%', profile_name: '' });
    await settled();

    // Then both are the store's.
    expect(store.state.persona).toBe('planner');
    expect(store.state.contextLabel).toBe('41%');
  });

  it('sets the profile name for the viewed session', async () => {
    // Given a page holding s1, on no profile.
    const store = await viewingS1();
    expect(store.state.profileName).toBe('');

    // When a context frame arrives for s1 naming a profile.
    apply(store, { type: 'context_usage', session_id: 's1', persona: 'persona', label: '41%', profile_name: 'review' });
    await settled();

    // Then the name is the store's.
    expect(store.state.profileName).toBe('review');
  });

  it('clears the profile name when the session names none', async () => {
    // Given a page holding s1 on the `review` profile.
    const store = await viewingS1();
    apply(store, { type: 'context_usage', session_id: 's1', persona: 'persona', label: '41%', profile_name: 'review' });
    await settled();

    // When a context frame arrives naming no profile.
    apply(store, { type: 'context_usage', session_id: 's1', persona: 'persona', label: '41%', profile_name: '' });
    await settled();

    // Then no name is shown.
    expect(store.state.profileName).toBe('');
  });

  it('drops a context frame for a session the page has left', async () => {
    // Given a page holding s1, on no profile.
    const store = await viewingS1();

    // When a context frame arrives for s2 naming a profile.
    apply(store, { type: 'context_usage', session_id: 's2', persona: 'persona', label: '41%', profile_name: 'review' });
    await settled();

    // Then the name is not taken from it.
    expect(store.state.profileName).toBe('');
  });
});

describe('a frame for a session the page is not viewing', () => {
  // `title` is not in this table: its frame updates the named session's row
  // whatever the page views, and only the bar is guarded — see `describe('title')`.
  it.each([
    ['phase', { type: 'phase', session_id: 's2', phase: 'Streaming', queue_len: 9 } as ServerMsg],
    ['model', { type: 'model', session_id: 's2', label: 'other' } as ServerMsg],
    ['context_usage', { type: 'context_usage', session_id: 's2', persona: 'other', label: '9%' } as ServerMsg],
  ])('%s changes nothing', async (_label, frame) => {
    // Given a page holding s1, with a fact in the slot the frame would write.
    const store = await viewingS1();

    // When the frame for s2 arrives.
    apply(store, frame);
    await settled();

    // Then the store is exactly as the snapshot left it.
    expect(store.state.phase).toBe('Idle');
    expect(store.state.modelLabel).toBe('model');
    expect(store.state.persona).toBe('persona');
    expect(store.state.contextLabel).toBe('');
    expect(store.state.title).toBe('Title');
  });
});

describe('title', () => {
  it('updates the title bar and the sidebar row together', async () => {
    // Given a page holding s1, with s1's row in the sidebar.
    const store = await viewingS1();
    apply(store, { type: 'sessions', rows: [sessionRow()], library: [], hydrating: false });
    await settled();

    // When a title frame arrives for s1.
    apply(store, { type: 'title', session_id: 's1', title: 'Renamed' });
    await settled();

    // Then both places show the new title.
    expect(store.state.title).toBe('Renamed');
    expect(store.state.sessions[0]?.title).toBe('Renamed');
  });

  it('leaves the other rows alone', async () => {
    // Given a page whose sidebar holds two rows.
    const store = await viewingS1();
    apply(store, {
      type: 'sessions',
      rows: [sessionRow({ session_id: 's1', title: 'One' }), sessionRow({ session_id: 's2', title: 'Two' })],
      library: [],
      hydrating: false,
    });
    await settled();

    // When a title frame renames s1.
    apply(store, { type: 'title', session_id: 's1', title: 'Renamed' });
    await settled();

    // Then only s1's row changed.
    expect(store.state.sessions.map((r) => r.title)).toEqual(['Renamed', 'Two']);
  });

  it('updates the bar and a library row together for the viewed session', async () => {
    // Given a page holding s1, with s1's row under Library rather than the tree.
    const store = await viewingS1();
    apply(store, {
      type: 'sessions',
      rows: [],
      library: [sessionRow({ session_id: 's1', title: 'One', in_library: true })],
      hydrating: false,
    });
    await settled();

    // When a title frame renames s1.
    apply(store, { type: 'title', session_id: 's1', title: 'Renamed' });
    await settled();

    // Then the bar and the library row both show the new title.
    expect(store.state.title).toBe('Renamed');
    expect(store.state.library.map((r) => r.title)).toEqual(['Renamed']);
  });

  it('updates the row and leaves the bar alone for a session the page is not viewing', async () => {
    // Given a page viewing s1, with s2's row in the tree.
    const store = await viewingS1();
    apply(store, {
      type: 'sessions',
      rows: [sessionRow({ session_id: 's1', title: 'One' }), sessionRow({ session_id: 's2', title: 'Two' })],
      library: [],
      hydrating: false,
    });
    await settled();

    // When a title frame renames s2.
    apply(store, { type: 'title', session_id: 's2', title: 'Renamed elsewhere' });
    await settled();

    // Then s2's row carries the new title and the bar still names s1's.
    expect(store.state.sessions.map((r) => r.title)).toEqual(['One', 'Renamed elsewhere']);
    expect(store.state.title).toBe('Title');
  });
});

describe('sessions', () => {
  it('replaces both lists and the hydrating flag', async () => {
    // Given a page with stale lists.
    const store = await viewingS1();

    // When a sessions frame arrives with new lists.
    apply(store, {
      type: 'sessions',
      rows: [sessionRow({ session_id: 'a' })],
      library: [sessionRow({ session_id: 'b' })],
      hydrating: true,
    });
    await settled();

    // Then the lists are the frame's.
    expect(store.state.sessions.map((r) => r.session_id)).toEqual(['a']);
    expect(store.state.library.map((r) => r.session_id)).toEqual(['b']);
    expect(store.state.hydrating).toBe(true);
  });

  it('marks the viewed session seen at the settle time the frame reports', async () => {
    // Given a page holding s1, never seen.
    const store = await viewingS1();

    // When a sessions frame reports s1 settled at noon.
    apply(store, {
      type: 'sessions',
      rows: [sessionRow({ session_id: 's1', last_settled_at: '2026-01-01T12:00:00Z' })],
      library: [],
      hydrating: false,
    });
    await settled();

    // Then the seen time is that settle, the server's own.
    expect(store.state.lastSeen.s1).toBe('2026-01-01T12:00:00Z');
  });

  it('does not mark a session seen before any header has landed', async () => {
    // Given a page that has received no header — it is not viewing any session.
    const store = createStore();

    // When a sessions frame reports s1 settled at noon, the list frame of a
    // first load arriving ahead of its header.
    apply(store, {
      type: 'sessions',
      rows: [sessionRow({ session_id: 's1', last_settled_at: '2026-01-01T12:00:00Z' })],
      library: [],
      hydrating: false,
    });
    await settled();

    // Then no session is marked seen: the page is not yet viewing s1.
    expect(store.state.lastSeen.s1).toBeUndefined();
  });

  it("marks the switched-to session seen when its header lands", async () => {
    // Given a page viewing s1, while s2 has settled at noon — the list
    // frame carrying that settle arrives before the switch, as it does on a
    // real switch, and marks nothing because s2 is not yet viewed.
    const store = await viewingS1();
    apply(store, {
      type: 'sessions',
      rows: [sessionRow({ session_id: 's2', last_settled_at: '2026-01-01T12:00:00Z' })],
      library: [],
      hydrating: false,
    });
    await settled();
    expect(store.state.lastSeen.s2).toBeUndefined();

    // When s2's header lands — the page switches to s2.
    apply(store, sessionMeta({ session_id: 's2', phase: { session_id: 's2', phase: 'Idle', queue_len: 0 } }));
    await settled();

    // Then s2 is marked seen at that settle, from the list the store already
    // holds: the mark clears on the switch, with no later list frame needed.
    expect(store.state.lastSeen.s2).toBe('2026-01-01T12:00:00Z');
  });
});

describe('theme', () => {
  it('sets the theme', async () => {
    // Given a page in dark mode.
    const store = await viewingS1();

    // When a theme frame arrives.
    apply(store, { type: 'theme', theme: 'light' });
    await settled();

    // Then the store's theme is the frame's.
    expect(store.state.theme).toBe('light');
  });
});

describe('new_session_options', () => {
  it('sets the projects and lifecycles', async () => {
    // Given a page with no options.
    const store = createStore();

    // When an options frame arrives.
    apply(store, { type: 'new_session_options', projects: ['/p'], lifecycles: [] });
    await settled();

    // Then they are the store's.
    expect(store.state.newSession?.projects).toEqual(['/p']);
  });
});

describe('prompt_templates', () => {
  it('sets the templates and resets the highlight for the viewed session', async () => {
    // Given a page holding s1 with the highlight moved.
    const store = await viewingS1();
    store.set((s) => {
      s.promptHighlight = 2;
    });
    await settled();

    // When a prompt_templates frame arrives for s1.
    apply(store, { type: 'prompt_templates', session_id: 's1', templates: [{ name: 'plan' } as PromptTemplate] });
    await settled();

    // Then the templates are the frame's and the highlight is back to default.
    expect(store.state.promptTemplates.map((t) => t.name)).toEqual(['plan']);
    expect(store.state.promptHighlight).toBeNull();
  });

  it('a frame for another session changes nothing', async () => {
    // Given a page holding s1.
    const store = await viewingS1();

    // When a prompt_templates frame arrives for s2.
    apply(store, { type: 'prompt_templates', session_id: 's2', templates: [{ name: 'x' } as PromptTemplate] });
    await settled();

    // Then the templates are unchanged.
    expect(store.state.promptTemplates).toEqual([]);
  });
});

describe('hold_ended', () => {
  it('drops the sent message and shows the reason when the hook refused it', async () => {
    // Given a page viewing s1 whose sent message is a placeholder.
    const store = await viewingS1();
    addOptimistic(store, 'hello');
    await settled();

    // When the hold ends with nothing sent.
    apply(store, { type: 'hold_ended', session_id: 's1', error: 'hook refused' });
    await settled();

    // Then the placeholder is gone, and the reason is one notice.
    expect(store.state.entries).toEqual([]);
    expect(store.state.toasts.map((t) => t.message)).toEqual(['hook refused']);
  });

  it('raises no notice when the message went on to send', async () => {
    // Given a page viewing s1 whose sent message is a placeholder.
    const store = await viewingS1();
    addOptimistic(store, 'hello');
    await settled();

    // When the hold ends with the message sent.
    apply(store, { type: 'hold_ended', session_id: 's1', error: null });
    await settled();

    // Then no notice is raised, and the placeholder stands for the real
    // entry to supersede.
    expect(store.state.toasts).toEqual([]);
    expect(store.state.entries).toHaveLength(1);
  });

  it('ignores a hold that settled for another session', async () => {
    // Given a page viewing s1 whose sent message is a placeholder.
    const store = await viewingS1();
    addOptimistic(store, 'hello');
    await settled();

    // When a hold settles for s2 with nothing sent.
    apply(store, { type: 'hold_ended', session_id: 's2', error: 'refused' });
    await settled();

    // Then nothing changes on this page.
    expect(store.state.entries).toHaveLength(1);
    expect(store.state.toasts).toEqual([]);
  });
});

describe('error', () => {
  it('pushes one toast carrying the message', async () => {
    // Given a page with no toasts.
    const store = createStore();

    // When an error frame arrives.
    apply(store, { type: 'error', message: 'refused' });
    await settled();

    // Then one notice carries it.
    expect(store.state.toasts.map((t) => t.message)).toEqual(['refused']);
  });
});

describe('push_info', () => {
  it('lands the support flag and the key the frame carries', async () => {
    // Given a page that has heard nothing about push.
    const store = await viewingS1();

    // When a push_info frame names a key.
    apply(store, { type: 'push_info', supported: true, public_key: 'BPublic' });
    await settled();

    // Then both facts are the frame's.
    expect(store.state.pushSupported).toBe(true);
    expect(store.state.pushPublicKey).toBe('BPublic');
  });

  it('a frame with no key reports push unsupported', async () => {
    // Given a page told the server holds a key.
    const store = await viewingS1();
    apply(store, { type: 'push_info', supported: true, public_key: 'BPublic' });

    // When a push_info frame says the server holds none.
    apply(store, { type: 'push_info', supported: false, public_key: null });
    await settled();

    // Then the page reports neither.
    expect(store.state.pushSupported).toBe(false);
    expect(store.state.pushPublicKey).toBeNull();
  });
});

describe('current and ping', () => {
  it.each([
    ['current', { type: 'current' } as ServerMsg],
    ['ping', { type: 'ping' } as ServerMsg],
  ])('%s changes nothing', async (_label, frame) => {
    // Given a page in a known state.
    const store = await viewingS1();
    const before = JSON.stringify({
      phase: store.state.phase,
      title: store.state.title,
      entries: store.state.entries,
      toasts: store.state.toasts,
    });

    // When the frame arrives.
    apply(store, frame);
    await settled();

    // Then the state is identical.
    const after = JSON.stringify({
      phase: store.state.phase,
      title: store.state.title,
      entries: store.state.entries,
      toasts: store.state.toasts,
    });
    expect(after).toBe(before);
  });
});

describe('belongsToViewedSession', () => {
  it('a page with no session accepts any session', () => {
    // Given a page holding no session.
    const store = createStore();

    // When asking whether a frame for s1 belongs.
    const yes = belongsToViewedSession(store, 's1');

    // Then it does.
    expect(yes).toBe(true);
  });

  it('a page holding s1 accepts s1 and no other', async () => {
    // Given a page holding s1.
    const store = await viewingS1();

    // When asking about s1 and about s2.
    const own = belongsToViewedSession(store, 's1');
    const other = belongsToViewedSession(store, 's2');

    // Then only s1 belongs.
    expect(own).toBe(true);
    expect(other).toBe(false);
  });
});

describe('isBusy', () => {
  it.each([
    ['Idle', false],
    ['Streaming', true],
    ['Working', true],
    ['Cancelling', true],
  ] as [Phase, boolean][])('%s is busy: %s', (phase, busy) => {
    // Given a phase.
    // When asking whether it is busy.
    const yes = isBusy(phase);

    // Then only Idle is not.
    expect(yes).toBe(busy);
  });
});

// --- the active model's inputs ---

describe('the active model\'s inputs', () => {
  it('the session header lands the model\'s inputs', async () => {
    // Given a page holding nothing.
    const store = createStore();

    // When the header arrives naming a model with text and image.
    apply(store, sessionMeta({ input_modalities: ['text', 'image'] }));
    await settled();

    // Then the page holds exactly those inputs.
    expect(store.state.inputModalities).toEqual(['text', 'image']);
  });

  it('a model switch lands the switched-to model\'s inputs', async () => {
    // Given a page viewing s1 on a text-only model.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    apply(store, sessionMeta({ input_modalities: ['text'] }));
    await settled();

    // When a model switch names a model with every input.
    apply(store, {
      type: 'model',
      session_id: 's1',
      label: 'gpt',
      input_modalities: ['text', 'image', 'video', 'audio'],
    });
    await settled();

    // Then the page holds the new model's inputs, not the old one's.
    expect(store.state.inputModalities).toEqual(['text', 'image', 'video', 'audio']);
  });

  it('the dash statistics land the model\'s inputs', async () => {
    // Given a page viewing s1 with no inputs yet.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    apply(store, sessionMeta({ input_modalities: [] }));
    await settled();

    // When the statistics arrive naming the model's inputs.
    apply(store, sessionStats({ input_modalities: ['text', 'audio'] }));
    await settled();

    // Then the page holds them.
    expect(store.state.inputModalities).toEqual(['text', 'audio']);
  });

  it('a frame from an older server with no inputs leaves the page\'s value alone', async () => {
    // Given a page holding inputs from the header.
    const store = createStore();
    apply(store, sessionMeta({ input_modalities: ['text', 'image'] }));
    await settled();

    // When a model frame arrives carrying no inputs at all.
    const { input_modalities: _dropped, ...older } = {
      type: 'model',
      session_id: 's1',
      label: 'opus',
      input_modalities: ['text'],
    };
    apply(store, older as Extract<ServerMsg, { type: 'model' }>);
    await settled();

    // Then the page still holds the header's inputs.
    expect(store.state.inputModalities).toEqual(['text', 'image']);
  });

  it('a session switch clears the last session\'s inputs until its header lands', async () => {
    // Given a page viewing s1 on a model with image.
    const store = createStore();
    apply(store, sessionMeta({ input_modalities: ['text', 'image'] }));
    await settled();

    // When the page switches to s2 on a text-only model.
    apply(store, sessionMeta({
      session_id: 's2',
      phase: { session_id: 's2', phase: 'Idle', queue_len: 0 },
      input_modalities: ['text'],
    }));
    await settled();

    // Then the page holds s2's inputs alone.
    expect(store.state.inputModalities).toEqual(['text']);
  });
});

// --- the dash ---

function sessionStats(
  overrides: Partial<Extract<ServerMsg, { type: 'session_stats' }>> = {},
): Extract<ServerMsg, { type: 'session_stats' }> {
  return {
    type: 'session_stats',
    session_id: 's1',
    cwd: '/proj',
    cache_hit_percent: 97,
    tokens_sent: '1.2k',
    tokens_received: '3.4k',
    context_label: '12.3k / 200k (6%)',
    cost: '$0.00123',
    turn_count: 4,
    working: '00:01:02',
    model: '(openai)/gpt',
    tree: null,
    ...overrides,
  };
}

describe('the dash', () => {
  it('lands the session statistics in the dash', async () => {
    // Given a page viewing s1 with no statistics.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    await settled();

    // When the statistics arrive.
    apply(store, sessionStats());
    await settled();

    // Then the dash holds the figures the frame carried.
    expect(store.state.dashStats).toMatchObject({ turn_count: 4, working: '00:01:02', tree: null });
  });

  it('lands the pin rows in the dash', async () => {
    // Given a page viewing s1.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    await settled();

    // When the pin rows arrive.
    apply(store, { type: 'dash_pin_rows', session_id: 's1', rows: [{ entry_id: 'e7', text: '[TOP] > hi' }] });
    await settled();

    // Then the dash holds the one pin.
    expect(store.state.dashPins).toEqual([{ entry_id: 'e7', text: '[TOP] > hi' }]);
  });

  it('lands the task list in the dash', async () => {
    // Given a page viewing s1.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    await settled();

    // When the task list arrives.
    apply(store, {
      type: 'dash_tasks',
      session_id: 's1',
      phases: [{ description: 'Build', is_active: true, has_pending_work: true, tasks: [{ description: 'write', status: 'Pending' }] }],
      done: 0,
      total: 1,
    });
    await settled();

    // Then the dash holds the one phase and the counts.
    expect(store.state.dashTasks).toMatchObject({ done: 0, total: 1, phases: [{ description: 'Build', is_active: true }] });
  });

  it('lands the enabled MCP rows in the dash', async () => {
    // Given a page viewing s1.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    await settled();

    // When the MCP rows arrive.
    apply(store, { type: 'dash_mcp_rows', session_id: 's1', rows: [{ name: 'fs', badge: 'running' }] });
    await settled();

    // Then the dash holds the one server with its badge.
    expect(store.state.dashMcp).toEqual([{ name: 'fs', badge: 'running' }]);
  });

  it('drops the statistics for a session the page has left', async () => {
    // Given a page viewing s1.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    await settled();

    // When s2's statistics arrive.
    apply(store, sessionStats({ session_id: 's2' }));
    await settled();

    // Then the dash holds nothing.
    expect(store.state.dashStats).toBeNull();
  });

  it('drops the pin rows for a session the page has left', async () => {
    // Given a page viewing s1.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    await settled();

    // When s2's pin rows arrive.
    apply(store, { type: 'dash_pin_rows', session_id: 's2', rows: [{ entry_id: 'e7', text: 'x' }] });
    await settled();

    // Then the dash holds no pins.
    expect(store.state.dashPins).toEqual([]);
  });

  it('closes the dash on a snapshot', async () => {
    // Given an open dash.
    const store = createStore();
    store.set((s) => {
      s.dashOpen = true;
    });
    await settled();

    // When a snapshot lands.
    applyAll(store, snapshotFrames());
    await settled();

    // Then the dash is closed.
    expect(store.state.dashOpen).toBe(false);
  });

  it('drops the dash facts on a snapshot', async () => {
    // Given a dash holding statistics, pins, tasks and servers.
    const store = createStore();
    apply(store, sessionStats());
    apply(store, { type: 'dash_pin_rows', session_id: 's1', rows: [{ entry_id: 'e7', text: 'x' }] });
    apply(store, { type: 'dash_mcp_rows', session_id: 's1', rows: [{ name: 'fs', badge: 'running' }] });
    await settled();

    // When a snapshot lands.
    applyAll(store, snapshotFrames());
    await settled();

    // Then the dash holds none of it.
    expect(store.state.dashStats).toBeNull();
    expect(store.state.dashPins).toEqual([]);
    expect(store.state.dashMcp).toEqual([]);
  });

  it('drops a pending jump on a snapshot', async () => {
    // Given a transcript waiting on a jump to e7.
    const store = createStore();
    store.set((s) => {
      s.jumpTarget = 'e7';
    });
    await settled();

    // When a snapshot lands.
    applyAll(store, snapshotFrames());
    await settled();

    // Then no jump is pending.
    expect(store.state.jumpTarget).toBeNull();
  });

  it('drops a pending jump when the server refuses it', async () => {
    // Given a transcript waiting on a jump to e7.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    store.set((s) => {
      s.jumpTarget = 'e7';
    });
    await settled();

    // When the refusal arrives.
    apply(store, { type: 'error', message: 'no such entry' });
    await settled();

    // Then no jump is pending.
    expect(store.state.jumpTarget).toBeNull();
  });

  it('raises navigating while a jump is under way', async () => {
    // Given a page viewing a session.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    await settled();

    // When a pin is tapped.
    jumpToEntry(store, () => {}, 'e7');
    await settled();

    // Then the page is navigating.
    expect(store.state.navigating).toBe(true);
  });

  it('clears navigating when the jump lands', async () => {
    // Given a page waiting on a jump to e7.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    jumpToEntry(store, () => {}, 'e7');
    await settled();

    // When the transcript reaches the entry.
    clearJump(store);
    await settled();

    // Then the page is no longer navigating.
    expect(store.state.navigating).toBe(false);
  });

  it('clears navigating when the server refuses the jump', async () => {
    // Given a page waiting on a jump to e7.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    jumpToEntry(store, () => {}, 'e7');
    await settled();

    // When the refusal arrives.
    apply(store, { type: 'error', message: 'no such entry' });
    await settled();

    // Then the page is no longer navigating: the overlay must not hang.
    expect(store.state.navigating).toBe(false);
  });

  it('clears navigating on a snapshot', async () => {
    // Given a page waiting on a jump to e7.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    jumpToEntry(store, () => {}, 'e7');
    await settled();

    // When a session switch lands a new snapshot.
    applyAll(store, snapshotFrames({ session_id: 's2' }));
    await settled();

    // Then the page is no longer navigating.
    expect(store.state.navigating).toBe(false);
  });

  it('a cancel clears the jump and closes the overlay', async () => {
    // Given a page waiting on a jump to e7.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    jumpToEntry(store, () => {}, 'e7');
    await settled();

    // When the page cancels it.
    cancelJump(store, () => {});
    await settled();

    // Then the jump is no longer pending, and the page is not navigating.
    expect(store.state.jumpTarget).toBeNull();
    expect(store.state.navigating).toBe(false);
  });

  it('a cancel tells the server to stop the jump', async () => {
    // Given a page waiting on a jump to e7, with a recording socket.
    const store = createStore();
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    const sent: ClientMsg[] = [];
    const send = (msg: ClientMsg): void => {
      sent.push(msg);
    };
    jumpToEntry(store, send, 'e7');
    await settled();

    // When the page cancels it.
    cancelJump(store, send);
    await settled();

    // Then the server is told to cancel.
    expect(sent[1]).toEqual({ type: 'cancel_jump' });
  });
});

describe('fullscreen', () => {
  it('a fresh store starts out of full-screen', () => {
    // Given a fresh store.
    const store = createStore();

    // When reading the flag.
    const fullscreen = store.state.fullscreen;

    // Then the page starts with its chrome in place.
    expect(fullscreen).toBe(false);
  });

  it('a snapshot for another session leaves the mode on', async () => {
    // Given the mode on, viewing s1.
    const store = createStore();
    openFullscreen(store);
    applyAll(store, snapshotFrames({ session_id: 's1' }));
    await settled();

    // When the page follows the instance to s2.
    applyAll(store, snapshotFrames({ session_id: 's2' }));
    await settled();

    // Then the new session is in view and the mode is still on.
    expect(store.state.sessionId).toBe('s2');
    expect(store.state.fullscreen).toBe(true);
  });
});

describe('the viewed session is read-only', () => {
  it('a sessions frame whose viewed row is read-only sets the fact', async () => {
    // Given a store already viewing s1.
    const store = createStore();
    applyAll(store, snapshotFrames({ sessions: [sessionRow()] }));
    await settled();

    // When a sessions frame arrives whose s1 row is read-only.
    apply(store, { type: 'sessions', rows: [sessionRow({ read_only: true })], library: [], hydrating: false });
    await settled();

    // Then the store says the viewed session is read-only.
    expect(store.state.sessionReadOnly).toBe(true);
  });

  it('a sessions frame whose viewed row is not read-only clears the fact', async () => {
    // Given a store viewing a read-only s1.
    const store = createStore();
    applyAll(store, snapshotFrames({ sessions: [sessionRow({ read_only: true })] }));
    await settled();
    apply(store, { type: 'sessions', rows: [sessionRow({ read_only: true })], library: [], hydrating: false });
    await settled();

    // When a sessions frame arrives whose s1 row is writable again.
    apply(store, { type: 'sessions', rows: [sessionRow({ read_only: false })], library: [], hydrating: false });
    await settled();

    // Then the store says the viewed session is writable.
    expect(store.state.sessionReadOnly).toBe(false);
  });

  it('the snapshot sets the fact even though its sessions frame precedes the header', async () => {
    // Given a fresh store, sent the connect snapshot whose s1 row is
    // read-only: the rows arrive before any session is viewed.
    const store = createStore();
    applyAll(store, snapshotFrames({ sessions: [sessionRow({ read_only: true })] }));
    await settled();

    // Then the header's arrival settles it: the viewed session is read-only.
    expect(store.state.sessionReadOnly).toBe(true);
  });

  it('switching to a writable session clears the fact', async () => {
    // Given a store viewing a read-only s1, with a writable s2 listed.
    const store = createStore();
    applyAll(
      store,
      snapshotFrames({
        sessions: [sessionRow({ read_only: true }), sessionRow({ session_id: 's2' })],
      }),
    );
    await settled();

    // When the page switches to s2.
    applyAll(store, snapshotFrames({ sessions: [sessionRow({ read_only: true }), sessionRow({ session_id: 's2' })], session_id: 's2' }));
    await settled();

    // Then the viewed session is writable.
    expect(store.state.sessionReadOnly).toBe(false);
  });

  it('an older server row that omits the flag reads as writable', async () => {
    // Given a row with no read_only field at all.
    const row = sessionRow();
    delete (row as Partial<SessionRow>).read_only;
    const store = createStore();

    // When it is applied as the viewed row.
    applyAll(store, snapshotFrames({ sessions: [row] }));
    await settled();

    // Then the session is writable.
    expect(store.state.sessionReadOnly).toBe(false);
  });
});
