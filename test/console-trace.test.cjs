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

test('decision inbox and trace blocker link to the same request and show observed resumption', () => {
  const view = fixture();
  vm.runInNewContext(`
    snapshot.questions = [{id: 'q1', teamId: 'team1', question: 'Ship on Friday?'}];
    snapshot.tasks = [{id: 'task1', teamId: 'team1', participant: 'worker', status: 'blocked', updatedAt: 2, dependencies: []}];
    traceLoad.data.events.push({id: 'q1', seq: 4, kind: 'user_question', actor: 'lead', recipient: null, threadId: null, assignmentId: null, createdAt: 4, source: 'team'});
    selectedEvent = 'q1';
  `, view.context);
  const boardHtml = vm.runInNewContext('board()', view.context);
  assert.match(boardHtml, /Awaiting decision/);
  assert.match(boardHtml, /Ship on Friday\?/);
  assert.match(boardHtml, /data-act="question-trace" data-team="team1" data-id="q1"/);
  assert.match(boardHtml, /Resolve in console \(API unavailable\)/);
  const waitingTrace = view.html();
  assert.match(waitingTrace, /1 decision needed/);
  assert.match(waitingTrace, /Open q1/);
  assert.match(waitingTrace, /No — worker waiting for next execution event/);
  vm.runInNewContext(`
    traceLoad.data.events.push({id: 'e5', seq: 5, kind: 'artifact', actor: 'worker', recipient: null, threadId: null, assignmentId: 'task1', createdAt: 5, source: 'team'});
  `, view.context);
  const resumedTrace = view.html();
  assert.match(resumedTrace, /Observed at #5 \(artifact\)/);
});

test('buildRunExport scopes strictly to the selected run and excludes secrets, bodies, and other runs', () => {
  const view = fixture();
  const exported = vm.runInNewContext(`
    session = 'super-secret-csrf-token';
    snapshot.keys = [{name: 'k1', revision: 'rev1', active: true, profiles: ['toy'], expiresAt: 999}];
    buildRunExport({
      runId: 'team1', name: 'Team team1', status: 'build', source: 'team', truncated: false,
      tasks: [
        {id: 'task1', teamId: 'team1', participant: 'worker', status: 'running', updatedAt: 2, dependencies: ['dep1'], secret: 'nope'},
        {id: 'otherTask', teamId: 'other-run', participant: 'other', status: 'running', updatedAt: 3, dependencies: []}
      ],
      events: [
        {id: 'e1', seq: 1, kind: 'created', actor: 'lead', recipient: null, threadId: null, assignmentId: null, createdAt: 1, source: 'team', body: 'leak-body'}
      ]
    }, '2026-12-31T00:00:00.000Z')
  `, view.context);
  const encoded = JSON.stringify(exported);
  assert.equal(exported.schema, 'agent-relay.console.run-trace.v1');
  assert.equal(exported.run.id, 'team1');
  assert.deepEqual(Array.from(exported.tasks, t => t.id), ['task1']);
  assert.deepEqual(Array.from(exported.events, e => e.id), ['e1']);
  assert.ok(!encoded.includes('other-run'));
  assert.ok(!encoded.includes('otherTask'));
  assert.ok(!encoded.includes('super-secret-csrf-token'));
  assert.ok(!encoded.includes('leak-body'));
  assert.ok(!encoded.includes('rev1'));
});

test('decision inbox enables resolve when teamWrite is true and handles success and 409 conflict', async () => {
  const view = fixture();
  const requests = [];
  let nextStatus = 200;
  let nextBody = {ok: true, teamId: 'team1', questionId: 'q1', eventId: 'ans1', seq: 5, idempotent: false};
  view.context.AbortSignal = AbortSignal;
  view.context.FormData = class {
    constructor(form) { this._m = form._fields; }
    get(k) { return this._m[k]; }
    getAll() { return []; }
  };
  view.context.fetch = async (url, opts) => {
    requests.push({url, method: opts.method, headers: opts.headers, body: opts.body});
    if (url.endsWith('/summary')) {
      return {ok: true, status: 200, json: async () => view.context.fixture.snapshot};
    }
    return {ok: nextStatus === 200, status: nextStatus, json: async () => nextBody};
  };
  vm.runInNewContext(`
    snapshot.capabilities.teamWrite = true;
    snapshot.capabilities.conversationText = true;
    snapshot.questions = [{id: 'q1', teamId: 'team1', question: 'Ship on Friday?'}];
    snapshot.tasks = [{id: 'task1', teamId: 'team1', participant: 'worker', status: 'blocked', updatedAt: 2, dependencies: []}];
    page = 'board';
  `, view.context);
  const boardHtml = vm.runInNewContext('board()', view.context);
  assert.match(boardHtml, /data-act="question-resolve" data-team="team1" data-id="q1"/);
  assert.doesNotMatch(boardHtml, /Resolve in console \(API unavailable\)/);

  vm.runInNewContext('openDecisionResolve("team1", "q1")', view.context);
  assert.equal(view.node.open, true);
  assert.match(view.node.innerHTML, /Confirm resolution/);

  await vm.runInNewContext('commit({_fields:{answer:"Ship Friday"}, querySelectorAll(){return [];}})', view.context);
  assert.equal(requests[0].url, 'http://localhost/api/console/v1/decisions/resolve');
  assert.equal(requests[0].method, 'POST');
  assert.equal(requests[0].headers['X-Console-CSRF'], 'csrf');
  assert.deepEqual(JSON.parse(requests[0].body), {teamId: 'team1', questionId: 'q1', answer: 'Ship Friday'});
  assert.equal(vm.runInNewContext('notice', view.context), 'Decision recorded.');

  // Stale conflict (409) surfaces clear message.
  nextStatus = 409;
  nextBody = {error: 'operation_not_available'};
  vm.runInNewContext('openDecisionResolve("team1", "q1")', view.context);
  await vm.runInNewContext('commit({_fields:{answer:"Hold"}, querySelectorAll(){return [];}})', view.context);
  assert.match(vm.runInNewContext('notice', view.context), /already resolved or the run is closed/);
});

test('composer shows nested project paths, destination, audience, shared threads, and responsive layouts', () => {
  const view = fixture();
  const css = fs.readFileSync(process.env.CONSOLE_STYLE || 'src/console/console.css', 'utf8');
  assert.match(css, /\.composer-grid\{display:grid;grid-template-columns:minmax\(0,1fr\) minmax\(0,1fr\)/);
  assert.match(css, /@media\(max-width:670px\)\{\.composer-grid\{grid-template-columns:1fr\}\}/);
  const project = (id, name, parentId, path, pathIds, teamIds) => ({id, name, parentId, path, pathIds, participants: teamIds.length ? ['worker'] : [], teamIds, sessionIds: []});
  view.context.fixture.projects = [
    project('root', 'Root', null, 'Root', ['root'], []),
    project('shared-a', 'Shared', 'root', 'Root / Shared', ['root', 'shared-a'], ['team1']),
    project('shared-b', 'Shared', 'root', 'Root / Shared', ['root', 'shared-b'], ['team1']),
    project('other', 'Shared', 'root', 'Root / Shared', ['root', 'other'], [])
  ];
  vm.runInNewContext(`
    snapshot.capabilities.teamWrite = true;
    snapshot.projects = fixture.projects;
    snapshot.conversations = [{id:'thread-shared', teamId:'team1', status:'open', visibility:'team'}, {id:'thread-direct', teamId:'team1', status:'open', visibility:'direct'}];
    traceLoad.data.participants = ['lead', 'worker', 'peer'];
  `, view.context);
  const html = view.html();
  assert.match(html, /id="composer-project"/);
  assert.match(html, /Root \/ Shared · shared-a/);
  assert.match(html, /Root \/ Shared · shared-b/);
  assert.doesNotMatch(html, /Root \/ Shared · other/);
  assert.match(html, /No project selected/);
  assert.match(html, /Individual · worker/);
  assert.match(html, /Team · start fresh conversation/);
  assert.match(html, /Team · existing shared thread thread-shared/);
  assert.doesNotMatch(html, /thread-direct/);
  assert.match(html, /Direct message addressed to worker/);
  assert.match(html, /Starting a fresh conversation/);
  view.handlers.change({target:{id:'composer-project', value:'shared-b'}});
  assert.match(view.html(), /<strong>Root \/ Shared<\/strong> <span class="muted">· shared-b<\/span>/);
  view.handlers.change({target:{id:'composer-destination', value:'direct:peer'}});
  assert.match(view.html(), /Direct message addressed to peer\. Delivered only to that participant\./);
  assert.match(view.html(), /Starting a fresh conversation/);
  view.handlers.change({target:{id:'composer-destination', value:'team:thread-shared'}});
  const shared = view.html();
  assert.match(shared, /Existing conversation/);
  assert.match(shared, /Existing shared thread thread-shared\. All run participants can read it: lead, worker, peer\./);
});

test('composer sends addressed, shared-thread and fresh team messages and never redirects stale drafts', async () => {
  const view = fixture();
  const requests = [];
  Object.assign(view.context, {
    AbortSignal, setTimeout: () => 1, clearTimeout: () => {}, navigator: {onLine: true},
    FormData: class { constructor(form) { this._m = form._fields; } get(k) { return this._m[k]; } },
    fetch: async (url, opts) => {
      if (!url.includes('/messages')) return {ok: true, status: 200, json: async () => ({...view.context.fixture.trace, participants: ['lead', 'worker', 'peer']})};
      requests.push({url, method: opts.method, body: JSON.parse(opts.body)});
      return {ok: true, status: 200, json: async () => ({ok: true})};
    }
  });
  const project = (id, pathIds) => ({id, name: 'Shared', parentId: 'root', path: 'Root / Shared', pathIds, participants: [], teamIds: ['team1'], sessionIds: []});
  view.context.fixture.projects = [project('shared-a', ['root', 'shared-a']), project('shared-b', ['root', 'shared-b'])];
  vm.runInNewContext(`
    snapshot.capabilities.teamWrite = true;
    snapshot.projects = fixture.projects;
    snapshot.conversations = [{id:'thread-shared', teamId:'team1', status:'open', visibility:'team'}];
    traceLoad.data.participants = ['lead', 'worker', 'peer'];
  `, view.context);
  await vm.runInNewContext('sendComposerMessage({_fields:{destination:"direct:peer",projectId:"",body:"Hi peer"}})', view.context);
  assert.deepEqual(requests[0].body, {teamId: 'team1', recipient: 'peer', body: 'Hi peer'});
  assert.equal(vm.runInNewContext('notice', view.context), 'Message sent to peer.');
  await vm.runInNewContext('sendComposerMessage({_fields:{destination:"team:thread-shared",projectId:"shared-b",body:"Shared reply"}})', view.context);
  assert.deepEqual(requests[1].body, {teamId: 'team1', visibility: 'team', threadId: 'thread-shared', body: 'Shared reply'});
  assert.equal(vm.runInNewContext('notice', view.context), 'Reply sent to shared thread thread-shared.');
  await vm.runInNewContext('sendComposerMessage({_fields:{destination:"team:new",projectId:"shared-a",body:"Fresh team note"}})', view.context);
  assert.deepEqual(requests[2].body, {teamId: 'team1', visibility: 'team', body: 'Fresh team note'});
  assert.equal(vm.runInNewContext('notice', view.context), 'Shared team message sent.');

  // A destination or project that disappears blocks sending and preserves the draft text.
  vm.runInNewContext(`composerDrafts.set('team1', {destination:'direct:ghost', recipient:'ghost', projectId:'', body:'Do not redirect'})`, view.context);
  let html = view.html();
  assert.match(html, /Saved destination is no longer available\. Your draft was kept and will not be sent elsewhere\./);
  assert.match(html, /Do not redirect/);
  assert.match(html, /<button class="btn primary" type="submit" disabled>Send message<\/button>/);
  const count = requests.length;
  await vm.runInNewContext('sendComposerMessage({_fields:{destination:"direct:ghost",projectId:"",body:"Do not redirect"}})', view.context);
  assert.equal(requests.length, count);
  assert.equal(vm.runInNewContext('composerDrafts.get("team1").body', view.context), 'Do not redirect');
  assert.match(vm.runInNewContext('composerError', view.context), /Saved destination is no longer available/);
  view.handlers.change({target:{id:'composer-destination', value:'direct:worker'}});
  assert.equal(vm.runInNewContext('composerDrafts.get("team1").destination', view.context), 'direct:worker');
  assert.equal(vm.runInNewContext('composerDrafts.get("team1").body', view.context), 'Do not redirect');
  assert.doesNotMatch(view.html(), /id="composer-stale"/);
  vm.runInNewContext(`snapshot.projects = snapshot.projects.filter(p => p.id !== 'shared-b'); composerDrafts.set('team1', {destination:'team:new', projectId:'shared-b', projectPath:'Root / Shared', body:'Project draft'})`, view.context);
  html = view.html();
  assert.match(html, /Saved project is no longer linked to this run\. Your draft was kept; choose a project or No project before sending\./);
  assert.match(html, /<strong>Root \/ Shared<\/strong> <span class="muted">· shared-b<\/span>/);
  assert.match(html, /<button class="btn primary" type="submit" disabled>Send message<\/button>/);
  await vm.runInNewContext('sendComposerMessage({_fields:{destination:"team:new",projectId:"shared-b",body:"Project draft"}})', view.context);
  assert.equal(requests.length, count);
  assert.equal(vm.runInNewContext('composerDrafts.get("team1").body', view.context), 'Project draft');
  view.handlers.change({target:{id:'composer-project', value:''}});
  assert.equal(vm.runInNewContext('composerDrafts.get("team1").projectId', view.context), '');
  assert.equal(vm.runInNewContext('composerDrafts.get("team1").body', view.context), 'Project draft');
  assert.doesNotMatch(view.html(), /id="composer-stale"/);
});

test('activity message composer handles disabled state, per-run drafts, send, and error preservation', async () => {
  const view = fixture();
  // Disabled when teamWrite is false
  assert.match(view.html(), /Send message \(disabled\)/);
  assert.match(view.html(), /--allow-team-writes/);

  const requests = [];
  let nextStatus = 200;
  let nextBody = {ok: true, teamId: 'team1', eventId: 'm1', seq: 4, threadId: 'm1', recipient: 'worker'};
  view.context.AbortSignal = AbortSignal;
  view.context.setTimeout = () => 1;
  view.context.clearTimeout = () => {};
  view.context.navigator = {onLine: true};
  view.context.FormData = class {
    constructor(form) { this._m = form._fields; }
    get(k) { return this._m[k]; }
  };
  view.context.fetch = async (url, opts) => {
    requests.push({url, method: opts.method, headers: opts.headers, body: opts.body});
    if (url.includes('/trace/team1')) {
      return {
        ok: true, status: 200,
        json: async () => ({
          ...view.context.fixture.trace,
          participants: ['lead', 'worker'],
          events: [{id: 'm1', seq: 4, kind: 'message', actor: 'lead', recipient: 'worker', threadId: 'm1', assignmentId: null, createdAt: 4, source: 'team'}]
        })
      };
    }
    return {ok: nextStatus === 200, status: nextStatus, json: async () => nextBody};
  };

  vm.runInNewContext(`
    snapshot.capabilities.teamWrite = true;
    traceLoad.data.participants = ['lead', 'worker'];
    composerDrafts.set('team1', {recipient: 'worker', body: 'unsent-secret-draft'});
    composerDrafts.set('team2', {recipient: 'other', body: 'other-run-draft'});
  `, view.context);

  const enabledHtml = view.html();
  assert.match(enabledHtml, /id="composer-form"/);
  assert.match(enabledHtml, /unsent-secret-draft/);
  assert.doesNotMatch(enabledHtml, /other-run-draft/);

  // Drafts are excluded from run export
  const exported = JSON.stringify(vm.runInNewContext('buildRunExport(traceLoad.data, "2026-12-31T00:00:00.000Z")', view.context));
  assert.ok(!exported.includes('unsent-secret-draft'));

  // Error (409) preserves draft and displays alert
  nextStatus = 409;
  nextBody = {error: 'operation_not_available'};
  await vm.runInNewContext('sendComposerMessage({_fields:{recipient:"worker", body:"Keep me"}})', view.context);
  assert.equal(requests[0].url, 'http://localhost/api/console/v1/messages');
  assert.equal(requests[0].headers['X-Console-CSRF'], 'csrf');
  assert.equal(vm.runInNewContext('composerDrafts.get("team1").body', view.context), 'Keep me');
  assert.match(view.html(), /run is closed or reached its message limit/);

  // Success (200) clears draft for team1, leaves team2 draft intact, and catches up trace
  nextStatus = 200;
  nextBody = {ok: true, teamId: 'team1', eventId: 'm1', seq: 4, threadId: 'm1', recipient: 'worker'};
  await vm.runInNewContext('sendComposerMessage({_fields:{recipient:"worker", body:"Check status"}})', view.context);
  assert.equal(vm.runInNewContext('composerDrafts.has("team1")', view.context), false);
  assert.equal(vm.runInNewContext('composerDrafts.get("team2").body', view.context), 'other-run-draft');
  assert.equal(vm.runInNewContext('notice', view.context), 'Message sent to worker.');
  assert.ok(vm.runInNewContext('traceLoad.data.events.some(e => e.id === "m1")', view.context));
});
