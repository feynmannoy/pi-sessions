#!/usr/bin/env node
import {appendFileSync,readFileSync,writeFileSync} from 'node:fs';
import {randomUUID} from 'node:crypto';
import {join} from 'node:path';
import {execFileSync} from 'node:child_process';
import {createInterface} from 'node:readline';
import {pathToFileURL} from 'node:url';
import {setTimeout as sleep} from 'node:timers/promises';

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
const handlers = new Map();
let working = false;
const ctx = {cwd:process.cwd(), sessionManager:{getSessionId:()=>header.id??path,getSessionFile:()=>path,getBranch:()=>branch},isIdle:()=>!working};
const emit = (type,event = {}) => handlers.get(type)?.(event,ctx);
const commit = message => {
 append({type:'message',message}); emit('message_end',{message});
};
async function prompt(text) {
 if (working) return;
 working = true; emit('agent_start');
 console.log(`User: ${text}`); commit({role:'user',content:text});
 const tools=['fixture-tool-a','fixture-tool-b'].map(name=>({type:'toolCall',id:randomUUID(),name,arguments:{label:name}}));
 commit({role:'assistant',content:[{type:'thinking',thinking:'PRIVATE-FIXTURE-THINKING'},...tools]});
 for (const {id,name,arguments:args} of tools) emit('tool_execution_start',{toolCallId:id,toolName:name,args});
 await sleep(100);
 for (const {id,name} of tools) emit('tool_execution_update',{toolCallId:id,toolName:name,partialResult:{content:[{type:'text',text:`Progress ${name}`}]}});
 await sleep(text==='interrupt-this-round'?5000:450);
 for (const {id,name} of tools.toReversed()){
  const result={content:[{type:'text',text:`Result ${name}`}]}, isError=name.endsWith('-b');
  emit('tool_execution_end',{toolCallId:id,toolName:name,result,isError});
  commit({role:'toolResult',toolCallId:id,toolName:name,...result,isError});
  if(isError)await sleep(550);
 }
 const message = {role:'assistant',content:[{type:'text',text:`Pi fixture reply: ${text}`}]};
 emit('message_update',{message,assistantMessageEvent:{type:'text_delta'}});
 await sleep(450);
 commit(message); console.log(message.content[0].text);
 working = false; emit('agent_settled');
}
if (bridge) {
 const {default:attach} = await import(pathToFileURL(bridge));
 attach({on:(name,handler)=>handlers.set(name,handler),getSessionName:()=>title??(supplied?'Bridge fixture':undefined),
  setSessionName:name=>{title=name;append({type:'session_info',name});emit('session_info_changed');},sendUserMessage:text=>void prompt(text)});
}
execFileSync('tmux',['set-option','-w','-t',process.env.TMUX_PANE,'@pis-file',path]);
emit('session_start'); console.log('PI web fixture ready');
const terminal = createInterface({input:process.stdin, output:process.stdout, terminal:true});
terminal.on('line',text=>void prompt(text));
terminal.on('close',()=>{ emit('session_shutdown'); });
