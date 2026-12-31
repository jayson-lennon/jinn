// The browser's capture machinery, kept apart from the overlay that shows it.
//
// One `CaptureSession` owns a camera or microphone stream for as long as
// the overlay is open, and at most one `MediaRecorder` at a time. The
// overlay reads its signals to show a preview, a timer, and a state; it
// never touches `getUserMedia` or `MediaRecorder` itself, so every
// decision that matters is in `capture_media.ts` and every side effect is
// here.

import { createSignal } from 'solid-js';
import type { Accessor, Setter } from 'solid-js';
import { pickRecordingMimeType, recordedMediaType, type CaptureTab } from './capture_media';

/** One finished recording: the bytes, how long they play, and — for a
 *  video — a thumbnail of the frame the preview showed at stop. */
export interface CapturedClip {
  blob: Blob;
  durationMs: number | null;
  thumbnail: string | null;
}

/** A still photo, as the Photo tab takes one. */
export interface CapturedPhoto {
  blob: Blob;
}

export type CaptureState = 'idle' | 'ready' | 'recording' | 'failed';

/** Why a capture could not start, as the overlay shows it. */
export type CaptureFailure = 'no-device' | 'permission' | 'cannot-record' | 'device-busy';

/** The camera to ask for when the user has not chosen one: the back one,
 *  as a preference. `ideal` is a hint — a browser without a back camera
 *  opens what it has rather than refusing — and `facingMode` is reported
 *  inconsistently on some phones, so the first grant's actual device is
 *  remembered and asked for by id from then on. */
const PREFERRED_FACING = 'environment' as const;

/** The constraints a tab asks `getUserMedia` for: a camera for photo and
 *  video (with the microphone for video), the microphone alone for audio.
 *  With `deviceId`, that camera and no other; without it, the back camera
 *  if there is one. */
export function constraintsFor(tab: CaptureTab, deviceId?: string): MediaStreamConstraints {
  if (tab === 'audio') return { audio: true, video: false };
  const video =
    deviceId === undefined
      ? { facingMode: { ideal: PREFERRED_FACING } }
      : { deviceId: { exact: deviceId } };
  return { video, audio: tab === 'video' };
}

/** The cameras among enumerated devices, in the order the browser lists
 *  them. A device with an empty label has not been granted yet, so it is
 *  left out: the switcher cannot name it, and `open` runs before. */
export function camerasAmong(
  devices: readonly MediaDeviceInfo[],
): MediaDeviceInfo[] {
  return devices.filter((device) => device.kind === 'videoinput' && device.label !== '');
}

/** The camera after `current` in `cameras`, wrapping to the first — the
 *  one a switch lands on. `undefined` when there is one camera or none. */
export function nextCamera(
  cameras: readonly MediaDeviceInfo[],
  current: string | null,
): MediaDeviceInfo | undefined {
  if (cameras.length < 2) return undefined;
  const at = cameras.findIndex((camera) => camera.deviceId === current);
  return cameras[(at + 1) % cameras.length];
}

/** The `deviceId` of a stream's video track, or `null` when it has none. */
export function cameraIdOf(stream: MediaStream | null): string | null {
  const track = stream?.getVideoTracks()[0];
  return track?.getSettings().deviceId ?? null;
}

/** Why a `getUserMedia` refusal happened, from the DOMException's name. */
export function failureOf(error: unknown): CaptureFailure {
  const name = error instanceof DOMException ? error.name : '';
  return name === 'NotAllowedError'
    ? 'permission'
    : name === 'NotFoundError' || name === 'OverconstrainedError'
      ? 'no-device'
      : 'device-busy';
}

/**
 * Resolves once `video` has painted a frame the page can draw.
 *
 * `play()` resolving means playback *started*, not that a frame exists:
 * a `<video>` whose stream was just attached has `readyState 0` for a
 * beat, and `drawImage` on it yields transparent black. The one signal
 * that a new frame was presented is `requestVideoFrameCallback`; where it
 * is missing, a loaded frame is awaited through `loadeddata` or, when one
 * is already there, the next paint.
 */
export function nextFrame(video: HTMLVideoElement): Promise<void> {
  const w3c = video as HTMLVideoElement & {
    requestVideoFrameCallback?: (callback: () => void) => number;
  };
  if (typeof w3c.requestVideoFrameCallback === 'function') {
    return new Promise((resolve) => {
      w3c.requestVideoFrameCallback(() => resolve());
    });
  }
  if (video.readyState >= 2) {
    return new Promise((resolve) => requestAnimationFrame(() => resolve()));
  }
  return new Promise((resolve) => {
    video.addEventListener('loadeddata', () => resolve(), { once: true });
  });
}

/** Draws a video element's current frame to a small JPEG data URL, or
 *  `null` when the frame cannot be drawn. */
export function frameThumbnail(video: HTMLVideoElement): string | null {
  const canvas = document.createElement('canvas');
  const width = video.videoWidth || 160;
  const height = video.videoHeight || 90;
  const scale = Math.min(1, 160 / width);
  canvas.width = Math.max(1, Math.round(width * scale));
  canvas.height = Math.max(1, Math.round(height * scale));
  const context = canvas.getContext('2d');
  if (context === null) return null;
  context.drawImage(video, 0, 0, canvas.width, canvas.height);
  return canvas.toDataURL('image/jpeg', 0.7);
}

/** Measures a blob's playing time by letting the browser read its header;
 *  `null` when the browser will not say. */
export function measureDuration(blob: Blob, kind: 'video' | 'audio'): Promise<number | null> {
  return new Promise((resolve) => {
    const url = URL.createObjectURL(blob);
    const element =
      kind === 'video' ? document.createElement('video') : document.createElement('audio');
    const finish = (ms: number | null): void => {
      URL.revokeObjectURL(url);
      resolve(ms);
    };
    element.preload = 'metadata';
    element.onloadedmetadata = () =>
      finish(Number.isFinite(element.duration) ? element.duration * 1000 : null);
    element.onerror = () => finish(null);
    element.src = url;
  });
}

/**
 * One capture session: open the stream a tab needs, start and stop a
 * recording on it, take a photo from it, and release everything.
 *
 * The overlay creates one per tab switch and closes it on dismiss, so a
 * camera's light never outlives the overlay that asked for it.
 */
export class CaptureSession {
  readonly state: Accessor<CaptureState>;
  readonly failure: Accessor<CaptureFailure | null>;
  readonly elapsedMs: Accessor<number>;
  readonly stream: Accessor<MediaStream | null>;
  readonly result: Accessor<CapturedClip | CapturedPhoto | null>;
  readonly mimeType: Accessor<string | null>;
  /** The cameras the browser lists, once known — empty until `open` has
   *  been granted once, since a device's label exists only after that. */
  readonly cameras: Accessor<MediaDeviceInfo[]>;
  /** The `deviceId` of the open camera, or `null`. */
  readonly cameraId: Accessor<string | null>;
  /** The bytes recorded so far in the running recording, as the
   *  recorder has handed them over — exact, at the recorder's timeslice
   *  resolution, never an estimate. Zero when nothing is recording. */
  readonly bytesRecorded: Accessor<number>;
  /** The cap the running recording will be stopped at, or `null` when
   *  none was given. */
  readonly byteCap: Accessor<number | null>;
  /** Why the last recording stopped: the user, or the cap. */
  readonly stopReason: Accessor<'user' | 'cap' | null>;
  #setState: Setter<CaptureState>;
  #setFailure: Setter<CaptureFailure | null>;
  #setElapsed: Setter<number>;
  #setStream: Setter<MediaStream | null>;
  #setResult: Setter<CapturedClip | CapturedPhoto | null>;
  #setMimeType: Setter<string | null>;
  #setCameras: Setter<MediaDeviceInfo[]>;
  #setCameraId: Setter<string | null>;
  #setBytesRecorded: Setter<number>;
  #setByteCap: Setter<number | null>;
  #setStopReason: Setter<'user' | 'cap' | null>;
  #recorder: MediaRecorder | null = null;
  #chunks: Blob[] = [];
  #startedAt = 0;
  #timer: ReturnType<typeof setInterval> | null = null;
  // The running byte total as a plain field, beside the signal that
  // publishes it: a signal's write lands on the next update, so reading
  // the signal back to accumulate would sum against the previous chunk.
  #bytes = 0;

  constructor() {
    ;[this.state, this.#setState] = createSignal<CaptureState>('idle');
    ;[this.failure, this.#setFailure] = createSignal<CaptureFailure | null>(null);
    ;[this.elapsedMs, this.#setElapsed] = createSignal(0);
    ;[this.stream, this.#setStream] = createSignal<MediaStream | null>(null);
    ;[this.result, this.#setResult] = createSignal<CapturedClip | CapturedPhoto | null>(null);
    ;[this.mimeType, this.#setMimeType] = createSignal<string | null>(null);
    ;[this.cameras, this.#setCameras] = createSignal<MediaDeviceInfo[]>([]);
    ;[this.cameraId, this.#setCameraId] = createSignal<string | null>(null);
    ;[this.bytesRecorded, this.#setBytesRecorded] = createSignal(0);
    ;[this.byteCap, this.#setByteCap] = createSignal<number | null>(null);
    ;[this.stopReason, this.#setStopReason] = createSignal<'user' | 'cap' | null>(null);
  }

  /** Clears the finished result, so a consumer that has taken it does not
   *  take it twice. */
  clearResult(): void {
    this.#setResult(null);
  }

  /** Opens the stream the tab needs: `ready` on success, `failed` with a
   *  reason otherwise. A recording mime type is picked here too, so the
   *  record button knows whether this browser can record at all.
   *
   *  With `deviceId`, that camera is asked for exactly; without it the
   *  browser picks its default. Once granted, the camera list is read —
   *  a device's label exists only after a grant — so the switcher knows
   *  whether there is another camera to switch to. Resolves to the
   *  `deviceId` that opened, or `null` when nothing did. */
  async open(tab: CaptureTab, deviceId?: string): Promise<string | null> {
    this.#setFailure(null);
    this.#setResult(null);
    this.#setElapsed(0);
    const mimeType =
      typeof MediaRecorder === 'undefined'
        ? null
        : pickRecordingMimeType(
            tab,
            [],
            (type) => MediaRecorder.isTypeSupported(type),
          );
    this.#setMimeType(mimeType);
    if (navigator.mediaDevices === undefined) {
      this.#setState('failed');
      this.#setFailure('no-device');
      return null;
    }
    let openedId: string | null = null;
    try {
      const stream = await navigator.mediaDevices.getUserMedia(constraintsFor(tab, deviceId));
      openedId = cameraIdOf(stream);
      this.#setStream(stream);
      this.#setCameraId(openedId);
      // The decision is made here and written once; the state is not read
      // back, since a signal's write lands on the next update.
      const canRecord = mimeType !== null;
      if (!canRecord && tab !== 'photo') {
        this.#setState('failed');
        this.#setFailure('cannot-record');
      } else {
        this.#setState('ready');
      }
      if (tab !== 'audio') {
        const devices = await navigator.mediaDevices.enumerateDevices().catch(() => []);
        this.#setCameras(camerasAmong(devices));
      }
    } catch (error) {
      this.#setState('failed');
      this.#setFailure(failureOf(error));
      return null;
    }
    // Returned rather than read back: the caller that must know the camera
    // takes it from here.
    return openedId;
  }

  /** Whether another camera exists to switch to. */
  canSwitchCamera(): boolean {
    return nextCamera(this.cameras(), this.cameraId()) !== undefined;
  }

  /** Releases the open stream and opens the next camera for `tab`. The
   *  light goes off between the two only for the moment the swap takes. */
  async switchCamera(tab: CaptureTab): Promise<string | null> {
    const next = nextCamera(this.cameras(), this.cameraId());
    if (next === undefined) return null;
    this.releaseStream();
    return this.open(tab, next.deviceId);
  }

  /**
   * Starts recording the open stream, stopping itself once the recorded
   * bytes reach `byteCap` — so a clip that would have been refused at
   * upload for its size is instead cut at the limit and attachable.
   */
  start(byteCap: number | null = null): void {
    const stream = this.stream();
    const mimeType = this.mimeType();
    if (stream === null || mimeType === null || typeof MediaRecorder === 'undefined') {
      this.#setState('failed');
      this.#setFailure('cannot-record');
      return;
    }
    const recorder = new MediaRecorder(stream, { mimeType });
    this.#recorder = recorder;
    this.#chunks = [];
    this.#bytes = 0;
    this.#setBytesRecorded(0);
    this.#setByteCap(byteCap);
    this.#setStopReason(null);
    recorder.ondataavailable = (event) => {
      if (event.data.size === 0) return;
      this.#chunks.push(event.data);
      // The count is the real encoded bytes as the recorder hands them
      // over — not a bitrate estimate — so the bar and the stop both read
      // the same number the upload will measure.
      this.#bytes += event.data.size;
      this.#setBytesRecorded(this.#bytes);
      if (byteCap !== null && this.#bytes >= byteCap && recorder.state === 'recording') {
        this.#setStopReason('cap');
        recorder.stop();
      }
    };
    recorder.onstop = () => {
      this.#stopTimer();
      const blob = new Blob(this.#chunks, { type: recorder.mimeType || mimeType });
      this.#setResult({ blob, durationMs: Date.now() - this.#startedAt, thumbnail: null });
      this.#setState('ready');
    };
    recorder.start(250);
    this.#startedAt = Date.now();
    this.#setState('recording');
    this.#timer = setInterval(() => this.#setElapsed(Date.now() - this.#startedAt), 200);
  }

  /** Stops the running recording, if one runs. The result lands on
   *  `result` once the recorder has flushed. */
  stop(): void {
    if (this.#recorder !== null && this.#recorder.state !== 'inactive') {
      this.#setStopReason('user');
      this.#recorder.stop();
    }
  }

  /**
   * Takes a still from `preview` — the element the user was looking at —
   * as a PNG, once it has painted a real frame.
   *
   * The preview is the source rather than a fresh element on the same
   * stream: a fresh `<video>` has no frame until the browser decodes one,
   * and a canvas grab taken before then is transparent black. The preview
   * has been showing frames all along, so its next frame is the picture
   * the user saw.
   */
  async takePhoto(preview: HTMLVideoElement): Promise<void> {
    const stream = this.stream();
    if (stream === null || preview.srcObject !== stream) {
      this.#setState('failed');
      this.#setFailure('cannot-record');
      return;
    }
    await nextFrame(preview);
    const canvas = document.createElement('canvas');
    canvas.width = preview.videoWidth || 640;
    canvas.height = preview.videoHeight || 480;
    const context = canvas.getContext('2d');
    if (context === null) {
      this.#setState('failed');
      this.#setFailure('cannot-record');
      return;
    }
    context.drawImage(preview, 0, 0, canvas.width, canvas.height);
    const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, 'image/png'));
    if (blob === null) {
      this.#setState('failed');
      this.#setFailure('cannot-record');
      return;
    }
    this.#setResult({ blob });
  }

  /** Releases the stream and the recorder. Safe to call twice. */
  close(): void {
    this.#stopTimer();
    this.stop();
    this.#recorder = null;
    this.releaseStream();
    this.#setState('idle');
    this.#setBytesRecorded(0);
    this.#setStopReason(null);
  }

  /** Stops the open stream's tracks and forgets it. */
  releaseStream(): void {
    for (const track of this.stream()?.getTracks() ?? []) track.stop();
    this.#setStream(null);
    this.#setCameraId(null);
  }

  #stopTimer(): void {
    if (this.#timer !== null) {
      clearInterval(this.#timer);
      this.#timer = null;
    }
  }
}

/** The media type a finished recording carries, normalised to its tab —
 *  a recorder that labels an audio-only WebM `video/webm` is corrected. */
export function capturedMediaType(tab: CaptureTab, blob: Blob): string {
  return recordedMediaType(tab, blob.type);
}
