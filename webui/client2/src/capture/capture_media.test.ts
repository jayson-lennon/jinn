import { describe, expect, it } from 'vitest';
import {
  MAX_AUDIO_BYTES,
  MAX_VIDEO_BYTES,
  attachableFiles,
  capFor,
  capRefusal,
  clipRefs,
  durationLabel,
  humanSize,
  kindOfMediaType,
  pickRecordingMimeType,
  recordedMediaType,
} from './capture_media';

function file(name: string, type: string, size = 10): File {
  const bytes = new Uint8Array(size);
  return new File([bytes], name, { type });
}

describe('kindOfMediaType', () => {
  it.each([
    ['image/png', 'image'],
    ['video/webm', 'video'],
    ['video/mp4', 'video'],
    ['audio/webm', 'audio'],
    ['audio/ogg', 'audio'],
    ['text/plain', null],
    ['', null],
  ])('reads %s as %s', (type, kind) => {
    expect(kindOfMediaType(type)).toBe(kind);
  });
});

describe('attachableFiles', () => {
  it('keeps images, videos, and audio and passes over the rest', () => {
    const kept = attachableFiles([
      file('a.png', 'image/png'),
      file('b.mp4', 'video/mp4'),
      file('c.ogg', 'audio/ogg'),
      file('d.txt', 'text/plain'),
      file('e.bin', ''),
    ]);
    expect(kept.map((f) => f.name)).toEqual(['a.png', 'b.mp4', 'c.ogg']);
  });
});

describe('capRefusal', () => {
  it('refuses a video one byte over 50 MB naming its size and the cap', () => {
    const refusal = capRefusal('video', MAX_VIDEO_BYTES + 1);
    expect(refusal).toBe(
      'this video clip is 50.0 MB but the limit is 50.0 MB — trim it and try again',
    );
  });

  it('keeps a video at exactly 50 MB', () => {
    expect(capRefusal('video', MAX_VIDEO_BYTES)).toBeNull();
  });

  it('refuses an audio clip one byte over 20 MB naming its size and the cap', () => {
    const refusal = capRefusal('audio', MAX_AUDIO_BYTES + 1);
    expect(refusal).toContain('this audio clip is');
    expect(refusal).toContain('the limit is 20.0 MB');
  });

  it('never refuses an image here — the image cap is the server’s', () => {
    expect(capFor('image')).toBeNull();
    expect(capRefusal('image', 10_000_000_000)).toBeNull();
  });
});

describe('humanSize', () => {
  it.each([
    [512 * 1024, '512 KB'],
    [4_300_000, '4.1 MB'],
    [1_250_000, '1.2 MB'],
    [50 * 1024 * 1024, '50.0 MB'],
  ])('reads %i as %s', (bytes, label) => {
    expect(humanSize(bytes)).toBe(label);
  });
});

describe('durationLabel', () => {
  it.each([
    [0, '0:00'],
    [12_000, '0:12'],
    [90_000, '1:30'],
    [725_000, '12:05'],
    [3_723_000, '1:02:03'],
  ])('reads %i ms as %s', (ms, label) => {
    expect(durationLabel(ms)).toBe(label);
  });
});

describe('pickRecordingMimeType', () => {
  it('asks for webm before mp4 when the browser can record both', () => {
    const canRecord = (t: string) => t === 'video/webm' || t === 'video/mp4';
    expect(pickRecordingMimeType('video', [], canRecord)).toBe('video/webm');
  });

  it('falls back to a supported type of the tab’s kind', () => {
    const picked = pickRecordingMimeType('audio', ['video/webm', 'audio/ogg'], () => false);
    expect(picked).toBe('audio/ogg');
  });

  it('answers null when nothing of the kind can be recorded', () => {
    expect(pickRecordingMimeType('audio', ['video/webm'], () => false)).toBeNull();
  });
});

describe('recordedMediaType', () => {
  it('corrects an audio-only recording the browser labelled video', () => {
    expect(recordedMediaType('audio', 'video/webm')).toBe('audio/webm');
  });

  it('keeps a video recording’s type', () => {
    expect(recordedMediaType('video', 'video/webm;codecs=vp8')).toBe('video/webm;codecs=vp8');
  });
});

describe('clipRefs', () => {
  it('carries the id and name of each clip and not a byte', () => {
    const refs = clipRefs([
      {
        id: 'a',
        name: 'take.webm',
        kind: 'video',
        media_type: 'video/webm',
        duration_ms: 1000,
        thumbnail: null,
      },
    ]);
    expect(refs).toEqual([{ id: 'a', name: 'take.webm' }]);
    expect(JSON.stringify(refs)).not.toContain('data_base64');
  });
});
