// A tool result: its output, the full output behind a disclosure, and the
// images it carries behind its own.

/** Full tool outputs already fetched, by entry id. An output never changes
 * once its entry lands, and re-opening a disclosure must be instant. */
const toolOutputs = new Map<string, string>();

import { For, Show, createSignal } from 'solid-js';
import type { JSX } from '@solidjs/web';
import type { ClientMsg } from '../protocol/protocol';
import { splitSkillXml } from './raw_blocks';
import { openLightbox } from './lightbox_state';
import { ATTACHMENT_PREFIX, TOOL_OUTPUT_PREFIX, body } from './shared';

/** The icon the terminal puts before a loaded skill's name. */
const SKILL_ICON = '\u2756';

export function ToolResultView(props: { value: unknown; sessionId: string | null; entryId: string }): JSX.Element {
  const data = () =>
    props.value as {
      name?: string;
      content?: string;
      status?: string;
      truncation?: unknown;
      attachments?: unknown[];
    } | undefined;
  const status = (): string => (data()?.status ?? 'Pending').toLowerCase();
  // A loaded skill is pinned as `<skill name="X" …>body</skill>` XML — prompt
  // machinery, not output to read. The page splits it the way the terminal's
  // summary label does, so the header names the skill and the body is the
  // skill's text rather than the wrapping tag. A `skill` result that is not
  // that shape falls through to the raw text like any other result.
  const parsed = () => (data()?.name === 'skill' ? splitSkillXml(data()?.content ?? '') : null);
  // The truncation meta is the marker: a result that has one has a full
  // output to fetch, and the bytes stay off the socket until asked for.
  const hasFullOutput = (): boolean => data()?.truncation != null;
  const [fullOutput, setFullOutput] = createSignal<string | null>(null);
  const [loading, setLoading] = createSignal(false);
  // The images a result carries — a `read_image` picture, today the only
  // source — are listed on the wire without their bytes. The page reads how
  // many there are, and fetches each from the attachment route, the same
  // address a user entry's image comes from.
  const attachments = (): unknown[] => {
    const list = data()?.attachments;
    return Array.isArray(list) ? list : [];
  };
  // The thumbnails are created only once the result is open: a closed result
  // holds no `<img>`, so a transcript of closed results asks for no image
  // bytes at all. The disclosure's own `toggle` event is the one signal.
  const [open, setOpen] = createSignal(false);

  const loadFullOutput = async (): Promise<void> => {
    const cached = toolOutputs.get(props.entryId);
    if (cached !== undefined) {
      setFullOutput(cached);
      return;
    }
    if (props.sessionId === null) return;
    setLoading(true);
    try {
      const response = await fetch(`${TOOL_OUTPUT_PREFIX}${props.sessionId}/${props.entryId}`);
      const text = response.ok ? await response.text() : null;
      if (text !== null) toolOutputs.set(props.entryId, text);
      setFullOutput(text);
    } catch {
      setFullOutput(null);
    } finally {
      setLoading(false);
    }
  };

  const attachmentUrl = (index: number): string =>
    `${ATTACHMENT_PREFIX}${props.sessionId ?? ''}/${props.entryId}/${index}`;

  return (
    <details
      class={`entry-body tool result-${status()}`}
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary>
        <span class="entry-role">tool result</span> <code>{data()?.name}</code>
        <Show when={parsed() !== null}>
          <span class="entry-note skill-name" data-testid="skill-name">
            {SKILL_ICON} {parsed()!.name}
          </span>
        </Show>
        <span class="entry-status">{status()}</span>
      </summary>
      <Show when={parsed() !== null} fallback={<pre class="entry-text">{data()?.content}</pre>}>
        <pre class="entry-text" data-testid="skill-result">{parsed()!.body}</pre>
      </Show>
      <Show when={hasFullOutput()}>
        <details
          class="tool-output"
          data-testid="tool-output"
          onToggle={(event) => {
            if (event.currentTarget.open && fullOutput() === null && !loading()) void loadFullOutput();
          }}
        >
          <summary>full output</summary>
          <Show
            when={!loading()}
            fallback={
              <span class="tool-output-spinner" data-testid="tool-output-spinner">
                <span class="spinner spinner-small" aria-hidden="true"><i /></span> loading full output…
              </span>
            }
          >
            <Show when={fullOutput() !== null} fallback={<p class="tool-output-missing">full output unavailable</p>}>
              <pre class="entry-text">{fullOutput()}</pre>
            </Show>
          </Show>
        </details>
      </Show>
      {/* Created only while the result is open, and never through the
          markdown pipeline: the sanitizer allows only http(s) image sources
          and would strip the route's relative address. A tap opens the same
          address at full size — the bytes are already cached. */}
      <Show when={open() && attachments().length > 0}>
        <div class="entry-attachments" data-testid="entry-attachments">
          <For each={attachments()}>
            {(_attachment, index) => (
              <img
                class="attachment"
                data-testid="attachment"
                src={attachmentUrl(index())}
                alt="tool result image"
                onClick={(event) => {
                  event.stopPropagation();
                  openLightbox(attachmentUrl(index()));
                }}
              />
            )}
          </For>
        </div>
      </Show>
    </details>
  );
}
