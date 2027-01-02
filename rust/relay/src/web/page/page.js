(() => {
  const POLL_MS = 5000, SINCE = '72h';
  const MORE = 'agent-relay status --project NAME shows one project';
  const GROUPS = [
    ['needsYou', 'Needs you', '', 'they follow when you settle these'],
    ['stuck', 'Stuck', `in the last ${SINCE}`, MORE],
    ['running', 'Running', '', MORE],
    ['done', 'Done', `in the last ${SINCE}`, MORE],
    ['decided', 'Decided', `in the last ${SINCE}`, MORE],
  ];
  const find = id => document.getElementById(id);
  const element = (tag, className, text) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text) node.textContent = text;
    return node;
  };
  const say = (node, text) => { if (node.textContent !== text) node.textContent = text; };
  const WEB_ADDRESS = /^https?:\/\/\S+$/i;
  const time = at => new Date(at).toLocaleString([], {day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit'});

  const shown = new Map(), contents = new WeakMap();
  let timer, latest = 0, seen;

  for (const [name, heading, reach] of GROUPS) {
    const section = element('section', name), title = element('h2', '', heading);
    const count = element('span', 'count'), list = element('ul'), more = element('p', 'more');
    title.append(count, element('span', 'reach', reach));
    section.append(title, list, more);
    section.hidden = true;
    shown.set(name, {section, count, list, more});
    find('groups').append(section);
  }

  function projectName(project, items) {
    const twin = items.some(item => item.project?.name === project?.name && item.project?.id !== project?.id);
    return twin ? `${project.name} (${project.id})` : project?.name;
  }

  function choiceButton(choice, send) {
    const button = element('button', 'choice', choice);
    button.type = 'button';
    button.addEventListener('click', () => send(choice));
    return button;
  }

  function place(text) {
    if (!WEB_ADDRESS.test(text)) return element('span', '', text);
    const link = element('a', '', text);
    return Object.assign(link, {href: text, target: '_blank', rel: 'noopener noreferrer'});
  }

  function places(label, texts) {
    const line = element('p', 'places', label);
    line.append(...texts.flatMap((text, n) => [element('span', '', n ? ', ' : ' '), place(text)]));
    return line;
  }

  function answerForm(item, node) {
    const form = element('form'), choices = item.choices ?? [], choiceRow = element('div', 'row');
    const label = element('label', '', choices.length ? 'Or in your own words' : 'Your answer');
    const wordsRow = element('div', 'row'), words = element('textarea'), failure = element('p', 'failure');
    const send = text => answer(item.id, text, node, form, failure);
    words.rows = 1;
    words.id = `words-${item.id}`;
    label.htmlFor = words.id;
    failure.setAttribute('role', 'alert');
    choiceRow.append(...choices.map(choice => choiceButton(choice, send)));
    wordsRow.append(words, element('button', '', 'Send'));
    form.append(choiceRow, label, wordsRow, failure);
    form.addEventListener('submit', event => {
      event.preventDefault();
      if (words.value.trim()) send(words.value);
    });
    return form;
  }

  async function answer(id, words, node, form, failure) {
    pause();
    use(form, false);
    say(failure, '');
    let reply;
    try {
      reply = await relay.request(`/v1/decisions/${encodeURIComponent(id)}/answer`, {answer: words, by: 'owner'});
    } catch {
      reply = {answer: {message: 'Relay did not confirm your answer. Send it again. Only the first answer counts.'}};
    }
    if (reply.status !== 200 && reply.status !== 409) {
      use(form, true);
      say(failure, reply.answer.message ?? `Relay refused the answer (${reply.status}).`);
      return reply.status === 401 ? end(reply.answer.message) : refresh();
    }
    const told = element('p', 'told', reply.status === 200 ? `You answered “${words}”. ${reply.answer.message}` : reply.answer.message);
    told.tabIndex = -1;
    form.append(told);
    node.classList.add('settled');
    told.focus({preventScroll: true});
    refresh();
  }

  function use(form, on) {
    for (const control of form.elements) control.disabled = !on;
  }

  function retire(node) {
    const form = node.querySelector('form');
    let hint = node.querySelector('label, .next');
    if (!hint) node.append(hint = element('p', 'next'));
    if (form) use(form, false);
    say(hint, 'This no longer waits for you.');
    node.classList.add('settled');
  }

  function clearSettled() {
    document.querySelectorAll('.settled').forEach(node => node.remove());
  }

  function describe(item, group) {
    const node = element('li'), asks = group === 'needsYou' && item.kind === 'question';
    const kind = item.kind.replaceAll('_', ' '), name = item.next?.includes(item.id) ? kind : `${kind} ${item.id}`;
    const facts = [item.place, item.title && item.agent, item.status, item.kind !== 'question' && name, time(item.at), item.reportedBy && `reported by ${item.reportedBy}`, item.revision && 'changed since it was first asked'];
    node.append(element('p', 'title', item.title ?? item.agent ?? kind));
    if (item.references) node.append(places('See:', item.references));
    if (item.answer) node.append(element('p', 'words', item.answer));
    if (item.answer && item.choices) node.append(element('p', 'places', `Choices: ${item.choices.join(', ')}`));
    if (item.interpretation) node.append(element('p', 'places', `${item.reportedBy} takes this to mean: ${item.interpretation}`));
    if (item.source) node.append(places('Said in:', [item.source]));
    if (item.why) node.append(element('p', 'why', item.why));
    node.append(element('p', 'facts', facts.filter(Boolean).join(' · ')));
    if (asks) node.append(answerForm(item, node));
    else if (item.next) node.append(element('p', 'next', `Next: ${item.next}`));
    return node;
  }

  function fill(list, items, group, complete) {
    const before = new Map([...list.children].map(node => [contents.get(node), node])), needsYou = group === 'needsYou';
    const nodes = items.map(item => {
      const content = needsYou ? `${item.kind} ${item.id}` : JSON.stringify(item), node = before.get(content) ?? describe(item, group);
      contents.set(node, content);
      return node;
    });
    for (const node of before.values()) {
      if (nodes.includes(node) || node.classList.contains('settled')) continue;
      if (!needsYou) node.remove();
      else if (complete) retire(node);
    }
    let next = list.firstElementChild;
    for (const node of nodes) {
      while (next && !nodes.includes(next)) next = next.nextElementSibling;
      if (next === node) next = next.nextElementSibling;
      else list.insertBefore(node, next);
    }
  }

  function render(status) {
    const all = GROUPS.flatMap(([name]) => status[name].items);
    say(find('gaps'), status.unreadable ? `Not complete, because Relay cannot read ${status.unreadable.join(', ')}` : '');
    for (const [name, , , rest] of GROUPS) {
      const {section, count, list, more} = shown.get(name), {items, count: total} = status[name];
      section.hidden = false;
      section.classList.toggle('empty', !total);
      say(count, total ? String(total) : 'nothing');
      fill(list, items.map(item => ({...item, place: projectName(item.project, all)})), name, !status.unreadable);
      say(more, total > items.length ? `${total - items.length} more: ${rest}.` : '');
    }
  }

  function warn(trouble) {
    say(find('notice'), seen ? `${trouble} What you see is from ${time(seen)}.` : trouble);
  }

  function pause() {
    clearTimeout(timer);
    return ++latest;
  }

  function end(message) {
    pause();
    warn(message);
    find('entry').hidden = false;
  }

  async function refresh() {
    const turn = pause();
    if (document.hidden) return;
    let reply;
    try {
      reply = await relay.request(`/v1/status?since=${SINCE}`);
    } catch {
      reply = {};
    }
    if (turn !== latest) return;
    if (reply.status === 401) return end(reply.answer.message);
    if (reply.status === 200) {
      seen = new Date();
      say(find('notice'), '');
      render(reply.answer);
    } else {
      warn(reply.status ? `Relay answers with error ${reply.status}.` : 'Relay does not answer.');
    }
    timer = setTimeout(refresh, POLL_MS);
  }

  async function enter(code) {
    try {
      const reply = await relay.enter(code);
      if (reply.status !== 201) return end(reply.answer.message);
    } catch {
      return end('Relay does not answer. Run agent-relay open again.');
    }
    find('entry').hidden = true;
    find('code').value = '';
    refresh();
  }

  function start() {
    const code = location.hash.slice(1);
    history.replaceState(null, '', location.pathname);
    if (code) enter(code);
    else refresh();
  }

  find('entry').addEventListener('submit', event => {
    event.preventDefault();
    enter(find('code').value.trim());
  });
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) clearSettled();
    else refresh();
  });
  addEventListener('hashchange', start);
  start();
})();
