// The lightbox: which picture is open at full size, over the page.
//
// The state is a module-level signal and nothing more. It is view state the
// browser owns — a reading posture, like the dash's open flag — and never
// crosses the socket, so it has no place in the store. A tool result's
// thumbnail names the picture by its attachment-route address, and the
// lightbox shows that same address: the route is immutable, so the full-size
// `<img>` is the bytes the thumbnail already cached.

import { createSignal } from 'solid-js';

const [lightboxUrl, setLightboxUrl] = createSignal<string | null>(null);

/** The attachment-route address of the open picture, or null when none is. */
export { lightboxUrl };

/** Opens `url` at full size over the page. */
export function openLightbox(url: string): void {
  setLightboxUrl(url);
}

/** Closes the lightbox, whichever way it was dismissed. */
export function closeLightbox(): void {
  setLightboxUrl(null);
}
