import assert from 'node:assert/strict';
import { test } from 'node:test';
import { autoName } from '../extensions/auto-name.ts';

function fixture() {
  const handlers = new Map();
  const entries = [];
  let name;
  const pi = {
    on: (event, fn) => handlers.set(event, fn),
    getSessionName: () => name,
    setSessionName: value => { name = value; },
  };
  const ctx = {
    get model() { assert.fail('automatic naming must not access the model'); },
    get modelRegistry() { assert.fail('automatic naming must not access the model registry'); },
    sessionManager: { getEntries: () => entries, getBranch: () => entries },
  };
  const nameSession = autoName(pi);
  const emit = (event, data) => handlers.get(event)(data, ctx);
  emit('session_start');
  return { pi, entries, emit, settle: () => nameSession(ctx) };
}

function firstPrompt(rig, text = '帮我写MySQL笔记') {
  rig.emit('input', { source: 'interactive', text });
  rig.entries.push({ type: 'message', message: { role: 'user', content: 'expanded project text' } });
}

test('names on first completion from the raw prompt without consulting a model', () => {
  const rig = fixture();
  firstPrompt(rig, '  🚀修复  \n 会话切换测试  ');
  assert.equal(rig.pi.getSessionName(), undefined);
  rig.settle();
  assert.equal(rig.pi.getSessionName(), '🚀修复 会话切换测试');
  rig.pi.setSessionName(undefined);
  rig.settle();
  assert.equal(rig.pi.getSessionName(), undefined);
});

test('keeps the complete normalized title even when it exceeds a display row', () => {
  const rig = fixture();
  const text = '检查手机端界面与工具进度 '.repeat(52).trim();
  firstPrompt(rig,text);
  rig.settle();
  assert.equal(rig.pi.getSessionName(),text);
});

test('preserves a manual title and does not rename a resumed session', () => {
  const manual = fixture();
  firstPrompt(manual);
  manual.pi.setSessionName('自定义标题');
  manual.settle();
  assert.equal(manual.pi.getSessionName(), '自定义标题');

  const resumed = fixture();
  firstPrompt(resumed);
  resumed.emit('session_start');
  resumed.emit('input', { source: 'interactive', text: '继续聊' });
  resumed.settle();
  assert.equal(resumed.pi.getSessionName(), undefined);
});

test('PIS_AUTO_NAME=0 disables automatic naming', () => {
  const old = process.env.PIS_AUTO_NAME;
  try {
    process.env.PIS_AUTO_NAME = '0';
    const rig = fixture();
    firstPrompt(rig);
    rig.settle();
    assert.equal(rig.pi.getSessionName(), undefined);
  } finally {
    if (old === undefined) delete process.env.PIS_AUTO_NAME;
    else process.env.PIS_AUTO_NAME = old;
  }
});
