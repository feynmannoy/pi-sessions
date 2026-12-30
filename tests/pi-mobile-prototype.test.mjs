import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { test } from 'node:test';

const chrome = process.env.CHROME_BIN || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const page = new URL('../docs/pi-mobile-b.html', import.meta.url).href;

async function until(check, description) {
 for (let i = 0; i < 100; i++) {
  const value = await check();
  if (value) return value;
  await sleep(50);
 }
 assert.fail(`未等到：${description}`);
}

test('手机原型：配对、消息状态和会话管理', {
 skip: !existsSync(chrome) && '请通过 CHROME_BIN 指定 Chrome 可执行文件', timeout: 20000,
}, async () => {
 const profile = await mkdtemp(join(tmpdir(), 'pis-mobile-test-'));
 const child = spawn(chrome, ['--headless=new','--no-first-run','--remote-debugging-port=0', `--user-data-dir=${profile}`, page], {stdio:'ignore'});
 const exited = new Promise(resolve => { child.once('exit',resolve); child.once('error',resolve); });
 let ws;
 try {
  const portFile = await until(() => readFile(join(profile,'DevToolsActivePort'),'utf8').catch(() => ''),'Chrome 启动');
  const targets = `http://127.0.0.1:${portFile.split('\n')[0]}/json/list`;
  const target = await until(async () => (await fetch(targets).then(r => r.json())).find(t => t.type === 'page' && t.url === page),'原型页面');
  ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve,reject) => { ws.onopen = resolve; ws.onerror = reject; });
  let seq = 0;
  const replies = new Map();
  ws.onmessage = ({data}) => { const msg = JSON.parse(data); replies.get(msg.id)?.(msg); };
  const cdp = (method,params) => new Promise((resolve,reject) => {
   const id = ++seq;
   replies.set(id,m => { replies.delete(id); m.error ? reject(Error(m.error.message)) : resolve(m.result); });
   ws.send(JSON.stringify({id,method,params}));
  });
  async function js(expression) {
   const r = await cdp('Runtime.evaluate',{expression,returnByValue:true});
   if (r.exceptionDetails) throw Error(r.exceptionDetails.exception.description);
   return r.result.value;
  }
  const click = selector => js(`document.querySelector(${JSON.stringify(selector)}).click()`);
  const text = id => js(`document.getElementById('${id}').textContent`);
  const hidden = id => js(`document.getElementById('${id}').hidden`);
  const set = (id,value) => js(`{const input=document.getElementById('${id}'); input.value=${JSON.stringify(value)}; input.dispatchEvent(new Event('input'));}`);
  const width = (width,height) => cdp('Emulation.setDeviceMetricsOverride',{width,height,deviceScaleFactor:1,mobile:true});
  async function shot(name) {
   if (!process.env.PIS_SCREENSHOTS) return;
   const {data} = await cdp('Page.captureScreenshot',{format:'png'});
   await writeFile(join(process.env.PIS_SCREENSHOTS,`${name}.png`),Buffer.from(data,'base64'));
  }
  await width(390,844);
  assert.equal(await hidden('new-session'),true);
  await click('#connect-button'); await set('code','482617'); await click('#pair-submit');
  assert.match(await text('pair-submit'),/正在配对/);
  await until(async () => !(await hidden('new-session')),'配对成功');
  await click('[data-session=switch]');
  assert.match(await text('events'),/思考过程/);
  assert.equal(await js(`document.querySelector('.thought').open`),false);
  await click('.thought summary'); await click('.activity:not(.thought) summary');
  assert.equal(await js(`document.querySelectorAll('details[open]').length`),2);
  await shot('thought-and-tool');
  await set('prompt','手机测试'); await click('#send');
  assert.match(await text('events'),/正在思考/);
  await until(async () => (await text('events')).includes('正在调用工具'),'工具调用中');
  await until(async () => (await text('events')).includes('演示回复'),'最终回复');
  const touch = (type,touchPoints = []) => cdp('Input.dispatchTouchEvent',{type,touchPoints});
  const point = selector => js(`{const n=document.querySelector(${JSON.stringify(selector)});n.scrollIntoView({block:'center'});const r=n.getBoundingClientRect();({x:r.x+r.width/2,y:r.y+r.height/2})}`);
  const hold = async (selector, title) => {
   await touch('touchStart',[await point(selector)]);
   await until(async () => (await text('sheet-title')) === title && await js(`document.querySelector('#session-sheet').open`),title);
   await touch('touchEnd');
  };
  const swipe = async selector => {
   const start = await point(selector);
   await touch('touchStart',[start]);
   await touch('touchMove',[{x:start.x-22,y:start.y}]);
   await touch('touchMove',[{x:start.x-90,y:start.y}]);
   await touch('touchEnd');
   assert.equal(await js(`document.querySelector(${JSON.stringify(selector)}).parentElement.dataset.revealed`),'true');
   assert.equal(await hidden('home'),false);
  };
  await hold('#title-edit','重命名会话');
  await set('session-name','切换窗口回归'); await click('#save-session');
  assert.equal(await text('title'),'切换窗口回归'); assert.equal(await hidden('connect-button'),true);
  await click('#back-button'); assert.equal(await js(`!!document.querySelector('#manage')`),false);
  await hold('[data-session=switch]','会话操作');
  assert.equal(await hidden('menu-archive'),false); assert.equal(await hidden('menu-delete'),true);
  await shot('running-menu'); await click('#menu-rename'); await set('session-name','切换窗口测试'); await click('#save-session');
  assert.equal(await js(`document.querySelector('[data-session=switch] .row-name').textContent`),'切换窗口测试');
  await hold('[data-session=keys]','会话操作');
  assert.equal(await hidden('menu-archive'),true); assert.equal(await hidden('menu-delete'),false);
  await click('#menu-delete'); assert.match(await text('sheet-copy'),/不可撤销/); await click('#cancel');
  await click('#new-session'); await click('#save-session');
  assert.equal(await js(`document.querySelector('#session-sheet').open`),true);
  await set('folder','~/work/dotfiles'); await set('session-name','配置演练'); await shot('new-session'); await click('#save-session');
  assert.equal(await text('title'),'配置演练'); assert.equal(await text('subtitle'),'~/work/dotfiles'); assert.equal(await hidden('empty-chat'),false);
  await set('prompt','断线后补齐'); await click('#send'); await click('#back-button');
  await click('#connect-button'); await click('#disconnect'); await click('[data-session^=new-]');
  assert.equal(await hidden('offline-note'),false); assert.doesNotMatch(await text('events'),/演示回复/);
  await click('#back-button'); await click('#connect-button'); await click('#retry'); await click('[data-session^=new-]');
  await until(async () => (await text('events')).includes('演示回复'),'重连后补齐回复');
  await click('#back-button'); await swipe('[data-session^=new-]'); await shot('swipe-running');
  assert.equal(await js(`document.querySelector('[data-action^=new-]').dataset.kind`),'archive');
  await click('[data-action^=new-]');
  assert.equal(await js(`!!document.querySelector('.group:last-child [data-session^=new-]')`),true);
  await click('.group:last-child [data-session^=new-]');
  assert.match(await text('events'),/断线后补齐/); assert.equal(await hidden('compose'),true);
  await click('#back-button'); await swipe('.group:last-child [data-session^=new-]'); await shot('swipe-history');
  assert.equal(await js(`document.querySelector('[data-action^=new-]').dataset.kind`),'delete');
  await click('[data-action^=new-]'); assert.match(await text('sheet-copy'),/不可撤销/); await click('#cancel');
  assert.equal(await js(`!!document.querySelector('[data-session^=new-]')`),true);
  await click('[data-action^=new-]'); await click('#save-session');
  assert.equal(await js(`!!document.querySelector('[data-session^=new-]')`),false);
  await width(320,600); assert.equal(await js('document.documentElement.scrollWidth'),320);
 } finally {
  ws?.close(); child.kill(); await exited;
  await rm(profile,{recursive:true,force:true,maxRetries:2});
 }
});
