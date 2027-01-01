import type {AuditEntry,PendingActionReceipt,SharedHistoryRecord} from '../../lib/types';
import {auditActionLabels,decisionLabels} from '../settings/auditLabels';
export interface ActivityRow {
  id:string;at:number;sessionId:string|null;deviceId:string|null;
  requestId:string|null;kind:'session'|'task'|'change'|'transfer'|'audit';
  title:string;status:string;detail:string;source:'audit'|'receipt'|'pending';
  metadata:unknown;
}
export function receiptIdentity(row:SharedHistoryRecord):string|null {
  const p=row.payload;
  // These are actual typed request IDs, not task IDs or similar-looking timestamps.
  if(p.kind==='task')return p.request_id;
  if(p.kind==='change')return p.status.change_id;
  return null;
}
export function toActivityRows(
  records:SharedHistoryRecord[], audit:AuditEntry[], pending:PendingActionReceipt[],
  title:(row:SharedHistoryRecord)=>string,status:(row:SharedHistoryRecord)=>string,
):ActivityRow[]{
  const rows:ActivityRow[]=records.map(row=>{
    const p=row.payload;
    let detail='';
    if(p.kind==='task')detail=[p.exit_code===null?'退出码未确认':'退出码 '+p.exit_code,p.history_read_only?'重新授权的历史只读任务':'',p.evidence?(p.evidence.state_matches_persisted?'状态持久化已核实':'状态持久化待核实'):''].filter(Boolean).join(' · ');
    if(p.kind==='transfer')detail=p.transferred_bytes+' / '+(p.total_bytes??'未知')+' B'+(p.error?' · '+p.error:'');
    if(p.kind==='change')detail='验证 '+p.status.completed_validations.length+'/'+p.status.validation_actions.length+' 项已确认';
    if(p.kind==='session')detail=p.transport;
    return {id:'receipt:'+row.seq,at:row.at_ms,sessionId:row.session_id,deviceId:row.device_id,requestId:receiptIdentity(row),kind:p.kind,title:title(row),status:status(row),detail,source:'receipt',metadata:row};
  });
  rows.push(...audit.map((entry):ActivityRow=>({
    id:'audit:'+entry.eventId,at:Date.parse(entry.at),sessionId:entry.scope?.session_id??null,deviceId:null,requestId:entry.scope?.request_id??null,kind:'audit',
    title:auditActionLabels[entry.action]??entry.action,status:decisionLabels[entry.decision]??entry.decision,
    detail:entry.actor,source:'audit',metadata:entry,
  })));
  rows.push(...pending.filter(p=>!p.confirmed_task_id&&!p.rejected_code).map((p):ActivityRow=>({
    id:'pending:'+p.session_id+':'+p.request_id,at:p.created_at_ms,sessionId:p.session_id,deviceId:p.device_id,requestId:p.request_id,kind:'task',
    title:'任务请求 · '+p.action_name,status:'受理结果待核实',detail:'本机已保存请求，尚未获得可确认的目标端回执。',source:'pending',metadata:p,
  })));
  // Session and request correlation is exact; never merge distinct history events.
  const unique=new Map(rows.map(row=>[row.id,row]));
  return [...unique.values()].sort((a,b)=>(Number.isFinite(b.at)?b.at:0)-(Number.isFinite(a.at)?a.at:0));
}
