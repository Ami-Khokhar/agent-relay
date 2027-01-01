const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const {test} = require('node:test');

function consoleFixture(release) {
  const handlers = {};
  const node = {innerHTML:'', textContent:'', open:false, addEventListener(){}, querySelector(){return null;}, replaceChildren(){}, showModal(){this.open=true;}, close(){this.open=false;}};
  const document = {hidden:false, querySelector(){return node;}, addEventListener(name, fn){handlers[name]=fn;}};
  const context = {document, location:{origin:'http://localhost', protocol:'http:', hostname:'localhost'}, matchMedia:()=>({matches:true, addEventListener(){}}), addEventListener(){}, fetch(){throw Error('unexpected request');}, console};
  const source = fs.readFileSync(process.env.CONSOLE_SCRIPT || 'rust/relay/src/web/console/console.js', 'utf8').replace(/resume\(\);\s*$/, '');
  vm.runInNewContext(source+'\nsnapshot={release:fixture};session="csrf";', Object.assign(context,{fixture:release}));
  return {html:()=>vm.runInNewContext('releaseSection()',context), click:handlers.click, node};
}
const candidate = (state, visible=true) => ({version:'1.3.0', identityDigest:'abc', tag:'v1.3.0', severity:'routine', category:'feature', state, visible});
const base = {currentVersion:'1.2.0', enabled:true, available:true, lastCheckAt:1, nextCheckAt:2, pending:[], approved:null, failureCount:0};

test('update discovery reports uncertainty and respects deferred reminders', () => {
  assert.match(consoleFixture({...base, available:false}).html(), /status is unavailable/);
  const unchecked=consoleFixture({...base, lastCheckAt:null, nextCheckAt:null}).html();
  assert.match(unchecked, /No update check has completed/);
  assert.match(unchecked, /Last check not recorded, next check not scheduled/);
  assert.match(consoleFixture({...base, failureCount:1}).html(), /last update check failed/);
  const deferred=consoleFixture({...base, pending:[candidate('snoozed',false)]}).html();
  assert.doesNotMatch(deferred, /Update 1\.3\.0|up to date/);
  assert.match(deferred, /reminders are deferred/);
  assert.doesNotMatch(consoleFixture({...base, pending:[candidate('held')]}).html(), /release-approve|release-snooze|release-skip/);
  const approved=consoleFixture({...base, approved:candidate('approved'), pending:[candidate('noticed')]}).html();
  assert.match(approved, /Approved update 1\.3\.0/);
  assert.match(approved, /release-switch/);
  const newer=consoleFixture({...base, approved:candidate('approved'), pending:[{...candidate('newer_available',false), version:'1.4.0', snoozeUntil:86401, reminderDeferred:true}]}).html();
  assert.match(newer, /<details class="row"><summary><strong>Update 1\.4\.0/);
  assert.match(newer, /release-switch/);
  assert.match(newer, /release-keep/);
  assert.doesNotMatch(consoleFixture({...base, approved:candidate('approved'), pending:[candidate('snoozed',false)]}).html(), /release-switch/);
  assert.doesNotMatch(approved, /release-approve/);
});

test('approval requires explicit confirmation of the exact release', async () => {
  const f=consoleFixture({...base,pending:[candidate('noticed')]});
  await f.click({target:{closest:()=>({disabled:false,dataset:{act:'release-approve',digest:'abc',version:'1.3.0'}})}});
  assert.match(f.node.innerHTML, /Approve version 1\.3\.0/);
  assert.match(f.node.innerHTML, /exact release identity abc/);
  assert.match(f.node.innerHTML, /Confirm approval/);
});

test('the panel says whether the approved update worked', () => {
  const ended=state=>consoleFixture({...base, lastUpdate:candidate(state)}).html();
  assert.match(ended('activated'), /Update 1\.3\.0 is installed\./);
  assert.match(ended('failed'), /Update 1\.3\.0 failed\. The previous version was restored\./);
  assert.doesNotMatch(consoleFixture(base).html(), /is installed|failed\. The previous/);
  assert.doesNotMatch(ended('failed'), /release-approve|approve it again/);
  const retry={...base, lastUpdate:{...candidate('failed'), retryable:true}};
  assert.match(consoleFixture(retry).html(), /approve it again[\s\S]*data-act="release-approve" data-digest="abc"/);
  assert.match(consoleFixture({...retry, approved:candidate('approved')}).html(), /data-act="release-switch" data-digest="abc"/);
});
