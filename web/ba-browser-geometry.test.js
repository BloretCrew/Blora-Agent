const test = require('node:test');
const assert = require('node:assert/strict');
const geo = require('./ba-browser-geometry.js');

test('fitScale fits page inside stage and clamps extremes', () => {
  assert.equal(geo.fitScale(1000, 700, 1280, 800, 20), 0.765625);
  assert.ok(geo.fitScale(100, 100, 1280, 800) >= 0.15);
});

test('toSurface and toPage are inverse', () => {
  const scale = 0.5;
  const rect = { x: 100, y: 40, width: 320, height: 48 };
  const box = geo.toSurface(rect, scale);
  assert.deepEqual(box, { left: 50, top: 20, width: 160, height: 24 });
  const p = geo.toPage(box.left + 80, box.top + 12, { left: 0, top: 0 }, scale);
  assert.equal(p.x, 260);
  assert.equal(p.y, 64);
});

test('handleAt finds corner and edge handles', () => {
  const rect = { x: 10, y: 20, width: 100, height: 60 };
  const box = { left: 0, top: 0 };
  assert.equal(geo.handleAt(10, 20, rect, 1, box), 'nw');
  assert.equal(geo.handleAt(110, 50, rect, 1, box), 'e');
  assert.equal(geo.handleAt(60, 80, rect, 1, box), 's');
  assert.equal(geo.handleAt(50, 50, rect, 1, box), null);
});

test('moveRect and resizeRect preserve opposite edges', () => {
  const start = { x: 100, y: 100, width: 200, height: 80 };
  assert.deepEqual(geo.moveRect(start, 12, -8), { x: 112, y: 92, width: 200, height: 80 });
  assert.deepEqual(geo.resizeRect(start, 'se', 30, 20), { x: 100, y: 100, width: 230, height: 100 });
  assert.deepEqual(geo.resizeRect(start, 'nw', 20, 10), { x: 120, y: 110, width: 180, height: 70 });
  assert.deepEqual(geo.resizeRect(start, 'w', 300, 0), { x: 292, y: 100, width: 8, height: 80 });
});

test('parseTranslate handles none and two values', () => {
  assert.deepEqual(geo.parseTranslate('none'), [0, 0]);
  assert.deepEqual(geo.parseTranslate('12px 8px'), [12, 8]);
  assert.deepEqual(geo.parseTranslate('12px'), [12, 12]);
});
