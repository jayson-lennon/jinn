// The text **Copy message** puts on the clipboard, per entry kind — the
// terminal's `y`, done in the browser.
//
// The terminal's yank is `ChatEntry::yank_text`: an entry's own text, with
// two rules of its own — a tool entry yields its raw payload, and every
// text is stripped of terminal colour codes. The page follows that rule
// kind for kind so the two surfaces cannot disagree about what a copy is,
// with two departures the user chose: a user entry copies the user's own
// words (the canvas-metrics block the enqueue path prepends is jinn's
// bookkeeping, not the user's), and a rule interrupt copies its guidance
// without jinn's `<system-interrupt>` prompt wrapper.
//
// Stored markdown is copied as stored — marks included — since a copy is
// for pasting somewhere else, not for reading.
//
// A truncated tool result's full output is not here: it does not ride the
// socket, so `needsFullOutput` names the entries whose text must be
// fetched first, and the caller does the fetching.

import type { EntryEnvelope } from '../protocol/protocol';
import { body, str } from './shared';
import { parseInterruptBody } from './shared';
import { splitCanvasMetrics } from './raw_blocks';

/** One named field of a struct body, or undefined when the body is not a struct. */
function field(value: unknown, name: string): unknown {
  if (typeof value !== 'object' || value === null) return undefined;
  return (value as Record<string, unknown>)[name];
}

/**
 * The clipboard text for one entry of every kind but a truncated tool
 * result, whose full output is fetched before there is a text to copy —
 * `copyTextFor` reads the page's held text for one of those, so a caller
 * must settle `needsFullOutput` first.
 */
export function copyTextFor(envelope: EntryEnvelope): string {
  const inner: unknown = body(envelope);
  switch (envelope.kind) {
    case 'user':
      return userWords(str(field(inner, 'display')));
    case 'system':
    case 'error':
    case 'assistant':
    case 'thinking':
    case 'transient':
      return stripAnsi(str(inner));
    case 'actor':
    case 'intersession':
      return stripAnsi(str(field(inner, 'text')));
    case 'compaction':
      return stripAnsi(str(field(inner, 'summary')));
    case 'tool_call':
      // The raw arguments, exactly as stored — not the pretty-printed
      // form the page shows.
      return stripAnsi(str(field(inner, 'arguments')));
    case 'tool_result':
      return stripAnsi(str(field(inner, 'content')));
    case 'annotation': {
      const citations = Array.isArray(inner) ? inner : [];
      return citations.map((citation) => stripAnsi(str(field(citation, 'title')))).join(', ');
    }
    case 'rule_interrupt':
      return `${str(field(inner, 'rule'))}: ${stripAnsi(parseInterruptBody(str(field(inner, 'body'))).text)}`;
    case 'continuation':
      return stripAnsi(str(field(inner, 'body')));
  }
}

/**
 * Whether the entry is a tool result the server truncated, so its full
 * output must be fetched from `/tool-output/...` before a copy.
 */
export function needsFullOutput(envelope: EntryEnvelope): boolean {
  if (envelope.kind !== 'tool_result') return false;
  return field(body(envelope), 'truncation') != null;
}

/** A user entry's own words: its display text with a leading canvas-metrics
 *  block taken off. */
export function userWords(display: string): string {
  const words = splitCanvasMetrics(display)?.rest ?? display;
  return stripAnsi(words);
}

/**
 * Terminal colour codes — ANSI escape sequences — taken off `text`. A
 * copy is for pasting somewhere else, and an escape sequence pasted into
 * a document is invisible junk.
 */
export function stripAnsi(text: string): string {
  return text.replace(ANSI, '');
}

/** Every escape sequence the terminal's own stripper removes. */
const ANSI =
  // eslint-disable-next-line no-control-regex
  /[\u001b\u009b][[\]()#;?]*(?:(?:(?:[a-zA-Z]*(?:;[-a-zA-Z\d/#&.:=?@~]+)*)?\u0007)|(?:(?:\d{1,4}(?:[;:]\d{0,4})*)?[\dA-PR-TZcf-nq-uy=><~]))/g;
