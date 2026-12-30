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
let page='home', paired=false, checked=false, online=false, timer,generation=0, active,state, written='', listKey='', sending=false,pending, stopping=false, stopRound, switchingModel=false, modelKey='';
let previousStructure, previousPartial;
const reduced=matchMedia('(prefers-reduced-motion: reduce)');
const titleAnimations=new WeakMap();
function stopTitle(el){titleAnimations.get(el)?.cancel();titleAnimations.delete(el);el.classList.remove('moving','full');}
function runTitle(el){
 if(titleAnimations.has(el)||el.classList.contains('full'))return;
 el.classList.add('moving');
 const ink=el.firstElementChild, distance=ink.scrollWidth-el.clientWidth;
 if(distance<=1){el.classList.remove('moving');return;}
 if(reduced.matches){el.classList.replace('moving','full');return;}
 titleAnimations.set(el,ink.animate([{transform:'translateX(0)',offset:0},{transform:'translateX(0)',offset:.13},{transform:`translateX(${-distance}px)`,offset:.83},{transform:`translateX(${-distance}px)`,offset:1}],{duration:Math.max(2200,distance*30),iterations:Infinity}));
}
function toggleTitle(el){if(titleAnimations.has(el)||el.classList.contains('full'))stopTitle(el);else runTitle(el);}
function titleHover(el,target=el){
 target.addEventListener('pointerenter',e=>{if(e.pointerType==='mouse')runTitle(el);});
 target.addEventListener('pointerleave',e=>{if(e.pointerType==='mouse')stopTitle(el);});
 target.addEventListener('blur',()=>stopTitle(el));
}
const segmenter=typeof Intl.Segmenter==='function'?new Intl.Segmenter('zh-CN'):null;
function rowTitle(title){
 const chars=segmenter?Array.from(segmenter.segment(title),part=>part.segment):Array.from(title);
 return chars.length>8?`${chars.slice(0,8).join('')}…`:title;
}
const get = path => fetch(path,{signal:AbortSignal.timeout(6000)});
const post = (path, body, timeout=6000) => fetch(path,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(body),signal:AbortSignal.timeout(timeout)});
let directories=[], revealed, interacting=false, sheet, acting=false;
const dialog=$('session-sheet');
function refresh(){clearTimeout(timer);tick(++generation);}
function header() {
 const home=page==='home', chat=page==='chat';
 $('brand').hidden=!home; $('back').hidden=home;
 $('connect').hidden=!home||!checked||paired;
 const connection=$('connected'), connectionLabel=$('connection-label'), status=online?'已连接':'已断开';
 connection.hidden=!home||!paired; connection.classList.toggle('offline',!online);
 if(connectionLabel.textContent!==status)connectionLabel.textContent=status;
 const title=home?'pis':page==='pair'?'连接 pis':state?.title||active?.title||'';
 const editable=chat&&(!active?.live||!!active.bridge);
 for(const id of ['title-text','title-edit']){
  const el=$(id), ink=el.firstElementChild;
  if(ink.textContent!==title){stopTitle(el);ink.textContent=title;}
  el.hidden=id==='title-text'?editable:!editable;
 }
 $('title-edit').setAttribute('aria-label',`${title}，轻点查看长标题，键盘激活或长按重命名`);
 $('subtitle').textContent=page==='pair'?'局域网连接':'';
 $('subtitle').classList.remove('path'); $('composer').hidden=!chat;
 $('new-session').hidden=!home||!paired;
 $('new-session').disabled=!online;
 updateUsage();
}
function updateControls() {
 const ready=online&&!!state&&(!active?.live||!!active.bridge);
 const busy=!!state?.status&&state.status!=='idle';
 const canStop=!!active?.live&&busy&&!!state.round;
 $('prompt').disabled=!ready;
 $('send').hidden=canStop;
 $('send').disabled=!ready||busy||sending||!!pending||!$('prompt').value.trim();
 $('stop').hidden=!canStop;
 $('stop').disabled=!ready||stopping||stopRound===state?.round;
 $('stop').textContent=stopping||(busy&&stopRound===state?.round)?'正在停止…':'停止';
 const canSwitch=ready&&!busy&&!sending&&!pending&&!stopping&&!switchingModel&&!!state?.models?.length&&!!state?.model;
 $('switch-model').disabled=!canSwitch;
 $('switch-model').toggleAttribute('aria-busy',switchingModel);
}
function show(next) {
 if(next!=='chat')for(const id of ['model-picker','workspace-picker']){
  const picker=$(id);if(picker.matches(':popover-open'))picker.hidePopover();
 }
 page=next; clearTimeout(timer); generation++;
 for (const id of ['home','pair','chat']) $(id).hidden=id!==page;
 header(); $('title').focus({preventScroll:true});
 if (next!=='pair') tick(generation);
}
function unpaired() {
 paired=false; checked=true; online=true; state=undefined; active=undefined; listKey=''; directories=[];
 if(dialog.open)dialog.close();
 $('home-meta').textContent='尚未连接电脑'; $('empty').hidden=false; $('groups').hidden=true; header();
 if(page==='chat') show('home');
}
function rows(data) {
 const version=JSON.stringify(data);
 directories=data.directories; header();
 $('empty').hidden=true; $('groups').hidden=false;
 if($('home-meta').textContent)$('home-meta').textContent='';
 if (version===listKey||interacting||dialog.open) return;
 listKey=version;
 const focusKind=['id','action','more'].find(id=>document.activeElement.dataset[id]);
 const focus=focusKind&&document.activeElement.dataset[focusKind];
 $('groups').replaceChildren(...[[true,'运行中',data.live],[false,'历史',data.history]].map(([live,label,items])=>{
  const section=node('section','','group'), title=node('h3',label), list=node('ul','','rows');
  section.append(title);
  if (!items.length) { section.append(node('p',live?'没有运行中的会话':'暂无历史会话','meta')); return section; }
  for (const row of items) {
   const li=node('li','','row-shell'), button=node('button','','row'), mark=node('span','','tile'), copy=node('span','','row-copy'), end=node('span','','row-end');
   button.type='button'; button.dataset.id=row.id; mark.append(icon(live?'terminal':'history'));
   const caption=live&&!row.bridge?'尚未接入':row.updated?clock.format(row.updated):'';
   const title=node('strong',rowTitle(row.title),'title-clip'), directory=node('span',row.directory_label,'meta path');
   directory.title=row.directory;
   copy.append(title,directory);
   button.setAttribute('aria-label',[row.title,row.busy?'Pi 正在处理':'',row.directory_label,caption].filter(Boolean).join('，'));
   if(row.busy)end.append(spin());
   end.append(node('small',caption)); button.append(mark,copy,end); list.append(li);
   bindRow(li,button,{...row,live});
  }
  section.append(list); return section;
 }));
 if(focus)requestAnimationFrame(()=>[...$('groups').querySelectorAll(`[data-${focusKind}]`)].find(row=>row.getAttribute(`data-${focusKind}`)===focus)?.focus({preventScroll:true}));
}
function enter(row){
 for(const id of ['model-picker','workspace-picker'])if($(id).matches(':popover-open'))$(id).hidePopover();
 active=row; state=undefined; pending=undefined; stopRound=undefined; switchingModel=false; modelKey=''; written=''; $('thread').replaceChildren(); $('prompt').value='';
 $('chat-note').hidden=true; $('send-error').hidden=true; note('正在读取会话…'); updateUsage(); updateControls(); show('chat');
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
 button.oncontextmenu=e=>{e.preventDefault();if(e.button===2&&e.pointerType!=='touch')open();};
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
 const openMenu=()=>{reveal();openSheet('menu',row);};
 const more=node('button','','btn row-more');more.type='button';more.dataset.more=row.id;
 more.setAttribute('aria-label',`会话操作：${row.title}`);more.setAttribute('aria-haspopup','dialog');
 more.append(icon('more'));more.onclick=openMenu;li.append(more);
 const suppressed=bindGesture(button,openMenu,li,action);
 button.onclick=e=>{if(suppressed(e))return;if(revealed){reveal();return;}enter(row);};
}
const toolLabels={read:['读取','file'],write:['写入','patch'],edit:['编辑','patch'],bash:['运行命令','terminal'],grep:['搜索文件内容','search'],find:['查找文件','search'],ls:['列出目录','file'],codemode:['执行脚本','terminal'],tool_search:['查找工具','search'],web_search:['搜索网页','search'],fetch_content:['读取网页','file']};
const toolStates={queued:'等待执行',running:'运行中',done:'完成',failed:'失败',unfinished:'未完成'};
function jsonValue(text){try{return JSON.parse(text);}catch{return undefined;}}
function linksFor(text){
 const data=jsonValue(text), list=Array.isArray(data)?data:data?.results;
 if(!Array.isArray(list)||!list.length)return;
 const ul=node('ul');
 for(const item of list.slice(0,30)){
  if(!item||typeof item.url!=='string')continue;
  let url;try{url=new URL(item.url);}catch{continue;}
  if(!['https:','http:'].includes(url.protocol))continue;
  const a=node('a',typeof item.title==='string'?item.title:url.hostname);
  a.href=url.href;a.target='_blank';a.rel='noreferrer';
  const li=node('li');li.append(a);
  const description=item.snippet??item.description;
  if(typeof description==='string')li.append(node('p',description));
  ul.append(li);
 }
 return ul.childElementCount?ul:undefined;
}
function bashLabel(command){
 const line=command?.split('\n').map(line=>line.trim()).find(line=>line&&!line.startsWith('#'));
 if(!line)return '';
 // Skip simple assignments, but keep the executable inside dir=$(command ...).
 const start=line.replace(/^(?:[A-Za-z_]\w*=(?:"[^"]*"|'[^']*'|[^\s'"$;&|()]*)\s+)*/, '')
  .replace(/^[A-Za-z_]\w*="?\$\(\s*/, '');
 const match=start.match(/^(?:"([^"]+)"|'([^']+)'|([^\s"'`$;&|()<>=]+))(?=\s|$|[;&|()<>])/);
 const name=(match?.[1]??match?.[2]??match?.[3]??'').split('/').at(-1);
 return name&&!name.startsWith('-')?name:'';
}
function toolRow(item,expanded){
 const tool=item.tool, name=tool.name, state=tool.state, args=jsonValue(tool.args)||{};
 const [label,mark]=Object.hasOwn(toolLabels,name)?toolLabels[name]:[name||'工具记录','terminal'];
 const path=typeof args.path==='string'?args.path:undefined;
 const fileOp=['read','write','edit'].includes(name)&&path;
 const segments=path?.split(/[\\/]/).filter(Boolean)||[];
 const target=fileOp?(segments.at(-1)||path):name==='bash'&&typeof args.command==='string'?bashLabel(args.command):'';
 const short=[...target];
 const title=target?`${label} ${short.length>32?short.slice(0,32).join('')+'…':target}`:label;
 const input=[args.command,args.query,args.url,args.pattern,args.path].find(value=>typeof value==='string');
 const details=node('details','','tool'), summary=node('summary'), iconBox=node('span','','tool-icon'), copy=node('span');
 details.dataset.key=tool.id;details.open=expanded.has(tool.id);
 iconBox.append(icon(mark));copy.append(node('span',title,'tool-title'));
 const status=node('span',toolStates[state]||'未完成',`tool-state ${state}`);
 if(state==='running'||state==='queued')status.prepend(spin());
 if(state==='done')status.prepend(icon('check'));
 summary.append(iconBox,copy,status,icon('next'));details.append(summary);
 const body=node('div','','tool-body'), output=node('div','','tool-scroll');
 output.dataset.scroll=tool.id;
 let text=item.text||((state==='running'||state==='queued')?tool.progress:'')||'';
 if(state==='failed'){
  const first=text.split('\n',1)[0], limit=[...first].slice(0,160).join('');
  body.append(node('p',limit?(limit===first?limit:limit+'…'):'工具未能完成，请检查输入后重试。','failure'));
  text=text.slice(limit.length).trimStart();
 }
 if(fileOp)output.append(node('pre',path));
 else if(name==='bash'&&typeof args.command==='string')output.append(node('pre',`$ ${args.command}`));
 else if(input)output.append(node('pre',input));
 if(name==='edit'&&state==='done'){
  const patch=node('pre');
  for(const edit of (Array.isArray(args.edits)?args.edits:[args]).slice(0,16)){
   if(typeof edit?.oldText==='string')patch.append(node('code',`− ${edit.oldText}`,'removed'));
   if(typeof edit?.newText==='string')patch.append(node('code',`+ ${edit.newText}`,'added'));
  }
  if(patch.childElementCount)output.append(patch);
 }
 if(name==='write'&&state==='done'&&typeof args.content==='string')output.append(node('pre',args.content));
 if(text)output.append((['web_search','fetch_content','tool_search'].includes(name)?linksFor(text):undefined)||node('pre',text));
 if(!output.childElementCount&&!body.childElementCount&&!item.image)body.append(node('p',state==='done'?'没有文本输出。':state==='unfinished'?'没有收到最终输出。':'尚无输出。','meta'));
 if(output.childElementCount)body.append(output);
 details.append(body);return details;
}
function toolImage(tool,imageBase){
 const name=jsonValue(tool.args)?.path?.split(/[\\/]/).filter(Boolean).at(-1);
 const link=node('a','','tool-image'), img=node('img'), caption=node('span',name?`打开原图 · ${name}`:'打开原图');
 link.href=`${imageBase}/${encodeURIComponent(tool.id)}`;link.target='_blank';link.rel='noopener';
 img.alt=name||'工具返回的图片';img.loading='lazy';
 img.onerror=()=>{img.hidden=true;caption.textContent='预览不可用，尝试打开原图';};
 img.src=link.getAttribute('href');link.append(img,caption);return link;
}
function avatar(kind){
 const img=node('img','','avatar'); img.src=`/avatars/${kind}.jpg`; img.alt=''; img.width=36; img.height=36; img.draggable=false; img.setAttribute('aria-hidden','true'); return img;
}
function message(text,html,extra=''){
 const body=node('div',text,extra||'message');
 if(!html)return body;
 // Only the Rust renderer produces HTML; plain text is used otherwise.
 body.classList.add('markdown');body.innerHTML=html;
 for(const table of body.querySelectorAll('table')){
  const wrapper=node('div','','table-scroll');
  wrapper.tabIndex=0;wrapper.setAttribute('role','region');wrapper.setAttribute('aria-label','表格');
  table.replaceWith(wrapper);wrapper.append(table);
 }
 return body;
}
function turnGroups(items){
 let turn={parts:[]};const turns=[turn];
 for(const item of items){
  if(item.kind==='user'){turn={user:item,parts:[]};turns.push(turn);}
  else turn.parts.push(item);
 }
 return turns.filter(t=>t.user!==undefined||t.parts.length);
}
function addReply(thread,turn,index,liveText,partial,partialHtml,progress,progressHtml,expanded,imageBase){
 const article=node('article','','reply-turn');article.setAttribute('aria-label','Pi 的回复');article.append(avatar('pi'));
 const activity=node('section','','activity'), timeline=node('div','','activity-scroll'), track=node('div','','activity-track');
 timeline.dataset.scroll=`turn-${index}`;timeline.setAttribute('aria-label','处理过程');
 const {parts}=turn, boundary=parts.findLastIndex(item=>item.kind==='tool');
 const stopped=parts.some(item=>item.kind==='stopped');
 for(const [index,item] of parts.entries()){
  if(item.kind==='tool'&&item.tool)track.append(toolRow(item,expanded));
  if(item.kind==='progress'||(item.kind==='assistant'&&index<boundary))track.append(message(item.text,item.html,'activity-note'));
 }
 if(progress)track.append(message(progress,progressHtml,'activity-note'));
 if(liveText&&!parts.some(item=>item.kind==='tool'&&['queued','running'].includes(item.tool?.state))){
  const phase=node('p',liveText,'phase');phase.prepend(spin());track.append(phase);
 }
 if(stopped)track.append(node('p','已停止回复','phase'));
 if(track.childElementCount){timeline.append(track);activity.append(timeline);article.append(activity);}
 for(const item of parts.slice(boundary+1))if(item.kind==='assistant')article.append(message(item.text,item.html));
 if(imageBase)for(const item of parts)if(item.image&&item.tool)article.append(toolImage(item.tool,imageBase));
 if(partial){const body=message(partial,partialHtml);body.dataset.partial='';article.append(body);}
 thread.append(article);
}
const compactTokens=new Intl.NumberFormat('en',{notation:'compact',maximumFractionDigits:1});
const effortLabels={minimal:'min',low:'low',medium:'med',high:'high',xhigh:'xhigh',max:'max',off:'off'};
function projectName(directory){
 const trimmed=directory.replace(/[\\/]+$/,'');
 return trimmed.split(/[\\/]/).pop()||directory;
}
function renderModelPicker(snapshot){
 const models=snapshot?.models||[], currentState=snapshot?.model, key=JSON.stringify([currentState?.provider,currentState?.id,models]);
 if(key===modelKey)return;
 modelKey=key;
 const box=$('model-options'); box.replaceChildren();
 if(!models.length){box.append(node('p','没有可用模型。','meta'));return;}
 for(const item of models){
  const selected=currentState?.provider===item.provider&&currentState?.id===item.id;
  const button=node('button','','btn model-option'); button.type='button'; button.setAttribute('aria-pressed',String(selected));
  button.dataset.provider=item.provider; button.dataset.model=item.id; button.title=item.provider;
  button.append(node('span',item.name||item.id),icon('check'));
  button.onclick=()=>chooseModel(item); box.append(button);
 }
}
function updateUsage(){
 const snapshot=state??pending?.previous;
 const u=state?.usage, status=state?.status||'idle', busy=status!=='idle'||!!pending;
 const directory=state?.directory||active?.directory||'', project=projectName(directory);
 const branch=state?.branch||'';
 $('workspace').hidden=!project&&!branch;
 $('location-project').textContent=project; $('location-project').hidden=!project;
 $('location-branch').hidden=!branch; $('branch-name').textContent=branch;
 $('workspace-path').textContent=directory;
 $('workspace-git').hidden=!branch;$('workspace-branch').textContent=branch;
 const model=state?.model;
 $('switch-model').hidden=!model;
 if(model){$('current-model').textContent=model.id; $('switch-model').setAttribute('aria-label',`切换模型，当前模型 ${model.id}${state.thinkingLevel?'，思考档位 '+state.thinkingLevel:''}`);}
 $('thinking-level').textContent=effortLabels[state?.thinkingLevel]||state?.thinkingLevel||'';
 renderModelPicker(snapshot);
 const tokens=typeof u?.contextTokens==='number'&&Number.isFinite(u.contextTokens)?Math.max(0,u.contextTokens):undefined;
 const windowSize=typeof u?.contextWindow==='number'&&u.contextWindow>0?u.contextWindow:undefined;
 const percent=tokens!==undefined&&windowSize?Math.round(tokens/windowSize*100):Number.isFinite(u?.context)?Math.max(0,Math.round(u.context)):undefined;
 const context=$('context'), value=$('context-percent');
 context.hidden=percent===undefined;
 if(percent!==undefined){
  value.textContent=`${percent}%`;
  value.dataset.level=percent>=90?'danger':tokens!==undefined&&tokens>200000?'warning':'normal';
  context.title=tokens!==undefined&&windowSize?`上下文：${compactTokens.format(tokens).toLowerCase()} / ${compactTokens.format(windowSize).toLowerCase()}`:`上下文：${percent}%`;
 }
 $('cache').hidden=!(u?.cache>0)||!!pending;
 if(u?.cache>0){
  $('cache-read').textContent=compactTokens.format(u.cache).toLowerCase();
  $('workspace-cache-value').textContent=$('cache-read').textContent;
 }
 $('workspace-cache').hidden=$('cache').hidden;
 $('status-usage').hidden=context.hidden&&$('cache').hidden;
}
function positionStatusPicker(picker){
 if(!picker.matches(':popover-open'))return;
 const bar=$('composer').querySelector('.statusbar').getBoundingClientRect();
 const width=picker.getBoundingClientRect().width;
 picker.style.bottom=`${Math.max(8,innerHeight-bar.top+8)}px`;
 picker.style.maxHeight=`${Math.max(120,bar.top-16)}px`;
 picker.style.left=`${Math.max(8,Math.min(bar.left,innerWidth-width-8))}px`;
}
async function chooseModel(item){
 if(switchingModel||!state||!active)return;
 if($('model-picker').matches(':popover-open'))$('model-picker').hidePopover();
 const currentState=state.model;
 if(currentState?.provider===item.provider&&currentState?.id===item.id){$('switch-model').focus();return;}
 const seq=generation, target=active;
 switchingModel=true; $('send-error').hidden=true; updateControls();
 let error;
 try{await checkedPost(`/api/live/${target.id}`,{action:'model',provider:item.provider,id:item.id});}
 catch(failure){error=failure;}
 switchingModel=false;
 if(seq===generation){
  if(error){if(paired){$('send-error').textContent=errorMessage(error);$('send-error').hidden=false;} updateControls(); $('switch-model').focus();}
  else{updateControls(); refresh(); $('switch-model').focus();}
 }else updateControls();
}
const nearEnd=(el)=>el.scrollHeight-el.scrollTop-el.clientHeight<20;
function scrollRegions(){
 const areas=[...$('thread').querySelectorAll('.activity-scroll,.tool-scroll')];
 const states=areas.map(el=>el.clientHeight>0&&el.scrollHeight>el.clientHeight+1);
 areas.forEach((el,i)=>{
  if(states[i]){el.tabIndex=0;el.setAttribute('role','region');if(el.classList.contains('tool-scroll'))el.setAttribute('aria-label','工具输出');}
  else{el.removeAttribute('tabindex');el.removeAttribute('role');}
 });
}
function renderChat(){
 const snapshot=state??pending?.previous;
 if(!snapshot)return;
 const status=snapshot.status||'idle', busy=status!=='idle'||!!pending, partial=snapshot.partial||'';
 const timing=snapshot.thinkingSeconds>0?` · ${snapshot.thinkingSeconds} 秒`:'';
 const description=status.startsWith('tool:')?`正在调用工具 · ${status.slice(5)}`:status==='thinking'?`${labels.thinking}${timing}`:labels[status]||labels.working;
 const progress=snapshot.partialProgress||'';
 const liveText=busy&&!partial&&!progress?(pending&&status==='idle'?'等待 Pi 响应…':description):'';
 const statusText=liveText||description;
 if($('status').textContent!==statusText)$('status').textContent=statusText;
 const imageBase=active?.live?(active.bridge&&snapshot.session?`/api/windows/${active.bridge}/image/${encodeURIComponent(snapshot.session)}`:''):`/api/history/${active?.id}/image`;
 const structure=JSON.stringify([snapshot.items,progress,liveText,pending?.text,imageBase]), key=JSON.stringify([structure,partial]);
 if(key===written)return;
 const scroll=$('chat'), stick=nearEnd(scroll), thread=$('thread');
 const live=written&&previousStructure===structure&&previousPartial&&partial&&thread.querySelector('[data-partial]');
 written=key;previousStructure=structure;previousPartial=partial;
 if(live){const body=message(partial,snapshot.partialHtml);body.dataset.partial='';live.replaceWith(body);if(stick)scroll.scrollTop=scroll.scrollHeight;return;}
 const expanded=new Set([...thread.querySelectorAll('details[open]')].map(el=>el.dataset.key));
 const positions=new Map([...thread.querySelectorAll('[data-scroll]')].map(el=>[el.dataset.scroll,{top:el.scrollTop,tail:el.classList.contains('activity-scroll')&&nearEnd(el)}]));
 const focused=thread.contains(document.activeElement)?document.activeElement:undefined;
 const toolFocus=focused?.closest('details')?.dataset.key;
 const paneFocus=focused?.dataset.scroll;
 const groups=turnGroups([...snapshot.items,...(pending?[{kind:'user',text:pending.text}]:[])]);
 if(!groups.length&&busy)groups.push({parts:[]});
 const fragment=document.createDocumentFragment();
 for(const [i,turn] of groups.entries()){
  if(turn.user!==undefined){const user=node('article','','event mine');user.setAttribute('aria-label','你的消息');user.append(message(turn.user.text,turn.user.html),avatar('user'));fragment.append(user);}
  const current=i===groups.length-1;
  if(turn.parts.length||(current&&busy))addReply(fragment,turn,i,current?liveText:'',current?partial:'',snapshot.partialHtml,current?progress:'',snapshot.partialProgressHtml,expanded,imageBase);
 }
 if(!groups.length)fragment.append(node('p','还没有消息。','meta'));
 thread.replaceChildren(fragment);
 scrollRegions();
 for(const el of thread.querySelectorAll('[data-scroll]')){
  const previous=positions.get(el.dataset.scroll);
  if(previous)el.scrollTop=previous.tail?el.scrollHeight:previous.top;
  else if(el.classList.contains('activity-scroll'))el.scrollTop=el.scrollHeight;
  if(paneFocus===el.dataset.scroll&&el.tabIndex>=0)el.focus({preventScroll:true});
 }
 if(toolFocus&&!paneFocus)[...thread.querySelectorAll('details')].find(el=>el.dataset.key===toolFocus)?.querySelector('summary').focus({preventScroll:true});
 if(stick)scroll.scrollTop=scroll.scrollHeight;
}
function transcript(next){
 if(state?.session&&next.session&&state.session!==next.session){$('prompt').value='';pending=undefined;stopRound=undefined;}
 if(pending&&(JSON.stringify(next.items)!==pending.items||Date.now()>pending.until))pending=undefined;
 if(next.status==='idle')stopRound=undefined;
 state=next;header();updateControls();updateUsage();renderChat();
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
function syncFolderInput(){
 const input=$('folder'), error=$('folder-error');
 input.removeAttribute('aria-invalid');error.textContent='';error.hidden=true;
 $('save-session').disabled=acting||!input.value.trim();
}
function sizeFolderSheet(){
 if(dialog.dataset.mode!=='create')return;
 const viewport=window.visualViewport;
 if(!viewport||viewport.scale!==1)return;
 dialog.style.setProperty('--folder-viewport',`${viewport.height}px`);
 dialog.style.setProperty('--folder-keyboard',`${Math.max(0,innerHeight-viewport.height-viewport.offsetTop)}px`);
}
window.visualViewport?.addEventListener('resize',sizeFolderSheet);
window.visualViewport?.addEventListener('scroll',sizeFolderSheet);
function renderFolders(){
 const input=$('folder'), query=input.value.trim().toLowerCase(), results=$('folder-results');
 const matches=directories.filter(({path})=>path.toLowerCase().includes(query));
 results.replaceChildren(...matches.map(({path})=>{
  const item=node('li'), button=node('button','','btn folder-option');
  button.type='button';button.setAttribute('aria-pressed',String(input.value===path));
  button.append(icon('history'),node('span',path,'path'));item.append(button);
  button.onclick=()=>{
   input.value=path;syncFolderInput();
   for(const choice of results.querySelectorAll('button'))choice.setAttribute('aria-pressed',String(choice===button));
  };
  return item;
 }));
 results.hidden=!matches.length;$('folder-empty').hidden=!!matches.length;
}
$('folder').oninput=()=>{syncFolderInput();renderFolders();};
function openSheet(mode, row){
 if(!online||!paired||sending||acting)return;
 sheet={mode,row};dialog.dataset.mode=mode;
 const create=mode==='create', rename=mode==='rename', menu=mode==='menu';
 $('sheet-title').textContent=menu?row.title:{create:'新建会话',rename:'重命名会话',close:'关闭窗口？',delete:'删除会话？'}[mode];
 $('sheet-copy').textContent=create?'手填电脑上的路径，或从下方选一个常用目录。':rename?'工作目录和消息不会改变。':menu?row.directory:mode==='close'?'Pi 正在处理消息。关闭窗口会中断本轮，已保存的消息保留在历史中。':`「${row.title}」将移到电脑的废纸篓。`;
 $('session-menu').hidden=!menu; $('session-form').hidden=menu;
 $('menu-close').hidden=!menu||!row.live; $('menu-delete').hidden=!menu||row.live;
 $('menu-rename').disabled=menu&&row.live&&!row.bridge;
 $('folder-field').hidden=!create; $('folder').disabled=!create;
 if(create){$('folder').value='';syncFolderInput();renderFolders();sizeFolderSheet();}
 else $('save-session').disabled=false;
 $('sheet-title').toggleAttribute('autofocus',create);
 $('name-field').hidden=!rename; $('session-name').disabled=!rename;
 if(rename)$('session-name').value=row.title;
 $('sheet-error').hidden=true;
 $('save-session').textContent={create:'新建会话',rename:'保存',close:'关闭并中断',delete:'移到废纸篓'}[mode]??'';
 $('save-session').className=`btn ${mode==='delete'||mode==='close'?'danger':'primary'}`;
 if(!dialog.open)dialog.showModal();
 (menu?($('menu-rename').disabled?$('menu-close'):$('menu-rename')):create?$('sheet-title'):rename?$('session-name'):$('cancel')).focus();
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
const heldTitle=bindGesture($('title-edit'),renameTitle);
titleHover($('title-edit'));titleHover($('title-text'));
$('title-edit').onclick=e=>{if(!e.detail)renameTitle();else if(!heldTitle(e))toggleTitle($('title-edit'));};
$('session-form').onsubmit=async e=>{
 e.preventDefault();if(acting||!sheet)return;
 const {mode,row}=sheet, save=$('save-session'), name=$('session-name').value.trim();
 acting=true;save.disabled=true;$('sheet-error').hidden=true;
 try{
  if(mode==='create'){
   const directory=$('folder').value.trim(), known=directories.find(item=>item.path===directory);
   const {id}=await (await checkedPost('/api/sessions',known?{directory:known.id}:{path:directory},16000)).json();
   dialog.close();enter({id,live:true,title:'未命名会话',directory});return;
  }
  const action=mode==='rename'?{action:'rename',name}:mode==='close'?{action:'close',interrupt:true}:{action:'delete'};
  await checkedPost(actionPath(row),action,18000);
  dialog.close();reveal();
  if(page==='chat'&&mode==='rename'){active.title=name;if(state)state.title=name;header();}
  refresh();
 }catch(error){
  const notice=$(mode==='create'?'folder-error':'sheet-error');
  if(mode==='create')$('folder').setAttribute('aria-invalid','true');
  notice.textContent=errorMessage(error);notice.hidden=false;
 }finally{acting=false;save.disabled=mode==='create'&&!$('folder').value.trim();}
};
window.addEventListener('resize',()=>{for(const id of ['model-picker','workspace-picker'])positionStatusPicker($(id));scrollRegions();});
$('workspace-picker').addEventListener('toggle',()=>positionStatusPicker($('workspace-picker')));
$('model-picker').addEventListener('toggle',()=>{
 if(!$('model-picker').matches(':popover-open'))return;
 positionStatusPicker($('model-picker'));
 const selected=$('model-options').querySelector('[aria-pressed="true"]')||$('model-options').querySelector('button');
 selected?.focus();
});
$('thread').addEventListener('toggle',()=>requestAnimationFrame(scrollRegions),true);
const scrollTimers=new WeakMap(), chatPanel=$('chat');
const coarsePointer=matchMedia('(pointer:coarse)');
let touchedScroller, edgeSwipe;
function resetChatTouch(){
 touchedScroller?.removeAttribute('data-scrolling');touchedScroller=undefined;edgeSwipe=undefined;
}
chatPanel.addEventListener('touchstart',e=>{
 resetChatTouch();if(e.touches.length!==1)return;
 const touch=e.touches[0];
 // Mobile hit testing can snap the event target to a nearby control outside the touch point.
 const target=document.elementFromPoint(touch.clientX,touch.clientY)||e.target;
 touchedScroller=target.closest('.tool-scroll[tabindex],.activity-scroll[tabindex]')||chatPanel;
 const x=touch.clientX-chatPanel.getBoundingClientRect().left;
 if(x>=0&&x<=28&&!target.closest('a,button,input,textarea,summary,.table-scroll')&&window.getSelection()?.isCollapsed){
  edgeSwipe={id:touch.identifier,x:touch.clientX,y:touch.clientY,horizontal:false};
 }
},{passive:true});
chatPanel.addEventListener('touchmove',e=>{
 if(!edgeSwipe)return;
 const touch=e.touches[0], dx=touch.clientX-edgeSwipe.x, dy=Math.abs(touch.clientY-edgeSwipe.y);
 if(dx< -10||dy>Math.max(12,dx*.58)){edgeSwipe=undefined;return;}
 if(dx>12)edgeSwipe.horizontal=true;
},{passive:true});
chatPanel.addEventListener('touchend',e=>{
 const swipe=edgeSwipe;resetChatTouch();
 const touch=e.changedTouches[0];
 if(page==='chat'&&swipe?.horizontal&&touch.identifier===swipe.id&&touch.clientX-swipe.x>=72&&Math.abs(touch.clientY-swipe.y)<=36)show('home');
},{passive:true});
chatPanel.addEventListener('touchcancel',resetChatTouch,{passive:true});
chatPanel.addEventListener('scroll',event=>{
 const el=event.target;
 if(coarsePointer.matches&&el!==touchedScroller)return;
 el.setAttribute('data-scrolling','');clearTimeout(scrollTimers.get(el));
 if(!coarsePointer.matches)scrollTimers.set(el,setTimeout(()=>el.removeAttribute('data-scrolling'),650));
},{capture:true,passive:true});
$('prompt').oninput=updateControls;
$('compose').onsubmit=async event=>{
 event.preventDefault();if($('send').disabled)return;
 const text=$('prompt').value.trim(), target=active, seq=generation, previous=state;
 const draft={text,previous,items:JSON.stringify(previous.items),until:Infinity};
 pending=draft;sending=true;$('send-error').hidden=true;
 const input=$('prompt').value;$('prompt').value='';
 updateControls();updateUsage();renderChat();
 $('chat').scrollTop=$('chat').scrollHeight;
 try{
  const res=target.live?await checkedPost(`/api/windows/${target.bridge}/prompt`,{session:previous.session,text}):
   await checkedPost(`/api/history/${target.id}/prompt`,{text},27000);
  const resumed=target.live?null:await res.json();
  if(seq===generation){
   draft.until=Date.now()+4000;
   if(resumed){Object.assign(active,resumed,{live:true});state=undefined;refresh();}
   else refresh();
  }
 }catch(error){
  if(seq===generation&&paired){
   if(pending===draft){pending=undefined;if(!$('prompt').value)$('prompt').value=input;}
   $('send-error').textContent=errorMessage(error);$('send-error').hidden=false;
  }
 }finally{sending=false;updateControls();updateUsage();renderChat();}
};
$('stop').onclick=async()=>{
 if($('stop').disabled||$('stop').hidden)return;
 const seq=generation, {session,round}=state;
 stopping=true;stopRound=round;$('send-error').hidden=true;updateControls();
 try{await checkedPost(`/api/windows/${active.bridge}/abort`,{session,round});if(seq===generation)refresh();}
 catch(error){if(seq===generation&&paired){stopRound=undefined;$('send-error').textContent=errorMessage(error);$('send-error').hidden=false;}}
 finally{stopping=false;updateControls();}
};
show('home');
