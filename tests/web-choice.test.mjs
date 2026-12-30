import assert from 'node:assert/strict';
import {EventEmitter,once} from 'node:events';
import {createServer} from 'node:net';
import {createInterface} from 'node:readline';
import {mkdtemp,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {setTimeout as sleep} from 'node:timers/promises';
import test from 'node:test';
import bridge from '../extensions/web-bridge.ts';
import {askChoice,choiceChannel} from './web-choice-fixture.mjs';

const fields={title:'安全测试',detail:'printf %s fixture',options:[{id:'no',label:'拒绝'},{id:'yes',label:'允许'}]};
function bus(){
 const emitter=new EventEmitter();
 return {emit:(...args)=>emitter.emit(...args),on:(name,fn)=>{emitter.on(name,fn);return ()=>emitter.off(name,fn);}};
}
function dialog(){
 let answer, signal;
 return {prompt:next=>{signal=next;return new Promise(resolve=>{
  answer=resolve;signal.addEventListener('abort',()=>resolve(undefined),{once:true});
 });},answer:id=>answer(id),closed:()=>signal.aborted};
}

test('没有桥接也能从终端结算；超时不是允许',async()=>{
 const terminal=dialog(), result=askChoice(undefined,terminal.prompt,fields);
 terminal.answer('yes');assert.deepEqual(await result,{status:'selected',optionId:'yes'});
 const expiry=askChoice(undefined,dialog().prompt,fields,10);
 await sleep(20);assert.equal((await expiry).status,'expired');
});

test('Unix 桥接绑定请求、会话、轮次；保留等待状态并只结算一次',async t=>{
 const cwd=await mkdtemp(join(tmpdir(),'pis-choice-')), path=join(cwd,'pi.sock');
 const events=bus(), handlers=new Map();
 let peer, server, frames=[], session='one', aborted=0, request=0;
 t.after(async()=>{
  handlers.get('session_shutdown')?.();peer?.destroy();server?.close();await rm(cwd,{recursive:true,force:true});
 });
 async function listen(){
  frames=[];server=createServer();const connection=once(server,'connection',{signal:AbortSignal.timeout(3000)});
  await once(server.listen(path),'listening');
  return async()=>{[peer]=await connection;createInterface({input:peer}).on('line',line=>frames.push(JSON.parse(line)));};
 }
 const connect=await listen();
 const previous=process.env.PIS_WEB_SOCKET;process.env.PIS_WEB_SOCKET=path;
 try{bridge({events,on:(name,fn)=>handlers.set(name,fn),registerTool(){},getSessionName(){},sendUserMessage(){}});}
 finally{if(previous===undefined)delete process.env.PIS_WEB_SOCKET;else process.env.PIS_WEB_SOCKET=previous;}
 const ctx={cwd,isIdle:()=>false,abort:()=>aborted++,sessionManager:{getSessionId:()=>session,getSessionFile:()=>undefined,getBranch:()=>[]}};
 const emit=(name,event={})=>handlers.get(name)(event,ctx);
 async function find(check){
  for(let i=0;i<250;i++){const frame=frames.findLast(check);if(frame)return frame;await sleep(8);}
  assert.fail('未等到桥接消息');
 }
 const snapshot=async check=>(await find(frame=>frame.type==='state'&&check(frame.snapshot))).snapshot;
 async function command(body){
  const id=++request;peer.write(JSON.stringify({session,request:id,...body})+'\n');
  return find(frame=>frame.type==='ack'&&frame.request===id);
 }
 function ask(data=fields){const terminal=dialog();return [terminal,askChoice(events,terminal.prompt,data)];}
 const select=(choice,overrides={})=>command({type:'choice',round:choice.round,choiceId:choice.id,optionId:'yes',...overrides});
 emit('session_start');emit('agent_start');await connect();
 emit('ui_prompt_start');assert.equal((await snapshot(s=>s.status==='waiting_terminal')).choice,undefined);emit('ui_prompt_end');
 const [fallback,fallbackResult]=ask({...fields,detail:'x'.repeat(8193)});
 fallback.answer('no');assert.equal((await fallbackResult).optionId,'no');
 const [terminal,terminalResult]=ask();
 const first=(await snapshot(s=>s.choice)).choice;
 terminal.answer('no');assert.equal((await terminalResult).optionId,'no');
 assert.ok((await select(first)).error,'终端先答后拒绝旧请求');
 const [web,webResult]=ask();
 const second=(await snapshot(s=>s.choice&&s.choice.id!==first.id)).choice;
 for(const input of [{session:'old'},{round:second.round+1},{choiceId:first.id},{optionId:'unknown'}])assert.ok((await select(second,input)).error);
 assert.equal((await select(second)).error,undefined);
 assert.equal(web.closed(),true);assert.deepEqual(await webResult,{status:'selected',optionId:'yes'});
 assert.ok((await select(second)).error,'不能重复确认');
 const [,reconnectedResult]=ask();
 const third=(await snapshot(s=>s.choice&&s.choice.id!==first.id&&s.choice.id!==second.id)).choice;
 const disconnected=once(server,'close');server.close();peer.destroy();await disconnected;
 await (await listen())();
 assert.equal((await snapshot(s=>s.choice)).choice.id,third.id);
 assert.equal((await command({type:'abort',round:third.round})).error,undefined);
 assert.equal((await reconnectedResult).status,'cancelled');assert.equal(aborted,1);
 emit('agent_settled');emit('agent_start');
 const [switched,switchedResult]=ask();
 const fourth=(await snapshot(s=>s.choice?.round>third.round)).choice;
 session='two';emit('session_tree');
 assert.equal(switched.closed(),true);assert.equal((await switchedResult).status,'cancelled');
 assert.ok((await select(fourth,{session:'one'})).error);
 assert.equal((await snapshot(s=>s.session==='two'&&!s.choice)).choiceReceipt,undefined);

 await t.test('只有网页提交的正常轮次发送一次完成事件',async()=>{
  const notify='a'.repeat(48);
  const settle=(outcome,aborted=false)=>{
   emit('agent_before_settle',{outcome});emit('agent_settled',{aborted});
  };
  for(const [fromWeb,outcome,aborted] of [[false,'completed',false],[true,'error',false],[true,'completed',true],[true,'completed',false],[false,'completed',false]]){
   emit('agent_start');
   if(fromWeb)assert.equal((await command({type:'prompt',text:'from web',notify})).error,undefined);
   settle(outcome,aborted);
  }
  // An ack after the events is a barrier for every earlier message on this socket.
  await command({type:'unsupported'});
  const sent=frames.filter(frame=>frame.type==='completed');
  assert.equal(sent.length,1);
  assert.deepEqual(sent[0],{type:'completed',session:'two',round:fourth.round+4,notify});
 });
});
