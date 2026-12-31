// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { camerasAmong, constraintsFor, nextCamera, nextFrame } from './capture_recorder';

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
