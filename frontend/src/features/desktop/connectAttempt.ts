import {normalizeDeviceId} from '../../lib/deviceInvite';
import type {AppStateSnapshot} from '../../lib/types';

export type ConnectionCommand = {
  kind:'start'|'fingerprint'|'approval';
  peer:string;
  shared:boolean;
  beforeDirect?:string|null;
  beforeShared?:string|null;
  ownerSession?:string;
  beforeError?:string|null;
  receiptUnknown?:boolean;
};

const peerMatches=(expected:string,peer:string,address?:number)=>{
  const id=normalizeDeviceId(expected).toLowerCase();
  return id===peer.toLowerCase()||(address!==undefined&&id===String(address));
};

/** A desktop connection slot has one attempt at a time. Its newly selected
 * shared-session ID is a local daemon connect receipt, not a generic listing
 * of other sessions. Active direct/host sessions also have exact peer scope.
 * A pending fingerprint confirms submission, never grant activation. */
export function connectionCommandSettled(command:ConnectionCommand,snapshot:AppStateSnapshot){
  if(!snapshot.runtimeConnected)return false;
  const active=snapshot.activeSession;
  const established=active?.state==='active'||active?.state==='paused';
  if(command.kind==='approval'){
    if(established&&active?.role==='host'&&active.sessionId===command.ownerSession&&peerMatches(command.peer,active.peerDeviceId,active.peerPublicAddress))return true;
  }else{
    if(command.shared&&snapshot.preferredSharedSession&&snapshot.preferredSharedSession!==command.beforeShared)return true;
    if(!command.shared&&established&&active?.role==='controller'&&active.sessionId!==command.beforeDirect&&peerMatches(command.peer,active.peerDeviceId,active.peerPublicAddress))return true;
    const pending=snapshot.pendingFingerprint;
    if(command.kind==='start'&&pending&&peerMatches(command.peer,pending.peerDeviceId,pending.peerPublicAddress))return true;
  }
  // A real native terminal rejection or timeout ends this slot; the native
  // diagnostic remains visible, rather than being relabelled as success.
  return !!snapshot.connectionError&&snapshot.connectionError!==command.beforeError&&!snapshot.busy&&!snapshot.sharedConnectPending&&!snapshot.pendingApproval&&!snapshot.pendingFingerprint&&!snapshot.pendingPairing;
}
