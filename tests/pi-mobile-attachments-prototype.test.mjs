import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { test } from 'node:test';

const chrome = process.env.CHROME_BIN || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const url = new URL('../docs/pi-mobile-attachments-prototype.html', import.meta.url).href;

async function until(check) {
 for (let i = 0; i < 80; i++) {
  const value = await check();
  if (value) return value;
  await sleep(50);
 }
 assert.fail('Chrome 未打开原型');
}

test('手机附件原型：触摸看图、附件预览和顺序排队', {
 skip: !existsSync(chrome) && '请通过 CHROME_BIN 指定 Chrome', timeout: 15000,
}, async () => {
 const profile = await mkdtemp(join(tmpdir(), 'pis-attachments-'));
 const child = spawn(chrome, ['--headless=new','--no-first-run','--remote-debugging-port=0', `--user-data-dir=${profile}`, url], {stdio:'ignore'});
 const exited = new Promise(resolve => { child.once('exit',resolve); child.once('error',resolve); });
 let ws;
 try {
  const port = (await until(() => readFile(join(profile,'DevToolsActivePort'),'utf8').catch(() => ''))).split('\n')[0];
  const target = await until(async () => (await fetch(`http://127.0.0.1:${port}/json/list`).then(r => r.json())).find(t => t.url === url));
  ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((resolve,reject) => { ws.onopen = resolve; ws.onerror = reject; });
  let seq = 0;
  const replies = new Map();
  ws.onmessage = ({data}) => { const msg = JSON.parse(data); replies.get(msg.id)?.(msg); };
  const cdp = (method,params = {}) => new Promise((resolve,reject) => {
   const id = ++seq;
   replies.set(id,m => { replies.delete(id); m.error ? reject(Error(m.error.message)) : resolve(m.result); });
   ws.send(JSON.stringify({id,method,params}));
  });
  const js = async expression => {
   const r = await cdp('Runtime.evaluate',{expression,returnByValue:true});
   if (r.exceptionDetails) throw Error(r.exceptionDetails.exception.description);
   return r.result.value;
  };
  const click = selector => js(`document.querySelector(${JSON.stringify(selector)}).click()`);
  const width = (width,height,mobile) => cdp('Emulation.setDeviceMetricsOverride',{width,height,deviceScaleFactor:1,mobile});
  async function shot(name) {
   if (!process.env.PIS_SCREENSHOTS) return;
   const {data} = await cdp('Page.captureScreenshot',{format:'png'});
   await writeFile(join(process.env.PIS_SCREENSHOTS,`pis-attachments-${name}.png`),Buffer.from(data,'base64'));
  }
  await width(390,844,true);
  await cdp('Emulation.setTouchEmulationEnabled',{enabled:true});
  assert.equal(await js(`!!document.querySelector('#sample-reply a')`),false);
  await shot('mobile');
  await click('#sample-reply .thumb');
  assert.equal(await js(`document.querySelector('#counter').textContent`),'1 / 3');
  const touch = (type,touchPoints = []) => cdp('Input.dispatchTouchEvent',{type,touchPoints});
  const y = await js(`{const r=document.querySelector('#stage').getBoundingClientRect();r.top+r.height/2}`);
  await touch('touchStart',[{x:280,y}]);
  await touch('touchMove',[{x:240,y}]);
  await touch('touchMove',[{x:120,y}]);
  await touch('touchEnd');
  assert.equal(await js(`document.querySelector('#counter').textContent`),'2 / 3');
  await shot('viewer');
  await click('#close-viewer');
  await until(() => js(`document.activeElement.matches('#sample-reply .thumb')`));
  await click('#attach'); await shot('picker'); await click('#pick-samples');
  await click('#draft .icon-only');
  assert.equal(await js(`document.querySelectorAll('#draft .thumb').length`),2);
  await shot('draft'); await click('#send');
  assert.match(await js(`document.querySelector('#queue').textContent`),/2 个附件/);
  await js(`{const p=document.querySelector('#prompt'); p.value='第二条'; p.dispatchEvent(new Event('input'));}`);
  await click('#send'); await shot('queue');
  await click('#finish');
  assert.equal(await js(`document.querySelector('#thread').lastElementChild.querySelectorAll('.thumb').length`),2);
  assert.match(await js(`document.querySelector('#queue').textContent`),/第二条/);
  await click('#finish');
  assert.equal(await js(`document.querySelector('#thread').lastElementChild.textContent`),'第二条');
  assert.equal(await js(`document.querySelector('#queue').hidden`),true);
  await width(320,650,true);
  assert.equal(await js(`document.documentElement.scrollWidth`),320);
  await width(1050,850,false); await shot('desktop');
 } finally {
  ws?.close(); child.kill(); await exited;
  await rm(profile,{recursive:true,force:true});
 }
});
