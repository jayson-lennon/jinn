// The composer: the draft, the pending images and clips, and the one row
// they sit in.
//
// The draft, the chips, and the clips are store state rather than the
// component's own, so a session switch — which replaces the transcript —
// leaves them where they are and the user never loses unsent text. This
// component reads them, writes them, and turns a submit into the one
// message a send or a queue is. Nothing here holds view state of its own
// beyond the draft textarea's ref, so the popup can read the caret, and
// whether the capture overlay is open.
//
// A file that arrives — picked through `+`, pasted, or captured — goes one
// of two ways by its type: an image is read to base64 and rides the socket
// as a chip, as before; a video or audio clip is uploaded over HTTP and
// kept by the id the server answered with, so no clip's bytes ever ride
// the socket. The caps are checked before an upload starts.
//
// The `#` popup is the one thing it draws besides the draft. Whether it is
// open is derived from the caret — re-read on every input, key, click, and
// selection change — so a caret moved out of its token by any means closes
// it. The popup is not a modal: it has no backdrop and never takes focus.

import { createEffect, createSignal, For, Show } from 'solid-js';
import type { JSX } from '@solidjs/web';
import type {
  ClientMsg,
  ClipUpload,
  ImageUpload,
  PromptTemplate,
} from '../protocol/protocol';
import { filterPrompts, findPromptCompletion } from './prompts';
import { type ClientStore, isBusy } from '../store/store';
import { addOptimistic } from '../transcript/transcript_entries';
import { attachableFiles, durationLabel, kindOfMediaType, type CaptureTab } from '../capture/capture_media';
import { uploadClip, UploadRefused } from '../capture/upload';
import { CaptureOverlay, type Captured } from '../capture/capture';
import {
  addChips,
  addClips,
  clearComposer,
  movePromptHighlight,
  pickPrompt,
  promptHighlightOf,
  removeChip,
  removeClip,
  setDraft,
  setPromptCompletion,
} from './composer_state';
import {
  composerKeyAction,
  decideSend,
  hasSendContent,
  isTap,
  type DraftKey,
} from './composer_keys';

export interface ComposerProps {
  store: ClientStore;
  send: (msg: ClientMsg) => void;
}

/** Reads a picked, pasted, or captured image into the wire's base64 shape. */
function readImage(image: Blob, name: string): Promise<ImageUpload> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(reader.error);
    reader.onload = () => {
      const url = typeof reader.result === 'string' ? reader.result : '';
      resolve({ name, data_base64: url.slice(url.indexOf(',') + 1) });
    };
    reader.readAsDataURL(image);
  });
}

/** The files a clipboard event carries that can be attached, if any. */
function pastedFiles(event: ClipboardEvent): File[] {
  const files = event.clipboardData?.files;
  if (!files) return [];
  return attachableFiles(Array.from(files));
}

export function Composer(props: ComposerProps): JSX.Element {
  const busy = (): boolean => isBusy(props.store.state.phase);
  // A decision record is something the user opens to read; there is no
  // conversation to continue, so the composer stays disabled for it.
  const readOnly = (): boolean => props.store.state.sessionReadOnly;
  // How many messages already wait behind the running turn — what tells the
  // user a queued message was taken, since it does not enter the transcript
  // until its turn runs.
  const queueLen = (): number => props.store.state.queueLen;
  const draft = (): string => props.store.state.draft;
  const chips = (): ImageUpload[] => props.store.state.chips;
  const clips = (): ClipUpload[] => props.store.state.clips;
  // A send needs something to send: text, an image, or a clip.
  const hasContent = (): boolean => hasSendContent(draft(), chips(), clips());
  // The attach popup, open or not: the small menu the `+` opens, with a
  // file, the camera, and a recording on it. The capture overlay, and the
  // tab it opens on. View state that lives here because nothing else
  // reads it.
  const [attachMenuOpen, setAttachMenuOpen] = createSignal(false);
  // How far the attach menu is shifted left of its anchor, in pixels, so
  // its right edge stays inside the viewport. Measured when the menu
  // mounts: the anchor is the `+`, and the `+` can sit near the right
  // edge of a narrow screen, where a menu wider than the space to its
  // right would run off it. Zero whenever it fits.
  const [attachMenuShift, setAttachMenuShift] = createSignal(0);
  const [capturing, setCapturing] = createSignal<CaptureTab | null>(null);
  const [attachMenuRef, setAttachMenuRef] = createSignal<HTMLElement | undefined>();
  const [attachButtonRef, setAttachButtonRef] = createSignal<HTMLElement | undefined>();
  // Escape closes the popup while it is open. The listener is registered
  // only while open and removed on the close, as the effect's own return:
  // a listener left on `document` after the menu closed would claim
  // Escape from the capture overlay that opened in its place.
  createEffect(
    () => attachMenuOpen(),
    (open) => {
      if (!open) return undefined;
      const onKeydown = (event: KeyboardEvent): void => {
        if (event.key !== 'Escape') return;
        setAttachMenuOpen(false);
        event.stopImmediatePropagation();
      };
      document.addEventListener('keydown', onKeydown);
      return () => document.removeEventListener('keydown', onKeydown);
    },
  );
  // A pointer down anywhere outside the popup — the `+` included, whose
  // own click toggles — closes it. Registered in the capture phase so the
  // close lands before any other handler reads the open state.
  createEffect(
    () => attachMenuOpen(),
    (open) => {
      if (!open) return undefined;
      const onPointerdown = (event: PointerEvent): void => {
        const menu = attachMenuRef();
        const button = attachButtonRef();
        const target = event.target as Node;
        if (menu !== undefined && menu.contains(target)) return;
        if (button !== undefined && button.contains(target)) return;
        setAttachMenuOpen(false);
      };
      document.addEventListener('pointerdown', onPointerdown, true);
      return () => document.removeEventListener('pointerdown', onPointerdown, true);
    },
  );
  // Why the last attach was refused, shown under the chips until the next.
  const [attachNotice, setAttachNotice] = createSignal<string | null>(null);

  const placeholder = (): string => {
    if (readOnly()) return 'read-only record';
    if (!busy()) return 'Message jinn…';
    return queueLen() === 0
      ? 'Queue a message for after this turn…'
      : `Queue a message, ${queueLen()} already queued`;
  };

  // The draft's textarea, read for the caret. A signal so the popup, which
  // is rendered beside the textarea, re-renders once the ref is set.
  const [draftRef, setDraftRef] = createSignal<HTMLTextAreaElement | undefined>();
  const caret = (): number => draftRef()?.selectionStart ?? 0;

  // The popup's rows: the session's templates filtered by what follows the
  // `#` the caret sits in. Derived, never stored, so a new list from the
  // server re-filters an open popup in place.
  const completion = () => props.store.state.promptCompletion;
  const rows = (): PromptTemplate[] =>
    filterPrompts(props.store.state.promptTemplates, completion()?.filter ?? '');
  const highlight = (): number => promptHighlightOf(props.store, rows().length);

  /** Re-derives the completion from where the caret is now. */
  const syncCompletion = (): void => {
    const textarea = draftRef();
    if (textarea === undefined) return;
    setPromptCompletion(
      props.store,
      findPromptCompletion(props.store.state.draft, textarea.selectionStart),
    );
  };

  /** Picks a template and places the caret after the inserted name. */
  // Set while a tap's pick is in flight. A touch ends with the browser
  // moving focus off the textarea — after pointerup, on its own schedule —
  // and a timer cannot be placed after that reliably. So the blur itself
  // is what restores focus, when a pick caused it. Cleared once it has.
  let picking = false;

  const pick = (name: string): void => {
    const at = pickPrompt(props.store, name);
    const textarea = draftRef();
    if (at === null || textarea === undefined) return;
    textarea.setSelectionRange(at, at);
    textarea.focus();
    picking = true;
  };

  /** The draft's blur: a pick's own blur gives focus straight back; any
   *  other blur closes the popup, since there is no caret to complete at. */
  const onDraftBlur = (): void => {
    if (picking) {
      picking = false;
      draftRef()?.focus();
      return;
    }
    setPromptCompletion(props.store, null);
  };

  /** Takes files the picker or a paste offered, each by its kind: an
   *  image to a chip as before, a clip to the upload route and a chip by
   *  id. A refused file leaves a sentence and nothing else. */
  const attach = (files: File[]): void => {
    setAttachMenuOpen(false);
    setAttachNotice(null);
    for (const file of files) {
      const kind = kindOfMediaType(file.type);
      if (kind === 'video' || kind === 'audio') {
        uploadClip(file, file.name || `${kind}.webm`, { durationMs: null, thumbnail: null })
          .then((clip) => addClips(props.store, [clip]))
          .catch((error: unknown) =>
            setAttachNotice(error instanceof Error ? error.message : 'The clip could not be attached.'),
          );
        continue;
      }
      readImage(file, file.name || 'pasted image')
        .then((image) => addChips(props.store, [image]))
        .catch(() => undefined);
    }
  };

  /** Takes one finished capture from the overlay: a photo is an image
   *  chip; a clip is uploaded and kept by id. */
  const onCapture = (captured: Captured): void => {
    setAttachNotice(null);
    if (captured.kind === 'photo') {
      readImage(captured.blob, `photo-${Date.now()}.png`)
        .then((image) => addChips(props.store, [image]))
        .catch(() => undefined);
      return;
    }
    const ext = captured.blob.type.split('/')[1]?.split(';')[0] ?? 'webm';
    const name = `${captured.kind}-${Date.now()}.${ext}`;
    uploadClip(captured.blob, name, {
      durationMs: captured.durationMs,
      thumbnail: captured.thumbnail,
    })
      .then((clip) => addClips(props.store, [clip]))
      .catch((error: unknown) =>
        setAttachNotice(
          error instanceof UploadRefused ? error.message : 'The clip could not be uploaded.',
        ),
      );
  };

  const submit = (): void => {
    if (readOnly()) return;
    // Everything is read before the composer is cleared: the images ride
    // the message, and reading them after the clear would send none.
    const text = draft();
    const images = chips();
    const message = decideSend(text, images, props.store.state.phase, clips());
    if (message === null) return;
    // The message appears now; the server's own entry replaces it.
    if (text.trim() !== '') addOptimistic(props.store, text);
    clearComposer(props.store);
    props.send(message);
  };

  // Set when keydown fully settled a key — Escape closed the popup, Tab
  // picked, an arrow moved only the highlight. The keyup that follows must
  // not re-derive the completion from the unmoved caret, or it would undo
  // the close and the pick, and reset the highlight an arrow just moved.
  let settledKey: string | undefined;

  const onDraftKeyDown = (e: KeyboardEvent): void => {
    // Which key does what is `composerKeyAction`'s decision; this only
    // carries it out. Ctrl+Enter and Shift+Enter send or queue; Enter
    // inserts a newline; an open completion never turns a key into a pick —
    // only Tab picks.
    const action = composerKeyAction(
      { key: e.key, ctrl: e.ctrlKey, shift: e.shiftKey },
      completion() !== null,
      rows().length,
    );
    switch (action.kind) {
      case 'send': {
        e.preventDefault();
        submit();
        return;
      }
      case 'none': {
        return;
      }
      case 'close': {
        e.preventDefault();
        settledKey = e.key;
        setPromptCompletion(props.store, null);
        return;
      }
      case 'move': {
        e.preventDefault();
        settledKey = e.key;
        movePromptHighlight(props.store, rows().length, action.delta);
        return;
      }
      case 'pick': {
        // Tab with nothing to pick never reaches here: the action is `none`
        // instead, and focus moves on as it would with no popup open.
        e.preventDefault();
        settledKey = e.key;
        pick(rows()[highlight()]?.name ?? '');
        return;
      }
    }
    // No fallback arm: an action kind without a case above must fail the
    // type check here, not fall through unperformed.
    const unhandled: never = action;
    return void unhandled;
  };

  /** Re-derives the completion once a key has landed — unless keydown
   *  already settled that key, in which case there is nothing to re-read. */
  const onDraftKeyUp = (e: KeyboardEvent): void => {
    if (settledKey !== undefined) {
      const settled = settledKey === e.key;
      settledKey = undefined;
      if (settled) return;
    }
    syncCompletion();
  };

  // A tap on a popup row picks it — but a finger that moves is a scroll,
  // not a tap. The pointer's down position is remembered, and the pick
  // happens on pointerup only when `isTap` says the pointer stayed within
  // the slop of where it went down. Without this a phone's scroll gesture
  // would pick whatever row the finger happened to land on.
  let pressAt: { x: number; y: number } | undefined;

  const onRowPointerDown = (e: PointerEvent): void => {
    pressAt = { x: e.clientX, y: e.clientY };
    // For a mouse, preventing the default keeps the textarea focused: the
    // browser would otherwise blur it to focus the row. A touch must keep
    // its default so the browser can start a scroll from this row; the
    // focus it loses is restored by the pick, once the gesture is over.
    if (e.pointerType === 'mouse') e.preventDefault();
  };

  // A tap picks on pointerup. A touch ends with the browser moving focus
  // off the textarea right after — and no click reaches the row on a
  // phone — so the pick's own blur is what gives focus back (see
  // `onDraftBlur`). For a mouse a click does follow, and the row swallows
  // it so nothing underneath takes focus.
  const onRowPointerUp = (e: PointerEvent, name: string): void => {
    const at = pressAt;
    pressAt = undefined;
    if (at === undefined) return;
    if (isTap(at.x, at.y, e.clientX, e.clientY)) pick(name);
  };

  /** Swallows the click a mouse tap leaves behind: the popup has closed
   *  and unmounted this row, so an unswallowed click would land on the
   *  transcript and blur the draft. */
  const onRowClick = (e: MouseEvent): void => {
    e.preventDefault();
    e.stopPropagation();
  };

  return (
    <footer class="composer" data-testid="composer">
      <Show when={completion() !== null}>
        <ul class="prompt-popup" role="listbox" data-testid="prompt-popup">
          <Show when={rows().length === 0}>
            <li class="prompt-row muted" data-testid="prompt-empty">
              no prompts found
            </li>
          </Show>
          <For each={rows()}>
            {(template, index) => (
              <li
                class={`prompt-row${index() === highlight() ? ' active' : ''}`}
                data-testid="prompt-row"
                data-prompt={template.name}
                role="option"
                aria-selected={index() === highlight() ? 'true' : 'false'}
                onPointerDown={onRowPointerDown}
                onPointerUp={(e) => onRowPointerUp(e, template.name)}
                // A pointer that left the row, or was cancelled, is no
                // longer a tap on it.
                onPointerLeave={() => (pressAt = undefined)}
                onPointerCancel={() => (pressAt = undefined)}
                // The pick on pointerup closes the popup, which unmounts
                // this row before the browser dispatches its click — so the
                // click lands on whatever is underneath and blurs the
                // draft. Swallowing it here keeps the focus the pick set.
                onClick={onRowClick}
              >
                <span class="prompt-name">{template.name}</span>
                <Show when={template.description}>
                  <span class="prompt-desc"> - {template.description}</span>
                </Show>
              </li>
            )}
          </For>
        </ul>
      </Show>
      <Show when={chips().length > 0 || clips().length > 0}>
        <div class="chips" data-testid="chips">
          <For each={chips()}>
            {(chip, index) => (
              <div class="chip" data-testid="chip" data-chip-name={chip.name}>
                {/* The wire carries no media type — sniffing is the server's
                    job — so the browser is told nothing and figures it out
                    from the bytes. */}
                <img class="chip-img" src={`data:;base64,${chip.data_base64}`} alt="" />
                <span class="chip-name">{chip.name}</span>
                <button
                  type="button"
                  class="chip-x"
                  data-testid="chip-remove"
                  aria-label={`Remove ${chip.name}`}
                  onClick={() => removeChip(props.store, index())}
                >
                  ✕
                </button>
              </div>
            )}
          </For>
          <For each={clips()}>
            {(clip, index) => (
              <div
                class="chip chip-clip"
                data-testid="clip-chip"
                data-clip-name={clip.name}
                data-clip-kind={clip.kind}
              >
                <Show
                  when={clip.thumbnail !== null}
                  fallback={<span class="chip-clip-icon">{clip.kind === 'video' ? '▶' : '♪'}</span>}
                >
                  <img class="chip-img" src={clip.thumbnail ?? ''} alt="" />
                </Show>
                <span class="chip-name">{clip.name}</span>
                <Show when={clip.duration_ms !== null}>
                  <span class="chip-duration" data-testid="clip-duration">
                    {durationLabel(clip.duration_ms ?? 0)}
                  </span>
                </Show>
                <button
                  type="button"
                  class="chip-x"
                  data-testid="clip-remove"
                  aria-label={`Remove ${clip.name}`}
                  onClick={() => removeClip(props.store, index())}
                >
                  ✕
                </button>
              </div>
            )}
          </For>
        </div>
      </Show>
      <Show when={attachNotice() !== null}>
        <p class="attach-notice" data-testid="attach-notice" role="alert">
          {attachNotice()}
        </p>
      </Show>
      <div class="composer-row">
        <textarea
          ref={setDraftRef}
          class="draft"
          data-testid="draft"
          disabled={readOnly()}
          placeholder={placeholder()}
          value={draft()}
          onInput={(e) => {
            setDraft(props.store, e.currentTarget.value);
            syncCompletion();
          }}
          onKeyDown={onDraftKeyDown}
          // The keys the popup does not intercept still move the caret, and
          // the browser applies them after keydown — so the completion is
          // re-read once the key has landed.
          onKeyUp={onDraftKeyUp}
          onClick={syncCompletion}
          onSelect={syncCompletion}
          // Losing focus closes the popup: there is no caret in the draft
          // to complete at anymore.
          onBlur={onDraftBlur}
          onPaste={(e) => {
            const files = pastedFiles(e);
            if (files.length === 0) return;
            e.preventDefault();
            attach(files);
          }}
        />
        {/* The hidden input every file pick goes through, whichever menu
            row opened it. */}
        <input
          type="file"
          data-testid="attach-input"
          accept="image/*,video/*,audio/*"
          multiple
          class="attach-input"
          onChange={(e) => {
            attach(attachableFiles(Array.from(e.currentTarget.files ?? [])));
            e.currentTarget.value = '';
          }}
        />
        {/* The button and its menu share one positioning context, so the
            menu opens directly above the button — not wherever the nearest
            positioned ancestor happens to be. */}
        <div class="attach-wrap">
        <button
          type="button"
          class="attach"
          data-testid="attach"
          ref={setAttachButtonRef}
          title="Attach a file, photo, or recording"
          aria-label="Attach"
          aria-haspopup="menu"
          aria-expanded={attachMenuOpen() ? 'true' : 'false'}
          onClick={() => setAttachMenuOpen((open) => !open)}
        >
          +
        </button>
        <Show when={attachMenuOpen()}>
          <ul
            class="attach-menu"
            role="menu"
            data-testid="attach-menu"
            ref={(element) => {
              setAttachMenuRef(element);
              // The menu has no box until the frame it mounts in is in
              // the document, so the measurement waits for that frame and
              // runs before it paints. Shift by the overflow plus the
              // margin, never past the anchor's own left edge.
              requestAnimationFrame(() => {
                const menu = element.getBoundingClientRect();
                const margin = 12;
                const overflow = menu.right - (window.innerWidth - margin);
                setAttachMenuShift(overflow > 0 ? Math.min(overflow, menu.left - margin) : 0);
              });
            }}
            style={{ left: `${-attachMenuShift()}px` }}
            // The popup is not the draft: a click inside must not reach the
            // draft's blur and close itself before the row's own click.
            onClick={(e) => e.stopPropagation()}
          >
            <li>
              <button
                type="button"
                class="attach-menu-row"
                role="menuitem"
                data-testid="attach-file"
                onClick={() => {
                  setAttachMenuOpen(false);
                  document.querySelector<HTMLInputElement>('[data-testid="attach-input"]')?.click();
                }}
              >
                <span class="attach-menu-icon">📄</span>
                <span>
                  <span class="attach-menu-name">File</span>
                  <span class="attach-menu-desc">Image, video, or audio</span>
                </span>
              </button>
            </li>
            <li>
              <button
                type="button"
                class="attach-menu-row"
                role="menuitem"
                data-testid="attach-camera"
                onClick={() => {
                  setAttachMenuOpen(false);
                  setCapturing('photo');
                }}
              >
                <span class="attach-menu-icon">📷</span>
                <span>
                  <span class="attach-menu-name">Camera</span>
                  <span class="attach-menu-desc">Photo or video</span>
                </span>
              </button>
            </li>
            <li>
              <button
                type="button"
                class="attach-menu-row"
                role="menuitem"
                data-testid="attach-record"
                onClick={() => {
                  setAttachMenuOpen(false);
                  setCapturing('audio');
                }}
              >
                <span class="attach-menu-icon">🎙</span>
                <span>
                  <span class="attach-menu-name">Record</span>
                  <span class="attach-menu-desc">Audio</span>
                </span>
              </button>
            </li>
          </ul>
        </Show>
        </div>
        <Show when={capturing()} keyed>
          {(tab) => (
            <CaptureOverlay
              initialTab={tab}
              onCapture={onCapture}
              onClose={() => setCapturing(null)}
            />
          )}
        </Show>
        <div class="composer-actions">
          <Show
            when={busy()}
            fallback={
              <button
                class="primary"
                data-testid="send"
                onClick={submit}
                disabled={readOnly() || !hasContent()}
              >
                Send
              </button>
            }
          >
            <button
              class="q"
              data-testid="queue"
              onClick={submit}
              disabled={readOnly() || !hasContent()}
            >
              Q
              <Show when={queueLen() > 0}>
                <span class="queue-depth" data-testid="queue-depth">
                  {queueLen()}
                </span>
              </Show>
            </button>
            <button class="cancel" data-testid="cancel" onClick={() => props.send({ type: 'cancel' })}>
              Cancel
            </button>
          </Show>
        </div>
      </div>
    </footer>
  );
}
