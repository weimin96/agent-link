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
