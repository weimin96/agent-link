import {useMemo,useState} from 'react';
import {Disclosure,EvidenceCode} from '../../components/Disclosure';
import {Button,Input,Select} from '../../components/ui';
import type {AuditEntry,PendingActionReceipt,SharedHistoryRecord} from '../../lib/types';
import {toActivityRows,type ActivityRow} from './activityModel';
import {historyTitle,historyStatus} from './historyLabels';
const sourceLabels={audit:'本机审计',receipt:'已接收回执',pending:'待核实请求'} as const;
export function ActivityTimeline({records=[],audit=[],pending=[],sessionId}:{records?:SharedHistoryRecord[];audit?:AuditEntry[];pending?:PendingActionReceipt[];sessionId?:string}){
  const rows=useMemo(()=>toActivityRows(records,audit,pending,historyTitle,historyStatus),[records,audit,pending]);
  const [session,setSession]=useState(sessionId??'all');
  const [kind,setKind]=useState('all');
  const [query,setQuery]=useState('');
  const [limit,setLimit]=useState(50);
  const [related,setRelated]=useState<{sessionId:string;requestId:string}|null>(null);
  const sessions=useMemo(()=>{
    const result=new Map<string,ActivityRow>();
    for(const row of rows)if(row.sessionId&&!result.has(row.sessionId))result.set(row.sessionId,row);
    return result;
  },[rows]);
  const scopeSession=session==='all'||session==='unbound'||sessions.has(session)||session===sessionId?session:'all';
  const search=query.trim().toLocaleLowerCase();
  const filtered=rows.filter(row=>
    (scopeSession==='all'||(scopeSession==='unbound'?row.sessionId===null:row.sessionId===scopeSession))&&
    (kind==='all'||row.kind===kind)&&(!search||[row.title,row.status,row.detail,sourceLabels[row.source]].some(s=>s.toLocaleLowerCase().includes(search)))&&
    (!related||(row.sessionId===related.sessionId&&row.requestId===related.requestId)));
  const links=new Map<string,number>();
  for(const row of rows)if(row.sessionId&&row.requestId){const key=row.sessionId+':'+row.requestId;links.set(key,(links.get(key)??0)+1);}
  return <section aria-label="协助活动记录" className="space-y-2 min-w-0">
    <p className="text-xs text-[var(--text-secondary)]">仅展示实际本机审计、共享核心回执（可能仅本机确认）和待核实请求。最多200条最近共享事件；本机审计独立保留。时间不代表远端执行时间，历史状态不代表当前状态。</p>
    <div className="flex flex-wrap gap-2 text-xs">
      <Select aria-label="筛选协助会话" value={scopeSession} onChange={e=>{setSession(e.target.value);setRelated(null);setLimit(50);}} className="min-w-0 max-w-full rounded border border-[var(--border-default)] bg-[var(--bg-canvas)] p-2">
        <option value="all">全部会话</option><option value="unbound">未关联会话的本机记录</option>
        {sessionId&&!sessions.has(sessionId)&&<option value={sessionId}>当前会话</option>}
        {[...sessions].map(([id,row],i)=><option key={id} value={id}>{id===sessionId?'当前会话':('协助 '+(i+1)+' · '+new Date(row.at).toLocaleString())}</option>)}
      </Select>
      <Select aria-label="事件类型" value={kind} onChange={e=>{setKind(e.target.value);setLimit(50);}} className="rounded border border-[var(--border-default)] bg-[var(--bg-canvas)] p-2">{[{id:'all',label:'全部类型'},{id:'session',label:'会话'},{id:'task',label:'任务'},{id:'change',label:'变更'},{id:'transfer',label:'传输'},{id:'audit',label:'本机审计'}].map(k=><option key={k.id} value={k.id}>{k.label}</option>)}</Select>
      <Input aria-label="搜索协助活动" placeholder="搜索动作、状态、结果" value={query} onChange={e=>{setQuery(e.target.value);setLimit(50);}} className="flex-1 min-w-0 rounded border border-[var(--border-default)] bg-[var(--bg-canvas)] p-2"/>
    </div>
    {related&&<div className="flex gap-2 items-center text-xs"><span>已按同一会话和请求筛选关联记录</span><Button variant="secondary" onClick={()=>setRelated(null)}>取消关联筛选</Button></div>}
    {!filtered.length?<p className="text-sm text-[var(--text-secondary)]">暂无匹配的真实记录。</p>:<ol aria-label="共享协助时间轴" className="divide-y divide-[var(--border-default)]">
      {filtered.slice(0,limit).map(row=><li key={row.id} className="grid grid-cols-[10px_minmax(0,1fr)] gap-2 py-2"><span className="mt-1.5 h-2 w-2 rounded-full bg-[var(--accent-primary)]"/><div className="space-y-1 min-w-0">
        <div className="flex flex-wrap justify-between gap-1 text-xs"><strong className="break-words">{row.title}</strong><time>{Number.isFinite(row.at)?new Date(row.at).toLocaleString():'时间未知'}</time></div>
        <p className="text-xs break-words">{row.status} · {sourceLabels[row.source]}{row.sessionId===null?' · 尚未关联会话':row.sessionId===sessionId?' · 当前会话':''}</p>
        {row.detail&&<p className="text-xs break-words text-[var(--text-secondary)]">{row.detail}</p>}
        {row.sessionId&&row.requestId&&(links.get(row.sessionId+':'+row.requestId)??0)>1&&<Button variant="secondary" onClick={()=>{setRelated({sessionId:row.sessionId!,requestId:row.requestId!});setSession(row.sessionId!);setKind('all');setQuery('');setLimit(50);}}>查看关联记录</Button>}
        <Disclosure className="text-xs break-all" label="高级：记录元数据" keepMounted={false}><EvidenceCode value={row.metadata}/></Disclosure>
      </div></li>)}
    </ol>}
    {filtered.length>limit&&<Button variant="secondary" onClick={()=>setLimit(n=>n+50)}>加载更多（剩余 {filtered.length-limit} 条）</Button>}
  </section>;
}
