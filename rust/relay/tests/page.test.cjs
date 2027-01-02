const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const {test} = require('node:test');

const WEB = 'rust/relay/src/web/';
const IDS = ['notice', 'entry', 'code', 'gaps', 'groups'];
const GROUPS = ['needsYou', 'stuck', 'running', 'done', 'decided'];
const settled = () => new Promise(resolve => setImmediate(resolve));

class Node {
  constructor(tag, page) {
    Object.assign(this, {tag, page, children: [], parent: null, own: '', value: '', className: '', hidden: false, handlers: {}});
    const names = () => this.className.split(' ').filter(Boolean);
    this.classList = {
      contains: name => names().includes(name),
      add: name => { this.className = [...names(), name].join(' '); },
      toggle: (name, on) => { this.className = [...names().filter(other => other !== name), ...(on ? [name] : [])].join(' '); },
    };
  }
  set innerHTML(_) { throw Error('the page must not parse text'); }
  get textContent() { return this.own + this.children.map(child => child.textContent).join(''); }
  set textContent(text) { this.own = String(text); this.children = []; }
  get firstElementChild() { return this.children[0] ?? null; }
  get nextElementSibling() { return this.parent.children[this.parent.children.indexOf(this) + 1] ?? null; }
  get elements() { return this.all(node => ['button', 'textarea'].includes(node.tag)); }
  all(wanted) { return this.children.flatMap(child => [...(wanted(child) ? [child] : []), ...child.all(wanted)]); }
  querySelector(wanted) {
    const any = wanted.split(', ');
    return this.all(node => any.some(one => one[0] === '.' ? node.classList.contains(one.slice(1)) : node.tag === one))[0] ?? null;
  }
  append(...nodes) { nodes.forEach(node => this.insertBefore(node, null)); }
  insertBefore(node, next) {
    node.remove();
    node.parent = this;
    this.children.splice(next ? this.children.indexOf(next) : this.children.length, 0, node);
  }
  remove() {
    if (this.parent) this.parent.children.splice(this.parent.children.indexOf(this), 1);
    this.parent = null;
  }
  setAttribute() {}
  addEventListener(name, handler) { this.handlers[name] = handler; }
  focus({preventScroll = false} = {}) { Object.assign(this.page, {focused: this, scrolled: !preventScroll}); }
  fire(name) { return this.handlers[name]({preventDefault() {}}); }
}

function status(items = {}) {
  return Object.fromEntries(GROUPS.map(name => [name, {count: (items[name] ?? []).length, items: items[name] ?? []}]));
}

function question(id, fields) {
  return {kind: 'question', id, project: {id: 'p1', name: 'shop'}, agent: 'claude', at: '2027-01-02T01:00:00.000Z', title: `Keep ${id}?`,
    next: `agent-relay answer ${id} "..."`, ...fields};
}

async function open({address = '#code', session, now = status()} = {}) {
  const page = {requests: [], timers: [], now, replies: {}, addresses: [], handlers: {}};
  const body = new Node('body', page), stored = new Map(session ? [['relay-page-session', session]] : []);
  const known = Object.fromEntries(IDS.map(id => [id, new Node('div', page)]));
  body.append(...Object.values(known));
  known.entry.hidden = true;
  const document = {
    hidden: false, getElementById: id => known[id], createElement: tag => new Node(tag, page),
    querySelectorAll: name => body.all(node => node.classList.contains(name.slice(1))),
    addEventListener: (name, handler) => { page.handlers[name] = handler; },
  };
  const fetch = async (path, {method, headers, body: sent}) => {
    page.requests.push([method, path, headers.Authorization, sent && JSON.parse(sent)]);
    if (page.down) throw Error('refused');
    const [code, answer] = await page.replies[path] ?? (path === '/v1/page/sessions' ? [201, {session: 'page-session'}] : [200, page.now]);
    return {status: code, json: async () => JSON.parse(JSON.stringify(answer))};
  };
  const context = vm.createContext({
    document, fetch, AbortSignal, location: {hash: address, pathname: '/'}, addEventListener() {},
    history: {replaceState: (state, title, to) => page.addresses.push([to, page.requests.length])},
    sessionStorage: {getItem: key => stored.get(key) ?? null, setItem: (key, value) => stored.set(key, value), removeItem: key => stored.delete(key)},
    setTimeout: handler => page.timers.push(handler), clearTimeout: () => { page.timers = []; },
  });
  for (const file of ['session.js', 'page/page.js']) vm.runInContext(fs.readFileSync(WEB + file, 'utf8'), context);
  Object.assign(page, {
    stored, document, known,
    group: name => body.all(node => node.tag === 'section' && node.classList.contains(name))[0],
    cards: name => page.group(name).querySelector('ul').children,
    poll: async () => { page.timers.shift()(); await settled(); },
    see: async hidden => { document.hidden = hidden; page.handlers.visibilitychange(); await settled(); },
    press: async (card, text) => { card.elements.find(node => node.textContent === text).fire('click'); await settled(); },
    send: async (card, text) => { card.querySelector('textarea').value = text; card.querySelector('form').fire('submit'); await settled(); },
  });
  await settled();
  return page;
}

test('the code leaves the address before it becomes a session that only this tab holds', async () => {
  const page = await open({now: status({needsYou: [question('q1')]})});
  assert.deepEqual(page.addresses, [['/', 0]]);
  assert.deepEqual(page.requests, [
    ['POST', '/v1/page/sessions', undefined, {code: 'code'}], ['GET', '/v1/status?since=72h', 'Bearer page-session', undefined]]);
  assert.deepEqual([...page.stored], [['relay-page-session', 'page-session']]);
  assert.equal(page.cards('needsYou').length, 1);
  assert.equal(page.known.entry.hidden, true);
});

test('each group shows what Relay says as text, and an empty one says nothing in its line', async () => {
  const html = '<img src=x onerror=alert(1)>';
  const page = await open({now: {...status({
    needsYou: [question('q1', {title: html, choices: [html]}), {kind: 'notice', id: 'n1', project: null, agent: null, at: '2027-01-02T01:00:00Z', title: 'lead_lost', next: 'name a lead'}],
    stuck: [{kind: 'task', id: 't1', project: {id: 'p2', name: 'shop'}, agent: 'codex', at: '2027-01-02T01:00:00Z', why: 'failed', next: 'agent-relay tasks status t1'}],
    decided: [question('q0', {answer: html, reportedBy: 'pi'})],
  }), unreadable: ['preferences: no']}});
  assert.match(page.cards('needsYou')[0].textContent, /<img src=x onerror=alert\(1\)>.*<img src=x onerror=alert\(1\)>/s);
  assert.match(page.cards('needsYou')[0].textContent, /shop \(p1\) · claude/);
  assert.doesNotMatch(page.cards('needsYou')[0].textContent, /agent-relay answer/);
  assert.match(page.cards('needsYou')[1].textContent, /lead_lost.*Next: name a lead/);
  assert.match(page.cards('stuck')[0].textContent, /codex.*failed.*shop \(p2\).*Next: agent-relay tasks status t1/);
  assert.match(page.cards('decided')[0].textContent, /<img src=x onerror=alert\(1\)>.*reported by pi/);
  assert.equal(page.cards('decided')[0].elements.length, 0);
  assert.equal(page.group('running').textContent, 'Runningnothing');
  assert.equal(page.group('done').textContent, 'Donenothingin the last 72h');
  assert.match(page.known.gaps.textContent, /cannot read preferences: no/);
});

test('a question shows its background and only a web address is a link', async () => {
  const places = ['https://example.com/pull/7', 'javascript:alert(1)', 'docs/plan.md', 'https://example.com/8 (the plan)'];
  const page = await open({now: status({
    needsYou: [question('q1', {references: places, revision: 2})],
    decided: [question('q0', {answer: 'yes', choices: ['yes', 'no'], revision: 2, reportedBy: 'pi', interpretation: 'Drop it', source: 'http://chat.example/4'})],
  })});
  const [asked] = page.cards('needsYou'), [decided] = page.cards('decided'), links = card => card.all(node => node.tag === 'a');
  assert.match(asked.textContent, /See: https:\/\/example\.com\/pull\/7, javascript:alert\(1\), docs\/plan\.md, https:\/\/example\.com\/8 \(the plan\)/);
  assert.match(asked.textContent, /changed since it was first asked/);
  assert.deepEqual(links(asked).map(({href, target, rel}) => [href, target, rel]), [[places[0], '_blank', 'noopener noreferrer']]);
  assert.match(decided.textContent, /yes.*Choices: yes, no.*pi takes this to mean: Drop it.*Said in: http:\/\/chat\.example\/4/);
  assert.deepEqual(links(decided).map(link => link.href), ['http://chat.example/4']);
});

test('new words come as a new card, and the card with the earlier words takes no answer', async () => {
  const page = await open({now: status({needsYou: [question('q1', {choices: ['yes']})]})}), [before] = page.cards('needsYou');
  page.now = status({needsYou: [question('q2', {title: 'Drop all?', choices: ['yes'], revision: 2})]});
  await page.poll();
  const now = page.cards('needsYou').find(card => card !== before);
  assert.match(before.textContent, /Keep q1\?.*This no longer waits for you/);
  assert.ok(before.elements.every(control => control.disabled));
  await page.press(now, 'yes');
  assert.equal(page.requests.at(-2)[1], '/v1/decisions/q2/answer');
});

test('a choice is sent in its exact words and the card says who hears it', async () => {
  const page = await open({now: status({needsYou: [question('q1', {choices: [' yes, all ', 'no']}), question('q2')]})});
  page.replies['/v1/decisions/q1/answer'] = [200, {decision: {}, message: 'The worker still runs.'}];
  page.now = status({needsYou: [question('q2')]});
  await page.press(page.cards('needsYou')[0], ' yes, all ');
  assert.deepEqual(page.requests.at(-2), ['POST', '/v1/decisions/q1/answer', 'Bearer page-session', {answer: ' yes, all ', by: 'owner'}]);
  assert.match(page.cards('needsYou')[0].textContent, /You answered “ yes, all ”\. The worker still runs\./);
  assert.match(page.focused.textContent, /You answered/);
  assert.equal(page.cards('needsYou').length, 2);
  await page.see(true);
  await page.see(false);
  assert.deepEqual(page.cards('needsYou').map(card => card.children[0].textContent), ['Keep q2?']);
});

test('an answer moves no other question while the page is visible', async () => {
  const asked = ['q1', 'q2', 'q3'].map(id => question(id, {choices: ['yes', 'no']}));
  const page = await open({now: status({needsYou: asked})}), cards = [...page.cards('needsYou')];
  const titles = () => page.cards('needsYou').map(card => card.children[0].textContent);
  for (const turn of [0, 1]) {
    page.replies[`/v1/decisions/${asked[turn].id}/answer`] = [200, {decision: {}, message: 'The worker still runs.'}];
    page.now = status({needsYou: asked.slice(turn + 1)});
    await page.press(cards[turn], 'yes');
    assert.equal(page.scrolled, false);
  }
  assert.deepEqual(titles(), ['Keep q1?', 'Keep q2?', 'Keep q3?']);
  assert.deepEqual(cards.map(card => card.elements.map(control => Boolean(control.disabled))),
    [[true, true, true, true], [true, true, true, true], [false, false, false, false]]);
  await page.see(true);
  assert.deepEqual(titles(), ['Keep q3?']);
});

test('a question that is already answered shows the first answer', async () => {
  const page = await open({now: status({needsYou: [question('q1')]})});
  page.replies['/v1/decisions/q1/answer'] = [409, {error: 'question_resolved', message: 'This question has an answer: "yes".'}];
  page.now = status({decided: [question('q1', {answer: 'yes'})]});
  await page.send(page.cards('needsYou')[0], 'no');
  assert.match(page.cards('needsYou')[0].textContent, /This question has an answer: "yes"\./);
  assert.deepEqual(page.cards('needsYou')[0].elements.map(control => control.disabled), [true, true]);
  assert.equal(page.cards('decided').length, 1);
});

test('what was settled elsewhere keeps its place and its words until the page is hidden', async () => {
  const proposal = {kind: 'policy_proposal', id: 'p1', project: null, agent: null, at: '2027-01-02T01:00:00Z', title: 'Use pi', next: 'approve it'};
  const page = await open({now: status({needsYou: [proposal, question('q2'), question('q3')]})});
  const [first, second, third] = page.cards('needsYou'), lines = () => [first, second, third].map(card => card.all(() => true).length), before = lines();
  second.querySelector('textarea').value = 'half a thought';
  page.now = {...status(), unreadable: ['teams: no']};
  await page.poll();
  assert.ok(page.cards('needsYou').every(card => !card.textContent.includes('no longer')));
  page.now = status({needsYou: [question('q3', {project: {id: 'p2', name: 'blog'}}), question('q4')]});
  await page.poll();
  await page.poll();
  assert.deepEqual(page.cards('needsYou').map(card => (card.textContent.match(/This no longer waits for you\./g) ?? []).length), [1, 1, 0, 0]);
  assert.ok(page.cards('needsYou')[1] === second && page.cards('needsYou')[2] === third);
  assert.deepEqual(lines(), before);
  assert.doesNotMatch(first.textContent, /approve it/);
  assert.equal(second.querySelector('textarea').value, 'half a thought');
  assert.deepEqual([second, third].map(card => card.elements.map(control => Boolean(control.disabled))), [[true, true], [false, false]]);
  await page.see(true);
  await page.see(false);
  assert.deepEqual(page.cards('needsYou').map(card => card.children[0].textContent), ['Keep q3?', 'Keep q4?']);
});

test('data from before an answer does not take its card away', async () => {
  const page = await open({now: status({needsYou: [question('q1', {choices: ['yes']})]})});
  const waiting = path => new Promise(resolve => { page.replies[path] = new Promise(reply => resolve(reply)); });
  const earlier = await waiting('/v1/status?since=72h'), confirm = await waiting('/v1/decisions/q1/answer');
  await page.poll();
  await page.press(page.cards('needsYou')[0], 'yes');
  earlier([200, status()]);
  await settled();
  assert.equal(page.cards('needsYou').length, 1);
  assert.equal(page.timers.length, 0);
  confirm([200, {decision: {}, message: 'The worker still runs.'}]);
  await settled();
  assert.match(page.cards('needsYou')[0].textContent, /You answered “yes”/);
  assert.equal(page.timers.length, 1);
});

test('an answer that Relay did not confirm stays in the field', async () => {
  const page = await open({now: status({needsYou: [question('q1')]})});
  page.down = true;
  const [card] = page.cards('needsYou');
  await page.send(card, 'yes');
  assert.match(card.textContent, /did not confirm your answer\. Send it again/);
  assert.equal(card.querySelector('textarea').value, 'yes');
  assert.ok(card.elements.every(control => control.disabled === false));
});

test('a hidden page sends nothing and a visible one starts again at once', async () => {
  const page = await open();
  page.document.hidden = true;
  await page.poll();
  assert.equal(page.requests.length, 2);
  assert.equal(page.timers.length, 0);
  await page.see(false);
  assert.equal(page.requests.length, 3);
  assert.equal(page.timers.length, 1);
});

test('the page says how old its data is only while Relay does not answer', async () => {
  const page = await open();
  assert.equal(page.known.notice.textContent, '');
  page.down = true;
  await page.poll();
  assert.match(page.known.notice.textContent, /^Relay does not answer\. What you see is from .*\d/);
  page.down = false;
  await page.poll();
  assert.equal(page.known.notice.textContent, '');
});

test('a page without a session asks for the command, sends nothing and takes a printed code', async () => {
  const page = await open({address: ''});
  assert.equal(page.requests.length, 0);
  assert.match(page.known.notice.textContent, /Run agent-relay open/);
  assert.equal(page.known.entry.hidden, false);
  page.known.code.value = ' printed ';
  page.known.entry.fire('submit');
  await settled();
  assert.deepEqual(page.requests[0][3], {code: 'printed'});
  assert.equal(page.known.entry.hidden, true);
});

test('a session that ended stops the page and names the command', async () => {
  for (const code of [401, 403]) {
    const page = await open({address: '', session: 'old'});
    page.replies['/v1/status?since=72h'] = [code, {error: 'unauthorized'}];
    await page.poll();
    assert.match(page.known.notice.textContent, /twelve hours\. Run agent-relay open again/);
    assert.equal(page.timers.length, 0);
    assert.equal(page.stored.size, 0);
  }
});
