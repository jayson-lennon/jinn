// The session status bar: the persona and the profile on the left, the
// context usage figure on the right.
//
// All three are facts the server pushes and the store holds; this component
// renders them and forwards three gestures — a click on the persona name
// opens the persona modal, a click on the profile name opens the profile
// picker, and a click on the figure opens the session dash. The figure is
// the server's own formatted string (the terminal's), so nothing is
// computed here: no colour, no threshold. It is text, and a button.
//
// The profile name is the last profile loaded onto the session, and is
// shown only while the session names one: a session that never had a
// profile loaded has no name and no separator, and its bar is the bar it
// always was.
//
// The two names share the width the figure leaves (statusbar.css), each cut
// with an ellipsis when it does not fit, so the bar stays one row tall at
// every width and the figure is never pushed off.

import { Show } from 'solid-js';
import type { JSX } from '@solidjs/web';

export function StatusBar(props: {
  readonly persona: string;
  readonly profileName: string;
  readonly contextLabel: string;
  readonly onOpenPersona: () => void;
  readonly onOpenProfile: () => void;
  readonly onOpenDash: () => void;
}): JSX.Element {
  return (
    <div class="status-bar" data-testid="status-bar">
      {/* The two names sit in one group so they share the left side's width
          between them, rather than each racing the figure for it. */}
      <div class="status-names" data-testid="status-names">
        <button
          type="button"
          class="status-persona"
          data-testid="status-persona"
          title="Switch persona"
          onClick={props.onOpenPersona}
        >
          {props.persona}
        </button>
        <Show when={props.profileName !== ''}>
          <span class="status-sep" aria-hidden="true" data-testid="status-sep">
            &middot;
          </span>
          <button
            type="button"
            class="status-profile"
            data-testid="status-profile"
            title="Session profile"
            onClick={props.onOpenProfile}
          >
            {props.profileName}
          </button>
        </Show>
      </div>
      <button
        type="button"
        class="status-context"
        data-testid="status-context"
        title="Session dashboard"
        onClick={props.onOpenDash}
      >
        {props.contextLabel}
      </button>
    </div>
  );
}
