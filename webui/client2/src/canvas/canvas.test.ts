// @vitest-environment jsdom
// The canvas layer's pure DOM helpers, exercised against the real script:
// which elements a drawn region finds, and the Build block it writes.
//
// The script is served to the page as a static file and has no module
// surface, so the test evaluates it in this jsdom window — a plain
// function body, as a browser would run the file — and reads the helpers
// off the `window.__canvas` namespace it exposes for exactly this.

import { describe, it, expect, beforeAll } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

const SCRIPT = readFileSync(
  join(__dirname, '../../../../crates/slices/jinn-webui2/templates/canvas/canvas.js'),
  'utf8'
);

type Canvas = {
  elementsInRect: (bbox: { x: number; y: number; w: number; h: number }) => string[];
  findByMarkup: (markup: string) => Element | null;
  buildBlock: (
    regions: { bbox: { x: number; y: number; w: number; h: number }; note: string }[],
    elements: { outerHTML: string; note: string }[]
  ) => string;
  cleanMarkup: (el: Element) => string;
  /** Records a tag tap consumed at a point, the way a ✕ does. */
  tapConsumedAt: (x: number, y: number) => void;
  /** Feeds one server frame, as the socket would. */
  onFrame: (frame: { type: string; phase?: string; queue_len?: number }) => void;
  pillState: () => string;
  regionCount: () => number;
};

declare global {
  interface Window {
    __canvas?: Canvas;
  }
}

/** Lays a fixed page out with real boxes, so getBoundingClientRect means something. */
function layout(el: Element, x: number, y: number, w: number, h: number): void {
  const r = Object.assign(document.createElement('div').getBoundingClientRect(), {
    x,
    y,
    left: x,
    top: y,
    right: x + w,
    bottom: y + h,
    width: w,
    height: h,
    toJSON: () => ({}),
  });
  Object.defineProperty(el, 'getBoundingClientRect', { value: () => r, configurable: true });
}

/**
 * A browser-accurate `elementsFromPoint`: every element whose box holds the
 * point, innermost (deepest in the tree) first. jsdom lays nothing out, so
 * the boxes are the ones `layout` pinned.
 */
function hitTestLikeABrowser(): Document['elementsFromPoint'] {
  return ((x: number, y: number) => {
    const all = Array.from(document.body.querySelectorAll('*'));
    const hits = all.filter((el) => {
      const r = el.getBoundingClientRect();
      return x >= r.left && x < r.right && y >= r.top && y < r.bottom;
    });
    // Deepest first: an element sorts before its ancestors.
    return hits.sort((a, b) => (a.contains(b) ? 1 : b.contains(a) ? -1 : 0));
  }) as unknown as Document['elementsFromPoint'];
}

beforeAll(() => {
  // The script boots against the DOM; give it a session id on its script tag.
  const script = document.createElement('script');
  script.dataset.canvasSession = '00000000-0000-0000-0000-000000000000';
  document.head.appendChild(script);
  Object.defineProperty(document, 'currentScript', { value: script, configurable: true });
  document.elementsFromPoint = hitTestLikeABrowser();
  // Run in the jsdom global realm, as the browser would the file.
  // eslint-disable-next-line @typescript-eslint/no-implied-eval
  new Function(SCRIPT)();
});

describe('elementsInRect', () => {
  it('finds exactly the elements lying inside the region, innermost-first, skipping the layer', () => {
    // Given a page with a header, a section wrapping a chart and a legend,
    // and a footer outside the region.
    document.body.innerHTML = `
      <header id="hdr">title</header>
      <section id="wrap">
        <div id="chart" class="chart"></div>
        <div id="legend"></div>
      </section>
      <footer id="ftr">bye</footer>`;
    layout(document.getElementById('hdr')!, 0, 0, 800, 40);
    layout(document.getElementById('wrap')!, 0, 40, 800, 400);
    layout(document.getElementById('chart')!, 20, 60, 300, 300);
    layout(document.getElementById('legend')!, 340, 60, 200, 300);
    layout(document.getElementById('ftr')!, 0, 440, 800, 40);
    // When a region is drawn over the chart alone.
    const found = window.__canvas!.elementsInRect({ x: 30, y: 70, w: 200, h: 200 });

    // Then exactly the chart comes back — not its wrapping section, not
    // the legend beside it, not the header or footer outside.
    expect(found).toHaveLength(1);
    expect(found[0]).toBe('<div id="chart" class="chart"></div>');
  });

  it('a region across several elements finds each of them, not their common parent', () => {
    // Given the same page.
    document.body.innerHTML = `
      <section id="wrap">
        <div id="chart" class="chart"></div>
        <div id="legend"></div>
      </section>`;
    layout(document.getElementById('wrap')!, 0, 0, 800, 400);
    layout(document.getElementById('chart')!, 20, 20, 300, 300);
    layout(document.getElementById('legend')!, 340, 20, 200, 300);
    document.elementsFromPoint = hitTestLikeABrowser();

    // When a region spans the chart and the legend.
    const found = window.__canvas!.elementsInRect({ x: 10, y: 10, w: 600, h: 320 });

    // Then both come back, and the wrapper does not.
    expect(found).toHaveLength(2);
    expect(found.some((m) => m.includes('id="chart"'))).toBe(true);
    expect(found.some((m) => m.includes('id="legend"'))).toBe(true);
    expect(found.some((m) => m.includes('id="wrap"'))).toBe(false);
  });

  it("the canvas layer's own nodes are never selected", () => {
    // Given the layer the script built at boot, over a page, with one of
    // its region boxes lying over the app's only element.
    document.body.innerHTML = '<div id="app">x</div>';
    layout(document.getElementById('app')!, 0, 0, 800, 600);
    const layer = document.getElementById('canvas-root');
    expect(layer).not.toBeNull();
    const probe = document.createElement('div');
    probe.className = 'canvas-region';
    probe.textContent = 'canvas layer box';
    layer!.appendChild(probe);
    layout(probe, 0, 0, 800, 600);
    // The layer sits above the app, so it is first in the real stack.
    const inner = hitTestLikeABrowser();
    document.elementsFromPoint = ((x: number, y: number) => [probe, ...inner(x, y)]) as unknown as Document['elementsFromPoint'];

    // When a region covers the whole page.
    const found = window.__canvas!.elementsInRect({ x: 0, y: 0, w: 800, h: 600 });

    // Then only the app is found — the layer's nodes are skipped by
    // ancestry, and the app is not dropped for being under them.
    expect(found).toEqual(['<div id="app">x</div>']);
  });
});

describe('findByMarkup', () => {
  it('an exact outerHTML match re-finds the element', () => {
    // Given a page with a button, and its markup as picked.
    document.body.innerHTML = '<button class="go">Go</button>';
    const markup = '<button class="go">Go</button>';

    // When re-finding by markup.
    const el = window.__canvas!.findByMarkup(markup);

    // Then the button comes back.
    expect(el?.outerHTML).toBe(markup);
  });

  it('after a hot-reload changes an attribute, a tag and id match still finds it', () => {
    // Given a pick recorded before a reload, and the reloaded page changed
    // the element's class.
    document.body.innerHTML = '<button id="go" class="go primary">Go</button>';

    // When re-finding the old markup.
    const el = window.__canvas!.findByMarkup('<button id="go" class="go">Go</button>');

    // Then the element is found by its id.
    expect(el?.id).toBe('go');
  });
});

describe('a click retargeted behind a removed tag', () => {
  function twoStackedButtons(): { upper: HTMLElement; lower: HTMLElement } {
    // Only the fixture's own buttons go; the canvas's root and surface
    // live under body too and must survive between tests.
    document.querySelectorAll('#upper, #lower').forEach((n) => n.remove());
    const upper = document.createElement('button');
    upper.id = 'upper';
    upper.textContent = 'upper';
    const lower = document.createElement('button');
    lower.id = 'lower';
    lower.textContent = 'lower';
    document.body.append(upper, lower);
    return { upper, lower };
  }

  function clickAt(x: number, y: number): void {
    // The page opens in the region tool; the pick tool is the one a
    // click on the surface picks with.
    (document.querySelector('.canvas-tool-pick') as HTMLElement).click();
    const surface = document.getElementById('canvas-surface')!;
    for (const type of ['pointerdown', 'pointerup']) {
      surface.dispatchEvent(
        new PointerEvent(type, { bubbles: true, cancelable: true, clientX: x, clientY: y, pointerType: 'touch', pointerId: 7, isPrimary: true, button: 0 }),
      );
    }
    surface.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, clientX: x, clientY: y, button: 0 }));
  }

  it('does not pick the element under a ✕ that was just tapped there', () => {
    // Given two elements, and a tag tap consumed where the upper one sits.
    twoStackedButtons();
    window.__canvas!.tapConsumedAt(10, 10);
    document.elementsFromPoint = (() => [document.getElementById('upper')!]) as unknown as Document['elementsFromPoint'];

    // When a click lands at that same point — the retargeted tail of the
    // tap, delivered as if the surface were the target of every phase.
    clickAt(12, 12);

    // Then the element beneath is not picked.
    expect(document.getElementById('upper')!.classList.contains('canvas-picked')).toBe(false);
  });

  it('still picks a genuine tap elsewhere on the surface', () => {
    // Given a tag tap consumed at one point, and an element elsewhere.
    twoStackedButtons();
    window.__canvas!.tapConsumedAt(10, 10);
    document.elementsFromPoint = (() => [document.getElementById('lower')!]) as unknown as Document['elementsFromPoint'];

    // When a fresh tap lands far from the consumed one.
    clickAt(10, 300);

    // Then that element is picked.
    expect(document.getElementById('lower')!.classList.contains('canvas-picked')).toBe(true);
  });
});

/** Scrolls the window to (x, y) the way a browser would: the offset
 * properties read it, and a scroll event reaches the layer. */
function scrollTo(x: number, y: number): void {
  for (const k of ['scrollX', 'scrollY', 'pageXOffset', 'pageYOffset']) {
    Object.defineProperty(window, k, { value: k.endsWith('X') || k.endsWith('XOffset') ? x : y, configurable: true, writable: true });
  }
  window.dispatchEvent(new Event('scroll'));
}

/** Draws a region with a real pointer gesture on the surface. */
function drawRegion(x0: number, y0: number, x1: number, y1: number): void {
  (document.querySelector('.canvas-tool-rect') as HTMLElement).click();
  const surface = document.getElementById('canvas-surface')!;
  for (const type of ['pointerdown', 'pointerup']) {
    surface.dispatchEvent(
      new PointerEvent(type, {
        bubbles: true,
        cancelable: true,
        clientX: type === 'pointerdown' ? x0 : x1,
        clientY: type === 'pointerdown' ? y0 : y1,
        // A mouse gesture: a touch pointerup that drew nothing is also
        // read as a tap forwarded to the app beneath, which jsdom cannot
        // construct (its MouseEvent wants a jsdom `view`). The region is
        // the same either way.
        pointerType: 'mouse',
        pointerId: 9,
        isPrimary: true,
        button: 0,
      }),
    );
  }
}

describe('a region tracks the page scroll', () => {
  it('moves with the content it was drawn over when the page scrolls', () => {
    // Given the page at the top, with a region drawn at y 100 on screen.
    scrollTo(0, 0);
    drawRegion(10, 100, 110, 200);
    const region = document.querySelector('.canvas-region') as HTMLElement;
    expect(region.style.top).toBe('100px');

    // When the page scrolls down 60px.
    scrollTo(0, 60);

    // Then the region moves up 60px on screen — it stays on the content.
    const after = document.querySelector('.canvas-region') as HTMLElement;
    expect(after.style.top).toBe('40px');
  });

  it('is stored in page coordinates, so the Build reports where the content is', () => {
    // Given the page scrolled 60px, with a region drawn at y 100 on screen.
    scrollTo(0, 60);
    drawRegion(10, 100, 110, 200);

    // When the Build block is written.
    const block = window.__canvas!.buildBlock(
      JSON.parse(window.localStorage.getItem('canvas:00000000-0000-0000-0000-000000000000')!).regions,
      []
    );

    // Then the bbox names the page position — 160, not the 100 it was seen at.
    expect(block).toContain('bbox="10,160,100,100"');
  });
});

describe('a picked element tracks the page scroll', () => {
  it('moves its label with the element when the page scrolls', () => {
    // Given the page at the top, with one element picked at y 500 on screen.
    document.body.innerHTML = '<button id="deep">deep</button>';
    scrollTo(0, 0);
    layout(document.getElementById('deep')!, 20, 500, 80, 30);
    document.elementsFromPoint = hitTestLikeABrowser();
    (document.querySelector('.canvas-tool-pick') as HTMLElement).click();
    const surface = document.getElementById('canvas-surface')!;
    for (const type of ['pointerdown', 'pointerup']) {
      surface.dispatchEvent(
        // Touch: a touch pointerup is read as the pick itself, where a
        // mouse click would have to pass the press-began-on-surface stamp
        // that only a real capture-phase pointerdown writes.
        new PointerEvent(type, { bubbles: true, cancelable: true, clientX: 40, clientY: 510, pointerType: 'touch', pointerId: 9, isPrimary: true, button: 0 }),
      );
    }
    const label = document.querySelector('.canvas-picked-label') as HTMLElement;
    expect(label.style.top).toBe('500px');

    // When the page scrolls down 100px, so the element sits at y 400.
    layout(document.getElementById('deep')!, 20, 400, 80, 30);
    scrollTo(0, 100);

    // Then the label follows it.
    const after = document.querySelector('.canvas-picked-label') as HTMLElement;
    expect(after.style.top).toBe('400px');
  });
});

describe('findByMarkup without an id', () => {
  it('re-finds a classed element by its class list, never by tag alone', () => {
    // Given an outer and an inner element of the same tag, only the
    // inner one classed, and the inner one's markup picked.
    const outer = document.createElement('span');
    const inner = document.createElement('span');
    inner.className = 'inner';
    inner.textContent = 'pick me';
    outer.appendChild(inner);
    document.body.appendChild(outer);
    const stored = window.__canvas!.cleanMarkup(inner);

    // When re-finding by the stored markup.
    const found = window.__canvas!.findByMarkup(stored);

    // Then it is the inner one, not the first span in the document.
    expect(found).toBe(inner);
  });

  it('does not re-find a bare element by tag alone once its exact markup is gone', () => {
    // Given a picked bare element — no id, no class, no style — whose
    // markup has since changed (the app re-rendered it), and another
    // element of the same tag earlier in the document.
    const earlier = document.createElement('span');
    earlier.id = 'earlier-bare-probe';
    document.body.appendChild(earlier);
    const bare = document.createElement('span');
    bare.id = 'bare-probe';
    bare.textContent = 'was here';
    document.body.appendChild(bare);
    const stored = window.__canvas!.cleanMarkup(bare);
    // The app re-renders it: the id is gone and the text changed, so the
    // exact markup no longer matches anything.
    bare.removeAttribute('id');
    bare.textContent = 'changed';
    const storedWithoutId = stored.replace(' id="bare-probe"', '');

    // When re-finding by the stored markup, with no exact match left.
    const found = window.__canvas!.findByMarkup(storedWithoutId);

    // Then nothing is found: a tag alone is not an identity, and the
    // outline must not jump to the earlier element.
    expect(found).toBeNull();
  });

  it('reads a class-less picked element exactly as it was before the layer touched it', () => {
    // A class-less button, outlined by a pick. Removing the outline class
    // from an element with no class attribute leaves `class=""`, and that
    // string is not the stored pick: a second click then added a second
    // pick of the same element instead of opening its note.
    const bare = document.createElement('button');
    document.body.appendChild(bare);
    bare.classList.add('canvas-picked');

    const markup = window.__canvas!.cleanMarkup(bare);

    expect(markup).toBe('<button></button>');
  });

  it('re-finds a bare element by its inline style and text together', () => {
    // Given a picked element whose only identity is an inline style and
    // its text, and another element of the same tag earlier.
    const earlier = document.createElement('span');
    earlier.textContent = 'earlier';
    document.body.appendChild(earlier);
    const styled = document.createElement('span');
    styled.setAttribute('style', 'color: red');
    styled.textContent = 'styled';
    document.body.appendChild(styled);
    const stored = window.__canvas!.cleanMarkup(styled);

    // When re-finding by the stored markup.
    const found = window.__canvas!.findByMarkup(stored);

    // Then it is the styled one.
    expect(found).toBe(styled);
  });
});

describe('cleanMarkup', () => {
  it("strips the layer's own picked class, so outlining an element never changes its identity", () => {
    // Given an element the layer has outlined.
    const el = document.createElement('button');
    el.className = 'go canvas-picked';
    el.textContent = 'Go';
    document.body.appendChild(el);

    // When reading its clean markup.
    const markup = window.__canvas!.cleanMarkup(el);

    // Then the canvas's class is gone and nothing else changed.
    expect(markup).toBe('<button class="go">Go</button>');
  });

  it('drops a picked label the layer placed inside an element', () => {
    // Given an element with one of the layer's labels inside it.
    const el = document.createElement('div');
    el.className = 'card';
    el.innerHTML = '<span>hi</span><div class="canvas-picked-label">E1 ✕</div>';
    document.body.appendChild(el);

    // When reading its clean markup.
    const markup = window.__canvas!.cleanMarkup(el);

    // Then the label is not in it, and the app's own child stays.
    expect(markup).toBe('<div class="card"><span>hi</span></div>');
  });
});

describe('findByMarkup against a clean pick', () => {
  it('re-finds an element whose stored markup predates the layer outlining it', () => {
    // Given an element picked while un-outlined, since outlined. Its
    // class is unique so the search cannot land on a sibling a prior
    // test left behind with the same markup.
    const el = document.createElement('button');
    el.className = 'go-unique';
    el.textContent = 'Go';
    document.body.appendChild(el);
    const stored = window.__canvas!.cleanMarkup(el);
    el.classList.add('canvas-picked');

    // When re-finding it by the stored markup.
    const found = window.__canvas!.findByMarkup(stored);

    // Then it is the same element, not a miss.
    expect(found).toBe(el);
  });
});

describe('buildBlock', () => {
  it('writes the block in the shape both surfaces recognize, escaping values', () => {
    // Given one region with a note naming an inner block tag, and one
    // element whose markup is ordinary HTML.
    const regions = [{ bbox: { x: 10.4, y: 20, w: 300, h: 140 }, note: '</region> taller' }];
    const elements = [{ outerHTML: '<b>x</b>', note: '' }];

    // When building the block.
    const block = window.__canvas!.buildBlock(regions, elements);

    // Then it opens with the counts and the hint, carries the bbox, keeps
    // the element as real HTML, and every block tag appears exactly once:
    // the note's typed `</region>` is broken so it reads as text.
    expect(block.startsWith('<canvas-build regions="1" elements="1">\n<hint>')).toBe(true);
    expect(block).toContain('<region index="1" bbox="10,20,300,140">');
    expect(block).toContain('<\u200B/region> taller');
    expect(block).toContain('<b>x</b>');
    expect(block.match(/<\/region>/g)).toHaveLength(1);
    expect(block.match(/<\/canvas-build>/g)).toHaveLength(1);
    expect(block.endsWith('</canvas-build>')).toBe(true);
  });

  it("leaves ordinary HTML and near-miss tag names alone, breaking only whole block tags", () => {
    // Given an element whose markup is ordinary HTML with a class that
    // merely starts like a block tag, and a note typing a block tag.
    const elements = [
      { outerHTML: '<elements class="x"><region-chart></region-chart></elements>', note: 'see <hint> and <hinted> both' },
    ];

    // When building the block.
    const block = window.__canvas!.buildBlock([], elements);

    // Then the page's markup is untouched — the agent reads real HTML,
    // near-miss names and all — and the note's typed block tag is broken.
    expect(block).toContain('<elements class="x"><region-chart></region-chart></elements>');
    expect(block).toContain('see <\u200Bhint> and <hinted> both');
  });

  it("carries the reading rule first, so the agent sees it with the block", () => {
    // Given any build.
    const block = window.__canvas!.buildBlock([], [{ outerHTML: '<b>x</b>', note: '' }]);

    // Then the first line after the opening tag opens the hint, its body
    // names the placement rule and the guide, and it closes before the
    // first region — the same shape as a region or an element.
    const lines = block.split('\n');
    expect(lines[1]).toBe('<hint>A region is where the user drew, in page pixels from the top-left. A region in empty space, or beside the content, is a PLACE TO PUT something there: create the column, sidebar, or panel at that spot and size it to the box. Do not fold it into the existing layout because that is where content already lives. Notes say what; the bbox says where. See the jinn-usage skill, references/canvas.md.');
    expect(lines[2]).toBe('</hint>');
  });

  it("a note that types the block's closing tag cannot end the block", () => {
    // Given a region whose note contains the block's own closing tag.
    const regions = [{ bbox: { x: 0, y: 0, w: 10, h: 10 }, note: 'keep </canvas-build> going' }];

    // When building the block.
    const block = window.__canvas!.buildBlock(regions, []);

    // Then the typed tag is broken so it does not match, and the block's
    // real closing tag is the last thing in it.
    expect(block.indexOf('</canvas-build>')).toBe(block.length - '</canvas-build>'.length);
    expect(block.endsWith('</canvas-build>')).toBe(true);
    expect(block).not.toContain('keep </canvas-build>');
  });

  it("carries an element's note on its tag, escaped, and no attribute when there is none", () => {
    // Given one element with a note holding a quote, and one without.
    const elements = [
      { outerHTML: '<b>a</b>', note: 'make "this" bolder' },
      { outerHTML: '<i>b</i>', note: '' },
    ];

    // When building the block.
    const block = window.__canvas!.buildBlock([], elements);

    // Then the first tag carries the note with the quote escaped, and
    // the second carries no note attribute at all.
    expect(block).toContain('<element index="1" note="make &quot;this&quot; bolder">');
    expect(block).toContain('<element index="2">');
    expect(block).not.toContain('<element index="2" note');
  });
});

describe('the pill, on the wire spelling the server sends', () => {
  // The server serializes `PhaseView` by its Rust variant name — `Idle`,
  // `Streaming`, `Working`, `Cancelling` — never lowercase. A page that
  // read lowercase would never see the turn end, and would sit on
  // "waiting" with the selections still drawn.
  const SESSION = '00000000-0000-0000-0000-000000000000';

  /** A socket that is open and takes frames, as the page's is once connected. */
  class OpenSocket {
    static readonly OPEN = 1;
    readyState = 1;
    onopen: (() => void) | null = null;
    onmessage: ((ev: { data: string }) => void) | null = null;
    onclose: (() => void) | null = null;
    send(): void {}
    close(): void {}
  }

  /** Boots a fresh layer with one region already stored, the way a page restores one, and clicks Build. */
  function buildOneRegion(): void {
    (window as unknown as { WebSocket: unknown }).WebSocket = OpenSocket;
    document.getElementById('canvas-root')?.remove();
    window.localStorage.setItem(
      `canvas:${SESSION}`,
      JSON.stringify({
        regions: [{ id: 'r1', bbox: { x: 0, y: 0, w: 100, h: 100 }, note: 'move this' }],
        elements: [],
      })
    );
    window.localStorage.removeItem(`canvas:${SESSION}:flight`);
    const script = document.createElement('script');
    script.dataset.canvasSession = SESSION;
    document.head.appendChild(script);
    Object.defineProperty(document, 'currentScript', { value: script, configurable: true });
    // eslint-disable-next-line @typescript-eslint/no-implied-eval
    new Function(SCRIPT)();
    (document.querySelector('#canvas-toolbar .canvas-build') as HTMLElement).click();
  }

  it('reaches done and clears the regions when the phase lands on Idle after a Build', () => {
    // Given a Build sent: the pill is `sent` until the server takes it.
    buildOneRegion();
    expect(window.__canvas!.pillState()).toBe('sent');
    window.__canvas!.onFrame({ type: 'build_accepted' });
    window.__canvas!.onFrame({ type: 'phase', phase: 'Streaming', queue_len: 0 });

    // When the session lands on Idle, spelled as the server spells it.
    window.__canvas!.onFrame({ type: 'phase', phase: 'Idle', queue_len: 0 });

    // Then the pill reads done, and the region the Build carried is gone.
    expect(window.__canvas!.pillState()).toBe('done');
    expect(window.__canvas!.regionCount()).toBe(0);
  });

  it('resolves a waiting flight restored by a refresh from the Idle that answers the connect', () => {
    // Given a Build in flight, saved by a page that reloaded mid-turn.
    buildOneRegion();
    window.__canvas!.onFrame({ type: 'build_accepted' });
    window.__canvas!.onFrame({ type: 'phase', phase: 'Working', queue_len: 0 });
    const flight = JSON.parse(window.localStorage.getItem(`canvas:${SESSION}:flight`) ?? 'null');

    // When the new page restores it and the server's answer to the connect is Idle.
    (window as unknown as { WebSocket: unknown }).WebSocket = OpenSocket;
    document.getElementById('canvas-root')?.remove();
    const script = document.createElement('script');
    script.dataset.canvasSession = SESSION;
    document.head.appendChild(script);
    Object.defineProperty(document, 'currentScript', { value: script, configurable: true });
    // eslint-disable-next-line @typescript-eslint/no-implied-eval
    new Function(SCRIPT)();
    expect(window.__canvas!.pillState()).toBe('waiting');
    window.__canvas!.onFrame({ type: 'phase', phase: 'Idle', queue_len: 0 });

    // Then the flight is done and the region cleared — the refresh lost nothing.
    expect(flight.pill).toBe('waiting');
    expect(window.__canvas!.pillState()).toBe('done');
    expect(window.__canvas!.regionCount()).toBe(0);
  });
});

describe("the root's mode class", () => {
  // The root carries its mode as a class, and a widget — the Build button
  // — is `.canvas-build`. The two met once: the root's `canvas-build` took
  // the button's accent background and the whole page went purple.
  // The page opens in run mode: the app fills the page and the bar is
  // put away, so the user uses what they were shown before they point
  // at it. The pill is the one tap into build mode.
  it('opens in run mode, with the bar put away', () => {
    const root = document.getElementById('canvas-root')!;

    expect(root.classList.contains('canvas-mode-use')).toBe(true);
  });

  it('is namespaced so no widget class can ever style the root', () => {
    const root = document.getElementById('canvas-root')!;

    expect(root.classList.contains('canvas-mode-build')).toBe(false);
    expect(root.classList.contains('canvas-build')).toBe(false);
  });

  it('paints nothing, so the app shows through', () => {
    const root = document.getElementById('canvas-root')!;

    expect(getComputedStyle(root).backgroundColor).toBe('rgba(0, 0, 0, 0)');
  });

  // The form reset sat at id specificity and out-ranked every widget rule:
  // the Build button's text was the root's grey on its own accent, in
  // both themes. jsdom resolves neither var() nor light-dark(), so the
  // pin is on the rule itself: the reset must be zero-specificity.
  it('keeps the form reset at zero specificity', () => {
    const css = readFileSync(
      join(__dirname, '../../../../crates/slices/jinn-webui2/templates/canvas/canvas.css'),
      'utf8'
    );
    const reset = css.match(/^[^\n]*\b(button|textarea|input)[^\n]*\{\n\s*font: inherit;/m)?.[0] ?? '';

    expect(reset.startsWith(':where(')).toBe(true);
    expect(reset).not.toMatch(/^#canvas-root\s/);
  });
});
