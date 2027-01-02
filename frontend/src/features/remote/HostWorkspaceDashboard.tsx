import {useEffect,useState} from 'react';
import {ArrowRight,Check,Clock3,ShieldCheck} from 'lucide-react';
import {Card,StatusIndicator} from '@weimin96/wiui';
import {Button} from '../../components/ui';
import {displayPath} from '../../lib/displayPath';
import {sessionState} from '../../lib/sessionReadiness';
import {CAPABILITY_LABELS,type ActiveSession,type IncomingOperation,type IncomingOutcome} from '../../lib/types';
import {isWindowVisible,subscribeWindowActivity} from '../../lib/windowActivity';
import {incomingActionLabels,incomingOutcomeLabels,incomingRows,incomingDetail,type IncomingRow} from '../shared/incomingHistoryModel';
import './workspace-overview.css';
import './host-workspace.css';

type ReadIncoming=()=>Promise<IncomingOperation[]>;
type Props={session:ActiveSession;directory?:string|null;connected:boolean;read?:ReadIncoming;onViewHistory?:()=>void};
const outcomeTones={confirmed:'success',accepted:'neutral',dispatched:'primary',cancelled:'neutral',rejected:'danger',failed:'danger',unconfirmed:'warning'} as const satisfies Record<IncomingOutcome,string>;
const receiptDate=new Intl.DateTimeFormat('zh-CN',{month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hour12:false});
const expiryDate=new Intl.DateTimeFormat('zh-CN',{year:'numeric',month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hour12:false});

function RecentOperations({sessionId,peerId,read}:{sessionId:string;peerId:string;read:ReadIncoming}){
  const [view,setView]=useState<{source:ReadIncoming;rows:IncomingRow[]|null;error:boolean}|null>(null);
  useEffect(()=>{
    let alive=true,busy=false,visibilityEpoch=0,pendingWake=false,timer:number|undefined;
    const refresh=async()=>{
      if(!alive||busy||!isWindowVisible())return;
      busy=true;
      const epoch=visibilityEpoch;
      const current=()=>alive&&epoch===visibilityEpoch&&isWindowVisible();
      try{
        const records=await read();
        if(current()){
          const rows=incomingRows(records.filter(r=>r.session_id===sessionId&&r.peer_device_id===peerId),new Date());
          setView({source:read,rows,error:false});
        }
      }catch{
        if(current())setView(previous=>({source:read,rows:previous?.source===read?previous.rows:null,error:true}));
      }finally{
        busy=false;
        if(alive&&isWindowVisible()){
          if(pendingWake){pendingWake=false;void refresh();}
          else timer=window.setTimeout(refresh,5000);
        }
      }
    };
    const unsubscribe=subscribeWindowActivity(activity=>{
      if(activity==='visible')return;
      window.clearTimeout(timer);
      if(activity==='hidden'){++visibilityEpoch;pendingWake=false;return;}
      if(busy)pendingWake=true;else void refresh();
    });
    void refresh();
    return()=>{alive=false;window.clearTimeout(timer);unsubscribe();};
  },[sessionId,peerId,read]);
  const observation=view?.source===read?view:null;
  const rows=observation?.rows;
  if(!rows||!rows.length){
    const message=observation?.error?'操作记录暂时无法读取':rows?'本次会话暂无操作记录':'正在读取操作记录…';
    return <div className="workspace-activity-empty" role="status"><Clock3 size={17} aria-hidden="true"/>{message}</div>;
  }
  return <>
    {observation?.error&&<p className="host-receipt-warning" role="status">未能刷新，显示上次读取的记录</p>}
    <ul className="workspace-event-list host-event-list" aria-label="最近的对方操作">{rows.slice(0,6).map(row=><li key={row.event_id}>
      <div className="host-event-content"><span>{incomingActionLabels[row.action]}</span>{incomingDetail(row)&&<small>{incomingDetail(row)}</small>}</div>
      <StatusIndicator tone={outcomeTones[row.outcome]} label={incomingOutcomeLabels[row.outcome]}/>
      <time dateTime={row.at}>{receiptDate.format(row.timestamp)}</time>
    </li>)}</ul>
  </>;
}

export function HostWorkspaceDashboard({session,directory,connected,read,onViewHistory}:Props){
  if(session.role!=='host')return null;
  const state=sessionState(session,connected);
  const admission=state==='paused'?'已暂停':state==='active'&&session.readiness?.target_admission!=='unknown'?'可申请':
    state==='expired'?'授权已到期':state==='revoked'?'授权已撤销':'待确认';
  const expires=Date.parse(session.expiresAt);
  const validity=session.untilDisconnect?'直到断开或撤销':Number.isFinite(expires)?expiryDate.format(expires):'未读取';
  const granted=[...new Set(session.capabilities)];
  const fileScope=granted.includes('file_read')||granted.includes('file_write');
  const identityPresent=!!session.sessionId&&!!session.peerDeviceId;
  return <section aria-label="被协助端会话概况" className="workspace-dashboard host-dashboard">
    <div className="workspace-dashboard-columns host-dashboard-columns">
      <Card.Root variant="plain" padding="none" gap="none" role="region" aria-label="授权范围" className="workspace-dashboard-panel">
        <Card.Header density="compact" padding="sm" divider className="workspace-panel-heading"><Card.Heading><Card.Title as="h2">授权范围</Card.Title></Card.Heading></Card.Header>
        <dl className="workspace-boundary-list host-boundaries">
          <div><dt>新操作</dt><dd><StatusIndicator tone={admission==='可申请'?'success':admission==='已暂停'?'warning':'neutral'} label={admission}/></dd></div>
          <div><dt>授权有效期</dt><dd>{validity}</dd></div>
          {fileScope&&<div><dt>文件传输目录</dt><dd className={directory?'font-mono':undefined}>{directory?displayPath(directory):'未读取'}</dd></div>}
        </dl>
      </Card.Root>
      <Card.Root variant="plain" padding="none" gap="none" role="region" aria-label="本次权限" className="workspace-dashboard-panel">
        <Card.Header density="compact" padding="sm" divider className="workspace-panel-heading"><Card.Heading><Card.Title as="h2">本次权限</Card.Title></Card.Heading><Card.Actions><span className="workspace-panel-count">{granted.length} 项</span></Card.Actions></Card.Header>
        {granted.length?<ul className="host-capabilities">{granted.map(cap=><li key={cap}><Check size={15} aria-hidden="true"/>{CAPABILITY_LABELS[cap]}</li>)}</ul>:
          <div className="workspace-activity-empty"><ShieldCheck size={17} aria-hidden="true"/>未授予操作权限</div>}
      </Card.Root>
    </div>
    <Card.Root variant="outline" padding="none" gap="none" role="region" aria-label="对方最近操作" className="workspace-dashboard-panel">
      <Card.Header density="compact" padding="sm" divider className="workspace-panel-heading"><Card.Heading><Card.Title as="h2">对方最近操作</Card.Title></Card.Heading>
        <Card.Actions><span className="workspace-panel-count">近 7 天</span>{onViewHistory&&<Button size="sm" variant="ghost" onClick={onViewHistory}>全部记录<ArrowRight size={14} aria-hidden="true"/></Button>}</Card.Actions>
      </Card.Header>
      {!connected||!read||!identityPresent?<div className="workspace-activity-empty">{!connected?'桌面核心未连接':!read?'当前客户端不支持操作记录':'未取得会话身份'}</div>:
        <RecentOperations key={JSON.stringify([session.sessionId,session.peerDeviceId])} sessionId={session.sessionId} peerId={session.peerDeviceId} read={read}/>}
    </Card.Root>
  </section>;
}
