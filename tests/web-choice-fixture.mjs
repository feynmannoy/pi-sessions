import {randomUUID} from 'node:crypto';

export const choiceChannel='pis:choice';

// The prompt owner (not the bridge) owns the only successful settlement path.
export function askChoice(events, terminal, fields, timeout=30_000){
 const choice={...fields,id:randomUUID()};
 const controller=new AbortController();
 return new Promise(resolve=>{
  let pending=true;
  const finish=(status,source,optionId)=>{
   if(!pending||(status==='selected'&&!choice.options.some(option=>option.id===optionId)))return;
   pending=false; clearTimeout(timer); off();
   events?.emit(choiceChannel,{version:1,type:'settled',id:choice.id,status,source,optionId});
   controller.abort(); resolve({status,optionId});
  };
  const off=events?.on(choiceChannel,event=>{
   if(event.version!==1||event.id!==choice.id)return;
   if(event.type==='submit')finish('selected','web',event.optionId);
   if(event.type==='cancel')finish('cancelled');
  })??(()=>{});
  const timer=setTimeout(()=>finish('expired'),timeout); timer.unref();
  events?.emit(choiceChannel,{version:1,type:'open',choice});
  terminal(controller.signal).then(optionId=>optionId===undefined?finish('cancelled'):finish('selected','terminal',optionId),()=>finish('cancelled'));
 });
}
