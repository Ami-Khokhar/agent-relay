const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const {test} = require('node:test');

function fixture() {
  const handlers = {};
  const node = {innerHTML:'', textContent:'', open:false, dataset:{}, addEventListener(){}, querySelector(){return null;}, querySelectorAll(){return [];}, replaceChildren(){}, showModal(){this.open=true;}, close(){this.open=false;}};
  const document = {hidden:false, querySelector(){return node;}, addEventListener(name, fn){handlers[name]=fn;}};
  const context = {document, location:{origin:'http://localhost', protocol:'http:', hostname:'localhost'}, matchMedia:()=>({matches:true, addEventListener(){}}), addEventListener(){}, fetch(){throw Error('unexpected request');}, console};
  const source = fs.readFileSync(process.env.CONSOLE_SCRIPT || 'rust/relay/src/web/console/console.js', 'utf8').replace(/resume\(\);\s*$/, '');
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

test('a waiting question names the command that answers it, with and without a team', () => {
  const view = fixture();
  vm.runInNewContext('snapshot.questions=[{id:"q1", teamId:"team1"}, {id:"q2", teamId:null}]; parseSummary(snapshot)', view.context);
  const html = vm.runInNewContext('board()', view.context);
  assert.match(html, /agent-relay answer q1 "your answer"/);
  assert.match(html, /agent-relay answer q2 "your answer"/);
  assert.doesNotMatch(html, /null/);
});
