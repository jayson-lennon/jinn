// A modal's loading state: the one thing a row-bearing modal shows while
// the rows it asked for are still on their way.
//
// Every such modal clears its rows and asks on open, so until the answer
// lands the list is empty — which, on a slow link, reads as a modal with
// nothing in it rather than one that is waiting. This says it is waiting,
// in the same idiom as the rail's own loading row, and leaves the moment
// the rows land. The "no projects" and "nothing matched" messages are then
// true when they show, because they only show once the answer has arrived.

import type { JSX } from '@solidjs/web';

export function ModalLoading(props: { label?: string }): JSX.Element {
  return (
    <div class="modal-loading" data-testid="modal-loading" role="status" aria-live="polite">
      <span class="spinner spinner-small" aria-hidden="true"><i /></span>
      {props.label ?? 'Loading…'}
    </div>
  );
}
