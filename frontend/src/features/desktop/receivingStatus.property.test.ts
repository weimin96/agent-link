import {expect, it} from 'vitest';
import * as fc from 'fast-check';
import type {AppStateSnapshot, NetworkPolicy} from '../../lib/types';
import {propertyCheck} from '../../test-utils/propertyCheck';
import {disconnectedFacts} from './desktopFacts';
import {classifyReceiving} from './receivingStatus';

const now = Date.parse('2030-01-01T00:00:00Z');
const policy = fc.constantFrom<NetworkPolicy>('auto', 'lan-direct', 'p2p-direct', 'enterprise', 'relay-only');
const activeInvite = fc.record({
  networkPolicy: policy,
  validityMs: fc.integer({min: 1, max: 86_400_000}),
  aliases: fc.constantFrom('temporary', 'long-term', 'both'),
});
const blockers = ['core-disconnected', 'offline-policy', 'relay-unverified', 'no-direct-relay',
  'relay-reconnecting', 'route-not-authoritative', 'no-alias', 'expired', 'deadline-unknown',
  'shared-connect-pending', 'occupied', 'snapshot-unconfirmed', 'observation-failed', 'active-session',
  'pending-approval', 'pending-fingerprint', 'pending-pairing'] as const;

it('property: a receiving indicator fails closed when any required authority is withdrawn', () => {
  fc.assert(fc.property(activeInvite, fc.uniqueArray(fc.constantFrom(...blockers), {maxLength: 3}),
    fc.boolean(), fc.boolean(), ({networkPolicy, validityMs, aliases}, revoked, opening, sharedRelayConnected) => {
      const facts: AppStateSnapshot = {...disconnectedFacts, runtimeConnected: true, relayStatus: 'connected',
        networkPolicy, hostInviteEditable: true, hostShortAvailable: aliases !== 'long-term',
        hostLongAvailable: aliases !== 'temporary', hostInviteExpiresAt: new Date(now + validityMs).toISOString()};
      const options = {nowMs: now, opening, sharedRelayConnected, occupied: false, observed: true, observationFailed: false};
      expect(classifyReceiving(facts, options).state).toBe('connectable');
      for (const revoke of revoked) {
        switch (revoke) {
          case 'core-disconnected': facts.runtimeConnected=false; break;
          case 'offline-policy': facts.networkPolicy='offline'; break;
          case 'relay-unverified': facts.relayStatus='unverified'; break;
          case 'no-direct-relay': facts.relayStatus='disconnected'; break;
          case 'relay-reconnecting': facts.relayStatus='reconnecting'; break;
          case 'route-not-authoritative': facts.hostInviteEditable=false; break;
          case 'no-alias': facts.hostShortAvailable=null; facts.hostLongAvailable=null; break;
          case 'expired': options.nowMs=now+validityMs; break;
          case 'deadline-unknown': facts.hostInviteExpiresAt=undefined; break;
          case 'shared-connect-pending': facts.sharedConnectPending=true; break;
          case 'occupied': options.occupied=true; break;
          case 'snapshot-unconfirmed': options.observed=false; break;
          case 'observation-failed': options.observationFailed=true; break;
          case 'active-session': facts.activeSession={sessionId:'active',peerDeviceId:'peer',peerAlias:'peer',
            state:'active',capabilities:[],expiresAt:new Date(now+validityMs).toISOString()}; break;
          case 'pending-approval': facts.pendingApproval={sessionId:'pending',peerDeviceId:'peer',
            peerAlias:'peer',peerFingerprint:'peer-fp',localFingerprint:'local-fp',directory:'.',
            requestedCapabilities:[],ttlSeconds:60,dataDestination:'fixture'}; break;
          case 'pending-fingerprint': facts.pendingFingerprint={id:'pending',peerDeviceId:'peer',
            peerFingerprint:'peer-fp',localFingerprint:'local-fp',alreadyPinned:false}; break;
          case 'pending-pairing': facts.pendingPairing={routeId:'pending',peerDeviceId:'peer',
            peerFingerprint:'peer-fp',localFingerprint:'local-fp',verificationCode:'fixture',
            expiresAt:new Date(now+validityMs).toISOString()}; break;
        }
      }
      expect(classifyReceiving(facts, options).state === 'connectable').toBe(revoked.length === 0);
    }), propertyCheck(180));
});
