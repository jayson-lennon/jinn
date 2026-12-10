// Which requests the page is waiting on, and for how long.
//
// A request leaves through `send` and its answer comes back as a frame. On a
// slow link the two can be seconds apart, and until the answer lands the
// page has no way to say whether it is waiting or broken — a modal that
// opened empty, a list that never filled. This is the bookkeeping that lets
// it say so: every answer-bearing request is marked when it is sent and
// cleared when its answer is applied, and the slow-link banner and the
// modals' loading states read the gap.
//
// The pairing lives here and nowhere else. A request is keyed by what it
// waits for, not by its own name, so a request with several possible answers
// (`hello`) and several requests with the same answer shape (the row
// pickers) are both one line each.

import type { ClientMsg, ServerMsg } from '../protocol/protocol';
import type { ClientStore } from './store';

/** The key a request waits under, or `null` when nothing answers it.
 *
 *  A request with no answer is a command the server acts on silently —
 *  a toggle, a rename — and waiting on it would never end. */
export function pendingKey(msg: ClientMsg): string | null {
  switch (msg.type) {
    case 'hello':
      return 'hello';
    case 'activate_session':
      return 'session';
    case 'new_session_options':
      return 'options';
    case 'picker_rows':
    case 'model_rows':
    case 'skill_rows':
    case 'tool_rows':
    case 'mcp_rows':
    case 'persona_rows':
    case 'profile_rows':
    case 'applet_rows':
      return `rows:${msg.type}`;
    case 'more_entries':
      return 'more';
    default:
      return null;
  }
}

/** The waits a frame answers — possibly several, possibly none.
 *
 *  A frame can answer more than one kind of wait: the session header answers
 *  both a hello that could not resume and a session switch, and a page of
 *  entries answers both a scroll-up and a hello that resumed with pages.
 *  The page is waiting on whichever it asked for, so clearing every wait the
 *  frame answers is right — the frame is the answer to each. A frame that
 *  answers nothing is a pushed fact the page never asked for. */
export function answeredKeys(msg: ServerMsg): string[] {
  switch (msg.type) {
    case 'session_meta':
      return ['session', 'hello'];
    case 'transcript_tail':
    case 'entry_upsert':
    case 'current':
      return ['hello'];
    case 'entries_page':
      return ['more', 'hello'];
    case 'new_session_options':
      return ['options'];
    case 'picker_rows':
    case 'model_rows':
    case 'skill_rows':
    case 'tool_rows':
    case 'mcp_rows':
    case 'persona_rows':
    case 'profile_rows':
    case 'applet_rows':
      return [`rows:${msg.type}`];
    default:
      return [];
  }
}

/** How long a request may wait before the link reads as slow. Two seconds:
 *  on a healthy link every answer here lands in well under one, so the
 *  banner never shows for one; and a wait the user notices is one that has
 *  already outlasted their patience, so a shorter threshold would flash the
 *  banner on an ordinary hiccup. */
export const SLOW_LINK_AFTER_MS = 2_000;

/** Marks a request as waiting, stamped with when it was asked. */
export function markPending(store: ClientStore, msg: ClientMsg): void {
  const key = pendingKey(msg);
  if (key === null) return;
  store.set((s) => {
    s.pending[key] = Date.now();
  });
}

/** Clears the wait a frame answers. A frame that answers nothing — a pushed
 *  fact the page never asked for — changes nothing. */
export function clearPending(store: ClientStore, msg: ServerMsg): void {
  const keys = answeredKeys(msg);
  if (keys.length === 0) return;
  store.set((s) => {
    for (const key of keys) delete s.pending[key];
  });
}

/** Whether any request has waited long enough that the link reads as slow.
 *  `now` is passed in so the banner's tick, not a hidden clock, is what
 *  decides. */
export function isSlowLink(pending: Record<string, number>, now: number): boolean {
  return Object.values(pending).some((asked) => now - asked >= SLOW_LINK_AFTER_MS);
}

/** Whether a given wait is still outstanding — the modals' loading state. */
export function isPending(pending: Record<string, number>, key: string): boolean {
  return pending[key] !== undefined;
}
