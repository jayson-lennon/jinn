import { describe, expect, it, vi } from 'vitest';
import { MAX_VIDEO_BYTES } from './capture_media';
import { uploadClip } from './upload';

function fetchAnswering(status: number, body: unknown): ReturnType<typeof vi.fn> {
  return vi.fn().mockResolvedValue(
    new Response(typeof body === 'string' ? body : JSON.stringify(body), {
      status,
      headers: { 'Content-Type': 'application/json' },
    }),
  );
}

describe('uploadClip', () => {
  it('posts the bytes with the type, name, and duration, and keeps the id', async () => {
    // Given a small video blob and a route that answers an id.
    const fetch = fetchAnswering(200, { id: 'clip-1' });
    const blob = new Blob([new Uint8Array(4)], { type: 'video/webm' });

    // When uploading it.
    const clip = await uploadClip(blob, 'take.webm', {
      durationMs: 12_000,
      thumbnail: null,
      fetch: fetch as unknown as typeof globalThis.fetch,
    });

    // Then the request carried the clip and its facts, and the chip holds the id.
    const [path, init] = fetch.mock.calls[0] as [string, RequestInit];
    expect(path).toBe('/upload/current');
    expect(init.method).toBe('POST');
    expect((init.headers as Record<string, string>)['Content-Type']).toBe('video/webm');
    expect((init.headers as Record<string, string>)['X-Clip-Name']).toBe('take.webm');
    expect((init.headers as Record<string, string>)['X-Clip-Duration-Ms']).toBe('12000');
    expect(clip).toEqual({
      id: 'clip-1',
      name: 'take.webm',
      kind: 'video',
      media_type: 'video/webm',
      duration_ms: 12_000,
      thumbnail: null,
    });
  });

  it('refuses a video over 50 MB before any request is made', async () => {
    // Given a 50 MB + 1 byte video and a fetch that must never be called.
    const fetch = vi.fn();
    const blob = new Blob([new Uint8Array(MAX_VIDEO_BYTES + 1)], { type: 'video/webm' });

    // When uploading it.
    const attempt = uploadClip(blob, 'big.webm', {
      durationMs: null,
      thumbnail: null,
      fetch: fetch as unknown as typeof globalThis.fetch,
    });

    // Then the browser refuses with the cap's sentence and sends nothing.
    await expect(attempt).rejects.toThrow(
      'this video clip is 50.0 MB but the limit is 50.0 MB — trim it and try again',
    );
    expect(fetch).not.toHaveBeenCalled();
  });

  it('refuses a file that is not a clip', async () => {
    // Given a blob typed as text.
    const fetch = vi.fn();
    const blob = new Blob([new Uint8Array(4)], { type: 'text/plain' });

    // When uploading it.
    // Then it is refused before any request.
    await expect(
      uploadClip(blob, 'notes.txt', {
        durationMs: null,
        thumbnail: null,
        fetch: fetch as unknown as typeof globalThis.fetch,
      }),
    ).rejects.toThrow('is not a video or audio clip');
    expect(fetch).not.toHaveBeenCalled();
  });

  it('refuses with the server’s sentence when the route answers 413', async () => {
    // Given a route that answers a refusal.
    const fetch = fetchAnswering(413, 'this audio clip is 20.0 MB but the limit is 20.0 MB — trim it and try again');
    const blob = new Blob([new Uint8Array(4)], { type: 'audio/webm' });

    // When uploading.
    // Then the server's own sentence is what the user reads.
    await expect(
      uploadClip(blob, 'long.webm', {
        durationMs: null,
        thumbnail: null,
        fetch: fetch as unknown as typeof globalThis.fetch,
      }),
    ).rejects.toThrow('this audio clip is 20.0 MB but the limit is 20.0 MB');
  });
});
