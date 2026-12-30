import assert from 'node:assert/strict';
import {once} from 'node:events';
import {createServer} from 'node:net';
import {createInterface} from 'node:readline';
import {setTimeout as sleep} from 'node:timers/promises';
import {mkdtemp, rm, truncate, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import test from 'node:test';
import bridge from '../extensions/web-bridge.ts';

test('attach_image 保存图片附件而不把图片放进模型工具结果', async (t) => {
 const cwd = await mkdtemp(join(tmpdir(),'pis-attach-'));
 t.after(() => rm(cwd,{recursive:true,force:true}));
 const handlers = new Map(), saved = [];
 let tool;
 const previous = process.env.PIS_WEB_SOCKET;
 process.env.PIS_WEB_SOCKET = join(cwd,'no-server.sock');
 try {
  bridge({on:(name,handler)=>handlers.set(name,handler),registerTool:value=>{tool=value;},
   appendEntry:(type,data)=>saved.push({type,data})});
 } finally {
  if(previous===undefined)delete process.env.PIS_WEB_SOCKET;
  else process.env.PIS_WEB_SOCKET=previous;
 }
 t.after(()=>handlers.get('session_shutdown')());
 const ctx = {cwd,sessionManager:{getSessionId:()=> 'session',getBranch:()=>[]}};
 handlers.get('session_start')({},ctx);
 const image = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jPioAAAAASUVORK5CYII=','base64');
 await writeFile(join(cwd,'截图.png'),image);
 await writeFile(join(cwd,'not-image.png'),'not an image');
 await writeFile(join(cwd,'large.png'),image);
 await truncate(join(cwd,'large.png'),2*1024*1024+1);
 const attach = (path,signal) => tool.execute('call',{path},signal,undefined,ctx);
 await assert.rejects(attach('not-image.png'),/只支持/);
 await assert.rejects(attach('large.png'),/2 MiB/);
 await assert.rejects(attach('截图.png',AbortSignal.abort()),{name:'AbortError'});
 assert.deepEqual(saved,[]);
 assert.deepEqual(await attach('截图.png'),{content:[{type:'text',text:'已附上图片：截图.png'}],details:{}});
 assert.deepEqual(saved,[{type:'pis.image',data:{role:'pisImage',toolCallId:'call',
  content:[{type:'image',mimeType:'image/png',data:image.toString('base64')}]}}]);
});

test('网页桥接休眠时不读取消息，由 socket 创建事件唤醒', async (t) => {
 const cwd = await mkdtemp(join(tmpdir(),'pis-sleep-'));
 const path = join(cwd,'bridge.sock'), handlers = new Map();
 const previous = process.env.PIS_WEB_SOCKET;
 process.env.PIS_WEB_SOCKET = path;
 try { bridge({on:(name,handler)=>handlers.set(name,handler),registerTool:()=>{},getSessionName:()=>undefined}); }
 finally {
  if(previous===undefined)delete process.env.PIS_WEB_SOCKET;
  else process.env.PIS_WEB_SOCKET=previous;
 }
 const server = createServer();
 let peer;
 t.after(async()=>{
  handlers.get('session_shutdown')();peer?.destroy();server.close();
  await rm(cwd,{recursive:true,force:true});
 });
 const branch=[{type:'message',message:{role:'user',content:'网页启动前的消息'}}];
 let branchReads=0;
 const ctx={cwd,isIdle:()=>true,sessionManager:{getSessionId:()=> 'session',getSessionFile:()=>undefined,
  getBranch:()=>{branchReads++;return branch;}}};
 handlers.get('session_start')({},ctx);
 handlers.get('message_end')({message:{get role(){assert.fail('休眠时不应处理消息');}}},ctx);
 assert.equal(branchReads,0);
 // Let the bridge's one-time startup probe finish before creating the server socket.
 await sleep(250);
 const signal=AbortSignal.timeout(2000);
 const connection=once(server,'connection',{signal});
 server.listen(path);
 [peer]=await connection;
 const lines=createInterface({input:peer});
 const [line]=await once(lines,'line',{signal});
 assert.equal(JSON.parse(line).snapshot.items[0].text,'网页启动前的消息');
 assert.equal(branchReads,1);
});
