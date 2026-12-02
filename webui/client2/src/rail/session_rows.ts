// The session rows: the rail's two lists, and the title the title bar and
// the row share.
//
// Both lists are the server's own. A `sessions` frame replaces them whole
// and carries the hydration flag. A `title` frame arrives from the rename
// reply and from the server's tick, which pushes any loaded session whose
// title changed — a first-message mint, a rename in the terminal, a rename
// on another page — and one frame updates every place the title is drawn:
// the row, in whichever list it sits, always; the bar, which describes the
// viewed session, only when the frame names it.

import type { ClientStore } from '../store/store';
import { belongsToViewedSession } from '../store/store';
import { saveLastSeen, viewedRowIsReadOnly, viewedRowSettledAt } from './last_seen';
import { notifySettles, pageChannel } from '../notifications/notify';
import type { ServerMsg, SessionRow } from '../protocol/protocol';

/** `sessions`: both lists, and the hydration flag every session-list frame sets. */
export function applySessions(store: ClientStore, msg: Extract<ServerMsg, { type: 'sessions' }>): void {
  // While a session is viewed, each settle it reports is seen: copy
  // the server's own time, so the comparison is exact rather than
  // against the browser's clock. The viewed session's row is in
  // whichever list holds it. A frame with no such settle changes
  // nothing, and the hot path then skips the storage write.
  const viewed = store.state.sessionId;
  const settled = viewed === null ? null : viewedRowSettledAt(viewed, msg.rows, msg.library);
  const readOnly = viewed !== null && viewedRowIsReadOnly(viewed, msg.rows, msg.library);
  // Only a settle the map does not already hold is a change; the same
  // time arrives on every history append of the viewed session.
  const changed = settled !== null && store.state.lastSeen[viewed ?? ''] !== settled;
  store.set((s) => {
    s.sessions = msg.rows;
    s.library = msg.library;
    s.hydrating = msg.hydrating;
    s.sessionReadOnly = readOnly;
    if (viewed !== null && settled !== null) {
      s.lastSeen[viewed] = settled;
    }
  });
  if (changed) {
    saveLastSeen(store.state.lastSeen, msg.rows, msg.library);
  }
  // The live-socket path to a banner: a settle that is new since the last
  // list, posted to the worker while the page is hidden. It keeps its own
  // memory — the gold mark's last-seen map is written for the viewed
  // session on every frame and cannot say whether a settle is new.
  notifySettles([...msg.rows, ...msg.library], pageChannel);
}

/** `title`: the sidebar row, and the bar when the frame names the viewed
 *  session — from one frame.
 *
 *  The row is updated in whichever list holds it, whatever session the frame
 *  names: the server pushes a title for any loaded session, and a row that
 *  ignored its own frame would disagree with the bar as soon as the page
 *  switched to it. The bar describes the viewed session and is written only
 *  for it, so the bar and the row of the viewed session cannot disagree. */
export function applyTitle(store: ClientStore, msg: Extract<ServerMsg, { type: 'title' }>): void {
  // Read before the setter: the guard is a fact about the page, not a
  // write, and reading it first keeps the setter a pure update.
  const viewed = belongsToViewedSession(store, msg.session_id);
  store.set((s) => {
    if (viewed) s.title = msg.title;
    const retitle = (row: SessionRow): SessionRow =>
      row.session_id === msg.session_id ? { ...row, title: msg.title } : row;
    s.sessions = s.sessions.map(retitle);
    s.library = s.library.map(retitle);
  });
}
