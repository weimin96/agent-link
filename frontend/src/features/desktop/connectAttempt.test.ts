import {describe,it,expect} from 'vitest';
import {connectionCommandSettled,type ConnectionCommand} from './connectAttempt';
import {disconnectedFacts} from './desktopFacts';
import type {AppStateSnapshot,ActiveSession} from '../../lib/types';
const base:AppStateSnapshot={...disconnectedFacts,runtimeConnected:true,busy:true};
const active:ActiveSession={role:'controller',sessionId:'fresh',peerDeviceId:'peer',peerPublicAddress:123456789,peerAlias:'测试',state:'active',expiresAt:new Date(Date.now()+60000).toISOString(),capabilities:[]};
describe('connection command receipt',()=>{
  it('correlates a numeric peer and a fresh direct session, not an older or unrelated session',()=>{
    const command:ConnectionCommand={kind:'start',peer:'123 456 789',shared:false,beforeDirect:'old'};
    expect(connectionCommandSettled(command,{...base,activeSession:{...active,sessionId:'old'}})).toBe(false);
    expect(connectionCommandSettled(command,{...base,activeSession:{...active,peerPublicAddress:777777777}})).toBe(false);
    expect(connectionCommandSettled(command,{...base,activeSession:{...active,state:'revoked'}})).toBe(false);
    expect(connectionCommandSettled(command,{...base,activeSession:active})).toBe(true);
  });
  it('does not treat an owner decision or unrelated shared session as confirmed grant',()=>{
    const command:ConnectionCommand={kind:'approval',peer:'peer',ownerSession:'exact',shared:false};
    expect(connectionCommandSettled(command,{...base,preferredSharedSession:'unrelated'})).toBe(false);
    expect(connectionCommandSettled(command,{...base,activeSession:{...active,role:'host',sessionId:'unrelated'}})).toBe(false);
    expect(connectionCommandSettled(command,{...base,activeSession:{...active,role:'host',sessionId:'exact'}})).toBe(true);
    const shared:ConnectionCommand={kind:'fingerprint',peer:'peer',shared:true,beforeShared:'older'};
    expect(connectionCommandSettled(shared,{...base,preferredSharedSession:'older'})).toBe(false);
    expect(connectionCommandSettled(shared,{...base,preferredSharedSession:'new-exact-daemon-receipt'})).toBe(true);
    expect(connectionCommandSettled(shared,{...base,connectionError:'TIMEOUT',busy:true})).toBe(false);
    expect(connectionCommandSettled({...shared,beforeError:'TIMEOUT'},{...base,connectionError:'TIMEOUT',busy:false})).toBe(false);
    expect(connectionCommandSettled(shared,{...base,connectionError:'TIMEOUT',busy:false})).toBe(true);
  });
});
