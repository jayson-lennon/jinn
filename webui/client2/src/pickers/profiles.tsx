// The profile picker: the profiles saved in jinn.toml, the active session's
// own marked, with a filter, a delete square on each row, and — beside the
// filter box — the `+` that opens the name prompt saving the session as a
// new profile.
//
// The rows live in the store and are the server's own — this component only
// renders them and forwards four requests. A request's answer is a
// `profile_result`: an empty message when it stood, otherwise the sentence
// saying why it did not, which the surface that asked shows rather than a
// toast. A load that stands closes the picker, because loading is the
// picker's one job; a save that stands closes the prompt and the picker;
// a delete that stands leaves the picker open on the rows that remain.
//
// The name prompt is this component's own view state, like every modal's
// open flag. It sits over the picker, and the two share one Escape
// listener: the picker's would run first (it was registered first) and
// close both, so the listener asks the prompt first and leaves the picker
// alone while the prompt is open.
//
// A save's answer is what closes the prompt: the store counts profile
// results, and a save that was sent and answered with no refusal has done
// its job, so the prompt and the picker both close.

import { For, Show, createEffect, createSignal, onCleanup } from 'solid-js';
import type { JSX } from '@solidjs/web';
import type { ClientMsg, ProfileRow } from '../protocol/protocol';
import { FilterableModal } from './filterable_modal';
import { Runs } from './runs';

type Send = (msg: ClientMsg) => void;

export interface ProfilesModalProps {
  /** The rows, as the store holds them. */
  readonly rows: readonly ProfileRow[];
  /** The filter, so the input shows what was typed. */
  readonly filter: string;
  /** Asks for rows matching the new filter text. */
  readonly onFilter: (value: string) => void;
  /** Which request the last profile result answered, or null before any. */
  readonly answered: 'load' | 'save' | 'delete' | null;
  /** The refusal the last profile result carried; empty when it stood. */
  readonly refusal: string;
  /** How many profile results have arrived; a change is a new answer. */
  readonly resultId: number;
  /** Closes the picker. */
  readonly onClose: () => void;
  /** Sends a request to the server. */
  readonly send: Send;
  /** True while the rows are still on their way. */
  readonly loading?: boolean;
}

export function ProfilesModal(props: ProfilesModalProps): JSX.Element {
  const [naming, setNaming] = createSignal(false);

  // One listener for both layers. While the prompt is open, Escape is its
  // cancel and the picker must not see it; `stopImmediatePropagation` is
  // what keeps this from reaching the modal shell's own listener.
  const onKeydown = (event: KeyboardEvent): void => {
    if (event.key !== 'Escape' || !naming()) return;
    event.stopImmediatePropagation();
    props.send({ type: 'profile_rows', filter: props.filter });
    setNaming(false);
  };
  document.addEventListener('keydown', onKeydown, true);
  onCleanup(() => document.removeEventListener('keydown', onKeydown, true));

  // The result a save is waiting for: set when the save is sent, so the
  // next result is known to be its answer and not a delete's. Its result
  // is stamped `save`, so the prompt shows its own refusal and no other's.
  const [awaitingSave, setAwaitingSave] = createSignal<number | null>(null);
  const save = (name: string): void => {
    props.send({ type: 'save_profile', name });
    setAwaitingSave(props.resultId + 1);
  };
  createEffect(
    // Compute (tracked): whether the save's own answer has landed.
    () =>
      awaitingSave() !== null &&
      props.answered === 'save' &&
      awaitingSave() === props.resultId,
    // Effect (untracked): a refusal keeps the prompt open on its message; a
    // save that stood has done its job, and the picker's with it.
    (answered) => {
      if (!answered) return;
      setAwaitingSave(null);
      if (props.refusal === '') {
        setNaming(false);
        props.onClose();
      }
    },
  );

  const load = (name: string): void => {
    props.send({ type: 'load_profile', name });
    props.onClose();
  };

  return (
    <>
      <FilterableModal
        label="Session profile"
        testId="profile"
        placeholder="Filter profiles…"
        filter={props.filter}
        onFilter={props.onFilter}
        onClose={props.onClose}
        loading={props.loading}
        filterTrailing={
          <button
            type="button"
            class="profile-save"
            data-testid="profile-save"
            aria-label="Save this session as a profile"
            title="Save as profile"
            onClick={() => setNaming(true)}
          >
            +
          </button>
        }
      >
        <ul class="modal-list picker-rows profile-rows" data-testid="profile-rows">
          <For each={props.rows}>
            {(row) => (
              <li>
                {/* The row is a skills row: the click target is the whole
                    line but the square at its end, and it is the square
                    that deletes. The two are disjoint buttons, so a click
                    can never mean both. */}
                <div
                  class="profile-row"
                  data-testid="profile-row"
                  data-profile={row.name}
                  data-active={row.is_active ? 'true' : 'false'}
                >
                  <button
                    type="button"
                    class="profile-load"
                    aria-current={row.is_active ? 'true' : undefined}
                    onClick={() => load(row.name)}
                  >
                    <span class="profile-marker" aria-hidden="true">
                      {row.is_active ? '\u25CF' : '\u25CB'}
                    </span>
                    <span class="profile-name">
                      <Runs runs={row.name_runs} />
                    </span>
                  </button>
                  <button
                    type="button"
                    class="profile-delete"
                    data-testid="profile-delete"
                    aria-label={`Delete ${row.name}`}
                    title="Delete"
                    onClick={() => props.send({ type: 'delete_profile', name: row.name })}
                  >
                    &times;
                  </button>
                </div>
              </li>
            )}
          </For>
        </ul>
        <Show when={props.answered === 'delete' && props.refusal !== ''}>
          <div class="profile-refusal" role="alert" data-testid="profile-refusal">
            {props.refusal}
          </div>
        </Show>
      </FilterableModal>
      <Show when={naming()}>
        <ProfileNamePrompt
          refusal={props.answered === 'save' ? props.refusal : ''}
          onCancel={() => setNaming(false)}
          onSave={save}
        />
      </Show>
    </>
  );
}

/** The name prompt over the picker: one field, Save and Cancel. */
function ProfileNamePrompt(props: {
  readonly refusal: string;
  readonly onCancel: () => void;
  /** Sends the trimmed-blank check's survivor to save. */
  readonly onSave: (name: string) => void;
}): JSX.Element {
  const [name, setName] = createSignal('');

  // A dynamically mounted field's autofocus attribute never focuses it, so
  // the focus is given here, on the element.
  const mountField = (el: HTMLInputElement): void => {
    queueMicrotask(() => el.focus());
  };

  const blank = (): boolean => name().trim() === '';

  const submit = (): void => {
    if (blank()) return;
    props.onSave(name());
  };

  // The picker owns Escape while this prompt is open (see the picker), so
  // this listener only turns Enter into Save.
  const onKeydown = (event: KeyboardEvent): void => {
    if (event.key !== 'Enter') return;
    event.preventDefault();
    submit();
  };

  return (
    <div class="modal-backdrop profile-name-backdrop">
      <div
        class="modal cwd-modal profile-name-modal"
        role="dialog"
        aria-label="Save as profile"
        data-testid="profile-name-modal"
      >
        <h2 class="cwd-title">Save as profile</h2>
        <input
          class="cwd-input"
          data-testid="profile-name-input"
          spellcheck={false}
          placeholder="Profile name"
          ref={mountField}
          value={name()}
          onInput={(e) => setName(e.currentTarget.value)}
          onKeyDown={onKeydown}
        />
        {/* A refusal stays until the name is edited: the sentence names what
            was wrong with the last attempt, not with the text being typed. */}
        <div
          class="cwd-footer"
          data-tone={props.refusal === '' ? 'none' : 'bad'}
          data-testid="profile-name-footer"
        >
          {props.refusal === '' ? 'saves this session\u2019s current settings' : props.refusal}
        </div>
        <div class="cwd-actions">
          <button type="button" class="cwd-cancel" data-testid="profile-name-cancel" onClick={props.onCancel}>
            Cancel
          </button>
          <button
            type="button"
            class="cwd-accept"
            data-testid="profile-name-save"
            disabled={blank()}
            onClick={submit}
          >
            Save
          </button>
        </div>
      </div>
    </div>
  );
}
