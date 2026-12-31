// One clip's upload: the browser's side of the upload route.
//
// A clip never rides the socket. The page POSTs its bytes here and keeps
// the id the server answers with; the send that follows names that id.
// The cap is checked before the request — the browser knows the size — so
// an oversized clip never starts an upload that would be refused at its
// end; the server checks again, since a page is not trusted.

import { capRefusal, kindOfMediaType } from './capture_media';
import type { ClipUpload } from '../protocol/protocol';

/** What an upload can fail with: the cap's own sentence, the server's
 *  refusal, or a transport that did not answer. */
export class UploadRefused extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'UploadRefused';
  }
}

/** The upload route's answer. */
export interface UploadAnswer {
  id: string;
}

/** The route's path. The server keys a clip by id alone, so the session
 *  segment is a placeholder the route does not read. */
export const UPLOAD_PATH = '/upload/current';

/** The `fetch` a test can swap in: the global one by default. */
export type Fetch = typeof fetch;

/**
 * Uploads one clip and returns the chip the composer shows for it.
 *
 * Refuses, without a request, a clip over its cap or one whose type names
 * no clip. Refuses with the server's sentence when the route answers
 * anything but 200.
 */
export async function uploadClip(
  blob: Blob,
  name: string,
  options: { durationMs: number | null; thumbnail: string | null; fetch?: Fetch },
): Promise<ClipUpload> {
  const kind = kindOfMediaType(blob.type);
  if (kind !== 'video' && kind !== 'audio') {
    throw new UploadRefused(`"${name}" is not a video or audio clip`);
  }
  const refusal = capRefusal(kind, blob.size);
  if (refusal !== null) throw new UploadRefused(refusal);

  const doFetch = options.fetch ?? fetch;
  const headers: Record<string, string> = {
    'Content-Type': blob.type,
    'X-Clip-Name': name,
  };
  if (options.durationMs !== null) headers['X-Clip-Duration-Ms'] = String(options.durationMs);
  const response = await doFetch(UPLOAD_PATH, { method: 'POST', headers, body: blob });
  if (!response.ok) {
    const sentence = await response.text().catch(() => '');
    throw new UploadRefused(
      sentence ||
        `the server refused "${name}" (${response.status})`,
    );
  }
  const answer = (await response.json()) as Partial<UploadAnswer>;
  if (typeof answer.id !== 'string') {
    throw new UploadRefused(`the server did not name an id for "${name}"`);
  }
  return {
    id: answer.id,
    name,
    kind,
    media_type: blob.type,
    duration_ms: options.durationMs,
    thumbnail: options.thumbnail,
  };
}
