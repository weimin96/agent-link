import {describe,expect,it} from 'vitest';
import {classifyReceiving} from './receivingStatus';
import {disconnectedFacts} from './desktopFacts';
import type {AppStateSnapshot} from '../../lib/types';

const now=Date.parse('2027-01-01T10:00:00Z');
const current:AppStateSnapshot={...disconnectedFacts,runtimeConnected:true,networkPolicy:'auto',relayStatus:'connected',
  hostInviteEditable:true,hostShortAvailable:true,hostLongAvailable:false,hostInviteExpiresAt:new Date(now+1000).toISOString()};
const observe=(change:Partial<AppStateSnapshot>={},options:Partial<Parameters<typeof classifyReceiving>[1]>={})=>classifyReceiving({...current,...change},{nowMs:now,...options});

describe('receiving status from actual registered invitation authority',()=>{
  it('waits for the exact ready route, not merely an online transport or a saved code',()=>{
    expect(observe().label).toBe('可连接');
    expect(observe({hostShortAvailable:false,hostLongAvailable:true}).label).toBe('可连接');
    expect(observe({hostShortAvailable:false,hostLongAvailable:false}).label).toBe('未开放');
    expect(observe({hostInviteEditable:false}).label).toBe('未开放');
    expect(observe({hostInviteExpiresAt:undefined}).label).toBe('未开放');
    expect(observe({hostShortAvailable:undefined,hostLongAvailable:undefined}).label).toBe('未开放');
    expect(observe({hostInviteExpiresAt:'unparseable'}).label).toBe('未开放');
    expect(observe({}, {observationFailed:true}).label).toBe('连接中');
  });
  it('expires at the registered route deadline for both alias kinds, accepts a later renewed observation',()=>{
    expect(observe({}, {nowMs:now+999}).label).toBe('可连接');
    expect(observe({}, {nowMs:now+1000}).label).toBe('未开放');
    expect(observe({hostShortAvailable:false,hostLongAvailable:true},{nowMs:now+1000}).label).toBe('未开放');
    expect(observe({hostShortAvailable:false,hostLongAvailable:true,hostInviteExpiresAt:new Date(now+2000).toISOString()},{nowMs:now+1000}).label).toBe('可连接');
  });
  it('shows actual offline/recovery states without mistaking shared traffic or a LAN policy for receiving authority',()=>{
    expect(observe({runtimeConnected:false},{observed:false}).label).toBe('连接中');
    expect(observe({runtimeConnected:false}).label).toBe('离线');
    expect(observe({networkPolicy:'offline'}).label).toBe('离线');
    expect(observe({relayStatus:'policy_blocked'}).label).toBe('离线');
    expect(observe({relayStatus:'unverified'}).label).toBe('离线');
    expect(observe({relayStatus:'reconnecting'}).label).toBe('连接中');
    expect(observe({networkPolicy:'lan-direct',relayStatus:'disconnected'},{sharedRelayConnected:true}).label).toBe('未开放');
    expect(observe({networkPolicy:'lan-direct'}).label).toBe('可连接');
    expect(observe({hostInviteEditable:false},{opening:true}).label).toBe('连接中');
  });
  it('does not advertise a new receiver when a current operation occupies the local slot',()=>{
    expect(observe({}, {occupied:true}).label).toBe('未开放');
    expect(observe({sharedConnectPending:true}).label).toBe('未开放');
    expect(observe({activeSession:{sessionId:'owned',peerDeviceId:'peer',peerAlias:'peer',role:'host',state:'active',capabilities:[],expiresAt:new Date(now+2000).toISOString()}}).label).toBe('未开放');
  });
});
