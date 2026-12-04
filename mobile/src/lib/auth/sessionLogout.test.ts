import assert from 'node:assert/strict';
import test from 'node:test';
import { revokeCapturedSession } from './sessionLogout';

const session = { accessToken: 'old-access', refreshToken: 'captured-refresh' };

test('expired access refreshes and revokes the captured login without storing credentials', async () => {
  const calls: Array<{url: string; init: RequestInit}> = [];
  const statuses = [401, 200, 200];
  const transport: typeof fetch = async (url, init) => {
    calls.push({url: String(url), init: init!});
    return new Response(JSON.stringify({access_token: 'renewed-access', refresh_token: 'renewed-refresh'}), {status: statuses.shift()!});
  };
  assert.equal(await revokeCapturedSession(session, 'https://example.com/api/v1', transport), true);
  assert.deepEqual(calls.map(c => c.url), [
    'https://example.com/api/v1/auth/logout', 'https://example.com/api/v1/auth/refresh', 'https://example.com/api/v1/auth/logout',
  ]);
  assert.equal(calls[1]!.init.body, JSON.stringify({refresh_token: session.refreshToken}));
  assert.deepEqual(calls[2]!.init.headers, {Authorization: 'Bearer renewed-access'});
  assert.equal(session.accessToken, 'old-access');
  assert.equal(session.refreshToken, 'captured-refresh');
  assert.ok(calls.every(c => c.init.redirect === 'error' && c.init.credentials === 'omit'));
});

test('refused refresh confirms invalidation, temporary failure stays unconfirmed', async () => {
  for (const status of [401, 400, 403, 429, 500]) {
    let calls = 0;
    const transport: typeof fetch = async () => new Response(null, {status: ++calls === 1 ? 401 : status});
    assert.equal(await revokeCapturedSession(session, 'https://example.com/api/v1', transport), status === 401);
    assert.equal(calls, 2);
  }
});

test('successful logout, malformed refresh and network failure are bounded', async () => {
  let calls = 0;
  assert.equal(await revokeCapturedSession(session, 'https://example.com/api/v1', async () => {
    calls++; return new Response(null, {status: 200});
  }), true);
  assert.equal(calls, 1);
  calls = 0;
  assert.equal(await revokeCapturedSession(session, 'https://example.com/api/v1', async () => {
    return new Response(++calls === 1 ? null : '{}', {status: calls === 1 ? 401 : 200});
  }), false);
  assert.equal(await revokeCapturedSession(session, 'https://example.com/api/v1', async () => { throw Error('offline'); }), false);
  let signal: AbortSignal | null | undefined;
  assert.equal(await revokeCapturedSession(session, 'https://example.com/api/v1', async (_, init) => {
    signal = init?.signal; return new Promise(() => {});
  }, 10), false);
  assert.equal(signal?.aborted, true);
});
