const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const {test} = require('node:test');

function makeNode(tag) {
  const node = {
    tagName: String(tag || 'div').toUpperCase(), children: [], dataset: {}, className: '',
    textContent: '', innerHTML: '', open: false, disabled: false, value: '', style: {},
    append(...items) { for (const item of items) this.children.push(item); },
    appendChild(item) { this.children.push(item); return item; },
    replaceChildren(...items) { this.children = []; this.textContent = ''; this.append(...items); },
    get childElementCount() { return this.children.length; },
    setAttribute() {}, getAttribute() { return null; }, addEventListener() {},
    closest() { return null; }, focus() { this.focused = true; },
    querySelector() { return null; }, querySelectorAll() { return []; },
  };
  return node;
}

function loadConsole(extra = {}) {
  const handlers = {};
  const out = makeNode('main'), nav = makeNode('nav'), dialog = makeNode('dialog'), toast = makeNode('div');
  dialog.showModal = function () { this.open = true; };
  dialog.close = function () { this.open = false; };
  const document = {
    hidden: false, createElement: tag => makeNode(tag),
    createElementNS: (_ns, tag) => makeNode(tag),
    querySelector(sel) {
      if (sel === '#view') return out;
      if (sel === '#nav') return nav;
      if (sel === '#keydialog') return dialog;
      if (sel === '#toast') return toast;
      return makeNode('div');
    },
    addEventListener(name, fn) { handlers[name] = fn; },
  };
  const context = {
    document, location: { origin: 'http://localhost', protocol: 'http:', hostname: 'localhost' },
    matchMedia: () => ({ matches: true, addEventListener() {} }),
    addEventListener() {}, removeEventListener() {}, console, setTimeout: () => 1, clearTimeout() {},
    AbortSignal: { timeout: () => undefined },
    crypto: { randomUUID: () => 'test-key' },
    fetch: extra.fetch || (() => { throw Error('unexpected request'); }),
    ...extra,
  };
  const source = fs.readFileSync(process.env.CONSOLE_SCRIPT || 'src/console/console.js', 'utf8').replace(/resume\(\);\s*$/, '');
  vm.runInNewContext(source, context);
  const evalIn = code => vm.runInNewContext(code, context);
  return { context, handlers, out, nav, dialog, toast, evalIn };
}

function allNodes(node) {
  const found = [];
  const walk = item => {
    if (!item || typeof item !== 'object') return;
    found.push(item);
    for (const child of item.children || []) walk(child);
  };
  walk(node);
  return found;
}

test('unsafe model and tool output renders as text nodes with bounded expandable tool details', () => {
  const f = loadConsole();
  const list = f.evalIn(`
    const list=document.createElement('ol');
    chatRenderMessages(list,'hi <b>user</b>',[
      {seq:1,kind:'text',text:'<script>alert("x")</script> & "quoted"'},
      {seq:2,kind:'tool',toolCallId:'tool-1',title:'<img src=x onerror=alert(1)>'.repeat(12),status:'<b>pending</b>'},
      {seq:3,kind:'text',text:' after'}
    ]);
    list
  `);
  assert.equal(list.tagName, 'OL');
  assert.equal(list.innerHTML, '');
  const nodes = allNodes(list);
  assert.equal(nodes.some(n => n.tagName === 'SCRIPT'), false);
  for (const node of nodes) assert.equal(node.innerHTML, '');
  const items = list.children;
  assert.equal(items.length, 4, 'user, assistant, tool, assistant');
  assert.equal(items[0].className, 'chat-message user');
  assert.equal(items[0].children[1].textContent, 'hi <b>user</b>');
  assert.equal(items[1].children[1].textContent, '<script>alert("x")</script> & "quoted"');
  const tool = items[2].children[0];
  assert.equal(tool.tagName, 'DETAILS');
  assert.equal(tool.className, 'tool-call');
  assert.equal(tool.open, false, 'tool details start collapsed');
  assert.equal(tool.children[0].tagName, 'SUMMARY');
  assert.match(tool.children[0].textContent, /^<img src=x onerror=alert\(1\)>/);
  assert.ok(tool.children[0].textContent.length <= 160, 'tool title is bounded');
  assert.match(tool.children[0].textContent, /· <b>pending<\/b>$/);
  assert.match(tool.children[1].children[0].textContent, /Tool call: tool-1/);
  assert.equal(items[3].children[1].textContent, ' after');
});

test('permission card offers native answer buttons and never approves automatically', () => {
  const calls = [];
  const f = loadConsole({ fetch: (...args) => { calls.push(args); throw Error('no fetch'); } });
  const box = f.evalIn(`
    const box=document.createElement('section');
    chatRenderPermissions(box,[
      {decisionId:'d1',status:'pending',toolCall:{title:'write_file'},options:[
        {optionId:'allow-once',name:'Allow <b>once</b>',kind:'allow_once'},
        {optionId:'reject-once',name:'Reject once',kind:'reject_once'}]},
      {decisionId:'d0',status:'answered',selectedOptionId:'reject-once',toolCall:{title:'old'},options:[]}
    ]);
    box
  `);
  const card = box.children[0];
  assert.match(card.children[0].textContent, /Owner permission decision: write_file/);
  assert.match(card.children[1].textContent, /Status: pending/);
  assert.match(card.children[2].textContent, /Relay never infers approval from chat text/);
  const buttons = card.children[3].children;
  assert.equal(buttons.length, 2);
  assert.equal(buttons[0].tagName, 'BUTTON');
  assert.equal(buttons[0].type, 'button');
  assert.equal(buttons[0].dataset.act, 'chat-answer');
  assert.equal(buttons[0].dataset.decision, 'd1');
  assert.equal(buttons[0].dataset.option, 'allow-once');
  assert.equal(buttons[0].textContent, 'Allow <b>once</b>');
  assert.equal(buttons[1].dataset.option, 'reject-once');
  assert.equal(card.children[3].children.some(b => b.checked || b.pressed), false);
  assert.equal(box.children[1].children.length, 2, 'answered card has no choice buttons');
  assert.equal(calls.length, 0, 'rendering a permission never answers it');
});

test('keyboard escape closes open details and cancel button posts one CSRF request', async () => {
  const calls = [];
  const f = loadConsole({ fetch: async (url, options) => {
    calls.push({ url, options });
    return { ok: true, status: 200, json: async () => ({ ok: true, cancelRequested: true, status: 'running' }) };
  } });
  const details = makeNode('details');
  details.open = true;
  const summary = makeNode('summary');
  details.querySelector = sel => sel === 'summary' ? summary : null;
  f.out.querySelectorAll = sel => sel.startsWith('#chat-panel') && details.open ? [details] : [];
  f.evalIn("page='chat'; session='csrf'; chatAgents=[]; chatSessionList=[]; chatSession={sessionId:'sess-1',agentId:'fixture'}; chatStatus='running';");
  let prevented = false;
  f.handlers.keydown({ key: 'Escape', preventDefault() { prevented = true; } });
  assert.equal(details.open, false);
  assert.equal(summary.focused, true);
  assert.equal(prevented, true);
  await f.handlers.click({ target: { closest: () => ({ disabled: false, dataset: { act: 'chat-cancel' } }) } });
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, 'http://localhost/api/console/v1/chat/sessions/sess-1/cancel');
  assert.equal(calls[0].options.method, 'POST');
  assert.equal(calls[0].options.headers['X-Console-CSRF'], 'csrf');
  assert.equal(calls[0].options.body, '{}');
});

test('fallback decision renders a terminal-only notice and no fake chat panel', async () => {
  const calls = [];
  const f = loadConsole({
    fetch: async (url, options) => {
      calls.push({ url, options });
      return { ok: false, status: 409, json: async () => ({ error: 'chat_not_verified', view: 'terminal', reason: 'default_terminal_chat_unknown', why: 'chat capability is unknown and not verified', availableViews: ['terminal'] }) };
    },
    FormData: class { constructor(form) { this.values = form.values || {}; } get(key) { return this.values[key] ?? null; } },
  });
  f.evalIn("page='chat'; session='csrf'; chatAgents=[]; chatSessionList=[];");
  await f.evalIn("startChat({ values: { agentId: 'fixture', cwd: '/tmp/ws' } })");
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, 'http://localhost/api/console/v1/chat/sessions');
  assert.equal(calls[0].options.method, 'POST');
  assert.deepEqual(JSON.parse(calls[0].options.body), { agentId: 'fixture', cwd: '/tmp/ws' });
  const fallback = f.evalIn('chatFallback');
  assert.equal(fallback.view, 'terminal');
  assert.equal(fallback.reason, 'default_terminal_chat_unknown');
  assert.equal(f.evalIn('chatSession'), null);
  const html = f.evalIn('chatView()');
  assert.match(html, /Terminal-only fallback/);
  assert.match(html, /chat capability is unknown and not verified/);
  assert.match(html, /Reason: default_terminal_chat_unknown/);
  assert.match(html, /Open Terminal view/);
  assert.doesNotMatch(html, /id="chat-panel"/);
  assert.doesNotMatch(html, /chat-switch/);
});

test('reconnect reads retained session events by GET without sending a prompt', async () => {
  const calls = [];
  const f = loadConsole({ fetch: async (url, options = {}) => {
    calls.push({ url, options });
    if (url.includes('/events?cursor=0')) {
      return { ok: true, status: 200, json: async () => ({
        ok: true, session: { sessionId: 'sess-1', agentId: 'fixture', availableViews: ['chat'] },
        turn: { turnId: 'sess-1/turn/1', prompt: 'hello', status: 'completed' },
        events: [{ seq: 1, kind: 'text', text: 'world' }],
        cursor: 1, status: 'completed', outcome: { kind: 'completed', stopReason: 'end_turn' }, stats: null,
      }) };
    }
    if (url.includes('/permissions')) return { ok: true, status: 200, json: async () => ({ ok: true, decisions: [] }) };
    throw Error('unexpected request ' + url);
  } });
  f.evalIn("page='chat'; session='csrf'; chatAgents=[]; chatSessionList=[];");
  await f.evalIn("resumeChatSession('sess-1')");
  assert.ok(calls.length >= 1);
  assert.match(calls[0].url, /\/chat\/sessions\/sess-1\/events\?cursor=0$/);
  assert.equal(calls[0].options.method || 'GET', 'GET');
  for (const call of calls) {
    assert.equal(call.options.method || 'GET', 'GET');
    assert.doesNotMatch(call.url, /\/turn$/);
  }
  assert.equal(f.evalIn('chatStatus'), 'completed');
  assert.equal(f.evalIn('chatTurn.prompt'), 'hello');
  assert.deepEqual(f.evalIn('chatEvents'), [{ seq: 1, kind: 'text', text: 'world' }]);
  assert.equal(f.evalIn('chatCursor'), 1);
});

test('chat panel is compact, keyboard-native and narrow-layout responsive', () => {
  const f = loadConsole();
  f.evalIn("page='chat'; session='csrf'; chatSession={sessionId:'sess-1',agentId:'fixture'}; chatStatus='idle'; chatTurn=null;");
  const html = f.evalIn('chatPanelHtml()');
  assert.match(html, /id="chat-panel" class="chat-panel"/);
  assert.match(html, /id="chat-status"[^>]*role="status" aria-live="polite"/);
  assert.match(html, /id="chat-messages"[^>]*aria-live="polite"/);
  assert.match(html, /<button type="button" class="btn"[^>]*data-act="chat-cancel"/);
  assert.match(html, /<button class="btn primary" type="submit"/);
  assert.match(html, /id="chat-prompt-form"/);
  assert.match(html, /aria-label="Owner permission decisions"/);
  const css = fs.readFileSync('src/console/console.css', 'utf8');
  assert.match(css, /@media\(max-width:670px\)\{[\s\S]*?\.chat-panel\{[\s\S]*?\.chat-compose\{/);
  assert.match(css, /\.permission-card\{/);
});
