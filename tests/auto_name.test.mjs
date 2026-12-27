import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { after, test } from 'node:test';
import { autoName } from '../extensions/auto-name.ts';

const oldAgentDir = process.env.PI_CODING_AGENT_DIR;
const agentDir = mkdtempSync(join(tmpdir(), 'pis-naming-test-'));
const settingsPath = join(agentDir, 'settings.json');
process.env.PI_CODING_AGENT_DIR = agentDir;
after(() => {
  if (oldAgentDir === undefined) delete process.env.PI_CODING_AGENT_DIR;
  else process.env.PI_CODING_AGENT_DIR = oldAgentDir;
  rmSync(agentDir, { recursive: true, force: true });
});

function fixture(provider = 'openai-codex', unavailable = false) {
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
    model: { provider, id: 'foreground-model' },
    modelRegistry: {
      find: (provider, id) => unavailable ? undefined : { provider, id },
      streamSimple: (model, context, options) => ({ result: () => new Promise((resolve, reject) => {
        calls.push({ model, context, options, resolve, reject });
      }) }),
    },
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

function firstPrompt(rig, text = '帮我写MySQL笔记') {
  rig.emit('input', { source: 'interactive', text });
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
  const { model, context, options, resolve } = rig.calls[0];
  assert.deepEqual(model, { provider: 'openai-codex', id: 'gpt-6-luna' });
  assert.equal(context.messages[0].content, '帮我写MySQL笔记');
  assert.ok(!context.tools);
  assert.equal(options.cacheRetention, 'none');
  assert.equal(options.reasoning, 'off');
  assert.equal(options.maxTokens, 32);
  assert.equal(options.maxRetries, 0);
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

test('resuming and disabling skip naming; malformed output uses the local fallback', async () => {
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
  assert.equal(invalid.pi.getSessionName(), '帮我写MySQL');
});

test('uses the registered Flash model for DeepSeek and truncates long names', async () => {
  const rig = fixture('deepseek');
  firstPrompt(rig, '🚀'.repeat(610));
  rig.settle();
  const { model, context, resolve } = rig.calls[0];
  assert.deepEqual(model, { provider: 'deepseek', id: 'deepseek-flash' });
  assert.equal(context.messages[0].content, '🚀'.repeat(600));
  resolve({ stopReason: 'length', content: [{ type: 'text', text: '会话切换界面修复完成' }] });
  await flush();
  assert.equal(rig.pi.getSessionName(), '会话切换界面修复');
});

test('settings can override naming models without changing the foreground model', async () => {
  writeFileSync(settingsPath, JSON.stringify({ pisAutoNameModels: { openai: 'custom/vendor/luna' } }));
  try {
    const rig = fixture('openai');
    firstPrompt(rig);
    rig.settle();
    const { model, resolve } = rig.calls[0];
    assert.deepEqual(model, { provider: 'custom', id: 'vendor/luna' });
    resolve(response);
    await flush();
    assert.equal(rig.pi.getSessionName(), '写MySQL笔记');
  } finally {
    rmSync(settingsPath);
  }
});

test('an unavailable model or failed request falls back without retrying', async () => {
  for (const unavailable of [true, false]) {
    const rig = fixture('openai', unavailable);
    firstPrompt(rig, '  修改会话管理器样式  ');
    rig.settle();
    if (!unavailable) rig.calls[0].reject(new Error('offline'));
    await flush();
    rig.settle();
    assert.equal(rig.calls.length, unavailable ? 0 : 1);
    assert.equal(rig.pi.getSessionName(), '修改会话管理器样');
  }
});
