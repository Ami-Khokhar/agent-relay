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
  const nodes = {}, listeners = {}, polls = [], sent = [], frames = [];
  const byId = id => nodes[id] ??= element();
  const frame = byId("frame");
  const contentWindow = {postMessage() {}};
  Object.assign(frame, {contentWindow});
  frame.attributes.src = `${content}/a/demo?review=1`;
  Object.defineProperty(frame, "src", {set: url => frames.push(url)});
  byId("composer").hidden = true;
  const server = {refreshFails: false, comments: []};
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
    aside, byId, click, frames, sent, server,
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
