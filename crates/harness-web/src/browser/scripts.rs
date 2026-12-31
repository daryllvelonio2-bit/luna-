//! Self-contained JavaScript snippets evaluated inside controlled `agent-browser` tabs.
//!
//! Kept in one module so route handlers contain no raw JS blobs.

/// Install (idempotently) the Luna element inspector + visual canvas editor runtime
/// (`window.__lunaEditor`) on the active document.
///
/// The editor keeps all pending edits non-destructive in memory and records exact
/// before/after style, layout, text, visibility, and sibling-order deltas so Luna
/// can turn user drags and tweaks into real source code changes.
pub const INSTALL_EDITOR_JS: &str = r#"
(() => {
  if (window.__lunaEditor && window.__lunaEditor.version === 1) {
    return { ok: true, installed: false, changes: window.__lunaEditor.changes.length };
  }

  const EDITOR_ATTR = 'data-luna-editor-ui';
  const HIDDEN_ATTR = 'data-luna-hidden-original';
  const STYLE_ID = '__luna_editor_styles';

  const TRACKED_PROPS = [
    'display', 'position', 'top', 'left', 'right', 'bottom', 'transform',
    'width', 'height', 'minWidth', 'minHeight', 'maxWidth', 'maxHeight',
    'margin', 'marginTop', 'marginRight', 'marginBottom', 'marginLeft',
    'padding', 'paddingTop', 'paddingRight', 'paddingBottom', 'paddingLeft',
    'gap', 'rowGap', 'columnGap', 'flexDirection', 'justifyContent', 'alignItems',
    'fontSize', 'fontWeight', 'fontStyle', 'textDecoration', 'fontFamily', 'textAlign',
    'lineHeight', 'color', 'backgroundColor',
    'border', 'borderRadius', 'opacity', 'visibility', 'zIndex'
  ];

  function ensureStyles() {
    if (document.getElementById(STYLE_ID)) return;
    const style = document.createElement('style');
    style.id = STYLE_ID;
    style.setAttribute(EDITOR_ATTR, '1');
    style.textContent = `
      [data-luna-hidden-original] {
        opacity: 0.22 !important;
        outline: 1.5px dashed rgba(255, 116, 72, 0.85) !important;
        outline-offset: -1px !important;
        filter: grayscale(1) !important;
      }
      #__luna_editor_overlay {
        position: fixed;
        pointer-events: none;
        z-index: 2147483646;
        border: 2px solid #ff7448;
        border-radius: 3px;
        box-shadow: 0 0 0 1px rgba(0, 0, 0, 0.45);
        box-sizing: border-box;
        display: none;
      }
      #__luna_editor_badge {
        position: fixed;
        pointer-events: none;
        z-index: 2147483647;
        background: #ff7448;
        color: #0b0c0f;
        font: 600 11px/1.2 ui-monospace, SFMono-Regular, Menlo, monospace;
        padding: 2px 6px;
        border-radius: 3px;
        white-space: nowrap;
        box-shadow: 0 2px 6px rgba(0, 0, 0, 0.35);
        display: none;
      }
    `;
    (document.head || document.documentElement).appendChild(style);
  }

  function ensureOverlay() {
    ensureStyles();
    let box = document.getElementById('__luna_editor_overlay');
    if (!box) {
      box = document.createElement('div');
      box.id = '__luna_editor_overlay';
      box.setAttribute(EDITOR_ATTR, '1');
      document.documentElement.appendChild(box);
    }
    let badge = document.getElementById('__luna_editor_badge');
    if (!badge) {
      badge = document.createElement('div');
      badge.id = '__luna_editor_badge';
      badge.setAttribute(EDITOR_ATTR, '1');
      document.documentElement.appendChild(badge);
    }
    return { box, badge };
  }

  function isEditorUi(el) {
    return !el || el.nodeType !== 1 || el.hasAttribute(EDITOR_ATTR) || !!el.closest(`[${EDITOR_ATTR}]`);
  }

  function cssEscape(str) {
    if (window.CSS && typeof window.CSS.escape === 'function') {
      return window.CSS.escape(str);
    }
    return String(str).replace(/[^a-zA-Z0-9_-]/g, '\\$&');
  }

  function uniqueSelector(el) {
    if (!el || el.nodeType !== 1) return '';
    if (el.id) {
      const byId = '#' + cssEscape(el.id);
      try { if (document.querySelectorAll(byId).length === 1) return byId; } catch (_) {}
    }
    const testId = el.getAttribute('data-testid') || el.getAttribute('data-test');
    if (testId) {
      const byTest = `[data-testid="${cssEscape(testId)}"]`;
      try { if (document.querySelectorAll(byTest).length === 1) return byTest; } catch (_) {}
    }
    const parts = [];
    let cur = el;
    let depth = 0;
    while (cur && cur.nodeType === 1 && cur !== document.documentElement && depth < 8) {
      let seg = cur.tagName.toLowerCase();
      if (cur.id) {
        parts.unshift(seg + '#' + cssEscape(cur.id));
        break;
      }
      const cls = Array.from(cur.classList || [])
        .filter(c => c && c.length <= 40 && !/^(hover|active|focus)/.test(c))
        .slice(0, 2);
      if (cls.length) seg += '.' + cls.map(cssEscape).join('.');
      const parent = cur.parentElement;
      if (parent) {
        const same = Array.from(parent.children).filter(ch => ch.tagName === cur.tagName);
        if (same.length > 1) {
          seg += `:nth-of-type(${same.indexOf(cur) + 1})`;
        }
      }
      parts.unshift(seg);
      const joined = parts.join(' > ');
      try { if (document.querySelectorAll(joined).length === 1) return joined; } catch (_) {}
      cur = parent;
      depth++;
    }
    return parts.join(' > ');
  }

  function domPath(el) {
    const out = [];
    let cur = el;
    let depth = 0;
    while (cur && cur.nodeType === 1 && cur !== document.documentElement && depth < 6) {
      let label = cur.tagName.toLowerCase();
      if (cur.id) label += '#' + cur.id;
      else if (cur.classList && cur.classList.length) label += '.' + Array.from(cur.classList).slice(0, 2).join('.');
      out.unshift(label);
      cur = cur.parentElement;
      depth++;
    }
    return out.join(' > ');
  }

  function pickElement(x, y) {
    const { box, badge } = ensureOverlay();
    const prevBox = box.style.display;
    const prevBadge = badge.style.display;
    box.style.display = 'none';
    badge.style.display = 'none';
    let el = document.elementFromPoint(x, y);
    if (isEditorUi(el)) {
      const stack = document.elementsFromPoint ? document.elementsFromPoint(x, y) : [];
      el = stack.find(item => !isEditorUi(item)) || null;
    }
    box.style.display = prevBox;
    badge.style.display = prevBadge;
    if (el === document.documentElement) el = document.body;
    return el;
  }

  function describeElement(el) {
    if (!el || el.nodeType !== 1) return null;
    const r = el.getBoundingClientRect();
    const cs = window.getComputedStyle(el);
    const parent = el.parentElement;
    const pcs = parent ? window.getComputedStyle(parent) : null;
    const styles = {};
    for (const prop of TRACKED_PROPS) {
      const v = cs[prop];
      if (v && v !== 'none' && v !== 'normal' && v !== 'auto') {
        styles[prop] = v;
      }
    }
    const textRaw = (el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim();
    const siblingIndex = parent ? Array.from(parent.children).filter(c => !isEditorUi(c)).indexOf(el) : 0;
    const siblingCount = parent ? Array.from(parent.children).filter(c => !isEditorUi(c)).length : 1;
    const hasDirectText = Array.from(el.childNodes).some(n => n.nodeType === 3 && n.nodeValue && n.nodeValue.trim().length > 0);
    let outerHtml = null;
    try {
      const clone = el.cloneNode(true);
      if (clone.nodeType === 1) {
        clone.removeAttribute(HIDDEN_ATTR);
        clone.removeAttribute(EDITOR_ATTR);
        const marked = clone.querySelectorAll ? clone.querySelectorAll(`[${HIDDEN_ATTR}],[${EDITOR_ATTR}]`) : [];
        for (const m of marked) {
          m.removeAttribute(HIDDEN_ATTR);
          m.removeAttribute(EDITOR_ATTR);
        }
        const raw = clone.outerHTML || '';
        outerHtml = raw.length > 1600 ? raw.slice(0, 1600) + '<!-- truncated -->' : raw;
      }
    } catch (_) {}
    return {
      tag: el.tagName.toLowerCase(),
      id: el.id || null,
      classes: Array.from(el.classList || []),
      selector: uniqueSelector(el),
      dom_path: domPath(el),
      text: textRaw.slice(0, 220),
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
        height: Math.max(1, Math.round(r.height)),
      },
      viewport: {
        width: window.innerWidth,
        height: window.innerHeight,
      },
      styles,
      parent_layout: pcs ? {
        display: pcs.display,
        flex_direction: pcs.flexDirection,
        gap: pcs.gap,
        align_items: pcs.alignItems,
        justify_content: pcs.justifyContent,
        sibling_index: siblingIndex,
        sibling_count: siblingCount,
      } : null,
      hidden: el.hasAttribute(HIDDEN_ATTR),
    };
  }

  function highlight(el) {
    const { box, badge } = ensureOverlay();
    if (!el || el.nodeType !== 1) {
      box.style.display = 'none';
      badge.style.display = 'none';
      return;
    }
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) {
      box.style.display = 'none';
      badge.style.display = 'none';
      return;
    }
    box.style.display = 'block';
    box.style.left = Math.max(0, r.left) + 'px';
    box.style.top = Math.max(0, r.top) + 'px';
    box.style.width = Math.max(2, r.width) + 'px';
    box.style.height = Math.max(2, r.height) + 'px';
    const cls = el.classList && el.classList.length ? '.' + Array.from(el.classList).slice(0, 2).join('.') : '';
    const id = el.id ? '#' + el.id : '';
    badge.textContent = `${el.tagName.toLowerCase()}${id}${cls} · ${Math.round(r.width)}×${Math.round(r.height)}`;
    badge.style.display = 'block';
    const badgeTop = r.top > 24 ? r.top - 22 : Math.min(window.innerHeight - 22, r.bottom + 4);
    badge.style.left = Math.max(4, Math.min(window.innerWidth - 180, r.left)) + 'px';
    badge.style.top = Math.max(4, badgeTop) + 'px';
  }

  function camelToKebab(prop) {
    return prop.replace(/[A-Z]/g, m => '-' + m.toLowerCase());
  }

  function resolveElement(selector) {
    if (selector) {
      try {
        const el = document.querySelector(selector);
        if (el && !isEditorUi(el)) return el;
      } catch (_) {}
    }
    return state.selected;
  }

  function hideOverlay() {
    const box = document.getElementById('__luna_editor_overlay');
    const badge = document.getElementById('__luna_editor_badge');
    if (box) box.style.display = 'none';
    if (badge) badge.style.display = 'none';
  }

  const state = {
    version: 1,
    selected: null,
    selectedSelector: null,
    changes: [],
    undoStack: [],
  };

  function captureOriginalIfNeeded(el) {
    if (!el._lunaOriginal) {
      el._lunaOriginal = {
        styleAttr: el.getAttribute('style'),
        parent: el.parentElement,
        nextSibling: el.nextSibling,
        text: el.textContent,
        hidden: el.hasAttribute(HIDDEN_ATTR),
      };
    }
  }

  function snapshot() {
    return {
      url: location.href,
      title: document.title,
      viewport: { width: window.innerWidth, height: window.innerHeight },
      element: state.selected ? describeElement(state.selected) : null,
      changes: state.changes.map(c => ({ ...c })),
    };
  }

  window.__lunaEditor = {
    version: 1,
    get changes() { return state.changes; },
    inspectAt(x, y) {
      const el = pickElement(x, y);
      return describeElement(el);
    },
    selectAt(x, y) {
      const el = pickElement(x, y);
      state.selected = el;
      state.selectedSelector = el ? uniqueSelector(el) : null;
      highlight(el);
      return snapshot();
    },
    hideOverlay,
    showOverlay() {
      if (state.selected && document.contains(state.selected)) highlight(state.selected);
    },
    applyEdit(payload) {
      const action = payload.action;
      if (action === 'undo') {
        const entry = state.undoStack.pop();
        if (entry) {
          entry.undo();
          state.changes.pop();
        }
        highlight(state.selected && document.contains(state.selected) ? state.selected : null);
        return snapshot();
      }
      if (action === 'reset') {
        while (state.undoStack.length) {
          const entry = state.undoStack.pop();
          entry.undo();
        }
        state.changes = [];
        highlight(state.selected && document.contains(state.selected) ? state.selected : null);
        return snapshot();
      }
      const el = resolveElement(payload.selector);
      if (!el) return { ...snapshot(), error: 'No element selected.' };
      state.selected = el;
      state.selectedSelector = uniqueSelector(el);
      const sel = state.selectedSelector;
      captureOriginalIfNeeded(el);
      const cs = window.getComputedStyle(el);

      if (action === 'move') {
        const dx = Math.round(Number(payload.dx) || 0);
        const dy = Math.round(Number(payload.dy) || 0);
        const prevTransform = el.style.transform;
        const prevDx = el._lunaDx || 0;
        const prevDy = el._lunaDy || 0;
        const nextDx = prevDx + dx;
        const nextDy = prevDy + dy;
        el._lunaDx = nextDx;
        el._lunaDy = nextDy;
        el.style.transform = `translate(${nextDx}px, ${nextDy}px)`;
        state.undoStack.push({
          undo() {
            el._lunaDx = prevDx;
            el._lunaDy = prevDy;
            el.style.transform = prevTransform;
          }
        });
        state.changes.push({
          kind: 'move',
          selector: sel,
          dom_path: domPath(el),
          summary: `Move ${el.tagName.toLowerCase()} by (${dx >= 0 ? '+' : ''}${dx}px, ${dy >= 0 ? '+' : ''}${dy}px) — total (${nextDx}px, ${nextDy}px)`,
          before: { transform: prevTransform || cs.transform, dx: prevDx, dy: prevDy },
          after: { transform: el.style.transform, dx: nextDx, dy: nextDy },
        });
      } else if (action === 'resize') {
        const prevW = el.style.width;
        const prevH = el.style.height;
        const beforeRect = el.getBoundingClientRect();
        if (payload.width != null && Number(payload.width) > 0) {
          el.style.width = `${Math.round(Number(payload.width))}px`;
        }
        if (payload.height != null && Number(payload.height) > 0) {
          el.style.height = `${Math.round(Number(payload.height))}px`;
        }
        state.undoStack.push({
          undo() {
            el.style.width = prevW;
            el.style.height = prevH;
          }
        });
        state.changes.push({
          kind: 'resize',
          selector: sel,
          dom_path: domPath(el),
          summary: `Resize ${el.tagName.toLowerCase()} from ${Math.round(beforeRect.width)}×${Math.round(beforeRect.height)} to ${el.style.width || Math.round(beforeRect.width) + 'px'}×${el.style.height || Math.round(beforeRect.height) + 'px'}`,
          before: { width: Math.round(beforeRect.width) + 'px', height: Math.round(beforeRect.height) + 'px' },
          after: { width: el.style.width || Math.round(beforeRect.width) + 'px', height: el.style.height || Math.round(beforeRect.height) + 'px' },
        });
      } else if (action === 'reorder') {
        const parent = el.parentElement;
        if (!parent) return { ...snapshot(), error: 'Element has no parent to reorder within.' };
        const siblings = Array.from(parent.children).filter(c => !isEditorUi(c));
        const fromIdx = siblings.indexOf(el);
        const delta = Number(payload.delta) < 0 ? -1 : 1;
        const toIdx = Math.max(0, Math.min(siblings.length - 1, fromIdx + delta));
        if (toIdx !== fromIdx) {
          const prevNext = el.nextSibling;
          if (delta < 0) {
            parent.insertBefore(el, siblings[toIdx]);
          } else {
            parent.insertBefore(el, siblings[toIdx].nextSibling);
          }
          state.undoStack.push({
            undo() {
              parent.insertBefore(el, prevNext);
            }
          });
          state.changes.push({
            kind: 'reorder',
            selector: sel,
            dom_path: domPath(el),
            summary: `Reorder ${el.tagName.toLowerCase()} among siblings: position ${fromIdx + 1} → ${toIdx + 1} of ${siblings.length}`,
            before: { sibling_index: fromIdx },
            after: { sibling_index: toIdx },
          });
        }
      } else if (action === 'style') {
        const prop = String(payload.prop || '').trim();
        const value = String(payload.value || '').trim();
        const allowed = new Set(TRACKED_PROPS);
        if (!allowed.has(prop)) {
          return { ...snapshot(), error: `Unsupported style property: ${prop}` };
        }
        const prevInline = el.style[prop];
        const prevComputed = cs[prop];
        el.style[prop] = value;
        state.undoStack.push({
          undo() { el.style[prop] = prevInline; }
        });
        state.changes.push({
          kind: 'style',
          selector: sel,
          dom_path: domPath(el),
          summary: `Set ${camelToKebab(prop)} on ${el.tagName.toLowerCase()}: "${prevComputed}" → "${value}"`,
          before: { [prop]: prevComputed },
          after: { [prop]: value },
        });
      } else if (action === 'text') {
        const nextText = String(payload.text ?? '');
        const prevText = el.textContent ?? '';
        el.textContent = nextText;
        state.undoStack.push({
          undo() { el.textContent = prevText; }
        });
        state.changes.push({
          kind: 'text',
          selector: sel,
          dom_path: domPath(el),
          summary: `Change text on ${el.tagName.toLowerCase()}: "${prevText.trim().slice(0, 60)}" → "${nextText.trim().slice(0, 60)}"`,
          before: { text: prevText },
          after: { text: nextText },
        });
      } else if (action === 'toggle_hide') {
        const wasHidden = el.hasAttribute(HIDDEN_ATTR);
        if (wasHidden) {
          el.removeAttribute(HIDDEN_ATTR);
        } else {
          el.setAttribute(HIDDEN_ATTR, '1');
        }
        state.undoStack.push({
          undo() {
            if (wasHidden) el.setAttribute(HIDDEN_ATTR, '1');
            else el.removeAttribute(HIDDEN_ATTR);
          }
        });
        state.changes.push({
          kind: 'visibility',
          selector: sel,
          dom_path: domPath(el),
          summary: wasHidden
            ? `Show ${el.tagName.toLowerCase()} (${sel})`
            : `Hide ${el.tagName.toLowerCase()} (${sel})`,
          before: { hidden: wasHidden },
          after: { hidden: !wasHidden },
        });
      } else {
        return { ...snapshot(), error: `Unknown editor action: ${action}` };
      }

      highlight(el);
      return snapshot();
    },
    snapshot,
  };

  return { ok: true, installed: true, changes: 0 };
})()
"#;

/// Build a JS snippet that installs the editor if needed and inspects `(x, y)`.
pub fn inspect_at_js(x: f64, y: f64) -> String {
    format!("{INSTALL_EDITOR_JS};\nwindow.__lunaEditor.inspectAt({x:.1}, {y:.1});")
}

/// Build a JS snippet that installs the editor if needed and selects `(x, y)`.
pub fn select_at_js(x: f64, y: f64) -> String {
    format!("{INSTALL_EDITOR_JS};\nwindow.__lunaEditor.selectAt({x:.1}, {y:.1});")
}

/// Build a JS snippet that applies one structured visual edit payload.
pub fn apply_edit_js(payload_json: &str) -> String {
    format!("{INSTALL_EDITOR_JS};\nwindow.__lunaEditor.applyEdit({payload_json});")
}

/// Build a JS snippet that reads the current visual editor snapshot.
pub const SNAPSHOT_JS: &str = r#"
(() => {
  if (!window.__lunaEditor) {
    return { url: location.href, title: document.title, viewport: { width: window.innerWidth, height: window.innerHeight }, element: null, changes: [] };
  }
  return window.__lunaEditor.snapshot();
})()
"#;

/// Build a JS snippet to hide overlay graphics while taking a clean capture screenshot.
pub const HIDE_OVERLAY_JS: &str =
    r#"(() => { if (window.__lunaEditor) window.__lunaEditor.hideOverlay(); return true; })()"#;

/// Build a JS snippet to restore overlay graphics after taking a clean capture screenshot.
pub const SHOW_OVERLAY_JS: &str =
    r#"(() => { if (window.__lunaEditor) window.__lunaEditor.showOverlay(); return true; })()"#;
