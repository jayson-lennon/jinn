// The slow-link banner: the page's one way to say it is waiting, not broken.
//
// On a slow link a request and its answer can be seconds apart, and until
// the answer lands a list or a modal is simply empty — which reads as a
// broken page, not a slow one. This bar names the wait. It shows when any
// answer-bearing request has been outstanding for two seconds, and leaves
// the moment the answer lands, so a user on a slow link sees that jinn is
// still working rather than a skeleton that never fills in.
//
// It is a bar in the main column's flow, directly under the status bar —
// not a popup — so it never covers the transcript or blocks the menu, and
// it is visible on every screen including a phone with the drawer closed.

import { Show, createEffect, createSignal, onCleanup } from 'solid-js';
import type { JSX } from '@solidjs/web';
import type { ClientStore } from '../store/store';
import { isSlowLink } from '../store/pending';

/** How often the banner re-checks the age of the outstanding waits. Short
 *  enough that the bar appears within a beat of the threshold, and only
 *  while a wait is outstanding, so an idle page runs no timer. */
const TICK_MS = 500;

export function SlowLinkBanner(props: { store: ClientStore }): JSX.Element {
  const [now, setNow] = createSignal(Date.now());

  // The tick, armed only while a wait is outstanding. Tracked: whether any
  // request is pending. Untracked: the interval that ages them. The split
  // keeps the timer's own writes from re-running the effect.
  let tick: number | null = null;
  createEffect(
    () => Object.keys(props.store.state.pending).length > 0,
    (outstanding) => {
      if (tick !== null) {
        window.clearInterval(tick);
        tick = null;
      }
      if (!outstanding) return;
      tick = window.setInterval(() => setNow(Date.now()), TICK_MS);
    },
  );
  onCleanup(() => {
    if (tick !== null) window.clearInterval(tick);
  });

  const slow = () => isSlowLink(props.store.state.pending, now());

  return (
    <Show when={slow()}>
      <div class="slow-link-banner" role="status" aria-live="polite" data-testid="slow-link-banner">
        <span class="spinner spinner-small" aria-hidden="true"><i /></span>
        <span class="slow-link-text">Loading. Slow link</span>
      </div>
    </Show>
  );
}
