// How many loaded sessions a row's subtree holds — the number the row
// menu's tree items name when they arm a confirm.
//
// The rail already holds the tree: every row carries its persisted
// parent, and the page indents by depth. Counting here costs no round
// trip, and the count is the loaded subtree's size — a descendant that is
// not listed (archived, on disk only) is not counted, while the store and
// lifecycle actors still archive it. The confirm line is a prompt, not a
// contract.

import type { SessionRow } from '../protocol/protocol';

/**
 * The number of sessions in `rootId`'s subtree among `rows`, the root
 * included.
 *
 * A root the list does not hold counts as one: the row the user tapped
 * exists by construction, and one is what a childless root's tree is. The
 * walk keeps a visited set so a malformed parent link can never loop.
 */
export function subtreeCount(rows: readonly SessionRow[], rootId: string): number {
  const childrenOf = new Map<string, string[]>();
  for (const row of rows) {
    if (row.parent_session === null) continue;
    const siblings = childrenOf.get(row.parent_session);
    if (siblings === undefined) {
      childrenOf.set(row.parent_session, [row.session_id]);
    } else {
      siblings.push(row.session_id);
    }
  }

  const visited = new Set<string>();
  const queue = [rootId];
  while (queue.length > 0) {
    const id = queue.shift();
    if (id === undefined || visited.has(id)) continue;
    visited.add(id);
    queue.push(...(childrenOf.get(id) ?? []));
  }
  // An unknown root is still visited once, so its tree is exactly itself.
  return visited.size;
}
