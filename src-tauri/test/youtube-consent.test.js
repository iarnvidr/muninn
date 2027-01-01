'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const source = fs.readFileSync(path.join(__dirname, '..', 'youtube-consent.js'), 'utf8');

function run({host='www.youtube.com', frame=false, label, buttons=[], stored=null}={}) {
  const clicked = [], timers = [];
  const window = {ytInitialData:{interstitial:{consentBumpV2Renderer:{
    disableP13nButton:{buttonRenderer:{text:{simpleText:label}}}
  }}}};
  window.top = frame ? {} : window;
  const document = { readyState:'complete', querySelector(selector) {
    assert.equal(selector, 'ytd-consent-bump-v2-lightbox');
    return buttons.length ? {querySelectorAll:()=>buttons.map(textContent=>({
      textContent, getClientRects:()=>[{}], click:()=>clicked.push(textContent)
    }))} : null;
  }};
  const sessionStorage = {getItem:()=>stored, setItem:(_, value)=>{stored=value;}};
  vm.runInNewContext(source, {window,document,location:{host,protocol:'https:'},
    sessionStorage,setTimeout:fn=>timers.push(fn)});
  return {clicked, timers, stored:()=>stored};
}

test('declines a delayed Danish lightbox once, irrespective of button order', () => {
  const buttons = [];
  const page = run({buttons});
  buttons.push('Acceptér alle','Afvis alle');
  page.timers.shift()();
  assert.deepEqual(page.clicked,['Afvis alle']);
  assert.equal(page.timers.length,0);
  assert.deepEqual(run({buttons,stored:page.stored()}).clicked,[]);
});

test('uses the localized disable-personalization label and leaves ambiguous prompts alone', () => {
  assert.deepEqual(run({buttons:['Alle ablehnen','Alle akzeptieren'],label:'Alle ablehnen'}).clicked,['Alle ablehnen']);
  for (const buttons of [['Accept all'],['Reject all','Reject all'],['Reject all cookies later']]) {
    const page = run({buttons});
    for (let i=0; i<55 && page.timers.length; i++) page.timers.shift()();
    assert.deepEqual(page.clicked,[]);
    assert.equal(page.timers.length,0);
  }
});

test('only touches YouTube top-level anonymous browsing documents', () => {
  for (const overrides of [{host:'accounts.google.com'}, {host:'www.youtube.com.example'}, {frame:true}]) {
    const page = run({...overrides,buttons:['Reject all']});
    assert.deepEqual(page.clicked,[]);
    assert.equal(page.timers.length,0);
  }
});
