import {act,render,screen,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import type {EnvironmentBaselineSummary,SharedCliApi,SharedCliSession,SharedWorkspaceOperation,MultiDeviceSelection} from '../../lib/types';
import {MultiDeviceCompare} from './MultiDeviceCompare';
import {eligibleDiagnosticSessions} from '../../lib/sessionReadiness';

const session=(n:string):SharedCliSession=>({session_id:'session-'+n,target_device_id:'device-'+n,target_fingerprint:'fp-'+n,transport_mode:'wss',granted_capabilities:['diagnostics']});
const baseline=(n:string):EnvironmentBaselineSummary=>({id:'baseline-'+n,session_id:'session-'+n,target_device_id:'device-'+n,target_fingerprint:'fp-'+n,project_scope_id:'scope-'+n,project_session_only:false,request:{probe_tools:true,include_project:true},collected_at:'2026-08-01T00:00:00Z',saved_at:'2026-08-01T00:00:01Z'});
const a=session('a'),b=session('b'),c=session('c');
const rows=[baseline('a'),baseline('b'),{...baseline('b'),id:'foreign',session_id:'expired-session'},{...baseline('c'),request:{probe_tools:false,include_project:true}}];
const p={sessions:[a,b,c],referenceSessionId:a.session_id,deviceLabels:{'device-a':'开发机','device-b':'故障机','device-c':'其他设备'}};
function result(selection:MultiDeviceSelection){
 const evidence=(base:string,sid:string)=>({session_id:sid,baseline_id:base,device_id:rows.find(r=>r.id===base)?.target_device_id,observed_at:'2026-08-01T00:00:00Z'});
 return {reference:evidence(selection.reference.baseline_id,selection.reference.session_id),candidates:selection.candidates.map(c=>({candidate:evidence(c.baseline_id,c.session_id),differences:[{item:'tool.node',left:'22',right:'18'}],inconclusive_facts:[],hypotheses:[]})),cause_established:false};
}
it('compares only explicitly selected approved snapshots from distinct live sessions, with matching collection scope',async()=>{
 const workspace=vi.fn(async(_sid:string,op:SharedWorkspaceOperation)=>op.operation==='environment_baseline'&&op.body.kind==='compare_devices'?result(op.body.selection):op.operation==='environment_baseline'&&op.body.kind==='list'?rows:undefined);
 const api={workspace} as unknown as SharedCliApi;
 render(<MultiDeviceCompare api={api} {...p}/>);
 const user=userEvent.setup();await user.click(screen.getByText('多设备环境对比'));await user.click(screen.getByRole('button',{name:'读取已批准基线'}));
 expect(workspace).toHaveBeenCalledExactlyOnceWith(a.session_id,{operation:'environment_baseline',body:{kind:'list'}});
 await user.selectOptions(await screen.findByLabelText('参考设备基线'),'baseline-a');
 expect(screen.getAllByRole('checkbox')).toHaveLength(1);
 expect(screen.queryByRole('button',{name:'核对所选设备'})).toBeNull();
 await user.click(screen.getByRole('checkbox',{name:/故障机/}));await user.click(screen.getByRole('button',{name:'核对所选设备'}));
 expect(workspace).toHaveBeenLastCalledWith(a.session_id,{operation:'environment_baseline',body:{kind:'compare_devices',selection:{reference:{session_id:a.session_id,baseline_id:'baseline-a'},candidates:[{session_id:b.session_id,baseline_id:'baseline-b'}]}}});
 const panel=await screen.findByRole('region',{name:'设备差异核实结果'});expect(panel).toHaveTextContent('1 项观察差异');expect(within(panel).getByText(/不代表故障原因已确认/)).toBeVisible();
});
it('withdraws expired or paused sessions and drops their receipt after the selected identity changes',async()=>{
 const unavailable={...b,readiness:{state:'revoked',target_admission:'unknown',operations:{}}} as SharedCliSession;
 expect(eligibleDiagnosticSessions([a,unavailable],true)).toEqual([a]);expect(eligibleDiagnosticSessions([a,b],false)).toHaveLength(0);
 let done!:(r:unknown)=>void;
 const workspace=vi.fn(async(_sid:string,op:SharedWorkspaceOperation)=>{
  if(op.operation==='environment_baseline'&&op.body.kind==='list')return rows;
  return new Promise(resolve=>{done=resolve;});
 });
 const api={workspace} as unknown as SharedCliApi;
 const view=render(<MultiDeviceCompare api={api} {...p}/>);const user=userEvent.setup();
 await user.click(screen.getByText('多设备环境对比'));await user.click(screen.getByRole('button',{name:'读取已批准基线'}));await user.selectOptions(await screen.findByLabelText('参考设备基线'),'baseline-a');await user.click(screen.getByRole('checkbox',{name:/故障机/}));await user.click(screen.getByRole('button',{name:'核对所选设备'}));
 view.rerender(<MultiDeviceCompare api={api} {...p} sessions={[a,c]}/>);
 await act(async()=>done(result({reference:{session_id:a.session_id,baseline_id:'baseline-a'},candidates:[{session_id:b.session_id,baseline_id:'baseline-b'}]})));
 expect(screen.queryByRole('region',{name:'设备差异核实结果'})).toBeNull();
});
