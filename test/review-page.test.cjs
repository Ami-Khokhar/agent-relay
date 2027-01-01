const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const {test} = require("node:test");
const page = fs.readFileSync(require.resolve("../rust/src/web/view.html"), "utf8");
const script = new vm.Script(page.match(/<script>([\s\S]*)<\/script>/)[1]);
const content = "http://content.example";
const settled = () => new Promise(resolve => setImmediate(resolve));

function element() {
  const handlers = {}, attributes = {};
  return {
    handlers, attributes, children: [], hidden: false, value: "", innerHTML: "", textContent: "", title: "",
    addEventListener(name, fn) { handlers[name] = fn; },
    setAttribute(name, value) { attributes[name] = value; },
    getAttribute(name) { return attributes[name]; },
    appendChild(child) { this.children.push(child); },
    setSelectionRange() {}, focus() {},
  };
}

async function review() {
  const nodes = {}, listeners = {}, polls = [], sent = [];
  const byId = id => nodes[id] ??= element();
  const contentWindow = byId("frame").contentWindow = {postMessage() {}};
  byId("composer").hidden = true;
  const server = {actionFails: false, refreshFails: false, comments: []};
  const replies = {
    "/v1/artifacts/demo": () => ({title: "Demo", currentVersion: 2, rawBase: `${content}/a/demo`,
      versions: [{n: 1, created: "2026-01-01"}, {n: 2, created: "2026-01-02"}]}),
    "/v1/artifacts/demo/sessions": () => ({sessions: [], handles: ["@ann"]}),
    "/v1/artifacts/demo/comments": () => ({comments: server.comments}),
  };
  const aside = element();
  const window = {
    location: {pathname: "/a/demo"}, addEventListener(name, fn) { listeners[name] = fn; },
    setTimeout() {}, prompt: () => "Done",
  };
  script.runInNewContext({
    window, URL,
    document: {getElementById: byId, createElement: element, querySelector: () => aside, addEventListener() {}},
    setInterval: fn => polls.push(fn),
    fetch: async (path, {method, body}) => {
      if (method === "POST") {
        if (server.actionFails) return {ok: false, status: 500};
        sent.push({path, ...JSON.parse(body)});
        return {ok: true, json: async () => ({})};
      }
      if (server.refreshFails) return {ok: false, status: 500};
      return {ok: true, json: async () => replies[path]()};
    },
  });
  await settled();
  const click = id => byId(id).handlers.click.call(byId(id), {currentTarget: byId(id)});
  return {
    aside, byId, click, sent, server,
    poll: async () => { polls[0](); await settled(); },
    send: async () => { click("send"); await settled(); },
    pick: version => listeners.message({origin: content, source: contentWindow,
      data: {type: "pick", slug: "demo", version, anchor: {selector: "#headline", quote: "Headline"}}}),
    write(text) { byId("input").value = text; },
    chooseTarget(handle) { byId("targets").children.findLast(chip => chip.textContent === handle).handlers.click(); },
    act: async (id, act) => {
      byId("list").handlers.click({target: {closest: selector => selector === ".item"
        ? {getAttribute: () => id} : {getAttribute: () => act}}});
      await settled();
    },
  };
}

test("the page shows the answer of an agent and sends the comment of the owner", async () => {
  const p = await review();
  p.server.comments = [{id: "c1", body: "Old", status: "open", version: 2,
    replies: [{author: "@ann", body: "Is <this> better?"}]}];
  await p.poll();
  assert.match(p.byId("list").innerHTML, /@ann<\/span><div class="body">Is &lt;this&gt; better\?<\/div>/);
  p.pick(2);
  p.write("Shorten the headline");
  await p.send();
  const {path, body, version, anchor, to} = p.sent[0];
  assert.deepEqual([path, body, version, anchor.selector, to],
    ["/v1/artifacts/demo/comments", "Shorten the headline", 2, "#headline", []]);
});

test("a comment in progress survives a version switch without the element of the old version", async () => {
  const switches = {
    "the version list": p => p.byId("version").handlers.change({target: {value: "1"}}),
    "the new version button": p => p.click("newversion"),
  };
  for (const [name, switchVersion] of Object.entries(switches)) {
    const p = await review();
    p.pick(2);
    p.chooseTarget("@ann");
    p.write("Shorten the headline");
    switchVersion(p);
    assert.equal(p.byId("input").value, "Shorten the headline", name);
    assert.equal(p.byId("composer").hidden, false, name);
    assert.match(p.byId("pick-hint").textContent, /another version/, name);
    await p.send();
    const {body, anchor, to} = p.sent[0];
    assert.deepEqual([body, anchor, to], ["Shorten the headline", null, ["@ann"]], name);
  }
});

test("a comment in progress survives a look at the artifact only", async () => {
  const p = await review();
  p.pick(2);
  p.write("Shorten the headline");
  p.click("only");
  assert.equal(p.aside.hidden, true);
  p.click("only");
  assert.equal(p.aside.hidden, false);
  assert.equal(p.byId("composer").hidden, false);
  await p.send();
  assert.equal(p.sent[0].body, "Shorten the headline");
  assert.equal(p.sent[0].anchor.selector, "#headline");
});

test("a failed refresh says so, keeps what was done, and goes away when a refresh works", async () => {
  const actions = {
    "Comment added": p => { p.pick(2); p.write("Shorten the headline"); return p.send(); },
    "Status changed": p => p.act("c1", "toggle"),
    "Reply sent": p => p.act("c1", "reply"),
  };
  for (const [done, act] of Object.entries(actions)) {
    const p = await review();
    const hint = () => p.byId("action-hint").textContent;
    p.server.comments = [{id: "c1", body: "Old", status: "open", version: 2}];
    await p.poll();
    assert.equal(hint(), "");
    p.server.refreshFails = true;
    await act(p);
    assert.equal(p.sent.length, 1);
    assert.equal(hint(), `${done}, but the comments could not be refreshed: HTTP 500`);
    await p.poll();
    assert.match(hint(), new RegExp(`^${done}`));
    p.server.refreshFails = false;
    await p.poll();
    assert.equal(hint(), "");
    p.server.refreshFails = true;
    await p.poll();
    assert.equal(hint(), "The comments could not be refreshed: HTTP 500");
  }
});

test("a failed action does not hide that the comments are out of date", async () => {
  const p = await review();
  const hint = () => p.byId("action-hint").textContent;
  p.server.comments = [{id: "c1", body: "Old", status: "open", version: 2}];
  await p.poll();
  p.server.actionFails = true;
  await p.act("c1", "toggle");
  await p.poll();
  assert.equal(hint(), "Could not change the status: HTTP 500");
  p.server.refreshFails = true;
  await p.poll();
  assert.equal(hint(), "The comments could not be refreshed: HTTP 500\nCould not change the status: HTTP 500");
  p.server.refreshFails = false;
  await p.poll();
  assert.equal(hint(), "Could not change the status: HTTP 500");
});

test("no style cuts off a message about a failure", () => {
  const styles = page.match(/<style>([\s\S]*)<\/style>/)[1];
  const cutting = [...styles.matchAll(/([^{}]+)\{([^{}]*)\}/g)].filter(([, selector, style]) =>
    /\.hint\b|#action-hint\b/.test(selector) && /nowrap|ellipsis|overflow:hidden/.test(style));
  assert.deepEqual(cutting.map(([rule]) => rule), []);
});

test("@owner can be picked without addressing the comment to it", async () => {
  const p = await review();
  p.pick(2);
  const input = p.byId("input");
  input.value = "Ask @ow";
  input.handlers.input();
  input.handlers.keydown({key: "Enter", preventDefault() {}});
  assert.equal(input.value, "Ask @owner ");
  await p.send();
  assert.deepEqual(p.sent[0].to, []);
});
