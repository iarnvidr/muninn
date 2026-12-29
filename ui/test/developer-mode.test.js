'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const L = require('../lib.js');

test('Diagnostics is not in the static navigation', () => {
  const html = fs.readFileSync(path.join(__dirname, '../index.html'), 'utf8');
  assert.ok(html.includes('data-page="settings"'));
  assert.ok(!html.includes('data-page="diagnostics"'));
});

test('one Social destination hosts both feeds even with developer mode off', () => {
  const html = fs.readFileSync(path.join(__dirname, '../index.html'), 'utf8');
  const sidebar = html.split('id="side-nav"')[1].split('</div>')[0];
  const pages = Array.from(sidebar.matchAll(/data-page="([^"]+)"/g), m => m[1]);
  assert.deepEqual(pages, L.sidebarPages({ developer_mode: false }));
  assert.ok(pages.includes('social'));
  assert.equal(L.resolvePage('social', {}), 'social');
  assert.ok(!pages.includes('instagram') && !pages.includes('tiktok'));
});

test('developer mode defaults off and gates the sidebar', () => {
  for (const settings of [undefined, null, {}, { developer_mode: false }, { developer_mode: 'yes' }]) {
    assert.equal(L.developerMode(settings), false);
    assert.ok(!L.sidebarPages(settings).includes('diagnostics'));
  }
  const on = L.sidebarPages({ developer_mode: true });
  assert.ok(!on.includes('diagnostics'));
});

test('turning developer mode off while Diagnostics is open falls back to Settings', () => {
  assert.equal(L.resolvePage('diagnostics', { developer_mode: true }), 'diagnostics');
  assert.equal(L.resolvePage('diagnostics', { developer_mode: false }), 'settings');
  assert.equal(L.resolvePage('diagnostics', undefined), 'settings');
  assert.equal(L.resolvePage('library', { developer_mode: false }), 'library');
  assert.equal(L.resolvePage(null, {}), null);
  assert.equal(L.pageAllowed('settings', {}), true);
});

test('the Developer switch is a persisted settings field and patches by itself', () => {
  const field = L.SETTINGS_FIELDS.find(f => f.key === 'developer_mode');
  assert.equal(field.kind, 'bool');
  assert.equal(field.group, 'Developer');
  const orig = { developer_mode: false };
  const result = L.settingsPatch([field], orig, { developer_mode: true });
  assert.deepEqual(result.patch, { developer_mode: true });
});

test('yt-dlp request context checkbox is a persisted boolean setting', () => {
  const field = L.SETTINGS_FIELDS.find(f => f.key === 'ytdlp_request_context');
  assert.equal(field.kind, 'bool');
  const result = L.settingsPatch([field], { ytdlp_request_context: false }, { ytdlp_request_context: true });
  assert.deepEqual(result.patch, { ytdlp_request_context: true });
});

test('export outcomes: saved path, harmless cancel, clear errors', () => {
  assert.deepEqual(L.exportOutcome({ status: 'saved', path: '/tmp/x.zip' }), { kind: 'ok', text: 'Saved diagnostics to /tmp/x.zip' });
  assert.deepEqual(L.exportOutcome({ status: 'cancelled' }), { kind: 'info', text: '' });
  assert.equal(L.exportOutcome(null, 'File exists').kind, 'error');
  assert.match(L.exportOutcome(null, new Error('disk full')).text, /disk full/);
  assert.equal(L.exportOutcome(undefined).kind, 'error');
});
