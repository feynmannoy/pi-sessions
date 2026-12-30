"use strict";
const $ = id => document.getElementById(id);
const node = (tag,text='',className='') => Object.assign(document.createElement(tag),{textContent:text,className});
function icon(id) {
 const ns='http://www.w3.org/2000/svg', svg=document.createElementNS(ns,'svg'), use=document.createElementNS(ns,'use');
 svg.setAttribute('class','icon'); svg.setAttribute('aria-hidden','true'); use.setAttribute('href',`#i-${id}`); svg.append(use); return svg;
}
const spin = () => Object.assign(node('span','','spin'),{ariaHidden:'true'});
const clock = new Intl.DateTimeFormat('zh-CN',{hour:'2-digit',minute:'2-digit',hourCycle:'h23'});
const labels = {idle:'已同步',working:'Pi 正在处理…',thinking:'Pi 正在思考…',replying:'Pi 正在回复…'};
let page='home', paired=false, checked=false, online=false, timer,generation=0, active,state, written='', listKey='', sending=false,pending;
const get = path => fetch(path,{signal:AbortSignal.timeout(6000)});
const post = (path, body, timeout=6000) => fetch(path,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body),signal:AbortSignal.timeout(timeout)});
let directories=[], revealed, interacting=false, sheet, acting=false;
const dialog=$('session-sheet');
function refresh(){clearTimeout(timer);tick(++generation);}
function header() {
 const home=page==='home', chat=page==='chat';
 $('brand').hidden=!home; $('back').hidden=home;
 $('connect').hidden=!home||!checked||paired; $('connected').hidden=!home||!paired||!online;
 const title=home?'pis':page==='pair'?'连接 pis':state?.title||active?.title||'';
 const editable=chat&&(!active?.live||!!active.bridge);
 $('title-text').textContent=title; $('title-text').hidden=editable;
 $('title-edit').textContent=title; $('title-edit').hidden=!editable;
 $('title-edit').setAttribute('aria-label',`${title}，重命名会话`);
 $('subtitle').textContent=home?'手机会话':page==='pair'?'局域网连接':state?.directory||active?.directory||'';
 $('subtitle').classList.toggle('path',chat); $('composer').hidden=!chat;
 $('new-session').hidden=!home||!paired;
 $('new-session').disabled=!online||!directories.length;
}
function updateControls() {
 const ready=online&&!!state&&(!active?.live||!!active.bridge);
 $('prompt').disabled=!ready;
 $('send').disabled=!ready||(state.status&&state.status!=='idle')||sending||!!pending||!$('prompt').value.trim();
}
function show(next) {
 page=next; clearTimeout(timer); generation++;
 for (const id of ['home','pair','chat']) $(id).hidden=id!==page;
 header(); $('title').focus({preventScroll:true});
 if (next!=='pair') tick(generation);
}
function unpaired() {
 paired=false; checked=true; online=true; state=undefined; active=undefined; listKey=''; directories=[];
 if(dialog.open)dialog.close(); $('gesture-hint').hidden=true;
 $('home-meta').textContent='尚未连接电脑'; $('empty').hidden=false; $('groups').hidden=true; header();
 if(page==='chat') show('home');
}
function rows(data) {
 const version=JSON.stringify(data);
 directories=data.directories; header();
 $('empty').hidden=true; $('groups').hidden=false; $('gesture-hint').hidden=!data.live.length&&!data.history.length;
 $('home-meta').textContent=`${data.live.length} 个运行中 · ${data.history.length} 个历史会话`;
 if (version===listKey||interacting||dialog.open) return;
 listKey=version;
 const focus=document.activeElement.dataset.id||document.activeElement.dataset.action;
 const focusedAction=!!document.activeElement.dataset.action;
 $('groups').replaceChildren(...[[true,'运行中',data.live],[false,'历史',data.history]].map(([live,label,items])=>{
  const section=node('section','','group'), title=node('h3',label), list=node('ul','','rows');
  section.append(title);
  if (!items.length) { section.append(node('p',live?'没有运行中的会话':'暂无历史会话','meta')); return section; }
  for (const row of items) {
   const li=node('li','','row-shell'), button=node('button','','row'), mark=node('span','','tile'), copy=node('span'), end=node('span','','row-end');
   button.type='button'; button.dataset.id=row.id; mark.append(icon(live?'terminal':'history'));
   const caption=live&&!row.bridge?'尚未接入':row.updated?clock.format(row.updated):'';
   copy.append(node('strong',row.title),node('span',row.directory,'meta path'));
   if(row.busy){end.append(spin());button.setAttribute('aria-label',`${row.title}，Pi 正在处理`);}
   end.append(node('small',caption),icon('next')); button.append(mark,copy,end); list.append(li);
   bindRow(li,button,{...row,live});
  }
  section.append(list); return section;
 }));
 if(focus) [...$('groups').querySelectorAll(focusedAction?'[data-action]':'[data-id]')].find(row=>(row.dataset.id||row.dataset.action)===focus)?.focus({preventScroll:true});
}
function enter(row){
 active=row; state=undefined; pending=undefined; written=''; $('thread').replaceChildren(); $('prompt').value='';
 $('chat-note').hidden=true; $('send-error').hidden=true; $('status').textContent='正在读取会话…'; updateControls(); show('chat');
}
function reveal(id){
 revealed=id;
 for(const row of $('groups').querySelectorAll('.row-shell'))row.dataset.revealed=String(row.firstElementChild.dataset.id===id);
}
function bindGesture(button, longPress, row, action){
 let press, held=false;
 const clear=()=>{clearTimeout(press?.timer);press=undefined;interacting=false;row?.classList.remove('dragging');row?.style.removeProperty('--offset');};
 const open=()=>{held=true;clear();longPress();};
 button.onpointerdown=e=>{
  if(!e.isPrimary||e.button!==0)return;
  held=false;interacting=true;
  press={id:e.pointerId,x:e.clientX,y:e.clientY,offset:revealed===button.dataset.id&&action?-action.offsetWidth:0,timer:setTimeout(open,500)};
 };
 button.onpointermove=e=>{
  if(press?.id!==e.pointerId)return;
  const dx=e.clientX-press.x, dy=e.clientY-press.y;
  if(!press.drag && Math.hypot(dx,dy)<8)return;
  clearTimeout(press.timer);
  if(!row||(!press.drag&&Math.abs(dy)>Math.abs(dx))){clear();return;}
  if(!press.drag){press.drag=true;button.setPointerCapture(e.pointerId);}
  row.classList.add('dragging');row.style.setProperty('--offset',`${Math.max(-action.offsetWidth,Math.min(0,press.offset+dx))}px`);
 };
 button.onpointerup=e=>{
  if(press?.id!==e.pointerId)return;
  if(press.drag){held=true;reveal(press.offset+e.clientX-press.x < -action.offsetWidth/2 ? button.dataset.id : undefined);}
  clear();
 };
 button.onpointercancel=clear;
 button.onpointerleave=()=>{if(press&&!press.drag)clear();};
 button.oncontextmenu=e=>{e.preventDefault();if(e.button===2)open();};
 button.onkeydown=e=>{
  if(e.key==='ContextMenu'||(e.key==='F10'&&e.shiftKey)){e.preventDefault();open();}
  if(action&&e.key==='ArrowLeft'){e.preventDefault();action.focus();}
 };
 return e=>held&&e.detail!==0;
}
function bindRow(li,button,row){
 const action=node('button','',`swipe-action${row.live?'':' danger'}`), label=row.live?'关闭窗口':'删除会话';
 action.type='button'; action.dataset.action=row.id; action.setAttribute('aria-label',`${label}：${row.title}`);
 action.append(icon(row.live?'down':'trash'),node('span',row.live?'关闭':'删除'));
 li.dataset.revealed=String(revealed===row.id);li.append(button,action);
 action.onfocus=()=>reveal(row.id);action.onclick=()=>chooseRemoval(row);
 li.onkeydown=e=>{if(e.key==='Escape'&&revealed===row.id){reveal();button.focus();}};
 const suppressed=bindGesture(button,()=>{reveal();openSheet('menu',row);},li,action);
 button.onclick=e=>{if(suppressed(e))return;if(revealed){reveal();return;}enter(row);};
}
function message(item,index,expanded) {
 if(item.kind==='tool'){
  const details=node('details','','event tool'), tool=item.tool, key=tool?.id??String(index);
  details.dataset.key=key; details.open=expanded.has(key);
  const summary=node('summary'); summary.append(node('span',tool?.name||'工具记录'));
  const status={queued:'等待执行',running:'运行中',done:'完成',failed:'失败',unfinished:'未完成'}[tool?.state];
  if(status)summary.append(node('span',status,`tool-state ${tool.state}`));
  details.append(summary);
  for(const [label,text] of [['参数',tool?.args],['进度',tool?.progress],['结果',item.text]]){
   if(text)details.append(node('h4',label),node('pre',text));
  }
  return details;
 }
 const mine=item.kind==='user', article=node('article','',mine?'event mine':'event'), body=node('div','','message');
 article.append(node('strong',mine?'你':'Pi','byline'),body);
 if(mine){body.textContent=item.text;return article;}
 for(const [i,part] of item.text.split(/^```[^\n]*\n?|^```\s*$/gm).entries()){
  if(part)body.append(node(i%2?'pre':'p',part.trim()));
 }
 return article;
}
function transcript(next) {
 if(state?.session && next.session && state.session!==next.session) { $('prompt').value=''; pending=undefined; }
 if(pending && (next.status!=='idle'||JSON.stringify(next.items)!==pending.items||Date.now()>pending.until)) pending=undefined;
 state=next; header(); updateControls();
 const status=next.status||'idle', text=status.startsWith('tool:')?`正在调用工具 · ${status.slice(5)}`:labels[status]||'Pi 正在处理…';
 $('status').replaceChildren(...(status==='idle'?[text]:[spin(),text]));
 const key=JSON.stringify([next.items,next.partial]); if(key===written)return; written=key;
 const scroll=$('chat'), stick=scroll.scrollHeight-scroll.scrollTop-scroll.clientHeight<60;
 const thread=$('thread'), expanded = new Set([...thread.querySelectorAll('details[open]')].map(el=>el.dataset.key));
 const focus=thread.contains(document.activeElement)?document.activeElement.closest('details')?.dataset.key:undefined;
 const items=[...next.items,...(next.partial?[{kind:'assistant',text:next.partial}]:[])];
 thread.replaceChildren(...items.map((item,i)=>message(item,i,expanded)));
 if(!items.length)thread.append(node('p','还没有消息。','meta'));
 if(focus) [...thread.querySelectorAll('details')].find(el=>el.dataset.key===focus)?.querySelector('summary').focus({preventScroll:true});
 if(stick)scroll.scrollTop=scroll.scrollHeight;
}
function note(text){ $('chat-note').textContent=text; $('chat-note').hidden=!text; }
async function tick(seq) {
 try {
  const path=page==='home'||(active?.live&&!active.bridge)?'/api/workbench':active.live?`/api/windows/${active.bridge}`:`/api/history/${active.id}`;
  const res=await get(path); if(seq!==generation)return;
  if(res.status===401){ unpaired(); return; }
  if(page==='chat'&&active.live&&res.status===404){active.bridge=undefined;state=undefined;header();updateControls();note('窗口暂未接入 · 正在重新连接');return;}
  if(!res.ok)throw Error('request failed');
  const data=await res.json(); if(seq!==generation)return;
  paired=checked=online=true;
  if(page==='home'){ header(); rows(data); }
  else if(data.live){
   const row=data.live.find(row=>row.id===active.id);
   if(row)Object.assign(active,row);
   header();
   note(active.bridge?'':row?'正在等待 Pi 接入。旧版 pis 启动的窗口需用新版重新打开。':'此窗口已关闭，请返回工作台。');
  } else {note(active.live?'':'发送消息会打开这个会话，并继续原来的对话。');transcript(data);}
 } catch {
  if(seq!==generation)return;
  online=false; header(); updateControls();
  if(page==='home')$('home-meta').textContent='无法连接电脑，正在重试…';
  else note('连接已断开，正在重试；不会重新发送消息。');
 } finally {
  if(seq===generation&&page!=='pair'&&(page!=='chat'||active?.live||!online))timer=setTimeout(()=>tick(seq),page==='home'?2200:400);
 }
}
$('connect').onclick=()=>{ $('code').value=''; $('pair-error').hidden=true; show('pair'); };
$('back').onclick=()=>show('home');
$('pair-form').onsubmit=async event=>{
 event.preventDefault(); const seq=generation,button=$('pair-submit');
 button.disabled=true; button.replaceChildren(spin(),'正在配对…'); $('pair-error').hidden=true;
 try{
  const res=await fetch('/api/pair',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({code:$('code').value}),signal:AbortSignal.timeout(6000)});
  if(!res.ok)throw Error(await res.text());
  paired=checked=true; if(seq===generation)show('home');
 }catch(error){
  if(seq!==generation)return;
  $('pair-error').textContent=error instanceof TypeError||error.name==='TimeoutError'?'暂时无法连接电脑，请稍后重试。':error.message; $('pair-error').hidden=false;
 }finally{button.disabled=false;button.textContent='确认配对';}
};
function openSheet(mode, row){
 if(!online||!paired||sending||acting)return;
 sheet={mode,row};
 const create=mode==='create', rename=mode==='rename', menu=mode==='menu';
 $('sheet-title').textContent={create:'新建会话',rename:'重命名会话',menu:'会话操作',close:'关闭窗口？',delete:'删除会话？'}[mode];
 $('sheet-copy').textContent=create?'选择电脑提供的工作目录。':rename?'工作目录和消息不会改变。':menu?row.title:mode==='close'?'Pi 正在处理消息。关闭窗口会中断本轮，已保存的消息保留在历史中。':`「${row.title}」将移到电脑的废纸篓。`;
 $('session-menu').hidden=!menu; $('session-form').hidden=menu;
 $('menu-close').hidden=!menu||!row.live; $('menu-delete').hidden=!menu||row.live;
 $('menu-rename').disabled=menu&&row.live&&!row.bridge;
 $('folder-field').hidden=!create; $('folder').disabled=!create;
 if(create)$('folder').replaceChildren(new Option('请选择目录',''),...directories.map(dir=>new Option(dir.path,dir.id)));
 $('name-field').hidden=!rename; $('session-name').disabled=!rename;
 if(rename)$('session-name').value=row.title;
 $('sheet-error').hidden=true;
 $('save-session').textContent={create:'新建会话',rename:'保存',close:'关闭并中断',delete:'移到废纸篓'}[mode]??'';
 $('save-session').className=`btn ${mode==='delete'||mode==='close'?'danger':'primary'}`;
 if(!dialog.open)dialog.showModal();
 (menu?($('menu-rename').disabled?$('menu-close'):$('menu-rename')):create?$('folder'):rename?$('session-name'):$('cancel')).focus();
}
function actionPath(row){return `/api/${row.live?'live':'history'}/${row.id}`;}
function errorMessage(error){return error instanceof TypeError||error.name==='TimeoutError'?'连接中断，结果未知，请先检查会话。':error.message;}
async function checkedPost(path, body, timeout){
 const res=await post(path,body,timeout);
 if(!res.ok){if(res.status===401){unpaired();throw Error('连接已过期，请重新配对。');}throw Object.assign(Error(await res.text()),{status:res.status});}
 return res;
}
async function chooseRemoval(row){
 if(!online||acting)return;
 if(!row.live||row.busy){openSheet(row.live?'close':'delete',row);return;}
 acting=true;
 try{
  await checkedPost(actionPath(row),{action:'close',interrupt:false});
  if(dialog.open)dialog.close();reveal();refresh();
 }catch(error){
  acting=false;
  if(error.status===409){openSheet('close',row);}
  else if(paired){openSheet('menu',row);$('sheet-error').textContent=errorMessage(error);$('sheet-error').hidden=false;}
 }finally{acting=false;}
}
$('new-session').onclick=()=>openSheet('create');
$('menu-rename').onclick=()=>openSheet('rename',sheet.row);
$('menu-close').onclick=$('menu-delete').onclick=()=>chooseRemoval(sheet.row);
$('cancel').onclick=$('menu-cancel').onclick=()=>{if(!acting)dialog.close();};
dialog.oncancel=e=>{if(acting)e.preventDefault();};
const renameTitle=()=>{if(active&&(!active.live||active.bridge))openSheet('rename',{...active,title:state?.title||active.title});};
bindGesture($('title-edit'),renameTitle);
$('title-edit').onclick=e=>{if(!e.detail)renameTitle();};
$('session-form').onsubmit=async e=>{
 e.preventDefault();if(acting||!sheet)return;
 const {mode,row}=sheet, save=$('save-session'), name=$('session-name').value.trim();
 acting=true;save.disabled=true;$('sheet-error').hidden=true;
 try{
  if(mode==='create'){
   const {id}=await (await checkedPost('/api/sessions',{directory:$('folder').value},16000)).json();
   dialog.close();enter({id,live:true,title:'未命名会话',directory:$('folder').selectedOptions[0]?.text});return;
  }
  const action=mode==='rename'?{action:'rename',name}:mode==='close'?{action:'close',interrupt:true}:{action:'delete'};
  await checkedPost(actionPath(row),action,18000);
  dialog.close();reveal();
  if(page==='chat'&&mode==='rename'){active.title=name;if(state)state.title=name;header();}
  refresh();
 }catch(error){$('sheet-error').textContent=errorMessage(error);$('sheet-error').hidden=false;}
 finally{acting=false;save.disabled=false;}
};
$('prompt').oninput=updateControls;
$('compose').onsubmit=async event=>{
 event.preventDefault(); if($('send').disabled)return;
 const text=$('prompt').value, target=active, seq=generation, previous=state;
 sending=true; updateControls(); $('send-error').hidden=true;
 try{
  const res=target.live?await checkedPost(`/api/windows/${target.bridge}/prompt`,{session:previous.session,text}):
   await checkedPost(`/api/history/${target.id}/prompt`,{text},27000);
  const resumed=target.live?null:await res.json();
  if(seq===generation&&state?.session===previous.session){
   if($('prompt').value===text)$('prompt').value='';
   pending={items:JSON.stringify(previous.items),until:Date.now()+2000};
   if(resumed){Object.assign(active,resumed,{live:true});state=undefined;refresh();}
  }
 }catch(error){
  if(seq===generation&&paired){$('send-error').textContent=errorMessage(error);$('send-error').hidden=false;}
 }finally{sending=false;updateControls();}
};
show('home');
