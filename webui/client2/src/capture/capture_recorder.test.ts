// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { flush } from 'solid-js';
import { CaptureSession, camerasAmong, constraintsFor, nextCamera, nextFrame } from './capture_recorder';

function camera(id: string, label: string): MediaDeviceInfo {
  return { deviceId: id, kind: 'videoinput', label, groupId: 'g', toJSON: () => ({}) } as MediaDeviceInfo;
}

describe('constraintsFor', () => {
  it('prefers the back camera when none is named', () => {
    expect(constraintsFor('photo')).toEqual({
      video: { facingMode: { ideal: 'environment' } },
      audio: false,
    });
  });

  it('names the camera by id when one is, and drops the facing hint', () => {
    const { video } = constraintsFor('video', 'cam-2');
    expect(video).toEqual({ deviceId: { exact: 'cam-2' } });
  });

  it('asks for the named camera exactly, and no other', () => {
    expect(constraintsFor('photo', 'cam-2')).toEqual({
      video: { deviceId: { exact: 'cam-2' } },
      audio: false,
    });
  });

  it('asks for the microphone alone for audio, whatever camera is named', () => {
    expect(constraintsFor('audio', 'cam-2')).toEqual({ audio: true, video: false });
  });
});

describe('camerasAmong', () => {
  it('keeps the video inputs and leaves out the rest', () => {
    const mic = { deviceId: 'm', kind: 'audioinput', label: 'Mic', groupId: 'g' } as MediaDeviceInfo;
    const kept = camerasAmong([camera('a', 'Front'), mic, camera('b', 'Back')]);
    expect(kept.map((c) => c.deviceId)).toEqual(['a', 'b']);
  });

  it('leaves out a camera whose label the browser has not revealed yet', () => {
    expect(camerasAmong([camera('a', '')])).toEqual([]);
  });
});

describe('nextCamera', () => {
  it('answers the back camera when the front one is open', () => {
    const next = nextCamera([camera('front', 'Front'), camera('back', 'Back')], 'front');
    expect(next?.deviceId).toBe('back');
  });

  it('wraps to the first when the last is open', () => {
    const next = nextCamera([camera('front', 'Front'), camera('back', 'Back')], 'back');
    expect(next?.deviceId).toBe('front');
  });

  it('answers undefined with one camera, so no switch is offered', () => {
    expect(nextCamera([camera('only', 'Only')], 'only')).toBeUndefined();
  });

  it('answers the first camera when the open one is unknown', () => {
    const next = nextCamera([camera('front', 'Front'), camera('back', 'Back')], null);
    expect(next?.deviceId).toBe('front');
  });
});

describe('nextFrame', () => {
  it('resolves only once the video has presented a frame, not before', async () => {
    // Given a video that will present a frame on the next callback — the
    // signal a real element gives, reproduced by a stand-in.
    const callbacks: Array<() => void> = [];
    const video = document.createElement('video');
    Object.assign(video, {
      requestVideoFrameCallback: (callback: () => void) => {
        callbacks.push(callback);
        return 1;
      },
    });

    // When waiting for the frame.
    let resolved = false;
    const waiting = nextFrame(video).then(() => {
      resolved = true;
    });

    // Then it has not resolved before the frame was presented.
    await Promise.resolve();
    expect(resolved).toBe(false);

    // And it resolves the moment the frame is presented.
    expect(callbacks).toHaveLength(1);
    callbacks[0]?.();
    await waiting;
    expect(resolved).toBe(true);
  });

  it('resolves on the next paint when the element already holds a frame and offers no callback', async () => {
    // Given a video with a decoded frame and no requestVideoFrameCallback.
    const video = document.createElement('video');
    Object.defineProperty(video, 'readyState', { value: 4 });

    // When waiting.
    // Then it resolves without hanging.
    await expect(nextFrame(video)).resolves.toBeUndefined();
  });
});

describe('recording byte count and the cap', () => {
  /** A `MediaRecorder` stand-in: every instance is the last one made, so
   *  a test can hand chunks to the recorder `start()` built. */
  class FakeRecorder {
    static last: FakeRecorder | null = null;
    static isTypeSupported = (): boolean => true;
    state = 'inactive';
    mimeType = 'audio/webm';
    ondataavailable: ((event: { data: Blob }) => void) | null = null;
    onstop: (() => void) | null = null;
    constructor() {
      FakeRecorder.last = this;
    }
    start(): void {
      this.state = 'recording';
    }
    stop(): void {
      if (this.state === 'inactive') return;
      this.state = 'inactive';
      this.onstop?.();
    }
    /** Hands a chunk of `kib` KiB over, as the real recorder does. */
    emit(kib: number): void {
      this.ondataavailable?.({ data: new Blob([new Uint8Array(kib * 1024)]) });
    }
  }

  /** A session on a fake microphone, recording, with the stand-in in place. */
  async function recording(cap: number | null): Promise<CaptureSession> {
    Object.defineProperty(globalThis, 'MediaRecorder', {
      value: FakeRecorder,
      configurable: true,
      writable: true,
    });
    // jsdom has no `MediaStream`; the session only stores the stream and
    // hands it to the recorder, so an empty stand-in is enough.
    const stream = { getVideoTracks: () => [], getTracks: () => [] } as unknown as MediaStream;
    Object.defineProperty(navigator, 'mediaDevices', {
      value: {
        getUserMedia: () => Promise.resolve(stream),
        enumerateDevices: () => Promise.resolve([]),
      },
      configurable: true,
    });
    const session = new CaptureSession();
    await session.open('audio');
    session.start(cap);
    return session;
  }

  it('counts the bytes the recorder hands over', async () => {
    // Given a recording with no cap.
    const session = await recording(null);

    // When the recorder hands over 4 KiB and then 1 KiB.
    FakeRecorder.last?.emit(4);
    FakeRecorder.last?.emit(1);
    flush();

    // Then the count is their sum — the real bytes, not an estimate —
    // summed across chunks rather than against a stale read.
    expect(session.bytesRecorded()).toBe(5 * 1024);
    expect(session.byteCap()).toBeNull();
  });

  it('stops itself at the cap, naming the cap as the reason', async () => {
    // Given a recording capped at 8 KiB.
    const session = await recording(8 * 1024);

    // When chunks take the count to the cap.
    FakeRecorder.last?.emit(5);
    FakeRecorder.last?.emit(3);
    flush();

    // Then the recorder has stopped, and the reason is the cap.
    expect(FakeRecorder.last?.state).toBe('inactive');
    expect(session.stopReason()).toBe('cap');
    expect(session.bytesRecorded()).toBe(8 * 1024);
  });

  it('keeps recording under the cap', async () => {
    // Given a recording capped at 8 KiB.
    const session = await recording(8 * 1024);

    // When the count is still under it.
    FakeRecorder.last?.emit(7);
    flush();

    // Then it is still recording.
    expect(FakeRecorder.last?.state).toBe('recording');
    expect(session.stopReason()).toBeNull();
  });

  it('a stop by the user is recorded as the user, not the cap', async () => {
    // Given a recording under its cap.
    const session = await recording(8 * 1024);
    FakeRecorder.last?.emit(1);

    // When the user stops it.
    session.stop();
    flush();

    // Then the reason is the user.
    expect(session.stopReason()).toBe('user');
  });
});
