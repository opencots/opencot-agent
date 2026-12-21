// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//
// OpenCoT browser snapshot helper.
//
// This file is the single source of truth for what the *page* contributes to
// a snapshot. The Rust side embeds it verbatim (`include_str!`) and the
// TypeScript mirror copies it byte for byte, so the two surfaces always agree
// on what a page reports.
//
// Deliberately absent: role inference, visibility filtering, ref numbering
// and truncation. Those rules live in Rust (see `contract.rs` / `snapshot.rs`)
// because they must be unit-testable without a browser. This script only
// collects raw facts and keeps the element bookkeeping the host must not own.
//
// The content is deterministic: no timestamps, no randomness, no iteration
// over unordered collections.

(function () {
  "use strict";

  if (window.__opencotBrowser && window.__opencotBrowser.version === 1) {
    return true;
  }

  var MAX_NAME_NODES = 256;
  var MAX_NAME_CHARS = 240;
  var MAX_ELEMENTS = 20000;

  var collectedElements = [];

  function tagOf(el) {
    return el && el.tagName ? el.tagName.toLowerCase() : "";
  }

  function isTextControl(el) {
    var tag = tagOf(el);
    return tag === "input" || tag === "textarea" || tag === "select";
  }

  function collapse(text) {
    return String(text).replace(/\s+/g, " ").trim();
  }

  function clip(text) {
    var value = collapse(text);
    return value.length > MAX_NAME_CHARS ? value.slice(0, MAX_NAME_CHARS) : value;
  }

  // Text of a subtree, walking at most MAX_NAME_NODES nodes.
  function collectText(root) {
    var text = "";
    var visited = 0;
    var stack = [root];
    while (stack.length > 0) {
      if (visited >= MAX_NAME_NODES) {
        break;
      }
      var node = stack.pop();
      visited += 1;
      if (node.nodeType === 3) {
        text += node.nodeValue;
        if (text.length >= MAX_NAME_CHARS) {
          break;
        }
        continue;
      }
      if (node.nodeType !== 1) {
        continue;
      }
      if (node.getAttribute && node.getAttribute("aria-hidden") === "true") {
        continue;
      }
      var child = node.lastChild;
      while (child) {
        stack.push(child);
        child = child.previousSibling;
      }
    }
    return clip(text);
  }

  // Accessible-name candidate: aria-label, then aria-labelledby, then an
  // associated <label>, then the element's own text. Form controls have no
  // text content, so they end up with an empty name unless labelled.
  function accessibleName(el) {
    var ariaLabel = el.getAttribute("aria-label");
    if (ariaLabel && collapse(ariaLabel).length > 0) {
      return clip(ariaLabel);
    }

    var labelledBy = el.getAttribute("aria-labelledby");
    if (labelledBy) {
      var ids = labelledBy.split(/\s+/);
      var labelled = [];
      for (var i = 0; i < ids.length; i++) {
        if (!ids[i]) {
          continue;
        }
        var target = document.getElementById(ids[i]);
        if (!target) {
          continue;
        }
        var labelText = collectText(target);
        if (labelText) {
          labelled.push(labelText);
        }
      }
      if (labelled.length > 0) {
        return clip(labelled.join(" "));
      }
    }

    if (el.labels && el.labels.length > 0) {
      var associated = [];
      for (var j = 0; j < el.labels.length; j++) {
        var associatedText = collectText(el.labels[j]);
        if (associatedText) {
          associated.push(associatedText);
        }
      }
      if (associated.length > 0) {
        return clip(associated.join(" "));
      }
    }

    if (isTextControl(el)) {
      return "";
    }

    return collectText(el);
  }

  function valueOf(el) {
    if (isTextControl(el)) {
      return typeof el.value === "string" ? el.value : "";
    }
    return null;
  }

  function depthOf(el) {
    var depth = 0;
    var node = el;
    while (node && node.parentElement) {
      depth += 1;
      node = node.parentElement;
    }
    return depth;
  }

  function factsFor(el, depth) {
    var rect = el.getBoundingClientRect();
    var style = window.getComputedStyle(el);
    return {
      tag: tagOf(el),
      roleAttr: el.getAttribute("role"),
      typeAttr: el.getAttribute("type"),
      hasHref: el.hasAttribute("href"),
      contentEditable: el.isContentEditable === true,
      rect: { x: rect.x, y: rect.y, width: rect.width, height: rect.height },
      styleVisibility: style.visibility,
      styleDisplay: style.display,
      styleOpacity: style.opacity,
      name: accessibleName(el),
      value: valueOf(el),
      disabled: el.disabled === true,
      focused: document.activeElement === el,
      depth: depth
    };
  }

  // Walk the document depth-first. Children are pushed in reverse so the
  // stack pops them in document order.
  function collect() {
    var root = document.documentElement;
    if (!root) {
      return {
        url: String(location.href),
        title: String(document.title),
        viewport: { width: 0, height: 0 },
        elements: [],
        capped: false
      };
    }

    var elements = [];
    var facts = [];
    var stack = [{ el: root, depth: 0 }];
    while (stack.length > 0) {
      if (elements.length >= MAX_ELEMENTS) {
        break;
      }
      var entry = stack.pop();
      elements.push(entry.el);
      facts.push(factsFor(entry.el, entry.depth));
      var children = entry.el.children;
      for (var i = children.length - 1; i >= 0; i--) {
        stack.push({ el: children[i], depth: entry.depth + 1 });
      }
    }

    collectedElements = elements;

    return {
      url: String(location.href),
      title: String(document.title),
      viewport: { width: window.innerWidth, height: window.innerHeight },
      elements: facts,
      capped: elements.length >= MAX_ELEMENTS
    };
  }

  // Publish the refs the host computed. The plan indexes into the elements
  // collect() just walked, so the same DOM objects are used — there is no
  // window in which the DOM could shift under the mapping.
  function commit(snapshotId, plan) {
    var refs = new Map();
    for (var i = 0; i < plan.length; i++) {
      var item = plan[i];
      var el = collectedElements[item.index];
      if (!el) {
        continue;
      }
      var rect = el.getBoundingClientRect();
      refs.set(item.ref, {
        el: new WeakRef(el),
        role: item.role,
        name: item.name,
        rect: { x: rect.x, y: rect.y, width: rect.width, height: rect.height },
        snapshotId: snapshotId
      });
    }
    window.__opencotRefs = refs;
    window.__opencotLastSnapshotId = snapshotId;
    collectedElements = [];
    return { applied: refs.size };
  }

  function deref(ref) {
    var refs = window.__opencotRefs;
    if (!refs) {
      return { ok: false, reason: "no_snapshot" };
    }
    var record = refs.get(ref);
    if (!record) {
      return { ok: false, reason: "unknown_ref" };
    }
    var el = record.el ? record.el.deref() : null;
    if (!el || !el.isConnected) {
      return { ok: false, reason: "detached" };
    }
    return { ok: true, record: record, el: el };
  }

  // Look a ref up and report its live facts next to what the snapshot
  // recorded. The host compares the two.
  function resolve(ref) {
    var currentSnapshotId = window.__opencotLastSnapshotId || null;
    var found = deref(ref);
    if (!found.ok) {
      return {
        found: false,
        reason: found.reason,
        recordedSnapshotId: null,
        currentSnapshotId: currentSnapshotId
      };
    }
    var record = found.record;
    return {
      found: true,
      reason: null,
      recordedSnapshotId: record.snapshotId,
      currentSnapshotId: currentSnapshotId,
      recordedRole: record.role,
      recordedName: record.name,
      recordedRect: record.rect,
      facts: factsFor(found.el, depthOf(found.el))
    };
  }

  function focus(ref) {
    var found = deref(ref);
    if (!found.ok) {
      return { ok: false, reason: found.reason };
    }
    try {
      found.el.focus({ preventScroll: true });
    } catch (error) {
      found.el.focus();
    }
    return { ok: true, focused: document.activeElement === found.el };
  }

  function scrollIntoView(ref) {
    var found = deref(ref);
    if (!found.ok) {
      return { ok: false, reason: found.reason };
    }
    try {
      found.el.scrollIntoView({ block: "center", inline: "center" });
    } catch (error) {
      found.el.scrollIntoView();
    }
    var rect = found.el.getBoundingClientRect();
    return {
      ok: true,
      rect: { x: rect.x, y: rect.y, width: rect.width, height: rect.height }
    };
  }

  window.__opencotBrowser = {
    version: 1,
    collect: collect,
    commit: commit,
    resolve: resolve,
    focus: focus,
    scrollIntoView: scrollIntoView
  };

  return true;
})()
