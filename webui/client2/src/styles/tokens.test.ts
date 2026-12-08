// The light palette's text tokens, held to a 4.5:1 floor on every surface
// they are painted on — the WCAG contrast a reader needs of body text, and
// the number the light theme's missed tokens were found short of by eye.
//
// The values are read from `tokens.css` itself, so this file holds no second
// copy of a hex value to drift: a token changed in the stylesheet is measured
// here on the next compile, because `build.rs` runs these tests. The dark
// palette is pinned instead — it is the terminal's own, and the pin is what
// makes "dark mode is untouched" a check rather than an intention.
//
// The canvas stylesheet is checked separately, by contrast alone: it is its
// own product, so nothing asserts its colours match the web UI's.

import { existsSync, readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

/** The stylesheet this guard reads, as a path from the workspace root. */
const TOKENS_CSS = 'webui/client2/src/styles/tokens.css';
/** The canvas stylesheet, as a path from the workspace root. */
const CANVAS_CSS = 'crates/slices/jinn-canvas/resources/vendor/canvas.css';

/** The workspace root, found by walking up from the working directory until
 *  the stylesheet is there. The two callers of these tests start from
 *  different places — `just webui2-unit` from the workspace root, the
 *  crate's `build.rs` from the client directory — so neither the working
 *  directory nor the module's own URL is a fixed anchor. (Vite's `?raw`
 *  cannot stand in: under Vitest it hands back an empty string for a
 *  stylesheet, because the CSS pipeline claims the file first.) */
function findWorkspaceRoot(): string {
  let dir = process.cwd();
  for (;;) {
    if (existsSync(resolve(dir, TOKENS_CSS))) return dir;
    const parent = dirname(dir);
    if (parent === dir) throw new Error(`could not find ${TOKENS_CSS} above ${process.cwd()}`);
    dir = parent;
  }
}

const repoRoot = findWorkspaceRoot();
const read = (rel: string): string => readFileSync(resolve(repoRoot, rel), 'utf8');

const tokensCss = read(TOKENS_CSS);
const canvasCss = read(CANVAS_CSS);

/** The floor: WCAG 2.x AA contrast for normal-size text. */
const FLOOR = 4.5;

type Rgb = readonly [number, number, number];

/** A colour as three 0-255 channels and an alpha 0-1. */
interface Colour {
  rgb: Rgb;
  alpha: number;
}

/** Parses `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb(r, g, b)` and `rgba(r, g, b, a)`. */
function parseColour(text: string): Colour {
  const hex = /^#([0-9a-f]{3,8})$/i.exec(text.trim());
  if (hex !== null) {
    let digits = hex[1];
    if (digits.length === 3 || digits.length === 4) {
      digits = [...digits].map((d) => d + d).join('');
    }
    const n = parseInt(digits, 16);
    const width = digits.length / 2;
    const channel = (i: number): number => (n >>> (8 * (width - 1 - i))) & 0xff;
    const rgb: Rgb = [channel(0), channel(1), channel(2)];
    return { rgb, alpha: width === 4 ? channel(3) / 255 : 1 };
  }
  const fn = /^rgba?\(([^)]*)\)$/i.exec(text.trim());
  if (fn !== null) {
    const parts = fn[1].split(/[,\s/]+/).filter((p) => p.length > 0);
    const [r, g, b] = parts.slice(0, 3).map((p) => parseFloat(p));
    const a = parts[3] === undefined ? 1 : parseFloat(parts[3]);
    return { rgb: [r, g, b], alpha: a };
  }
  throw new Error(`not a colour: ${text}`);
}

/** A rule body's custom properties, as `name: value` pairs. The ordinary
 *  declarations a theme block carries (`color-scheme`, the font) are not
 *  tokens and are left out. */
function declarations(body: string): Map<string, string> {
  const out = new Map<string, string>();
  for (const decl of body.split(';')) {
    const i = decl.indexOf(':');
    if (i < 0) continue;
    const name = decl.slice(0, i).trim();
    if (!name.startsWith('--')) continue;
    out.set(name, decl.slice(i + 1).trim());
  }
  return out;
}

/** Strips `/* ... *​/` comments. */
function stripComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, '');
}

/** Every `selector { body }` rule whose body holds custom properties, in
 *  source order, with its selector as written (a media query is not part of
 *  the key; the caller finds the block it wants by its selector text). */
function customPropertyRules(css: string): { selector: string; props: Map<string, string> }[] {
  const rules: { selector: string; props: Map<string, string> }[] = [];
  const re = /([^{}]+)\{([^{}]*)\}/g;
  for (const m of stripComments(css).matchAll(re)) {
    const props = declarations(m[2]);
    if ([...props.keys()].some((k) => k.startsWith('--'))) {
      rules.push({ selector: m[1].trim(), props });
    }
  }
  return rules;
}

/** The rule of one theme block, by the selector that opens it: the dark
 *  block is the bare `:root`, the explicit light block is
 *  `:root[data-theme="light"]`, and the system-mode light block is the one
 *  under the `prefers-color-scheme` query. */
function themeBlock(css: string, selector: string): Map<string, string> {
  const hits = customPropertyRules(css).filter((r) => r.selector === selector);
  expect(hits, `expected one rule with the selector ${selector}`).toHaveLength(1);
  return hits[0].props;
}

const darkTokens = themeBlock(tokensCss, ':root');
const lightTokens = themeBlock(tokensCss, ':root[data-theme="light"]');
const systemLightTokens = themeBlock(tokensCss, ':root[data-theme="system"], :root:not([data-theme])');

// The WCAG 2.x relative-luminance and contrast-ratio definitions.
const channel = (c: number): number => {
  const s = c / 255;
  return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
};
const luminance = (rgb: Rgb): number =>
  0.2126 * channel(rgb[0]) + 0.7152 * channel(rgb[1]) + 0.0722 * channel(rgb[2]);
/** The contrast ratio of two opaque colours, `1` to `21`. */
const contrast = (a: Rgb, b: Rgb): number => {
  const [hi, lo] = [luminance(a), luminance(b)];
  return (Math.max(hi, lo) + 0.05) / (Math.min(hi, lo) + 0.05);
};
/** A translucent colour composited over an opaque backdrop. */
const flatten = (c: Colour, backdrop: Rgb): Rgb =>
  c.rgb.map((v, i) => v * c.alpha + backdrop[i] * (1 - c.alpha)) as unknown as Rgb;

type Palette = Map<string, string>;

/** A palette's token as an opaque colour, flattened over `over` when it
 *  carries alpha. */
function inkOf(p: Palette, token: string, over?: Rgb): Rgb {
  const raw = p.get(token);
  expect(raw, `${token} is defined`).toBeDefined();
  const c = parseColour(raw ?? '');
  return c.alpha === 1 || over === undefined ? (c.rgb as Rgb) : flatten(c, over);
}

/** A surface, named for a test title: a background token, optionally an
 *  overlay token composited over it (a tinted block on a surface). */
interface Surface {
  name: string;
  background: string;
  overlay?: string;
}

const on = (background: string, overlay?: string): Surface => ({ name: overlay === undefined ? background : `${overlay} on ${background}`, background, overlay });

/** The three surfaces a session row or a menu item is painted on. */
const rowSurfaces = [on('--bg'), on('--bg-raised'), on('--bg-hover')];
/** Every surface a control's label is painted on, the active step included. */
const controlSurfaces = [...rowSurfaces, on('--bg-active')];

/** One row of the guard's table: a text token and the surfaces it is
 *  painted on, derived from where its `var()` use sits in the stylesheets. */
interface Row {
  token: string;
  surfaces: Surface[];
}

/** Where the light theme's text tokens are painted. The kinds sit on rows
 *  and menu items (`.session-kind`, `.session-status-kind`), the faint grey
 *  on the page, the rail, and hovered rows, the dim grey also on the active
 *  step, the accent/danger/ok on filled buttons (with white ink) and on text
 *  over each surface, and the warn on its own tinted block. Nothing here is
 *  a wish: a pair is listed only where some rule paints that token on that
 *  surface. */
const lightTextSurfaces: Row[] = [
  { token: '--fg', surfaces: controlSurfaces },
  { token: '--fg-dim', surfaces: controlSurfaces },
  { token: '--fg-faint', surfaces: rowSurfaces },
  { token: '--accent', surfaces: controlSurfaces },
  { token: '--danger', surfaces: controlSurfaces },
  { token: '--ok', surfaces: controlSurfaces },
  { token: '--warn', surfaces: [...controlSurfaces, on('--bg', '--warn-bg')] },
  { token: '--subagent', surfaces: rowSurfaces },
  { token: '--bot', surfaces: rowSurfaces },
  { token: '--automated', surfaces: rowSurfaces },
];

describe('the light palette', () => {
  /** The table, run against one light block. */
  const checkFloor = (palette: Palette, block: string): void => {
    for (const { token, surfaces } of lightTextSurfaces) {
      for (const surface of surfaces) {
        it(`${block}: ${token} clears ${FLOOR}:1 on ${surface.name}`, () => {
          // Given the palette's ink and the surface it is painted on.
          const ink = inkOf(palette, token);
          const base = inkOf(palette, surface.background);
          const backdrop = surface.overlay === undefined ? base : flatten(parseColour(palette.get(surface.overlay) ?? ''), base);

          // When the two are measured.
          const ratio = contrast(ink, backdrop);

          // Then the ink clears the floor.
          expect(ratio).toBeGreaterThanOrEqual(FLOOR);
        });
      }
    }
  };
  checkFloor(lightTokens, 'light');
  checkFloor(systemLightTokens, 'system light');

  /** White ink on each filled button, in one light block. */
  const checkOnFill = (palette: Palette, block: string): void => {
    for (const fill of ['--accent', '--danger', '--ok']) {
      it(`${block}: white ink clears ${FLOOR}:1 on the ${fill} fill`, () => {
        // Given white ink and a filled button.
        // When the two are measured.
        // Then the ink clears the floor.
        expect(contrast(inkOf(palette, '--on-fill'), inkOf(palette, fill))).toBeGreaterThanOrEqual(FLOOR);
      });
    }
  };
  checkOnFill(lightTokens, 'light');
  checkOnFill(systemLightTokens, 'system light');
});

/** The dark palette's values, as the terminal ships them. */
const darkPins: Record<string, string> = {
  '--bg': '#2c2e34',
  '--bg-code': '#24262c',
  '--bg-raised': '#313339',
  '--bg-hover': '#3a3c42',
  '--bg-active': '#41434a',
  '--bg-user-entry': '#36383e',
  '--fg': '#d3d3d9',
  '--fg-dim': '#9d9da5',
  '--fg-faint': '#7f7f89',
  '--border': '#3e4149',
  '--accent': '#c9acec',
  '--danger': '#f28c9b',
  '--ok': '#aedda2',
  '--warn': '#f0d090',
  '--warn-bg': 'rgba(235, 203, 139, .10)',
  '--warn-border': 'rgba(235, 203, 139, .45)',
  '--scrim': 'rgba(0, 0, 0, .55)',
  '--on-scrim': '#ffffff',
  '--on-fill': '#24262c',
  '--mark': '#ebdca0',
  '--on-mark': '#2c2e34',
  '--subagent': '#b29ef0',
  '--bot': '#ff69b4',
  '--automated': '#ffd700',
  '--shadow': 'rgba(0, 0, 0, .5)',
};

describe('the dark palette', () => {
  it('keeps every dark colour token at the terminal\'s value', () => {
    // Given the dark block's colour tokens — every custom property but the
    //  block's one non-colour token, --radius.
    const colours = [...darkTokens.keys()].filter((k) => k !== '--radius');

    // When each token is read.
    // Then each is the pinned value, and the pin names every one of them,
    //  so a token added to the block must be pinned here too.
    for (const token of colours) {
      expect(darkTokens.get(token), token).toBe(darkPins[token]);
    }
    expect(Object.keys(darkPins).sort()).toEqual(colours.slice().sort());
  });
});

describe('the system-mode light block', () => {
  it('equals the explicit light block, token for token', () => {
    // Given both light blocks.
    // When they are compared.
    // Then they define the same tokens with the same values.
    expect([...systemLightTokens.entries()].sort()).toEqual([...lightTokens.entries()].sort());
  });
});

/** A canvas token's `light-dark()` pair from the `:root` block, and the
 *  same token's `@property` initial value — the fallback a browser without
 *  `light-dark()` support lands on, which must be the light half. */
function canvasToken(token: string): { light: string; dark: string; fallback: string } {
  const rules = customPropertyRules(canvasCss);
  const pair = rules.find((r) => r.selector === ':root' && r.props.get(token) !== undefined);
  expect(pair, `${token} is defined on :root in canvas.css`).toBeDefined();
  const m = /^light-dark\(\s*(.+?)\s*,\s*(.+?)\s*\)$/.exec(pair?.props.get(token) ?? '');
  expect(m, `${token} is a light-dark() pair`).not.toBeNull();
  const initial = new RegExp(`@property ${token}\\s*\\{[\\s\\S]*?initial-value:\\s*([^;]+);`).exec(canvasCss);
  expect(initial, `${token} is a registered property`).not.toBeNull();
  return { light: m?.[1] ?? '', dark: m?.[2] ?? '', fallback: initial?.[1].trim() ?? '' };
}

/** The canvas is its own product: its palette is not required to match the
 *  web UI's, and nothing here asserts that it does. What must hold is that
 *  every colour stays readable on the surfaces it is painted on, in both
 *  themes — so these are contrast checks over canvas.css alone. */
function canvasPair(token: string): { light: string; dark: string } {
  const pair = canvasToken(token);
  // The @property fallback is the light half, for browsers without light-dark().
  expect(parseColour(pair.fallback).rgb, `${token} fallback is its light half`).toEqual(
    parseColour(pair.light).rgb,
  );
  return { light: pair.light, dark: pair.dark };
}

/** Body/state text must clear the WCAG AA normal-text floor; the faint grey is
 *  the deliberate "least important text" role, held to the large-text floor. */
const TEXT_FLOOR = 4.5;
const FAINT_FLOOR = 3;

/** Surfaces a text token may be painted on: the page, a card, a code block. */
const CANVASES = ['--jinn-bg', '--jinn-bg-raised', '--jinn-bg-code'] as const;

/** Text tokens, with the floor each one owes. */
const CANVAS_TEXT: { token: string; floor: number }[] = [
  { token: '--jinn-fg', floor: TEXT_FLOOR },
  { token: '--jinn-fg-muted', floor: TEXT_FLOOR },
  { token: '--jinn-fg-faint', floor: FAINT_FLOOR },
  { token: '--jinn-accent', floor: TEXT_FLOOR },
  { token: '--jinn-ok', floor: TEXT_FLOOR },
  { token: '--jinn-danger', floor: TEXT_FLOOR },
  { token: '--jinn-warn', floor: TEXT_FLOOR },
];

/** Fills that carry `--jinn-on-accent` as their ink. */
const CANVAS_FILLS = ['--jinn-accent', '--jinn-ok', '--jinn-danger'] as const;

describe('the canvas stylesheet', () => {
  it('defines every token as a light-dark() pair whose fallback is the light half', () => {
    for (const { token } of [...CANVAS_TEXT, ...CANVASES.map((t) => ({ token: t, floor: 0 }))]) {
      canvasPair(token);
    }
    canvasPair('--jinn-on-accent');
  });

  for (const theme of ['light', 'dark'] as const) {

    for (const { token, floor } of CANVAS_TEXT) {
      for (const surface of CANVASES) {
        it(`${theme}: ${token} clears ${floor}:1 on ${surface}`, () => {
          const text = parseColour(canvasPair(token)[theme]).rgb as Rgb;
          const bg = parseColour(canvasPair(surface)[theme]).rgb as Rgb;
          expect(contrast(text, bg)).toBeGreaterThanOrEqual(floor);
        });
      }
    }

    for (const fill of CANVAS_FILLS) {
      it(`${theme}: ink on the ${fill} fill clears ${TEXT_FLOOR}:1`, () => {
        const ink = parseColour(canvasPair('--jinn-on-accent')[theme]).rgb as Rgb;
        const bg = parseColour(canvasPair(fill)[theme]).rgb as Rgb;
        expect(contrast(ink, bg)).toBeGreaterThanOrEqual(TEXT_FLOOR);
      });
    }
  }
});
