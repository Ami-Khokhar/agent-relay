const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const {test} = require('node:test');

function fixture() {
  const handlers = {};
  const node = {innerHTML:'', textContent:'', open:false, dataset:{}, addEventListener(){}, querySelector(){return null;}, querySelectorAll(){return [];}, replaceChildren(){}, showModal(){this.open=true;}, close(){this.open=false;}};
  const document = {hidden:false, querySelector(){return node;}, addEventListener(name, fn){handlers[name]=fn;}};
  const context = {document, location:{origin:'http://localhost', protocol:'http:', hostname:'localhost'}, matchMedia:()=>({matches:true, addEventListener(){}}), addEventListener(){}, fetch(){throw Error('unexpected request');}, console};
  const source = fs.readFileSync(process.env.CONSOLE_SCRIPT || 'src/console/console.js', 'utf8').replace(/resume\(\);\s*$/, '');
  vm.runInNewContext(source, context);
  const snapshot = {
    capabilities:{teamBoard:true, conversations:true, conversationText:false, keys:true, keysWrite:false, doorway:true, jobDeny:false, approval:false},
    teams:[{id:'team1', name:'Team team1', status:'build'}],
    conversations:[], keys:[], jobs:[], profiles:[], tasks:[], questions:[]
  };
  const trace = {
    runId:'team1', name:'Team team1', status:'build', source:'team', truncated:false,
    tasks:[{id:'task1', teamId:'team1', participant:'worker', status:'not_started', updatedAt:2, dependencies:[]}],
    events:[
      {id:'e1', seq:1, kind:'created', actor:'lead', recipient:null, threadId:null, assignmentId:null, createdAt:1, source:'team'},
      {id:'e2', seq:2, kind:'assignment', actor:'lead', recipient:'worker', threadId:null, assignmentId:'task1', createdAt:2, source:'team'},
      {id:'e3', seq:3, kind:'message', actor:'worker', recipient:'lead', threadId:'thread1', assignmentId:null, createdAt:3, source:'team'}
    ]
  };
  vm.runInNewContext('snapshot=fixture.snapshot; session="csrf"; page="trace"; selectedRun="team1"; traceLoad={runId:"team1", data:fixture.trace, error:""};', Object.assign(context, {fixture:{snapshot, trace}}));
  return {html:()=>vm.runInNewContext('trace()', context), context, handlers, node};
}

test('run trace lists activity and hides later events while inspecting history', () => {
  const view = fixture();
  const latest = view.html();
  assert.match(latest, /Activity/);
  assert.match(latest, /created/);
  assert.match(latest, /assignment/);
  assert.match(latest, /message/);
  assert.match(latest, /Search/);
  vm.runInNewContext('selectedEvent="e2"', view.context);
  const history = view.html();
  assert.match(history, /Inspecting history/);
  assert.match(history, /assignment/);
  assert.doesNotMatch(history, />message</);
  assert.match(history, /Latest/);
  assert.match(history, /task1/);
  assert.match(history, /worker/);
});

test('search keeps matching activity and the inspector shows event evidence', () => {
  const view = fixture();
  vm.runInNewContext('traceQuery="assignment"; selectedEvent="e2"', view.context);
  const html = view.html();
  assert.match(html, /assignment/);
  assert.doesNotMatch(html, />created</);
  assert.match(html, /Actor/);
  assert.match(html, /lead/);
  assert.match(html, /Source/);
  assert.match(html, /team/);
  assert.match(html, /task1/);
  vm.runInNewContext('traceQuery="assignment"; selectedEvent="e3"', view.context);
  const filtered = view.html();
  assert.match(filtered, /No matching tasks/);
  assert.doesNotMatch(filtered, /Kind<\/dt><dd>message/);
  assert.match(filtered, /assignment/);
});

test('mergeTrace deduplicates by stable event id and keeps ascending sequence order', () => {
  const view = fixture();
  const merged = vm.runInNewContext(`mergeTrace(fixture.trace, {
    runId:'team1', name:'Team team1', status:'review', source:'team', truncated:false,
    tasks:[{id:'task1', teamId:'team1', participant:'worker', status:'completed', updatedAt:5, dependencies:['setup']}],
    events:[
      {id:'e3', seq:3, kind:'message', actor:'worker', recipient:'lead', threadId:'thread1', assignmentId:null, createdAt:3, source:'team'},
      {id:'e4', seq:4, kind:'artifact', actor:'worker', recipient:null, threadId:null, assignmentId:'task1', createdAt:4, source:'team'}
    ]
  })`, view.context);
  assert.deepEqual(Array.from(merged.events, e => e.id), ['e1', 'e2', 'e3', 'e4']);
  assert.equal(merged.status, 'review');
  assert.equal(merged.tasks[0].status, 'completed');
});

test('incremental catchup uses after_seq, keeps historical selection stable, and recovers from stale errors', async () => {
  const view = fixture();
  const calls = [];
  let failNext = false;
  let scheduled = 0;
  view.context.AbortSignal = AbortSignal;
  view.context.setTimeout = () => ++scheduled;
  view.context.clearTimeout = () => {};
  view.context.navigator = {onLine: true};
  view.context.fetch = async (url) => {
    calls.push(url);
    if (failNext) {
      failNext = false;
      return {ok: false, status: 503, json: async () => ({error: 'lab_unavailable'})};
    }
    return {
      ok: true,
      status: 200,
      json: async () => ({
        runId: 'team1', name: 'Team team1', status: 'build', source: 'team', truncated: false,
        tasks: [{id: 'task1', teamId: 'team1', participant: 'worker', status: 'running', updatedAt: 5, dependencies: ['dep0']}],
        events: [
          {id: 'e3', seq: 3, kind: 'message', actor: 'worker', recipient: 'lead', threadId: 'thread1', assignmentId: null, createdAt: 3, source: 'team'},
          {id: 'e4', seq: 4, kind: 'artifact', actor: 'worker', recipient: null, threadId: null, assignmentId: 'task1', createdAt: 4, source: 'team'}
        ]
      })
    };
  };
  vm.runInNewContext('selectedEvent="e2"', view.context);
  await vm.runInNewContext('readTrace({incremental:true})', view.context);
  assert.equal(calls[0], 'http://localhost/api/console/v1/trace/team1?after_seq=3');
  assert.equal(vm.runInNewContext('selectedEvent', view.context), 'e2');
  assert.equal(vm.runInNewContext('traceStatus', view.context), 'live');
  const duringHistory = view.html();
  assert.match(duringHistory, /2 newer events hidden/);
  assert.doesNotMatch(duringHistory, />artifact</);

  failNext = true;
  await vm.runInNewContext('readTrace({incremental:true})', view.context);
  assert.equal(calls[1], 'http://localhost/api/console/v1/trace/team1?after_seq=4');
  assert.equal(vm.runInNewContext('traceStatus', view.context), 'stale');
  assert.equal(vm.runInNewContext('traceLoad.data.events.length', view.context), 4);
  assert.match(view.html(), /Stale/);

  view.context.navigator = {onLine: false};
  await vm.runInNewContext('readTrace({incremental:true})', view.context);
  assert.equal(vm.runInNewContext('traceStatus', view.context), 'offline');
  assert.match(view.html(), /Offline/);

  view.context.navigator = {onLine: true};
  await vm.runInNewContext('readTrace({incremental:true})', view.context);
  assert.equal(vm.runInNewContext('traceStatus', view.context), 'live');
  assert.equal(vm.runInNewContext('traceLoad.data.events.length', view.context), 4);

  const beforePause = scheduled;
  vm.runInNewContext('tracePaused=true', view.context);
  await vm.runInNewContext('readTrace({incremental:true})', view.context);
  assert.equal(vm.runInNewContext('traceStatus', view.context), 'paused');
  assert.equal(scheduled, beforePause);

  vm.runInNewContext('selectedEvent=null', view.context);
  const latestHtml = view.html();
  assert.match(latestHtml, /Agent lanes/);
  assert.match(latestHtml, /Depends on: dep0/);
  assert.match(latestHtml, /artifact/);
});
