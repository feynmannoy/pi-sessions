import assert from 'node:assert/strict';
import { test } from 'node:test';
import install from '../extensions/back.ts';

test('/add spins while waiting in a managed window and always clears its status', async t => {
  t.mock.timers.enable({ apis: ['setInterval'] });
  const env = process.env;
  const commands = new Map();
  const calls = [];
  const notices = [];
  const statuses = [];
  let resolve;
  let result = new Promise(done => { resolve = done; });
  const pi = {
    registerCommand: (name, command) => commands.set(name, command),
    on() {},
    exec: async (...args) => { calls.push(args); return result; },
  };
  const ctx = {
    cwd: '/work/same project',
    ui: {
      notify: (...args) => notices.push(args),
      setStatus: (...args) => statuses.push(args),
      theme: { fg: (_color, text) => text },
    },
  };
  try {
    process.env = { ...env, PIS_TMUX_PICKER: '@0', TMUX_PANE: '%1', PIS_EXECUTABLE: '/bin/pis' };
    install(pi);
    assert.deepEqual([...commands.keys()], ['add', 'back']);
    const { handler } = commands.get('add');
    const opening = handler('', ctx);
    assert.deepEqual(statuses, [['pis-add', '◝ Starting new session…']]);
    t.mock.timers.tick(180);
    assert.deepEqual(statuses.at(-1), ['pis-add', '◞ Starting new session…']);
    await handler('', ctx); // Do not launch twice while the first window is starting.
    assert.deepEqual(calls, [['/bin/pis', ['--pis-add'], { cwd: ctx.cwd }]]);
    resolve({ code: 0 });
    await opening;
    assert.deepEqual(statuses.at(-1), ['pis-add', undefined]);
    t.mock.timers.tick(180);
    assert.equal(statuses.length, 3);
    assert.deepEqual(notices, []);

    result = { code: 1, stderr: 'Pi exited before opening\n' };
    await handler('', ctx);
    assert.deepEqual(notices, [['Pi exited before opening', 'error']]);
    assert.deepEqual(statuses.at(-1), ['pis-add', undefined]);
    t.mock.timers.tick(180);
    assert.equal(statuses.length, 5);

    delete process.env.PIS_TMUX_PICKER;
    commands.clear();
    install(pi);
    assert.deepEqual([...commands.keys()], ['back']);
  } finally {
    process.env = env;
  }
});
