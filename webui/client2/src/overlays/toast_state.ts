// The toast stack: every refusal and failure the server reports, and every
// confirmation the page raises itself, as transient notices the page shows
// until they are dismissed.
//
// A toast is not the session's. A snapshot leaves them, because a refusal
// raised by an action is a fact about what the user just asked for, not
// about which session the page is viewing. The toast component owns each
// notice's lifetime; this file only stacks and removes them.

import type { ClientStore } from '../store/store';
import { resolveLoadingAfterError } from './session_load';
import type { ServerMsg } from '../protocol/protocol';

/** What a notice is: a refusal or failure, drawn with the danger edge, or a
 *  confirmation the user asked for, drawn with the accent edge. The row is
 *  the same otherwise — same surface, same tap to dismiss. */
export type ToastKind = 'info' | 'error';

/** One transient notice the page shows until it is dismissed. */
export interface Toast {
  readonly id: number;
  readonly message: string;
  readonly kind: ToastKind;
}

let toastCounter = 0;

/** Stacks one notice. The toast component owns each notice's lifetime. A
 *  notice is an error unless told otherwise, since a refusal is what the
 *  stack was built for. */
export function pushToast(store: ClientStore, message: string, kind: ToastKind = 'error'): void {
  const id = toastCounter++;
  store.set((s) => {
    s.toasts = [...s.toasts, { id, message, kind }];
  });
}

/** Removes one notice, by id. */
export function dismissToast(store: ClientStore, id: number): void {
  store.set((s) => {
    s.toasts = s.toasts.filter((t) => t.id !== id);
  });
}

/** `error`: every refusal and every failure the server reports is one
 *  notice, and it ends any wait: the request it answers will never bring a
 *  snapshot, and the overlay must not outlive the answer. */
export function applyError(store: ClientStore, msg: Extract<ServerMsg, { type: 'error' }>): void {
  pushToast(store, msg.message);
  store.set((s) => {
    resolveLoadingAfterError(s);
  });
}
