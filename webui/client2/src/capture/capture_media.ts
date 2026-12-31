// The decisions behind clip capture and upload, apart from the browser
// APIs that carry them out.
//
// Which files the `+` picker takes, what cap applies to a clip and whether
// one fits, how long a clip plays as a reader reads it, and which
// `MediaRecorder` mime type to ask for: each is a pure function over plain
// data here, with no `MediaRecorder`, no `FileReader`, and no store, so a
// unit test can reach every one. The overlay and the composer only carry
// out what these decide.

import type { ClipUpload, ClipRef } from '../protocol/protocol';

/** The most bytes a video clip may hold — the server's own cap, mirrored
 *  so the browser refuses before an upload that would be refused after. */
export const MAX_VIDEO_BYTES = 50 * 1024 * 1024;

/** The most bytes an audio clip may hold. */
export const MAX_AUDIO_BYTES = 20 * 1024 * 1024;

/** The three capture tabs. */
export type CaptureTab = 'photo' | 'video' | 'audio';

/** The kind a MIME type names, or `null` for a type that is none of the
 *  three an attachment can be. The prefix decides, so `video/webm` is a
 *  video and `audio/webm` an audio clip whatever the container. */
export function kindOfMediaType(mediaType: string): 'image' | 'video' | 'audio' | null {
  if (mediaType.startsWith('image/')) return 'image';
  if (mediaType.startsWith('video/')) return 'video';
  if (mediaType.startsWith('audio/')) return 'audio';
  return null;
}

/** The files the `+` picker takes: images, videos, and audio — anything
 *  else is passed over. A file with an empty type is passed over too: the
 *  browser could not name what it is, and neither can the server. */
export function attachableFiles(files: readonly File[]): File[] {
  return files.filter((file) => kindOfMediaType(file.type) !== null);
}

/** The cap for a kind of attachment. An image rides the socket under the
 *  server's own image cap, which the browser does not mirror; `null`. */
export function capFor(kind: 'image' | 'video' | 'audio'): number | null {
  switch (kind) {
    case 'video':
      return MAX_VIDEO_BYTES;
    case 'audio':
      return MAX_AUDIO_BYTES;
    default:
      return null;
  }
}

/** The refusal sentence for a clip over its cap: its size, the cap, and
 *  the way out. `null` when the clip fits, or when the kind has no cap. */
export function capRefusal(kind: 'image' | 'video' | 'audio', bytes: number): string | null {
  const cap = capFor(kind);
  if (cap === null || bytes <= cap) return null;
  return `this ${kind} clip is ${humanSize(bytes)} but the limit is ${humanSize(cap)} — trim it and try again`;
}

/** A byte count as a reader reads it: `4.1 MB`, `1.2 MB`, `512 KB`. */
export function humanSize(bytes: number): string {
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(0)} KB`;
  return `${(kb / 1024).toFixed(1)} MB`;
}

/** A playing time as a reader reads it: `0:12`, `1:30`, `12:05`, `1:02:03`. */
export function durationLabel(ms: number): string {
  const total = Math.floor(ms / 1000);
  const seconds = total % 60;
  const minutes = Math.floor(total / 60) % 60;
  const hours = Math.floor(total / 3600);
  if (hours > 0) return `${hours}:${pad(minutes)}:${pad(seconds)}`;
  return `${minutes}:${pad(seconds)}`;
}

function pad(n: number): string {
  return n < 10 ? `0${n}` : `${n}`;
}

/** The `MediaRecorder` mime type to ask the browser for, for a tab, from
 *  the ones it says it can record — or `null` when it can record none of
 *  them, which is the overlay's "this browser cannot record" case. */
export function pickRecordingMimeType(
  tab: CaptureTab,
  supported: readonly string[],
  canRecord: (type: string) => boolean,
): string | null {
  const wanted = tab === 'audio' ? ['audio/webm', 'audio/mp4', 'audio/ogg'] : ['video/webm', 'video/mp4'];
  return wanted.find((type) => canRecord(type)) ?? supported.find((type) => kindOfMediaType(type) === (tab === 'audio' ? 'audio' : 'video')) ?? null;
}

/** The media type a recording's blob reports, normalised to the kind the
 *  tab recorded — a recorder that labels an audio-only WebM `video/webm`
 *  is corrected here, since the browser knows the tab had no camera. */
export function recordedMediaType(tab: CaptureTab, blobType: string): string {
  if (tab === 'audio') {
    return blobType.startsWith('audio/') ? blobType : `audio/${blobType.split('/')[1] ?? 'webm'}`;
  }
  return blobType.startsWith('video/') ? blobType : `video/${blobType.split('/')[1] ?? 'webm'}`;
}

/** The `send` a composer publishes for its clips: the id and name of each,
 *  in chip order — and never a byte. */
export function clipRefs(clips: readonly ClipUpload[]): ClipRef[] {
  return clips.map((clip) => ({ id: clip.id, name: clip.name }));
}

/** A default name for a captured clip, by tab. */
export function captureName(tab: CaptureTab, mediaType: string): string {
  const ext = mediaType.split('/')[1] ?? 'webm';
  return `${tab === 'photo' ? 'photo' : tab}-${Date.now()}.${ext}`;
}
