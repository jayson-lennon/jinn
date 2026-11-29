// @vitest-environment jsdom
// The one clipboard write, on both of its paths: the modern API while the
// browser exposes it, the legacy exec command otherwise, and a plain false
// when neither puts the text on the clipboard.
//
// jsdom has neither path, so each test installs the one it exercises —
// `navigator.clipboard` as a property on the real `navigator`, and
// `execCommand` as a spy on `document` — and the file restores both after.

import { describe, it, expect, vi, afterEach } from 'vitest';
import { copyText } from './clipboard';

/** Installs a modern clipboard whose `writeText` is the given spy. */
function modernClipboard(writeText: () => Promise<void>): ReturnType<typeof vi.fn> {
  const spy = vi.fn(writeText);
  Object.defineProperty(navigator, 'clipboard', {
    configurable: true,
    value: { writeText: spy },
  });
  return spy;
}

/** Installs the legacy `execCommand` on `document`, answering `answer`. */
function legacyExec(answer: boolean): ReturnType<typeof vi.fn> {
  const spy = vi.fn((): boolean => answer);
  Object.defineProperty(document, 'execCommand', {
    configurable: true,
    value: spy,
  });
  return spy;
}

/** Installs the legacy `execCommand` on `document`, recording every textarea
 *  in the document at the moment it runs, then answering `answer`. */
function legacyExecSeeingTextareas(answer: boolean): HTMLTextAreaElement[] {
  const seen: HTMLTextAreaElement[] = [];
  Object.defineProperty(document, 'execCommand', {
    configurable: true,
    value: vi.fn((): boolean => {
      seen.push(...Array.from(document.querySelectorAll('textarea')));
      return answer;
    }),
  });
  return seen;
}

afterEach(() => {
  vi.restoreAllMocks();
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: undefined });
  Object.defineProperty(document, 'execCommand', { configurable: true, value: undefined });
});

describe('copyText', () => {
  it('writes through the modern API when the browser exposes it', async () => {
    // Given a modern clipboard that accepts the write.
    const writeText = modernClipboard(async () => undefined);
    const exec = legacyExec(true);

    // When copying.
    const ok = await copyText('abc');

    // Then the write went through the modern API alone.
    expect(ok).toBe(true);
    expect(writeText).toHaveBeenCalledWith('abc');
    expect(exec).not.toHaveBeenCalled();
  });

  it('falls back to the legacy command when the modern API is absent', async () => {
    // Given no modern clipboard, and a legacy command that copies.
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: undefined });
    const exec = legacyExec(true);

    // When copying.
    const ok = await copyText('abc');

    // Then the legacy command copied the text.
    expect(ok).toBe(true);
    expect(exec).toHaveBeenCalledWith('copy');
  });

  it('falls back when the modern API refuses the write', async () => {
    // Given a modern clipboard that rejects, and a legacy command that copies.
    modernClipboard(async () => {
      throw new Error('denied');
    });
    const exec = legacyExec(true);

    // When copying.
    const ok = await copyText('abc');

    // Then the legacy command copied the text.
    expect(ok).toBe(true);
    expect(exec).toHaveBeenCalledWith('copy');
  });

  it('resolves false when both paths refuse', async () => {
    // Given a modern clipboard that rejects, and a legacy command that refuses.
    modernClipboard(async () => {
      throw new Error('denied');
    });
    const exec = legacyExec(false);

    // When copying.
    const ok = await copyText('abc');

    // Then nothing was copied.
    expect(ok).toBe(false);
    expect(exec).toHaveBeenCalledWith('copy');
  });

  it('resolves false when the legacy command throws', async () => {
    // Given no modern clipboard, and a legacy command that throws.
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: undefined });
    Object.defineProperty(document, 'execCommand', {
      configurable: true,
      value: vi.fn((): boolean => {
        throw new Error('unsupported');
      }),
    });

    // When copying.
    const ok = await copyText('abc');

    // Then the write reports false rather than rejecting.
    expect(ok).toBe(false);
  });

  it('removes the fallback textarea from the document after the copy', async () => {
    // Given no modern clipboard, and a legacy command that sees the
    // textarea while it runs.
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: undefined });
    const seen = legacyExecSeeingTextareas(true);

    // When copying.
    const ok = await copyText('abc');

    // Then the textarea held the text during the copy, and is gone after.
    expect(ok).toBe(true);
    expect(seen.length).toBe(1);
    expect(seen[0]?.value).toBe('abc');
    expect(document.querySelectorAll('textarea')).toHaveLength(0);
  });
});
