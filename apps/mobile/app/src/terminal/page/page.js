// The terminal page that runs inside the Terminal View's WebView. Plain browser JS with no
// imports: scripts/build-terminal-html.mjs inlines it after xterm.js and the fit addon.
// Jest loads it with `require` and calls the factory with fakes or the real xterm.
//
// Page to app: {t:'ready'}, {t:'fit',cols,rows}, {t:'modes',appCursor}, {t:'tap'},
//              {t:'history',older,newer,alternate}.
// App to page (window.ottiriRecv): {t:'out',b64}, {t:'size',cols,rows}, {t:'reset'},
//              {t:'theme',background,foreground,cursor}, {t:'measure',request},
//              {t:'display',fontSize,fitWidth}, {t:'history',action}, {t:'typing',active}.
// Display and History only affect this page.
//
// Display only: nothing typed here, and nothing xterm makes on its own (answers to queries,
// focus and mouse reports, wheel arrows), ever leaves the page. Input comes from the app's
// own controls (a compose field and the key bar). xterm's stdin is off and its data events
// are never listened to; the parser also swallows the queries and the focus and mouse modes,
// so the terminal's state never assumes an answer went out. A tap asks the app to focus its
// compose field.
(function () {
  'use strict';

  /** Readable default and fixed fit-proposal font, in px. */
  var BASE = 13;
  /** A touch that moves less than this (px) and ends within TAP_MS is a tap, not a scroll. */
  var TAP_SLOP = 10;
  var TAP_MS = 500;
  /** xterm's scrollbar width with a scrollback (ViewportConstants.DEFAULT_SCROLL_BAR_WIDTH). */
  var SCROLLBAR = 14;

  /** Focus (1004) and mouse private modes: a tap or focus change would become input. */
  var BLOCKED_MODES = {
    9: true,
    1000: true,
    1001: true,
    1002: true,
    1003: true,
    1004: true,
    1005: true,
    1006: true,
    1015: true,
    1016: true,
  };

  var B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  var B64_INDEX = {};
  for (var bi = 0; bi < B64.length; bi++) B64_INDEX[B64.charAt(bi)] = bi;

  /** Standard base64 to bytes, or null when it is not valid base64. */
  function decodeBase64(s) {
    if (typeof s !== 'string' || s.length % 4 !== 0) return null;
    var pad = 0;
    if (s.length > 0 && s.charAt(s.length - 1) === '=') pad++;
    if (s.length > 1 && s.charAt(s.length - 2) === '=') pad++;
    var out = new Uint8Array((s.length / 4) * 3 - pad);
    var o = 0;
    for (var i = 0; i < s.length; i += 4) {
      var q = [0, 0, 0, 0];
      for (var j = 0; j < 4; j++) {
        var c = s.charAt(i + j);
        if (c === '=' && i + 4 === s.length && j >= 4 - pad) {
          q[j] = 0;
        } else if (Object.prototype.hasOwnProperty.call(B64_INDEX, c)) {
          q[j] = B64_INDEX[c];
        } else {
          return null;
        }
      }
      var n = (q[0] << 18) | (q[1] << 12) | (q[2] << 6) | q[3];
      if (o < out.length) out[o++] = (n >> 16) & 255;
      if (o < out.length) out[o++] = (n >> 8) & 255;
      if (o < out.length) out[o++] = n & 255;
    }
    return out;
  }

  function isDim(v) {
    return typeof v === 'number' && v % 1 === 0 && v >= 1 && v <= 1000;
  }

  /**
   * Builds the page around a Terminal class. env:
   * - Terminal, FitAddon (optional): xterm's classes.
   * - wrap: the full-window scroll container; host: the element xterm opens in, inside wrap.
   * - post(m): sends a message object to the app.
   * - window: setTimeout, requestAnimationFrame, resize events, ResizeObserver.
   * - viewport() (optional): {width, height} of the area to fill, in px.
   * - cell() (optional): {width, height} of one cell at the current font, in px.
   */
  function createPage(env) {
    var win = env.window;
    var post = env.post;
    var wrap = env.wrap;
    var host = env.host;
    var grid = host.parentElement;

    var term = new env.Terminal({
      scrollback: 5000,
      fontSize: BASE,
      fontFamily: 'Menlo, monospace',
      cursorBlink: false,
      // Display only: the app sends all input.
      disableStdin: true,
      altClickMovesCursor: false,
      allowProposedApi: false,
      theme: { background: '#000000' },
      // ANSI foregrounds must remain readable on the resolved Light/Dark background.
      minimumContrastRatio: 4.5,
      // OSC 8 links are swallowed below; if one got through, activating it does nothing.
      linkHandler: { activate: function () {}, allowNonHttpProtocols: false },
    });
    var fitAddon = env.FitAddon ? new env.FitAddon() : null;
    if (fitAddon) term.loadAddon(fitAddon);

    var state = {
      fit: null,
      size: null,
      appCursor: null,
      baseCell: null,
      fontSize: BASE,
      fitWidth: false,
    };

    // --- Swallowed parser sequences --------------------------------------------------------

    var parser = term.parser;
    var swallow = function () {
      return true;
    };
    var csi = [
      { final: 'n' }, // DSR, CPR
      { prefix: '?', final: 'n' }, // private DSR
      { final: 'c' }, // DA1
      { prefix: '>', final: 'c' }, // DA2
      { prefix: '=', final: 'c' }, // DA3
      { intermediates: '$', final: 'p' }, // DECRQM
      { prefix: '?', intermediates: '$', final: 'p' }, // private DECRQM
      { final: 't' }, // window ops and reports
      { prefix: '>', final: 'q' }, // XTVERSION
    ];
    for (var ci = 0; ci < csi.length; ci++) parser.registerCsiHandler(csi[ci], swallow);
    parser.registerDcsHandler({ intermediates: '$', final: 'q' }, swallow); // DECRQSS
    parser.registerOscHandler(8, swallow); // hyperlinks: never a link to open
    parser.registerOscHandler(10, swallow);
    parser.registerOscHandler(11, swallow);
    parser.registerOscHandler(12, swallow);
    parser.registerOscHandler(4, function (data) {
      // A palette query (a `?` spec) is answered; setting a color is fine.
      var parts = String(data).split(';');
      for (var i = 1; i < parts.length; i += 2) if (parts[i] === '?') return true;
      return false;
    });

    // Applies the private modes left after dropping focus and mouse modes. Uses xterm's own
    // mode handler so they take effect in order; falls back to writing them again.
    function applyPrivate(set, params) {
      var ih = term._core && term._core._inputHandler;
      var fn = ih && (set ? ih.setModePrivate : ih.resetModePrivate);
      if (typeof fn === 'function') {
        fn.call(ih, { length: params.length, params: params });
      } else {
        term.write('\x1b[?' + params.join(';') + (set ? 'h' : 'l'));
      }
    }

    function privateMode(set) {
      return function (params) {
        var keep = [];
        var dropped = false;
        for (var i = 0; i < params.length; i++) {
          var p = params[i];
          if (typeof p === 'number' && BLOCKED_MODES[p]) dropped = true;
          else keep.push(p);
        }
        if (!dropped) return false;
        if (keep.length > 0) applyPrivate(set, keep);
        return true;
      };
    }
    parser.registerCsiHandler({ prefix: '?', final: 'h' }, privateMode(true));
    parser.registerCsiHandler({ prefix: '?', final: 'l' }, privateMode(false));

    // --- Open ------------------------------------------------------------------------------

    term.open(host);

    // A readonly textarea can still take focus from the native keyboard when
    // WebKit synthesizes mousedown after touchend. This page is display-only.
    var ta = term.textarea;
    if (ta) {
      ta.disabled = true;
      ta.setAttribute('readonly', '');
      ta.setAttribute('inputmode', 'none');
      ta.setAttribute('tabindex', '-1');
      ta.setAttribute('autocorrect', 'off');
      ta.setAttribute('autocapitalize', 'off');
      ta.setAttribute('autocomplete', 'off');
      ta.setAttribute('spellcheck', 'false');
    }

    // --- Tap -------------------------------------------------------------------------------
    // The same forms as ARTIFACT_LINK in ui/artifacts.ts.
    var LINK = /(?:https?:\/\/)?ottiri(?:\.com\/|:\/\/|\.)artifact\/([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})/gi;
    var ANY = /https?:\/\/(?:(?!https?:)[^\s"'<>]){0,200}?([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})/gi;
    // The message for the Artifact whose link is printed under a finger. An agent breaks its lines
    // itself in a narrow terminal, so the link can continue on the next rows, after the space
    // or the frame they start with.
    function artifactAt(p) {
      var c = paintedCell;
      if (!c) return null;
      var box = host.getBoundingClientRect();
      var b = term.buffer.active;
      var col = Math.floor((p.clientX - box.left) / c.width);
      var row = b.viewportY + Math.floor((p.clientY - box.top) / c.height);
      var text = '';
      var at = -1;
      for (var y = Math.max(0, row - 3); y <= row + 3; y++) {
        var line = b.getLine && b.getLine(y);
        if (!line) continue;
        var cells = [];
        for (var x = 0; x < line.length; x++) {
          var one = line.getCell(x);
          cells.push(one ? one.getChars() : '');
        }
        var blank = function (s) { return !s || /^[\s\u2500-\u257f|]/.test(s); };
        var from = 0;
        var end = cells.length;
        while (from < end && blank(cells[from])) from++;
        while (end > from && blank(cells[end - 1])) end--;
        for (x = from; x < end; x++) {
          if (y === row && x === col) at = text.length;
          text += cells[x] || ' ';
        }
      }
      if (at < 0) return null;
      LINK.lastIndex = 0;
      for (var m = LINK.exec(text); m; m = LINK.exec(text)) {
        if (at >= m.index && at < m.index + m[0].length) return { t: 'artifact', id: m[1].toLowerCase() };
      }
      // Any other address with an id: the app knows whether this session has that Artifact.
      ANY.lastIndex = 0;
      for (m = ANY.exec(text); m; m = ANY.exec(text)) {
        if (at >= m.index && at < m.index + m[0].length) return { t: 'artifact', id: m[1].toLowerCase(), guess: true };
      }
      return null;
    }
    var touch = null;
    function cancelTap() { touch = null; }
    function moved(t, p) {
      return t.id !== p.identifier || Math.abs(p.clientX - t.x) + Math.abs(p.clientY - t.y) >= TAP_SLOP;
    }
    wrap.addEventListener('touchstart', function (e) {
      var p = e.touches.length === 1 && e.touches[0];
      touch = !touch && p ? { id: p.identifier, x: p.clientX, y: p.clientY, at: Date.now() } : null;
    }, { passive: true });
    wrap.addEventListener('touchmove', function (e) {
      if (touch && (e.touches.length !== 1 || moved(touch, e.touches[0]))) cancelTap();
    }, { passive: true });
    wrap.addEventListener('touchend', function (e) {
      // A native scroll event can arrive after touchend; check the clip now too.
      observePan();
      var t = touch;
      cancelTap();
      var p = e.touches.length === 0 && e.changedTouches.length === 1 && e.changedTouches[0];
      if (!t || !p || moved(t, p) || Date.now() - t.at >= TAP_MS) return;
      var selection = win.getSelection && win.getSelection();
      if ((selection && !selection.isCollapsed) || term.hasSelection()) return;
      // Only a completed tap belongs to the native responder. Leave drags,
      // long presses and text selection to the browser.
      if (e.cancelable) e.preventDefault();
      post(artifactAt(p) || { t: 'tap' });
    }, { passive: false });
    wrap.addEventListener('touchcancel', cancelTap, { passive: true });
    wrap.addEventListener('contextmenu', cancelTap);
    term.onSelectionChange(cancelTap);

    // --- Fit proposal and renderer size ----------------------------------------------------
    function viewport() {
      if (env.viewport) return env.viewport();
      var r = wrap.getBoundingClientRect();
      return { width: r.width, height: r.height };
    }
    function cell() {
      if (env.cell) return env.cell(term);
      var rs = term._core && term._core._renderService;
      var c = rs && rs.dimensions && rs.dimensions.css && rs.dimensions.css.cell;
      return c ? { width: c.width, height: c.height } : { width: 0, height: 0 };
    }
    function scrollbar() {
      if (term.options.scrollback === 0) return 0;
      var o = term.options.overviewRuler;
      return (o && o.width) || SCROLLBAR;
    }
    // Retain a request if the viewport is temporarily hidden. The next valid
    // layout then answers it, even when its dimensions have not changed.
    var measureRequest;
    function refit() {
      // Capture at 13 px before applying any display setting. Never base a fit on
      // zoomed cells. Use the fixed metric even on an explicit measure request.
      if (!state.baseCell) {
        var c = cell();
        if (c.width > 0 && c.height > 0) state.baseCell = c;
      }
      var v = viewport();
      var bc = state.baseCell;
      if (!bc || !(v.width > 0) || !(v.height > 0)) return false;
      var cols = Math.max(2, Math.floor((v.width - scrollbar()) / bc.width));
      var rows = Math.max(1, Math.floor(v.height / bc.height));
      if (measureRequest || !state.fit || cols !== state.fit.cols || rows !== state.fit.rows) {
        state.fit = { cols: cols, rows: rows };
        var fit = { t: 'fit', cols: cols, rows: rows };
        if (measureRequest) fit.request = measureRequest;
        measureRequest = undefined;
        post(fit);
      }
      applyGrid();
      return true;
    }
    function applyGrid() {
      var size = state.size || state.fit;
      if (size && (term.cols !== size.cols || term.rows !== size.rows)) term.resize(size.cols, size.rows);
      applyDisplay();
    }
    function gridWidth(c) {
      return Math.round(term.cols * c.width) + scrollbar();
    }
    function syncHistoryScale() {
      // xterm 6's Viewport caches a pixel scroll position and does not rescale it
      // on font changes. Reposition from the buffer line without scrolling it.
      var vp = term._core && term._core._viewport;
      if (vp) {
        vp._latestYDisp = undefined;
        vp._sync();
      }
    }
    function applyDisplay() {
      if (!state.baseCell) return; // Stay at BASE until the fit metric is known.
      // Small xterm fonts can clip the last column in WKWebView before any
      // scaling happens. Fit width uses the same glyphs as the readable grid.
      if (state.fontSize !== term.options.fontSize) term.options.fontSize = state.fontSize;
      scheduleClip();
    }

    // --- Outer grid clip and xterm scrollback -----------------------------------------------
    // #wrap pans within the rendered grid. xterm's viewportY is the buffer line at the
    // top of that grid. History pages over both offsets as one continuous viewport.
    var lastLeft = 0;
    var lastTop = 0;
    var paintedCell = null;
    var renderedCellHeight = 0;
    var liveClipTop = 0;
    var viewportHeight = 0;
    var heightBeforeReduction = 0;
    var typing = false;
    var followCursor = true;
    var followInputColumn = true;
    var resetClip = true;
    var returnToLive = false;
    var pagingWithoutScrollback = false;
    var lastHistory = null;
    var clipScheduled = false;
    function observePan() {
      // A window resize can clamp the position without a pan.
      var maxTop = Math.max(0, wrap.scrollHeight - wrap.clientHeight);
      var maxLeft = Math.max(0, wrap.scrollWidth - wrap.clientWidth);
      if (wrap.scrollTop !== lastTop || wrap.scrollLeft !== lastLeft) cancelTap();
      if (Math.abs(wrap.scrollLeft - Math.min(lastLeft, maxLeft)) > 1) followInputColumn = false;
      if (Math.abs(wrap.scrollTop - Math.min(lastTop, maxTop)) > 1) {
        followCursor = false;
        pagingWithoutScrollback = false;
        scheduleClip();
      }
      lastTop = wrap.scrollTop;
      lastLeft = wrap.scrollLeft;
    }
    wrap.addEventListener('scroll', observePan, { passive: true });
    function startLiveView() {
      resetClip = true;
      returnToLive = true;
      scheduleClip();
    }
    function scheduleClip() {
      if (clipScheduled) return;
      clipScheduled = true;
      win.requestAnimationFrame(function () {
        clipScheduled = false;
        updateClip();
      });
    }
    function reportHistory(b, position, live) {
      var alternate = b.type === 'alternate';
      var older = !alternate && position > 0;
      var newer = !alternate && position < live;
      if (!lastHistory || older !== lastHistory.older || newer !== lastHistory.newer || alternate !== lastHistory.alternate) {
        lastHistory = { t: 'history', older: older, newer: newer, alternate: alternate };
        post(lastHistory);
      }
    }
    function clipRow(top, c) {
      return c.height > 0 ? Math.round(top / c.height) : 0;
    }
    function placeClip(left, top) {
      if (wrap.scrollLeft !== left || wrap.scrollTop !== top) cancelTap();
      if (wrap.scrollLeft !== left) wrap.scrollLeft = left;
      if (wrap.scrollTop !== top) wrap.scrollTop = top;
      lastLeft = wrap.scrollLeft;
      lastTop = wrap.scrollTop;
    }
    function pageTo(b, line, c) {
      // When there is scrollback, keep xterm above baseY while paging. xterm then
      // pins the buffer during output and adjusts the line on scrollback trimming.
      var gridTop = Math.min(line, Math.max(0, b.baseY - 1));
      if (gridTop !== b.viewportY) term.scrollLines(gridTop - b.viewportY);
      placeClip(lastLeft, (line - b.viewportY) * c.height);
      followCursor = false;
      pagingWithoutScrollback = b.baseY === 0;
    }
    function revealCell(index, offset, cellSize, viewSize, gridSize, margin) {
      var start = index * cellSize - margin;
      var end = (index + 1) * cellSize + margin;
      if (start < offset) offset = Math.floor(start);
      else if (end > offset + viewSize) offset = Math.ceil(end - viewSize);
      return Math.max(0, Math.min(offset, gridSize - viewSize));
    }
    function resumeLive(b) {
      followCursor = true;
      pagingWithoutScrollback = false;
      if (b.type === 'normal' && b.viewportY < b.baseY) term.scrollToBottom();
    }
    function updateClip() {
      var b = term.buffer.active;
      var c = cell();
      if (c.height > 0 && c.height !== renderedCellHeight) {
        if (renderedCellHeight > 0) syncHistoryScale();
        renderedCellHeight = c.height;
      }
      if (returnToLive) {
        returnToLive = false;
        resumeLive(b);
      }
      if (c.width > 0 && c.height > 0) {
        observePan();
        var v = viewport();
        // A shorter viewport can arrive before (or without) native focus. Keep
        // following through keyboard frame changes until the previous height returns.
        if (resetClip || v.height >= heightBeforeReduction) heightBeforeReduction = 0;
        if (v.height > 0) {
          if (v.height < viewportHeight) heightBeforeReduction = Math.max(heightBeforeReduction, viewportHeight);
          viewportHeight = v.height;
        }
        var w = gridWidth(c);
        var h = Math.round(term.rows * c.height);
        // Fit width is an overview even on very wide grids. Keep xterm's font
        // above its measurement floor and scale only the visual grid if needed.
        var zoom = state.fitWidth && v.width >= 1 ? Math.min(1, Math.floor(v.width) / w) : 1;
        if (zoom < 1) c = { width: c.width * zoom, height: c.height * zoom };
        var left = resetClip ? 0 : lastLeft;
        var top = resetClip ? 0 : lastTop;
        if (resetClip) {
          liveClipTop = 0;
          followCursor = true;
          followInputColumn = true;
        }
        if (paintedCell) {
          left *= c.width / paintedCell.width;
          top *= c.height / paintedCell.height;
          liveClipTop *= c.height / paintedCell.height;
        }
        // Scale the already-laid-out grid rather than individual cells. The
        // clipped wrapper gives the pan surface only its visible dimensions.
        grid.style.width = zoom === 1 && w > v.width ? w + 'px' : '100%';
        grid.style.height = h * zoom > v.height ? Math.ceil(h * zoom) + 'px' : '100%';
        host.style.transform = zoom < 1 ? 'scale(' + zoom + ')' : '';
        host.style.width = w > v.width ? w + 'px' : '100%';
        host.style.height = h > v.height || zoom < 1 ? h + 'px' : '100%';
        var live = followCursor && b.viewportY === b.baseY;
        var revealInput = live && v.height > 0 && (typing || heightBeforeReduction > v.height);
        var core = term._core && term._core.coreService;
        var cursorHidden = core && core.isCursorHidden;
        if (b.type === 'normal') {
          liveClipTop = revealCell(b.cursorY, liveClipTop, c.height, v.height, h * zoom, 0);
          if (live) top = liveClipTop;
        } else if (revealInput) {
          // Fullscreen apps may hide and park the cursor away from a bottom composer.
          var row = cursorHidden ? term.rows - 1 : b.cursorY;
          top = revealCell(row, top, c.height, v.height, h * zoom, 0);
        }
        if (revealInput && followInputColumn && !cursorHidden) {
          // Allow a cell of slack for accumulated rounding in wide DOM-rendered rows.
          left = revealCell(Math.min(b.cursorX, term.cols - 1), left, c.width, v.width, w * zoom, c.width);
        }
        placeClip(left, top);
        if (pagingWithoutScrollback && b.baseY > 0) pageTo(b, clipRow(lastTop, c), c);
        paintedCell = c;
        resetClip = false;
      }
      reportHistory(b, b.viewportY + clipRow(lastTop, c), b.baseY + clipRow(liveClipTop, c));
    }
    function historyAction(action) {
      if (action !== 'older' && action !== 'newer' && action !== 'live') return;
      var b = term.buffer.active;
      if (b.type !== 'normal') return;
      if (action === 'live') {
        startLiveView();
        return;
      }
      updateClip();
      var c = paintedCell;
      if (!c) return;
      var position = b.viewportY + clipRow(lastTop, c);
      var live = b.baseY + clipRow(liveClipTop, c);
      var visible = Math.floor(viewport().height / (c.height || 1));
      var lines = Math.max(1, Math.min(term.rows, visible) - 1);
      if (action === 'older' && position > 0) {
        pageTo(b, Math.max(0, position - lines), c);
      } else if (action === 'newer' && position < live) {
        if (position + lines >= live) returnToLive = true;
        else pageTo(b, position + lines, c);
      }
      scheduleClip();
    }
    term.buffer.onBufferChange(startLiveView);
    term.onScroll(scheduleClip);
    term.onRender(scheduleClip);

    function checkModes() {
      var m = term.modes && !!term.modes.applicationCursorKeysMode;
      if (m !== state.appCursor) {
        state.appCursor = m;
        post({ t: 'modes', appCursor: m });
      }
    }

    // --- App to page -----------------------------------------------------------------------

    function recv(raw) {
      var m;
      try {
        m = typeof raw === 'string' ? JSON.parse(raw) : null;
      } catch (e) {
        return;
      }
      if (!m || typeof m !== 'object') return;
      switch (m.t) {
        case 'out': {
          var bytes = decodeBase64(m.b64);
          if (!bytes) return;
          term.write(bytes, function () {
            checkModes();
            scheduleClip();
          });
          return;
        }
        case 'size':
          if (!isDim(m.cols) || !isDim(m.rows)) return;
          state.size = { cols: m.cols, rows: m.rows };
          applyGrid();
          return;
        case 'measure':
          if (!Number.isSafeInteger(m.request) || m.request <= 0) return;
          measureRequest = m.request;
          refit();
          return;
        case 'display':
          if ((m.fontSize !== BASE && m.fontSize !== 16 && m.fontSize !== 19) || typeof m.fitWidth !== 'boolean') return;
          if (m.fontSize === state.fontSize && m.fitWidth === state.fitWidth) return;
          state.fontSize = m.fontSize;
          state.fitWidth = m.fitWidth;
          applyDisplay();
          return;
        case 'history':
          historyAction(m.action);
          return;
        case 'typing':
          if (typeof m.active !== 'boolean') return;
          typing = m.active;
          if (typing) {
            // Focus and each accepted native insertion resume following input.
            observePan();
            resumeLive(term.buffer.active);
            followInputColumn = true;
          }
          scheduleClip();
          return;
        case 'theme':
          if (!/^#[0-9a-f]{6}$/i.test(m.background) || !/^#[0-9a-f]{6}$/i.test(m.foreground) || !/^#[0-9a-f]{6}$/i.test(m.cursor)) return;
          term.options.theme = { background: m.background, foreground: m.foreground, cursor: m.cursor };
          wrap.style.backgroundColor = m.background;
          host.style.backgroundColor = m.background;
          if (wrap.ownerDocument) wrap.ownerDocument.body.style.backgroundColor = m.background;
          return;
        case 'reset':
          term.reset();
          startLiveView();
          checkModes();
          return;
        default:
          return;
      }
    }

    // --- Start -----------------------------------------------------------------------------

    post({ t: 'ready' });
    // The cell size may not be known at once; try again a few times.
    var tries = 0;
    (function first() {
      if (!refit() && tries++ < 20) win.setTimeout(first, 50);
    })();
    checkModes();
    reportHistory(term.buffer.active, 0, 0);

    var onResize = function () { refit(); };
    if (win.addEventListener) win.addEventListener('resize', onResize);
    if (win.ResizeObserver) new win.ResizeObserver(onResize).observe(wrap);

    return {
      recv: recv,
      term: term,
      state: state,
      refit: refit,
    };
  }

  var api = {
    createPage: createPage,
    decodeBase64: decodeBase64,
    BASE: BASE,
    TAP_SLOP: TAP_SLOP,
    TAP_MS: TAP_MS,
    BLOCKED_MODES: BLOCKED_MODES,
  };

  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  } else if (typeof window !== 'undefined' && window.Terminal) {
    var page = createPage({
      Terminal: window.Terminal,
      FitAddon: window.FitAddon && window.FitAddon.FitAddon,
      wrap: document.getElementById('wrap'),
      host: document.getElementById('term'),
      window: window,
      post: function (m) {
        if (window.ReactNativeWebView) window.ReactNativeWebView.postMessage(JSON.stringify(m));
      },
    });
    window.ottiriRecv = page.recv;
  }
})();
