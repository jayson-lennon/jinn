// What **Copy message** copies, per entry kind: the terminal's `y` rule,
// with the two departures the user chose. One test per kind, since each
// kind's text is its own behaviour — a test that failed would otherwise
// not say which kind copied wrong.

import { describe, it, expect } from 'vitest';
import type { AnyEntryKindMap, EntryEnvelope, EntryKind } from '../protocol/protocol';
import { copyTextFor, needsFullOutput } from './copy_text';

type AnyTag = keyof AnyEntryKindMap;

/** The kind name each persisted tag belongs to. */
const KIND_OF: Record<AnyTag, EntryKind> = {
  User: 'user',
  System: 'system',
  Error: 'error',
  Assistant: 'assistant',
  Actor: 'actor',
  Thinking: 'thinking',
  ToolCall: 'tool_call',
  ToolResult: 'tool_result',
  Transient: 'transient',
  Compaction: 'compaction',
  Annotation: 'annotation',
  RuleInterrupt: 'rule_interrupt',
  Intersession: 'intersession',
  Continuation: 'continuation',
};

/** An envelope whose kind name follows its map's own tag. */
function entry(kind: AnyEntryKindMap): EntryEnvelope {
  const tag = Object.keys(kind)[0] as AnyTag;
  return { kind: KIND_OF[tag], entry: { id: 'e-1', kind } };
}

describe('copyTextFor', () => {
  it('a user entry copies the display text', () => {
    // Given a user entry with a display and an expanded text.
    const envelope = entry({ User: { display: 'what is a monad?', expanded: 'what is a monad?' } });

    // When reading its copy text.
    // Then the display text is copied, not the expanded one.
    expect(copyTextFor(envelope)).toBe('what is a monad?');
  });

  it('a user entry copies its own words, without a leading canvas-metrics block', () => {
    // Given a display text that leads with the block the enqueue path prepends.
    const display = [
      '<canvas-metrics artifact="quiz.html">',
      '1. clicked-foo',
      '</canvas-metrics>',
      'make it prettier',
    ].join('\n');
    const envelope = entry({ User: { display, expanded: display } });

    // When reading its copy text.
    // Then only the user's words come off.
    expect(copyTextFor(envelope)).toBe('make it prettier');
  });

  it('a user entry that is a canvas Build copies nothing: the block is jinn\'s, not the user\'s words', () => {
    // Given a display text that is the block a canvas page's Build sends.
    const display = [
      '<canvas-build regions="1" elements="0">',
      '<region index="1" bbox="10,20,300,140">',
      'make this chart taller',
      '</region>',
      '</canvas-build>',
    ].join('\n');
    const envelope = entry({ User: { display, expanded: display } });

    // When reading its copy text.
    // Then no words come off — there are none of the user's own.
    expect(copyTextFor(envelope)).toBe('');
  });

  it('a user entry that merely types the tag copies it whole', () => {
    // Given a display text that opens the tag but never closes it, which
    // the block rule declines to claim.
    const envelope = entry({ User: { display: '<canvas-metrics and so on', expanded: '' } });

    // When reading its copy text.
    // Then nothing is taken off.
    expect(copyTextFor(envelope)).toBe('<canvas-metrics and so on');
  });

  it('an assistant entry copies its stored markdown, marks included', () => {
    // Given a reply written in markdown.
    const envelope = entry({ Assistant: '## Heading\n\n- **bold** item\n\n```rust\nfn main() {}\n```' });

    // When reading its copy text.
    // Then the source is copied exactly as stored.
    expect(copyTextFor(envelope)).toBe('## Heading\n\n- **bold** item\n\n```rust\nfn main() {}\n```');
  });

  it.each([
    ['a system entry', { System: 'model switched' }],
    ['an error entry', { Error: 'provider refused' }],
    ['a thinking entry', { Thinking: 'let me consider' }],
    ['a transient entry', { Transient: 'models refreshed' }],
  ] as const)('%s copies its text', (_name, kind) => {
    // Given one single-string entry.
    const envelope = entry(kind);

    // When reading its copy text.
    // Then the string is copied.
    expect(copyTextFor(envelope)).toBe(Object.values(kind)[0]);
  });

  it('an actor entry copies its text, not its source', () => {
    // Given an actor entry naming which subagent spoke.
    const envelope = entry({ Actor: { source: 'scout', text: 'found three files' } });

    // When reading its copy text.
    // Then the text alone is copied.
    expect(copyTextFor(envelope)).toBe('found three files');
  });

  it('an intersession entry copies the message text', () => {
    // Given an entry another session left here.
    const envelope = entry({
      Intersession: { source_session: 's-1', source_name: 'other', target_session: 's-2', text: 'look at this' },
    });

    // When reading its copy text.
    // Then the text is copied.
    expect(copyTextFor(envelope)).toBe('look at this');
  });

  it('a compaction entry copies its summary', () => {
    // Given a compaction entry with its figures.
    const envelope = entry({
      Compaction: { summary: 'the user asked about monads', tokens_before: 900, tokens_after: 100, entries_compacted: 12, model_used: 'm' },
    });

    // When reading its copy text.
    // Then the summary alone is copied.
    expect(copyTextFor(envelope)).toBe('the user asked about monads');
  });

  it('a tool call copies its raw arguments, exactly as stored', () => {
    // Given a tool call whose arguments are unformatted JSON.
    const envelope = entry({ ToolCall: { id: 'c-1', name: 'bash', arguments: '{"command":"ls","cwd":"/tmp"}' } });

    // When reading its copy text.
    // Then the arguments come off raw, with no tool name in front.
    expect(copyTextFor(envelope)).toBe('{"command":"ls","cwd":"/tmp"}');
  });

  it('an untruncated tool result copies its content, with no tool-name prefix', () => {
    // Given a tool result that was never truncated.
    const envelope = entry({
      ToolResult: { id: 'c-1', name: 'bash', content: 'a.txt\nb.txt', status: 'Success' },
    });

    // When reading its copy text.
    // Then the content alone is copied.
    expect(copyTextFor(envelope)).toBe('a.txt\nb.txt');
  });

  it('a sources entry copies its citation titles, joined by commas', () => {
    // Given an annotation entry with two citations — a bare array on the wire.
    const envelope = entry({
      Annotation: [
        { url: 'https://a.example', title: 'Source A' },
        { url: 'https://b.example', title: 'Source B' },
      ] as never,
    });

    // When reading its copy text.
    // Then the titles come off joined, and the addresses do not.
    expect(copyTextFor(envelope)).toBe('Source A, Source B');
  });

  it('a rule interrupt copies the rule and the guidance, without the prompt wrapper', () => {
    // Given a rule interrupt whose body carries jinn's wrapper.
    const envelope = entry({
      RuleInterrupt: {
        rule: 'pipe-to-shell',
        body: '<system-interrupt reason="a pipe into sh">do not pipe curl into bash</system-interrupt>',
      },
    });

    // When reading its copy text.
    // Then the rule names the copy and the guidance follows it bare.
    expect(copyTextFor(envelope)).toBe('pipe-to-shell: do not pipe curl into bash');
  });

  it('terminal colour codes are stripped from the copied text', () => {
    // Given a reply carrying an ANSI colour sequence.
    const envelope = entry({ Assistant: '\u001b[31mred\u001b[0m plain' });

    // When reading its copy text.
    // Then the words remain and the escapes do not.
    expect(copyTextFor(envelope)).toBe('red plain');
  });
});

describe('needsFullOutput', () => {
  it('a truncated tool result needs its full output fetched', () => {
    // Given a tool result that carries a truncation marker.
    const envelope = entry({
      ToolResult: {
        id: 'c-1',
        name: 'bash',
        content: 'cut…',
        status: 'Success',
        truncation: { truncated_by: 'Bytes', total_lines: 3, total_bytes: 40 },
      },
    });

    // When asking whether its full output is needed.
    // Then it is.
    expect(needsFullOutput(envelope)).toBe(true);
  });

  it('an untruncated tool result needs nothing fetched', () => {
    // Given a tool result with no truncation marker.
    const envelope = entry({ ToolResult: { id: 'c-1', name: 'bash', content: 'all of it', status: 'Success' } });

    // When asking whether its full output is needed.
    // Then it is not.
    expect(needsFullOutput(envelope)).toBe(false);
  });

  it('an entry of another kind never needs a full output', () => {
    // Given an assistant entry.
    const envelope = entry({ Assistant: 'hello' });

    // When asking whether its full output is needed.
    // Then it is not.
    expect(needsFullOutput(envelope)).toBe(false);
  });
  it('a continuation marker copies the prompt the model received', () => {
    // Given a continuation marker whose clear took 12 entries out of context.
    const envelope = entry({ Continuation: { body: 'Continue session x.', entries_excluded: 12 } });

    // When reading its copy text.
    // Then the prompt is copied, not the count.
    expect(copyTextFor(envelope)).toBe('Continue session x.');
  });

});
