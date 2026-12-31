// The snapshot: the two frames that replace the page's view of a session.
//
// A page's new view arrives as three frames, in order: the session lists
// (`sessions`), the viewed session's header (`session_meta`), and its
// transcript (`transcript_tail`). The lists have their own arm; this module
// applies the other two.
//
// The two are split so that the small header lands on a slow link while the
// large transcript is still in flight. What that costs is a moment where the
// page holds a new header and no transcript, and the page shows that moment
// honestly: the header clears the transcript and marks it loading, and the
// transcript area reads "Loading transcript…" until the tail lands. It never
// shows the previous session's entries under the new session's title.
//
// The draft and pending images are not the transcript's and are left as they
// are, so following a switch made elsewhere never discards what the user is
// typing.

import type { ClientStore } from './store';
import { indexSnapshot } from '../transcript/transcript_entries';
import { resolveLoadingAfterSnapshot } from '../overlays/session_load';
import { resetSessionPickerRows } from '../pickers/picker_rows';
import { resetMarketDetail } from '../pickers/market_rows';
import { resetDash } from '../dash/dash';
import { resetCwd } from '../cwd/cwd_state';
import type { ServerMsg } from '../protocol/protocol';
import { reloadIfStale } from '../protocol/protocol_version';
import { viewedRowIsReadOnly, markSeenOnSnapshot, saveLastSeen } from '../rail/last_seen';

/** The session the most recent `session_meta` named, as that frame saw it.
 *
 *  The transcript tail checks its session against this rather than against
 *  the store: Solid commits a store write on a microtask, so a tail that
 *  arrives before that commit would read the store's *previous* session and
 *  be dropped as stale — an empty transcript, and a loading state that never
 *  ends. This is written synchronously with the header, so it is right from
 *  the moment the header applies. It is the page's current session for the
 *  tail's purposes only; the store remains what components read. */
let viewedSession: string | null = null;

/** `session_meta`: the viewed session's header, from one frame.
 *
 * It always applies. It replaces which session the page views and every
 * fact about it but its transcript, and it clears the transcript it was
 * showing — that transcript belongs to the session just left. The tail
 * that follows fills it in.
 *
 * The whole header lands in ONE setter. Solid batches writes, and a header
 * split across per-topic setters would let an effect observe a half-applied
 * one — the new session's phase over the old session's title. */
export function applySessionMeta(
  store: ClientStore,
  msg: Extract<ServerMsg, { type: 'session_meta' }>,
): void {
  // First, and before any write: a header from a server speaking another
  // protocol version belongs to a bundle this page is not. The page reloads
  // and this frame is not applied — a half-rendered page is worse than a
  // reload, and the reload lands on the hashed URL of the new bundle. The
  // tail that follows is dropped on its own: it names a session the page
  // never switched to.
  if (reloadIfStale(msg.protocol)) return;
  // Read before the setter: whether this header is the one the page is
  // waiting on, and so must end the loading overlay.
  const loadingId = store.state.loadingSessionId;
  // Written before the setter: the tail that follows may arrive before this
  // write commits, and must still find the session it belongs to.
  viewedSession = msg.session_id;
  store.set((s) => {
    s.sessionId = msg.session_id;
    // The rows arrived in the `sessions` frame before this one, when no
    // session was viewed yet; the viewed session's read-only fact is read
    // off them here, inside the setter, against the rows as the store
    // now holds them.
    s.sessionReadOnly =
      msg.session_id !== null &&
      viewedRowIsReadOnly(msg.session_id, s.sessions, s.library);
    s.phase = msg.phase.phase;
    s.queueLen = msg.phase.queue_len;
    s.modelLabel = msg.model_label;
    // The header's list replaces whatever the last session's model had.
    s.inputModalities = msg.input_modalities ?? [];
    s.title = msg.title;
    s.persona = msg.persona;
    // The figure is the header's own, so the bar is whole on arrival: the
    // tick pushes it only when it changes, and an idle session never does.
    s.contextLabel = msg.context_label;
    s.profileName = msg.profile_name;
    s.revision = msg.revision;
    // The transcript belonged to the session just left. It goes now, and the
    // area reads as loading until this session's tail lands.
    s.entries = [];
    s.entriesBefore = 0;
    s.loadingMore = false;
    s.transcriptLoading = true;
    s.theme = msg.theme;
    s.synced = true;
    // The viewed session's templates. The draft stays — it is the user's —
    // but any open `#` completion closes: the list it was filtering belonged
    // to the session the page just left.
    s.promptTemplates = msg.prompt_templates;
    s.promptCompletion = null;
    s.promptHighlight = null;
    // Not the draft or the chips: they belong to the user, not to the
    // session, and a switch must not take unsent text with it.
    // A different session's picker rows are not the ones the page was
    // looking at; an open modal re-asks for its own rows on open.
    resetSessionPickerRows(s);
    resetMarketDetail(s);
    // The dash describes one session: a switch closes it and drops the
    // other session's facts and any jump still in flight.
    resetDash(s);
    // The change-directory modal's draft is a path for the session the page
    // just left, and its verdict was resolved against the old cwd.
    resetCwd(s);
    resolveLoadingAfterSnapshot(loadingId, msg.session_id, s);
    // The page is now viewing this session, so whatever already settled in
    // it is seen — marked here, from the lists the store holds. The list
    // frame lands *before* this one on a switch, while the page still views
    // the session it left, so it cannot do this; and no further list frame
    // comes until the list changes, so a mark left for it would never clear.
    if (msg.session_id !== null) {
      markSeenOnSnapshot(msg.session_id, s.sessions, s.library, s.lastSeen);
    }
  });
  if (msg.session_id !== null) {
    saveLastSeen(store.state.lastSeen, store.state.sessions, store.state.library);
  }
  // The transcript index follows the store: rebuilt empty, for the empty
  // transcript the header installed.
  indexSnapshot([]);
}

/** `transcript_tail`: the viewed session's transcript, newest part first.
 *
 * Dropped when it names a session the page has already left — a switch
 * made while the tail was in flight, or a header this page refused for its
 * protocol version (which never moved the viewed session). The page never
 * shows one session's entries under another session's title. */
export function applyTranscriptTail(
  store: ClientStore,
  msg: Extract<ServerMsg, { type: 'transcript_tail' }>,
): void {
  // `null` while no header has landed: there is no session to match, and
  // the tail is not the page's.
  if (viewedSession !== msg.session_id) return;
  store.set((s) => {
    s.entries = msg.entries;
    s.entriesBefore = msg.entries_before;
    s.loadingMore = false;
    s.transcriptLoading = false;
  });
  // Indexed from the frame's own array, not the store's. Reading the
  // store's array here left the index naming the session just left,
  // so an upsert for the new session was appended instead of
  // replacing its copy from the tail, and the entry showed twice.
  indexSnapshot(msg.entries);
}
