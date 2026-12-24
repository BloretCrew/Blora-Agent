/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (C) 2026 Blora Agent contributors
 *
 * SVG charts for Blora UI Lang. Palette: validated categorical slots,
 * assigned in fixed order, never cycled (a ninth series folds into one gray
 * "Other" series via CSS class). Light/dark steps are selected per mode in
 * blora-ui.css through --bui-chart-1..6 roles.
 */
(function (global) {
  'use strict';

  const SVG_NS = 'http://www.w3.org/2000/svg';
  function el(tag, attrs) {
    const node = document.createElementNS(SVG_NS, tag);
    if (attrs) for (const k of Object.keys(attrs)) if (attrs[k] !== null && attrs[k] !== undefined) node.setAttribute(k, String(attrs[k]));
    return node;
  }
  function html(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  }
  function display(v) {
    if (v === null || v === undefined) return '';
    if (typeof v === 'number') return global.BloraUI ? global.BloraUI.formatNumber(v) : String(v);
    return String(v);
  }
  function isObj(v) { return v !== null && typeof v === 'object' && !Array.isArray(v); }
  function seriesColor(index) {
    return 'var(--bui-chart-' + (index < 8 ? index + 1 : 8) + ')';
  }

  function niceTicks(min, max, count) {
    if (min === max) { max = min + 1; }
    const span = max - min;
    const step0 = span / Math.max(1, count);
    const mag = Math.pow(10, Math.floor(Math.log10(step0)));
    const norm = step0 / mag;
    const step = (norm >= 7.5 ? 10 : norm >= 3.5 ? 5 : norm >= 1.5 ? 2 : 1) * mag;
    const ticks = [];
    const start = Math.floor(min / step) * step;
    for (let v = start; v <= max + step * 0.5; v += step) ticks.push(Math.round(v * 1e6) / 1e6);
    if (ticks[ticks.length - 1] < max) ticks.push(ticks[ticks.length - 1] + step);
    return ticks;
  }

  function render(args) {
    const type = typeof args[0] === 'string' ? args[0] : 'bar';
    const data = Array.isArray(args[1]) ? args[1] : [];
    const xKey = typeof args[2] === 'string' ? args[2] : (data.length && isObj(data[0]) ? Object.keys(data[0])[0] : '');
    let series = Array.isArray(args[3]) ? args[3].map(String) : [];
    if (!series.length && data.length && isObj(data[0])) {
      series = Object.keys(data[0]).filter(k => k !== xKey && typeof data[0][k] === 'number');
    }
    const format = typeof args[4] === 'string' ? args[4] : null;
    const stacked = args[5] === true;
    const height = typeof args[6] === 'number' ? Math.max(160, Math.min(520, args[6])) : 240;

    const wrap = html('div', 'bui-chart bui-chart--' + type);
    if (!data.length || !series.length) {
      wrap.appendChild(html('div', 'bui-caption', '图表暂无数据'));
      return wrap;
    }
    if (type === 'pie' || type === 'donut') {
      wrap.appendChild(renderPie(data, xKey, series[0], format, type === 'donut'));
      return wrap;
    }
    const width = 640;
    const pad = { top: 16, right: 16, bottom: 30, left: 52 };
    const plotW = width - pad.left - pad.right;
    const plotH = height - pad.top - pad.bottom;
    const svg = el('svg', { viewBox: '0 0 ' + width + ' ' + height, width: '100%', role: 'img', 'aria-label': '图表' });

    const values = [];
    for (const row of data) for (const s of series) { const v = row[s]; if (typeof v === 'number') values.push(v); }
    let minV = Math.min(0, ...values);
    let maxV = Math.max(0, ...values);
    if (stacked) {
      let maxStack = 0, minStack = 0;
      for (const row of data) {
        let pos = 0, neg = 0;
        for (const s of series) { const v = typeof row[s] === 'number' ? row[s] : 0; if (v >= 0) pos += v; else neg += v; }
        maxStack = Math.max(maxStack, pos); minStack = Math.min(minStack, neg);
      }
      minV = minStack; maxV = maxStack;
    }
    const ticks = niceTicks(minV, maxV, 4);
    const tmin = ticks[0], tmax = ticks[ticks.length - 1];
    const y = (v) => pad.top + plotH - ((v - tmin) / (tmax - tmin || 1)) * plotH;
    const n = data.length;

    for (const tick of ticks) {
      svg.appendChild(el('line', { x1: pad.left, x2: width - pad.right, y1: y(tick), y2: y(tick), class: 'bui-chart__grid' }));
      const label = el('text', { x: pad.left - 8, y: y(tick) + 4, 'text-anchor': 'end', class: 'bui-chart__tick' });
      label.textContent = format === 'percent' ? Math.round(tick * 100) + '%' : display(tick);
      svg.appendChild(label);
    }
    const xStep = Math.max(1, Math.ceil(n / 8));
    data.forEach((row, i) => {
      if (i % xStep !== 0 && i !== n - 1) return;
      const cx = type === 'scatter' ? pad.left + 8 + (n > 1 ? (i / (n - 1)) * (plotW - 16) : plotW / 2) : pad.left + (i + 0.5) * (plotW / n);
      const label = el('text', { x: cx, y: height - 10, 'text-anchor': 'middle', class: 'bui-chart__tick' });
      label.textContent = display(row[xKey]);
      svg.appendChild(label);
    });

    if (type === 'bar') {
      const groupW = plotW / n;
      const inner = groupW * 0.72;
      const bandW = stacked ? inner : inner / series.length;
      data.forEach((row, i) => {
        const gx = pad.left + i * groupW + (groupW - inner) / 2;
        if (stacked) {
          let accPos = 0, accNeg = 0;
          series.forEach((s, si) => {
            const v = typeof row[s] === 'number' ? row[s] : 0;
            const base = v >= 0 ? accPos : accNeg;
            if (v >= 0) accPos += v; else accNeg += v;
            const top = Math.min(y(base), y(base + v));
            const h = Math.max(0, Math.abs(y(base + v) - y(base)) - (v !== 0 ? 1 : 0));
            const bar = el('rect', { x: gx, y: top, width: Math.max(1, bandW), height: h, rx: Math.min(4, bandW / 2), fill: seriesColor(si), class: 'bui-chart__bar' });
            bar.appendChild(tooltip('rect', row[xKey] + ' · ' + s + ': ' + display(row[s])));
            svg.appendChild(bar);
          });
        } else {
          series.forEach((s, si) => {
            const v = typeof row[s] === 'number' ? row[s] : 0;
            const top = Math.min(y(0), y(v));
            const h = Math.max(1, Math.abs(y(v) - y(0)));
            const bar = el('rect', { x: gx + si * bandW, y: top, width: Math.max(1, bandW - 2), height: h, rx: Math.min(4, bandW / 2), fill: seriesColor(si), class: 'bui-chart__bar' });
            bar.appendChild(tooltip('rect', row[xKey] + ' · ' + s + ': ' + display(row[s])));
            svg.appendChild(bar);
          });
        }
      });
    } else if (type === 'line' || type === 'area') {
      series.forEach((s, si) => {
        const pts = [];
        data.forEach((row, i) => {
          const v = typeof row[s] === 'number' ? row[s] : null;
          if (v === null) return;
          const cx = pad.left + (i + 0.5) * (plotW / n);
          pts.push([cx, y(v), v, row[xKey]]);
        });
        if (!pts.length) return;
        if (type === 'area') {
          const d = 'M' + pts[0][0] + ' ' + y(0) + ' ' + pts.map(p => 'L' + p[0] + ' ' + p[1]).join(' ') + ' L' + pts[pts.length - 1][0] + ' ' + y(0) + ' Z';
          svg.appendChild(el('path', { d, fill: seriesColor(si), opacity: 0.16 }));
        }
        const path = 'M' + pts.map(p => p[0] + ' ' + p[1]).join(' L');
        svg.appendChild(el('path', { d: path, fill: 'none', stroke: seriesColor(si), 'stroke-width': 2, 'stroke-linejoin': 'round', 'stroke-linecap': 'round' }));
        pts.forEach((p) => {
          const dot = el('circle', { cx: p[0], cy: p[1], r: 4, fill: seriesColor(si), class: 'bui-chart__dot' });
          dot.appendChild(tooltip('circle', p[3] + ' · ' + s + ': ' + display(p[2])));
          svg.appendChild(dot);
        });
      });
    } else if (type === 'scatter') {
      series.forEach((s, si) => {
        data.forEach((row, i) => {
          const v = typeof row[s] === 'number' ? row[s] : null;
          if (v === null) return;
          const cx = pad.left + 8 + (n > 1 ? (i / (n - 1)) * (plotW - 16) : plotW / 2);
          const dot = el('circle', { cx, cy: y(v), r: 5, fill: seriesColor(si), class: 'bui-chart__dot' });
          dot.appendChild(tooltip('circle', row[xKey] + ' · ' + s + ': ' + display(v)));
          svg.appendChild(dot);
        });
      });
    }
    wrap.appendChild(svg);
    return wrap;
  }

  function tooltip(kind, text) {
    const title = el('title');
    title.textContent = text;
    return title;
  }

  function renderPie(data, xKey, valueKey, format, donut) {
    const wrap = html('div', 'bui-chart__pie-wrap');
    const entries = data.map((row) => ({ label: display(row[xKey]), value: Math.max(0, typeof row[valueKey] === 'number' ? row[valueKey] : 0) }));
    const total = entries.reduce((a, b) => a + b.value, 0) || 1;
    const size = 220, cx = size / 2, cy = size / 2, r = 96, inner = donut ? 58 : 0;
    const svg = el('svg', { viewBox: '0 0 ' + size + ' ' + size, width: size, height: size, role: 'img', 'aria-label': '饼图' });
    let angle = -Math.PI / 2;
    entries.forEach((entry, index) => {
      const slice = (entry.value / total) * Math.PI * 2;
      const a0 = angle, a1 = angle + slice;
      angle = a1;
      const large = slice > Math.PI ? 1 : 0;
      const x0 = cx + r * Math.cos(a0), y0 = cy + r * Math.sin(a0);
      const x1 = cx + r * Math.cos(a1), y1 = cy + r * Math.sin(a1);
      let d;
      if (inner) {
        const ix0 = cx + inner * Math.cos(a1), iy0 = cy + inner * Math.sin(a1);
        const ix1 = cx + inner * Math.cos(a0), iy1 = cy + inner * Math.sin(a0);
        d = 'M' + x0 + ' ' + y0 + ' A' + r + ' ' + r + ' 0 ' + large + ' 1 ' + x1 + ' ' + y1 + ' L' + ix0 + ' ' + iy0 + ' A' + inner + ' ' + inner + ' 0 ' + large + ' 0 ' + ix1 + ' ' + iy1 + ' Z';
      } else {
        d = 'M' + cx + ' ' + cy + ' L' + x0 + ' ' + y0 + ' A' + r + ' ' + r + ' 0 ' + large + ' 1 ' + x1 + ' ' + y1 + ' Z';
      }
      const share = format === 'percent' ? Math.round((entry.value / total) * 1000) / 10 + '%' : display(entry.value);
      const path = el('path', { d, fill: seriesColor(index), class: 'bui-chart__slice', stroke: 'var(--bui-surface)', 'stroke-width': 2 });
      path.appendChild(tooltip('path', entry.label + ': ' + share));
      svg.appendChild(path);
    });
    wrap.appendChild(svg);
    const legend = html('div', 'bui-chart__legend');
    entries.forEach((entry, index) => {
      const item = html('div', 'bui-chart__legend-item');
      const swatch = html('span', 'bui-chart__swatch');
      if (swatch.style) swatch.style.background = seriesColor(index);
      const share = format === 'percent' ? Math.round((entry.value / total) * 1000) / 10 + '%' : display(entry.value);
      item.appendChild(swatch);
      item.appendChild(html('span', 'bui-chart__legend-label', entry.label + ' · ' + share));
      legend.appendChild(item);
    });
    wrap.appendChild(legend);
    return wrap;
  }

  const BloraUICharts = { render };
  if (typeof module !== 'undefined' && module.exports) module.exports = BloraUICharts;
  global.BloraUICharts = BloraUICharts;
}(typeof window !== 'undefined' ? window : globalThis));
