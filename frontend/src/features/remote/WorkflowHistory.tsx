import './remote-tools.css';
import {Disclosure,EvidenceCode} from '../../components/Disclosure';
import type {TaskLinks} from '../tasks/LinkedTask';
import {useRef,useState} from 'react';
import {Button} from '../../components/ui';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {WorkflowJournal,WorkflowJournalList,WorkflowPlan} from '../../lib/types';
import {evidenceLabel} from './workflowEvidence';
import {verifiedSummary} from './WorkflowObservation';
import {WorkflowHandoffPanel} from './WorkflowHandoffPanel';

export function WorkflowHistory({bridge,disabled,onDraft,taskLinks,sessionId}:{sessionId:string;taskLinks?:TaskLinks;bridge:RemoteWorkspaceBridge;disabled:boolean;onDraft:(p:WorkflowPlan)=>void}){
 const [rows,setRows]=useState<WorkflowJournalList|null>(null);
 const [record,setRecord]=useState<{path:string;data:WorkflowJournal;readId:number}|null>(null);
 const readId=useRef(0);
 const [error,setError]=useState('');
 const [working,setWorking]=useState(false);
 async function query(fn:()=>Promise<void>){setWorking(true);setError('');try{await fn()}catch(e){setError('历史记录查询失败：'+String(e))}finally{setWorking(false)}}
 async function read(path:string,expected?:string){
  const id=++readId.current;setRecord(null);
  const data=await bridge.remoteInspectWorkflow!(path);
  if(expected&&data.plan_id!==expected)throw Error('所选日志已变化，计划身份不匹配');
  setRecord({path,data,readId:id});
 }
 return <Disclosure className="remote-tool-slice text-sm" label="历史记录与跨会话交接">
  <p className="py-2 text-xs">查看过去的记录不会执行步骤；跨会话接力需要目标端重新授权。</p>
  <div className="flex flex-wrap gap-2">
  {bridge.remoteListWorkflowJournals&&<Button size="md" variant="secondary" disabled={working} onClick={()=>void query(async()=>{setRows(null);setRows(await bridge.remoteListWorkflowJournals!())})}>加载本机手册历史</Button>}
  {bridge.pickLocalPath&&<Button size="md" variant="secondary" disabled={working} onClick={()=>void query(async()=>{const path=await bridge.pickLocalPath!('file');if(path)await read(path)})}>打开历史日志</Button>}</div>
  {rows&&<><ul className="space-y-1">{rows.entries.map(row=><li key={row.journal}><Button size="sm" variant="secondary" disabled={working} onClick={()=>void query(()=>read(row.journal,row.plan_id))}>{row.title||'未命名手册'} · 查看</Button></li>)}</ul>
   {rows.entries.length===0&&<p>尚无应用保存的手册。</p>}{rows.truncated&&<p>仅列出最近一部分记录。</p>}</>}
  {error&&<p role="alert" className="text-xs break-all">{error}</p>}
  {record&&<section aria-label="历史日志结果" className="rounded border p-2 my-2"><h4>历史记录（不代表本次运行）</h4>
   <p>{verifiedSummary(record.data)} · {record.data.verification_state==='verified'?'记录结构已核对':record.data.verification_state==='invalid'?'记录冲突':'记录不完整'}</p>
   <p className="text-xs text-[var(--text-secondary)]">本机历史，不等于目标端本次确认或新的授权。</p>
   {record.data.steps?.length?<ol className="space-y-1 text-xs">{record.data.steps.map((row,i)=><li key={row.step.request_id}>{i+1}. {row.step.action_name} · {evidenceLabel(row,record.data)}</li>)}</ol>:<p className="text-xs">缺少逐项可信证据，是否执行未知。</p>}
   <Disclosure className="text-xs" keepMounted={false} label="高级：已读取的历史记录"><EvidenceCode value={record.data}/></Disclosure></section>}
  <WorkflowHandoffPanel sessionId={sessionId} taskLinks={taskLinks} key={record?record.path+':'+record.readId:'manual:'+readId.current} initialJournal={record?.path} bridge={bridge} disabled={disabled||working} onDraft={onDraft}/>
 </Disclosure>;
}
