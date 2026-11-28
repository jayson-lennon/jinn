// The hamburger panel's row order: what needs a session, a rule, what is
// listed at every time, the groups, and the trailing items — and the rule
// that is absent when there is no session band to close.

import { describe, it, expect } from 'vitest';
import { menuLayout, type MenuItem, type MenuGroup, type MenuProps } from './menu';

/** An item that only names itself; nothing here ever runs it. */
const item = (id: string): MenuItem => ({ id, label: id, run: () => undefined });

/** A group that only names itself; nothing here ever picks it. */
const group = (id: string): MenuGroup => ({
  id,
  label: id,
  testId: `${id}-group`,
  options: [],
  pick: () => undefined,
});

/** Each row as a short tag, so an expected order reads as a sentence. */
const tags = (props: MenuProps): string[] =>
  menuLayout(props).map((slot) => {
    switch (slot.kind) {
      case 'item':
        return `item:${slot.item.id}`;
      case 'separator':
        return 'rule';
      case 'group':
        return `group:${slot.group.testId}`;
    }
  });

describe('menuLayout', () => {
  it('lists the session items, then the rule, then the every-time items', () => {
    // Given a session band of two items and an every-time band of two.
    const props: MenuProps = {
      sessionItems: [item('archive'), item('skills')],
      items: [item('new-session'), item('applets')],
    };

    // When laying out the panel.
    const rows = tags(props);

    // Then the rule sits between the two bands.
    expect(rows).toEqual([
      'item:archive',
      'item:skills',
      'rule',
      'item:new-session',
      'item:applets',
    ]);
  });

  it.each([
    ['an absent session band', {}],
    ['an empty session band', { sessionItems: [] }],
  ])('draws no rule with %s', (_label, session: Partial<MenuProps>) => {
    // Given a session band with no item, and an every-time band.
    const props: MenuProps = { ...session, items: [item('new-session')] };

    // When laying out the panel.
    const rows = tags(props);

    // Then there is no rule, and the panel starts at the first item.
    expect(rows).toEqual(['item:new-session']);
  });

  it('lists the groups after every item', () => {
    // Given an item, a group, and nothing else.
    const props: MenuProps = { items: [item('new-session')], groups: [group('theme')] };

    // When laying out the panel.
    const rows = tags(props);

    // Then the group is the last row, after the item.
    expect(rows).toEqual(['item:new-session', 'group:theme-group']);
  });

  it('lists the trailing items after every group', () => {
    // Given a group and a trailing item.
    const props: MenuProps = {
      items: [item('new-session')],
      groups: [group('theme')],
      trailing: [item('notifications')],
    };

    // When laying out the panel.
    const rows = tags(props);

    // Then the trailing item is the last row, under the group.
    expect(rows).toEqual(['item:new-session', 'group:theme-group', 'item:notifications']);
  });

  it('places the rule after the last session item and before the first every-time item', () => {
    // Given a session band of three and an every-time band of one.
    const props: MenuProps = {
      sessionItems: [item('archive'), item('skills'), item('mcp')],
      items: [item('new-session')],
    };

    // When laying out the panel.
    const rows = tags(props);

    // Then the rule is the fourth row: after mcp, before new-session.
    expect(rows[3]).toBe('rule');
    expect(rows[2]).toBe('item:mcp');
    expect(rows[4]).toBe('item:new-session');
  });
});
