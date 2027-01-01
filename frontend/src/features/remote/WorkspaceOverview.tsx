import {useDisplayClock} from '../desktop/displayClock';
import {connectionDuration} from '../../lib/sessionClock';
import type {ActiveSession} from '../../lib/types';

export function WorkspaceOverview({session,nowMs,label='工程协助概览'}:{session:ActiveSession;nowMs?:number;label?:string}){
  const now=useDisplayClock(!!session.connectedAt&&nowMs===undefined);
  return <section aria-label={label} className="host-connection-summary rounded-lg border border-[var(--border-default)] bg-[var(--bg-surface)] p-4">
    <dl>
      <div><dt>对方设备</dt><dd className="host-connection-peer"><bdi>{session.peerAlias}</bdi></dd></div>
      <div><dt>连接时长</dt><dd className="font-mono" aria-label="连接时长">{connectionDuration(session.connectedAt,nowMs??now)}</dd></div>
    </dl>
  </section>;
}
