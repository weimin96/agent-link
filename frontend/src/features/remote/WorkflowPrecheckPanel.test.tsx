import {render,screen} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {WorkflowWorkspace} from './WorkflowWorkspace';
import type {WorkflowBudget,WorkflowPlan,WorkflowPrecheck} from '../../lib/types';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
function report(plan:WorkflowPlan,budget?:WorkflowBudget):WorkflowPrecheck{
 return {state:'blocked',session_id:'session',target_device_id:'target',target_fingerprint:'fp',session_expires_at:'2026-12-28T00:00:00Z',plan_id:plan.plan_id,plan_sha256:'digest',checked_at_ms:Date.now(),granted_capabilities:['predefined_action'],required_capabilities:['predefined_action'],missing_capabilities:[],registry_lookup_error:null,steps:plan.steps.map(s=>({...s,registry_state:'registered' as const,required_capability:'predefined_action',capability_granted:true,high_privilege:true,requires_owner_approval:true as const})),budget:{max_actions:budget?.max_actions??null,max_elapsed_seconds:budget?.max_elapsed_seconds??null,steps:plan.steps.length,action_limit_fits:false,declared_wait_seconds:plan.steps.reduce((n,s)=>n+s.wait_seconds,0),elapsed_fit:'unknown'},blockers:[{code:'action_budget_too_small',request_id:null,capability:null}],project_dirty:null,recovery_state:'unknown',estimated_transfer_bytes:null,approval_granted:false,dispatched:false,can_run_without_approval:false,unknowns:['project']};
}
it('prechecks exact draft and dispatch limits without allocating or running, invalidates on edit',async()=>{
 const check=vi.fn(async(plan:WorkflowPlan,budget?:WorkflowBudget)=>report(plan,budget));
 const run=vi.fn(),allocate=vi.fn(async()=>'/fixture/journal');
 const bridge={remotePrecheckWorkflow:check,remoteRunWorkflow:run,remoteAllocateWorkflowJournal:allocate,remoteInspectWorkflow:vi.fn(),remoteActions:async()=>[{name:'build',allow_extra_args:false}]} as unknown as RemoteWorkspaceBridge;
 render(<WorkflowWorkspace sessionId="session" targetDeviceId="target" bridge={bridge} disabled={false}/>);
 const user=userEvent.setup();await user.type(screen.getByLabelText('手册名称'),'构建');await user.click(screen.getByRole('button',{name:'读取已注册动作'}));await user.click(await screen.findByRole('button',{name:'添加步骤'}));await user.click(screen.getByRole('button',{name:'添加步骤'}));
 await user.click(screen.getByText('派发期限与步骤预算（可选）'));await user.type(screen.getByLabelText('最多派发步骤'),'1');await user.type(screen.getByLabelText('派发预算秒数'),'60');
 await user.click(await screen.findByRole('button',{name:'预检查本次草案'}));expect(await screen.findByText(/发现当前计划障碍，未运行/)).toBeInTheDocument();
 expect(check).toHaveBeenCalledWith(expect.objectContaining({plan_id:expect.any(String),title:'构建',steps:expect.any(Array)}),{max_actions:1,max_elapsed_seconds:60});
 expect(screen.getByText(/240 秒（不是实际运行时间）/)).toBeInTheDocument();expect(run).not.toHaveBeenCalled();expect(allocate).not.toHaveBeenCalled();
 await user.clear(screen.getByLabelText('派发预算秒数'));await user.type(screen.getByLabelText('派发预算秒数'),'90');expect(screen.queryByRole('region',{name:'草案预检查结果'})).toBeNull();expect(screen.getByText(/之前结果不再适用/)).toBeInTheDocument();
});
