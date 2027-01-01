import type {AppStateSnapshot,RelayStatus} from '../../lib/types';

type ReceivingState='connectable'|'closed'|'offline'|'connecting';
export type ReceivingIndicator={state:ReceivingState;label:'可连接'|'未开放'|'离线'|'连接中';tooltip:string};
type Facts=Pick<AppStateSnapshot,'runtimeConnected'|'networkPolicy'|'relayStatus'|'hostInviteEditable'|'hostShortAvailable'|'hostLongAvailable'|'hostInviteExpiresAt'|'activeSession'|'pendingApproval'|'pendingFingerprint'|'pendingPairing'|'sharedConnectPending'>;
type Options={observed?:boolean;observationFailed?:boolean;occupied?:boolean;opening?:boolean;sharedRelayConnected?:boolean;nowMs:number};

const labels={connectable:'可连接',closed:'未开放',offline:'离线',connecting:'连接中'} as const;
const networkDescriptions:Record<RelayStatus,string>={
  connected:'中继连接已核验',disconnected:'尚未连接中继',offline:'当前处于离线策略',
  reconnecting:'中继正在重新连接',policy_blocked:'网络策略阻止中继连接',unverified:'中继协议未核验',
};

/** Receiving authority belongs to the direct desktop registration, not
 * an outgoing connection, a public address, or the contents of a saved code. */
export function classifyReceiving(facts:Facts,{observed=true,observationFailed=false,occupied=false,opening=false,sharedRelayConnected=false,nowMs}:Options):ReceivingIndicator{
  const network=networkDescriptions[facts.relayStatus]??'中继状态未确认';
  const transport=sharedRelayConnected&&facts.relayStatus!=='connected'?network+'；已有共享通信通道':network;
  const result=(state:ReceivingState,reason:string):ReceivingIndicator=>({state,label:labels[state],tooltip:reason+' · '+transport});
  if(!observed&&!observationFailed)return result('connecting','正在连接桌面核心');
  if(!facts.runtimeConnected)return result('offline','未连接桌面核心');
  if(facts.networkPolicy==='offline'||facts.relayStatus==='offline'||facts.relayStatus==='policy_blocked')
    return result('offline','当前网络策略不允许接收协助');
  if(observationFailed)return result('connecting','正在重新核实本机接收状态');
  if(facts.relayStatus==='reconnecting')return result('connecting','等待中继恢复');
  // LAN/P2P are data-plane policies. The current desktop still requires
  // an authoritative rendezvous registration for incoming requests.
  if(facts.relayStatus!=='connected')return sharedRelayConnected
    ?result('closed','共享通信仍在进行；本机接收通道未开放')
    :result('offline','当前接收通道不可用');
  if(occupied||facts.activeSession||facts.pendingApproval||facts.pendingFingerprint||facts.pendingPairing||facts.sharedConnectPending)
    return result('closed','当前正处理协助，未开放新的接收');
  const deadline=facts.hostInviteExpiresAt?Date.parse(facts.hostInviteExpiresAt):NaN;
  const short=facts.hostShortAvailable===true,long=facts.hostLongAvailable===true;
  if(facts.hostInviteEditable===true&&Number.isFinite(deadline)&&deadline>nowMs&&(short||long))
    return result('connectable',short&&long?'临时及长期协助码可用':short?'临时协助码可用':'长期协助码可用');
  if(opening)return result('connecting','等待接收状态确认');
  if((facts.hostInviteEditable===true&&!Number.isFinite(deadline))||
      (facts.hostLongAvailable==null&&facts.hostShortAvailable==null))
    return result('closed','接收状态尚未确认');
  return result('closed','当前无可接收连接的有效协助码');
}
