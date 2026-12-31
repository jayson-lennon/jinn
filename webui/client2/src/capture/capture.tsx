// The capture overlay: a photo, a video, or an audio recording, taken
// with the device's own camera and microphone and handed to the composer.
//
// Full screen, over the page, with three tabs. Photo and Video show the
// live camera; Audio shows the recording state alone. One control per tab —
// take, record/stop, record/stop — and `Esc` closes without attaching.
// The finished capture is handed to the composer's `onCapture`; the
// overlay itself never uploads and never touches the store, so closing it
// is always the same thing: the stream is released and nothing is kept.

import { For, Show, createEffect, createSignal, onCleanup } from 'solid-js';
import type { JSX } from '@solidjs/web';
import {
  CaptureSession,
  capturedMediaType,
  frameThumbnail,
  measureDuration,
  nextFrame,
  type CaptureFailure,
} from './capture_recorder';
import { capFor, durationLabel, type CaptureTab } from './capture_media';

/** One finished capture, as the composer receives it. */
export interface Captured {
  readonly kind: 'photo' | 'video' | 'audio';
  readonly blob: Blob;
  readonly durationMs: number | null;
  readonly thumbnail: string | null;
}

export interface CaptureOverlayProps {
  /** The tab to open on; Photo when none is given. The attach menu's
   *  Camera and Record rows each open their own. */
  readonly initialTab?: CaptureTab;
  /** Receives a finished capture. */
  readonly onCapture: (captured: Captured) => void;
  /** Closes the overlay without attaching anything. */
  readonly onClose: () => void;
}

const TABS: readonly CaptureTab[] = ['photo', 'video', 'audio'];

/** Why a capture could not start, as a sentence. */
export function failureSentence(failure: CaptureFailure): string {
  switch (failure) {
    case 'no-device':
      return 'No camera or microphone was found on this device.';
    case 'permission':
      return 'jinn was not allowed to use the camera or microphone. Allow it in the browser and try again.';
    case 'cannot-record':
      return 'This browser cannot record video or audio.';
    case 'device-busy':
      return 'The camera or microphone is in use by another app.';
  }
}

export function CaptureOverlay(props: CaptureOverlayProps): JSX.Element {
  const [tab, setTab] = createSignal<CaptureTab>(props.initialTab ?? 'photo');
  const [session, setSession] = createSignal<CaptureSession | null>(null);
  const [notice, setNotice] = createSignal<string | null>(null);
  // Set once the preview element's ref has landed, so the effect that wires
  // the stream to it runs again after the element exists.
  const [previewReady, setPreviewReady] = createSignal(false);
  let preview: HTMLVideoElement | undefined;

  // The camera the user is on, kept across tabs: a switch from Photo to
  // Video reopens the same camera instead of the browser's default — which
  // on a phone is the front one, so the view flipped every time. `null`
  // until the first open names a camera.
  const [activeCameraId, setActiveCameraId] = createSignal<string | null>(null);

  // One session per tab: switching tabs releases the old stream and opens
  // the new one, so the camera's light follows the tab the user is on. The
  // open asks for the active camera by id when there is one, so the camera
  // survives the switch.
  createEffect(
    // Compute (tracked): the tab.
    () => tab(),
    // Effect (untracked): open a session for the tab, close it on the next.
    (current) => {
      const opened = new CaptureSession();
      setSession(opened);
      setNotice(null);
      void opened.open(current, activeCameraId() ?? undefined).then((openedId) => {
        // Remember whichever camera actually opened — the preferred one
        // when it exists, the browser's pick otherwise — so the next tab
        // asks for it by id.
        setActiveCameraId(openedId);
      });
      onCleanup(() => opened.close());
    },
  );

  // The preview shows the session's stream while there is one. The `ref`
  // lands after the first run, so the effect reads a signal the ref sets.
  createEffect(
    () => [previewReady(), session()?.stream()] as const,
    ([ready, stream]) => {
      if (!ready || preview === undefined) return;
      preview.srcObject = stream ?? null;
      if (stream !== null) void preview.play().catch(() => undefined);
    },
  );

  // Escape closes the overlay without attaching. The listener lives only
  // while the overlay is open, so it hears the key before any layer beneath.
  createEffect(
    () => true,
    () => {
      const onKeydown = (event: KeyboardEvent): void => {
        if (event.key !== 'Escape') return;
        props.onClose();
        event.stopImmediatePropagation();
      };
      document.addEventListener('keydown', onKeydown);
      onCleanup(() => document.removeEventListener('keydown', onKeydown));
    },
  );

  /** Hands a finished clip to the composer: typed by the tab, thumbnailed
   *  when it is a video, and measured when the recorder did not know. */
  const finishClip = async (clip: { blob: Blob; durationMs: number | null }): Promise<void> => {
    const kind = tab() === 'audio' ? 'audio' : 'video';
    const blob = new Blob([clip.blob], { type: capturedMediaType(tab(), clip.blob) });
    let thumbnail: string | null = null;
    if (kind === 'video' && preview !== undefined && preview.videoWidth > 0) {
      await nextFrame(preview);
      thumbnail = frameThumbnail(preview);
    }
    const durationMs = clip.durationMs ?? (await measureDuration(blob, kind));
    props.onCapture({ kind, blob, durationMs, thumbnail });
    props.onClose();
  };

  // A recording's result lands on the session once the recorder has
  // flushed; carry it from there, once.
  createEffect(
    () => session()?.result(),
    (clip) => {
      const current = session();
      if (current === null || clip === null || clip === undefined || !('durationMs' in clip)) return;
      current.clearResult();
      void finishClip(clip).catch(() => setNotice('The clip could not be read. Try again.'));
    },
  );

  const onTakePhoto = async (): Promise<void> => {
    const current = session();
    if (current === null || preview === undefined) return;
    await current.takePhoto(preview);
    const photo = current.result();
    if (photo !== null && !('durationMs' in photo)) {
      current.clearResult();
      props.onCapture({ kind: 'photo', blob: photo.blob, durationMs: null, thumbnail: null });
      props.onClose();
    }
  };

  const state = (): string => session()?.state() ?? 'idle';
  const recording = (): boolean => state() === 'recording';
  // Another camera to switch to — false on a desk with one webcam, true
  // on a phone, where the front one is what the browser opened first.
  const canSwitch = (): boolean => session()?.canSwitchCamera() ?? false;
  // The status line under the frame: how long, and how many KiB so far —
  // the recorder's own count, so it is the number the upload will measure.
  const elapsed = (): string => durationLabel(session()?.elapsedMs() ?? 0);
  const kibRecorded = (): string => {
    const bytes = session()?.bytesRecorded() ?? 0;
    return `${Math.floor(bytes / 1024).toLocaleString('en-US')} KiB`;
  };
  // The bar's fill as a percentage of the cap, clamped to 100. A tab
  // with no cap (Photo) shows no bar at all.
  const fillPercent = (): number => {
    const cap = session()?.byteCap();
    if (cap === null || cap === undefined || cap === 0) return 0;
    return Math.min(100, ((session()?.bytesRecorded() ?? 0) / cap) * 100);
  };
  const showBar = (): boolean => tab() !== 'photo';

  const onSwitchCamera = (): void => {
    const current = session();
    if (current === null || recording()) return;
    setNotice(null);
    void current.switchCamera(tab()).then(setActiveCameraId);
  };

  return (
    <div
      class="capture"
      role="dialog"
      aria-label="Capture"
      data-testid="capture-overlay"
      onClick={(event) => {
        if (event.target === event.currentTarget) props.onClose();
      }}
    >
      <div class="capture-panel">
        <div class="capture-tabs" role="tablist">
          <For each={TABS}>
            {(name) => (
              <button
                type="button"
                role="tab"
                class={`capture-tab${tab() === name ? ' active' : ''}`}
                data-testid={`capture-tab-${name}`}
                aria-selected={tab() === name ? 'true' : 'false'}
                onClick={() => setTab(name)}
              >
                {name === 'photo' ? 'Photo' : name === 'video' ? 'Video' : 'Audio'}
              </button>
            )}
          </For>
        </div>
        <Show when={tab() !== 'audio'}>
          <video
            ref={(element) => {
              preview = element;
              setPreviewReady(true);
            }}
            class="capture-preview"
            data-testid="capture-preview"
            autoplay
            playsinline
            muted
          />
        </Show>
        {/* Offered only when a second camera exists: on a phone the browser
            opens the front one by default, and this is the way to the back. */}
        <Show when={tab() !== 'audio' && canSwitch() && !recording()}>
          <button
            type="button"
            class="capture-switch"
            data-testid="capture-switch-camera"
            title="Switch camera"
            aria-label="Switch camera"
            onClick={onSwitchCamera}
          >
            ⇄
          </button>
        </Show>
        <Show when={tab() === 'audio'}>
          <div class="capture-audio" data-testid="capture-audio">
            <Show when={recording()}>
              <span class="capture-recording-dot" data-testid="capture-recording-dot" />
            </Show>
          </div>
        </Show>
        {/* The status line and the bar sit at the bottom of the frame, on
            every tab: how long, how many KiB, and how far to the cap. */}
        <div class="capture-status" data-testid="capture-status">
          <span class="capture-elapsed" data-testid="capture-elapsed">
            {elapsed()}
          </span>
          <Show when={showBar()}>
            <span class="capture-bytes" data-testid="capture-bytes">
              ({kibRecorded()})
            </span>
          </Show>
        </div>
        <Show when={showBar()}>
          <div
            class="capture-bar"
            data-testid="capture-bar"
            role="progressbar"
            aria-label="Recording size"
            aria-valuemin="0"
            aria-valuemax="100"
            aria-valuenow={fillPercent().toFixed(0)}
            data-near-cap={fillPercent() >= 85 ? 'true' : 'false'}
          >
            <div class="capture-bar-fill" style={{ width: `${fillPercent()}%` }} />
          </div>
        </Show>
        <Show when={session()?.stopReason() === 'cap'}>
          <p class="capture-notice" data-testid="capture-capped">
            Stopped at the {tab() === 'audio' ? '20 MB' : '50 MB'} limit.
          </p>
        </Show>
        <Show when={notice() !== null}>
          <p class="capture-notice" data-testid="capture-notice">
            {notice()}
          </p>
        </Show>
        <Show when={session()?.failure() ?? null} keyed>
          {(failure) => (
            <p class="capture-notice" data-testid="capture-failure">
              {failureSentence(failure)}
            </p>
          )}
        </Show>
        <div class="capture-controls">
          <button
            type="button"
            class="capture-secondary"
            data-testid="capture-close"
            onClick={props.onClose}
          >
            Cancel
          </button>
          <Show
            when={tab() === 'photo'}
            fallback={
              <button
                type="button"
                class="capture-primary"
                data-testid={recording() ? 'capture-stop' : 'capture-record'}
                disabled={state() === 'failed'}
                onClick={() => {
                  const current = session();
                  if (current === null) return;
                  if (recording()) {
                    current.stop();
                  } else {
                    current.start(capFor(tab() === 'audio' ? 'audio' : 'video'));
                  }
                }}
              >
                {recording() ? 'Stop' : 'Record'}
              </button>
            }
          >
            <button
              type="button"
              class="capture-primary"
              data-testid="capture-take"
              disabled={state() !== 'ready'}
              onClick={() => void onTakePhoto()}
            >
              Take photo
            </button>
          </Show>
        </div>
      </div>
    </div>
  );
}
