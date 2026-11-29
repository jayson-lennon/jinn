// The yank's one job: the id goes to the clipboard, and the outcome is one
// toast — a confirmation when it went through, a refusal when nothing put
// it there. The clipboard write itself is `./clipboard`'s concern, so it is
// mocked here and the answer is what each test arranges.

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { createStore } from '../store/store';
import { COPIED_SESSION_ID, COPY_SESSION_ID_FAILED, yankSessionId } from './yank';
import { copyText } from './clipboard';

vi.mock('./clipboard', () => ({ copyText: vi.fn() }));

const mockedCopyText = vi.mocked(copyText);

/** Awaits the microtasks a store write needs before it can be read back. */
async function settled(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
}

beforeEach(() => {
  mockedCopyText.mockReset();
});

describe('yankSessionId', () => {
  it('a copy that goes through shows one info toast confirming it', async () => {
    // Given a clipboard write that succeeds.
    mockedCopyText.mockResolvedValue(true);
    const store = createStore();

    // When yanking the id.
    await yankSessionId(store, 's-1');
    await settled();

    // Then one info toast names the copy.
    expect(store.state.toasts).toEqual([{ id: expect.any(Number), message: COPIED_SESSION_ID, kind: 'info' }]);
    expect(mockedCopyText).toHaveBeenCalledWith('s-1');
  });

  it('a copy that fails shows one error toast naming the failure', async () => {
    // Given a clipboard write that fails.
    mockedCopyText.mockResolvedValue(false);
    const store = createStore();

    // When yanking the id.
    await yankSessionId(store, 's-1');
    await settled();

    // Then one error toast names the failure.
    expect(store.state.toasts).toEqual([{ id: expect.any(Number), message: COPY_SESSION_ID_FAILED, kind: 'error' }]);
  });

  it('a null id does nothing', async () => {
    // Given no session to copy.
    const store = createStore();

    // When yanking a null id.
    await yankSessionId(store, null);
    await settled();

    // Then nothing was written and nothing was shown.
    expect(mockedCopyText).not.toHaveBeenCalled();
    expect(store.state.toasts).toEqual([]);
  });
});
