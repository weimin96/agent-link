import {render,screen,within} from '@testing-library/react';
import {expect,it,vi} from 'vitest';
import type {ActiveSession,AuditEntry,TransferItem} from '../../lib/types';
import {overviewTransferFacts,WorkspaceDashboard,workspaceEvents} from './WorkspaceOverview';

const session:ActiveSession={role:'controller',sessionId:'current',peerDeviceId:'peer',peerAlias:'合成设备',state:'active',capabilities:['file_read'],expiresAt:new Date(Date.now()+60000).toISOString()};
const transfer:TransferItem={id:'local',sessionId:'current',direction:'pull',status:'streaming',targetPath:'visible.txt',totalBytes:2048,transferredBytes:1024,error:null};
const audit:AuditEntry={eventId:'visible',scope:{session_id:'current',request_id:'request'},actor:'peer',action:'transfer.request',decision:'confirmed',result:'ok',at:new Date().toISOString()};
it('uses only observed current-session transfer paths and actual scoped audit records',()=>{
  const other={...transfer,id:'hidden',sessionId:'other',dataPath:'lan_direct' as const,targetPath:'hidden.txt'};
  expect(overviewTransferFacts('current',[transfer,other])).toEqual({});
  const facts=overviewTransferFacts('current',[{...transfer,dataPath:'relay'},other]);
  expect(facts.route).toBe('中继');
  const events=workspaceEvents('current',[],[audit,{...audit,eventId:'hidden',scope:{session_id:'other',request_id:'other'}},{...audit,eventId:'unattributed',scope:null}]);
  expect(events).toHaveLength(1);
  render(<WorkspaceDashboard session={session} transfers={[transfer,other]} tasks={[]} events={events} facts={facts} onNavigate={vi.fn()}/>);
  expect(within(screen.getByRole('region',{name:'会话概况'})).getByText('1.0 KB')).toBeVisible();
  expect(screen.getByText('visible.txt')).toBeVisible();
  expect(screen.queryByText('hidden.txt')).toBeNull();
  expect(screen.getByText('准备文件传输')).toBeVisible();
  expect(screen.queryByText('局域网直连')).toBeNull();
});
