// A continuation marker: the harness cleared the context here, and this is
// the prompt the model received.

import type { JSX } from '@solidjs/web';
import { renderMarkdown } from '../markdown/markdown';
import { body, str } from './shared';

/**
 * The context-continuation marker, as a harness-tinted block.
 *
 * Shown in full rather than collapsed to a header: the prompt is short by
 * construction, and a reader scanning the transcript for where the model
 * "forgot" needs to see the clear. The header names the count of entries
 * that left the model's view, never a "rule fired" — this is not a stream
 * rule, and reading it as one would send the reader hunting for one.
 */
export function ContinuationView(props: { value: unknown; entryId: string }): JSX.Element {
  const data = () =>
    props.value as { body?: string; entries_excluded?: number } | undefined;
  return (
    <details class="entry-body continuation" open>
      <summary>
        <span class="entry-role">↻ context cleared</span> {data()?.entries_excluded ?? 0} entries left the
        model's view
      </summary>
      <div class="entry-prose" innerHTML={renderMarkdown(data()?.body ?? '', props.entryId)} />
    </details>
  );
}
