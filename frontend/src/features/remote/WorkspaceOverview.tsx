import {AppTooltip} from '../../components/AppTooltip';
import {DeviceAvatar} from '../../components/DeviceAvatar';
import {useDisplayClock} from '../desktop/displayClock';
import {operational,operationAllowed,sessionState} from '../../lib/sessionReadiness';
import {connectionDuration} from '../../lib/sessionClock';
import {Activity,ArrowDownToLine,ArrowRight,ArrowUpFromLine,Clock3,ShieldCheck,Terminal} from 'lucide-react';
import {StatusIndicator,Card} from '@weimin96/wiui';
import {Button} from '../../components/ui';
import {displayDeviceId} from '../../lib/deviceInvite';
import {CAPABILITY_LABELS,TRANSFER_STATUS_LABELS,type ActiveSession,type TransferItem,type TaskState,type AuditEntry,type SharedHistoryRecord,type PendingActionReceipt} from '../../lib/types';
import type {ReactNode} from 'react';
import {toActivityRows} from '../shared/activityModel';
import {historyTitle,historyStatus} from '../shared/historyLabels';
import type {WorkspaceSection} from './RemoteWorkspace';
import './workspace-overview.css';

export type OverviewFacts={transport?:string;route?:string;routeDetail?:string;platform?:string;platformId?:string|null;directory?:string;fingerprint?:string};
export function overviewTransferFacts(sessionId:string,transfers:TransferItem[]):OverviewFacts {
  const pathNames:Record<NonNullable<TransferItem['dataPath']>,string>={relay:'中继',lan_direct:'局域网直连',p2p_direct:'P2P 直连',turn_relay:'TURN 中继',public_tcp_direct:'公网 TCP 直连',routed_private_tcp_direct:'跨网段直连',mixed:'直连 / 中继'};
  const routes=[...new Set(transfers.filter(t=>t.sessionId===sessionId).map(t=>t.dataPath).filter((path):path is NonNullable<TransferItem['dataPath']>=>!!path&&Object.hasOwn(pathNames,path)))];
  return routes.length?{route:routes.map(path=>pathNames[path]).join(' / '),routeDetail:'来自本次文件传输回执'}:{};
}
export type OverviewTask={id:string;name:string;state:string};
export type OverviewEvent={id:string;title:string;status:string;at?:string};
export function workspaceEvents(sessionId:string,records:SharedHistoryRecord[]=[],audit:AuditEntry[]=[],pending:PendingActionReceipt[]=[]):OverviewEvent[]{
 return toActivityRows(records,audit,pending,historyTitle,historyStatus).filter(row=>row.sessionId===sessionId).map(row=>({id:row.id,title:row.title,status:row.status,at:Number.isFinite(row.at)?new Date(row.at).toISOString():undefined}));
}
const taskState:Record<TaskState,string>={awaiting_approval:'待授权',running:'进行中',cancelling:'正在取消',succeeded:'已完成',failed:'失败',cancelled:'已取消',unknown:'待核实'};
const byteLabel=(n:number)=>n<1024?n+' B':n<1024**2?(n/1024).toFixed(1)+' KB':n<1024**3?(n/1024**2).toFixed(1)+' MB':(n/1024**3).toFixed(1)+' GB';
const shortId=(s:ActiveSession)=>Number.isInteger(s.peerPublicAddress)&&s.peerPublicAddress!>=100000000&&s.peerPublicAddress!<=999999999?displayDeviceId(String(s.peerPublicAddress)):null;
function eventTone(state:string){return ['已完成','成功','已确认','已批准','已应用','已就绪','confirmed','accepted','succeeded','completed'].includes(state)?'success':['失败','已拒绝','failed','rejected','cancelled'].includes(state)?'danger':['进行中','已发送','running','streaming','待授权','awaiting_approval'].includes(state)?'primary':'neutral';}
function statusText(value:string){return taskState[value as TaskState]??({confirmed:'已确认',accepted:'已接收',rejected:'已拒绝',dispatched:'已发送',failed:'失败',cancelled:'已取消',pending:'待确认',success:'成功',unknown:'待核实'} as Record<string,string>)[value]??value;}
function timeLabel(value?:string){if(!value)return '';const date=new Date(value);return Number.isNaN(date.getTime())?'':date.toLocaleTimeString('zh-CN',{hour12:false});}

export function WorkspaceOverview({session,nowMs,label='工程协助概览',actions,facts,hasTabs=false}:{session:ActiveSession;nowMs?:number;label?:string;actions?:ReactNode;facts?:OverviewFacts;hasTabs?:boolean}){
  const now=useDisplayClock(!!session.connectedAt&&nowMs===undefined);
  const state=sessionState(session,true,nowMs??now);
  const host=session.role==='host';
  const meta=[facts?.route||facts?.transport,facts?.routeDetail,facts?.directory?'授权目录：'+facts.directory:null].filter(Boolean).join(' · ')||(!host&&hasTabs?(session.untilDisconnect?'直到断开或撤销':'授权有效期内')+' · '+session.capabilities.length+' 项权限':'');
  return <Card.Root variant="plain" role="region" aria-label={label} className="host-connection-summary workspace-peer-header">
    <DeviceAvatar platform={session.peerOs??facts?.platformId} sizePx={44}/>
    <dl className="workspace-peer-main"><div><dt className="sr-only">对方设备</dt><dd className="workspace-peer-line"><strong><bdi>{session.peerAlias}</bdi></strong>{shortId(session)&&<code>{shortId(session)}</code>}<StatusIndicator motion={state==='active'?'pulse':'none'} tone={state==='active'?'success':state==='paused'?'warning':'neutral'} label={state==='active'?'协助中':state==='paused'?'已暂停':'状态待确认'}/></dd></div>{!host&&meta&&<div className="workspace-peer-meta"><dt className="sr-only">会话实际连接信息</dt><dd>{meta}</dd></div>}</dl>
    {!hasTabs&&<dl className="workspace-peer-time"><div><dt>连接时长</dt><dd className="font-mono" aria-label="连接时长">{connectionDuration(session.connectedAt,nowMs??now)}</dd></div></dl>}
    {actions&&<div className="workspace-peer-actions">{actions}</div>}
  </Card.Root>;
}
export function WorkspaceDuration({session,nowMs}:{session:ActiveSession;nowMs?:number}){
 const now=useDisplayClock(!!session.connectedAt&&nowMs===undefined);
 return <span className="workspace-tab-time"><span>会话已持续</span><code aria-label="连接时长">{connectionDuration(session.connectedAt,nowMs??now)}</code></span>;
}

export function WorkspaceDashboard({session,facts={},transfers,tasks,events,onNavigate,available=true,nowMs}:{session:ActiveSession;facts?:OverviewFacts;transfers:TransferItem[];tasks:OverviewTask[];events:OverviewEvent[];onNavigate:(section:WorkspaceSection)=>void;available?:boolean;nowMs?:number}){
  const scoped=transfers.filter(t=>t.sessionId===session.sessionId);
  const activeTransfers=scoped.filter(t=>['preparing','awaiting_approval','streaming','verifying'].includes(t.status));
  const activeTasks=tasks.filter(t=>['running','awaiting_approval','cancelling','pending','accepted'].includes(t.state));
  const bytes=scoped.reduce((total,t)=>total+Math.max(0,t.transferredBytes),0);
  const allowed=operational(session,available,nowMs);
  const grants=session.capabilities.map(cap=>CAPABILITY_LABELS[cap]);
  const summaries=[
    {label:'通道模式',value:facts.route||facts.transport||'协助连接',detail:facts.routeDetail||'传输通道按实时回执确认'},
    {label:'已确认传输',value:byteLabel(bytes),detail:scoped.length?scoped.length+' 项传输 · '+activeTransfers.length+' 项进行中':'暂无本次传输'},
    {label:'授权权限',value:grants.length+' 项授权',detail:grants.join('、')||'授权待确认'},
    {label:'设备身份',value:facts.fingerprint?'身份已确认':session.knownPeer?'已记住身份':allowed?'会话已确认':'状态待核实',detail:facts.fingerprint?facts.fingerprint:'仅本次授权范围'},
  ];
  const rows=[
    {label:'系统环境',value:[session.peerOs,session.peerArch].filter(Boolean).join(' · ')||facts.platform||'未获取'},
    {label:'授权目录',value:facts.directory||'由对端授权',mono:!!facts.directory},
    {label:'会话时长',value:session.untilDisconnect?'直到断开或撤销':'授权有效期内'},
    {label:'对方设备 ID',value:shortId(session)??'未获取',mono:!!shortId(session)},
  ];
  const eventRows=events.slice(0,20);
  return <div className="workspace-dashboard">
    <Card.Root variant="plain" role="region" aria-label="会话概况" className="workspace-metrics" padding="none" gap="none">
      {summaries.map(item=><div key={item.label} className="workspace-metric"><span>{item.label}</span><strong>{item.value}</strong><AppTooltip content={item.detail}><small>{item.detail}</small></AppTooltip></div>)}
    </Card.Root>
    <div className="workspace-dashboard-columns">
      <Card.Root variant="plain" className="workspace-dashboard-panel" padding="none" gap="none" role="region" aria-label="对端设备与授权范围">
        <Card.Header density="compact" padding="sm" divider className="workspace-panel-heading"><Card.Heading><Card.Title as="h2">对端设备与边界</Card.Title></Card.Heading><Card.Actions><StatusIndicator tone={allowed?'success':'neutral'} label={allowed?'会话已确认':'待确认'}/></Card.Actions></Card.Header>
        <dl className="workspace-boundary-list">{rows.map(row=><div key={row.label}><dt>{row.label}</dt><dd className={row.mono?'font-mono':undefined}>{row.value}</dd></div>)}</dl>
        <Card.Footer padding="sm" className="workspace-panel-actions"><Button variant="secondary" size="md" disabled={!operationAllowed(session,'terminal.read',available,nowMs)} onClick={()=>onNavigate('terminal')}>打开命令行</Button><Button variant="primary" size="md" disabled={!session.capabilities.some(c=>c==='file_read'||c==='file_write')||!allowed} onClick={()=>onNavigate('transfers')}>打开文件传输</Button></Card.Footer>
      </Card.Root>
      <Card.Root variant="plain" className="workspace-dashboard-panel" padding="none" gap="none" role="region" aria-label="当前活动与通道">
        <Card.Header density="compact" padding="sm" divider className="workspace-panel-heading"><Card.Heading><Card.Title as="h2">当前活动与通道</Card.Title></Card.Heading><Card.Actions><Button size="sm" variant="ghost" onClick={()=>onNavigate('tasks')}>任务详情<ArrowRight size={14} aria-hidden="true"/></Button></Card.Actions></Card.Header>
        {!activeTasks.length&&!activeTransfers.length?<div className="workspace-activity-empty"><Activity size={18} aria-hidden="true"/>暂无进行中的任务或传输</div>:<ul className="workspace-activity-list">
          {activeTransfers.map(t=><li key={'transfer:'+t.id}><span className="workspace-activity-icon">{t.direction==='push'?<ArrowUpFromLine size={17}/>:<ArrowDownToLine size={17}/>}</span><div><AppTooltip content={t.targetPath}><strong>{t.targetPath}</strong></AppTooltip><small>{byteLabel(t.transferredBytes)}{t.totalBytes!==null?' / '+byteLabel(t.totalBytes):''}</small></div><StatusIndicator motion={['preparing','streaming','verifying'].includes(t.status)?'pulse':'none'} tone="primary" label={TRANSFER_STATUS_LABELS[t.status]}/></li>)}
          {activeTasks.map(t=><li key={'task:'+t.id}><span className="workspace-activity-icon"><Terminal size={17}/></span><div><AppTooltip content={t.name}><strong>{t.name}</strong></AppTooltip><small>{statusText(t.state)}</small></div><StatusIndicator motion={t.state==='running'?'pulse':'none'} tone={eventTone(t.state)} label={statusText(t.state)}/></li>)}
        </ul>}
        <Card.Footer padding="sm" className="workspace-panel-actions"><Button variant="secondary" size="md" disabled={!allowed} onClick={()=>onNavigate('network')}>管理网络转发</Button></Card.Footer>
      </Card.Root>
    </div>
    <Card.Root variant="outline" role="region" aria-label="本次会话操作" className="workspace-dashboard-panel workspace-session-events" padding="none" gap="none">
      <Card.Header density="compact" padding="sm" divider className="workspace-panel-heading"><Card.Heading><Card.Title as="h2">本次会话操作</Card.Title></Card.Heading><Card.Actions><span className="workspace-panel-count">{eventRows.length} 条</span></Card.Actions></Card.Header>
      {!eventRows.length?<div className="workspace-activity-empty"><Clock3 size={18} aria-hidden="true"/>暂无已确认的操作记录</div>:<ul className="workspace-event-list">{eventRows.map(event=><li key={event.id}><ShieldCheck size={16} aria-hidden="true"/><div><span>{event.title}</span></div><StatusIndicator tone={eventTone(event.status)} label={statusText(event.status)}/>{event.at&&<time className="font-mono" dateTime={event.at}>{timeLabel(event.at)}</time>}</li>)}</ul>}
    </Card.Root>
  </div>;
}
