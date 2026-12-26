import assert from 'node:assert/strict';
import { test } from 'node:test';
import { autoName } from '../extensions/auto-name.ts';

function fixture() {
  const handlers = new Map();
  const calls = [];
  const entries = [];
  let name;
  const pi = {
    on: (event, fn) => handlers.set(event, fn),
    getSessionName: () => name,
    setSessionName: (value) => { name = value; handlers.get('session_info_changed')(); },
  };
  const ctx = {
    model: {},
    modelRegistry: { complete: (_model, context, options) => new Promise(resolve => {
      calls.push({ context, options, resolve });
    }) },
    sessionManager: {
      getSessionId: () => 'session',
      getEntries: () => entries,
      getBranch: () => entries,
    },
  };
  const nameSession = autoName(pi);
  const emit = (event, data) => handlers.get(event)(data, ctx);
  emit('session_start');
  return { pi, entries, calls, emit, settle: () => nameSession(ctx) };
}

function firstPrompt(rig) {
  rig.emit('input', { source: 'interactive', text: '帮我写MySQL笔记' });
  rig.entries.push({ type: 'message', message: { role: 'user', content: 'expanded project text' } });
}

const response = { stopReason: 'stop', content: [{ type: 'text', text: '写MySQL笔记' }] };
const flush = () => new Promise(resolve => setImmediate(resolve));

test('first completion names once, with only the raw prompt and no tools', async () => {
  const rig = fixture();
  firstPrompt(rig);
  rig.settle();
  rig.settle();
  assert.equal(rig.calls.length, 1);
  assert.equal(rig.pi.getSessionName(), undefined);
  const { context, options, resolve } = rig.calls[0];
  assert.equal(context.messages[0].content, '帮我写MySQL笔记');
  assert.ok(!context.tools);
  assert.equal(options.cacheRetention, 'none');
  resolve(response);
  await flush();
  assert.equal(rig.pi.getSessionName(), '写MySQL笔记');
});

test('a manual rename or session switch cancels pending automatic naming', async () => {
  for (const change of ['manual', 'switch']) {
    const rig = fixture();
    firstPrompt(rig);
    rig.settle();
    const { options, resolve } = rig.calls[0];
    if (change === 'manual') rig.pi.setSessionName('自定义标题');
    else rig.emit('session_shutdown');
    assert.ok(options.signal.aborted);
    resolve(response);
    await flush();
    assert.equal(rig.pi.getSessionName(), change === 'manual' ? '自定义标题' : undefined);
  }
});

test('resuming, disabling, and malformed output do not assign an automatic title', async () => {
  const resumed = fixture();
  firstPrompt(resumed);
  resumed.emit('session_start');
  resumed.settle();
  assert.equal(resumed.calls.length, 0);

  const old = process.env.PIS_AUTO_NAME;
  try {
    process.env.PIS_AUTO_NAME = '0';
    const disabled = fixture();
    firstPrompt(disabled);
    disabled.settle();
    assert.equal(disabled.calls.length, 0);
  } finally {
    if (old === undefined) delete process.env.PIS_AUTO_NAME;
    else process.env.PIS_AUTO_NAME = old;
  }

  const invalid = fixture();
  firstPrompt(invalid);
  invalid.settle();
  invalid.calls[0].resolve({ ...response, content: [{ type: 'text', text: '标题\n解释' }] });
  await flush();
  assert.equal(invalid.pi.getSessionName(), undefined);
});
