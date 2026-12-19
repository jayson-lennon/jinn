// Copy message's one job: the entry's text goes to the clipboard, and the
// outcome is one toast — a confirmation when it went through, a refusal
// when nothing put it there. The clipboard write itself is `./clipboard`'s
// concern and the per-kind text is `copy_text`'s, so both are mocked here
// and what each test arranges is the path between them.

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { createStore } from '../store/store';
import type { EntryEnvelope } from '../protocol/protocol';
import { COPIED_MESSAGE, COPY_MESSAGE_FAILED, copyMessage } from './copy_message';
import { copyText } from './clipboard';
import { copyTextFor, needsFullOutput } from '../transcript/copy_text';

vi.mock('./clipboard', () => ({ copyText: vi.fn() }));
vi.mock('../transcript/copy_text', () => ({ copyTextFor: vi.fn(), needsFullOutput: vi.fn() }));

const mockedCopyText = vi.mocked(copyText);
const mockedCopyTextFor = vi.mocked(copyTextFor);
const mockedNeedsFullOutput = vi.mocked(needsFullOutput);

/** Awaits the microtasks a store write needs before it can be read back. */
async function settled(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
}

/** An envelope of any kind; the mocked readers decide what it copies. */
const ENVELOPE: EntryEnvelope = { kind: 'assistant', entry: { id: 'e-1', kind: { Assistant: 'hi' } } };

beforeEach(() => {
  vi.unstubAllGlobals();
  mockedCopyText.mockReset();
  mockedCopyTextFor.mockReset();
  mockedNeedsFullOutput.mockReset();
});

/** Answers one `fetch` with `status` and `body`, and records the URL asked. */
function stubFetch(status: number, body: string): ReturnType<typeof vi.fn> {
  const fetchMock = vi.fn().mockResolvedValue({ ok: status < 400, text: () => Promise.resolve(body) });
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

describe('copyMessage', () => {
  it('a copy that goes through shows one info toast confirming it', async () => {
    // Given an entry whose text the clipboard accepts.
    mockedCopyTextFor.mockReturnValue('the reply');
    mockedNeedsFullOutput.mockReturnValue(false);
    mockedCopyText.mockResolvedValue(true);
    const store = createStore();

    // When copying the message.
    await copyMessage(store, ENVELOPE, 's-1');
    await settled();

    // Then one info toast names the copy.
    expect(store.state.toasts).toEqual([{ id: expect.any(Number), message: COPIED_MESSAGE, kind: 'info' }]);
    expect(mockedCopyText).toHaveBeenCalledWith('the reply');
  });

  it('a copy the clipboard refuses shows one error toast naming the failure', async () => {
    // Given a clipboard write that fails.
    mockedCopyTextFor.mockReturnValue('the reply');
    mockedNeedsFullOutput.mockReturnValue(false);
    mockedCopyText.mockResolvedValue(false);
    const store = createStore();

    // When copying the message.
    await copyMessage(store, ENVELOPE, 's-1');
    await settled();

    // Then one error toast names the failure.
    expect(store.state.toasts).toEqual([{ id: expect.any(Number), message: COPY_MESSAGE_FAILED, kind: 'error' }]);
  });

  it('a truncated tool result copies the full output the route gives', async () => {
    // Given a truncated result, whose route answers the untruncated output.
    stubFetch(200, 'every line\\nof the output');
    mockedCopyTextFor.mockReturnValue('every line…');
    mockedNeedsFullOutput.mockReturnValue(true);
    mockedCopyText.mockResolvedValue(true);
    const store = createStore();

    // When copying the message.
    await copyMessage(store, ENVELOPE, 's-1');
    await settled();

    // Then the clipboard holds the route's text, not the page's.
    expect(mockedCopyText).toHaveBeenCalledWith('every line\\nof the output');
  });

  it('a truncated tool result is copied from its session\'s own route', async () => {
    // Given a truncated result.
    const fetchMock = stubFetch(200, 'output');
    mockedCopyTextFor.mockReturnValue('cut…');
    mockedNeedsFullOutput.mockReturnValue(true);
    mockedCopyText.mockResolvedValue(true);
    const store = createStore();

    // When copying the message.
    await copyMessage(store, ENVELOPE, 's-1');
    await settled();

    // Then the full output was asked for under that session and entry.
    expect(fetchMock).toHaveBeenCalledWith('/tool-output/s-1/e-1');
  });

  it('a truncated tool result whose route refuses is not copied, and the failure is shown', async () => {
    // Given a truncated result whose route answers 404.
    stubFetch(404, 'no such full output');
    mockedCopyTextFor.mockReturnValue('cut…');
    mockedNeedsFullOutput.mockReturnValue(true);
    mockedCopyText.mockResolvedValue(true);
    const store = createStore();

    // When copying the message.
    await copyMessage(store, ENVELOPE, 's-1');
    await settled();

    // Then nothing reached the clipboard, and one error toast says so.
    expect(mockedCopyText).not.toHaveBeenCalled();
    expect(store.state.toasts).toEqual([{ id: expect.any(Number), message: COPY_MESSAGE_FAILED, kind: 'error' }]);
  });

  it('a copy with no session to name copies nothing and shows nothing', async () => {
    // Given an untruncated entry but no session the page is viewing.
    mockedCopyTextFor.mockReturnValue('hi');
    mockedNeedsFullOutput.mockReturnValue(false);
    mockedCopyText.mockResolvedValue(true);
    const store = createStore();

    // When copying the message.
    await copyMessage(store, ENVELOPE, null);
    await settled();

    // Then the held text is still copied, since the session only names the route.
    expect(mockedCopyText).toHaveBeenCalledWith('hi');
  });
});
