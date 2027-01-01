// Exercise the shipped script against a tiny frame and event fixture.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const {test} = require("node:test");
const script = new vm.Script(fs.readFileSync(require.resolve("../rust/src/web/overlay.js"), "utf8"));
const origin = "https://review.example";

function frame(parent, nested = true) {
  const listeners = {}, posts = [], nodes = new Map();
  const addEventListener = (event, fn) => { listeners[event] = fn; };
  const element = () => ({
    style: {}, addEventListener, setAttribute() {}, closest() {}, scrollIntoView() {},
    appendChild(child) { nodes.set(child.id, child); this.lastChild = child; },
    querySelectorAll() { return []; },
  });
  const target = element();
  const document = {
    currentScript: {dataset: {parent, slug: "demo", version: "2"}},
    body: element(), documentElement: element(), createElement: element,
    getElementById: id => nodes.get(id), querySelector: () => target,
    addEventListener, removeEventListener() {},
  };
  const window = {
    location: {href: "https://content.example/page"}, innerWidth: 500, scrollX: 0, scrollY: 0,
    addEventListener, setTimeout: () => 1, clearTimeout() {},
    postMessage: (message, to) => posts.push([message.type, to]),
  };
  window.parent = nested ? {postMessage: window.postMessage} : window;
  script.runInNewContext({window, document, URL});
  const send = (data, from = origin, source = window.parent) =>
    listeners.message({data, origin: from, source});
  return {document, listeners, posts, send, target};
}

test("only the configured parent frame can enable comment mode", () => {
  for (const f of [frame(""), frame("https://["), frame(origin, false)]) {
    assert.deepEqual(f.posts, []);
    assert.equal(f.listeners.message, undefined);
  }
  const {posts, document, send} = frame(origin + "/review/");
  assert.deepEqual(posts, [["ready", origin]]);
  const mode = {type: "mode", on: true};
  send(mode, "https://other.example");
  send(mode, origin, {});
  assert.equal(document.documentElement.style.cursor, undefined);
  send(mode);
  assert.equal(document.documentElement.style.cursor, "crosshair");
});

test("hovering a focused element restores the original outline on exit", () => {
  const {send, target, listeners} = frame(origin);
  target.style.outline = "1px dotted green";
  send({type: "focus", anchor: {selector: "#demo"}});
  assert.notEqual(target.style.outline, "1px dotted green");
  send({type: "mode", on: true});
  listeners.mouseover({target});
  send({type: "mode", on: false});
  assert.equal(target.style.outline, "1px dotted green");
});

test("marks stay while nothing changed and follow their element when the page moves", () => {
  const {send, document, listeners, target} = frame(origin);
  let left = 100;
  target.getBoundingClientRect = () => ({left, right: left + 50, top: 40, height: 10});
  const comments = () => send({type: "comments", comments: [{id: "c1", anchor: {selector: "#demo"}}]});
  const mark = () => document.getElementById("__artifacts_layer").lastChild;
  comments();
  const first = mark();
  assert.match(first.style.cssText, /left:78px/);
  comments();
  assert.equal(mark(), first);
  for (const event of ["load", "resize"]) {
    left += 100;
    listeners[event]();
    assert.match(mark().style.cssText, new RegExp(`left:${left - 22}px`));
  }
});
