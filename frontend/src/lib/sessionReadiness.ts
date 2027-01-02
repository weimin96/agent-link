import type {ActiveSession,Capability,SessionReadiness,SessionState,SharedCliSession} from './types';

type Operation = 'session.info'|'task.actions'|'task.submit'|'task.list'|'task.history'|'task.observe'|'task.cancel'|
 'file.list'|'file.pull'|'file.push'|'file.push_directory'|'file.pull_directory'|'network.list'|'network.open'|'network.stop'|'browser.read'|'browser.operate'|'browser.close'|
 'computer.operate'|'terminal.open'|'terminal.input'|'terminal.read'|'terminal.close';
export type SessionOperation=Operation;
const legacyGrant:Record<Operation,Capability[]>={
 'session.info':['diagnostics'],'task.actions':['diagnostics'],'task.submit':[],'task.list':[],'task.history':['diagnostics'],
 'task.observe':['diagnostics','predefined_action'],'task.cancel':['predefined_action'],'file.list':['file_read'],'file.pull':['file_read'],'file.push':['file_write'],'file.push_directory':['file_write'],'file.pull_directory':['file_read'],
 'network.list':['network_forward'],'network.open':['network_forward'],'network.stop':['network_forward'],
 'browser.read':['browser'],'browser.operate':['browser'],'browser.close':['browser'],'computer.operate':['computer'],
 'terminal.open':['full_terminal'],'terminal.input':['full_terminal'],'terminal.read':['full_terminal'],'terminal.close':['full_terminal'],
};
const existing=new Set<Operation>(['task.list','task.observe','task.cancel','network.list','network.stop','browser.close','terminal.read','terminal.close']);
const requestable=new Set(['requestable','target_check','approval_required']);
type Authority=Pick<ActiveSession,'state'|'capabilities'|'newOperationsPaused'|'untilDisconnect'|'expiresAt'|'readiness'>;

// The native projection is the authority for request admission. The local
// connection/expiry fences only further restrict it. A target check is NOT
// a grant or proof the action can be executed.
export function sessionState(session:Authority,available=true,now=Date.now()):SessionState{
 if(session.readiness&&session.readiness.state!=='active')return session.readiness.state;
 if(!['active','paused'].includes(session.state))return session.state;
 if(!available)return 'unavailable';
 if(session.expiresAt&&Number.isFinite(Date.parse(session.expiresAt))&&Date.parse(session.expiresAt)<=now)return 'expired';
 return session.state==='paused'||session.newOperationsPaused||session.readiness?.target_admission==='paused'?'paused':'active';
}
export function operational(session:Authority,available=true,now=Date.now()){
 const s=sessionState(session,available,now);return s==='active'||s==='paused';
}
export function operationAllowed(session:Authority,op:Operation,available=true,now=Date.now()){
 const state=sessionState(session,available,now);
 if(state!=='active'&&state!=='paused'||state==='paused'&&!existing.has(op))return false;
 const grants=legacyGrant[op];
 // Only network requests can be negotiated independently of initial capabilities.
 // The target's per-rule consent still controls activation.
 const scopedNetwork=op.startsWith('network.')&&session.readiness!==undefined&&session.readiness!==null;
 if(!scopedNetwork&&(grants.length&&!grants.some(c=>session.capabilities.includes(c))||op==='task.submit'&&!session.capabilities.length))return false;
 if((op==='file.push_directory'||op==='file.pull_directory')&&!session.readiness)return false;
 // Compatibility only for a producer with no projection, never for an
 // unrecognized or omitted operation inside an authoritative projection.
 return session.readiness===undefined||session.readiness!==null&&!!session.readiness.operations&&requestable.has(session.readiness.operations[op]??'unavailable');
}
export function mapSharedSession(session:SharedCliSession,available:boolean):ActiveSession{
 const readiness=parseReadiness(session.readiness);
 const mapped:ActiveSession={sessionId:session.session_id,peerDeviceId:session.target_device_id,peerPublicAddress:session.target_public_address??undefined,peerOs:session.target_os??undefined,peerArch:session.target_arch??undefined,peerAlias:session.target_alias??session.target_fingerprint,
  state:readiness?.state??(available?'active':'unavailable'),role:'controller',capabilities:session.granted_capabilities,untilDisconnect:session.until_disconnect,
  connectedAt:session.connected_at??undefined,expiresAt:session.expires_at??'',rpcQueue:session.rpc_queue,readiness};
 mapped.state=sessionState(mapped,available);mapped.newOperationsPaused=mapped.state==='paused';return mapped;
}
export function parseReadiness(value:SessionReadiness|undefined):SessionReadiness|undefined {
 if(value===undefined)return undefined;
 // A present malformed/forward-incompatible projection is not legacy mode.
 const ok=value&&['active','pending','revoked','expired','unavailable'].includes(value.state)&&
   ['open','paused','unknown'].includes(value.target_admission)&&value.operations&&typeof value.operations==='object'&&!Array.isArray(value.operations);
 return ok?value:{state:'unavailable',target_admission:'unknown',operations:{}};
}

export function eligibleDiagnosticSessions(sessions:SharedCliSession[],enabled:boolean){
 return sessions.filter(s=>operationAllowed(mapSharedSession(s,enabled),'session.info',enabled));
}
