import {useState,useRef} from 'react';
import {Button} from '../../components/ui';

export interface TaskReference {taskId:string;requestId?:string;sourceSessionId?:string}
export interface ScopedTask {taskId:string;sessionId:string;requestId?:string|null;originalSessionId?:string|null;readOnly?:boolean;state?:string;actionName?:string;observedAt?:string|null}
export interface TaskLinks {
 sessionId:string;
 tasks:ScopedTask[];
 open:(reference:TaskReference)=>Promise<void>;
}
export function findLinkedTask(tasks:ScopedTask[],sessionId:string,reference:TaskReference){
 if(!reference.taskId||!sessionId)return undefined;
 return tasks.find(task=>task.taskId===reference.taskId&&task.sessionId===sessionId&&
  (!reference.requestId||task.requestId===reference.requestId)&&
  (!reference.sourceSessionId||(task.originalSessionId??task.sessionId)===reference.sourceSessionId));
}
export async function authorizeLinkedTask(links:TaskLinks,reference:TaskReference,approve:(reference:TaskReference)=>Promise<string>,load:()=>Promise<ScopedTask[]>) {
 const existing=findLinkedTask(links.tasks,links.sessionId,reference);
 if(existing)return existing;
 const returned=await approve(reference);
 if(returned!==reference.taskId)throw Error('关联任务身份不一致，未打开任务或日志');
 const task=findLinkedTask(await load(),links.sessionId,reference);
 if(!task||!task.readOnly)throw Error('未确认本次会话内的关联任务只读授权，不读取日志');
 return task;
}
export function LinkedTask({links,reference,disabled=false}:{links?:TaskLinks;reference:TaskReference;disabled?:boolean}){
 const [busy,setBusy]=useState(false),[notice,setNotice]=useState('');
 const lock=useRef(false);
 if(!links||!reference.taskId)return null;
 const task=findLinkedTask(links.tasks,links.sessionId,reference);
 const perform=async()=>{
  if(lock.current||disabled)return;
  lock.current=true;setBusy(true);setNotice('');
  try{await links.open(reference)}
  catch(e){setNotice('未确认关联任务：'+String(e))}
  finally{lock.current=false;setBusy(false)}
 };
 return <div className="space-y-1 text-xs">
  <Button size="sm" variant="secondary" disabled={disabled||busy} onClick={()=>void perform()}>{task?'查看关联任务与日志':'申请只读查看关联任务'}</Button>
  {notice&&<p role="status" className="break-all">{notice}</p>}
 </div>
}
