import {useDisplayClock} from '../desktop/displayClock';
import {sessionState} from '../../lib/sessionReadiness';
import {connectionDuration} from '../../lib/sessionClock';
import {Monitor} from 'lucide-react';
import {Badge} from '@weimin96/wiui';
import {displayDeviceId} from '../../lib/deviceInvite';
import type {ActiveSession} from '../../lib/types';

export function WorkspaceOverview({session,nowMs,label='工程协助概览'}:{session:ActiveSession;nowMs?:number;label?:string}){
  const now=useDisplayClock(!!session.connectedAt&&nowMs===undefined);
  const state=sessionState(session,true,nowMs??now);
  return <section aria-label={label} className="host-connection-summary rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface)] p-4">
    <div className="workspace-peer-icon"><Monitor size={24} strokeWidth={1.75} aria-hidden="true"/></div>
    <dl className="workspace-peer-main"><div><dt className="sr-only">对方设备</dt><dd className="workspace-peer-line"><strong><bdi>{session.peerAlias}</bdi></strong>{session.peerPublicAddress&&<code>{displayDeviceId(String(session.peerPublicAddress))}</code>}<Badge tone={state==='active'?'success':state==='paused'?'warning':'neutral'}>{state==='active'?'协助中':state==='paused'?'已暂停':'状态待确认'}</Badge></dd></div></dl>
    <dl className="workspace-peer-time"><div><dt>连接时长</dt><dd className="font-mono" aria-label="连接时长">{connectionDuration(session.connectedAt,nowMs??now)}</dd></div></dl>
  </section>;
}
