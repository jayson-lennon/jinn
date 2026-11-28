// @vitest-environment jsdom
//
// The markdown renderer, proven against the `!markdown` showcase document
// the sample provider streams — the same bytes the e2e tier renders, so a
// rule here and the page a user sees are checked against one input.
//
// jsdom is required, not a convenience: the sanitizer needs a real `window`,
// and without one DOMPurify is inert and every assertion below would pass
// against unsanitized markup.

import { describe, it, expect } from 'vitest';
import { renderMarkdown, safeHref } from './markdown';
import showcase from '../../../../crates/jinn-provider/src/resources/markdown_showcase.md?raw';

/** The showcase rendered into a detached document. */
function render(text: string = showcase, entryId?: string): Document {
  return new DOMParser().parseFromString(renderMarkdown(text, entryId), 'text/html');
}

/** The `href` of every link in a rendered document. */
function hrefs(doc: Document): (string | null)[] {
  return Array.from(doc.querySelectorAll('a')).map((a) => a.getAttribute('href'));
}

describe('the showcase document', () => {
  it('renders its heading and its table as real elements', () => {
    // Given the showcase.
    // When rendering.
    const doc = render();

    // Then the heading and the table are elements, with the table's cells.
    expect(doc.querySelectorAll('h2').length).toBe(1);
    expect(doc.querySelectorAll('table').length).toBe(1);
    expect(doc.querySelectorAll('table th').length).toBe(2);
    expect(doc.querySelectorAll('table td').length).toBe(2);
  });

  it('links a bare address, opening in a new tab', () => {
    // Given the showcase, carrying a bare address.
    // When rendering.
    const doc = render();

    // Then it is a link that opens in a new tab, with the safe rel.
    const a = doc.querySelector('a[href="https://example.com/plain"]');
    expect(a).not.toBeNull();
    expect(a?.getAttribute('target')).toBe('_blank');
    expect(a?.getAttribute('rel')).toContain('noopener');
  });

  it('a trailing period is not part of the link', () => {
    // Given an address that ends a sentence.
    // When rendering.
    // Then the link stops before the period.
    expect(hrefs(render())).toContain('https://example.com/dot');
  });

  it('a trailing comma is not part of the link', () => {
    // Given an address followed by a comma.
    // When rendering.
    // Then the link stops before the comma.
    expect(hrefs(render())).toContain('https://example.com/comma');
  });

  it('a closing bracket after an address is not part of the link', () => {
    // Given an address followed by a bracket.
    // When rendering.
    // Then the link stops before the bracket.
    expect(hrefs(render())).toContain('https://example.com/bracket');
  });

  it('an address wrapped in brackets is linked', () => {
    // Given an address in square brackets, which CommonMark reads as a link.
    // When rendering.
    // Then it is a link to the address.
    expect(hrefs(render())).toContain('https://example.com/wrapped');
  });

  it('an address with underscores and parentheses keeps them in the link', () => {
    // Given a Wikipedia-style address with underscores and a parenthesised part.
    // When rendering.
    // Then the whole address, underscores and parentheses included, is the link.
    expect(hrefs(render())).toContain('https://en.wikipedia.org/wiki/Foo_(bar)');
  });

  it('an address inside a code span is not a link', () => {
    // Given an address inside backticks.
    // When rendering.
    // Then no link points at it.
    expect(hrefs(render())).not.toContain('https://example.com/in-code');
    expect(render().body.textContent).toContain('https://example.com/in-code');
  });

  it('an address inside a code block is not a link', () => {
    // Given an address inside a fenced block.
    // When rendering.
    // Then no link points at it, and the block holds it as text.
    expect(hrefs(render())).not.toContain('https://example.com/in-block');
    expect(render().querySelector('pre')?.textContent).toContain('https://example.com/in-block');
  });

  it.each([
    ['a bare www', 'www.example.com'],
    ['an ftp address', 'ftp://files.example.com/x'],
    ['a protocol-relative address', '//cdn.example.com/x.js'],
    ['a mistyped scheme', 'xhttps://example.com'],
  ])('%s stays text, not a link', (_label, address) => {
    // Given the showcase, carrying the address as plain text.
    // When rendering.
    // Then no link points at it, and the text is still there to read.
    expect(hrefs(render())).not.toContain(address);
    expect(render().body.textContent).toContain(address);
  });

  it('an email address becomes a mailto link in place', () => {
    // Given a sentence carrying an email address.
    // When rendering.
    const doc = render();

    // Then the address is a mailto link, and the sentence around it is intact.
    expect(hrefs(doc)).toContain('mailto:dev@example.com');
    expect(doc.body.textContent).toContain('Mail the author at dev@example.com about it.');
  });

  it('a footnote reference and its note are real elements, linked', () => {
    // Given the showcase, carrying a footnote pair.
    // When rendering.
    const doc = render();

    // Then the reference jumps to the note in the same document.
    const ref = doc.querySelector('a[href^="#fn"]');
    expect(ref).not.toBeNull();
    expect(doc.querySelector('a[href^="#fnref"]')).not.toBeNull();
  });

  it('two entries with footnotes get distinct anchor ids', () => {
    // Given the same footnote rendered for two different entries.
    // When rendering each under its own entry id.
    const one = render('[^n]: note', 'entry-one');
    const two = render('[^n]: note', 'entry-two');

    // Then no anchor id is shared between them.
    const ids = (doc: Document): string[] =>
      Array.from(doc.querySelectorAll('[id]')).map((el) => el.id);
    const shared = ids(one).filter((id) => ids(two).includes(id));
    expect(shared).toEqual([]);
  });

  it('a task list renders real checkboxes', () => {
    // Given the showcase, carrying a task list.
    // When rendering.
    const doc = render();

    // Then each item has a checkbox, checked as the source says.
    const boxes = Array.from(
      doc.querySelectorAll<HTMLInputElement>('input[type="checkbox"]'),
    );
    expect(boxes.length).toBe(2);
    expect(boxes[0]?.checked).toBe(true);
    expect(boxes[1]?.checked).toBe(false);
  });
});

describe('model-written markup', () => {
  it('raw HTML in the source is escaped to visible text', () => {
    // Given a model writing an HTML tag in its prose.
    // When rendering.
    const doc = render('a <b>bold</b> word');

    // Then no element is created; the tags read as text.
    expect(doc.querySelector('b')).toBeNull();
    expect(doc.body.textContent).toContain('<b>bold</b>');
  });

  it('a script tag is escaped, never executed', () => {
    // Given a model writing a script tag.
    // When rendering.
    const doc = render('<script>window.pwned = true</script>');

    // Then there is no script element, and the text is visible.
    expect(doc.querySelector('script')).toBeNull();
    expect(doc.body.textContent).toContain('<script>');
  });

  it('a javascript: link is stripped to plain text', () => {
    // Given a model writing a link with a dangerous scheme.
    // When rendering.
    const doc = render('[click](javascript:alert(1))');

    // Then the anchor is removed whole, and its text stays to read.
    expect(doc.querySelector('a')).toBeNull();
    expect(doc.body.textContent).toContain('click');
  });
});

describe('ordered lists', () => {
  /** The text of every written number a document carries, in document order. */
  function numbers(doc: Document): string[] {
    return Array.from(doc.querySelectorAll('.ol-number')).map((n) => n.textContent);
  }

  it('a skipping list keeps each written number', () => {
    // Given a list whose numbers skip.
    // When rendering.
    const doc = render('1. Foo\n3. Bar\n7. Baz\n');

    // Then each item shows the number it was written with.
    expect(numbers(doc)).toEqual(['1.', '3.', '7.']);
  });

  it('a backwards list keeps its written order', () => {
    // Given a list whose numbers go backwards.
    // When rendering.
    const doc = render('1. Foo\n3. Bar\n2. Baz\n');

    // Then each item shows its written number, in the written order.
    expect(numbers(doc)).toEqual(['1.', '3.', '2.']);
  });

  it('a well-formed list shows its written numbers', () => {
    // Given a list that counts one, two, three.
    // When rendering.
    const doc = render('1. a\n2. b\n3. c\n');

    // Then it shows the same numbers it always did.
    expect(numbers(doc)).toEqual(['1.', '2.', '3.']);
  });

  it('a nested ordered list numbers its own items', () => {
    // Given an ordered item holding a nested ordered list of its own.
    // When rendering.
    const doc = render('1. Foo\n\n   2. inner\n   5. inner2\n\n3. Bar\n');

    // Then the outer items and the inner items each show their own numbers.
    // The inner `ol` is a child of the outer `li`, so `ol > li` alone would
    // match its items too: an outer number is one whose nearest `ol` is the
    // outermost list.
    const outer = doc.querySelector('ol');
    const own = (scope: Element): string[] =>
      Array.from(scope.querySelectorAll('.ol-number'))
        .filter((n) => n.closest('ol') === scope)
        .map((n) => n.textContent);
    const inner = outer?.querySelector('ol');
    expect(own(outer!)).toEqual(['1.', '3.']);
    expect(own(inner!)).toEqual(['2.', '5.']);
  });

  it('a list starting past one shows its written start', () => {
    // Given a single-item list that starts at three.
    // When rendering.
    const doc = render('3. Bar\n');

    // Then the item shows its written start, on the list's own start.
    expect(numbers(doc)).toEqual(['3.']);
    expect(doc.querySelector('ol')?.getAttribute('start')).toBe('3');
  });

  it('a bullet list shows no numbers', () => {
    // Given a bullet list.
    // When rendering.
    const doc = render('- a\n- b\n');

    // Then no item carries a written number.
    expect(numbers(doc)).toEqual([]);
  });

  it('a task list shows no numbers', () => {
    // Given a task list.
    // When rendering.
    const doc = render('- [ ] a\n- [x] b\n');

    // Then its checkboxes are intact and no item carries a written number.
    expect(doc.querySelectorAll('input[type="checkbox"]')).toHaveLength(2);
    expect(numbers(doc)).toEqual([]);
  });

  it('a bullet item after a nested ordered list shows no number', () => {
    // Given a bullet list whose first item holds a nested ordered list.
    // When rendering.
    const doc = render('- a\n  1. x\n  4. y\n- b\n');

    // Then only the nested items are numbered; the following bullet is not.
    expect(numbers(doc)).toEqual(['1.', '4.']);
    expect(doc.querySelectorAll('ul > li')[1]?.querySelector('.ol-number')).toBeNull();
  });

  it('a loose ordered list keeps each written number', () => {
    // Given a list with a blank line between its items.
    // When rendering.
    const doc = render('1. Foo\n\n3. Bar\n');

    // Then each item shows its written number, ahead of its paragraph.
    expect(numbers(doc)).toEqual(['1.', '3.']);
  });
});

describe('safeHref', () => {
  it.each([
    ['javascript:', 'javascript:alert(1)'],
    ['data:', 'data:text/html,<b>x</b>'],
    ['empty', ''],
    ['blank', '   '],
    ['null', null],
  ])('%s yields no href', (_label, href) => {
    // Given a dangerous or empty href.
    // When making it safe.
    const safe = safeHref(href);

    // Then there is no href to use.
    expect(safe).toBeNull();
  });

  it.each([
    ['https', 'https://example.com/a'],
    ['http', 'http://example.com/a'],
    ['relative', '/local/path'],
    ['fragment', '#section'],
    ['mailto', 'mailto:dev@example.com'],
  ])('%s is kept', (_label, href) => {
    // Given a safe href.
    // When making it safe.
    const safe = safeHref(href);

    // Then it is kept as given.
    expect(safe).toBe(href);
  });
});
