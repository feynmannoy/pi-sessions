import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {mkdtemp,readFile,rm,writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {get} from 'node:http';
import {connect} from 'node:tls';
import {createHash,X509Certificate} from 'node:crypto';
import {setTimeout as sleep} from 'node:timers/promises';

const [url,chrome,code,fingerprint,caPath] = process.argv.slice(2);
const address = new URL(url), token = address.hash.slice(1), lan = address.protocol==='https:';
async function until(check,title,attempts=120) {
 for (let i=0;i<attempts;i++) { const value = await check(); if (value) return value; await sleep(50); }
 assert.fail(`未等到：${title}`);
}
const api = `${address.origin}/api/windows`;
const certArgs=[];
if(lan){
 const ca=new X509Certificate(await readFile(caPath));
 assert.equal(ca.fingerprint256.replaceAll(':','').toLowerCase(),fingerprint);
 // Validate the real chain before pinning the verified leaf in the isolated Chrome profile.
 const spki=await new Promise((resolve,reject)=>{
  const socket=connect({host:address.hostname,port:Number(address.port),ca:ca.toString()},()=>{
   try{
    const cert=new X509Certificate(socket.getPeerCertificate().raw);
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
 const badge=()=>js(`{const b=document.getElementById('connected');[b.hidden,b.textContent,getComputedStyle(b.querySelector('.dot')).backgroundColor]}`);
 const click=id=>js(`document.getElementById(${JSON.stringify(id)}).click()`);
 const listing=()=>js(`fetch('/api/workbench').then(r=>r.json())`);
 const post=(path,data)=>js(`fetch(${JSON.stringify(path)},{method:'POST',headers:{'Content-Type':'application/json'},body:${JSON.stringify(JSON.stringify(data))}}).then(r=>r.status)`);
 const input=(id,value)=>js(`{const input=document.getElementById(${JSON.stringify(id)});input.value=${JSON.stringify(value)};input.dispatchEvent(new Event('input'));}`);
 const send=async text=>{await until(()=>js(`!document.getElementById('prompt').disabled`),'输入框可用');await input('prompt',text);await until(()=>js(`!document.getElementById('send').disabled&&!document.getElementById('send').hidden`),'发送按钮可用');await click('send');};
 const attachPhotos=async count=>{
  await until(()=>js(`!$('attach-photo').disabled`),'图片按钮可用');
  await js(`(async()=>{const jpeg=await fetch('/avatars/pi.jpg').then(r=>r.blob()), transfer=new DataTransfer();for(let i=0;i<${count};i++)transfer.items.add(new File([jpeg,new Uint8Array(38000)],'demo-'+i+'.jpg',{type:'image/jpeg'}));const input=$('photo-input');input.files=transfer.files;input.dispatchEvent(new Event('change'));})()`);
  await until(()=>js(`document.querySelectorAll('#photo-draft .photo-thumb').length===${count}`),'图片预览出现');
 };
 const row=id=>`[data-id="${id}"]`;
 const rowClick=id=>js(`document.querySelector(${JSON.stringify(row(id))}).click()`);
 async function gesture(selector, swipe=false){
  const {x,y}=await until(()=>js(`(()=>{const el=document.querySelector(${JSON.stringify(selector)});if(!el?.getClientRects().length)return;el.scrollIntoView({block:'nearest'});const r=el.getBoundingClientRect();return {x:Math.round(r.left+r.width*.7),y:Math.round(r.top+r.height*.5)};})()`),selector);
  await call('Input.dispatchTouchEvent',{type:'touchStart',touchPoints:[{x,y}]});
  if(swipe===true){for(const dx of [25,60,105])await call('Input.dispatchTouchEvent',{type:'touchMove',touchPoints:[{x:x-dx,y}]});}
  else if(!swipe)await sleep(600);
  await call('Input.dispatchTouchEvent',{type:'touchEnd',touchPoints:[]});
 }
 async function drag(x,y,dx,dy,held){
  await call('Input.dispatchTouchEvent',{type:'touchStart',touchPoints:[{x,y}]});
  for(let i=1;i<=5;i++){
   await call('Input.dispatchTouchEvent',{type:'touchMove',touchPoints:[{x:x+dx*i/5,y:y+dy*i/5}]});
   await sleep(30);
  }
  await sleep(150);if(held)await held();
  await call('Input.dispatchTouchEvent',{type:'touchEnd',touchPoints:[]});await sleep(150);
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
 if(lan){
  await call('Emulation.setTouchEmulationEnabled',{enabled:true,maxTouchPoints:1});
  await call('Emulation.setEmulatedMedia',{features:[{name:'prefers-reduced-motion',value:'no-preference'}]});
 }
 if(lan){
  assert.deepEqual(await js(`[
   document.querySelector('meta[name="theme-color"]').content,
   getComputedStyle(document.documentElement).backgroundColor,
   getComputedStyle(document.querySelector('.bar')).backgroundColor
  ]`),['#ffffff','rgb(255, 255, 255)','rgb(255, 255, 255)'],'手机安全区和标题栏同色');
  await until(()=>js(`!!document.querySelector('#connect:not([hidden])')`),'未配对首页');
  assert.equal(await js(`fetch('/api/workbench').then(r=>r.status)`),401);
  assert.equal(await post('/api/sessions',{path:'/tmp'}),401,'手填路径仍需配对');
  assert.equal(await js(`fetch('/api/push').then(r=>r.status)`),401,'推送设置需要已配对设备');
  assert.equal(await post('/api/windows/1/choice',{session:'fake',round:1,choiceId:'fake',optionId:'no'}),401);
  await js(`document.getElementById('connect').click()`);
  await shot('pis-lan-pair.png');
  const pair=code=>js(`{document.getElementById('code').value=${JSON.stringify(code)};document.getElementById('pair-submit').click();}`);
  await pair(code==='000000'?'000001':'000000');
  await until(()=>js(`!document.getElementById('pair-error').hidden`),'错误配对码被拒绝');
  await pair(code);
  await until(()=>js(`!document.getElementById('connected').hidden`),'配对成功');
  assert.equal(await js(`fetch('/api/pair',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({code:${JSON.stringify(code)}})}).then(r=>r.status)`),410);
  await until(()=>js(`!!pushSetup&&!$('push-toggle').disabled`),'推送设置与 Service Worker 已就绪');
  const pushBadge=()=>js(`{const b=$('push-toggle');[b.textContent.trim(),b.getAttribute('aria-pressed'),getComputedStyle(b.querySelector('.dot')).backgroundColor,b.nextElementSibling.id,$('push-status').hidden]}`);
  assert.deepEqual(await pushBadge(),['通知','false','rgb(151, 59, 48)','connected',true]);
  assert.equal(await js(`!!$('push-test')||!!$('push-controls')`),false,'没有单独的通知区域或测试按钮');
  // Test browser enrollment and revocation without subscribing a real device or contacting an external provider.
  await js(`(async()=>{
   const pair=await crypto.subtle.generateKey({name:'ECDH',namedCurve:'P-256'},true,['deriveBits']);
   const key=new Uint8Array(await crypto.subtle.exportKey('raw',pair.publicKey));
   const b64=bytes=>btoa(String.fromCharCode(...bytes)).replaceAll('+','-').replaceAll('/','_').replace(/=+$/,'');
   PushManager.prototype.subscribe=async options=>{
    if(options.applicationServerKey.length!==65||!options.userVisibleOnly)throw Error('Web Push options');
    return {toJSON:()=>({endpoint:'https://web.push.apple.com/fixture',keys:{p256dh:b64(key),auth:b64(new Uint8Array(16))}}),unsubscribe:async()=>true};
   };
  })()`);
  await click('push-toggle');
  await until(()=>js(`$('push-toggle').getAttribute('aria-pressed')==='true'&&!$('push-toggle').disabled`),'完成通知开启');
  assert.deepEqual(await pushBadge(),['通知','true','rgb(33, 99, 76)','connected',true]);
  assert.ok(await js(`fetch('/api/push').then(r=>r.json()).then(s=>s.enabled)`));
  await click('push-toggle');
  await until(()=>js(`$('push-toggle').getAttribute('aria-pressed')==='false'&&!$('push-toggle').disabled`),'完成通知关闭');
  assert.deepEqual(await pushBadge(),['通知','false','rgb(151, 59, 48)','connected',true]);
  assert.equal(await post('/api/push/test',{}),404,'不再提供测试通知');
  assert.deepEqual(await js(`(async()=>{const manifest=await fetch('/manifest.webmanifest').then(r=>r.json()), image=new Image();image.src=manifest.icons[0].src;await image.decode();return [manifest.icons[0].sizes,image.naturalWidth,image.naturalHeight]})()`),['192x192',192,192]);
  assert.equal(await js(`fetch('/api/push').then(r=>r.json()).then(s=>s.enabled)`),false);
  const before=await listing();
  [archive]=before.history; [original]=before.live;
  await until(()=>js(`!!document.querySelector('[data-id]:not([data-id^="@"])')`),'历史会话');
  const archivePath=`${row(archive.id)} .path`;
  assert.equal(await js(`document.querySelector(${JSON.stringify(archivePath)}).textContent`),archive.directory_label);
  assert.equal(await js(`document.querySelector(${JSON.stringify(archivePath)}).title`),archive.directory);
  assert.equal(await js(`document.getElementById('home-meta').textContent`),'');
  assert.equal(await js(`!!document.getElementById('gesture-hint')`),false);
  assert.deepEqual(await badge(),[false,'已连接','rgb(33, 99, 76)']);
  await shot('pis-lan-workbench.png');
  assert.equal(await post('/api/sessions',{directory:'/arbitrary/from-browser'}),400);
  assert.equal(await post('/api/sessions',{path:'relative/path'}),400);
  await gesture(`[data-more="${archive.id}"]`,'tap');await sheet(archive.title);
  await click('menu-cancel');
  await call('Page.navigate',{url:new URL(`/?session=${archive.id}`,url).href});
  await until(async()=>(await thread())?.includes('history-only'),'通知链接可打开原生历史');
  assert.deepEqual((await listing()).live.map(r=>r.id),[original.id],'查看历史不会启动 Pi');
  assert.equal(await js(`getComputedStyle(document.querySelector('#thread .message')).webkitUserSelect`),'text');
  assert.equal(await js(`getComputedStyle(document.querySelector('#title-edit')).webkitUserSelect`),'none');
  await js(`{
   state.items=Array.from({length:4},(_,j)=>[
    {kind:'user',text:'滚动热区回归'},
    ...Array.from({length:13},(_,i)=>({kind:'tool',tool:{id:'qa-'+j+'-'+i,name:'read',state:'done',args:'{}'}})),
    {kind:'assistant',text:'链外正文'}
   ]).flat();renderChat();
   const c=$('chat'), a=c.querySelector('.reply-turn:last-child .activity-scroll');
   c.scrollTop+=a.getBoundingClientRect().top-c.getBoundingClientRect().top-80;
   a.scrollTop=140;
  }`);
  const scrolls=()=>js(`{const c=$('chat'),a=c.querySelector('.reply-turn:last-child .activity-scroll'),r=a.getBoundingClientRect();[c.scrollTop,a.scrollTop,Math.round(r.top)+90,Math.round(r.right)]}`);
  const bars=()=>js(`[...document.querySelectorAll('#chat [data-scrolling],#chat[data-scrolling]')].map(el=>el.id||el.className)`);
  const [outer,inner,y,right]=await scrolls();
  assert.deepEqual(await bars(),[],'渲染定位不显示滚动条');
  await drag(right-35,y,0,55,async()=>assert.deepEqual(await bars(),['activity-scroll']));
  const [middle,inside,afterY]=await scrolls();
  assert.equal(middle,outer);assert.ok(inside<inner-25,'链内只滚这一轮');
  assert.deepEqual(await bars(),[],'松手后隐藏滚动条');
  await drag(12,afterY,0,65,async()=>assert.deepEqual(await bars(),['chat'],`整段热区：${JSON.stringify(await scrolls())}，触点：${await js(`document.elementFromPoint(12,${afterY})?.id`)}`));
  const [over,heldInside,boundY]=await scrolls();assert.ok(over<middle-25);assert.equal(heldInside,inside);
  await js(`document.querySelector('.reply-turn:last-child .activity-scroll').scrollTop=0`);
  await drag(right-35,boundY,0,55);
  assert.equal((await scrolls())[0],over,'单轮到边界也不带动外层');
  const swipeY=await js(`Math.round($('chat').getBoundingClientRect().top)+160`);
  await drag(80,swipeY,105,0);assert.equal(await js(`$('home').hidden`),true,'正文内横划不返回');
  await drag(12,swipeY,105,0);await until(()=>js(`!$('home').hidden`),'聊天左缘右划返回列表');
  await openLive();
 }
 try{
  await until(async ()=>(await thread())?.includes('Pi fixture reply: from-terminal'),'终端回复出现在 Chrome');
 }catch(error){
  error.message+=`；当前页面：${await js(`document.querySelector('main:not([hidden])')?.textContent.trim()`)}`;
  throw error;
 }
 if(lan){
  assert.equal(await js(`document.getElementById('subtitle').textContent`),'','会话标题下不显示目录');
  assert.ok(await js(`!document.querySelector('#thread .activity h3')`),'不显示处理过程标题');
  assert.ok(await js(`(()=>{const a=document.querySelector('#thread .reply-turn'),avatar=a.querySelector('.avatar').getBoundingClientRect(),activity=a.querySelector('.activity').getBoundingClientRect(),message=a.querySelector('.message').getBoundingClientRect();return Math.abs(activity.left-avatar.left)<1&&Math.abs(message.left-avatar.left)<1&&activity.top>=avatar.bottom+4})()`),'处理过程和回复顶格并留出间距');
  assert.equal(await js(`(()=>{const imgs=[...document.querySelectorAll('img.avatar')];return imgs.length>=2&&imgs.every(img=>img.complete&&img.naturalWidth>0)&&imgs.some(img=>img.getAttribute('src')==='/avatars/user.jpg')&&imgs.some(img=>img.getAttribute('src')==='/avatars/pi.jpg')&&!document.querySelector('#thread .byline')})()`),true,'消息显示双方头像且不显示你/Pi 标签');
  await until(()=>js(`document.getElementById('current-model').textContent==='fixture-model-a'&&document.getElementById('thinking-level').textContent==='med'&&document.getElementById('location-project').textContent==='a'&&document.getElementById('branch-name').textContent==='feature-test'&&document.getElementById('context-percent').textContent==='5%'&&document.getElementById('cache-read').textContent==='1k'`),'状态栏显示目录、分支、模型和上下文');
  const statusbarOneLine=()=>js(`(()=>{const bar=document.querySelector('.statusbar'),items=[...bar.querySelectorAll('#location-project,#location-branch,#switch-model,#thinking-level,#context')].filter(el=>el.getClientRects().length),centers=items.map(el=>{const r=el.getBoundingClientRect();return r.top+r.height/2});return bar.getBoundingClientRect().height<=50&&bar.scrollHeight<=bar.clientHeight+1&&Math.max(...centers)-Math.min(...centers)<1.5&&items.every(el=>el.getBoundingClientRect().right<=innerWidth)&&document.documentElement.scrollWidth<=innerWidth})()`);
  assert.ok(await statusbarOneLine(),'状态栏保持单行');
  await call('Emulation.setDeviceMetricsOverride',{width:320,height:640,deviceScaleFactor:1,mobile:true});
  assert.ok(await statusbarOneLine(),'窄屏状态栏保持单行');
  assert.ok(await js(`(()=>{const old=state.branch;state.branch='feature/'+('very-long-branch-'.repeat(8));updateUsage();const model=$('current-model'), ctx=$('context');const readable=model.clientWidth>=model.scrollWidth&&ctx.clientWidth>0&&ctx.getBoundingClientRect().right<=innerWidth;state.branch=old;updateUsage();return readable})()`),'长分支不挤掉模型或 ctx');
  assert.equal(await js(`!!$('switch-model').querySelector('svg')`),false);
  await click('workspace');
  await until(()=>js(`$('workspace-picker').matches(':popover-open')`),'工作区详情可打开');
  assert.deepEqual(await js(`[$('workspace-branch').textContent,$('workspace-cache-value').textContent]`),['feature-test','1k']);
  await js(`$('workspace-picker').hidePopover()`);
  const command='dir=$(mktemp -d /tmp/pi-desktop.XXXXXX) && screencapture -x "$dir/desktop.png" && ls -l "$dir/desktop.png"';
  assert.deepEqual(await js(`(()=>{const command=${JSON.stringify(command)},row=toolRow({tool:{id:'qa',name:'bash',state:'done',args:JSON.stringify({command})}},new Set());return [row.querySelector('.tool-title').textContent,row.querySelector('pre').textContent,bashLabel('mkdir -d'),bashLabel('-d'),bashLabel('# Intent: example\\nFOO=1 /usr/bin/mkdir -p')]})()`),['运行命令 mktemp',`$ ${command}`,'mkdir','','mkdir']);
  assert.ok(await js(`{const table=document.querySelector('#thread .table-scroll');table.scrollWidth>table.clientWidth&&table.tabIndex===0&&table.getBoundingClientRect().right<=innerWidth}`),'宽表格只在消息内横向滚动');
  await call('Emulation.setDeviceMetricsOverride',{width:390,height:844,deviceScaleFactor:1,mobile:true});
  const summaryText=index=>js(`document.querySelectorAll('#thread details.tool')[${index}].querySelector('summary').textContent`);
  assert.ok((await summaryText(0)).includes('读取 lan.html'));
  assert.ok(!(await summaryText(0)).includes('src/web'));
  assert.ok((await summaryText(1)).includes('运行命令 cargo'));
  assert.ok(!(await summaryText(1)).includes('fmt --check'));
  assert.ok(await js(`!document.querySelector('#thread .tool-sub')`),'工具折叠行不显示小字');
  await js(`document.querySelectorAll('#thread details.tool')[0].querySelector('summary').click();document.querySelectorAll('#thread details.tool')[1].querySelector('summary').click();`);
  assert.ok(await js(`(()=>{const d=document.querySelectorAll('#thread details.tool');return d[0].open&&d[0].querySelector('.tool-body').textContent.includes('/repo/src/web/lan.html')&&d[1].open&&d[1].querySelector('.tool-body').textContent.includes('$ cargo fmt --check')})()`),'工具展开后仍可查看完整路径和命令');
  await click('switch-model');
  await until(()=>js(`document.getElementById('model-picker').matches(':popover-open')`),'模型列表打开');
  assert.equal(await js(`[...document.querySelectorAll('.model-option')].map(b=>b.textContent.trim()+'|'+b.getAttribute('aria-pressed')).join(',')`),'Fixture Model A|true,Fixture Model B|false');
  assert.ok(await js(`(()=>{const p=document.getElementById('model-picker').getBoundingClientRect(),c=document.getElementById('composer').getBoundingClientRect();return p.bottom<=c.top+1&&p.left>=0&&p.right<=innerWidth&&p.top>=0})()`),'模型列表位于输入区上方');
  const modelSize=await js(`{const models=[...state.models,...Array.from({length:18},(_,i)=>({id:'extra-'+i,provider:'fixture',name:'Extra '+i}))];renderModelPicker({...state,models});const p=$('model-picker'),l=$('model-options');const dimensions=[p.offsetWidth,p.offsetHeight,l.scrollHeight>l.clientHeight,p.scrollHeight===p.clientHeight];l.scrollTop=150;dimensions.push(l.scrollTop>0);renderModelPicker(state);dimensions;}`);
  assert.ok(modelSize[0]<=280&&modelSize[1]<=252&&modelSize.slice(2).every(Boolean),'模型菜单限高，只有列表滚动');
  await js(`document.querySelectorAll('.model-option')[1].click()`);
  await until(()=>js(`document.getElementById('current-model').textContent==='fixture-model-b'`),'模型切换生效');
  assert.equal(await js(`document.getElementById('switch-model').getAttribute('aria-label')`),'切换模型，当前模型 fixture-model-b，思考档位 medium');
  assert.equal(await js(`document.getElementById('model-picker').matches(':popover-open')`),false);
  assert.equal((await js(`fetch('/api/windows/'+active.bridge).then(r=>r.json())`)).model.id,'fixture-model-b');
  const thresholds=await js(`(()=>{const v=document.getElementById('context-percent'),out=[];for(const tokens of [200000,200001,400000,447499,447500,450000]){state.usage.contextTokens=tokens;updateUsage();out.push([v.textContent,v.dataset.level,getComputedStyle(v).color,getComputedStyle(v).fontWeight]);}state.usage.contextTokens=25700;updateUsage();return out})()`);
  assert.deepEqual(thresholds,[['40%','normal','rgb(83, 100, 120)','400'],['40%','warning','rgb(148, 100, 0)','400'],['80%','warning','rgb(148, 100, 0)','400'],['89%','warning','rgb(148, 100, 0)','400'],['90%','danger','rgb(167, 45, 37)','400'],['90%','danger','rgb(167, 45, 37)','400']],'上下文超过 200k 变黄色，按终端逻辑四舍五入到 90% 时变红且数字保持细体');
  assert.equal(await js(`document.getElementById('context').title`),'上下文：25.7k / 500k');
 }
 await send('from-chrome');
 if(lan){
  await until(()=>js(`document.querySelector('#thread .reply-turn:last-child .phase')?.textContent.includes('正在思考')&&!document.querySelector('#composer .spin')`),'思考反馈位于回复里');
  await until(()=>js(`!!document.querySelector('#thread .reply-turn:last-child .activity-note')&&!document.querySelector('#thread .reply-turn:last-child .tool')`),'公开文字先在时间线内流式出现');
 }
 await until(async ()=>(await js(`document.getElementById('status').textContent`)).includes('fixture-tool'),'Chrome 显示工具运行中');
 if(lan){
  const cards=()=>js(`Array.from(document.querySelectorAll('details.tool')).slice(-2).map(el=>({name:el.querySelector('.tool-title').textContent,state:el.querySelector('.tool-state').textContent,open:el.open,text:el.textContent}))`);
  const both=await until(async()=>{const list=await cards();return list.length===2&&list.every(card=>card.state==='运行中'&&card.text.includes('Progress'))&&list;},'两个并行调用分别呈现进度');
  assert.deepEqual(both.map(x=>[x.name,x.open]),[['fixture-tool-a',false],['fixture-tool-b',false]]);
  await js(`Array.from(document.querySelectorAll('details.tool')).at(-2).querySelector('summary').click()`);
  await until(async()=>{const [a,b]=await cards();return a?.state==='运行中'&&b?.state==='失败';},'后发调用先失败，首个仍在运行');
  const results=await until(async()=>{const [a,b]=await cards();return a?.state==='完成'&&b?.state==='失败'&&[a,b];},'完成和失败按调用顺序保留');
  assert.ok(results[0].open);
  assert.ok(await js(`(()=>{const out=[...document.querySelectorAll('details.tool')].at(-2).querySelector('.tool-scroll');return out.scrollHeight>out.clientHeight&&out.clientHeight<180&&out.tabIndex===0;})()`),'长输出在可聚焦的固定区域内滚动');
  assert.ok(results[1].text.includes('Result fixture-tool-b'));
  assert.ok(!((await thread()).includes('PRIVATE-FIXTURE-THINKING')));
  assert.ok(await js(`!document.querySelector('#thread .tool-body').textContent.includes('"label"')`),'工具详情没有原始参数');
 }
 if(lan){
  const typed=`document.querySelector('[data-partial]')`;
  await until(()=>js(`state.partial?.length===12`),'收到不足一窗的首批文字');
  assert.equal(await js(`!!${typed}`),false,'首批文字先缓冲');
  await until(()=>js(`state.partial?.length===36&&${typed}?.textContent.length>0`),'攒满一窗后开始显示');
  const first=await js(`{window.replyNode=${typed};replyNode.textContent.length}`);
  assert.ok(first<36,'不一次性显示整窗');
  await until(()=>js(`${typed}===replyNode&&replyNode.textContent.length>${first}`),'没有新回包时在同一节点上继续输出');
  await until(()=>js(`state.partial?.length===44`),'收到不足一窗的下一批文字');
  assert.equal(await js(`${typed}?.textContent.length`),36,'缓冲用完后等下一窗，不按回包跳字');
  await shot('pis-lan-buffered-reply.png');
  await until(()=>js(`state.status==='idle'&&!state.partial`),'Pi 已完成回复');
  assert.ok(await js(`${typed}?.textContent.startsWith('Pi fixture reply: from-chrome')`),'Pi 完成时仍从本地缓冲收尾');
  await until(()=>js(`!${typed}&&!!document.querySelector('#thread .reply-turn:last-child .markdown table')`),'缓冲播完后渲染完整 Markdown');
 }
 await until(async ()=>(await thread()).includes('Pi fixture reply: from-chrome'),'Chrome 收到同一 Pi 的回复');
 if(lan){
  await until(()=>js(`document.getElementById('context-percent').textContent==='5%'&&document.getElementById('cache-read').textContent==='1k'`),'上下文和缓存用量');
  assert.ok(await js(`document.querySelector('.statusbar').getBoundingClientRect().bottom<=document.getElementById('compose').getBoundingClientRect().top`));
  const reply='#thread .reply-turn:last-child';
  assert.ok(await js(`!!document.querySelector('${reply} .markdown table th')&&!!document.querySelector('${reply} .markdown li code')`),'最终回复保留表格、列表和行内代码');
  assert.equal(await js(`document.querySelector('${reply} .markdown strong').textContent`),'基础格式已渲染。','中文标点紧接后文时仍只加粗标记内的文字');
  await until(()=>js(`document.getElementById('status').textContent==='已同步'`),'图片及回复已同步');
  await js(`{const turn=document.querySelector('${reply}');for(const el of turn.querySelectorAll('details[open]'))el.open=false;turn.querySelector('.activity-scroll').scrollTop=0;turn.scrollIntoView({block:'start'});}`);
  await shot('pis-lan-markdown.png');
  const imageLink=await until(()=>js(`{const img=document.querySelector('${reply} .tool-image img');img?.naturalWidth>0&&img.src}`),'读取的电脑图片在手机上可见');
  const imagePath=new URL(imageLink).pathname;
  assert.match(imagePath,/^\/api\/windows\/\d+\/image\//);
  assert.deepEqual(await js(`fetch(${JSON.stringify(imagePath)}).then(r=>[r.status,r.headers.get('content-type')])`),[200,'image/jpeg']);
  assert.equal(await js(`fetch(${JSON.stringify(imagePath)},{credentials:'omit'}).then(r=>r.status)`),401,'未配对设备不能访问图片');
  assert.equal(await js(`fetch(${JSON.stringify(imagePath.replace(/[^/]+$/,'missing'))}).then(r=>r.status)`),404,'图片接口不能用来访问其他文件');
  await js(`document.querySelector('${reply} .tool-image').scrollIntoView({block:'center'})`);
  await shot('pis-lan-image.png');
  await js(`{const fetchPage=window.fetch;window.galleryRequests=0;window.snapshotRequests=0;window.fetch=(path,...args)=>{if(String(path).includes('/images/'))window.galleryRequests++;if(String(path)==='/api/windows/'+active.bridge)window.snapshotRequests++;return fetchPage(path,...args);};}`);
  await js(`document.querySelector('${reply} .photo-thumb').click()`);
  assert.equal(await js(`$('photo-viewer').open&&$('photo-large').src.endsWith(${JSON.stringify(imagePath)})`),true);
  assert.equal(await js(`getComputedStyle($('photo-viewer'),'::backdrop').backdropFilter`),'blur(12px)');
  assert.ok(await js(`(() => {const a=$('photo-prev').getBoundingClientRect(), b=$('photo-next').getBoundingClientRect();return a.left<12 && b.right>innerWidth-12 && Math.abs(a.top+a.height/2-innerHeight/2)<1 && a.top===b.top && !$('photo-more').hidden;})()`),'大图保留居中的翻页箭头和显式加载入口');
  assert.equal(await js('window.galleryRequests'),0,'点开实时图片不扫描会话相册');
  await click('photo-more');
  await until(()=>js(`$('photo-more').hidden`),'按需索引更早图片');
  assert.equal(await js('window.galleryRequests'),1);
  await call('Input.dispatchTouchEvent',{type:'touchStart',touchPoints:[{x:12,y:120}]});
  await call('Input.dispatchTouchEvent',{type:'touchEnd',touchPoints:[]});
  await until(()=>js(`!$('photo-viewer').open`),'点背景关闭大图');
  const kittyPath='/var/folders/vm/example/T/kitty-dropped-files-23B9-9FA1/验收 截屏.jpg';
  const safePath=await js(`{const tool=document.querySelector('${reply} .tool-body');[tool.textContent,message(${JSON.stringify(kittyPath)},'').textContent,message(${JSON.stringify(kittyPath)},'','',true).textContent,message('/repo/src/web/lan.html','').textContent];}`);
  assert.ok(safePath[0].includes('验收 截屏.jpg')&&!safePath[0].includes('kitty-dropped-files'));
  assert.deepEqual(safePath.slice(1),['验收 截屏.jpg','','/repo/src/web/lan.html']);
  await sleep(1500);
  assert.ok(await js('window.snapshotRequests <= 1'),'空闲会话不再每 400 ms 拉取状态');
  const promptHeight=()=>js(`$('prompt').offsetHeight`);
  const singleLine=await promptHeight();
  await input('prompt','第一行\n第二行\n第三行');
  assert.ok(await promptHeight()>singleLine,'手机输入框随行数增高');
  await shot('pis-lan-compose-mobile.png');
  await call('Emulation.setDeviceMetricsOverride',{width:1024,height:768,deviceScaleFactor:1,mobile:false});
  assert.ok(await promptHeight()>singleLine,'桌面输入框随行数增高');
  await shot('pis-lan-compose-desktop.png');
  await call('Emulation.setDeviceMetricsOverride',{width:390,height:844,deviceScaleFactor:1,mobile:true});
  await input('prompt','测试\n'.repeat(30));
  assert.ok(await js(`$('prompt').scrollHeight>$('prompt').clientHeight`),'输入达到上限后在框内滚动');
  await gesture('#prompt','tap');
  assert.equal(await js(`getComputedStyle($('prompt')).outlineStyle`),'none','触摸不会留下默认外框');
  await call('Input.dispatchKeyEvent',{type:'keyDown',key:'Tab',code:'Tab',windowsVirtualKeyCode:9});
  assert.equal(await js(`document.activeElement===$('send')&&getComputedStyle($('send')).outlineStyle==='solid'`),true,'键盘 Tab 仍有焦点提示');
  await send('interrupt-this-round');
  assert.equal(await promptHeight(),singleLine,'发送后缩回一行');
  await until(()=>js(`!!document.querySelector('#thread .reply-turn:last-child .tool-state.running')`),'Pi 忙时可追加');
  await attachPhotos(3);
  await js(`document.querySelector('#photo-draft .photo-remove').click()`);
  assert.equal(await js(`document.querySelectorAll('#photo-draft .photo-thumb').length`),2);
  await send('');
  await until(()=>js(`$('queue-status').textContent.includes('已排队')`),'Pi 已接受纯图片后续消息');
  assert.equal(await js(`!!document.querySelector('#thread .user-content .photo-thumb')`),false,'没有提前发送给 Pi');
  await send('next-in-queue');
  await until(()=>js(`state.partial==='Pi fixture reply: next-in-queue'`),'短回复始终未填满一窗',240);
  assert.equal(await js(`!!document.querySelector('[data-partial]')`),false,'短回复先不显示');
  await until(()=>js(`state.status==='idle'&&!!document.querySelector('[data-partial]')`),'短回复结束后不用凑满就开始播放');
  await until(async()=>((await thread())||'').includes('Pi fixture reply: next-in-queue'),'两条追加消息依次完成');
  assert.match(await thread(),/Pi fixture reply: images-only[\s\S]*Pi fixture reply: next-in-queue/);
  await until(()=>js(`document.querySelector('#thread .user-content .photo-stack .photo-front')?.naturalWidth`),'已发送两张图片堆叠显示');
  assert.equal(await js(`!!document.querySelector('#thread .user-content .photo-stack').closest('.user-content').querySelector('.message')`),false,'纯图消息不会出现 Pi 的缩放说明或空气泡');
  assert.ok(await js(`['.photo-stack','.photo-stack .photo-front'].every(s=>getComputedStyle(document.querySelector(s)).borderTopWidth==='0px')`),'堆叠图没有包边');
  const gallery=await js(`fetch('/api/windows/'+active.bridge+'/images/'+encodeURIComponent(state.session)).then(r=>r.json())`);
  assert.equal(gallery.length,3,'相册跨消息包含三张图片');
  assert.equal(await js(`document.querySelector('#thread .user-content .photo-group').hidden`),true);
  await js(`document.querySelector('#thread .user-content .photo-stack').scrollIntoView({block:'center'})`);
  await shot('pis-lan-photo-stack.png');
  await js(`document.querySelector('#thread .user-content .photo-toggle').click()`);
  assert.equal(await js(`document.querySelector('#thread .user-content .photo-group').hidden`),false);
  await js(`document.querySelector('#thread .user-content .photo-group .photo-thumb').click()`);
  await until(()=>js(`$('photo-counter').textContent==='2 / 3'`),'以被选中的图片打开全会话相册');
  await click('photo-next');
  assert.equal(await js(`$('photo-counter').textContent`),'3 / 3');
  await click('photo-prev');
  assert.equal(await js(`$('photo-counter').textContent`),'2 / 3');
  await drag(270,420,-130,0);
  assert.equal(await js(`$('photo-counter').textContent`),'3 / 3');
  await drag(120,420,140,0);await drag(120,420,140,0);
  assert.equal(await js(`$('photo-counter').textContent`),'1 / 3','跨消息向前滑到 Pi 回复的图片');
  assert.ok(await js(`$('photo-large').src.endsWith(${JSON.stringify(imagePath)})`));
  await shot('pis-lan-photo-viewer.png');
  await call('Input.dispatchKeyEvent',{type:'keyDown',key:'Escape',code:'Escape',windowsVirtualKeyCode:27});
  await until(()=>js(`!$('photo-viewer').open && document.activeElement.matches('#thread .user-content .photo-thumb')`),'Esc 关闭并恢复缩略图焦点');
 }
 await shot(lan?'pis-lan-chat.png':'pis-live-bridge.png');
 await call('Page.reload');
 if(lan) await openLive();
 await until(async ()=>(await thread())?.includes('Pi fixture reply: from-chrome'),'刷新后仍是原会话');
 assert.equal(await js(`Array.from(document.querySelectorAll('article[data-kind=user] p, article.mine .message')).filter(x=>x.textContent.trim()==='from-chrome').length`),1);
 if(lan){
  await send('abort-web-round');
  await until(()=>js(`!!document.querySelector('#thread .reply-turn:last-child .tool-state.running')`),'执行中仍可用停止 API');
  const windowId=await js('active.bridge');
  const snapshot=await js(`fetch('/api/windows/${windowId}').then(r=>r.json())`);
  assert.equal(await post(`/api/windows/${windowId}/abort`,{session:snapshot.session,round:snapshot.round-1}),409,'过时的停止请求不能中断新一轮');
  const widths=()=>js(`[$('prompt').offsetWidth,($('send').hidden?$('stop-round'):$('send')).offsetWidth]`);
  assert.equal(await js(`$('send').hidden&&!$('stop-round').disabled`),true);
  const emptyWidth=await widths();
  assert.equal(emptyWidth[1],48);
  await input('prompt','not sent');
  assert.equal(await js(`!$('send').hidden&&$('stop-round').hidden`),true);
  assert.deepEqual(await widths(),emptyWidth);
  await input('prompt','');
  assert.equal(await js(`$('send').hidden`),true);
  await attachPhotos(1);
  assert.equal(await js(`!$('send').hidden&&$('stop-round').hidden&&!$('send').disabled`),true);
  assert.deepEqual(await widths(),emptyWidth);
  await js(`document.querySelector('#photo-draft .photo-remove').click()`);
  assert.equal(await js(`$('send').hidden`),true);
  await send('queued-after-stop');
  await until(()=>js(`!$('queue-status').hidden&&!$('stop-round').disabled`),'停止前已排队');
  await click('stop-round');
  await until(async()=>((await thread())||'').includes('已停止回复'),'停止后保留对话与工具');
  assert.ok((await listing()).live.some(r=>r.id===original.id),'停止不会关窗口');
  await until(async()=>(await thread())?.includes('Pi fixture reply: queued-after-stop'),'停止不会清空后续队列');
  const pickPath=`/api/windows/${windowId}/choice`;
  for(const count of [2,3,5]){
   await send(`choice-${count}`);
   await until(()=>js(`document.querySelectorAll('.choice-option').length===${count}`),'等待选择选项');
   for(const width of [390,320]){
    await call('Emulation.setDeviceMetricsOverride',{width,height:640,deviceScaleFactor:1,mobile:true});
    assert.equal(await js(`(()=>{const buttons=[...document.querySelectorAll('.choice-option')],box=buttons[0].closest('.round-choice');const rects=buttons.map(b=>b.getBoundingClientRect());return !box.closest('.activity-scroll')&&rects.every((r,i)=>r.width===rects[0].width&&(!i||r.top>=rects[i-1].bottom))&&rects[0].height>44&&$('composer').getBoundingClientRect().bottom===innerHeight;})()`),true);
   }
   const waiting=await js(`fetch('/api/windows/${windowId}').then(r=>r.json())`);
   const pick={session:waiting.session,round:waiting.round,choiceId:waiting.choice.id,optionId:'opt-1'};
   assert.equal(await post(pickPath,{...pick,session:'stale'}),409);
   assert.equal(await post(pickPath,{...pick,round:pick.round+1}),409);
   assert.equal(await post(pickPath,{...pick,optionId:'unknown'}),409);
   assert.equal(await post(pickPath,{...pick,command:'no'}),422);
   assert.equal(await post(pickPath,{...pick,optionId:'x'.repeat(3000)}),413);
   if(count===3){
    await js(`window.baseFetch=window.fetch;window.pickAttempts=0;window.fetch=(url,...args)=>url.endsWith('/choice')?(window.pickAttempts++,Promise.reject(new TypeError('test disconnect'))):baseFetch(url,...args);document.querySelector('[data-option="opt-1"]').click();`);
    await until(()=>js(`window.pickAttempts===1&&document.querySelector('[data-option="opt-1"]').getAttribute('aria-disabled')==='false'&&!$('send-error').hidden`),'断线后只刷新，确认请求仍在等待才允许手动重试');
    await js(`window.fetch=window.baseFetch`);
   }
   if(count===5){
    await click('stop-round');
    await until(()=>js(`document.querySelector('.choice-result')?.textContent==='选择已取消'`),'停止取消当前审批');
   }else{
    await js(`document.querySelector('[data-option="opt-1"]').focus()`);
    await call('Input.dispatchKeyEvent',{type:'keyDown',key:' ',code:'Space',windowsVirtualKeyCode:32,text:' '});
    await call('Input.dispatchKeyEvent',{type:'keyUp',key:' ',code:'Space',windowsVirtualKeyCode:32});
    const receiptSelector=`[data-choice="${pick.choiceId}"] .choice-result`;
    await until(()=>js(`document.querySelector(${JSON.stringify(receiptSelector)})?.textContent==='已选择：选项 2'`),'网页原位回执').catch(async error=>{
     throw new Error(`${error.message}：${await js(`JSON.stringify({focus:document.activeElement.outerHTML.slice(0,200),request:choiceRequest,choice:state.choice?.id,receipt:state.choiceReceipt,error:$('send-error').textContent})`)}`);
    });
    assert.equal(await js(`document.activeElement.matches('.choice-result')`),true,'键盘选择后聚焦回执');
    assert.equal(await post(pickPath,pick),409,'重复提交不生效');
    await until(()=>js(`state.status==='idle'`),'审批后原轮结束');
   }
  }
  await call('Emulation.setDeviceMetricsOverride',{width:390,height:844,deviceScaleFactor:1,mobile:true});
  await send('terminal-only');
  await until(()=>js(`state.status==='waiting_terminal'&&!document.querySelector('.choice-option')`),'普通提示只能在终端操作');
  await click('stop-round');
  await until(()=>js(`state.stopping===true&&document.querySelector('.round-wait')?.textContent.includes('等待终端操作')`),'尚未结束时保留真实等待状态');
  await click('chat-menu'); await click('menu-close'); await sheet('关闭窗口？'); await click('cancel');
  await back();
  await gesture(row(archive.id)); await sheet(archive.title);
  assert.ok(await js(`document.getElementById('menu-close').hidden&&!document.getElementById('menu-delete').hidden`));
  await click('menu-cancel');
  await rowClick(archive.id);
  await until(async()=>(await thread())?.includes('history-only'),'打开历史会话');
  await gesture('#title-edit'); await sheet('重命名会话');
  const longTitle='续聊原会话：在手机上查看经过单行截断的长标题，点击查看后半部分';
  await input('session-name',longTitle); await click('save-session');
  await until(()=>js(`document.getElementById('title-edit').textContent===${JSON.stringify(longTitle)}&&!document.getElementById('session-sheet').open`),'历史改名成功且保留长标题');
  await gesture('#title-edit','tap');
  assert.equal(await js(`document.getElementById('title-edit').matches('.moving,.full')`),true,'详情页轻点展开超长标题');
  await send('resume-once');
  await until(async()=>(await thread())?.includes('Pi fixture reply: resume-once'),'历史恢复后同一会话收到回复');
  const resumed=(await listing()).live.find(r=>r.title===longTitle);
  assert.ok(resumed&&resumed.id!==original.id);
  assert.equal(await post(`/api/history/${archive.id}`,{action:'delete'}),409,'历史 ID 不可删除已恢复的会话');
  await call('Page.reload');
  await until(()=>js(`!!document.querySelector(${JSON.stringify(row(resumed.id))})`),'刷新后列表显示已恢复会话');
  const shortTitle=`${row(resumed.id)} .title-clip`;
  assert.equal(await js(`document.querySelector(${JSON.stringify(shortTitle)}).textContent`),'续聊原会话：在手…');
  assert.equal(await js(`!!document.querySelector('[data-title-preview]')`),false);
  await gesture(row(resumed.id)); await sheet(longTitle);
  assert.equal(await js(`!document.getElementById('home').hidden`),true,'松手后仍在列表，长按不进入会话');
  assert.equal(await js(`document.getElementById('sheet-copy').textContent`),resumed.directory);
  assert.equal(await js(`document.getElementById('menu-rename').disabled`),false);
  await shot('pis-lan-title-preview.png');
  await click('menu-cancel');
  await gesture(row(resumed.id),'tap');
  await until(async()=>(await thread())?.includes('Pi fixture reply: resume-once'),'刷新后仍可看到续聊回复');
  assert.equal(await js(`Array.from(document.querySelectorAll('article.mine .message')).filter(x=>x.textContent.trim()==='resume-once').length`),1);
  await back();
  await click('new-session'); await sheet('新建会话');
  assert.deepEqual(await js(`[$('folder').tagName,$('save-session').disabled,document.activeElement.id,getComputedStyle($('sheet-title')).outlineStyle]`),['INPUT',true,'sheet-title','none']);
  await shot('pis-lan-new-session.png');
  await call('Emulation.setDeviceMetricsOverride',{width:320,height:280,deviceScaleFactor:1,mobile:true});
  await until(()=>js(`{const d=$('session-sheet'),r=d.getBoundingClientRect();r.top>=0&&r.bottom<=visualViewport.height+1&&d.scrollHeight>d.clientHeight}`),'视口变矮时创建弹窗可滚动');
  await call('Emulation.setDeviceMetricsOverride',{width:390,height:844,deviceScaleFactor:1,mobile:true});
  const common=(await listing()).directories[0].path, typed=process.env.PIS_TEST_TYPED_DIRECTORY;
  assert.ok(typed&&!(await listing()).directories.some(dir=>dir.path===typed),'手填目录之前不在列表内');
  await input('folder',common);
  await js(`document.querySelector('.folder-option').click()`);
  assert.equal(await js(`$('folder').value`),common,'点击常用目录填入输入框');
  await input('folder',`${typed}/missing`);await click('save-session');
  await until(()=>js(`!$('folder-error').hidden&&$('folder').getAttribute('aria-invalid')==='true'`),'目录无效时弹窗内提示');
  await input('folder',typed);await click('save-session');
  await until(()=>js(`!$('prompt').disabled&&state?.directory===${JSON.stringify(typed)}`),'新窗口接入手填的原样目录');
  await gesture('#title-edit'); await sheet('重命名会话');
  await input('session-name','待归档窗口'); await click('save-session');
  await until(()=>js(`document.getElementById('title-edit').textContent==='待归档窗口'&&!document.getElementById('session-sheet').open`),'运行中改名成功');
  const created=(await listing()).live.find(r=>r.title==='待归档窗口');
  assert.ok(created);
  await attachPhotos(1);
  await send('keep-this-reply');
  await until(async()=>(await thread())?.includes('Pi fixture reply: keep-this-reply'),'新会话已保存一轮');
  await until(()=>js(`document.getElementById('status').textContent==='已同步'`),'首轮结束');
  const replyPhoto='#thread .reply-turn .tool-image img';
  await js(`document.querySelector('${replyPhoto}')?.scrollIntoView({block:'center'})`);
  await until(()=>js(`{const img=document.querySelector('${replyPhoto}');img?.naturalWidth>0&&img.getAttribute('src').startsWith('/api/windows/');}`),'Agent 通过 attach_image 发送的图片在运行会话可见');
  await send('interrupt-this-round');
  await until(async()=>(await thread())?.includes('interrupt-this-round'),'待中断消息已保存');
  assert.equal(await post(`/api/live/${created.id}`,{action:'close',interrupt:false}),409);
  await back();
  await gesture(row(created.id)); await sheet(created.title);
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
  assert.ok(await js(`!!document.querySelector('#thread .markdown table')`),'历史回复也渲染 Markdown');
  await js(`document.querySelector('#thread .tool-image').scrollIntoView({block:'center'})`);
  await until(()=>js(`{const imgs=[...document.querySelectorAll('#thread .tool-image img')];imgs.length===2&&imgs.every(img=>img.naturalWidth>0&&img.getAttribute('src').startsWith('/api/history/'));}`),'归档会话也能打开上传及工具返回的图片');
  assert.equal(await js(`fetch('/api/history/'+active.id+'/images').then(r=>r.json()).then(ids=>ids.length)`),2);
  assert.ok(await js(`document.querySelector('${replyPhoto}')?.naturalWidth>0`),'Agent 附件在历史会话可见');
  await back();
  await gesture(row(archived.id),true);
  assert.ok(await revealed(archived.id));
  await swipeClick(archived.id);await sheet('删除会话？');
  await shot('pis-lan-delete.png');
  await click('cancel');
  assert.ok((await listing()).history.some(r=>r.id===archived.id),'取消确认不删除');
  await swipeClick(archived.id);await sheet('删除会话？');await click('save-session');
  await until(async()=>!(await listing()).history.some(r=>r.id===archived.id),'确认后移到废纸篓');
  await call('Network.enable');
  await call('Network.setBlockedURLs',{urls:[`${address.origin}/api/workbench`]});
  await until(async()=>(await badge())[1]==='已断开','断线显示红点');
  assert.deepEqual(await badge(),[false,'已断开','rgb(151, 59, 48)']);
  assert.match(await js(`document.getElementById('home-meta').textContent`),/重试/);
  await call('Network.setBlockedURLs',{urls:[]});
  await until(async()=>(await badge())[1]==='已连接','恢复连接显示绿点');
 }
 console.log('Chrome 消息往返、刷新不重发、来源校验及会话管理：通过');
} finally {
 ws?.close(); child.kill(); await exited; await rm(dir,{recursive:true,force:true,maxRetries:2});
}
