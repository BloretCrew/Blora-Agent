// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Blora Agent contributors
'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const ui = require('./blora-ui.js');

const CALC = `$monthly = 500
$years = 10
$rate = 5
rows = @Each(@Range(1, $years + 1), "y", {year: y, balance: @Round($monthly * 12 * y * @Pow(1 + $rate / 100, y))})
slider = Slider($monthly, 0, 2000, 100, "每月储蓄", "$")
years = Slider($years, 1, 30, 1, "年数")
rate = Slider($rate, 0, 12, 1, "年收益率", "%")
chart = Chart("area", rows, "year", ["balance"])
total = Title(@Format($monthly * 12 * $years, "currency"), "2xl")
root = Col([Title("储蓄增长计算器", "lg"), total, Caption("按当前参数累计的本金"), slider, years, rate, chart, Button("请帮我调整方案", @ToAssistant("帮我调整储蓄计划"))], 3)
`;

test('parses, validates and evaluates the calculator at defaults', () => {
  const program = ui.parse(CALC);
  assert.equal(ui.validateProgram(program), null);
  const out = ui.evaluate(program, new Map(), 1);
  assert.equal(out.state.get('monthly'), 500);
  assert.equal(out.root.__node, 'Col');
  const children = out.root.args[0];
  assert.equal(ui.display(children[1].args[0]), '$60,000');
  const button = children[7];
  assert.equal(button.__node, 'Button');
  assert.deepEqual(button.args[1].__action, [{ kind: 'to_assistant', message: '帮我调整储蓄计划' }]);
});

test('state overlay changes computed values', () => {
  const program = ui.parse(CALC);
  const state = new Map([['monthly', 1000]]);
  const out = ui.evaluate(program, state, 1);
  assert.equal(ui.display(out.root.args[0][1].args[0]), '$120,000');
});

test('actions produce set steps and list helpers work', () => {
  const program = ui.parse(`$items = ["a", "b"]
picked = @Includes($items, "a")
add = Button("add", @Set($items, @Append($items, "c")))
root = Col([Text(picked), add], 2)`);
  const out = ui.evaluate(program, new Map(), 1);
  assert.equal(out.values.get('picked'), true);
  const button = out.root.args[0][1];
  assert.deepEqual(button.args[1].__action, [{ kind: 'set', var: 'items', value: ['a', 'b', 'c'] }]);
  const after = ui.evaluate(program, new Map([['items', ['a', 'b', 'c']]]), 1);
  assert.equal(ui.display(after.root.args[0][0].args[0]), 'true');
});

test('operators match precedence', () => {
  const program = ui.parse('root = Text(1 + 2 * 3, (1 + 2) * 3, 10 % 3, !false, true ? "a" : "b")');
  const out = ui.evaluate(program, new Map(), 1);
  const args = out.root.args;
  assert.equal(args[0], 7);
  assert.equal(args[1], 9);
  assert.equal(args[2], 1);
  assert.equal(args[3], true);
  assert.equal(args[5 - 1], 'a');
});

test('validation rejects bad programs', () => {
  const cases = [
    ['root = Missing("x")', 'not a component'],
    ['x = Text("a")', 'must define'],
    ['root = Text($nope)', 'before it is declared'],
    ['$n = @Count([1])\nroot = Text($n)', 'must be literals'],
    ['root = Slider(5, 0, 10)', 'must be a $variable'],
    ['root = Text(@Nope(1))', 'not a built-in function'],
    ['$n = 1\nroot = Button("x", @Set($m, 2))', 'undeclared variable'],
  ];
  for (const [source, needle] of cases) {
    const program = ui.parse(source);
    const message = ui.validateProgram(program);
    assert.ok(message && message.includes(needle), source + ' -> ' + message);
  }
});

test('stream parser emits only complete statements', () => {
  let source = '';
  let count = 0;
  for (const ch of CALC) {
    source += ch;
    const { statements } = ui.parseComplete(source);
    count = statements.length;
  }
  assert.equal(count, 10);
});

test('fence finder locates closed and open ui blocks in prose', () => {
  const message = '结论如下。\n\n```blora-ui\nroot = Divider()\n```\n\n后续说明。';
  const blocks = ui.findFences(message);
  assert.equal(blocks.length, 1);
  assert.equal(blocks[0].closed, true);
  assert.equal(ui.fenceBody(message, blocks[0]), 'root = Divider()');
  const partial = '前文\n```blora-ui\nroot = Col([Text("a';
  const open = ui.findFences(partial);
  assert.equal(open.length, 1);
  assert.equal(open[0].closed, false);
  const other = '```js\nconsole.log(1)\n```\n```blora-ui\nroot = Divider()\n```';
  assert.equal(ui.findFences(other).length, 1);
});

test('chart renders an svg element in a fake DOM', () => {
  // Minimal DOM shim good enough for createElement/createElementNS/textContent.
  const makeNode = (tag) => ({
    tag, attrs: {}, children: [], textContent: '',
    style: {},
    setAttribute(k, v) { this.attrs[k] = v; },
    appendChild(child) { this.children.push(child); return child; },
    get className() { return this.attrs.class || ''; },
    set className(v) { this.attrs.class = v; },
  });
  global.document = {
    createElement: (tag) => makeNode(tag),
    createElementNS: (_ns, tag) => makeNode(tag),
  };
  const charts = require('./blora-ui-charts.js');
  const wrapper = charts.render(['bar', [{ x: 'A', y: 3 }, { x: 'B', y: 5 }], 'x', ['y']]);
  assert.equal(wrapper.className, 'bui-chart bui-chart--bar');
  assert.equal(wrapper.children[0].tag, 'svg');
  const pie = charts.render(['pie', [{ x: 'A', y: 1 }, { x: 'B', y: 2 }], 'x', ['y'], 'percent']);
  const pieWrap = pie.children.find(c => c.tag === 'div');
  assert.equal(pieWrap.children.find(c => c.tag === 'svg').children.filter(c => c.tag === 'path').length, 2);
  delete global.document;
});

// Shared semantic vectors: the same JSON file is consumed by the Rust tests
// (crates/blora-ui-lang/tests/lang.rs) so the two evaluators cannot drift.
const VECTORS = require('../crates/blora-ui-lang/tests/vectors/semantics.json');

function canonicalValue(value) {
  if (value && typeof value === 'object' && typeof value.__node === 'string') {
    return value.__node + '(' + value.args.map(canonicalValue).join(',') + ')';
  }
  if (value && typeof value === 'object' && Array.isArray(value.__action)) {
    return value.__action.map((step) => {
      if (step.kind === 'set') return 'Set(' + step.var + '=' + canonicalValue(step.value) + ')';
      if (step.kind === 'reset') return 'Reset(' + (step.var || '') + ')';
      if (step.kind === 'to_assistant') return 'ToAssistant(' + step.message + ')';
      if (step.kind === 'open_url') return 'OpenUrl(' + step.url + ')';
      if (step.kind === 'copy_to_clipboard') return 'CopyToClipboard(' + step.text + ')';
      return step.kind;
    }).join(';');
  }
  if (Array.isArray(value)) return '[' + value.map(canonicalValue).join(',') + ']';
  if (value && typeof value === 'object') {
    return '{' + Object.keys(value).map(k => k + ':' + canonicalValue(value[k])).join(',') + '}';
  }
  if (typeof value === 'string') return JSON.stringify(value);
  if (value === null || value === undefined) return 'null';
  if (typeof value === 'boolean') return value ? 'true' : 'false';
  if (typeof value === 'number') return ui.formatNumber(value);
  return String(value);
}

test('shared semantic vectors match the JS evaluator', () => {
  for (const c of VECTORS.cases) {
    const program = ui.parse(c.program);
    const invalid = ui.validateProgram(program);
    assert.equal(invalid, null, c.name + ': ' + invalid);
    const out = ui.evaluate(program, new Map(Object.entries(c.state || {})), 1);
    assert.equal(canonicalValue(out.root), c.expect_root, c.name);
  }
  for (const c of VECTORS.invalid) {
    let rejected = false;
    let message = '';
    try {
      const program = ui.parse(c.program);
      message = ui.validateProgram(program) || '';
      rejected = !!message;
    } catch (error) {
      rejected = true;
      message = error.message;
    }
    assert.ok(rejected, c.name + ' should be rejected');
  }
});

test('partial streaming programs validate without whole-program rules', () => {
  const partial = '$n = 5\nslider = Slider($n, 0, 10, 1, "n")\n';
  const program = ui.parse(partial);
  assert.ok(ui.validateProgram(program) !== null, 'full validation requires root');
  assert.equal(ui.validateProgram(program, { partial: true }), null);
  // Statement-level rules still apply while streaming.
  const bad = ui.parse('$n = 5\nslider = Slider(3, 0, 10)\n');
  assert.ok((ui.validateProgram(bad, { partial: true }) || '').includes('must be a $variable'));
});

const REGISTRY = require('../crates/blora-ui-lang/tests/vectors/registry.json');

test('shared registry matches the JS tables', () => {
  const reg = ui.registry;
  assert.deepEqual(Object.keys(reg.COMPONENT_ARITY).sort(), REGISTRY.components.map(c => c.name).sort());
  for (const comp of REGISTRY.components) {
    const arity = reg.COMPONENT_ARITY[comp.name];
    const required = comp.params.filter(p => p.required).length;
    assert.deepEqual(arity, [required, comp.params.length], comp.name + ' arity');
    const choices = {};
    comp.params.forEach((p, index) => { if (p.choices) choices[index] = p.choices; });
    assert.deepEqual(reg.COMPONENT_CHOICES[comp.name] || {}, choices, comp.name + ' choices');
  }
  assert.deepEqual(Object.keys(reg.FUNCTION_ARITY).sort(), REGISTRY.functions.map(f => f.name).sort());
  for (const fn of REGISTRY.functions) {
    assert.deepEqual(reg.FUNCTION_ARITY[fn.name], [fn.min_args, fn.max_args], '@' + fn.name + ' arity');
  }
});
