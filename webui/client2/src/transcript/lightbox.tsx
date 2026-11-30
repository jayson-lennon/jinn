// The lightbox: one picture at full size, over the page.
//
// Opened by a tap on a tool result's thumbnail. Three ways out, every one of
// them the same close: Escape, a tap on the scrim, and the ✕. The scrim is
// the close target and the picture is not — a tap on the picture itself
// lands on the `<img>`, a child, and is left alone.

import { Show, createEffect, onCleanup } from 'solid-js';
import type { JSX } from '@solidjs/web';
import { closeLightbox, lightboxUrl } from './lightbox_state';

export function Lightbox(): JSX.Element {
  // Escape closes the lightbox. The listener lives only while the lightbox
  // is open, so it is registered after every overlay that was already open —
  // full-screen transcript mode, an entry menu — and hears the key first.
  // Listeners on one target run in registration order, and only
  // `stopImmediatePropagation` claims the key from a later listener on the
  // same target; `stopPropagation` never does. So the first Escape closes
  // the lightbox alone, and a second is what reaches the layer beneath.
  createEffect(
    // Compute (tracked): whether the lightbox is open.
    () => lightboxUrl() !== null,
    // Effect (untracked): register the listener while open, remove it when
    // the lightbox closes.
    (open) => {
      if (!open) return;
      const onKeydown = (event: KeyboardEvent): void => {
        if (event.key !== 'Escape') return;
        closeLightbox();
        event.stopImmediatePropagation();
      };
      document.addEventListener('keydown', onKeydown);
      onCleanup(() => document.removeEventListener('keydown', onKeydown));
    },
  );

  return (
    <Show when={lightboxUrl() !== null}>
      <div
        class="lightbox"
        role="dialog"
        aria-label="Image"
        data-testid="lightbox"
        onClick={(event) => {
          if (event.target === event.currentTarget) closeLightbox();
        }}
      >
        <img class="lightbox-image" src={lightboxUrl() ?? ''} alt="tool result image, full size" />
        <button
          type="button"
          class="lightbox-close"
          data-testid="lightbox-close"
          aria-label="Close"
          onClick={closeLightbox}
        >
          ✕
        </button>
      </div>
    </Show>
  );
}
