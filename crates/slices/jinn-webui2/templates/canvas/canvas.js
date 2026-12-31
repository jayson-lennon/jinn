/* The canvas layer — injected into every canvas page before </head>.
 *
 * The page it runs in is the user's app, untouched. This script builds
 * one fixed root (#canvas-root) above it and does everything there, so a
 * hot-reload of the app's DOM never removes the layer and the element
 * picker can skip the layer's own nodes by ancestry.
 *
 * Modes: **build** overlays a transparent surface the user draws on;
 * **use** hides every affordance. The user toggles; the agent never does.
 *
 * The socket is /canvas/<session>/ws — this canvas's own, carrying only a
 * reload, the owning session's phase, and the answer to a Build. Nothing
 * from any other session can arrive on it.
 *
 * The Build block's shape is fixed and shared with the terminal and web
 * UI formatters: <canvas-build regions="N" elements="M"> with one <region
 * index bbox> per drawn region and one <element index> per picked element,
 * values escaped so the block closes where it says. Text only. */
(function () {
  'use strict';

  var OPEN = '<canvas-build';
  var CLOSE = '</canvas-build>';

  // ---------------------------------------------------------------- state

  var session = (document.currentScript && document.currentScript.dataset.canvasSession) || '';

  /**
   * The toolbar's icons, as one inline sprite. Lucide (ISC) paths on its
   * 24-grid — 2px stroke, round caps, `currentColor` — so they inherit
   * the bar's colour and the theme. `region` and `pick` are drawn in the
   * same grammar; Lucide has no dashed-box-to-draw or pointer-with-ring.
   * A `<use>` in the bar references a symbol by id; nothing is fetched.
   */
  var ICONS = {
    region:
      '<rect x="4" y="4" width="16" height="16" rx="2" stroke-dasharray="4 3"/>',
    pick: '<path d="M4.5 20.5 3 3l17.5 1.5-7 4.5z"/><circle cx="17.5" cy="17.5" r="3"/>',
    send: '<path d="M10.03 15.76a3 3 0 0 0-1.8-1.8l-5.71-2.08a1 1 0 0 1 .1-1.8l17-7a1 1 0 0 1 1.3 1.3l-7 17a1 1 0 0 1-1.86-.04z"/><path d="M20.7 3.3 9.34 14.66"/>',
    eraser:
      '<path d="M21 21H8a2 2 0 0 1-1.42-.587l-3.994-3.999a2 2 0 0 1 0-2.828l10-10a2 2 0 0 1 2.829 0l5.999 6a2 2 0 0 1 0 2.828L12.834 21"/><path d="m5.082 11.09 8.828 8.828"/>',
    pencil:
      '<path d="M13 21h8"/><path d="m15 5 4 4"/><path d="M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497z"/>',
    collapse: '<path d="m6 17 5-5-5-5"/><path d="m13 17 5-5-5-5"/>',
    check: '<path d="M20 6 9 17l-5-5"/>',
    x: '<path d="M18 6 6 18"/><path d="m6 6 12 12"/>',
  };

  /** One icon, as markup: a `<svg>` referencing the sprite. */
  function icon(name, cls) {
    return (
      '<svg class="canvas-ic' +
      (cls ? ' ' + cls : '') +
      '" aria-hidden="true"><use href="#canvas-i-' +
      name +
      '"/></svg>'
    );
  }

  /** The sprite document, mounted once under the layer's root. */
  function mountIcons() {
    var svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('class', 'canvas-icons');
    svg.setAttribute('aria-hidden', 'true');
    var defs = '<defs>';
    Object.keys(ICONS).forEach(function (name) {
      defs +=
        '<symbol id="canvas-i-' +
        name +
        '" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">' +
        ICONS[name] +
        '</symbol>';
    });
    svg.innerHTML = defs + '</defs>';
    return svg;
  }
  var storeKey = 'canvas:' + session;

  /** @type {{ regions: Region[], elements: Picked[] }} */
  var state = load() || { regions: [], elements: [] };

  /**
   * 'idle' | 'sent' | 'waiting' | 'done' | 'failed' | 'canceled'. An
   * in-flight Build ('sent'/'waiting') is persisted with the regions, so
   * a hot-reload mid-Build — which is every Build — does not forget that
   * one is running; otherwise the pill would reset and never reach done.
   */
  var pill = 'idle';
  var sawCancelling = false;
  var sawWorking = false;
  (function restoreFlight() {
    try {
      var flight = JSON.parse(window.localStorage.getItem(storeKey + ':flight') || 'null');
      if (flight && (flight.pill === 'sent' || flight.pill === 'waiting')) {
        pill = flight.pill;
        sawWorking = !!flight.sawWorking;
        sawCancelling = !!flight.sawCancelling;
      }
    } catch (_e) {
      /* no flight. */
    }
  })();

  function saveFlight() {
    try {
      if (pill === 'sent' || pill === 'waiting') {
        window.localStorage.setItem(
          storeKey + ':flight',
          JSON.stringify({ pill: pill, sawWorking: sawWorking, sawCancelling: sawCancelling })
        );
      } else {
        window.localStorage.removeItem(storeKey + ':flight');
      }
    } catch (_e) {
      /* storage unavailable. */
    }
  }
  // The page opens in run mode: the app fills the page and the user
  // uses it first. The pill is the one tap into build mode, where the
  // bar comes up and pointing begins — a canvas that opens with a
  // toolbar over the app reads as "edit this" before the user has even
  // seen it.
  var mode = 'use'; // 'build' | 'use' — use is the bar put away (the app fills the page)
  var tool = 'rect'; // 'rect' | 'pick'

  /**
   * A drawn region. bbox is in **page** CSS pixels — from the top-left
   * of the document, not the viewport — so it scrolls with the content
   * it was drawn over, survives a reload wherever the page was scrolled
   * to, and is the position the Build block reports. The viewport form
   * is derived where it is painted ([`pageToViewport`]).
   * @typedef {{ id: string, bbox: {x:number,y:number,w:number,h:number}, note: string }} Region
   */
  /**
   * A picked element, re-findable by markup after a hot-reload, with the
   * note the user left on it (empty until they type one).
   * @typedef {{ id: string, outerHTML: string, note: string }} Picked
   */

  var root, toolbar, surface, noteBox, noteArea, buildBtn, clearBtn, tallyEl, pillAway, veil;
  var pillError = ''; // the sentence a refused Build carries, shown on the button
  var openNoteFor = null; // { kind: 'region' | 'element', id } whose note box is open
  var socket = null;
  var reconnectDelay = 500;

  // ------------------------------------------------------------- bootstrap

  /**
   * The bar follows the page's theme. The canvas convention is a
   * `data-jinn-theme` attribute on <html> — light, dark, or system —
   * and `canvas.css` translates it into `color-scheme` on :root, which
   * is what every `light-dark()` pair resolves against. The bar does
   * not re-derive that: it copies the document's *computed* scheme, so
   * it lands exactly where the app's own colours did, whatever the
   * attribute says and whether or not the page carries canvas.css.
   * A page that declares nothing at all follows the OS, as canvas.css
   * would have it.
   *
   * Re-run when the attribute changes, so a page's own theme toggle
   * repaints the bar with it.
   */
  function followTheme() {
    var declared = getComputedStyle(document.documentElement).colorScheme;
    root.style.colorScheme = declared && declared !== 'normal' ? declared : 'light dark';
  }

  function boot() {
    if (!session) return;
    build();
    followTheme();
    new MutationObserver(followTheme).observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-jinn-theme'],
    });
    fitViewport();
    render();
    connect();
  }

  /**
   * Keeps the root's size on the visual viewport. A fixed element with
   * `inset: 0` tracks the *layout* viewport, which an app wider than the
   * screen pushes past the right edge on a phone — and the toolbar with
   * it. The visual viewport is what the user can actually see.
   */
  function fitViewport() {
    var vv = window.visualViewport;
    var w = vv ? vv.width : window.innerWidth;
    document.documentElement.style.setProperty('--canvas-vw', w + 'px');
  }
  window.addEventListener('resize', fitViewport);
  window.addEventListener('orientationchange', fitViewport);
  if (window.visualViewport) window.visualViewport.addEventListener('resize', fitViewport);
  // The overlays are in viewport coordinates and the content is not:
  // every scroll repositions them onto what they were drawn over. The
  // listener is passive — the layer never cancels a scroll.
  window.addEventListener('scroll', function () {
    if (root) renderOverlays();
  }, { passive: true });

  /** The viewport's origin in page pixels: what a page coordinate
   * subtracts to land where the user sees it right now. */
  function scrollOffset() {
    return { x: window.pageXOffset || 0, y: window.pageYOffset || 0 };
  }

  /** A page-coordinate bbox, in the viewport's coordinates as the page
   * stands scrolled right now. */
  function pageToViewport(bbox) {
    var o = scrollOffset();
    return { x: bbox.x - o.x, y: bbox.y - o.y, w: bbox.w, h: bbox.h };
  }

  /** A viewport-coordinate bbox, in page coordinates. */
  function viewportToPage(bbox) {
    var o = scrollOffset();
    return { x: bbox.x + o.x, y: bbox.y + o.y, w: bbox.w, h: bbox.h };
  }

  function build() {
    root = document.createElement('div');
    root.id = 'canvas-root';
    root.className = 'canvas-mode-' + mode;

    surface = document.createElement('div');
    surface.id = 'canvas-surface';
    surface.className = tool === 'pick' ? 'canvas-picking' : '';
    root.appendChild(surface);

    toolbar = document.createElement('div');
    toolbar.id = 'canvas-toolbar';

    // Tools: one segmented control, icon only. The word lives in the
    // tooltip and the accessible name.
    var seg = document.createElement('div');
    seg.className = 'canvas-seg';
    seg.setAttribute('role', 'group');
    seg.setAttribute('aria-label', 'Tool');
    var rectBtn = document.createElement('button');
    rectBtn.type = 'button';
    rectBtn.className = 'canvas-tool canvas-tool-rect';
    rectBtn.innerHTML = icon('region');
    rectBtn.setAttribute('aria-label', 'Region tool');
    rectBtn.title = 'Region: drag a box (R)';
    rectBtn.addEventListener('click', function () {
      setTool('rect');
    });
    seg.appendChild(rectBtn);
    var pickBtn = document.createElement('button');
    pickBtn.type = 'button';
    pickBtn.className = 'canvas-tool canvas-tool-pick';
    pickBtn.innerHTML = icon('pick');
    pickBtn.setAttribute('aria-label', 'Element tool');
    pickBtn.title = 'Element: click to pick (E)';
    pickBtn.addEventListener('click', function () {
      setTool('pick');
    });
    seg.appendChild(pickBtn);
    toolbar.appendChild(seg);

    toolbar.appendChild(sep());

    // The tally: what's selected, each count beside its tool's icon. A
    // dim dash when nothing is. Read-only; never a sentence.
    tallyEl = document.createElement('div');
    tallyEl.className = 'canvas-tally';
    tallyEl.id = 'canvas-tally';
    toolbar.appendChild(tallyEl);

    // clear: destructive and rare, so it sits dim beside the tally, only
    // while there is a selection — never next to the verb.
    clearBtn = document.createElement('button');
    clearBtn.type = 'button';
    clearBtn.className = 'canvas-clear';
    clearBtn.innerHTML = icon('eraser') + '<span>clear</span>';
    clearBtn.setAttribute('aria-label', 'Clear every region and element');
    clearBtn.title = 'Remove every region and element';
    clearBtn.addEventListener('click', function () {
      state = { regions: [], elements: [] };
      save();
      render();
    });
    toolbar.appendChild(clearBtn);

    // Build: the one primary button. Its label carries the count — you
    // press what you've selected — and it is also where the Build's
    // status lives, so the eye never leaves the verb to read a pill.
    buildBtn = document.createElement('button');
    buildBtn.type = 'button';
    buildBtn.className = 'canvas-build';
    buildBtn.title = 'Send every region and element to the agent as one message (Enter)';
    buildBtn.addEventListener('click', doBuild);
    toolbar.appendChild(buildBtn);

    toolbar.appendChild(sep());

    // Collapsing the bar is "use mode": the app fills the page and a
    // pill — pencil plus count — stays where the bar was, so the work is
    // visibly still there and one tap brings the bar back.
    var collapseBtn = document.createElement('button');
    collapseBtn.type = 'button';
    collapseBtn.className = 'canvas-collapse';
    collapseBtn.innerHTML = icon('collapse');
    collapseBtn.setAttribute('aria-label', 'Put the bar away and use the app');
    collapseBtn.title = 'Put the bar away and use the app (Esc)';
    collapseBtn.addEventListener('click', function () {
      setMode('use');
    });
    toolbar.appendChild(collapseBtn);
    root.appendChild(toolbar);

    pillAway = document.createElement('button');
    pillAway.type = 'button';
    pillAway.className = 'canvas-away';
    pillAway.id = 'canvas-away';
    pillAway.addEventListener('click', function () {
      setMode('build');
    });
    root.appendChild(pillAway);

    root.appendChild(mountIcons());
    root.appendChild(toolbar);

    // The veil: a light tint and a spinner over the whole page while a
    // Build is in flight, so the user does not keep using an app that is
    // being rewritten under them. It never takes the pointer — the app
    // stays clickable if the user insists — and the toolbar stays above it.
    veil = document.createElement('div');
    veil.id = 'canvas-veil';
    var spinner = document.createElement('div');
    spinner.className = 'canvas-spinner';
    veil.appendChild(spinner);
    var veilText = document.createElement('div');
    veilText.className = 'canvas-veil-text';
    veilText.textContent = 'building…';
    veil.appendChild(veilText);
    root.appendChild(veil);

    noteBox = document.createElement('div');
    noteBox.id = 'canvas-note';
    noteArea = document.createElement('textarea');
    noteArea.placeholder = 'What should change here?';
    // Ctrl+Enter (Cmd+Enter on a Mac) saves the note and closes the box:
    // the same path as the Close button, which keeps the text. A plain
    // Enter stays a newline in the note.
    noteArea.addEventListener('keydown', function (ev) {
      if (ev.key === 'Enter' && (ev.ctrlKey || ev.metaKey)) {
        ev.preventDefault();
        closeNote();
      }
    });
    noteBox.appendChild(noteArea);
    var row = document.createElement('div');
    row.className = 'canvas-note-row';
    var closeBtn = document.createElement('button');
    closeBtn.className = 'canvas-btn';
    closeBtn.type = 'button';
    closeBtn.textContent = 'Close';
    closeBtn.title = 'Save the note and close (Ctrl+Enter)';
    closeBtn.addEventListener('click', closeNote);
    row.appendChild(closeBtn);
    noteBox.appendChild(row);
    root.appendChild(noteBox);

    document.documentElement.appendChild(root);

    // Pointer events cover mouse, touch, and pen with one set of
    // handlers, so the region tool draws on a phone as on a desktop.
    root.addEventListener(
      'pointerdown',
      function (ev) {
        pressBeganOnSurface = ev.target === surface;
      },
      true
    );
    surface.addEventListener('pointerdown', function (ev) {
      onSurfaceDown(ev);
    });
    surface.addEventListener('pointermove', onSurfaceMove);
    surface.addEventListener('pointerup', onSurfaceUp);
    surface.addEventListener('pointercancel', onSurfaceCancel);
    surface.addEventListener('click', function (ev) {
      // A tap already handled on pointerup is not handled twice: some
      // browsers synthesize a click after a touch pointerup, some do
      // not, and a toggle that fires twice cancels itself.
      if (tapHandledAt && Date.now() - tapHandledAt < 500) return;
      // A click whose press began on a canvas node — a tag removed by its
      // own tap, a region — is retargeted here once that node is gone.
      // It is not a pick.
      if (!pressBeganOnSurface) return;
      if (isConsumedTapClick(ev)) return;
      onSurfaceClick(ev);
    });
    // A tap inside the surface may synthesize no click (touch-action:
    // none), so touch and pen are read on pointerup as well.
    surface.addEventListener('pointerup', function (ev) {
      if (ev.pointerType === 'mouse') return;
      // Only a tap that began on the surface itself is the surface's to
      // act on: one that began on a region or a tag belongs to that
      // node's own handler. The stamp is written only when the surface
      // does act, so an ignored pointerup never swallows the next click.
      if (ev.target !== surface || !pressBeganOnSurface) return;
      if (isConsumedTapClick(ev)) return;
      tapHandledAt = Date.now();
      if (tool === 'pick') onSurfaceClick(ev);
      else if (mode === 'build' && tool === 'rect' && !drag) {
        // A tap in rect mode drew nothing; forward it to the app beneath.
        forwardClick(ev.clientX, ev.clientY);
      }
    });
    document.addEventListener('keydown', onKey);
  }

  // ----------------------------------------------------------- persistence

  function load() {
    try {
      var raw = window.localStorage.getItem(storeKey);
      return raw ? JSON.parse(raw) : null;
    } catch (_e) {
      return null;
    }
  }

  function save() {
    try {
      window.localStorage.setItem(storeKey, JSON.stringify(state));
    } catch (_e) {
      /* storage full or disabled: the layer still works for this page. */
    }
  }

  function clearStore() {
    try {
      window.localStorage.removeItem(storeKey);
    } catch (_e) {
      /* nothing to do. */
    }
  }

  // ---------------------------------------------------------------- render

  function uid() {
    return Math.random().toString(36).slice(2, 10);
  }

  function render() {
    closeOrphanedNote();
    root.className = 'canvas-mode-' + mode;
    surface.className = tool === 'pick' ? 'canvas-picking' : '';
    Array.prototype.forEach.call(
      toolbar.querySelectorAll('.canvas-tool-rect, .canvas-tool-pick'),
      function (b) {
        var on = b.classList.contains('canvas-tool-' + tool);
        b.classList.toggle('canvas-on', on);
        b.setAttribute('aria-pressed', on ? 'true' : 'false');
      }
    );
    renderTally();
    renderBuild();
    renderOverlays();
  }

  /**
   * Paints what sits over the page at a position: the regions, and the
   * picked elements' outlines and labels. All of it is in viewport
   * coordinates — the root is fixed — so the pass runs on every scroll:
   * the regions are stored in page coordinates and move with the
   * content they were drawn over, and the labels are re-measured from
   * the elements they name. A scroll does not re-run `render()`: tool
   * state and the bar did not change.
   */
  function renderOverlays() {
    Array.prototype.slice.call(surface.querySelectorAll('.canvas-region')).forEach(function (n) {
      surface.removeChild(n);
    });

    state.regions.forEach(function (region, i) {
      var el = document.createElement('div');
      el.className = 'canvas-region' + (region.note ? ' has-note' : '');
      el.dataset.id = region.id;
      var at = pageToViewport(region.bbox);
      el.style.left = at.x + 'px';
      el.style.top = at.y + 'px';
      el.style.width = at.w + 'px';
      el.style.height = at.h + 'px';
      // The outline itself is a click target in its own right (CSS sets
      // pointer-events on it): a click opens the note, an ✕ removes the
      // region. Mouse arrives as click; touch as pointerup, and maybe a
      // synthesized click after it, which the timestamp swallows.
      var tappedAt = 0;
      function onRegionTap(ev) {
        ev.preventDefault();
        ev.stopPropagation();
        // The region's own click opens its note — in the region tool. In
        // the pick tool a click over a region is a pick of what lies
        // beneath it, so let the surface do it.
        if (tool === 'pick') {
          onSurfaceClick(ev);
          return;
        }
        openNote({ kind: 'region', id: region.id });
      }
      el.addEventListener('pointerdown', function (ev) {
        ev.stopPropagation();
      });
      el.addEventListener('click', function (ev) {
        if (Date.now() - tappedAt < 500) return;
        onRegionTap(ev);
      });
      el.addEventListener('pointerup', function (ev) {
        if (ev.pointerType === 'mouse') return;
        tappedAt = Date.now();
        onRegionTap(ev);
      });
      el.appendChild(closeTag('R' + (i + 1), function (ev) {
        ev.preventDefault();
        ev.stopPropagation();
        state.regions = state.regions.filter(function (r) {
          return r.id !== region.id;
        });
        save();
        render();
      }));
      surface.appendChild(el);
    });

    renderPicked();
  }

  /**
   * The ✕ tag every selected thing carries: a small label reading
   * `name ✕`, whose click removes that thing. Shared by regions and
   * elements so both read as the same kind of selection.
   */
  function closeTag(name, onRemove) {
    var tag = document.createElement('div');
    tag.className = 'canvas-tag';
    tag.textContent = name + ' ✕';
    tag.title = 'Remove';
    var tappedAt = 0;
    // The whole gesture is the tag's: nothing may bubble past it. On
    // touch, removing the node mid-gesture makes the browser retarget the
    // synthesized click to whatever is under the finger — the surface —
    // and the surface would pick that (the removed element's parent).
    // Stop propagation on every phase, and the surface also refuses any
    // click whose press began on a canvas node that was not the surface.
    ['pointerdown', 'pointerup', 'click'].forEach(function (type) {
      tag.addEventListener(type, function (ev) {
        ev.stopPropagation();
        // The press is recorded where it began, whatever later phases
        // are retargeted to.
        consumedTap = { at: Date.now(), x: ev.clientX, y: ev.clientY };
        if (type === 'pointerdown') return;
        if (type === 'click' && Date.now() - tappedAt < 500) return;
        tappedAt = Date.now();
        onRemove(ev);
      });
    });
    return tag;
  }

  /** Whether a click at this point is the retargeted tail of a tap a
   * canvas tag just consumed. The window is short and the point tight:
   * a genuine new tap is a new press, which rewrites `consumedTap`. */
  function isConsumedTapClick(ev) {
    if (!consumedTap) return false;
    if (Date.now() - consumedTap.at > 700) return false;
    var dx = ev.clientX - consumedTap.x;
    var dy = ev.clientY - consumedTap.y;
    return dx * dx + dy * dy <= 24 * 24;
  }

  function renderPicked() {
    Array.prototype
      .slice.call(
        document.querySelectorAll('.canvas-picked, .canvas-picked-label, .canvas-picked-has-note')
      )
      .forEach(function (n) {
        if (n.classList.contains('canvas-picked-label')) {
          if (n.parentNode) n.parentNode.removeChild(n);
          return;
        }
        n.classList.remove('canvas-picked', 'canvas-picked-has-note');
      });
    // Use mode shows the app alone: the picks stay in the state and come
    // back on the next build-mode render, but nothing is drawn now.
    if (mode === 'use') return;
    state.elements.forEach(function (picked, i) {
      var el = findByMarkup(picked.outerHTML);
      if (!el) return;
      el.classList.add('canvas-picked');
      if (picked.note) el.classList.add('canvas-picked-has-note');
      var r = el.getBoundingClientRect();
      var label = closeTag('E' + (i + 1) + (picked.note ? ' ✓' : ''), function () {
        state.elements = state.elements.filter(function (p) {
          return p.id !== picked.id;
        });
        save();
        render();
      });
      label.classList.add('canvas-picked-label');
      label.style.left = r.left + 'px';
      label.style.top = clearOfBar(r.top, r.top + 22) + 'px';
      root.appendChild(label);
    });
  }

  /**
   * A label's top, moved out of the toolbar's band when it would land
   * in it — below a bar at the top of the page, above one docked at the
   * bottom. The bar floats over the page and a label in its band covers
   * the very controls it sits beside. Only the band is cleared: the old
   * rule pushed every label below the bar's bottom, which on a phone
   * docked at the bottom was the whole page's worth of labels shoved
   * under it.
   */
  function clearOfBar(top, bottom) {
    if (mode !== 'build' || !toolbar) return top;
    var tb = toolbar.getBoundingClientRect();
    var overlaps = top < tb.bottom + 14 && bottom > tb.top - 14;
    if (!overlaps) return top;
    // Nearer the top edge of the band: go above it. Otherwise below.
    return tb.top + tb.bottom > top + bottom ? tb.top - 22 - 14 : tb.bottom + 14;
  }

  /** A separator rule in the bar. */
  function sep() {
    var d = document.createElement('div');
    d.className = 'canvas-sep';
    return d;
  }

  /**
   * The tally reads what is selected: each count beside its tool's
   * icon, a dim dash when nothing is. It is a figure, not a sentence —
   * the bar has one verb and this is not it.
   */
  function renderTally() {
    var r = state.regions.length;
    var e = state.elements.length;
    var html = '';
    if (r) html += '<span class="canvas-n">' + r + '</span>' + icon('region', 'canvas-g');
    if (r && e) html += '<span class="canvas-dot">·</span>';
    if (e) html += '<span class="canvas-n">' + e + '</span>' + icon('pick', 'canvas-g');
    tallyEl.innerHTML = html || '<span class="canvas-none">0</span>';
    tallyEl.title = r || e
      ? r + ' region' + (r === 1 ? '' : 's') + ', ' + e + ' element' + (e === 1 ? '' : 's')
      : 'Nothing selected yet';
    clearBtn.style.display = r || e ? '' : 'none';
    var total = r + e;
    pillAway.innerHTML = icon('pencil') + '<span class="canvas-n">' + total + '</span>';
    pillAway.title = total ? 'Show the canvas bar, ' + total + ' selected' : 'Show the canvas bar';
  }

  /**
   * The Build button's face. At rest it is the verb with its count —
   * disabled when there is nothing to send. In flight it is the status:
   * sending, then building, with a spinner; then done or failed for a
   * moment before it returns to the verb. The pill as a separate widget
   * is gone: the state is read where the eye already is.
   */
  function renderBuild() {
    var r = state.regions.length;
    var e = state.elements.length;
    var total = r + e;
    var inflight = pill === 'sent' || pill === 'waiting';
    var connected = socket && socket.readyState === 1;
    buildBtn.className = 'canvas-build';
    if (inflight) {
      buildBtn.classList.add('canvas-busy');
      buildBtn.disabled = true;
      var text = pill === 'sent' ? 'sending…' : connected ? 'building…' : 'reconnecting…';
      buildBtn.innerHTML = '<span class="canvas-spin"></span>' + text;
      buildBtn.title = 'The Build is with the session; it finishes when the session goes idle';
    } else if (pill === 'done') {
      buildBtn.classList.add('canvas-done');
      buildBtn.disabled = true;
      buildBtn.innerHTML = icon('check') + 'done';
      buildBtn.title = 'The agent finished. The selections were sent and cleared.';
    } else if (pill === 'canceled') {
      buildBtn.classList.add('canvas-fail');
      buildBtn.disabled = total === 0;
      buildBtn.innerHTML = icon('x') + 'canceled';
      buildBtn.title = 'The turn was canceled. Your regions are still here; Build again when ready.';
    } else if (pill === 'failed') {
      buildBtn.classList.add('canvas-fail');
      buildBtn.disabled = total === 0;
      buildBtn.innerHTML = icon('x') + 'failed';
      buildBtn.title = pillError || 'The Build did not reach the session. Build again when ready.';
    } else {
      buildBtn.disabled = total === 0;
      buildBtn.innerHTML = icon('send') + 'Build' + (total ? '<span class="canvas-n">' + total + '</span>' : '');
      buildBtn.title = total
        ? 'Send ' + total + ' selection' + (total === 1 ? '' : 's') + ' to the agent as one message (Enter)'
        : 'Draw a region or pick an element first';
    }
    root.classList.toggle('canvas-busy', inflight);
  }

  function setMode(next) {
    mode = next;
    closeNote();
    render();
  }

  /** Choosing a tool is choosing to point, so it brings the bar up:
   * the `R` and `E` keys already do, and a tap on a tool button is the
   * same intent. */
  function setTool(next) {
    tool = next;
    mode = 'build';
    render();
  }

  // ------------------------------------------------------------- the tools

  var drag = null; // { x0, y0, el }
  var tapHandledAt = 0; // when a touch pointerup last acted, to swallow its click
  // The last tap a canvas tag consumed: when, and where. A tag that removes
  // itself mid-gesture — a pick's ✕, a region's ✕ — leaves the browser to
  // retarget the synthesized click to whatever is under the finger. Some
  // browsers deliver that click with the surface as the target of every
  // phase, which defeats press bookkeeping; so the surface also refuses
  // any click that lands where a tag was just tapped, for a moment.
  var consumedTap = null; // { at, x, y }
  // Whether the current press began on the surface itself. Written at
  // the root, in the capture phase, before any canvas node can stop
  // propagation — so a press that begins on a tag or a region records
  // `false` every time, never a leftover from the press before it. On
  // touch, removing a node mid-gesture makes the browser retarget the
  // synthesized click to what is under the finger; this is what keeps
  // that click from picking the element beneath a removed tag.
  var pressBeganOnSurface = false;

  function onSurfaceDown(ev) {
    if (mode !== 'build' || tool !== 'rect' || ev.button !== 0) return;
    // A click on a region's note button is the button's, not a new drag.
    if (ev.target !== surface) return;
    closeNote();
    surface.classList.add('canvas-dragging');
    try {
      surface.setPointerCapture(ev.pointerId);
    } catch (_e) {
      /* not captureable. */
    }
    var el = document.createElement('div');
    el.className = 'canvas-region canvas-fresh';
    el.style.left = ev.clientX + 'px';
    el.style.top = ev.clientY + 'px';
    el.style.width = '0px';
    el.style.height = '0px';
    surface.appendChild(el);
    drag = { x0: ev.clientX, y0: ev.clientY, el: el };
    ev.preventDefault();
  }

  function onSurfaceMove(ev) {
    if (!drag) return;
    var x = Math.min(drag.x0, ev.clientX);
    var y = Math.min(drag.y0, ev.clientY);
    drag.el.style.left = x + 'px';
    drag.el.style.top = y + 'px';
    drag.el.style.width = Math.abs(ev.clientX - drag.x0) + 'px';
    drag.el.style.height = Math.abs(ev.clientY - drag.y0) + 'px';
    // Show what the region will contain as it is drawn, so the user
    // sees the selection before they release, not only at Build.
    highlightWithin({ x: x, y: y, w: Math.abs(ev.clientX - drag.x0), h: Math.abs(ev.clientY - drag.y0) });
  }

  /**
   * Outlines every app element inside `bbox`, replacing the previous
   * drag's outlines. A separate class from a picked element's: these are
   * a preview of what a region holds, not picks in their own right.
   */
  function highlightWithin(bbox) {
    clearPreview();
    if (bbox.w < 6 || bbox.h < 6) return;
    elementsInRect(bbox).forEach(function (markup) {
      var el = findByMarkup(markup);
      if (el) el.classList.add('canvas-preview');
    });
  }

  function clearPreview() {
    Array.prototype.slice.call(document.querySelectorAll('.canvas-preview')).forEach(function (n) {
      n.classList.remove('canvas-preview');
    });
  }

  function onSurfaceUp(ev) {
    if (!drag) return;
    var x = Math.min(drag.x0, ev.clientX);
    var y = Math.min(drag.y0, ev.clientY);
    var w = Math.abs(ev.clientX - drag.x0);
    var h = Math.abs(ev.clientY - drag.y0);
    surface.classList.remove('canvas-dragging');
    if (drag.el.parentNode) surface.removeChild(drag.el);
    clearPreview();
    var wasClick = w < 6 && h < 6;
    var at = { x: ev.clientX, y: ev.clientY };
    drag = null;
    if (wasClick) {
      // A click, not a drag: the user meant the app beneath. Build mode
      // keeps the app live, so the click is forwarded to it.
      forwardClick(at.x, at.y);
      return;
    }
    // Stored where the content is, not where it was seen: in page
    // coordinates, so the box stays on what it was drawn over as the
    // page scrolls.
    state.regions.push({
      id: uid(),
      bbox: viewportToPage({ x: x, y: y, w: w, h: h }),
      note: ''
    });
    save();
    render();
  }

  /** Lets a click that drew no region reach the app element beneath. */
  function forwardClick(x, y) {
    var el = elementAt(x, y);
    if (!el) return;
    var target = el;
    // The innermost text node's parent is the thing the user clicked.
    ['mousedown', 'mouseup', 'click'].forEach(function (type) {
      target.dispatchEvent(
        new MouseEvent(type, {
          bubbles: true,
          cancelable: true,
          view: window,
          clientX: x,
          clientY: y,
          button: 0
        })
      );
    });
  }

  /**
   * An element's markup with the canvas's own marks stripped, so a pick's
   * identity never changes because the layer outlined it. Every
   * outerHTML the state holds and the Build sends is this clean form.
   */
  /**
   * An element's markup with every trace of the canvas layer removed:
   * the outline classes, and the labels. This is a pick's identity —
   * what the stored pick is matched against on the next click and after
   * a reload — so it must read exactly as the element did before the
   * layer touched it.
   *
   * `classList.remove` on an element that had no class attribute leaves
   * `class=""` behind, which is a different string from no attribute at
   * all. A second click on a picked class-less element then failed to
   * match its own pick and added a second one. The emptied attribute is
   * removed too.
   */
  function cleanMarkup(el) {
    var clone = el.cloneNode(true);
    var canvasClasses = ['canvas-picked', 'canvas-picked-has-note', 'canvas-preview'];
    Array.prototype.forEach.call(clone.querySelectorAll('.canvas-picked, .canvas-picked-label'), function (n) {
      if (n.classList.contains('canvas-picked-label')) {
        if (n.parentNode) n.parentNode.removeChild(n);
        return;
      }
      n.classList.remove.apply(n.classList, canvasClasses);
      if (!n.getAttribute('class')) n.removeAttribute('class');
    });
    clone.classList.remove.apply(clone.classList, canvasClasses);
    if (!clone.getAttribute('class')) clone.removeAttribute('class');
    return clone.outerHTML;
  }

  function onSurfaceCancel() {
    if (!drag) return;
    surface.classList.remove('canvas-dragging');
    if (drag.el.parentNode) surface.removeChild(drag.el);
    drag = null;
    clearPreview();
  }

  function onSurfaceClick(ev) {
    if (mode !== 'build' || tool !== 'pick') return;
    var el = elementAt(ev.clientX, ev.clientY);
    if (!el) return;
    var markup = cleanMarkup(el);
    // First click selects; a second click on a selected element opens
    // its note. Removal is the label's ✕, never a click on the element.
    var existing = state.elements.find(function (p) {
      return p.outerHTML === markup;
    });
    if (existing) {
      openNote({ kind: 'element', id: existing.id });
    } else {
      state.elements.push({ id: uid(), outerHTML: markup, note: '' });
      save();
      render();
    }
    ev.preventDefault();
    ev.stopPropagation();
  }

  /**
   * Keys, outside the note box: `R` and `E` pick a tool, `Enter` Builds,
   * `Esc` first closes a note or cancels a drag and otherwise puts the
   * bar away — or brings it back. Nothing here fires while the user is
   * typing into the app.
   */
  function onKey(ev) {
    var t = ev.target;
    var typing = t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.isContentEditable);
    if (ev.key === 'Escape') {
      ev.preventDefault();
      if (openNoteFor) {
        closeNote();
        return;
      }
      if (drag) {
        onSurfaceCancel();
        return;
      }
      setMode(mode === 'build' ? 'use' : 'build');
      return;
    }
    if (typing || ev.metaKey || ev.ctrlKey || ev.altKey) return;
    if (ev.key === 'r' || ev.key === 'R') {
      setMode('build');
      setTool('rect');
    } else if (ev.key === 'e' || ev.key === 'E') {
      setMode('build');
      setTool('pick');
    } else if (ev.key === 'Enter' && mode === 'build') {
      doBuild();
    }
  }

  // ------------------------------------------------------------- the note

  /** The selected thing a note target names, or null when it is gone. */
  function noteTarget(target) {
    var list = target.kind === 'region' ? state.regions : state.elements;
    return list.find(function (t) {
      return t.id === target.id;
    }) || null;
  }

  function openNote(target) {
    var thing = noteTarget(target);
    if (!thing) return;
    openNoteFor = target;
    noteArea.value = thing.note || '';
    noteArea.placeholder =
      target.kind === 'region' ? 'What should change here?' : 'What should change about this element?';
    noteBox.classList.add('canvas-open');
    var el;
    if (target.kind === 'region') {
      el = surface.querySelector('.canvas-region[data-id="' + target.id + '"]');
    } else {
      el = findByMarkup(thing.outerHTML);
    }
    if (el) {
      var r = el.getBoundingClientRect();
      var vw = window.visualViewport ? window.visualViewport.width : window.innerWidth;
      var vh = window.visualViewport ? window.visualViewport.height : window.innerHeight;
      noteBox.style.left = Math.max(8, Math.min(r.left, vw - 356)) + 'px';
      noteBox.style.top = Math.max(8, Math.min(r.bottom + 6, vh - 140)) + 'px';
    }
    // Focus, and select the existing text when there is any: the user
    // clicked a second time to change the note, so the quickest path is
    // type-to-replace. A new note has nothing to select and the cursor
    // sits where it would anyway.
    //
    // On the next frame, not now. The box opens from the surface's
    // pointer-up handler, and the browser's own synthesized click follows
    // it with focus management of its own — which pulls the focus straight
    // back off the textarea. By the next frame that has run, and the
    // focus is ours to take.
    var value = noteArea.value;
    requestAnimationFrame(function () {
      noteArea.focus();
      if (value) noteArea.select();
    });
  }

  function closeNote() {
    if (openNoteFor) {
      var thing = noteTarget(openNoteFor);
      if (thing) thing.note = noteArea.value.trim();
      openNoteFor = null;
      save();
    }
    noteBox.classList.remove('canvas-open');
    render();
  }

  /**
   * A note box whose subject is gone closes: the ✕ on a picked element
   * or a region removes the thing, and its note — typed or not — goes
   * with it. Without this the box stayed open over a selection that no
   * longer existed, and anything typed into it went nowhere.
   */
  function closeOrphanedNote() {
    if (openNoteFor && !noteTarget(openNoteFor)) {
      openNoteFor = null;
      noteBox.classList.remove('canvas-open');
    }
  }

  // -------------------------------------------------- finding the elements

  /** True when `el` is part of the canvas layer itself. */
  function isCanvasNode(el) {
    return el === root || (root && root.contains(el)) || el === document.documentElement || el === document.body;
  }

  /**
   * Every element of the app the user's region points at, as outerHTML
   * strings — innermost-first, and with an ancestor that merely wraps a
   * kept child dropped, so a chart inside a section inside main yields
   * the chart, not three nested outlines.
   *
   * The rule: an element is *in* the region when the region covers a
   * visible point of it that hit-tests to that element or a descendant,
   * AND no kept descendant of it is itself in. Walk from the smallest box
   * up: each hit is kept unless a kept element already lies inside it.
   * A full-page wrapper merely containing the region never wins, because
   * its innermost descendant at the sampled point is kept first.
   */
  function elementsInRect(bbox) {
    var x0 = bbox.x,
      y0 = bbox.y,
      x1 = bbox.x + bbox.w,
      y1 = bbox.y + bbox.h;
    var hits = [];
    var all = document.body.querySelectorAll('*');
    for (var i = 0; i < all.length; i++) {
      var el = all[i];
      if (isCanvasNode(el) || el.id === 'canvas-root') continue;
      var r = el.getBoundingClientRect();
      if (r.width === 0 || r.height === 0) continue;
      var inside = r.right > x0 && r.left < x1 && r.bottom > y0 && r.top < y1;
      if (!inside) continue;
      // The region's centre of overlap with the element: the point the
      // user most plausibly meant by "this".
      var cx = (Math.max(x0, r.left) + Math.min(x1, r.right)) / 2;
      var cy = (Math.max(y0, r.top) + Math.min(y1, r.bottom)) / 2;
      var stack = document.elementsFromPoint(cx, cy).filter(function (n) {
        return !isCanvasNode(n);
      });
      var top = stack[0];
      // Hit-tested to itself, or to something inside it: in.
      if (!top || !(top === el || el.contains(top))) continue;
      hits.push({ el: el, area: r.width * r.height });
    }
    // Smallest first; an element is dropped as soon as a kept element is
    // inside it. What remains is the innermost covering layer.
    hits.sort(function (a, b) {
      return a.area - b.area;
    });
    var kept = [];
    hits.forEach(function (h) {
      var wrapsKept = kept.some(function (k) {
        return h.el.contains(k) && h.el !== k;
      });
      if (!wrapsKept) kept.push(h.el);
    });
    return kept.map(function (el) {
      return cleanMarkup(el);
    });
  }

  /** The innermost app element at a viewport point, skipping the layer. */
  function elementAt(x, y) {
    var stack = document.elementsFromPoint(x, y).filter(function (n) {
      return n instanceof Element && !isCanvasNode(n);
    });
    return stack[0] || null;
  }

  /**
   * Re-find a picked element after a hot-reload by its markup. Exact
   * outerHTML first; then a tag/id/class match so a small attribute
   * change between saves does not lose the pick.
   */
  function findByMarkup(markup) {
    var all = document.body.querySelectorAll('*');
    for (var i = 0; i < all.length; i++) {
      if (cleanMarkup(all[i]) === markup) return all[i];
    }
    // Fall back — and only on an identity stable enough to re-find. Same
    // tag and id first; else same tag and the same non-empty class list;
    // else same tag, the same non-empty inline style, and the same text.
    // A root with none of these has no identity: matching by tag alone
    // would land the outline on the first such element in the document —
    // often an ancestor — and the selection would appear to move. Better
    // to lose the outline than to misplace it; the pick stays in the
    // state and the Build still sends it.
    var probe = document.createElement('tbody');
    probe.innerHTML = markup;
    var want = probe.firstElementChild;
    if (!want) return null;
    if (want.id) {
      var byId = document.getElementById(want.id);
      if (byId) return byId;
    }
    var tag = want.tagName;
    var cls = classListOf(want);
    if (cls !== '') {
      for (var j = 0; j < all.length; j++) {
        var el = all[j];
        if (isCanvasNode(el) || el.tagName !== tag) continue;
        if (classListOf(el) === cls) return el;
      }
      return null;
    }
    var style = (want.getAttribute('style') || '').trim();
    var text = (want.textContent || '').trim();
    if (style !== '' && text !== '') {
      for (var k = 0; k < all.length; k++) {
        var cand = all[k];
        if (isCanvasNode(cand) || cand.tagName !== tag) continue;
        if ((cand.getAttribute('style') || '').trim() !== style) continue;
        if ((cand.textContent || '').trim() !== text) continue;
        return cand;
      }
    }
    return null;
  }

  /** An element's class list as a sorted, space-joined string; '' when none. */
  function classListOf(el) {
    var c = el.className;
    if (typeof c !== 'string') return '';
    return c.trim().split(/\s+/).filter(Boolean).sort().join(' ');
  }

  // --------------------------------------------------------------- the build

  /**
   * A value as the agent is meant to read it: the real text, with every
   * whole block tag — `<region`, `</element>`, `</canvas-build`, `<hint`,
   * any casing — broken by a zero-width space after the `<`, so nothing a
   * user typed can end the block or read as structure to the model. Every
   * other tag is the page's own and stays readable HTML — not entities.
   * Mirrors the Rust `neutralize_close`.
   */
  var BLOCK_TAG = /<(\/?)(canvas-build|region|element|hint)(?=[\s>]|$)/gi;
  function escapeValue(v) {
    return v.replace(BLOCK_TAG, '<\u200B$1$2');
  }

  /**
   * The one reading rule the agent needs, first inside every block so it
   * is in context exactly when the block is. Mirrors the Rust
   * CANVAS_BUILD_HINT; a structured block does not read as a "fix this
   * page" ask, so the skill may not have loaded.
   */
  // One literal, not a concatenation: a Rust test pins this string
  // against jinn_canvas_msg::CANVAS_BUILD_HINT, and the two builders of one
  // block must spell the rule identically.
  var HINT = 'A region is where the user drew, in page pixels from the top-left. A region in empty space, or beside the content, is a PLACE TO PUT something there: create the column, sidebar, or panel at that spot and size it to the box. Do not fold it into the existing layout because that is where content already lives. Notes say what; the bbox says where. See the jinn-usage skill, references/canvas.md.';

  /** The block, in the shape the terminal and web UI formatters recognize. */
  function buildBlock(regions, elements) {
    var out =
      OPEN +
      ' regions="' +
      regions.length +
      '" elements="' +
      elements.length +
      '">\n<hint>' +
      escapeValue(HINT) +
      '\n</hint>\n';
    regions.forEach(function (r, i) {
      var b = r.bbox;
      out +=
        '<region index="' +
        (i + 1) +
        '" bbox="' +
        [b.x, b.y, b.w, b.h].map(function (n) {
          return Math.round(n);
        }).join(',') +
        '">\n' +
        escapeValue(r.note) +
        '\n</region>\n';
    });
    elements.forEach(function (p, i) {
      var note = p.note ? ' note="' + escapeValue(p.note).replace(/"/g, '&quot;') + '"' : '';
      out += '<element index="' + (i + 1) + '"' + note + '>\n' + escapeValue(p.outerHTML) + '\n</element>\n';
    });
    return out + CLOSE;
  }

  function doBuild() {
    if (pill === 'sent' || pill === 'waiting') return;
    var regions = state.regions.slice();
    // Elements explicitly picked plus every element inside each region:
    // the agent gets both what the user pointed at and what lies under it.
    // An element picked by click keeps its note. An element a region
    // holds (found now, by geometry) carries none of its own — the
    // region's note speaks for it — unless it was also picked.
    var byMarkup = {};
    state.elements.forEach(function (p) {
      byMarkup[p.outerHTML] = p.note || '';
    });
    regions.forEach(function (r) {
      elementsInRect(r.bbox).forEach(function (m) {
        if (!(m in byMarkup)) byMarkup[m] = '';
      });
    });
    var elements = Object.keys(byMarkup).map(function (m) {
      return { outerHTML: m, note: byMarkup[m] };
    });
    if (regions.length === 0 && elements.length === 0) return;

    var text = buildBlock(regions, elements);
    if (!socket || socket.readyState !== 1) {
      pillError = 'not connected to jinn, so the Build was not sent';
      setPill('failed');
      return;
    }
    socket.send(JSON.stringify({ type: 'build', text: text }));
    sawWorking = false;
    sawCancelling = false;
    setPill('sent');
  }

  function setPill(next) {
    pill = next;
    saveFlight();
    renderBuild();
    buildBtn.disabled =
      (state.regions.length === 0 && state.elements.length === 0) ||
        pill === 'sent' ||
        pill === 'waiting';
  }

  // --------------------------------------------------------------- the socket

  function connect() {
    var proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    var url = proto + '//' + window.location.host + '/canvas/' + session + '/ws';
    try {
      socket = new WebSocket(url);
    } catch (_e) {
      setTimeout(connect, reconnectDelay);
      return;
    }
    socket.onopen = function () {
      // Ask where the session stands right now. The server also pushes
      // the phase on connect; the page asks too so the answer is never
      // dependent on a push racing the open handler.
      try {
        socket.send(JSON.stringify({ type: 'hello' }));
      } catch (e) {
        /* a socket that cannot take a frame will close and reconnect */
      }
      reconnectDelay = 500;
      // The server answers a connect with the session's current phase,
      // which is what an orphaned flight — restored from storage by a
      // refresh mid-turn — needs in order to resolve.
    };
    socket.onmessage = function (ev) {
      var frame;
      try {
        frame = JSON.parse(ev.data);
      } catch (_e) {
        return;
      }
      onFrame(frame);
    };
    socket.onclose = function () {
      // A close is a transport event, not an answer: the server may be
      // mid-turn and fine. The in-flight state is kept, not failed, and
      // the server's phase on reconnect is the truth that resolves it.
      // On a page unload this also fires, and must not touch what is
      // persisted — the next page restores the flight from storage.
      socket = null;
      if (pill === 'sent' || pill === 'waiting') renderBuild();
      setTimeout(connect, reconnectDelay);
      reconnectDelay = Math.min(reconnectDelay * 2, 8000);
    };
  }

  function onFrame(frame) {
    if (!frame || typeof frame.type !== 'string') return;
    switch (frame.type) {
      case 'reload':
        // A settled change under the artifact's directory: reload. The
        // regions come back from storage once the page is up again.
        window.location.reload();
        return;
      case 'phase':
        onPhase(frame.phase, frame.queue_len);
        return;
      case 'build_accepted':
        // The entry is in the session; the dispatcher runs it now or
        // behind the running turn. Waiting begins — and the Build is now
        // guaranteed to run, so the next idle is its end. Marking it here
        // is what survives a hot-reload that lands between the accept and
        // the first working frame, which would otherwise leave the page
        // waiting forever with the selections still drawn.
        if (pill === 'sent') {
          sawWorking = true;
          setPill('waiting');
        }
        return;
      case 'build_refused':
        pillError = frame.error || '';
        setPill('failed');
        return;
      case 'error':
        pillError = frame.error || '';
        if (pill === 'sent') setPill('failed');
        return;
      default:
    }
  }

  /**
   * The pill reads the owning session's phase. `done` is the session
   * settling to idle *after* a Build was sent and seen working — never
   * a file write, never another session's idle.
   */
  function onPhase(rawPhase, queueLen) {
    if (pill !== 'sent' && pill !== 'waiting') return;
    // The server serializes the phase as its Rust variant name — `Idle`,
    // `Streaming`, `Working`, `Cancelling` — and the main web UI client
    // types exactly that. Normalized here so the spelling can never be
    // the reason a frame is misread.
    var phase = String(rawPhase).toLowerCase();
    if (phase === 'cancelling') sawCancelling = true;
    if (phase === 'streaming' || phase === 'working' || queueLen > 0) sawWorking = true;
    saveFlight();
    if (phase !== 'idle') {
      if (pill === 'sent') setPill('waiting');
      return;
    }
    // idle: the Build's turn has ended. This is also the server's answer
    // to a reconnect, so a flight restored by a refresh mid-turn — whose
    // working frames were lost — resolves here rather than hanging.
    if (pill === 'sent' && !sawWorking) {
      // Sent, never accepted, and the session is idle with nothing queued:
      // the send did not land. Keep the drawings so the user can Build again.
      setPill('failed');
      return;
    }
    if (sawCancelling) {
      setPill('canceled');
      return;
    }
    // Done: the agent finished. Everything the user drew has been sent
    // and acted on, so every region and element clears — in either mode,
    // the state is empty, and the next build-mode render draws nothing.
    setPill('done');
    state = { regions: [], elements: [] };
    clearStore();
    render();
  }

  // The two pure DOM helpers, exposed for the unit tests. Harmless in a
  // page: nothing else reads this namespace.
  window.__canvas = {
    elementsInRect: elementsInRect,
    findByMarkup: findByMarkup,
    buildBlock: buildBlock,
    cleanMarkup: cleanMarkup,
    /** Records a consumed tag tap at a point, the way a ✕ does, so a
     * test can drive the surface's real click handler behind it. */
    tapConsumedAt: function (x, y) {
      consumedTap = { at: Date.now(), x: x, y: y };
    },
    /** Feeds one server frame, as the socket would, so a test can drive
     the pill through the real `onFrame` with the wire's own spelling. */
    onFrame: onFrame,
    /** The pill's state and how many regions are drawn, as a test reads them. */
    pillState: function () {
      return pill;
    },
    regionCount: function () {
      return surface ? surface.querySelectorAll('.canvas-region').length : 0;
    }
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot);
  } else {
    boot();
  }
})();
