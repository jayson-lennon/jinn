// Which way a row's popup opens: down while the room below the row covers
// it, up once it does not. A pure rule over two measurements, so it is
// checked here and the page only reads the answer.

import { describe, it, expect } from 'vitest';
import { popupOpensUp } from './rail';

describe('popupOpensUp', () => {
  it('opens down when the room below the row covers the popup', () => {
    // Given a row ending 100px into a 450px viewport — 350px of room.
    const rowBottom = 100;
    const viewport = 450;

    // When asking which way the popup opens.
    const up = popupOpensUp(rowBottom, viewport);

    // Then it opens down.
    expect(up).toBe(false);
  });

  it('opens up when the room below the row is short of the popup', () => {
    // Given a row ending 320px into a 450px viewport — 130px of room.
    const rowBottom = 320;
    const viewport = 450;

    // When asking which way the popup opens.
    const up = popupOpensUp(rowBottom, viewport);

    // Then it opens up.
    expect(up).toBe(true);
  });

  it('opens down at the exact boundary, where the room just covers it', () => {
    // Given a row ending exactly one popup's height from the bottom.
    const viewport = 450;
    const rowBottom = viewport - 200;

    // When asking which way the popup opens.
    const up = popupOpensUp(rowBottom, viewport);

    // Then it opens down — the room is exactly enough.
    expect(up).toBe(false);
  });
});
