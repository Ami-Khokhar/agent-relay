const relay = (() => {
  const KEY = 'relay-page-session', TIMEOUT_MS = 8000;
  const NEW = 'Run agent-relay open in a terminal to use this page.';
  const ENDED = 'Relay restarted, or this page was open for twelve hours. Run agent-relay open again.';

  async function send(path, body, session) {
    const response = await fetch(path, {
      method: body ? 'POST' : 'GET',
      headers: {...(session && {Authorization: `Bearer ${session}`}), ...(body && {'Content-Type': 'application/json'})},
      body: body && JSON.stringify(body), cache: 'no-store', signal: AbortSignal.timeout(TIMEOUT_MS),
    });
    return {status: response.status, answer: await response.json()};
  }

  async function enter(code) {
    const reply = await send('/v1/page/sessions', {code});
    if (reply.status === 201) sessionStorage.setItem(KEY, reply.answer.session);
    return reply;
  }

  async function request(path, body) {
    const session = sessionStorage.getItem(KEY);
    if (!session) return {status: 401, answer: {message: NEW}};
    const reply = await send(path, body, session);
    if (reply.status !== 401 && reply.status !== 403) return reply;
    sessionStorage.removeItem(KEY);
    return {status: 401, answer: {message: ENDED}};
  }

  return {enter, request};
})();
