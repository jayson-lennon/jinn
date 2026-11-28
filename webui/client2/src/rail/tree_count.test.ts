// The subtree count: how many loaded sessions a row's tree items will
// name when they arm a confirm. The rows are the server's own; this file
// checks only the walk over them.

import { describe, it, expect } from 'vitest';
import { subtreeCount } from './tree_count';
import type { SessionRow } from '../protocol/protocol';

/** A row with a chosen parent, so a tree can be arranged by hand. */
function row(id: string, parent: string | null): SessionRow {
  return {
    session_id: id,
    title: id,
    is_active: false,
    is_busy: false,
    is_tearing_down: false,
    in_library: false,
    last_settled_at: null,
    parent_session: parent,
    origin: 'user',
    depth: 0,
  } as SessionRow;
}

describe('subtreeCount', () => {
  it('a root with two loaded descendants counts three', () => {
    // Given a root, a child under it, and a grandchild under the child.
    const rows = [row('root', null), row('child', 'root'), row('grandchild', 'child')];

    // When counting the root's subtree.
    const count = subtreeCount(rows, 'root');

    // Then it is three: the root and both descendants.
    expect(count).toBe(3);
  });

  it('a childless root counts one', () => {
    // Given a root with no children.
    const rows = [row('root', null)];

    // When counting its subtree.
    const count = subtreeCount(rows, 'root');

    // Then it is one: the root alone.
    expect(count).toBe(1);
  });

  it('a root the list does not hold counts one', () => {
    // Given a list that does not carry the named root at all.
    const rows = [row('other', null)];

    // When counting a root that is not among the rows.
    const count = subtreeCount(rows, 'missing');

    // Then it is one — the row the user tapped is its own tree.
    expect(count).toBe(1);
  });

  it('a sibling subtree is not counted', () => {
    // Given a root with one child, beside an unrelated parent and child.
    const rows = [
      row('root', null),
      row('child', 'root'),
      row('stranger', null),
      row('strangers-child', 'stranger'),
    ];

    // When counting the root's subtree.
    const count = subtreeCount(rows, 'root');

    // Then it is two: the root and its own child, nothing of the stranger's.
    expect(count).toBe(2);
  });

  it('a deep chain counts every level', () => {
    // Given a four-level chain.
    const rows = [
      row('a', null),
      row('b', 'a'),
      row('c', 'b'),
      row('d', 'c'),
    ];

    // When counting from the top.
    const count = subtreeCount(rows, 'a');

    // Then all four are counted.
    expect(count).toBe(4);
  });

  it('a malformed cycle terminates and counts what it reached', () => {
    // Given two rows that each name the other as parent.
    const rows = [row('x', 'y'), row('y', 'x')];

    // When counting from either.
    const count = subtreeCount(rows, 'x');

    // Then the walk stops, having reached both.
    expect(count).toBe(2);
  });
});
