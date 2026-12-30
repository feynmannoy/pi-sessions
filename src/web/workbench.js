"use strict";
const $ = id => document.getElementById(id);
const node = (tag,text='',className='') => Object.assign(document.createElement(tag),{textContent:text,className});
function icon(id) {
 const ns='http://www.w3.org/2000/svg', svg=document.createElementNS(ns,'svg'), use=document.createElementNS(ns,'use');
 svg.setAttribute('class','icon'); svg.setAttribute('aria-hidden','true'); use.setAttribute('href',`#i-${id}`); svg.append(use); return svg;
}
const spin = () => Object.assign(node('span','','spin'),{ariaHidden:'true'});
const clock = new Intl.DateTimeFormat('zh-CN',{hour:'2-digit',minute:'2-digit',hourCycle:'h23'});
const labels = {idle:'已同步',working:'Pi 正在处理…',thinking:'Pi 正在思考…',replying:'Pi 正在回复…',waiting_terminal:'等待终端操作',waiting_choice:'等待选择'};
let page='home', paired=false, checked=false, online=false, timer,generation=0, active,state, written='', listKey='', sending=false,pending, switchingModel=false, modelKey='';
let stopRequest, choiceRequest;
let previousPartial, previousPartialHtml, reply, replyTimer;
const replyWindow=32, replyStep=2, replyInterval=50;
let photos=[], photoRevision=0, preparingPhotos=false;
let conversationPhotos=[], galleryPath='', expandedPhotos=new Set();
document.addEventListener('pointerdown',()=>document.documentElement.toggleAttribute('data-pointer',true),true);
document.addEventListener('keydown',()=>document.documentElement.removeAttribute('data-pointer'),true);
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
const pushToggle=$('push-toggle'), pushStatus=$('push-status');
const canPush='serviceWorker' in navigator&&'PushManager' in window&&'Notification' in window&&navigator.standalone!==false;
let pushSetup, pushBusy=false, pushEnabled=false, pushEpoch=0;
let notificationTarget=new URL(location.href).searchParams.get('session');
function renderPush(){
 pushToggle.classList.toggle('offline',!pushEnabled);
 pushToggle.setAttribute('aria-pressed',String(pushEnabled));
 pushToggle.disabled=pushBusy||!online;
}
function pushNotice(text=''){pushStatus.textContent=text;pushStatus.hidden=!text;}
async function preparePush(showError=false){
 if(!canPush||pushSetup||pushBusy)return;
 const epoch=pushEpoch;
 pushBusy=true;renderPush();
 try {
  const res=await get('/api/push');
  if(!res.ok)throw Error('暂时无法连接推送设置。');
  const {key,enabled}=await res.json();
  const serverKey=Uint8Array.from(atob(key.replace(/-/g,'+').replace(/_/g,'/')),c=>c.charCodeAt(0));
  await navigator.serviceWorker.register('/push-worker.js');
  const {pushManager}=await navigator.serviceWorker.ready;
  let subscription=await pushManager.getSubscription();
  if(subscription&&String(new Uint8Array(subscription.options.applicationServerKey))!==String(serverKey)){
   await subscription.unsubscribe();subscription=null;
  }
  if(epoch!==pushEpoch)return;
  pushSetup={pushManager,serverKey,subscription};
  pushEnabled=enabled&&!!subscription&&Notification.permission==='granted';
  pushNotice();
 }catch(error){if(showError&&epoch===pushEpoch)pushNotice(errorMessage(error));}
 finally{if(epoch===pushEpoch){pushBusy=false;renderPush();}}
}
pushToggle.onclick=async()=>{
 if(pushToggle.disabled)return;
 if(!canPush){pushNotice('若使用 iPhone，请先添加到主屏幕，再从图标打开。');return;}
 if(!pushSetup){await preparePush(true);return;}
 const setup=pushSetup, epoch=pushEpoch;
 pushBusy=true;renderPush();pushNotice();
 try{
  if(pushEnabled){
   await checkedPost('/api/push',null);
   if(epoch!==pushEpoch)return;
   pushEnabled=false;
   if(setup.subscription)await setup.subscription.unsubscribe();
   setup.subscription=null;
  }else{
   if(Notification.permission==='denied')throw Error('通知权限已关闭，请前往系统设置允许通知。');
   setup.subscription ??= await setup.pushManager.subscribe({userVisibleOnly:true,applicationServerKey:setup.serverKey});
   await checkedPost('/api/push',setup.subscription.toJSON());
   if(epoch===pushEpoch)pushEnabled=true;
  }
 }catch(error){if(epoch===pushEpoch)pushNotice(errorMessage(error));}
 finally{if(epoch===pushEpoch){pushBusy=false;renderPush();}}
};
function refresh(){clearTimeout(timer);tick(++generation);}
function header() {
 const home=page==='home', chat=page==='chat';
 $('brand').hidden=!home; $('back').hidden=home;
 $('connect').hidden=!home||!checked||paired;
 const connection=$('connected'), connectionLabel=$('connection-label'), status=online?'已连接':'已断开';
 connection.hidden=!home||!paired; connection.classList.toggle('offline',!online);
 pushToggle.hidden=connection.hidden; renderPush();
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
 $('chat-menu').hidden=!chat||!active?.live;
 $('chat-menu').disabled=!online;
 $('new-session').hidden=!home||!paired;
 $('new-session').disabled=!online;
 updateUsage();
}
function updateControls() {
 const ready=online&&!!state&&(!active?.live||!!active.bridge);
 const busy=!!state?.status&&state.status!=='idle';
 $('prompt').disabled=!ready;
 $('attach-photo').disabled=!ready||sending||preparingPhotos||(active.live&&!state.acceptsImages)||photos.length>=4;
 const draft=!!photos.length||!!$('prompt').value.trim();
 const stop=!!(active?.live&&state?.round&&(state.canAbort??busy)&&!draft);
 $('send').hidden=stop;
 $('send').disabled=!ready||sending||preparingPhotos||!!pending||!draft;
 $('stop-round').hidden=!stop;
 $('stop-round').disabled=!ready||sending||preparingPhotos||!!stopRequest||!!state?.stopping;
 for(const remove of $('photo-draft').querySelectorAll('.photo-remove'))remove.disabled=sending||preparingPhotos;
 const canSwitch=ready&&!busy&&!sending&&!pending&&!switchingModel&&!!state?.models?.length&&!!state?.model;
 $('switch-model').disabled=!canSwitch;
 $('switch-model').toggleAttribute('aria-busy',switchingModel);
}
function show(next) {
 stopRequest=choiceRequest=undefined;
 clearReply();
 if(next!=='chat'){if($('photo-viewer').open)$('photo-viewer').close();clearPhotos();queuedNotice('');}
 if(next!=='chat')for(const id of ['model-picker','workspace-picker']){
  const picker=$(id);if(picker.matches(':popover-open'))picker.hidePopover();
 }
 page=next; clearTimeout(timer); generation++;
 for (const id of ['home','pair','chat']) $(id).hidden=id!==page;
 header(); $('title').focus({preventScroll:true});
 if (next!=='pair') tick(generation);
}
function unpaired() {
 pushEpoch++;pushSetup=undefined;pushBusy=pushEnabled=false;pushNotice();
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
 active=row; state=undefined; pending=undefined; expandedPhotos.clear(); clearPhotos(); queuedNotice(''); switchingModel=false; modelKey=''; written=''; $('thread').replaceChildren(); setPrompt('');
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
const kittyImagePath=/(?:\/private)?\/var\/folders\/[^/\s]+\/[^/\s]+\/T\/kitty-dropped-files-[a-z0-9-]+\/([^/\n\r"'<>`]+?\.(?:png|jpe?g|gif|webp|heic|heif|avif|bmp|tiff?))(?=$|[\s"'<>`)\],，。])/gi;
function displayPhotoPaths(text,hidePathOnly=false){
 return text.replace(kittyImagePath,(path,name,offset,source)=>{
  const lineStart=source.lastIndexOf('\n',offset-1)+1,end=source.indexOf('\n',offset);
  const before=source.slice(lineStart,offset).trim(), after=source.slice(offset+path.length,end<0?undefined:end).trim();
  return hidePathOnly&&!before&&!after?'':name.replaceAll('\\ ',' ');
 });
}
function toolRow(item,expanded,waiting){
 const tool=item.tool, name=tool.name, state=waiting&&['queued','running'].includes(tool.state)?'waiting':tool.state, args=jsonValue(tool.args)||{};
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
 const status=node('span',state==='waiting'?'等待操作':toolStates[state]||'未完成',`tool-state ${state}`);
 if(state==='running'||state==='queued')status.prepend(spin());
 if(state==='done')status.prepend(icon('check'));
 summary.append(iconBox,copy,status,icon('next'));details.append(summary);
 const body=node('div','','tool-body'), output=node('div','','tool-scroll');
 output.dataset.scroll=tool.id;
 let text=item.text||((state==='running'||state==='queued')?tool.progress:'')||'';
 if(state==='failed'){
  const raw=text.split('\n',1)[0], first=displayPhotoPaths(raw), limit=[...first].slice(0,160).join('');
  body.append(node('p',limit?(limit===first?limit:limit+'…'):'工具未能完成，请检查输入后重试。','failure'));
  text=text.slice(limit===first?raw.length:limit.length+(raw.length-first.length)).trimStart();
 }
 if(fileOp)output.append(node('pre',displayPhotoPaths(path)));
 else if(name==='bash'&&typeof args.command==='string')output.append(node('pre',displayPhotoPaths(`$ ${args.command}`)));
 else if(input)output.append(node('pre',displayPhotoPaths(input)));
 if(name==='edit'&&state==='done'){
  const patch=node('pre');
  for(const edit of (Array.isArray(args.edits)?args.edits:[args]).slice(0,16)){
   if(typeof edit?.oldText==='string')patch.append(node('code',`− ${edit.oldText}`,'removed'));
   if(typeof edit?.newText==='string')patch.append(node('code',`+ ${edit.newText}`,'added'));
  }
  if(patch.childElementCount)output.append(patch);
 }
 if(name==='write'&&state==='done'&&typeof args.content==='string')output.append(node('pre',args.content));
 if(text)output.append((['web_search','fetch_content','tool_search'].includes(name)?linksFor(text):undefined)||node('pre',displayPhotoPaths(text)));
 if(!output.childElementCount&&!body.childElementCount&&!item.image)body.append(node('p',state==='done'?'没有文本输出。':state==='unfinished'?'没有收到最终输出。':'尚无输出。','meta'));
 if(output.childElementCount)body.append(output);
 details.append(body);return details;
}
function imageGroup(pictures){
 const set=node('div','','photo-set'), group=node('div','','photo-group'), key=pictures[0].id;
 const open=(picture,button)=>openConversationPhoto(picture,button);
 if(pictures.length>1){
  const row=node('div','','photo-stack-row'),stack=photoThumb(pictures[0],button=>open(pictures[0],button)), toggle=node('button','','photo-toggle'), label=node('span');
  stack.classList.add('photo-stack');stack.setAttribute('aria-label','打开这组 '+pictures.length+' 张图片');
  stack.dataset.photoControl=key+'/cover';toggle.dataset.photoControl=key+'/toggle';
  for(const picture of pictures.slice(1,3)){
   const img=node('img','','photo-layer');img.src=picture.src;img.alt='';img.loading='lazy';
   img.onerror=()=>{img.hidden=true;};stack.append(img);
  }
  toggle.type='button';toggle.append(label);
  group.id='photos-'+key;toggle.setAttribute('aria-controls',group.id);
  const render=()=>{
   const expanded=expandedPhotos.has(key);row.classList.toggle('expanded',expanded);
   group.hidden=!expanded;stack.hidden=expanded;toggle.setAttribute('aria-expanded',String(expanded));
   label.textContent=expanded?'收起':'展开 '+pictures.length+' 张';
  };
  toggle.onclick=()=>{
   if(expandedPhotos.has(key))expandedPhotos.delete(key);else expandedPhotos.add(key);
   render();if(!group.hidden)group.scrollIntoView({block:'nearest'});
  };
  row.append(stack,toggle);set.append(row);render();
 }else set.classList.add('single');
 group.dataset.count=Math.min(4,pictures.length);
 for(const picture of pictures){
  const thumb=photoThumb(picture,button=>open(picture,button));thumb.dataset.photoControl=picture.id+'/thumb';group.append(thumb);
 }
 set.append(group);return set;
}
function openConversationPhoto(picture,button){
 const local=conversationPhotos.slice(), path=galleryPath;
 const start=local.findIndex(item=>item.id===picture.id);
 if(start<0)return;
 openPhotos(local,start,button);
 if(!path)return;
 const ticket=photoVersion, more=$('photo-more');
 const load=async()=>{
  more.disabled=true;more.textContent='正在加载…';
  const ok=await loadGallery(path,local,picture.base,ticket);
  if(ticket!==photoVersion||!photoViewer.open)return;
  if(ok&&document.activeElement===more)photoViewer.focus({preventScroll:true});
  more.hidden=ok;more.disabled=false;more.textContent=ok?'更早的图片':'加载失败，重试';
 };
 if(active.live){more.hidden=false;more.onclick=load;}
 else void load();
}
async function loadGallery(path,local,base,ticket){
 try{
  const response=await get(path);if(!response.ok)return false;
  const ids=await response.json();if(ticket!==photoVersion||!$('photo-viewer').open)return;
  const known=new Map(local.map(item=>[item.id,item]));
  const items=ids.map((id,i)=>known.get(id)||{id,src:imageUrl(base,id),name:'会话图片 '+(i+1)});
  const stored=new Set(ids);
  for(let i=local.length-1;i>=0;i--){
   const item=local[i];if(stored.has(item.id))continue;
   const next=items.findIndex(entry=>entry.id===local[i+1]?.id);
   if(next<0)items.push(item);else items.splice(next,0,item);
  }
  const current=gallery[photoIndex]?.id, index=items.findIndex(item=>item.id===current);
  if(index<0)return;
  gallery=items;photoIndex=index;updatePhoto();return true;
 }catch{return false;} // Still allow viewing the pictures already in the chat.
}
function photoThumb(picture, open){
 const button=node('button','','tool-image photo-thumb'), img=node('img'), unavailable=node('span','预览不可用');
 button.type='button';button.setAttribute('aria-label','查看 '+picture.name);
 img.alt='';img.className='photo-front';img.loading='lazy';unavailable.hidden=true;
 img.onerror=()=>{img.hidden=true;unavailable.hidden=false;};
 img.src=picture.src;button.append(img,unavailable);button.onclick=()=>open(button);
 return button;
}
let gallery=[], photoIndex=0, photoTrigger, photoGesture, photoSwiped=false, photoVersion=0;
const photoViewer=$('photo-viewer'), photoStage=$('photo-stage');
function openPhotos(pictures,index,trigger){
 photoVersion++;gallery=pictures;photoIndex=index;photoTrigger=trigger;photoGesture=undefined;photoSwiped=false;
 const more=$('photo-more');more.hidden=true;more.disabled=false;more.onclick=null;more.textContent='更早的图片';
 updatePhoto();photoViewer.showModal();photoViewer.focus({preventScroll:true});
}
function updatePhoto(){
 const {src,name}=gallery[photoIndex], image=$('photo-large');
 image.alt=name;
 if(image.getAttribute('src')!==src){image.hidden=false;$('photo-unavailable').hidden=true;image.src=src;}
 $('photo-counter').textContent=(photoIndex+1)+' / '+gallery.length;
 $('photo-prev').disabled=photoIndex===0;$('photo-next').disabled=photoIndex===gallery.length-1;
}
function stepPhoto(step){
 const next=photoIndex+step;
 if(next<0||next>=gallery.length)return;
 photoIndex=next;updatePhoto();
}
photoViewer.onclick=e=>{
 if(!photoSwiped&&(e.target===photoViewer||e.target===photoStage))photoViewer.close();
 photoSwiped=false;
};
photoViewer.onclose=()=>{
 const trigger=photoTrigger;photoTrigger=undefined;gallery=[];photoVersion++;
 $('photo-large').removeAttribute('src');
 const replacement=trigger?.dataset.photoControl&&[...$('thread').querySelectorAll('[data-photo-control]')].find(el=>el.dataset.photoControl===trigger.dataset.photoControl);
 if(trigger?.isConnected)trigger.focus({preventScroll:true});
 else if(replacement)replacement.focus({preventScroll:true});
 else if(page==='chat')$('chat').focus({preventScroll:true});
};
$('photo-large').onerror=()=>{if(!photoViewer.open)return;$('photo-large').hidden=true;$('photo-unavailable').hidden=false;};
$('photo-prev').onclick=()=>stepPhoto(-1);$('photo-next').onclick=()=>stepPhoto(1);
photoViewer.onkeydown=e=>{
 if(e.key==='ArrowLeft'||e.key==='ArrowRight'){e.preventDefault();stepPhoto(e.key==='ArrowLeft'?-1:1);}
};
photoViewer.onpointerdown=e=>{
 if(!e.isPrimary||e.button!==0)return;
 photoSwiped=false;
 if(!photoStage.contains(e.target))return;
 photoGesture={id:e.pointerId,x:e.clientX,y:e.clientY};e.target.setPointerCapture(e.pointerId);
};
photoStage.onpointerup=e=>{
 if(photoGesture?.id!==e.pointerId)return;
 const dx=e.clientX-photoGesture.x,dy=e.clientY-photoGesture.y;photoGesture=undefined;
 photoSwiped=Math.hypot(dx,dy)>12;
 if(Math.abs(dx)>40&&Math.abs(dx)>Math.abs(dy)*1.3)stepPhoto(dx<0?1:-1);
};
photoStage.onpointercancel=()=>{photoGesture=undefined;};
function imageUrl(base,id){return base+'/'+encodeURIComponent(id);}
function avatar(kind){
 const img=node('img','','avatar'); img.src=`/avatars/${kind}.jpg`; img.alt=''; img.width=36; img.height=36; img.draggable=false; img.setAttribute('aria-hidden','true'); return img;
}
function message(text,html,extra='',hidePathOnly=false){
 const body=node('div',displayPhotoPaths(text,hidePathOnly),extra||'message');
 if(!html)return body;
 // Only the Rust renderer produces HTML; plain text is used otherwise.
 body.classList.add('markdown');body.innerHTML=html;
 const walker=document.createTreeWalker(body,NodeFilter.SHOW_TEXT);
 while(walker.nextNode())walker.currentNode.data=displayPhotoPaths(walker.currentNode.data,hidePathOnly);
 if(hidePathOnly)for(const line of body.querySelectorAll('p'))if(!line.textContent.trim()&&!line.querySelector('img'))line.remove();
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
function userPictures(user,base){
 return base?(user?.attachments||[]).map(({id},i)=>({id,base,src:imageUrl(base,id),name:'你的图片 '+(i+1)})):[];
}
function replyPictures(parts,base){
 return base?parts.filter(item=>item.image&&item.tool).map(({tool},i)=>({
  id:tool.id,base,src:imageUrl(base,tool.id),name:jsonValue(tool.args)?.path?.split(/[\\/]/).filter(Boolean).at(-1)||'工具图片 '+(i+1),
 })):[];
}
function choiceCard(choice,outcome,associatedTool){
 const card=node('section','','round-choice');card.dataset.choice=choice.id;
 if(associatedTool)card.append(node('p',associatedTool.name,'meta'));
 card.append(node('h3',choice.title));
 if(choice.detail)card.append(node('pre',choice.detail));
 if(outcome){
  const label=choice.options.find(option=>option.id===outcome.optionId)?.label;
  const result=node('p',outcome.status==='selected'?`已选择：${label}`:outcome.status==='expired'?'请求已过期':'选择已取消','choice-result');
  result.tabIndex=-1;result.setAttribute('role','status');card.append(result);
 }else{
  const options=node('ul','','choice-options');
  for(const option of choice.options){
   const item=node('li'), button=node('button',option.label,'choice-option');button.type='button';
   button.dataset.option=option.id;
   if(option.description)button.append(node('span',option.description,'meta'));
   button.setAttribute('aria-disabled',String(!!choiceRequest||!online||!!stopRequest||!!state?.stopping));
   button.onclick=()=>submitChoice(choice,option,button);item.append(button);options.append(item);
  }
  card.append(options);
 }
 return card;
}
async function submitChoice(choice,option,button){
 if(button.getAttribute('aria-disabled')==='true'||choiceRequest||state?.choice?.id!==choice.id)return;
 const target={window:active.bridge,session:state.session,round:choice.round,choiceId:choice.id,optionId:option.id};
 choiceRequest=target; $('send-error').hidden=true;
 renderChat();
 try{await checkedPost(`/api/windows/${target.window}/choice`,{session:target.session,round:target.round,choiceId:target.choiceId,optionId:target.optionId});}
 catch(error){
  if(choiceRequest!==target)return;
  $('send-error').textContent=errorMessage(error);$('send-error').hidden=false;
 }
 if(choiceRequest===target){target.refresh=true;refresh();}
}
function addReply(thread,turn,index,liveText,partial,partialHtml,progress,progressHtml,expanded,imageBase,wait,choice,receipt){
 const article=node('article','','reply-turn');article.setAttribute('aria-label','Pi 的回复');article.append(avatar('pi'));
 const activity=node('section','','activity'), timeline=node('div','','activity-scroll'), track=node('div','','activity-track');
 timeline.dataset.scroll=`turn-${index}`;timeline.setAttribute('aria-label','处理过程');
 const {parts}=turn, boundary=parts.findLastIndex(item=>item.kind==='tool');
 const stopped=parts.some(item=>item.kind==='stopped');
 for(const [index,item] of parts.entries()){
  if(item.kind==='tool'&&item.tool)track.append(toolRow(item,expanded,wait));
  if(item.kind==='progress'||(item.kind==='assistant'&&index<boundary))track.append(message(item.text,item.html,'activity-note'));
 }
 if(progress)track.append(message(progress,progressHtml,'activity-note'));
 if(!wait&&liveText&&!parts.some(item=>item.kind==='tool'&&['queued','running'].includes(item.tool?.state))){
  const phase=node('p',liveText,'phase');phase.prepend(spin());track.append(phase);
 }
 if(stopped)track.append(node('p','已停止回复','phase'));
 if(track.childElementCount){timeline.append(track);activity.append(timeline);article.append(activity);}
 for(const item of parts.slice(boundary+1))if(item.kind==='assistant')article.append(message(item.text,item.html));
 const pictures=replyPictures(parts,imageBase);
 if(pictures.length)article.append(imageGroup(pictures));
 if(partial){const body=message(partial,partialHtml);body.dataset.partial='';article.append(body);}
 if(wait)article.append(node('p',wait,'round-wait'));
 for(const [entry,outcome] of [[receipt?.choice,receipt?.outcome],[choice,undefined]]){
  if(entry)article.append(choiceCard(entry,outcome,entry.toolCallId&&parts.find(item=>item.tool?.id===entry.toolCallId)?.tool));
 }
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
 const viewport=window.visualViewport, model=picker.id==='model-picker';
 const edge=model&&viewport?Math.min(bar.top,viewport.offsetTop+viewport.height):bar.top;
 picker.style.bottom=`${Math.max(8,innerHeight-edge+8)}px`;
 if(model)picker.style.setProperty('--model-room',`${Math.max(0,edge-(viewport?.offsetTop||0)-16)}px`);
 else picker.style.maxHeight=`${Math.max(120,bar.top-16)}px`;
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
function clearReply(){clearTimeout(replyTimer);replyTimer=reply=undefined;}
function playReply(){
 if(replyTimer||!reply)return;
 const left=reply.ends.length-reply.cursor;
 if(!left||(!reply.playing&&!reply.final&&left<replyWindow))return;
 reply.playing=true;
 replyTimer=setTimeout(()=>{
  replyTimer=undefined;
  const first=!reply.cursor;
  reply.cursor=Math.min(reply.cursor+replyStep,reply.ends.length);
  const empty=reply.cursor===reply.ends.length;
  if(empty&&reply.final){clearReply();renderChat();return;}
  if(empty)reply.playing=false;
  if(first)renderChat();else paintPartial(reply.text.slice(0,reply.ends[reply.cursor-1]));
  playReply();
 },replyInterval);
}
function bufferReply(next){
 if(!active?.live||reduced.matches){clearReply();return;}
 if(reply&&reply.round!==next.round)clearReply();
 const last=next.items.at(-1), partial=next.partial||'';
 // The bridge replaces partial text with an assistant item at message_end.
 const final=!partial&&reply&&last?.kind==='assistant'&&last.text.startsWith(reply.text)&&
  (next.items.length>reply.itemCount||last.text!==reply.previousAssistant);
 const text=partial||(final?last.text:'');
 if(!text){clearReply();return;}
 if(reply&&(!text.startsWith(reply.text)||(!final&&reply.final)))clearReply();
 if(!reply)reply={round:next.round,itemCount:next.items.length,previousAssistant:last?.kind==='assistant'?last.text:undefined,text:'',ends:[],cursor:0,playing:false};
 if(text!==reply.text){
  let offset=0;
  reply.ends=Array.from(segmenter?segmenter.segment(text):text,part=>offset+=(part.segment??part).length);
  reply.text=text;
 }
 reply.final=!!final;
 if(reply.final&&reply.cursor>=reply.ends.length){clearReply();return;}
 playReply();
}
function paintPartial(text,html){
 if(text===previousPartial&&html===previousPartialHtml)return;
 const body=$('thread').querySelector('[data-partial]');
 if(!body)return;
 const scroll=$('chat'), stick=nearEnd(scroll);
 if(html||previousPartialHtml){const next=message(text,html);next.dataset.partial='';body.replaceWith(next);}
 else if(body.firstChild)body.firstChild.data=displayPhotoPaths(text);
 else body.textContent=displayPhotoPaths(text);
 previousPartial=text;previousPartialHtml=html;
 if(stick)scroll.scrollTop=scroll.scrollHeight;
}
reduced.addEventListener('change',()=>{
 if(reduced.matches&&page==='chat'&&reply){clearReply();renderChat();}
});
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
 const rawStatus=snapshot.status||'idle';
 const status=reply?.final&&!rawStatus.startsWith('waiting_')?'replying':rawStatus, busy=status!=='idle'||!!pending;
 const partial=reply?(reply.cursor?reply.text.slice(0,reply.ends[reply.cursor-1]):''):snapshot.partial||'';
 const partialHtml=reply?undefined:snapshot.partialHtml;
 const items=reply?.final?snapshot.items.slice(0,-1):snapshot.items;
 const timing=snapshot.thinkingSeconds>0?` · ${snapshot.thinkingSeconds} 秒`:'';
 const description=status.startsWith('tool:')?`正在调用工具 · ${status.slice(5)}`:status==='thinking'?`${labels.thinking}${timing}`:labels[status]||labels.working;
 const progress=snapshot.partialProgress||'';
 const liveText=busy&&!partial&&!progress?(pending&&status==='idle'?'等待 Pi 响应…':description):'';
 const statusText=stopRequest||snapshot.stopping?'正在停止…':liveText||description;
 $('stop-round').setAttribute('aria-label',stopRequest||snapshot.stopping?'正在停止':'停止本轮');
 if($('status').textContent!==statusText)$('status').textContent=statusText;
 const choice=active?.live&&snapshot.choice?.round===snapshot.round?snapshot.choice:undefined;
 const receipt=active?.live?snapshot.choiceReceipt:undefined;
 const wait=status==='waiting_terminal'?description+(snapshot.stopping?' · 正在停止':''):
  snapshot.stopping||stopRequest?'正在停止…':status==='waiting_choice'?description:'';
 const imageBase=active?.live?(active.bridge&&snapshot.session?`/api/windows/${active.bridge}/image/${encodeURIComponent(snapshot.session)}`:''):`/api/history/${active?.id}/image`;
 const key=JSON.stringify([items,progress,liveText,pending?.text,imageBase,!!partial,wait,choice,receipt,choice&&(!online||!!choiceRequest)]);
 if(key===written){if(partial)paintPartial(partial,partialHtml);return;}
 written=key;previousPartial=partial;previousPartialHtml=partialHtml;
 const scroll=$('chat'), stick=nearEnd(scroll), thread=$('thread');
 const expanded=new Set([...thread.querySelectorAll('details[open]')].map(el=>el.dataset.key));
 const positions=new Map([...thread.querySelectorAll('[data-scroll]')].map(el=>[el.dataset.scroll,{top:el.scrollTop,tail:el.classList.contains('activity-scroll')&&nearEnd(el)}]));
 const focused=thread.contains(document.activeElement)?document.activeElement:undefined;
 const toolFocus=focused?.closest('details')?.dataset.key;
 const choiceFocus=focused?.closest('[data-choice]')?.dataset.choice;
 const paneFocus=focused?.dataset.scroll, photoFocus=focused?.dataset.photoControl;
 const groups=turnGroups([...items,...(pending?.text?[{kind:'user',text:pending.text}]:[])]);
 if(!groups.length&&busy)groups.push({parts:[]});
 conversationPhotos=groups.flatMap(({user,parts})=>[...userPictures(user,imageBase),...replyPictures(parts,imageBase)]);
 galleryPath=!imageBase?'':active.live?`/api/windows/${active.bridge}/images/${encodeURIComponent(snapshot.session)}`:`/api/history/${active.id}/images`;
 const fragment=document.createDocumentFragment();
 for(const [i,turn] of groups.entries()){
  if(turn.user!==undefined){
   const user=node('article','','event mine'), content=node('div','','user-content');user.setAttribute('aria-label','你的消息');
   const pictures=userPictures(turn.user,imageBase);
   if(turn.user.text){const body=message(turn.user.text,turn.user.html,'',!!pictures.length);if(body.textContent.trim())content.append(body);}
   if(pictures.length)content.append(imageGroup(pictures));
   user.append(content,avatar('user'));fragment.append(user);
  }
  const current=i===groups.length-1;
  const turnReceipt=i===groups.length-1-(receipt?.turnOffset??0)-(pending?.text?1:0)?receipt:undefined;
  if(turn.parts.length||turnReceipt||(current&&busy))addReply(fragment,turn,i,current?liveText:'',current?partial:'',partialHtml,current?progress:'',snapshot.partialProgressHtml,expanded,imageBase,current?wait:'',current?choice:undefined,turnReceipt);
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
 if(choiceFocus){
  const card=[...thread.querySelectorAll('[data-choice]')].find(el=>el.dataset.choice===choiceFocus);
  const next=card?.querySelector('.choice-result')||[...card?.querySelectorAll('[data-option]')||[]].find(el=>el.dataset.option===focused.dataset.option);
  next?.focus({preventScroll:true});
 }
 if(photoFocus)[...thread.querySelectorAll('[data-photo-control]')].find(el=>el.dataset.photoControl===photoFocus)?.focus({preventScroll:true});
 if(toolFocus&&!paneFocus)[...thread.querySelectorAll('details')].find(el=>el.dataset.key===toolFocus)?.querySelector('summary').focus({preventScroll:true});
 if(stick)scroll.scrollTop=scroll.scrollHeight;
}
function transcript(next){
 if(state?.session&&next.session&&state.session!==next.session){clearReply();setPrompt('');pending=undefined;expandedPhotos.clear();if($('photo-viewer').open)$('photo-viewer').close();clearPhotos();queuedNotice('');}
 if(pending&&(JSON.stringify(next.items)!==pending.items||Date.now()>pending.until))pending=undefined;
 if(next.status==='idle'&&state?.status&&state.status!=='idle')queuedNotice('');
 if(choiceRequest&&(choiceRequest.session!==next.session||choiceRequest.choiceId!==next.choice?.id||choiceRequest.refresh))choiceRequest=undefined;
 if(stopRequest&&(next.session!==stopRequest.session||next.round!==stopRequest.round||next.status==='idle'||next.stopping!==undefined))stopRequest=undefined;
 state=next;bufferReply(next);header();updateControls();updateUsage();renderChat();
}
$('stop-round').onclick=async()=>{
 if($('stop-round').disabled||$('stop-round').hidden)return;
 const target={window:active.bridge,session:state.session,round:state.round};
 stopRequest=target; $('send-error').hidden=true; updateControls(); renderChat();
 try{await checkedPost(`/api/windows/${target.window}/abort`,{session:target.session,round:target.round});}
 catch(error){
  if(stopRequest!==target)return;
  stopRequest=undefined; $('send-error').textContent=errorMessage(error); $('send-error').hidden=false;
 }
 if(active?.bridge===target.window&&state?.session===target.session){updateControls();renderChat();refresh();}
};
function note(text){ $('chat-note').textContent=text; $('chat-note').hidden=!text; }
async function tick(seq) {
 try {
  const path=page==='home'||(active?.live&&!active.bridge)?'/api/workbench':active.live?`/api/windows/${active.bridge}`:`/api/history/${active.id}`;
  const res=await get(path); if(seq!==generation)return;
  if(res.status===401){ unpaired(); return; }
  if(page==='chat'&&active.live&&res.status===404){
   clearReply();active.bridge=undefined;state=undefined;stopRequest=undefined;written='';
   for(const button of $('thread').querySelectorAll('.choice-option'))button.setAttribute('aria-disabled','true');
   header();updateControls();note('窗口暂未接入 · 正在重新连接');return;
  }
  if(!res.ok)throw Error('request failed');
  const data=await res.json(); if(seq!==generation)return;
  paired=checked=online=true;
  if(page==='home'){
   header(); rows(data); void preparePush();
   if(notificationTarget){
    const target=notificationTarget;notificationTarget=null;
    history.replaceState(null,'','/');
    const live=data.live.find(row=>row.session_link===target);
    const row=live||data.history.find(row=>row.id===target);
    if(row){enter({...row,live:!!live});return;}
    $('push-open-status').textContent='无法打开通知里的会话，请从列表查找。';
   }
  }
  else if(data.live){
   const row=data.live.find(row=>row.id===active.id);
   if(row)Object.assign(active,row);
   header();
   note(active.bridge?'':row?'正在等待 Pi 接入。旧版 pis 启动的窗口需用新版重新打开。':'此窗口已关闭，请返回工作台。');
  } else {note(active.live?'':'发送消息会打开这个会话，并继续原来的对话。');transcript(data);}
 } catch {
  if(seq!==generation)return;
  online=false; header(); updateControls(); if(page==='chat')renderChat();
  if(page==='home')$('home-meta').textContent='无法连接电脑，正在重试…';
  else note('连接已断开，正在重试；不会重新发送消息。');
 } finally {
  if(seq===generation&&page!=='pair'&&(page!=='chat'||active?.live||!online)){
   const busy=online&&page==='chat'&&(sending||pending||(state?.status&&state.status!=='idle'));
   timer=setTimeout(()=>tick(seq),busy?400:2200);
  }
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
 $('sheet-copy').textContent=create?'手填电脑上的路径，或从下方选一个常用目录。':rename?'工作目录和消息不会改变。':menu?row.directory:mode==='close'?(row.busy?'Pi 正在处理消息。关闭窗口会中断本轮，已保存的消息保留在历史中。':'关闭 Pi 窗口，已保存的消息保留在历史中。'):`「${row.title}」将移到电脑的废纸篓。`;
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
 $('save-session').textContent={create:'新建会话',rename:'保存',close:row?.busy?'关闭并中断':'关闭窗口',delete:'移到废纸篓'}[mode]??'';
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
 if(!row.live||row.busy||page==='chat'){openSheet(row.live?'close':'delete',row);return;}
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
$('chat-menu').onclick=()=>openSheet('menu',{...active,title:state?.title||active.title,busy:state?state.status!=='idle':active.busy});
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
  if(page==='chat'&&mode==='close'){show('home');return;}
  if(page==='chat'&&mode==='rename'){active.title=name;if(state)state.title=name;header();}
  refresh();
 }catch(error){
  const notice=$(mode==='create'?'folder-error':'sheet-error');
  if(mode==='create')$('folder').setAttribute('aria-invalid','true');
  notice.textContent=errorMessage(error);notice.hidden=false;
 }finally{acting=false;save.disabled=mode==='create'&&!$('folder').value.trim();}
};
window.addEventListener('resize',()=>{for(const id of ['model-picker','workspace-picker'])positionStatusPicker($(id));scrollRegions();});
window.visualViewport?.addEventListener('resize',()=>positionStatusPicker($('model-picker')));
$('workspace-picker').addEventListener('toggle',()=>positionStatusPicker($('workspace-picker')));
$('model-picker').addEventListener('toggle',()=>{
 if(!$('model-picker').matches(':popover-open'))return;
 positionStatusPicker($('model-picker'));
 const selected=$('model-options').querySelector('[aria-pressed="true"]')||$('model-options').querySelector('button');
 if(selected){
  selected.focus({preventScroll:true});
  const list=$('model-options');
  list.scrollTop+=selected.getBoundingClientRect().top-list.getBoundingClientRect().top;
 }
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
function queuedNotice(text){$('queue-status').textContent=text;$('queue-status').hidden=!text;}
function draftPhotos(){
 const draft=$('photo-draft');draft.hidden=!photos.length;
 draft.replaceChildren(...photos.map((photo,index)=>{
  const item=node('div'),remove=node('button','','btn photo-remove');remove.type='button';
  remove.setAttribute('aria-label','移除 '+photo.name);remove.append(icon('cross'));
  remove.onclick=()=>{
   photos.splice(index,1);URL.revokeObjectURL(photo.src);draftPhotos();
   (draft.children[Math.min(index,photos.length-1)]?.lastElementChild??$('attach-photo')).focus({preventScroll:true});
  };
  item.append(photoThumb(photo,button=>openPhotos(photos.slice(),index,button)),remove);return item;
 }));
 updateControls();
}
function clearPhotos(){
 photoRevision++;preparingPhotos=false;
 for(const photo of photos)URL.revokeObjectURL(photo.src);
 photos=[];draftPhotos();
}
async function preparePhoto(file){
 const mime=/^image\/(jpeg|png|gif|webp)$/;
 if(mime.test(file.type)&&file.size<=2*1024*1024)return file;
 if(file.size>25*1024*1024)throw Error('图片太大，请选择 25 MiB 以下的图片。');
 const url=URL.createObjectURL(file);
 try{
  const img=new Image();img.src=url;await img.decode();
  const scale=Math.min(1,1600/Math.max(img.naturalWidth,img.naturalHeight));
  const canvas=document.createElement('canvas');canvas.width=Math.max(1,Math.round(img.naturalWidth*scale));canvas.height=Math.max(1,Math.round(img.naturalHeight*scale));
  const ctx=canvas.getContext('2d');ctx.fillStyle='white';ctx.fillRect(0,0,canvas.width,canvas.height);ctx.drawImage(img,0,0,canvas.width,canvas.height);
  const blob=await new Promise(resolve=>canvas.toBlob(resolve,'image/jpeg',0.82));
  if(blob&&blob.size<=2*1024*1024)return blob;
 }catch{}finally{URL.revokeObjectURL(url);}
 throw Error('无法预览这张图片，请换一张 JPEG、PNG、GIF 或 WebP 图片。');
}
function encodedPhoto(photo){
 return new Promise((resolve,reject)=>{
  const reader=new FileReader();
  reader.onload=()=>resolve({mimeType:photo.blob.type,data:reader.result.split(',')[1]});
  reader.onerror=()=>reject(Error('无法读取这张图片，请重新选择。'));
  reader.readAsDataURL(photo.blob);
 });
}
$('attach-photo').onclick=()=>$('photo-input').click();
$('photo-input').onchange=async event=>{
 const files=[...event.target.files];event.target.value='';
 if(!files.length||$('attach-photo').disabled)return;
 const revision=photoRevision, slots=4-photos.length;let problem=files.length>slots?'每条消息最多添加 4 张图片。':'';
 preparingPhotos=true;updateControls();
 for(const file of files.slice(0,slots)){
  try{
   const blob=await preparePhoto(file);if(revision!==photoRevision)return;
   photos.push({src:URL.createObjectURL(blob),blob,name:file.name});
  }catch(error){problem=error.message;}
  if(revision!==photoRevision)return;
 }
 preparingPhotos=false;draftPhotos();
 $('send-error').textContent=problem;$('send-error').hidden=!problem;
};
const nativePromptSizing=CSS.supports('field-sizing','content');
function fitPrompt(){
 if(nativePromptSizing)return;
 const prompt=$('prompt');prompt.style.height='';
 if(prompt.value)prompt.style.height=`${prompt.scrollHeight+prompt.offsetHeight-prompt.clientHeight}px`;
}
function setPrompt(value){$('prompt').value=value;fitPrompt();}
$('prompt').oninput=()=>{fitPrompt();updateControls();};
if(!nativePromptSizing)window.addEventListener('resize',fitPrompt);
$('compose').onsubmit=async event=>{
 event.preventDefault();if($('send').disabled)return;
 const input=$('prompt').value,text=input.trim(),target=active,seq=generation,previous=state,revision=photoRevision;
 const draft={text,previous,items:JSON.stringify(previous.items),until:Infinity};
 if(!previous.status||previous.status==='idle'){clearReply();pending=draft;}
 sending=true;$('send-error').hidden=true;setPrompt('');
 updateControls();updateUsage();renderChat();
 if(pending)$('chat').scrollTop=$('chat').scrollHeight;
 try{
  const images=await Promise.all(photos.map(encodedPhoto));
  if(seq!==generation||revision!==photoRevision)return;
  const body=images.length?{text,images}:{text};
  const res=target.live?await checkedPost('/api/windows/'+target.bridge+'/prompt',{session:previous.session,...body},18000):
   await checkedPost('/api/history/'+target.id+'/prompt',body,27000);
  const resumed=target.live?null:await res.json();
  if(seq===generation&&revision===photoRevision){
   clearPhotos();draft.until=Date.now()+4000;
   if(res.status===202||resumed?.queued){
    if(pending===draft)pending=undefined;
    queuedNotice('已排队 · 当前任务结束后处理');
   }
   if(resumed){Object.assign(active,resumed,{live:true});state=undefined;}
   refresh();
  }
 }catch(error){
  if(seq===generation&&paired&&revision===photoRevision){
   if(pending===draft)pending=undefined;
   if(!$('prompt').value)setPrompt(input);
   $('send-error').textContent=error.status===413?'图片太大，请减少图片后重试。':errorMessage(error);$('send-error').hidden=false;
  }
 }finally{sending=false;updateControls();updateUsage();renderChat();}
};
show('home');
