import type {IncomingAction,IncomingOperation,IncomingOutcome} from '../../lib/types';

export const incomingActionLabels:Record<IncomingAction,string>={
  diagnostics:'环境诊断',file_list:'浏览文件',file_send:'读取文件',file_receive:'接收文件',
  task_start:'执行任务',task_cancel:'取消任务',terminal_open:'打开命令行',terminal_input:'命令行输入',
  terminal_close:'关闭命令行',network_forward:'开启网络转发',browser_read:'读取网页',
  browser_operate:'浏览器操作',computer_observe:'查看窗口',computer_operate:'电脑操作',
  project_read:'读取项目',change_prepare:'准备变更',change_apply:'应用变更',change_restore:'恢复变更',
  change_discard:'取消变更',change_validate:'验证变更',
};
export const incomingOutcomeLabels:Record<IncomingOutcome,string>={
  confirmed:'已确认',accepted:'已受理',dispatched:'已发送输入',cancelled:'已取消',rejected:'未执行',failed:'执行失败',unconfirmed:'结果待核实',
};
const pad=(n:number)=>String(n).padStart(2,'0');
const dateKey=(date:Date)=>date.getFullYear()+'-'+pad(date.getMonth()+1)+'-'+pad(date.getDate());

const byteLabel=(n:number)=>n<1024?n+' B':n<1024**2?(n/1024).toFixed(1)+' KB':n<1024**3?(n/1024**2).toFixed(1)+' MB':(n/1024**3).toFixed(1)+' GB';
export function incomingDetail(row:IncomingOperation):string {
  const d=row.detail;if(!d||!['confirmed','dispatched'].includes(row.outcome))return '';
  const file=['file_list','file_send','file_receive'].includes(row.action);
  const name=file&&typeof d.object_name==='string'&&d.object_name.length<=320?(d.object_name==='.'?'授权根目录':d.object_name):'';
  const bytes=typeof d.bytes==='number'&&Number.isSafeInteger(d.bytes)&&d.bytes>=0?byteLabel(d.bytes):'';
  const entries=row.action==='file_list'&&typeof d.page_entries==='number'&&Number.isSafeInteger(d.page_entries)&&d.page_entries>=0?'本页 '+d.page_entries+' 项':'';
  return [name,file?bytes:row.action==='terminal_input'&&bytes?'已发送 '+bytes:'',entries].filter(Boolean).join(' · ');
}
export interface IncomingRow extends IncomingOperation {timestamp:number;day:string}
/** Local calendar days; using setDate rather than 24h subtraction preserves
 * the midnight boundary through daylight saving changes. */
export function incomingRows(records:IncomingOperation[],now:Date,query=''):IncomingRow[]{
  const start=new Date(now);start.setHours(0,0,0,0);start.setDate(start.getDate()-6);
  const search=query.trim().toLocaleLowerCase();
  const latest=new Map<string,IncomingRow>();
  for(const record of records){
    const timestamp=Date.parse(record.at);
    if(!Number.isFinite(timestamp)||timestamp<start.getTime()||timestamp>now.getTime()||
      !record.peer_device_id||!record.host_connection_id||!record.session_id||!record.request_id||!record.event_id||
      typeof record.peer_name!=='string'||!record.peer_name.trim()||
      !Object.hasOwn(incomingActionLabels,record.action)||!Object.hasOwn(incomingOutcomeLabels,record.outcome))continue;
    // Never infer device identity or collapse distinct sessions/requests even
    // if their visible names and timestamps happen to be identical.
    const id=JSON.stringify([record.peer_device_id,record.host_connection_id,record.session_id,record.request_id,record.action]);
    const previous=latest.get(id);
    if(!previous||timestamp>previous.timestamp)latest.set(id,{...record,timestamp,day:dateKey(new Date(timestamp))});
  }
  return [...latest.values()].filter(row=>!search||row.peer_name.toLocaleLowerCase().includes(search))
    .sort((a,b)=>b.timestamp-a.timestamp||b.event_id.localeCompare(a.event_id));
}
export function groupIncomingRows(rows:IncomingRow[]){
  const groups=new Map<string,IncomingRow[]>();
  for(const row of rows){const group=groups.get(row.day);if(group)group.push(row);else groups.set(row.day,[row]);}
  return [...groups].map(([day,rows])=>({day,rows}));
}
