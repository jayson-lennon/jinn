// @vitest-environment jsdom
// The socket's handshake: what ends the wait for `hello`'s answer, and
// how long the page waits before giving up on a socket that never answers.
//
// A fake `WebSocket` stands in for the browser's, and fake timers drive the
// waits, so a 45 second handshake is proven in milliseconds. Every test
// opens a socket, delivers frames the way the browser would, and reads what
// the page was told — its state changes, and whether the socket was closed.

import { afterEach, beforeEach, describe, it, expect, vi } from 'vitest';
import { openSocket, type ConnectionState, type SocketHandlers } from './socket';
import type { ClientMsg, ServerMsg } from './protocol';

/** The browser's ready-state constant the module compares against. */
const OPEN = 1;

/** A stand-in for the browser's `WebSocket`, holding its handlers so a test
 *  can fire them and read what the page sent. */
class FakeWebSocket {
  static OPEN = OPEN;
  static last: FakeWebSocket | null = null;
  readyState = OPEN;
  closed = false;
  sent: ClientMsg[] = [];
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: string }) => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;

  constructor() {
    FakeWebSocket.last = this;
  }

  send(raw: string): void {
    this.sent.push(JSON.parse(raw) as ClientMsg);
  }

  close(): void {
    this.closed = true;
  }
}

/** The most recent socket a test opened. */
function socket(): FakeWebSocket {
  if (FakeWebSocket.last === null) throw new Error('no socket was opened');
  return FakeWebSocket.last;
}

/** The page's side: a recording of what the socket told it. */
interface Page {
  readonly states: ConnectionState[];
  readonly frames: ServerMsg[];
  readonly handlers: SocketHandlers;
}

function page(): Page {
  const states: ConnectionState[] = [];
  const frames: ServerMsg[] = [];
  return {
    states,
    frames,
    handlers: {
      onFrame: (msg) => {
        frames.push(msg);
      },
      onState: (state) => {
        states.push(state);
      },
      cursor: () => ({ last_entry_id: null, revision: null }),
    },
  };
}

/** Opens a socket and completes the connection, as the browser would. */
function connect(p: Page): FakeWebSocket {
  openSocket(p.handlers);
  const ws = socket();
  ws.onopen?.();
  return ws;
}

/** Delivers one frame to the page, as a socket message would. */
function deliver(ws: FakeWebSocket, msg: ServerMsg): void {
  ws.onmessage?.({ data: JSON.stringify(msg) });
}

/** Runs time forward past the handshake deadline while the server keeps
 *  beating, so the liveness timer — the page's other reason to close a
 *  silent socket — is never what closes it. */
function outliveHandshake(ws: FakeWebSocket): void {
  for (let elapsed = 0; elapsed < 45_000; elapsed += 10_000) {
    vi.advanceTimersByTime(10_000);
    deliver(ws, { type: 'ping' });
  }
}

beforeEach(() => {
  vi.useFakeTimers();
  FakeWebSocket.last = null;
  vi.stubGlobal('WebSocket', FakeWebSocket);
  vi.stubGlobal('location', { protocol: 'http:', host: 'example.test' });
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('the hello handshake', () => {
  it('says hello on open, before anything else', () => {
    // Given a page opening its socket.
    const p = page();

    // When the connection completes.
    const ws = connect(p);

    // Then the first and only thing sent is hello.
    expect(ws.sent.map((m) => m.type)).toEqual(['hello']);
  });

  it.each([
    ['session_meta', { type: 'session_meta' } as ServerMsg],
    ['transcript_tail', { type: 'transcript_tail' } as ServerMsg],
    ['entry_upsert', { type: 'entry_upsert', session_id: 's1', index: 0, entry: { entry: { id: 'e1' } } } as unknown as ServerMsg],
    ['entries_page', { type: 'entries_page' } as ServerMsg],
    ['current', { type: 'current' } as ServerMsg],
  ])('%s ends the wait', (_label, frame) => {
    // Given a connected socket, waiting on hello.
    const p = page();
    const ws = connect(p);

    // When the frame lands, and time passes the handshake deadline with the
    // server still beating.
    deliver(ws, frame);
    outliveHandshake(ws);

    // Then the socket was not closed for going unanswered.
    expect(ws.closed).toBe(false);
  });

  it('a sessions frame alone does not end the wait', () => {
    // Given a connected socket, waiting on hello.
    const p = page();
    const ws = connect(p);

    // When the list frame lands — pushed on every list change, so it can
    // arrive before the header — and the handshake deadline passes.
    deliver(ws, { type: 'sessions', rows: [], library: [], hydrating: false });
    vi.advanceTimersByTime(45_000);

    // Then the socket is closed: the list is not an answer to hello.
    expect(ws.closed).toBe(true);
  });

  it('a heartbeat does not end the wait', () => {
    // Given a connected socket, waiting on hello.
    const p = page();
    const ws = connect(p);

    // When the server pings but never answers, and the deadline passes.
    deliver(ws, { type: 'ping' });
    vi.advanceTimersByTime(45_000);

    // Then the socket is closed.
    expect(ws.closed).toBe(true);
  });

  it('resets the backoff once hello is answered', () => {
    // Given a connected socket that has been answered.
    const p = page();
    const ws = connect(p);
    deliver(ws, { type: 'current' });

    // When the connection drops.
    ws.onclose?.();
    vi.advanceTimersByTime(250);

    // Then the page reconnects at the shortest delay, a fresh attempt.
    expect(FakeWebSocket.last).not.toBe(ws);
    expect(p.states).toEqual(['connecting', 'open', 'closed', 'connecting']);
  });

  it('backs off on a socket that opens but never answers', () => {
    // Given a connected socket that times out unanswered, then a second one
    // that does the same.
    const p = page();
    const first = connect(p);
    vi.advanceTimersByTime(45_000);
    first.onclose?.();
    vi.advanceTimersByTime(250);
    const second = socket();
    second.onopen?.();
    vi.advanceTimersByTime(45_000);
    second.onclose?.();

    // When the shortest backoff delay passes after the second failure.
    vi.advanceTimersByTime(250);

    // Then the page has not retried yet: the backoff grew, because neither
    // socket was ever answered.
    expect(FakeWebSocket.last).toBe(second);
    vi.advanceTimersByTime(250);
    expect(FakeWebSocket.last).not.toBe(second);
  });
});

describe('the hello timeout', () => {
  it('does not close an unanswered socket before 45 seconds', () => {
    // Given a connected socket that has answered nothing.
    const p = page();
    const ws = connect(p);

    // When 44 seconds pass.
    vi.advanceTimersByTime(44_000);

    // Then the socket is still open.
    expect(ws.closed).toBe(false);
  });

  it('closes an unanswered socket at 45 seconds', () => {
    // Given a connected socket that has answered nothing.
    const p = page();
    const ws = connect(p);

    // When 45 seconds pass.
    vi.advanceTimersByTime(45_000);

    // Then the socket is closed.
    expect(ws.closed).toBe(true);
  });
});
