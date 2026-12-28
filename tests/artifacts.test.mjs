import assert from 'node:assert/strict';
import { test } from 'node:test';
import install from '../extensions/back.ts';

test('records completed turns and clears the cache only when the session changes', async () => {
  const env = process.env;
  const handlers = new Map();
  const calls = [];
  const pi = {
    on: (event, fn) => handlers.set(event, fn),
    registerCommand() {},
    getSessionName: () => 'fixture',
    exec: async (...args) => { calls.push(args); return { code: 0 }; },
  };
  const ctx = {
    cwd: '/work',
    sessionManager: { getSessionFile: () => '/sessions/current.jsonl', getEntries: () => [] },
  };
  const emit = (event, data) => handlers.get(event)(data, ctx);
  const clear = ['tmux', ['set-option', '-wu', '-t', '%1', '@pis-artifacts']];
  const record = ['/bin/pis', ['--pis-record-artifacts'], { cwd: '/work' }];
  try {
    process.env = { ...env, PIS_TMUX_PICKER: '@0', TMUX_PANE: '%1', PIS_EXECUTABLE: '/bin/pis' };
    install(pi);
    await emit('session_start', { reason: 'reload' });
    assert.ok(!calls.some(([, args]) => args.includes('@pis-artifacts')));
    await emit('session_start', { reason: 'switch' });
    assert.deepEqual(calls.at(-1), clear);

    await emit('agent_start');
    emit('agent_before_settle', { outcome: 'completed' });
    await emit('agent_settled', { aborted: false });
    await emit('agent_start');
    emit('agent_before_settle', { outcome: 'completed' });
    await emit('agent_settled', { aborted: true });
    assert.deepEqual(calls.filter(([, args]) => args.includes('--pis-record-artifacts')), [record]);
  } finally {
    process.env = env;
  }
});
