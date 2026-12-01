// The kind label: which origins the status row and the session rail name,
// and which they leave as an ordinary conversation. The rule is one pure
// function both surfaces read, so this file checks that function alone.

import { describe, it, expect } from 'vitest';
import { kindOf, NAMED_KINDS } from './status';

describe('kindOf', () => {
  it.each([
    ['subagent', 'subagent'],
    ['bot', 'bot'],
    ['automated', 'automated'],
  ])('names the origin %s as its kind', (origin, expected) => {
    // Given an origin that is a kind.
    // When asking which kind it names.
    const kind = kindOf(origin);

    // Then the kind is that origin's own name.
    expect(kind).toBe(expected);
  });

  it.each(['user', 'fork', undefined])('leaves %s as an ordinary conversation', (origin) => {
    // Given an origin that is not a kind, or none at all.
    // When asking which kind it names.
    const kind = kindOf(origin);

    // Then nothing is named.
    expect(kind).toBeNull();
  });

  it('names every kind the wire can spell besides the ordinary two', () => {
    // Given the kinds the two surfaces name.
    // When reading them.
    // Then the three machine-made kinds are all there, and only those.
    expect([...NAMED_KINDS].sort()).toEqual(['automated', 'bot', 'subagent']);
  });
});
