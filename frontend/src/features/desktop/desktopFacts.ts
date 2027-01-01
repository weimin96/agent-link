import type {AppStateSnapshot} from '../../lib/types';

/** Before the first authoritative observation, no device, connection,
 * approval or network authority is available. */
export const disconnectedFacts: AppStateSnapshot = {
  runtimeConnected: false, deviceId: null, localFingerprint: null,
  networkPolicy: 'offline', relayUrl: '未连接', relayStatus: 'disconnected',
  activeSession: null, pendingApproval: null, pendingFingerprint: null, pendingPairing:null,
  tasks: [], transfers: [], auditEvents: [],
  enterpriseLocked: false, enterpriseLockReason: '',
};
