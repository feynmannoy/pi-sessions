#!/usr/bin/env node
import {appendFileSync,readFileSync,writeFileSync} from 'node:fs';
import {randomUUID} from 'node:crypto';
import {join} from 'node:path';
import {execFileSync} from 'node:child_process';
import {createInterface} from 'node:readline';
import {pathToFileURL} from 'node:url';
import {setTimeout as sleep} from 'node:timers/promises';
import {EventEmitter} from 'node:events';
import {askChoice} from './web-choice-fixture.mjs';

const args = process.argv.slice(2);
if (args.includes('--list-models')) process.exit(0);
const supplied = args.includes('--session') && args[args.indexOf('--session')+1];
const path = supplied || join(args[args.indexOf('--session-dir')+1],`new-${randomUUID()}.jsonl`);
if (!supplied) writeFileSync(path,JSON.stringify({type:'session',cwd:process.cwd(),id:randomUUID()})+'\n');
const [header,...branch] = readFileSync(path,'utf8').trim().split('\n').map(JSON.parse);
let title = branch.findLast(entry=>entry.type==='session_info')?.name;
const append = entry => {
 entry.id=randomUUID(); entry.parentId=branch.at(-1)?.id??null;
 branch.push(entry); appendFileSync(path,JSON.stringify(entry)+'\n');
};
if (args.includes('--mode')) {
 const input = createInterface({input:process.stdin});
 for await (const line of input) {
  const request=JSON.parse(line);
  append({type:'session_info',name:request.name});
  console.log(JSON.stringify({id:request.id,type:'response',success:true}));
 }
 process.exit(0);
}
appendFileSync(join(process.env.PIS_TEST_ROOT,'web-launches'),path+'\n');
const bridge = args.find(path => path.endsWith('/web-bridge.ts'));
const handlers = new Map(), registeredTools = new Map(), bus=new EventEmitter();
const events={emit:(...args)=>bus.emit(...args),on:(name,handler)=>{bus.on(name,handler);return ()=>bus.off(name,handler);}};
let terminalAnswer;
function terminalChoice(signal){
 emit('ui_prompt_start');
 return new Promise(resolve=>{
  const end=option=>{terminalAnswer=undefined;signal.removeEventListener('abort',cancel);emit('ui_prompt_end');resolve(option);};
  const cancel=()=>end(undefined);
  terminalAnswer=end; signal.addEventListener('abort',cancel,{once:true});
 });
}
let working = false, controller;
const models = [
 {provider:'fixture',id:'fixture-model-a',name:'Fixture Model A'},
 {provider:'fixture',id:'fixture-model-b',name:'Fixture Model B'},
];
let model = models[0], thinkingLevel = 'medium';
const ctx = {cwd:process.cwd(), sessionManager:{getSessionId:()=>header.id??path,getSessionFile:()=>path,getBranch:()=>branch},
 isIdle:()=>!working, model, thinkingLevel, modelRegistry:{getAvailable:()=>models},
 getContextUsage:()=>({tokens:25700,contextWindow:500000,percent:5.14}), abort:()=>controller?.abort()};
const emit = (type,event = {}) => handlers.get(type)?.(event,ctx);
const commit = message => {
 append({type:'message',message}); emit('message_end',{message});
};
const queued = [];
function settle() {
 working=false;emit('agent_settled');
 if (queued.length) void prompt(queued.shift());
}
async function prompt(content, options) {
 if (working) { if (options?.deliverAs==='followUp') queued.push(content); return; }
 const text = typeof content==='string'?content:content.find(block=>block.type==='text')?.text??'images-only';
 working = true;controller=new AbortController();emit('agent_start');
 const storedContent=Array.isArray(content)?content.flatMap(block=>block.type==='image'?[block,{type:'text',text:'[Image: original 1206x2622, displayed at 920x2000. Multiply coordinates by 1.31 to map to original image.]'}]:[block]):content;
 console.log(`User: ${text}`); commit({role:'user',content:storedContent});
 if(text==='queued-after-stop'){
  commit({role:'assistant',content:`Pi fixture reply: ${text}`});
  settle();return;
 }
 const thinking={role:'assistant',content:[{type:'thinking',thinking:'PRIVATE-FIXTURE-THINKING'}]};
 emit('message_update',{message:thinking,assistantMessageEvent:{type:'thinking_start'}});
 await sleep(text==='from-chrome'?800:25);
 const progress={type:'text',phase:'commentary',text:'正在检查网页回复的位置。'};
 emit('message_update',{message:{...thinking,content:[...thinking.content,progress]},assistantMessageEvent:{type:'text_delta'}});
 if(text==='from-chrome')await sleep(550);
 const image = process.env.PIS_TEST_IMAGE && ['from-chrome','keep-this-reply'].includes(text);
 const attachImage = image && text==='keep-this-reply';
 const tools=[
  attachImage ? {name:'attach_image',arguments:{path:process.env.PIS_TEST_IMAGE}} :
   {name:'read',arguments:{path:image?'/var/folders/vm/example/T/kitty-dropped-files-23B9-9FA1/验收 截屏.jpg':'/repo/src/web/lan.html'}},
  {name:'bash',arguments:{command:'cargo fmt --check'}},
  ...['fixture-tool-a','fixture-tool-b'].map(name=>({name,arguments:{label:name}})),
 ].map(({name,arguments:args})=>({type:'toolCall',id:randomUUID(),name,arguments:args}));
 commit({...thinking,content:[...thinking.content,progress,...tools],usage:{totalTokens:1600,cacheRead:1000}});
 for (const {id,name,arguments:args} of tools) emit('tool_execution_start',{toolCallId:id,toolName:name,args});
 const match=/^choice-(2|3|5)$/.exec(text);
 if(match){
  const result=await askChoice(events,terminalChoice,{title:'选择测试操作',detail:'printf %s fixture',toolCallId:tools[1].id,
   options:Array.from({length:Number(match[1])},(_,i)=>({id:`opt-${i}`,label:i===0?'很长的选项说明，用来验证窄屏仍然能完整展示，不截断也不会横向滚动。'.repeat(2):`选项 ${i+1}`}))});
  if(result.status!=='selected'){settle();return;}
 }
 if(text==='terminal-only'){
  // Intentionally not tied to abort: the UI must not claim it has already stopped.
  const terminalClose=new AbortController();
  const timeout=setTimeout(()=>terminalClose.abort(),2200);
  await terminalChoice(terminalClose.signal); clearTimeout(timeout);
  settle();return;
 }
 await sleep(100);
 for (const {id,name} of tools) emit('tool_execution_update',{toolCallId:id,toolName:name,partialResult:{content:[{type:'text',text:`Progress ${name}`}]}});
 try{await sleep(['interrupt-this-round','abort-web-round'].includes(text)?5000:650,undefined,{signal:controller.signal});}
 catch(error){if(error.name!=='AbortError')throw error;settle();return;}
 for (const {id,name,arguments:args} of tools.toReversed()){
  const long=text==='from-chrome'&&name.endsWith('-a')?'\n'+Array.from({length:35},(_,i)=>`Output line ${i+1}`).join('\n'):'';
  const isError=name.endsWith('-b');
  const result=name==='attach_image' ? await registeredTools.get(name).execute(id,args,controller.signal,undefined,ctx)
   : {content:[{type:'text',text:`Result ${name}${long}`}]};
  if(name==='attach_image'&&(result.content.length!==1||result.content[0].type!=='text'||Object.keys(result.details).length)){
   throw new Error('attach_image must keep image data out of the tool result');
  }
  if(image&&name==='read')result.content=[{type:'image',mimeType:'image/jpeg',data:readFileSync(process.env.PIS_TEST_IMAGE,'base64')}];
  emit('tool_execution_end',{toolCallId:id,toolName:name,result,isError});
  commit({role:'toolResult',toolCallId:id,toolName:name,...result,isError});
  if(isError)await sleep(550);
 }
 const markdown = image ? '\n\n### 验收摘要\n\n**基础格式已渲染。**下方可查看电脑发来的图片。\n\n| 项目 | 结果 | 说明 |\n| --- | --- | --- |\n| Markdown | 通过 | 支持加粗、列表和表格 |\n| 图片预览 | 通过 | 点开查看原图 |\n\n- 短命令：`cargo fmt`\n- 执行详情：展开工具记录' : text==='from-terminal'&&process.env.PIS_TEST_IMAGE
  ? '\n\n| 第一列内容 | 第二列内容 | 第三列内容 | 第四列内容 | 第五列内容 | 第六列内容 |\n| --- | --- | --- | --- | --- | --- |\n| A | B | C | D | E | F |' : '';
 const message = {role:'assistant',content:[{type:'text',text:`Pi fixture reply: ${text}${markdown}`}],usage:{totalTokens:400,cacheRead:0}};
 if(image&&text==='from-chrome'){
  // Deliberately let the browser's playback window empty before the next burst.
  for(const [length,delay] of [[12,800],[36,1750],[44,800]]){
   const chunk={...message,content:[{type:'text',text:message.content[0].text.slice(0,length)}]};
   emit('message_update',{message:chunk,assistantMessageEvent:{type:'text_delta'}});
   await sleep(delay);
  }
 }else{
  emit('message_update',{message,assistantMessageEvent:{type:'text_delta'}});
  await sleep(image?950:text==='next-in-queue'?800:450);
 }
 commit(message); console.log(message.content[0].text);
 settle();
}
if (bridge) {
 const {default:attach} = await import(pathToFileURL(bridge));
 attach({events,on:(name,handler)=>handlers.set(name,handler),getSessionName:()=>title??(supplied?'Bridge fixture':undefined),
  setSessionName:name=>{title=name;append({type:'session_info',name});emit('session_info_changed');},sendUserMessage:(content,options)=>void prompt(content,options),
  getThinkingLevel:()=>thinkingLevel,
  registerTool:tool=>registeredTools.set(tool.name,tool),appendEntry:(customType,data)=>append({type:'custom',customType,data}),
  setModel:async next=>{if(!next)return false;const previous=model;model=next;ctx.model=next;emit('model_select',{model:next,previousModel:previous,source:'set'});return true;}});
}
execFileSync('tmux',['set-option','-w','-t',process.env.TMUX_PANE,'@pis-file',path]);
emit('session_start'); console.log('PI web fixture ready');
const terminal = createInterface({input:process.stdin, output:process.stdout, terminal:true});
terminal.on('line',text=>terminalAnswer?terminalAnswer(text):void prompt(text));
terminal.on('close',()=>{ emit('session_shutdown'); });
