// One clipboard write, on every origin the web UI can be opened from.
//
// The modern `navigator.clipboard.writeText` is the first choice, but the
// browser exposes it only in a secure context — https, or http on loopback.
// A jinn bound to the local network and opened over plain http is a normal
// way to reach the web UI, and there the API is simply absent. So when it is
// missing, or when it refuses, the write falls back to the legacy
// `document.execCommand('copy')` over an off-screen textarea: deprecated in
// the spec, but honoured by every engine on http, and valid inside a user
// gesture — which every caller is, since a copy is always a click.
//
// The answer is one boolean: the text is on the clipboard, or nothing put
// it there. The caller decides what to show for either.

/**
 * Copies `text` to the clipboard: the modern API when the browser exposes
 * it, the legacy exec command otherwise. Resolves whether a write went
 * through; never rejects.
 */
export async function copyText(text: string): Promise<boolean> {
  const clipboard = typeof navigator !== 'undefined' ? navigator.clipboard : undefined;
  if (clipboard !== undefined) {
    try {
      await clipboard.writeText(text);
      return true;
    } catch {
      // Refused — permission, a non-secure context, a locked clipboard — so
      // the legacy path gets its turn below.
    }
  }
  return legacyCopy(text);
}

/**
 * The legacy write: a readonly textarea holding the text, selected, copied
 * through `execCommand`, then removed. Readonly keeps a phone's keyboard
 * down; the off-screen position keeps the page's layout untouched; the
 * `finally` keeps the node out of the document whatever the copy does.
 */
function legacyCopy(text: string): boolean {
  const node = document.createElement('textarea');
  node.value = text;
  node.setAttribute('readonly', '');
  node.style.position = 'fixed';
  node.style.left = '-9999px';
  node.setAttribute('aria-hidden', 'true');
  document.body.appendChild(node);
  try {
    node.select();
    node.setSelectionRange(0, text.length);
    return execCommandCopy();
  } catch {
    return false;
  } finally {
    node.remove();
  }
}

/**
 * `document.execCommand` is not in TypeScript's DOM lib under the project's
 * settings, so it is reached through a narrowed view of `document` rather
 * than a suppression comment: the shape is declared once, here.
 */
function execCommandCopy(): boolean {
  type ExecCommandDocument = Document & { execCommand: (command: string) => boolean };
  return (document as ExecCommandDocument).execCommand('copy');
}
