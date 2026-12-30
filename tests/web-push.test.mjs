import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import test from 'node:test';
import {runInNewContext} from 'node:vm';

const source=await readFile(new URL('../src/web/push-worker.js',import.meta.url),'utf8');

test('Web Push 显示指定标题，不露出正文；点击只打开本站会话',async()=>{
 const handlers=new Map(), shown=[], opened=[];
 runInNewContext(source,{self:{
  addEventListener:(name,fn)=>handlers.set(name,fn),
  registration:{showNotification:async(title,options)=>shown.push({title,...structuredClone(options)})},
  clients:{openWindow:async path=>opened.push(path)},
 }});
 const deliver=(name,event)=>new Promise(resolve=>handlers.get(name)({...event,waitUntil:resolve}));
 const target='/?session=abcdef0123456789';
 await deliver('push',{data:{json:()=>({path:target,body:'不应出现在锁屏上'})}});
 assert.deepEqual(shown[0],{title:'客服小祥已经完成工作',data:{path:target}});
 let closed=false;
 await deliver('notificationclick',{notification:{...shown[0],close(){closed=true;}}});
 assert.ok(closed);
 await deliver('push',{data:{json:()=>{throw Error('invalid payload');}}});
 assert.deepEqual(shown[1],{title:'客服小祥已经完成工作',data:{path:'/'}});
 await deliver('notificationclick',{notification:{data:{path:'//example.com/'},close(){}}});
 assert.deepEqual(opened,[target,'/']);
});
