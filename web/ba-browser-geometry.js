/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Pure geometry helpers for the browser panel. */
(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  root.BaBrowserGeometry = api;
})(typeof globalThis !== 'undefined' ? globalThis : this, function () {
  'use strict';

  const HANDLES = ['nw', 'ne', 'se', 'sw', 'n', 'e', 's', 'w'];

  function fitScale(stageWidth, stageHeight, pageWidth, pageHeight, padding = 20) {
    const availableW = Math.max(120, stageWidth - padding);
    const availableH = Math.max(120, stageHeight - padding);
    return Math.max(0.15, Math.min(availableW / pageWidth, availableH / pageHeight, 1.5));
  }

  function toSurface(rect, scale) {
    return { left: rect.x * scale, top: rect.y * scale, width: rect.width * scale, height: rect.height * scale };
  }

  function toPage(clientX, clientY, box, scale) {
    return { x: (clientX - box.left) / scale, y: (clientY - box.top) / scale };
  }

  function handlePoints(rect, scale, box) {
    const left = box.left + rect.x * scale;
    const right = box.left + (rect.x + rect.width) * scale;
    const top = box.top + rect.y * scale;
    const bottom = box.top + (rect.y + rect.height) * scale;
    const cx = (left + right) / 2;
    const cy = (top + bottom) / 2;
    return {
      nw: [left, top], n: [cx, top], ne: [right, top], e: [right, cy],
      se: [right, bottom], s: [cx, bottom], sw: [left, bottom], w: [left, cy],
    };
  }

  function handleAt(clientX, clientY, rect, scale, box, radius = 11) {
    if (!rect) return null;
    const points = handlePoints(rect, scale, box);
    for (const name of HANDLES) {
      const [x, y] = points[name];
      if (Math.hypot(clientX - x, clientY - y) <= radius) return name;
    }
    return null;
  }

  function moveRect(startRect, dx, dy) {
    return { x: startRect.x + dx, y: startRect.y + dy, width: startRect.width, height: startRect.height };
  }

  function resizeRect(startRect, handle, dx, dy, minSize = 8) {
    let left = startRect.x;
    let top = startRect.y;
    let width = startRect.width;
    let height = startRect.height;
    if (handle.includes('e')) width = Math.max(minSize, startRect.width + dx);
    if (handle.includes('s')) height = Math.max(minSize, startRect.height + dy);
    if (handle.includes('w')) {
      width = Math.max(minSize, startRect.width - dx);
      left = startRect.x + (startRect.width - width);
    }
    if (handle.includes('n')) {
      height = Math.max(minSize, startRect.height - dy);
      top = startRect.y + (startRect.height - height);
    }
    return { x: left, y: top, width, height };
  }

  function parseTranslate(value) {
    if (!value || value === 'none') return [0, 0];
    const parts = String(value).trim().split(/\s+/);
    const x = parseFloat(parts[0]) || 0;
    const y = parseFloat(parts[1] ?? parts[0]) || 0;
    return [x, y];
  }

  function modifiers(event) {
    return (event.altKey ? 1 : 0) | (event.ctrlKey ? 2 : 0) | (event.metaKey ? 4 : 0) | (event.shiftKey ? 8 : 0);
  }

  return { HANDLES, fitScale, toSurface, toPage, handleAt, moveRect, resizeRect, parseTranslate, modifiers };
});
