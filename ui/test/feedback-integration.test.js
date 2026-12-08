'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const L = require('../lib.js');

// Execute the production tabstrip keydown callback against a minimal DOM model.
function wiredHandler() {
  const source = fs.readFileSync(path.join(__dirname, '../app.js'), 'utf8');
  const marker = "$('#tabstrip').addEventListener('keydown', ";
  const start = source.indexOf(marker);
  assert.notEqual(start, -1, 'production keydown listener exists');
  const expressionStart = start + marker.length;
  const end = source.indexOf('\n  });', expressionStart);
  assert.notEqual(end, -1, 'production keydown listener closes');
  const expression = source.slice(expressionStart, end + 4).trim();
  let handler;
  const strip = { addEventListener(type, fn) { assert.equal(type, 'keydown'); handler = fn; } };
  const document = { activeElement: null };
  const tabs = [1, 2, 3].map(id => ({ parentNode: { hidden: false, dataset: { id: String(id) } }, focus() { document.activeElement = this; } }));
  const M = { tabs: { active: 2 }, activateTab(id) { this.activated = id; } };
  const $ = () => strip;
  const $$ = () => tabs;
  vm.runInNewContext(`(${expression})`, { $, $$, M, document, Number });
  // expression is the callback; register it exactly as app.js does.
  strip.addEventListener('keydown', vm.runInNewContext(`(${expression})`, { $, $$, M, document, Number }));
  return { handler, tabs, document, M };
}

test('Shift+H/K cycle backward and Shift+J/L cycle forward on the tab strip', () => {
  for (const [key, index] of [['H', 0], ['K', 0], ['J', 2], ['L', 2]]) {
    const { handler, tabs, M, document } = wiredHandler();
    const ev = { key, shiftKey: true, preventDefault() { this.defaultPrevented = true; } };
    handler(ev);
    assert.equal(ev.defaultPrevented, true, key);
    assert.equal(document.activeElement, tabs[index], key);
    assert.equal(M.activated, index + 1, key);
  }
});

test('tab strip leaves plain keys, Ctrl+Tab, and other modifiers alone', () => {
  const { handler, M } = wiredHandler();
  for (const input of [{ key: 'Tab' }, { key: 'Tab', ctrlKey: true }, { key: 'h' },
    { key: 'J', shiftKey: true, ctrlKey: true }, { key: 'K', shiftKey: true, isComposing: true }]) {
    handler({ ...input, preventDefault() { assert.fail(`unexpected interception of ${input.key}`); } });
    assert.equal(M.activated, undefined);
  }
});

test('player shortcuts on a focused tab pass through the strip without changing selection', () => {
  const { handler: stripHandler, tabs, document, M } = wiredHandler();
  document.querySelector = () => null;
  const effects = [];
  const source = fs.readFileSync(path.join(__dirname, '../watch.js'), 'utf8');
  const marker = "window.addEventListener('keydown', ";
  const start = source.indexOf(marker);
  assert.notEqual(start, -1, 'production watch handler exists');
  const end = source.indexOf('\n  });', start);
  assert.notEqual(end, -1, 'production watch handler closes');
  const watchHandler = vm.runInNewContext(`(${source.slice(start + marker.length, end + 4).trim()})`, {
    document, L, cur: { background: false },
    toggleFullscreen: () => effects.push('fullscreen'),
    togglePlay: () => effects.push('play'),
    seekBy: value => effects.push(value),
    toggleTheatre: () => effects.push('theatre'),
  });
  const focused = Object.assign(tabs[1], { tagName: 'BUTTON', type: 'button',
    closest: selector => selector === '#tabstrip button.tab-main' ? focused : null });
  focused.focus();
  for (const [key, effect] of [['f', 'fullscreen'], ['j', -10], ['k', 'play'], ['l', 10], [' ', 'play']]) {
    effects.length = 0;
    const ev = { key, target: document.activeElement, defaultPrevented: false,
      preventDefault() { this.defaultPrevented = true; } };
    stripHandler(ev);
    assert.equal(ev.defaultPrevented, false, `${key}: strip does not intercept`);
    watchHandler(ev);
    assert.deepEqual(effects, [effect], `${key}: expected one player action`);
    assert.equal(ev.defaultPrevented, true, `${key}: native activation is suppressed`);
    assert.equal(document.activeElement, focused);
    assert.equal(M.activated, undefined);
    assert.equal(M.tabs.active, 2);
  }
  effects.length = 0;
  const shiftJ = { key: 'J', shiftKey: true, target: focused,
    preventDefault() { this.defaultPrevented = true; } };
  stripHandler(shiftJ);
  watchHandler(shiftJ);
  assert.equal(M.activated, 3);
  assert.deepEqual(effects, [], 'consumed tab shortcut does not also seek');
  for (const control of ['tab-group-label', 'tab-close']) {
    const button = { tagName: 'BUTTON', type: 'button', className: control,
      closest: selector => selector === '#tabstrip button' ? button : null };
    for (const key of [' ', 't']) {
      const ev = { key, target: button, defaultPrevented: false,
        preventDefault() { this.defaultPrevented = true; } };
      watchHandler(ev);
      assert.equal(ev.defaultPrevented, false, `${control} does not intercept ${JSON.stringify(key)}`);
      assert.deepEqual(effects, [], `${control} dispatches no player action`);
    }
  }
  const button = { tagName: 'BUTTON', type: 'button', closest: () => null };
  const space = { key: ' ', target: button, defaultPrevented: false,
    preventDefault() { this.defaultPrevented = true; } };
  watchHandler(space);
  assert.equal(space.defaultPrevented, false, 'ordinary buttons retain native Space activation');
});
