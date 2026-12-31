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

/** The constraints a tab asks `getUserMedia` for: a camera for photo and
 *  video (with the microphone for video), the microphone alone for audio. */
export function constraintsFor(tab: CaptureTab): MediaStreamConstraints {
  return tab === 'audio' ? { audio: true, video: false } : { video: true, audio: tab === 'video' };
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
  #setState: Setter<CaptureState>;
  #setFailure: Setter<CaptureFailure | null>;
  #setElapsed: Setter<number>;
  #setStream: Setter<MediaStream | null>;
  #setResult: Setter<CapturedClip | CapturedPhoto | null>;
  #setMimeType: Setter<string | null>;
  #recorder: MediaRecorder | null = null;
  #chunks: Blob[] = [];
  #startedAt = 0;
  #timer: ReturnType<typeof setInterval> | null = null;

  constructor() {
    ;[this.state, this.#setState] = createSignal<CaptureState>('idle');
    ;[this.failure, this.#setFailure] = createSignal<CaptureFailure | null>(null);
    ;[this.elapsedMs, this.#setElapsed] = createSignal(0);
    ;[this.stream, this.#setStream] = createSignal<MediaStream | null>(null);
    ;[this.result, this.#setResult] = createSignal<CapturedClip | CapturedPhoto | null>(null);
    ;[this.mimeType, this.#setMimeType] = createSignal<string | null>(null);
  }

  /** Clears the finished result, so a consumer that has taken it does not
   *  take it twice. */
  clearResult(): void {
    this.#setResult(null);
  }

  /** Opens the stream the tab needs: `ready` on success, `failed` with a
   *  reason otherwise. A recording mime type is picked here too, so the
   *  record button knows whether this browser can record at all. */
  async open(tab: CaptureTab): Promise<void> {
    this.#setFailure(null);
    this.#setResult(null);
    this.#setElapsed(0);
    this.#setMimeType(
      typeof MediaRecorder === 'undefined'
        ? null
        : pickRecordingMimeType(
            tab,
            [],
            (type) => MediaRecorder.isTypeSupported(type),
          ),
    );
    if (navigator.mediaDevices === undefined) {
      this.#setState('failed');
      this.#setFailure('no-device');
      return;
    }
    try {
      const stream = await navigator.mediaDevices.getUserMedia(constraintsFor(tab));
      this.#setStream(stream);
      this.#setState(this.mimeType() === null && tab !== 'photo' ? 'failed' : 'ready');
      if (this.state() === 'failed') this.#setFailure('cannot-record');
    } catch (error) {
      this.#setState('failed');
      this.#setFailure(failureOf(error));
    }
  }

  /** Starts recording the open stream. */
  start(): void {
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
    recorder.ondataavailable = (event) => {
      if (event.data.size > 0) this.#chunks.push(event.data);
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
      this.#recorder.stop();
    }
  }

  /** Takes a still from the open video stream, as a PNG. */
  async takePhoto(): Promise<void> {
    const stream = this.stream();
    if (stream === null) return;
    const track = stream.getVideoTracks()[0];
    if (track === undefined) {
      this.#setState('failed');
      this.#setFailure('cannot-record');
      return;
    }
    // A canvas grab is the one path every browser has; `ImageCapture` is
    // not everywhere, and a photo from the preview frame is the same
    // picture the user was shown.
    const video = document.createElement('video');
    video.srcObject = stream;
    video.muted = true;
    await video.play();
    const canvas = document.createElement('canvas');
    canvas.width = video.videoWidth || 640;
    canvas.height = video.videoHeight || 480;
    const context = canvas.getContext('2d');
    video.pause();
    video.srcObject = null;
    if (context === null) {
      this.#setState('failed');
      this.#setFailure('cannot-record');
      return;
    }
    context.drawImage(video, 0, 0, canvas.width, canvas.height);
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
    for (const track of this.stream()?.getTracks() ?? []) track.stop();
    this.#setStream(null);
    this.#setState('idle');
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
