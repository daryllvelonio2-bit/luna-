//! Self-contained bridge script injected into proxied HTML documents for native
//! 60–144 FPS live iframe browsing, element/region capture, and visual DOM editing.
//!
//! Communicates with `BrowserPanel.tsx` strictly through `window.postMessage`
//! authenticated with a per-session random bridge token so cross-origin preview
//! frames never need relaxed browser security policies.

const BRIDGE_JS_TEMPLATE: &str = r##"(function(){
  if (window.__lunaBridgeInstalled) return;
  window.__lunaBridgeInstalled = true;

  var UPSTREAM_ORIGIN = __LUNA_UPSTREAM_ORIGIN__;
  var PROXY_ORIGIN = __LUNA_PROXY_ORIGIN__;
  var BRIDGE_TOKEN = __LUNA_BRIDGE_TOKEN__;
  var EDITOR_ATTR = 'data-luna-editor-ui';
  var HIDDEN_ATTR = 'data-luna-hidden-original';
  var STYLE_ID = '__luna_bridge_styles';
  var DRAG_THRESHOLD_PX = 4;
  var MAX_OUTER_HTML_CHARS = 1600;
  var MAX_TEXT_CHARS = 220;
  var MAX_PATH_DEPTH = 6;
  var MAX_SELECTOR_DEPTH = 8;

  var TRACKED_PROPS = [
    'display', 'position', 'top', 'left', 'right', 'bottom', 'transform',
    'width', 'height', 'minWidth', 'minHeight', 'maxWidth', 'maxHeight',
    'margin', 'marginTop', 'marginRight', 'marginBottom', 'marginLeft',
    'padding', 'paddingTop', 'paddingRight', 'paddingBottom', 'paddingLeft',
    'gap', 'rowGap', 'columnGap', 'flexDirection', 'justifyContent', 'alignItems',
    'fontSize', 'fontWeight', 'fontStyle', 'textDecoration', 'fontFamily', 'textAlign',
    'lineHeight', 'color', 'backgroundColor',
    'border', 'borderRadius', 'opacity', 'visibility', 'zIndex'
  ];

  var CACHE_KEY = '__luna_bridge_cache_v1';
  var CACHE_MAX_INPUTS = 40;
  var CACHE_DEBOUNCE_MS = 180;
  var inputCacheTimer = 0;

  var mode = 'browse';
  var hoverEl = null;
  var selectedEl = null;
  var selectedSelector = null;
  var editingEl = null;
  var editingPrevText = '';
  var taskMarkers = [];
  var cursorHopTimer = 0;
  var cursorHopIdx = 0;
  var markerRaf = 0;
  var changes = [];
  var undoStack = [];
  var redoStack = [];
  var hoverRaf = 0;
  var pendingHoverPt = null;
  var dragState = null;
  var regionState = null;
  var dragRaf = 0;
  var pendingDragPt = null;
  var lastMetaUrl = '';
  var lastMetaTitle = '';
  var restoring = false;

  function realUrl(href) {
    try {
      var u = new URL(href || location.href);
      if (u.origin === PROXY_ORIGIN) {
        return UPSTREAM_ORIGIN + u.pathname + u.search + u.hash;
      }
      return u.toString();
    } catch (_) {
      return String(href || location.href);
    }
  }

  function isUpstreamEquivalent(urlObj) {
    try {
      var up = new URL(UPSTREAM_ORIGIN);
      if (urlObj.origin === up.origin) return true;
      var samePort = (urlObj.port || (urlObj.protocol === 'https:' ? '443' : '80')) ===
        (up.port || (up.protocol === 'https:' ? '443' : '80'));
      var loopback = function(h) { return h === 'localhost' || h === '127.0.0.1' || h === '[::1]'; };
      return samePort && urlObj.protocol === up.protocol && loopback(urlObj.hostname) && loopback(up.hostname);
    } catch (_) {
      return false;
    }
  }

  function post(type, payload) {
    try {
      var msg = Object.assign({ __lunaBridge: true, token: BRIDGE_TOKEN, type: type }, payload || {});
      window.parent.postMessage(msg, '*');
    } catch (_) {}
  }

  function postMeta(force) {
    var u = realUrl(location.href);
    var t = document.title || '';
    if (!force && u === lastMetaUrl && t === lastMetaTitle) return;
    lastMetaUrl = u;
    lastMetaTitle = t;
    post('meta', {
      url: u,
      title: t,
      changes_count: changes.length,
      viewport: { width: window.innerWidth, height: window.innerHeight }
    });
  }

  function ensureStyles() {
    if (document.getElementById(STYLE_ID)) return;
    var style = document.createElement('style');
    style.id = STYLE_ID;
    style.setAttribute(EDITOR_ATTR, '1');
    style.textContent =
      '[' + HIDDEN_ATTR + ']{opacity:0.22!important;outline:1.5px dashed rgba(255,116,72,0.85)!important;outline-offset:-1px!important;filter:grayscale(1)!important;}' +
      '[data-luna-inline-editing="1"]{outline:2px solid #4c8bf5!important;outline-offset:2px!important;border-radius:3px!important;cursor:text!important;min-width:12px!important;}' +
      '#__luna_hover_box{position:fixed;pointer-events:none;z-index:2147483644;border:1.5px dashed rgba(99,102,241,0.9);background:rgba(99,102,241,0.08);border-radius:3px;box-sizing:border-box;display:none;will-change:transform,width,height;}' +
      '#__luna_select_box{position:fixed;pointer-events:none;z-index:2147483645;border:2px solid #ff7448;border-radius:3px;box-shadow:0 0 0 1px rgba(0,0,0,0.45);box-sizing:border-box;display:none;will-change:transform,width,height;}' +
      '#__luna_badge{position:fixed;pointer-events:none;z-index:2147483647;background:#ff7448;color:#0b0c0f;font:600 11px/1.2 ui-monospace,SFMono-Regular,Menlo,monospace;padding:2px 6px;border-radius:3px;white-space:nowrap;box-shadow:0 2px 6px rgba(0,0,0,0.35);display:none;}' +
      '#__luna_region_shield{position:fixed;inset:0;z-index:2147483643;cursor:crosshair;display:none;background:transparent;}' +
      '#__luna_region_rect{position:fixed;pointer-events:none;z-index:2147483646;border:2px solid #6366f1;background:rgba(99,102,241,0.16);box-sizing:border-box;display:none;}' +
      '#__luna_markers_layer{position:fixed;inset:0;pointer-events:none;z-index:2147483641;overflow:hidden;}' +
      '.__luna_marker{position:fixed;left:0;top:0;box-sizing:border-box;border-radius:5px;pointer-events:none;will-change:transform,opacity;transition:opacity 0.28s ease;}' +
      '.__luna_marker.queued{border:1.5px dashed rgba(245,158,11,0.92);background:rgba(245,158,11,0.06);}' +
      '.__luna_marker.working{border:2px solid #6366f1;background:rgba(99,102,241,0.09);animation:lunaMarkerPulse 1.4s ease-in-out infinite;}' +
      '.__luna_marker.done{border:1.5px solid #22c55e;background:rgba(34,197,94,0.08);}' +
      '.__luna_marker_num{position:absolute;top:-11px;left:-1px;min-width:18px;height:18px;padding:0 5px;border-radius:999px;font:700 10px/18px ui-monospace,SFMono-Regular,Menlo,monospace;text-align:center;color:#0b0c0f;box-shadow:0 2px 6px rgba(0,0,0,0.35);}' +
      '.__luna_marker.queued .__luna_marker_num{background:#f59e0b;}' +
      '.__luna_marker.working .__luna_marker_num{background:#6366f1;color:#fff;}' +
      '.__luna_marker.done .__luna_marker_num{background:#22c55e;color:#0b0c0f;}' +
      '#__luna_agent_cursor{position:fixed;left:0;top:0;pointer-events:none;z-index:2147483647;opacity:0;will-change:transform,opacity;transition:transform 0.72s cubic-bezier(0.22,1,0.36,1),opacity 0.22s ease;}' +
      '#__luna_agent_cursor.show{opacity:1;}' +
      '#__luna_agent_cursor_inner{display:inline-flex;align-items:flex-start;gap:2px;animation:lunaCursorBob 1.3s ease-in-out infinite;}' +
      '.__luna_cursor_tag{margin-top:11px;margin-left:-2px;padding:2px 7px;border-radius:999px;background:#6366f1;color:#fff;font:600 10px/1.2 ui-sans-serif,system-ui,sans-serif;box-shadow:0 4px 12px rgba(0,0,0,0.4);white-space:nowrap;}' +
      '@keyframes lunaMarkerPulse{0%,100%{opacity:1;}50%{opacity:0.5;}}' +
      '@keyframes lunaCursorBob{0%,100%{transform:translateY(0);}50%{transform:translateY(-4px);}}';
    (document.head || document.documentElement).appendChild(style);
  }

  function ensureEl(id, tag) {
    ensureStyles();
    var node = document.getElementById(id);
    if (!node) {
      node = document.createElement(tag || 'div');
      node.id = id;
      node.setAttribute(EDITOR_ATTR, '1');
      (document.documentElement || document.body).appendChild(node);
    }
    return node;
  }

  function isEditorUi(el) {
    return !el || el.nodeType !== 1 || el.hasAttribute(EDITOR_ATTR) || !!(el.closest && el.closest('[' + EDITOR_ATTR + ']'));
  }

  function cssEscape(str) {
    if (window.CSS && typeof window.CSS.escape === 'function') return window.CSS.escape(str);
    return String(str).replace(/[^a-zA-Z0-9_-]/g, '\\$&');
  }

  function uniqueSelector(el) {
    if (!el || el.nodeType !== 1) return '';
    if (el.id) {
      var byId = '#' + cssEscape(el.id);
      try { if (document.querySelectorAll(byId).length === 1) return byId; } catch (_) {}
    }
    var testId = el.getAttribute('data-testid') || el.getAttribute('data-test');
    if (testId) {
      var byTest = '[data-testid="' + cssEscape(testId) + '"]';
      try { if (document.querySelectorAll(byTest).length === 1) return byTest; } catch (_) {}
    }
    var parts = [];
    var cur = el;
    var depth = 0;
    while (cur && cur.nodeType === 1 && cur !== document.documentElement && depth < MAX_SELECTOR_DEPTH) {
      var seg = cur.tagName.toLowerCase();
      if (cur.id) {
        parts.unshift(seg + '#' + cssEscape(cur.id));
        break;
      }
      var cls = Array.from(cur.classList || [])
        .filter(function(c) { return c && c.length <= 40 && !/^(hover|active|focus)/.test(c); })
        .slice(0, 2);
      if (cls.length) seg += '.' + cls.map(cssEscape).join('.');
      var parent = cur.parentElement;
      if (parent) {
        var same = Array.from(parent.children).filter(function(ch) { return ch.tagName === cur.tagName; });
        if (same.length > 1) seg += ':nth-of-type(' + (same.indexOf(cur) + 1) + ')';
      }
      parts.unshift(seg);
      var joined = parts.join(' > ');
      try { if (document.querySelectorAll(joined).length === 1) return joined; } catch (_) {}
      cur = parent;
      depth++;
    }
    return parts.join(' > ');
  }

  function domPath(el) {
    var out = [];
    var cur = el;
    var depth = 0;
    while (cur && cur.nodeType === 1 && cur !== document.documentElement && depth < MAX_PATH_DEPTH) {
      var label = cur.tagName.toLowerCase();
      if (cur.id) label += '#' + cur.id;
      else if (cur.classList && cur.classList.length) label += '.' + Array.from(cur.classList).slice(0, 2).join('.');
      out.unshift(label);
      cur = cur.parentElement;
      depth++;
    }
    return out.join(' > ');
  }

  function pickElement(x, y) {
    var el = document.elementFromPoint(x, y);
    if (isEditorUi(el)) {
      var stack = document.elementsFromPoint ? document.elementsFromPoint(x, y) : [];
      el = stack.find(function(item) { return !isEditorUi(item); }) || null;
    }
    if (el === document.documentElement) el = document.body;
    return el;
  }

  function describeElement(el) {
    if (!el || el.nodeType !== 1) return null;
    var r = el.getBoundingClientRect();
    var cs = window.getComputedStyle(el);
    var parent = el.parentElement;
    var pcs = parent ? window.getComputedStyle(parent) : null;
    var styles = {};
    for (var i = 0; i < TRACKED_PROPS.length; i++) {
      var prop = TRACKED_PROPS[i];
      var v = cs[prop];
      if (v && v !== 'none' && v !== 'normal' && v !== 'auto') styles[prop] = v;
    }
    var textRaw = (el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim();
    var siblings = parent ? Array.from(parent.children).filter(function(c) { return !isEditorUi(c); }) : [];
    var siblingIndex = parent ? siblings.indexOf(el) : 0;
    var siblingCount = parent ? siblings.length : 1;
    var hasDirectText = Array.from(el.childNodes).some(function(n) { return n.nodeType === 3 && n.nodeValue && n.nodeValue.trim().length > 0; });
    var outerHtml = null;
    try {
      var clone = el.cloneNode(true);
      if (clone.nodeType === 1) {
        clone.removeAttribute(HIDDEN_ATTR);
        clone.removeAttribute(EDITOR_ATTR);
        var marked = clone.querySelectorAll ? clone.querySelectorAll('[' + HIDDEN_ATTR + '],[' + EDITOR_ATTR + ']') : [];
        for (var j = 0; j < marked.length; j++) {
          marked[j].removeAttribute(HIDDEN_ATTR);
          marked[j].removeAttribute(EDITOR_ATTR);
        }
        var raw = clone.outerHTML || '';
        outerHtml = raw.length > MAX_OUTER_HTML_CHARS ? raw.slice(0, MAX_OUTER_HTML_CHARS) + '<!-- truncated -->' : raw;
      }
    } catch (_) {}
    return {
      tag: el.tagName.toLowerCase(),
      id: el.id || null,
      classes: Array.from(el.classList || []),
      selector: uniqueSelector(el),
      dom_path: domPath(el),
      text: textRaw.slice(0, MAX_TEXT_CHARS),
      editable_text: hasDirectText && el.children.length === 0 ? textRaw : (el.children.length === 0 ? textRaw : null),
      role: el.getAttribute('role') || null,
      aria_label: el.getAttribute('aria-label') || null,
      href: el.getAttribute('href') || null,
      src: el.getAttribute('src') || null,
      outer_html: outerHtml,
      rect: {
        x: Math.max(0, Math.round(r.left)),
        y: Math.max(0, Math.round(r.top)),
        width: Math.max(1, Math.round(r.width)),
        height: Math.max(1, Math.round(r.height))
      },
      viewport: { width: window.innerWidth, height: window.innerHeight },
      styles: styles,
      parent_layout: pcs ? {
        display: pcs.display,
        flex_direction: pcs.flexDirection,
        gap: pcs.gap,
        align_items: pcs.alignItems,
        justify_content: pcs.justifyContent,
        sibling_index: siblingIndex,
        sibling_count: siblingCount
      } : null,
      hidden: el.hasAttribute(HIDDEN_ATTR)
    };
  }

  function placeBox(boxId, el, showBadge) {
    var box = ensureEl(boxId);
    var badge = document.getElementById('__luna_badge');
    if (showBadge) badge = ensureEl('__luna_badge');
    if (!el || el.nodeType !== 1 || !document.contains(el)) {
      box.style.display = 'none';
      if (badge) badge.style.display = 'none';
      return;
    }
    var r = el.getBoundingClientRect();
    if (
      r.width <= 0 ||
      r.height <= 0 ||
      r.bottom <= 0 ||
      r.top >= window.innerHeight ||
      r.right <= 0 ||
      r.left >= window.innerWidth
    ) {
      box.style.display = 'none';
      if (badge) badge.style.display = 'none';
      return;
    }
    box.style.display = 'block';
    box.style.left = Math.max(0, r.left) + 'px';
    box.style.top = Math.max(0, r.top) + 'px';
    box.style.width = Math.max(2, r.width) + 'px';
    box.style.height = Math.max(2, r.height) + 'px';
    if (showBadge && badge) {
      var cls = el.classList && el.classList.length ? '.' + Array.from(el.classList).slice(0, 2).join('.') : '';
      var id = el.id ? '#' + el.id : '';
      badge.textContent = el.tagName.toLowerCase() + id + cls + ' · ' + Math.round(r.width) + '×' + Math.round(r.height);
      badge.style.display = 'block';
      var top = r.top > 24 ? r.top - 22 : Math.min(window.innerHeight - 22, r.bottom + 4);
      badge.style.left = Math.max(4, Math.min(window.innerWidth - 200, r.left)) + 'px';
      badge.style.top = Math.max(4, top) + 'px';
    } else if (badge) {
      badge.style.display = 'none';
    }
  }

  function ensureMarkersLayer() {
    ensureStyles();
    var layer = document.getElementById('__luna_markers_layer');
    if (!layer) {
      layer = document.createElement('div');
      layer.id = '__luna_markers_layer';
      layer.setAttribute(EDITOR_ATTR, '1');
      (document.documentElement || document.body).appendChild(layer);
    }
    return layer;
  }

  function ensureAgentCursor() {
    ensureStyles();
    var cur = document.getElementById('__luna_agent_cursor');
    if (!cur) {
      cur = document.createElement('div');
      cur.id = '__luna_agent_cursor';
      cur.setAttribute(EDITOR_ATTR, '1');
      cur.innerHTML =
        '<div id="__luna_agent_cursor_inner" data-luna-editor-ui="1">' +
        '<svg width="18" height="18" viewBox="0 0 24 24" fill="#6366f1" stroke="#ffffff" stroke-width="1.8" stroke-linejoin="round" data-luna-editor-ui="1">' +
        '<path d="M4 3l7.2 17 2.6-6.9L20.7 10.5 4 3z" data-luna-editor-ui="1"/></svg>' +
        '<span class="__luna_cursor_tag" data-luna-editor-ui="1">Luna</span></div>';
      (document.documentElement || document.body).appendChild(cur);
    }
    return cur;
  }

  function rectForMarker(m) {
    if (m.selector) {
      var el = resolveElement(m.selector);
      if (el) {
        var r = el.getBoundingClientRect();
        if (r.width > 0 && r.height > 0) {
          return { x: r.left, y: r.top, width: r.width, height: r.height };
        }
      }
    }
    if (m.rect && typeof m.rect.x === 'number') {
      return {
        x: m.rect.x - (window.scrollX - (m.scrollX || 0)),
        y: m.rect.y - (window.scrollY - (m.scrollY || 0)),
        width: Math.max(8, m.rect.width || 40),
        height: Math.max(8, m.rect.height || 24)
      };
    }
    return null;
  }

  function positionAgentCursor() {
    var cur = ensureAgentCursor();
    var working = taskMarkers.filter(function(m) { return m.status === 'working'; });
    if (!working.length) {
      cur.classList.remove('show');
      if (cursorHopTimer) { window.clearInterval(cursorHopTimer); cursorHopTimer = 0; }
      return;
    }
    var target = working[cursorHopIdx % working.length];
    var r = rectForMarker(target);
    if (!r) {
      cur.classList.remove('show');
      return;
    }
    var cx = Math.max(8, Math.min(window.innerWidth - 56, r.x + Math.min(r.width * 0.72, 220)));
    var cy = Math.max(8, Math.min(window.innerHeight - 36, r.y + Math.min(r.height * 0.55, 120)));
    cur.style.transform = 'translate3d(' + Math.round(cx) + 'px,' + Math.round(cy) + 'px,0)';
    cur.classList.add('show');
    if (working.length > 1 && !cursorHopTimer) {
      cursorHopTimer = window.setInterval(function() {
        cursorHopIdx = (cursorHopIdx + 1) % 9999;
        positionAgentCursor();
      }, 2200);
    } else if (working.length <= 1 && cursorHopTimer) {
      window.clearInterval(cursorHopTimer);
      cursorHopTimer = 0;
    }
  }

  function renderMarkers() {
    var layer = ensureMarkersLayer();
    var wanted = {};
    for (var i = 0; i < taskMarkers.length; i++) {
      var m = taskMarkers[i];
      var id = '__luna_m_' + m.id;
      wanted[id] = true;
      var node = document.getElementById(id);
      if (!node) {
        node = document.createElement('div');
        node.id = id;
        node.setAttribute(EDITOR_ATTR, '1');
        var num = document.createElement('span');
        num.className = '__luna_marker_num';
        num.setAttribute(EDITOR_ATTR, '1');
        node.appendChild(num);
        layer.appendChild(node);
      }
      var r = rectForMarker(m);
      if (!r) {
        node.style.opacity = '0';
        continue;
      }
      node.className = '__luna_marker ' + (m.status || 'queued');
      node.style.opacity = '1';
      node.style.width = Math.max(8, Math.round(r.width)) + 'px';
      node.style.height = Math.max(8, Math.round(r.height)) + 'px';
      node.style.transform = 'translate3d(' + Math.round(r.x) + 'px,' + Math.round(r.y) + 'px,0)';
      var badge = node.firstChild;
      if (badge) badge.textContent = m.status === 'done' ? '✓' : String(m.index || (i + 1));
    }
    var children = Array.from(layer.children);
    for (var j = 0; j < children.length; j++) {
      if (!wanted[children[j].id]) layer.removeChild(children[j]);
    }
    positionAgentCursor();
  }

  function scheduleMarkerRender() {
    if (!taskMarkers.length || markerRaf) return;
    markerRaf = window.requestAnimationFrame(function() {
      markerRaf = 0;
      renderMarkers();
    });
  }

  function hideAllOverlays() {
    var ids = ['__luna_hover_box', '__luna_select_box', '__luna_badge', '__luna_region_rect'];
    for (var i = 0; i < ids.length; i++) {
      var n = document.getElementById(ids[i]);
      if (n) n.style.display = 'none';
    }
  }

  function clearSelection() {
    selectedEl = null;
    selectedSelector = null;
    hoverEl = null;
    dragState = null;
    hideAllOverlays();
    sendSnapshot();
  }

  function findMoveChangeIndex(sel) {
    for (var i = changes.length - 1; i >= 0; i--) {
      if (changes[i] && changes[i].kind === 'move' && changes[i].selector === sel) return i;
    }
    return -1;
  }

  function cloneChange(c) {
    if (!c) return null;
    return {
      kind: c.kind,
      selector: c.selector,
      dom_path: c.dom_path,
      summary: c.summary,
      before: Object.assign({}, c.before || {}),
      after: Object.assign({}, c.after || {})
    };
  }

  function recordMove(el, sel, prevDx, prevDy, prevTransform, nextDx, nextDy, nextTransform) {
    var cs = window.getComputedStyle(el);
    var idx = findMoveChangeIndex(sel);
    var prevEntry = idx >= 0 ? cloneChange(changes[idx]) : null;
    var prevEntryIdx = idx;
    var origBefore = prevEntry
      ? prevEntry.before
      : { transform: prevTransform || cs.transform, dx: prevDx, dy: prevDy };
    var origDx = Number(origBefore.dx != null ? origBefore.dx : prevDx);
    var origDy = Number(origBefore.dy != null ? origBefore.dy : prevDy);

    var applyEntry = function(dxVal, dyVal, trVal) {
      var curIdx = findMoveChangeIndex(sel);
      if (dxVal === origDx && dyVal === origDy) {
        if (curIdx >= 0) changes.splice(curIdx, 1);
        return;
      }
      var netDx = dxVal - origDx;
      var netDy = dyVal - origDy;
      var entry = {
        kind: 'move',
        selector: sel,
        dom_path: domPath(el),
        summary: 'Move ' + el.tagName.toLowerCase() + ' to (' + (netDx >= 0 ? '+' : '') + netDx + 'px, ' + (netDy >= 0 ? '+' : '') + netDy + 'px)',
        before: Object.assign({}, origBefore),
        after: { transform: trVal, dx: dxVal, dy: dyVal }
      };
      if (curIdx >= 0) changes[curIdx] = entry;
      else changes.push(entry);
    };

    var restoreEntry = function(snapEntry, snapIdx) {
      var curIdx = findMoveChangeIndex(sel);
      if (snapEntry) {
        if (curIdx >= 0) changes[curIdx] = cloneChange(snapEntry);
        else changes.splice(Math.min(Math.max(0, snapIdx), changes.length), 0, cloneChange(snapEntry));
      } else if (curIdx >= 0) {
        changes.splice(curIdx, 1);
      }
    };

    applyEntry(nextDx, nextDy, nextTransform);
    redoStack = [];
    undoStack.push({
      customChanges: true,
      undo: function() {
        el._lunaDx = prevDx;
        el._lunaDy = prevDy;
        el.style.transform = prevTransform;
        restoreEntry(prevEntry, prevEntryIdx);
      },
      redo: function() {
        el._lunaDx = nextDx;
        el._lunaDy = nextDy;
        el.style.transform = nextTransform;
        applyEntry(nextDx, nextDy, nextTransform);
      }
    });
  }

  function updateRegionShield() {
    var shield = ensureEl('__luna_region_shield');
    shield.style.display = mode === 'capture-region' ? 'block' : 'none';
  }

  function camelToKebab(prop) {
    return prop.replace(/[A-Z]/g, function(m) { return '-' + m.toLowerCase(); });
  }

  function resolveElement(selector) {
    if (selector) {
      try {
        var el = document.querySelector(selector);
        if (el && !isEditorUi(el)) return el;
      } catch (_) {}
    }
    return selectedEl;
  }

  function snapshot() {
    return {
      url: realUrl(location.href),
      title: document.title || '',
      scrollX: Math.round(window.scrollX || 0),
      scrollY: Math.round(window.scrollY || 0),
      viewport: { width: window.innerWidth, height: window.innerHeight },
      element: selectedEl && document.contains(selectedEl) ? describeElement(selectedEl) : null,
      changes: changes.map(function(c) { return Object.assign({}, c); })
    };
  }

  function sendSnapshot() {
    post('snapshot', snapshot());
  }

  function cacheKeyForPage() {
    try {
      var u = new URL(realUrl(location.href));
      return u.origin + u.pathname;
    } catch (_) {
      return realUrl(location.href);
    }
  }

  function collectInputDrafts() {
    var drafts = [];
    var fields = document.querySelectorAll('input, textarea, [contenteditable="true"], [contenteditable=""]');
    var count = 0;
    for (var i = 0; i < fields.length && count < CACHE_MAX_INPUTS; i++) {
      var f = fields[i];
      if (isEditorUi(f)) continue;
      var tag = f.tagName.toLowerCase();
      var type = (f.getAttribute('type') || '').toLowerCase();
      if (tag === 'input' && (type === 'password' || type === 'hidden' || type === 'file' || type === 'submit' || type === 'button')) {
        continue;
      }
      var sel = uniqueSelector(f);
      if (!sel) continue;
      var isCE = tag !== 'input' && tag !== 'textarea';
      var val = isCE ? (f.innerHTML || '') : String(f.value || '');
      if (!val && document.activeElement !== f) continue;
      var item = {
        selector: sel,
        ce: isCE,
        value: val,
        focused: document.activeElement === f
      };
      if (!isCE && typeof f.selectionStart === 'number') {
        item.selStart = f.selectionStart;
        item.selEnd = typeof f.selectionEnd === 'number' ? f.selectionEnd : f.selectionStart;
      }
      drafts.push(item);
      count++;
    }
    return drafts;
  }

  function saveCache() {
    if (restoring) return;
    try {
      var payload = {
        pageKey: cacheKeyForPage(),
        mode: mode,
        selectedSelector: selectedEl && document.contains(selectedEl) ? uniqueSelector(selectedEl) : selectedSelector,
        changes: changes.map(function(c) { return Object.assign({}, c); }),
        scrollX: Math.round(window.scrollX || 0),
        scrollY: Math.round(window.scrollY || 0),
        inputs: collectInputDrafts(),
        savedAt: Date.now()
      };
      sessionStorage.setItem(CACHE_KEY, JSON.stringify(payload));
    } catch (_) {}
  }

  function clearCache() {
    try { sessionStorage.removeItem(CACHE_KEY); } catch (_) {}
  }

  function replayChange(ch) {
    if (!ch || !ch.selector) return false;
    var el = resolveElement(ch.selector);
    if (!el) return false;
    var kind = ch.kind;
    var after = ch.after || {};
    var before = ch.before || {};
    if (kind === 'move') {
      var prevTransform = el.style.transform;
      var prevDx = el._lunaDx || 0;
      var prevDy = el._lunaDy || 0;
      var nextDx = Number(after.dx != null ? after.dx : prevDx);
      var nextDy = Number(after.dy != null ? after.dy : prevDy);
      el._lunaDx = nextDx;
      el._lunaDy = nextDy;
      el.style.transform = after.transform || ('translate(' + nextDx + 'px, ' + nextDy + 'px)');
      undoStack.push({
        undo: function() { el._lunaDx = prevDx; el._lunaDy = prevDy; el.style.transform = prevTransform; },
        redo: function() { el._lunaDx = nextDx; el._lunaDy = nextDy; el.style.transform = 'translate(' + nextDx + 'px, ' + nextDy + 'px)'; }
      });
      return true;
    }
    if (kind === 'resize') {
      var prevW = el.style.width;
      var prevH = el.style.height;
      if (after.width) el.style.width = String(after.width);
      if (after.height) el.style.height = String(after.height);
      var nextW = el.style.width;
      var nextH = el.style.height;
      undoStack.push({
        undo: function() { el.style.width = prevW; el.style.height = prevH; },
        redo: function() { el.style.width = nextW; el.style.height = nextH; }
      });
      return true;
    }
    if (kind === 'style') {
      var keys = Object.keys(after);
      if (!keys.length) return false;
      var prop = keys[0];
      if (TRACKED_PROPS.indexOf(prop) === -1) return false;
      var prevInline = el.style[prop];
      var nextVal = String(after[prop] || '');
      el.style[prop] = nextVal;
      undoStack.push({
        undo: function() { el.style[prop] = prevInline; },
        redo: function() { el.style[prop] = nextVal; }
      });
      return true;
    }
    if (kind === 'text') {
      var prevText = el.textContent || '';
      var nextText = String(after.text != null ? after.text : '');
      el.textContent = nextText;
      undoStack.push({
        undo: function() { el.textContent = prevText; },
        redo: function() { el.textContent = nextText; }
      });
      return true;
    }
    if (kind === 'visibility') {
      var wasHidden = Boolean(before.hidden);
      var nextHidden = Boolean(after.hidden);
      if (nextHidden) el.setAttribute(HIDDEN_ATTR, '1');
      else el.removeAttribute(HIDDEN_ATTR);
      undoStack.push({
        undo: function() { if (wasHidden) el.setAttribute(HIDDEN_ATTR, '1'); else el.removeAttribute(HIDDEN_ATTR); },
        redo: function() { if (nextHidden) el.setAttribute(HIDDEN_ATTR, '1'); else el.removeAttribute(HIDDEN_ATTR); }
      });
      return true;
    }
    if (kind === 'delete') {
      var delParent = el.parentNode;
      if (!delParent) return false;
      var delNext = el.nextSibling;
      delParent.removeChild(el);
      undoStack.push({
        undo: function() { delParent.insertBefore(el, delNext); },
        redo: function() { if (el.parentNode) el.parentNode.removeChild(el); }
      });
      return true;
    }
    if (kind === 'reorder') {
      var parent = el.parentElement;
      if (!parent) return false;
      var siblings = Array.from(parent.children).filter(function(c) { return !isEditorUi(c); });
      var toIdx = Number(after.sibling_index);
      var fromIdx = siblings.indexOf(el);
      if (!isNaN(toIdx) && fromIdx !== -1 && toIdx >= 0 && toIdx < siblings.length && toIdx !== fromIdx) {
        var prevNext = el.nextSibling;
        if (toIdx < fromIdx) parent.insertBefore(el, siblings[toIdx]);
        else parent.insertBefore(el, siblings[toIdx].nextSibling);
        undoStack.push({
          undo: function() { parent.insertBefore(el, prevNext); },
          redo: function() {
            var sibs = Array.from(parent.children).filter(function(c) { return !isEditorUi(c) && c !== el; });
            if (toIdx >= sibs.length) parent.appendChild(el);
            else parent.insertBefore(el, sibs[toIdx]);
          }
        });
      }
      return true;
    }
    return false;
  }

  var pendingReplay = [];

  function restoreCache(isRetry) {
    var raw = null;
    try { raw = sessionStorage.getItem(CACHE_KEY); } catch (_) { return false; }
    if (!raw) return false;
    var cached = null;
    try { cached = JSON.parse(raw); } catch (_) { return false; }
    if (!cached || cached.pageKey !== cacheKeyForPage()) return false;
    restoring = true;
    var missed = [];
    try {
      if (!isRetry && Array.isArray(cached.changes) && cached.changes.length > 0 && changes.length === 0) {
        changes = cached.changes.slice();
        undoStack = [];
        for (var i = 0; i < changes.length; i++) {
          if (!replayChange(changes[i])) missed.push(changes[i]);
        }
        pendingReplay = missed;
      } else if (isRetry && pendingReplay.length > 0) {
        for (var r = 0; r < pendingReplay.length; r++) {
          if (!replayChange(pendingReplay[r])) missed.push(pendingReplay[r]);
        }
        pendingReplay = missed;
      }
      if (cached.mode) {
        mode = cached.mode;
        updateRegionShield();
      }
      if (cached.selectedSelector) {
        var found = resolveElement(cached.selectedSelector);
        if (found) {
          selectedEl = found;
          selectedSelector = cached.selectedSelector;
          if (mode === 'edit') placeBox('__luna_select_box', found, true);
        }
      }
      if (Array.isArray(cached.inputs)) {
        for (var j = 0; j < cached.inputs.length; j++) {
          var d = cached.inputs[j];
          var f = resolveElement(d.selector);
          if (!f) continue;
          if (d.ce) {
            if (f.innerHTML !== d.value) f.innerHTML = d.value;
          } else {
            var currentVal = String(f.value || '');
            if (currentVal !== d.value) {
              var proto = f.tagName === 'TEXTAREA' ? window.HTMLTextAreaElement.prototype : window.HTMLInputElement.prototype;
              var desc = proto ? Object.getOwnPropertyDescriptor(proto, 'value') : null;
              if (desc && desc.set) desc.set.call(f, d.value);
              else f.value = d.value;
              try { f.dispatchEvent(new Event('input', { bubbles: true })); } catch (_) {}
            }
          }
          if (d.focused) {
            try { f.focus({ preventScroll: true }); } catch (_) {}
            if (!d.ce && typeof d.selStart === 'number' && typeof f.setSelectionRange === 'function') {
              try { f.setSelectionRange(d.selStart, d.selEnd); } catch (_) {}
            }
          }
        }
      }
      if (typeof cached.scrollX === 'number' || typeof cached.scrollY === 'number') {
        try { window.scrollTo(cached.scrollX || 0, cached.scrollY || 0); } catch (_) {}
      }
    } finally {
      restoring = false;
    }
    post('snapshot', snapshot());
    return true;
  }

  function commitInlineEdit() {
    if (!editingEl) return;
    var el = editingEl;
    var prevText = editingPrevText;
    editingEl = null;
    editingPrevText = '';
    el.removeAttribute('contenteditable');
    el.removeAttribute('data-luna-inline-editing');
    var nextText = el.textContent || '';
    if (nextText !== prevText) {
      var sel = uniqueSelector(el);
      redoStack = [];
      undoStack.push({
        undo: function() { el.textContent = prevText; },
        redo: function() { el.textContent = nextText; }
      });
      changes.push({
        kind: 'text', selector: sel, dom_path: domPath(el),
        summary: 'Change text on ' + el.tagName.toLowerCase() + ': "' + prevText.trim().slice(0, 60) + '" → "' + nextText.trim().slice(0, 60) + '"',
        before: { text: prevText }, after: { text: nextText }
      });
      saveCache();
    }
    if (mode === 'edit' && selectedEl && document.contains(selectedEl)) {
      placeBox('__luna_select_box', selectedEl, false);
    }
    sendSnapshot();
  }

  function startInlineEdit(el) {
    if (!el || el.nodeType !== 1 || isEditorUi(el)) return;
    if (editingEl === el) return;
    commitInlineEdit();
    selectedEl = el;
    selectedSelector = uniqueSelector(el);
    editingEl = el;
    editingPrevText = el.textContent || '';
    hideAllOverlays();
    el.setAttribute('data-luna-inline-editing', '1');
    el.setAttribute('contenteditable', 'true');
    try {
      el.focus({ preventScroll: true });
      var range = document.createRange();
      range.selectNodeContents(el);
      range.collapse(false);
      var sel = window.getSelection();
      if (sel) { sel.removeAllRanges(); sel.addRange(range); }
    } catch (_) {}
    sendSnapshot();
  }

  function applyEdit(payload) {
    var action = payload.action;
    if (action === 'undo') {
      var entry = undoStack.pop();
      if (entry) {
        var poppedChange = entry.customChanges ? null : changes.pop();
        entry.undo();
        if (entry.redo && (entry.customChanges || poppedChange)) {
          redoStack.push({ undo: entry.undo, redo: entry.redo, change: poppedChange, customChanges: entry.customChanges });
        }
      }
      if (mode === 'edit' && selectedEl && document.contains(selectedEl)) {
        placeBox('__luna_select_box', selectedEl, false);
      } else {
        hideAllOverlays();
      }
      saveCache();
      sendSnapshot();
      return;
    }
    if (action === 'redo') {
      var redone = redoStack.pop();
      if (redone) {
        redone.redo();
        undoStack.push({ undo: redone.undo, redo: redone.redo, customChanges: redone.customChanges });
        if (!redone.customChanges && redone.change) changes.push(redone.change);
      }
      if (mode === 'edit' && selectedEl && document.contains(selectedEl)) {
        placeBox('__luna_select_box', selectedEl, false);
      } else {
        hideAllOverlays();
      }
      saveCache();
      sendSnapshot();
      return;
    }
    if (action === 'reset') {
      while (undoStack.length) undoStack.pop().undo();
      redoStack = [];
      changes = [];
      clearCache();
      placeBox('__luna_select_box', selectedEl, false);
      sendSnapshot();
      return;
    }
    var el = resolveElement(payload.selector);
    if (!el) {
      post('error', { message: 'No element selected.' });
      return;
    }
    redoStack = [];
    selectedEl = el;
    selectedSelector = uniqueSelector(el);
    var sel = selectedSelector;
    var cs = window.getComputedStyle(el);

    if (action === 'move') {
      var dx = Math.round(Number(payload.dx) || 0);
      var dy = Math.round(Number(payload.dy) || 0);
      var prevTransform = el.style.transform;
      var prevDx = el._lunaDx || 0;
      var prevDy = el._lunaDy || 0;
      var nextDx = prevDx + dx;
      var nextDy = prevDy + dy;
      var nextTransform = 'translate(' + nextDx + 'px, ' + nextDy + 'px)';
      el._lunaDx = nextDx;
      el._lunaDy = nextDy;
      el.style.transform = nextTransform;
      recordMove(el, sel, prevDx, prevDy, prevTransform, nextDx, nextDy, nextTransform);
    } else if (action === 'delete') {
      var delParent = el.parentNode;
      if (!delParent || el === document.body || el === document.documentElement) return;
      var delNext = el.nextSibling;
      var delSummary = 'Delete ' + el.tagName.toLowerCase() + ' (' + sel + ')';
      var delPath = domPath(el);
      delParent.removeChild(el);
      undoStack.push({
        undo: function() { delParent.insertBefore(el, delNext); },
        redo: function() { if (el.parentNode) el.parentNode.removeChild(el); }
      });
      changes.push({
        kind: 'delete', selector: sel, dom_path: delPath,
        summary: delSummary,
        before: { deleted: false }, after: { deleted: true }
      });
      selectedEl = null;
      selectedSelector = null;
      hideAllOverlays();
      saveCache();
      sendSnapshot();
      return;
    } else if (action === 'resize') {
      var prevW = el.style.width;
      var prevH = el.style.height;
      var beforeRect = el.getBoundingClientRect();
      if (payload.width != null && Number(payload.width) > 0) el.style.width = Math.round(Number(payload.width)) + 'px';
      if (payload.height != null && Number(payload.height) > 0) el.style.height = Math.round(Number(payload.height)) + 'px';
      var nextW = el.style.width;
      var nextH = el.style.height;
      undoStack.push({
        undo: function() { el.style.width = prevW; el.style.height = prevH; },
        redo: function() { el.style.width = nextW; el.style.height = nextH; }
      });
      changes.push({
        kind: 'resize', selector: sel, dom_path: domPath(el),
        summary: 'Resize ' + el.tagName.toLowerCase() + ' from ' + Math.round(beforeRect.width) + '×' + Math.round(beforeRect.height) + ' to ' + (el.style.width || Math.round(beforeRect.width) + 'px') + '×' + (el.style.height || Math.round(beforeRect.height) + 'px'),
        before: { width: Math.round(beforeRect.width) + 'px', height: Math.round(beforeRect.height) + 'px' },
        after: { width: el.style.width || Math.round(beforeRect.width) + 'px', height: el.style.height || Math.round(beforeRect.height) + 'px' }
      });
    } else if (action === 'reorder') {
      var parent = el.parentElement;
      if (!parent) return;
      var siblings = Array.from(parent.children).filter(function(c) { return !isEditorUi(c); });
      var fromIdx = siblings.indexOf(el);
      var delta = Number(payload.delta) < 0 ? -1 : 1;
      var toIdx = Math.max(0, Math.min(siblings.length - 1, fromIdx + delta));
      if (toIdx !== fromIdx) {
        var prevNext = el.nextSibling;
        if (delta < 0) parent.insertBefore(el, siblings[toIdx]);
        else parent.insertBefore(el, siblings[toIdx].nextSibling);
        undoStack.push({
          undo: function() { parent.insertBefore(el, prevNext); },
          redo: function() {
            var sibs = Array.from(parent.children).filter(function(c) { return !isEditorUi(c) && c !== el; });
            if (toIdx >= sibs.length) parent.appendChild(el);
            else parent.insertBefore(el, sibs[toIdx]);
          }
        });
        changes.push({
          kind: 'reorder', selector: sel, dom_path: domPath(el),
          summary: 'Reorder ' + el.tagName.toLowerCase() + ' among siblings: position ' + (fromIdx + 1) + ' → ' + (toIdx + 1) + ' of ' + siblings.length,
          before: { sibling_index: fromIdx },
          after: { sibling_index: toIdx }
        });
      }
    } else if (action === 'style') {
      var prop = String(payload.prop || '').trim();
      var value = String(payload.value || '').trim();
      if (TRACKED_PROPS.indexOf(prop) === -1) return;
      var prevInline = el.style[prop];
      var prevComputed = cs[prop];
      el.style[prop] = value;
      undoStack.push({
        undo: function() { el.style[prop] = prevInline; },
        redo: function() { el.style[prop] = value; }
      });
      var b = {}; b[prop] = prevComputed;
      var a = {}; a[prop] = value;
      changes.push({
        kind: 'style', selector: sel, dom_path: domPath(el),
        summary: 'Set ' + camelToKebab(prop) + ' on ' + el.tagName.toLowerCase() + ': "' + prevComputed + '" → "' + value + '"',
        before: b, after: a
      });
    } else if (action === 'text') {
      var nextText = String(payload.text != null ? payload.text : '');
      var prevText = el.textContent || '';
      el.textContent = nextText;
      undoStack.push({
        undo: function() { el.textContent = prevText; },
        redo: function() { el.textContent = nextText; }
      });
      changes.push({
        kind: 'text', selector: sel, dom_path: domPath(el),
        summary: 'Change text on ' + el.tagName.toLowerCase() + ': "' + prevText.trim().slice(0, 60) + '" → "' + nextText.trim().slice(0, 60) + '"',
        before: { text: prevText }, after: { text: nextText }
      });
    } else if (action === 'toggle_hide') {
      var wasHidden = el.hasAttribute(HIDDEN_ATTR);
      if (wasHidden) el.removeAttribute(HIDDEN_ATTR);
      else el.setAttribute(HIDDEN_ATTR, '1');
      undoStack.push({
        undo: function() { if (wasHidden) el.setAttribute(HIDDEN_ATTR, '1'); else el.removeAttribute(HIDDEN_ATTR); },
        redo: function() { if (wasHidden) el.removeAttribute(HIDDEN_ATTR); else el.setAttribute(HIDDEN_ATTR, '1'); }
      });
      changes.push({
        kind: 'visibility', selector: sel, dom_path: domPath(el),
        summary: (wasHidden ? 'Show ' : 'Hide ') + el.tagName.toLowerCase() + ' (' + sel + ')',
        before: { hidden: wasHidden }, after: { hidden: !wasHidden }
      });
    }
    placeBox('__luna_select_box', el, false);
    saveCache();
    sendSnapshot();
  }

  function flushHover() {
    hoverRaf = 0;
    if (!pendingHoverPt || (mode !== 'capture-element' && mode !== 'edit')) return;
    if (dragState || regionState) return;
    var el = pickElement(pendingHoverPt.x, pendingHoverPt.y);
    pendingHoverPt = null;
    if (el === hoverEl) return;
    hoverEl = el;
    placeBox('__luna_hover_box', el, mode === 'capture-element');
  }

  function flushDrag() {
    dragRaf = 0;
    if (!dragState || !pendingDragPt) return;
    var dx = Math.round(pendingDragPt.x - dragState.startX);
    var dy = Math.round(pendingDragPt.y - dragState.startY);
    if (Math.abs(dx) >= DRAG_THRESHOLD_PX || Math.abs(dy) >= DRAG_THRESHOLD_PX) {
      dragState.moved = true;
      var el = dragState.el;
      el.style.transform = 'translate(' + (dragState.baseDx + dx) + 'px, ' + (dragState.baseDy + dy) + 'px)';
      placeBox('__luna_select_box', el, true);
    }
  }

  document.addEventListener('pointermove', function(e) {
    if (mode === 'browse' || editingEl) return;
    if (regionState) {
      var x = Math.min(regionState.startX, e.clientX);
      var y = Math.min(regionState.startY, e.clientY);
      var w = Math.abs(e.clientX - regionState.startX);
      var h = Math.abs(e.clientY - regionState.startY);
      var rectEl = ensureEl('__luna_region_rect');
      rectEl.style.display = 'block';
      rectEl.style.left = x + 'px';
      rectEl.style.top = y + 'px';
      rectEl.style.width = Math.max(1, w) + 'px';
      rectEl.style.height = Math.max(1, h) + 'px';
      return;
    }
    if (dragState) {
      pendingDragPt = { x: e.clientX, y: e.clientY };
      if (!dragRaf) dragRaf = window.requestAnimationFrame(flushDrag);
      return;
    }
    if (mode === 'capture-element' || mode === 'edit') {
      pendingHoverPt = { x: e.clientX, y: e.clientY };
      if (!hoverRaf) hoverRaf = window.requestAnimationFrame(flushHover);
    }
  }, true);

  document.addEventListener('pointerdown', function(e) {
    if (mode === 'browse' || e.button !== 0) return;
    if (mode === 'capture-region') {
      e.preventDefault();
      e.stopPropagation();
      regionState = { startX: e.clientX, startY: e.clientY };
      return;
    }
    if (mode === 'capture-element') {
      e.preventDefault();
      e.stopPropagation();
      var target = pickElement(e.clientX, e.clientY);
      if (!target) return;
      var desc = describeElement(target);
      hideAllOverlays();
      post('captured', {
        mode: 'element',
        rect: desc.rect,
        element: desc,
        url: realUrl(location.href),
        title: document.title || '',
        scrollX: Math.round(window.scrollX || 0),
        scrollY: Math.round(window.scrollY || 0),
        viewport: { width: window.innerWidth, height: window.innerHeight }
      });
      return;
    }
    if (mode === 'edit') {
      if (editingEl && (editingEl === e.target || editingEl.contains(e.target))) {
        return;
      }
      if (editingEl) {
        commitInlineEdit();
      }
      e.preventDefault();
      e.stopPropagation();
      var el = pickElement(e.clientX, e.clientY);
      if (!el || el === document.body || el === document.documentElement) {
        clearSelection();
        return;
      }
      selectedEl = el;
      selectedSelector = uniqueSelector(el);
      hoverEl = null;
      var hbox = document.getElementById('__luna_hover_box');
      if (hbox) hbox.style.display = 'none';
      dragState = {
        el: el,
        startX: e.clientX,
        startY: e.clientY,
        baseDx: el._lunaDx || 0,
        baseDy: el._lunaDy || 0,
        prevTransform: el.style.transform,
        moved: false
      };
      placeBox('__luna_select_box', el, false);
    }
  }, true);

  document.addEventListener('pointerup', function(e) {
    if (mode === 'browse') return;
    if (regionState) {
      e.preventDefault();
      e.stopPropagation();
      var rx = Math.min(regionState.startX, e.clientX);
      var ry = Math.min(regionState.startY, e.clientY);
      var rw = Math.abs(e.clientX - regionState.startX);
      var rh = Math.abs(e.clientY - regionState.startY);
      regionState = null;
      var rectEl = document.getElementById('__luna_region_rect');
      if (rectEl) rectEl.style.display = 'none';
      if (rw < 6 || rh < 6) return;
      var centerEl = pickElement(rx + rw / 2, ry + rh / 2);
      post('captured', {
        mode: 'region',
        rect: { x: Math.round(rx), y: Math.round(ry), width: Math.round(rw), height: Math.round(rh) },
        element: centerEl ? describeElement(centerEl) : null,
        url: realUrl(location.href),
        title: document.title || '',
        scrollX: Math.round(window.scrollX || 0),
        scrollY: Math.round(window.scrollY || 0),
        viewport: { width: window.innerWidth, height: window.innerHeight }
      });
      return;
    }
    if (dragState) {
      e.preventDefault();
      e.stopPropagation();
      if (dragRaf) { window.cancelAnimationFrame(dragRaf); dragRaf = 0; }
      var ds = dragState;
      dragState = null;
      pendingDragPt = null;
      var dx = Math.round(e.clientX - ds.startX);
      var dy = Math.round(e.clientY - ds.startY);
      if (ds.moved && (Math.abs(dx) >= DRAG_THRESHOLD_PX || Math.abs(dy) >= DRAG_THRESHOLD_PX)) {
        var el = ds.el;
        var sel = uniqueSelector(el);
        var nextDx = ds.baseDx + dx;
        var nextDy = ds.baseDy + dy;
        var nextTransform = 'translate(' + nextDx + 'px, ' + nextDy + 'px)';
        el._lunaDx = nextDx;
        el._lunaDy = nextDy;
        el.style.transform = nextTransform;
        recordMove(el, sel, ds.baseDx, ds.baseDy, ds.prevTransform, nextDx, nextDy, nextTransform);
        placeBox('__luna_select_box', el, false);
      }
      saveCache();
      sendSnapshot();
    }
  }, true);

  document.addEventListener('dblclick', function(e) {
    if (mode !== 'edit' || editingEl) return;
    var el = pickElement(e.clientX, e.clientY);
    if (!el || el === document.body) return;
    e.preventDefault();
    e.stopPropagation();
    startInlineEdit(el);
  }, true);

  document.addEventListener('click', function(e) {
    if (editingEl && (editingEl === e.target || editingEl.contains(e.target))) {
      return;
    }
    if (mode !== 'browse') {
      e.preventDefault();
      e.stopPropagation();
      return;
    }
    var a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
    if (!a) return;
    try {
      var target = new URL(a.getAttribute('href'), location.href);
      if (isUpstreamEquivalent(target) && target.origin !== PROXY_ORIGIN) {
        a.href = PROXY_ORIGIN + target.pathname + target.search + target.hash;
      }
    } catch (_) {}
  }, true);

  var scrollPostRaf = 0;
  window.addEventListener('scroll', function() {
    if (mode === 'edit' && selectedEl && document.contains(selectedEl)) {
      placeBox('__luna_select_box', selectedEl, false);
    } else {
      hideAllOverlays();
    }
    scheduleMarkerRender();
    if (!scrollPostRaf) {
      scrollPostRaf = window.requestAnimationFrame(function() {
        scrollPostRaf = 0;
        if (mode === 'edit' && selectedEl) {
          sendSnapshot();
        }
        post('scroll', {
          scrollX: Math.round(window.scrollX || 0),
          scrollY: Math.round(window.scrollY || 0)
        });
      });
    }
  }, { passive: true, capture: true });

  window.addEventListener('resize', function() {
    if (mode === 'edit' && selectedEl && document.contains(selectedEl)) {
      placeBox('__luna_select_box', selectedEl, false);
      sendSnapshot();
    }
    scheduleMarkerRender();
    postMeta(false);
  }, { passive: true });

  window.addEventListener('blur', function() {
    hoverEl = null;
    dragState = null;
    if (!editingEl) {
      hideAllOverlays();
    }
  });

  window.addEventListener('message', function(e) {
    var msg = e.data;
    if (!msg || msg.__lunaBridge !== true || msg.token !== BRIDGE_TOKEN) return;
    switch (msg.type) {
      case 'setMode':
        commitInlineEdit();
        mode = msg.mode || 'browse';
        hoverEl = null;
        dragState = null;
        regionState = null;
        if (mode !== 'edit') {
          selectedEl = null;
          selectedSelector = null;
        }
        hideAllOverlays();
        updateRegionShield();
        if (mode === 'edit' && selectedEl && document.contains(selectedEl)) {
          placeBox('__luna_select_box', selectedEl, false);
        }
        saveCache();
        sendSnapshot();
        break;
      case 'startInlineEdit':
        if (selectedEl && document.contains(selectedEl)) {
          startInlineEdit(selectedEl);
        }
        break;
      case 'edit':
        applyEdit(msg.payload || {});
        break;
      case 'snapshot':
        sendSnapshot();
        break;
      case 'nav':
        saveCache();
        if (msg.action === 'back') history.back();
        else if (msg.action === 'forward') history.forward();
        else if (msg.action === 'reload') location.reload();
        break;
      case 'clearCache':
        clearCache();
        break;
      case 'setMarkers':
        taskMarkers = Array.isArray(msg.markers) ? msg.markers : [];
        cursorHopIdx = 0;
        renderMarkers();
        break;
      case 'setOverlay':
        if (msg.visible === false) hideAllOverlays();
        else if (mode === 'edit' && selectedEl && document.contains(selectedEl)) placeBox('__luna_select_box', selectedEl, true);
        break;
    }
  });

  ['pushState', 'replaceState'].forEach(function(fn) {
    var orig = history[fn];
    if (typeof orig === 'function') {
      history[fn] = function() {
        var ret = orig.apply(this, arguments);
        setTimeout(function() { postMeta(false); }, 0);
        return ret;
      };
    }
  });
  window.addEventListener('popstate', function() { postMeta(false); });
  window.addEventListener('hashchange', function() { postMeta(false); });

  function isEditableTarget(target) {
    if (!target || target.nodeType !== 1) return false;
    var tag = target.tagName.toLowerCase();
    return tag === 'input' || tag === 'textarea' || tag === 'select' || target.isContentEditable;
  }

  document.addEventListener('keydown', function(e) {
    if (editingEl) {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        commitInlineEdit();
      } else if (e.key === 'Enter' && !e.shiftKey && !e.ctrlKey && !e.metaKey) {
        var tag = editingEl.tagName.toLowerCase();
        if (tag !== 'textarea' && tag !== 'pre') {
          e.preventDefault();
          e.stopPropagation();
          commitInlineEdit();
        }
      }
      return;
    }
    var typing = isEditableTarget(e.target);
    var mod = e.ctrlKey || e.metaKey;
    var k = (e.key || '').toLowerCase();

    if (mod && k === 'z' && !typing && mode === 'edit') {
      e.preventDefault();
      e.stopPropagation();
      applyEdit({ action: e.shiftKey ? 'redo' : 'undo' });
      return;
    }
    if (mod && k === 'y' && !typing && mode === 'edit') {
      e.preventDefault();
      e.stopPropagation();
      applyEdit({ action: 'redo' });
      return;
    }
    if (mod && e.key === 'Enter' && changes.length > 0 && mode === 'edit') {
      e.preventDefault();
      e.stopPropagation();
      post('shortcut', { name: 'sendEdits' });
      return;
    }
    if (e.key === 'Escape' && !typing) {
      if (mode === 'edit' && selectedEl) {
        e.preventDefault();
        clearSelection();
      } else if (mode !== 'browse') {
        e.preventDefault();
        post('shortcut', { name: 'mode', mode: 'browse' });
      } else {
        post('shortcut', { name: 'escape' });
      }
      return;
    }
    if (typing || mod) return;

    if (e.shiftKey && k === 'f') {
      e.preventDefault();
      post('shortcut', { name: 'toggleFullscreen' });
      return;
    }
    if (k === 'm') {
      e.preventDefault();
      post('shortcut', { name: 'spawnRadial', x: Math.round(window.innerWidth / 2), y: Math.round(window.innerHeight / 2) });
      return;
    }
    if (mode !== 'browse') {
      if (k === 'v') { e.preventDefault(); post('shortcut', { name: 'mode', mode: 'browse' }); return; }
      if (k === 'p') { e.preventDefault(); post('shortcut', { name: 'mode', mode: 'capture-element' }); return; }
      if (k === 'r') { e.preventDefault(); post('shortcut', { name: 'mode', mode: 'capture-region' }); return; }
      if (k === 'e') { e.preventDefault(); post('shortcut', { name: 'mode', mode: 'edit' }); return; }
    }
    if (mode === 'edit' && selectedEl && document.contains(selectedEl)) {
      var step = e.shiftKey ? 10 : 1;
      if (e.key === 'ArrowUp' && e.altKey) {
        e.preventDefault(); applyEdit({ action: 'reorder', delta: -1 });
      } else if (e.key === 'ArrowDown' && e.altKey) {
        e.preventDefault(); applyEdit({ action: 'reorder', delta: 1 });
      } else if (e.key === 'ArrowUp') {
        e.preventDefault(); applyEdit({ action: 'move', dx: 0, dy: -step });
      } else if (e.key === 'ArrowDown') {
        e.preventDefault(); applyEdit({ action: 'move', dx: 0, dy: step });
      } else if (e.key === 'ArrowLeft') {
        e.preventDefault(); applyEdit({ action: 'move', dx: -step, dy: 0 });
      } else if (e.key === 'ArrowRight') {
        e.preventDefault(); applyEdit({ action: 'move', dx: step, dy: 0 });
      } else if (e.key === '[') {
        e.preventDefault(); applyEdit({ action: 'reorder', delta: -1 });
      } else if (e.key === ']') {
        e.preventDefault(); applyEdit({ action: 'reorder', delta: 1 });
      } else if (k === 'h') {
        e.preventDefault(); applyEdit({ action: 'toggle_hide' });
      } else if (e.key === 'Delete' || e.key === 'Backspace') {
        e.preventDefault(); applyEdit({ action: 'delete' });
      }
    }
  }, true);

  document.addEventListener('contextmenu', function(e) {
    if (e.altKey) {
      e.preventDefault();
      e.stopPropagation();
      post('shortcut', { name: 'spawnRadial', x: Math.round(e.clientX), y: Math.round(e.clientY) });
    }
  }, true);

  document.addEventListener('input', function() {
    if (restoring) return;
    if (inputCacheTimer) window.clearTimeout(inputCacheTimer);
    inputCacheTimer = window.setTimeout(function() {
      inputCacheTimer = 0;
      saveCache();
    }, CACHE_DEBOUNCE_MS);
  }, true);
  window.addEventListener('pagehide', saveCache);
  window.addEventListener('beforeunload', saveCache);

  function init() {
    var restored = restoreCache(false);
    postMeta(true);
    post('ready', snapshot());
    if (restored) {
      window.setTimeout(function() { restoreCache(true); }, 250);
    }
    var titleEl = document.querySelector('title');
    if (titleEl && typeof MutationObserver !== 'undefined') {
      new MutationObserver(function() { postMeta(false); }).observe(titleEl, { childList: true, characterData: true, subtree: true });
    }
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init, { once: true });
  } else {
    init();
  }
})();"##;

/// Build the complete `<script>` tag to inject into proxied HTML documents.
pub fn build_bridge_script(
    upstream_origin: &str,
    proxy_origin: &str,
    bridge_token: &str,
) -> String {
    let up = serde_json::to_string(upstream_origin).unwrap_or_else(|_| "\"\"".to_string());
    let px = serde_json::to_string(proxy_origin).unwrap_or_else(|_| "\"\"".to_string());
    let tok = serde_json::to_string(bridge_token).unwrap_or_else(|_| "\"\"".to_string());
    let body = BRIDGE_JS_TEMPLATE
        .replace("__LUNA_UPSTREAM_ORIGIN__", &up)
        .replace("__LUNA_PROXY_ORIGIN__", &px)
        .replace("__LUNA_BRIDGE_TOKEN__", &tok);
    format!("<script data-luna-bridge=\"1\">{body}</script>")
}

/// Inject the bridge `<script>` tag cleanly before `</body>`, `</head>`, or at EOF.
pub fn inject_bridge_into_html(html: &str, script_tag: &str) -> String {
    let lower = html.to_ascii_lowercase();
    if let Some(idx) = lower.rfind("</body>") {
        let mut out = String::with_capacity(html.len() + script_tag.len());
        out.push_str(&html[..idx]);
        out.push_str(script_tag);
        out.push_str(&html[idx..]);
        return out;
    }
    if let Some(idx) = lower.rfind("</head>") {
        let mut out = String::with_capacity(html.len() + script_tag.len());
        out.push_str(&html[..idx]);
        out.push_str(script_tag);
        out.push_str(&html[idx..]);
        return out;
    }
    let mut out = String::with_capacity(html.len() + script_tag.len());
    out.push_str(html);
    out.push_str(script_tag);
    out
}
