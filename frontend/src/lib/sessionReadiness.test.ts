import {expect,it} from 'vitest';
import {mapSharedSession,operationAllowed,parseReadiness,sessionState} from './sessionReadiness';
import type {SessionReadiness,SharedCliSession} from './types';
const row:SharedCliSession={session_id:'s',target_device_id:'d',target_fingerprint:'f',transport_mode:'wss',granted_capabilities:['network_forward','diagnostics','predefined_action','file_read','full_terminal']};
const paused:SessionReadiness={state:'active',target_admission:'paused',operations:{'network.open':'paused','network.stop':'requestable','network.list':'requestable','task.submit':'paused','task.list':'requestable','task.observe':'target_check','task.cancel':'target_check','terminal.close':'target_check','terminal.input':'paused'}};
it('uses the same native decisions in offline, paused and legacy sessions',()=>{
 const session=mapSharedSession({...row,readiness:paused},true);
 expect(session.state).toBe('paused');
 for(const op of ['network.open','task.submit','terminal.input'] as const)expect(operationAllowed(session,op)).toBe(false);
 for(const op of ['network.list','network.stop','task.list','task.observe','task.cancel','terminal.close'] as const)expect(operationAllowed(session,op)).toBe(true);
 expect(operationAllowed(session,'network.stop',false)).toBe(false);
 expect(operationAllowed(session,'file.list')).toBe(false); // no projection entry, no fallback
 const offline=mapSharedSession(row,false);expect(offline.state).toBe('unavailable');expect(operationAllowed(offline,'network.open')).toBe(false);
 expect(operationAllowed(mapSharedSession(row,true),'network.open')).toBe(true);
 const expired=mapSharedSession({...row,readiness:{...paused,state:'expired'}},true);expect(sessionState(expired)).toBe('expired');
 expect(operationAllowed(expired,'network.stop')).toBe(false);
 expect(parseReadiness({state:'active',target_admission:'unknown'} as SessionReadiness)?.state).toBe('unavailable');
});

it('allows only negotiated post-connect network approval without initial grants',()=>{
 const base={...row,granted_capabilities:['diagnostics'] as SharedCliSession['granted_capabilities']};
 const review:SessionReadiness={state:'active',target_admission:'open',operations:{'network.open':'approval_required','network.list':'requestable','network.stop':'requestable'}};
 const active=mapSharedSession({...base,readiness:review},true);
 expect(active.capabilities).not.toContain('network_forward');
 for(const op of ['network.open','network.list','network.stop'] as const)expect(operationAllowed(active,op)).toBe(true);
 expect(operationAllowed(active,'network.open',false)).toBe(false);
 expect(operationAllowed(mapSharedSession(base,true),'network.open')).toBe(false);
 expect(operationAllowed(mapSharedSession({...base,readiness:{...review,operations:{}}},true),'network.open')).toBe(false);
 const waiting=mapSharedSession({...base,readiness:{...review,target_admission:'paused',operations:{...review.operations,'network.open':'paused'}}},true);
 expect(operationAllowed(waiting,'network.open')).toBe(false);
 expect(operationAllowed(waiting,'network.stop')).toBe(true);
});

it('requires affirmative directory transfer negotiation as well as the same file grant and live operation permission',()=>{
 const available:SessionReadiness={state:'active',target_admission:'open',operations:{'file.push':'target_check','file.pull':'target_check','file.push_directory':'target_check','file.pull_directory':'target_check'}};
 const both:SharedCliSession={...row,granted_capabilities:['file_read','file_write']};
 for(const op of ['file.push_directory','file.pull_directory'] as const){
   expect(operationAllowed(mapSharedSession(both,true),op)).toBe(false);
   expect(operationAllowed(mapSharedSession({...both,readiness:{...available,operations:{'file.push':'target_check','file.pull':'target_check'}}},true),op)).toBe(false);
   expect(operationAllowed(mapSharedSession({...both,readiness:available},true),op)).toBe(true);
   expect(operationAllowed(mapSharedSession({...both,readiness:{...available,target_admission:'paused'}},true),op)).toBe(false);
   expect(operationAllowed(mapSharedSession({...both,granted_capabilities:['diagnostics'],readiness:available},true),op)).toBe(false);
   expect(operationAllowed(mapSharedSession({...both,readiness:available},false),op)).toBe(false);
 }
});

it('preserves the public address from daemon session summaries without replacing identity',()=>{
 const mapped=mapSharedSession({...row,target_public_address:123456789,target_os:'windows',target_arch:'x86_64'},true);
 expect(mapped.peerPublicAddress).toBe(123456789);
 expect(mapped.peerOs).toBe('windows');
 expect(mapped.peerArch).toBe('x86_64');
 expect(mapped.peerDeviceId).toBe(row.target_device_id);
});
