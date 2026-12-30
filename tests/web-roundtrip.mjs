import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {mkdtemp,readFile,rm,writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {get} from 'node:http';
import {connect} from 'node:tls';
import {createHash,X509Certificate} from 'node:crypto';
import {setTimeout as sleep} from 'node:timers/promises';

const [url,chrome,code,fingerprint] = process.argv.slice(2);
const address = new URL(url), token = address.hash.slice(1), lan = address.protocol==='https:';
async function until(check,title) {
 for (let i=0;i<120;i++) { const value = await check(); if (value) return value; await sleep(50); }
 assert.fail(`未等到：${title}`);
}
const api = `${address.origin}/api/windows`;
const certArgs=[];
if(lan){
 const spki=await new Promise((resolve,reject)=>{
  const socket=connect({host:address.hostname,port:Number(address.port),rejectUnauthorized:false},()=>{
   try{
    const cert=new X509Certificate(socket.getPeerCertificate().raw);
    assert.equal(cert.fingerprint256.replaceAll(':','').toLowerCase(),fingerprint);
    resolve(createHash('sha256').update(cert.publicKey.export({type:'spki',format:'der'})).digest('base64'));
   }catch(e){reject(e);}finally{socket.end();}
  });
  socket.on('error',reject);
 });
 certArgs.push(`--ignore-certificate-errors-spki-list=${spki}`);
}else{
assert.equal((await fetch(api)).status,401);
const wrongHost = await new Promise((resolve,reject)=>{
 get(api,{headers:{Host:'invalid.local',Authorization:`Bearer ${token}`}},response=>{response.resume();resolve(response.statusCode);}).on('error',reject);
});
assert.equal(wrongHost,403);
const snapshot = await fetch(api,{headers:{Authorization:`Bearer ${token}`}}).then(r=>r.json());
assert.equal(snapshot.length,1);
assert.equal((await fetch(`${api}/${snapshot[0].window}/prompt`,{
 method:'POST',headers:{Authorization:`Bearer ${token}`,Origin:'http://invalid.local','Content-Type':'application/json'},
 body:JSON.stringify({session:snapshot[0].state.session,text:'must not run'})
})).status,403);
assert.equal((await fetch(`${api}/${snapshot[0].window}/prompt`,{
 method:'POST',headers:{Authorization:`Bearer ${token}`,Origin:address.origin,'Content-Type':'application/json'},
 body:JSON.stringify({session:'stale-session',text:'must not run'})
})).status,409);
}
const dir = await mkdtemp(join(tmpdir(),'pis-web-chrome-'));
const child = spawn(chrome,['--headless=new','--no-first-run','--remote-debugging-port=0',`--user-data-dir=${dir}`,...certArgs,url],{stdio:'ignore'});
const exited = new Promise(resolve=>{child.once('exit',resolve);child.once('error',resolve);});
let ws;
try {
 const port = (await until(()=>readFile(join(dir,'DevToolsActivePort'),'utf8').catch(()=>''),'Chrome 启动')).split('\n')[0];
 const target = await until(async ()=>(await fetch(`http://127.0.0.1:${port}/json/list`).then(r=>r.json())).find(t=>t.type==='page'&&t.url.startsWith(address.origin)),'网页');
 ws = new WebSocket(target.webSocketDebuggerUrl);
 await new Promise((resolve,reject)=>{ws.onopen=resolve;ws.onerror=reject;});
 let seq=0;
 const pending=new Map();
 ws.onmessage=({data})=>{const m=JSON.parse(data);pending.get(m.id)?.(m);};
 const call=(method,params={})=>new Promise((resolve,reject)=>{
  const id=++seq;pending.set(id,m=>{pending.delete(id);m.error?reject(Error(m.error.message)):resolve(m.result);});
  ws.send(JSON.stringify({id,method,params}));
 });
 async function js(expression) {
  const result=await call('Runtime.evaluate',{expression,returnByValue:true,awaitPromise:true});
  if(result.exceptionDetails)throw Error(result.exceptionDetails.exception.description);
  return result.result.value;
 }
 const thread=()=>js(`document.querySelector('#thread')?.textContent`);
 const click=id=>js(`document.getElementById(${JSON.stringify(id)}).click()`);
 const listing=()=>js(`fetch('/api/workbench').then(r=>r.json())`);
 const post=(path,data)=>js(`fetch(${JSON.stringify(path)},{method:'POST',headers:{'Content-Type':'application/json'},body:${JSON.stringify(JSON.stringify(data))}}).then(r=>r.status)`);
 const input=(id,value)=>js(`{const input=document.getElementById(${JSON.stringify(id)});input.value=${JSON.stringify(value)};input.dispatchEvent(new Event('input'));}`);
 const send=async text=>{await until(()=>js(`!document.getElementById('prompt').disabled`),'输入框可用');await input('prompt',text);await click('send');};
 const row=id=>`[data-id="${id}"]`;
 const rowClick=id=>js(`document.querySelector(${JSON.stringify(row(id))}).click()`);
 async function gesture(selector, swipe=false){
  const {x,y}=await until(()=>js(`(()=>{const el=document.querySelector(${JSON.stringify(selector)});if(!el?.getClientRects().length)return;el.scrollIntoView({block:'nearest'});const r=el.getBoundingClientRect();return {x:Math.round(r.left+r.width*.7),y:Math.round(r.top+r.height*.5)};})()`),selector);
  await call('Input.dispatchTouchEvent',{type:'touchStart',touchPoints:[{x,y}]});
  if(swipe){for(const dx of [25,60,105])await call('Input.dispatchTouchEvent',{type:'touchMove',touchPoints:[{x:x-dx,y}]});}
  else await sleep(600);
  await call('Input.dispatchTouchEvent',{type:'touchEnd',touchPoints:[]});
 }
 const sheet=title=>until(()=>js(`document.getElementById('session-sheet').open&&document.getElementById('sheet-title').textContent===${JSON.stringify(title)}`),title);
 const back=()=>click('back');
 let archive, original;
 const openLive=async()=>{
  await until(()=>js(`!!document.querySelector('[data-id^="@"]')`),'工作台显示已运行会话');
  await js(`document.querySelector('[data-id^="@"]').click()`);
 };
 async function shot(filename){
  if(!process.env.PIS_SCREENSHOTS)return;
  const {data}=await call('Page.captureScreenshot',{format:'png'});
  await writeFile(join(process.env.PIS_SCREENSHOTS,filename),Buffer.from(data,'base64'));
 }
 await call('Emulation.setDeviceMetricsOverride',{width:390,height:844,deviceScaleFactor:1,mobile:true});
 if(lan)await call('Emulation.setTouchEmulationEnabled',{enabled:true,maxTouchPoints:1});
 if(lan){
  await until(()=>js(`!!document.querySelector('#connect:not([hidden])')`),'未配对首页');
  assert.equal(await js(`fetch('/api/workbench').then(r=>r.status)`),401);
  await js(`document.getElementById('connect').click()`);
  await shot('pis-lan-pair.png');
  const pair=code=>js(`{document.getElementById('code').value=${JSON.stringify(code)};document.getElementById('pair-submit').click();}`);
  await pair(code==='000000'?'000001':'000000');
  await until(()=>js(`!document.getElementById('pair-error').hidden`),'错误配对码被拒绝');
  await pair(code);
  await until(()=>js(`!document.getElementById('connected').hidden`),'配对成功');
  assert.equal(await js(`fetch('/api/pair',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({code:${JSON.stringify(code)}})}).then(r=>r.status)`),410);
  const before=await listing();
  [archive]=before.history; [original]=before.live;
  await until(()=>js(`!!document.querySelector('[data-id]:not([data-id^="@"])')`),'历史会话');
  await shot('pis-lan-workbench.png');
  assert.equal(await post('/api/sessions',{directory:'/arbitrary/from-browser'}),400);
  await rowClick(archive.id);
  await until(async()=>(await thread())?.includes('history-only'),'可读取原生历史');
  assert.deepEqual((await listing()).live.map(r=>r.id),[original.id],'查看历史不会启动 Pi');
  await back();
  await openLive();
 }
 await until(async ()=>(await thread())?.includes('Pi fixture reply: from-terminal'),'终端回复出现在 Chrome');
 await send('from-chrome');
 await until(async ()=>(await js(`document.getElementById('status').textContent`)).includes('fixture-tool'),'Chrome 显示工具运行中');
 if(lan){
  const cards=()=>js(`Array.from(document.querySelectorAll('details.tool')).slice(-2).map(el=>({name:el.querySelector('summary>span').textContent,state:el.querySelector('.tool-state').textContent,open:el.open,text:el.textContent}))`);
  const both=await until(async()=>{const list=await cards();return list.length===2&&list.every(card=>card.state==='运行中'&&card.text.includes('Progress'))&&list;},'两个并行调用分别呈现进度');
  assert.deepEqual(both.map(x=>[x.name,x.open]),[['fixture-tool-a',false],['fixture-tool-b',false]]);
  await js(`Array.from(document.querySelectorAll('details.tool')).at(-2).querySelector('summary').click()`);
  await until(async()=>{const [a,b]=await cards();return a?.state==='运行中'&&b?.state==='失败';},'后发调用先失败，首个仍在运行');
  const results=await until(async()=>{const [a,b]=await cards();return a?.state==='完成'&&b?.state==='失败'&&[a,b];},'完成和失败按调用顺序保留');
  assert.ok(results[0].open);
  assert.ok(results[1].text.includes('Result fixture-tool-b'));
  assert.ok(!((await thread()).includes('PRIVATE-FIXTURE-THINKING')));
 }
 await until(async ()=>(await thread()).includes('Pi fixture reply: from-chrome'),'Chrome 收到同一 Pi 的回复');
 await shot(lan?'pis-lan-chat.png':'pis-live-bridge.png');
 await call('Page.reload');
 if(lan) await openLive();
 await until(async ()=>(await thread())?.includes('Pi fixture reply: from-chrome'),'刷新后仍是原会话');
 assert.equal(await js(`Array.from(document.querySelectorAll('article[data-kind=user] p, article.mine .message')).filter(x=>x.textContent==='from-chrome').length`),1);
 if(lan){
  await back();
  await gesture(row(archive.id)); await sheet('会话操作');
  assert.ok(await js(`document.getElementById('menu-close').hidden&&!document.getElementById('menu-delete').hidden`));
  await click('menu-cancel');
  await rowClick(archive.id);
  await until(async()=>(await thread())?.includes('history-only'),'打开历史会话');
  await gesture('#title-edit'); await sheet('重命名会话');
  await input('session-name','续聊原会话'); await click('save-session');
  await until(()=>js(`document.getElementById('title-edit').textContent==='续聊原会话'&&!document.getElementById('session-sheet').open`),'历史改名成功');
  await send('resume-once');
  await until(async()=>(await thread())?.includes('Pi fixture reply: resume-once'),'历史恢复后同一会话收到回复');
  const resumed=(await listing()).live.find(r=>r.title==='续聊原会话');
  assert.ok(resumed&&resumed.id!==original.id);
  assert.equal(await post(`/api/history/${archive.id}`,{action:'delete'}),409,'历史 ID 不可删除已恢复的会话');
  await call('Page.reload');
  await until(()=>js(`!!document.querySelector(${JSON.stringify(row(resumed.id))})`),'刷新后列表显示已恢复会话');
  await rowClick(resumed.id);
  await until(async()=>(await thread())?.includes('Pi fixture reply: resume-once'),'刷新后仍可看到续聊回复');
  assert.equal(await js(`Array.from(document.querySelectorAll('article.mine .message')).filter(x=>x.textContent==='resume-once').length`),1);
  await back();
  await click('new-session'); await sheet('新建会话');
  await input('folder',(await listing()).directories[0].id); await click('save-session');
  await until(()=>js(`!document.getElementById('prompt').disabled`),'新窗口接入');
  await gesture('#title-edit'); await sheet('重命名会话');
  await input('session-name','待归档窗口'); await click('save-session');
  await until(()=>js(`document.getElementById('title-edit').textContent==='待归档窗口'&&!document.getElementById('session-sheet').open`),'运行中改名成功');
  const created=(await listing()).live.find(r=>r.title==='待归档窗口');
  assert.ok(created);
  await send('keep-this-reply');
  await until(async()=>(await thread())?.includes('Pi fixture reply: keep-this-reply'),'新会话已保存一轮');
  await until(()=>js(`document.getElementById('status').textContent==='已同步'`),'首轮结束');
  await send('interrupt-this-round');
  await until(async()=>(await thread())?.includes('interrupt-this-round'),'待中断消息已保存');
  assert.equal(await post(`/api/live/${created.id}`,{action:'close',interrupt:false}),409);
  await back();
  await gesture(row(created.id)); await sheet('会话操作');
  assert.ok(await js(`!document.getElementById('menu-close').hidden&&document.getElementById('menu-delete').hidden`));
  await click('menu-cancel');
  await gesture(row(created.id),true);
  const action=id=>`[data-action="${id}"]`;
  const revealed=id=>js(`document.querySelector(${JSON.stringify(row(id))}).parentElement.dataset.revealed==='true'`);
  const swipeClick=id=>js(`document.querySelector(${JSON.stringify(action(id))}).click()`);
  assert.ok(await revealed(created.id));
  await swipeClick(created.id); await sheet('关闭窗口？');
  await click('save-session');
  const archived=await until(async()=>{const l=await listing();return !l.live.some(r=>r.id===created.id)&&l.history.find(r=>r.title==='待归档窗口');},'关闭窗口后移入历史');
  await until(()=>js(`!!document.querySelector(${JSON.stringify(row(archived.id))})`),'工作台更新归档列表');
  await rowClick(archived.id);
  await until(async()=>(await thread())?.includes('Pi fixture reply: keep-this-reply'),'关闭后保留已保存回复');
  assert.ok((await thread()).includes('interrupt-this-round'));
  await back();
  await gesture(row(archived.id),true);
  assert.ok(await revealed(archived.id));
  await swipeClick(archived.id);await sheet('删除会话？');
  await shot('pis-lan-delete.png');
  await click('cancel');
  assert.ok((await listing()).history.some(r=>r.id===archived.id),'取消确认不删除');
  await swipeClick(archived.id);await sheet('删除会话？');await click('save-session');
  await until(async()=>!(await listing()).history.some(r=>r.id===archived.id),'确认后移到废纸篓');
 }
 console.log('Chrome 消息往返、刷新不重发、来源校验及会话管理：通过');
} finally {
 ws?.close(); child.kill(); await exited; await rm(dir,{recursive:true,force:true,maxRetries:2});
}
