import {render,screen,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {EngineeringProduct} from './EngineeringProduct';
import {SupportPackagePanel} from './SupportPackagePanel';
import type {EnvironmentBaselineOperation,EnvironmentBaselineSummary,ChangeStatus,HealthReport,CandidateReport,EnvironmentObservedValidation,SupportPreview} from '../../lib/types';

const request={probe_tools:true,include_project:true,loopback_ports:[8080]};
const ref:EnvironmentBaselineSummary={id:'before',target_device_id:'device',target_fingerprint:'fp',session_id:'session',request,collected_at:'2026-12-27T00:00:00Z',saved_at:'2026-12-27T00:00:01Z',project_scope_id:'scope',project_session_only:false};
const current={...ref,id:'current',collected_at:'2026-12-27T01:00:00Z',saved_at:'2026-12-27T01:00:01Z'};
const proof={request_id:'check-request',action_name:'check',approval_confirmed:true,process_started_at:'2026-12-27T00:15:00Z',terminal_recorded_at:'2026-12-27T00:15:01Z',state_matches_persisted:true,successful_exit:true,saved_output_bytes:0,output_truncated:false};
const selection={before:'before',after:'current',task_id:'check-task',request_id:proof.request_id,action_name:proof.action_name};
const observed:EnvironmentObservedValidation={session_id:'session',validation_task:{task_id:'check-task',state:'succeeded',exit_code:0,evidence:proof},observations:{before:ref,after:current,observed_differences:[],hypotheses:[]},conclusion:'checked_action_succeeded_cause_not_established'};
const health:HealthReport={version:1,current,reference:ref,rows:[{item:'tool.node',basis:'version_probe',assessment:'matches_reference',reference:'22.0',current:'22.0'},{item:'database',basis:'no_application_protocol_probe',assessment:'unknown',reference:null,current:null}],actual_checks:[observed],observed_differences:[],hypotheses:[],available_checks:null,cause_established:false};
const a:ChangeStatus={change_id:'a',review_sha256:'review-a',plan_sha256:'plan-a',base_commit:'base',baseline_scope_id:'scope',file_count:1,state:'prepared',validation_actions:['check'],completed_validations:[]},b={...a,change_id:'b',review_sha256:'review-b',file_count:2},c={...a,change_id:'foreign',baseline_scope_id:'other'};
const candidates:CandidateReport={version:1,session_id:'session',baseline:current,same_action_names:true,observations:[a,b].map(status=>({current_change:status,checks:[{action_name:'check',state:'not_verified',stage_proof:null,task:null}],current_definition_verified:0,historical_definition_verified:0,planned_checks:1})),dependency_changes_known:false,configuration_changes_known:false,cause_established:false};
const digest='a'.repeat(64);
const taskLinks={sessionId:'session',tasks:[{taskId:'check-task',sessionId:'session',requestId:proof.request_id,actionName:proof.action_name,state:'succeeded'},{taskId:'old-task',sessionId:'foreign',requestId:'old',actionName:'check',state:'succeeded'}],open:vi.fn()};
const display=(v:unknown)=>JSON.stringify(v),labelItem=(v:string)=>v;
it('binds health, candidate evidence and support scope to selected current baseline, never dispatches or auto-saves',async()=>{
 const operation=vi.fn(async(op:EnvironmentBaselineOperation)=>{
  if(op.kind==='engineering_health')return health;
  if(op.kind==='compare_candidates')return candidates;
  if(op.kind==='support_package'){
   const p:SupportPreview={package:{schema_version:1,content_sha256:digest,content:{created_at:'2026-12-27T00:10:00Z',snapshots:[{role:'current',snapshot:{}}],health:op.selection.health?{}:null,candidates:op.selection.candidates?{}:null,repair:null,redacted_log_excerpts_requested:op.selection.include_redacted_log_excerpts,redacted_log_excerpts:[],unresolved:['application protocol'],cause_established:false}},expires_at:new Date(Date.now()+300000).toISOString()};
   return p;
  }
  throw Error('unrequested operation')
 });
 const review=vi.fn(),save=vi.fn(async()=>({saved:true as const,content_sha256:digest,path:'/fixture/support.json'})),pick=vi.fn(async()=>'/fixture/support.json');
 render(<EngineeringProduct bridge={{remoteEnvironmentBaseline:operation,remoteExportEngineeringSupport:save,pickLocalPath:pick}} baselines={[current,ref,{...ref,id:'old',session_id:'foreign'}]} sessionId="session" deviceId="device" disabled={false} taskLinks={taskLinks} changes={[a,b,c]} repair={null} display={display} labelItem={labelItem} onReviewCandidate={review}/>);
 const user=userEvent.setup();await user.selectOptions(screen.getByLabelText('工程当前基线'),'current');
 await user.click(screen.getByText('工程健康检查',{exact:true}));await user.selectOptions(screen.getByLabelText('健康参考基线'),'before');
 await user.click(screen.getByText('选择健康检查范围'));await user.click(screen.getByRole('checkbox',{name:'node'}));await user.click(screen.getByRole('checkbox',{name:'npm'}));await user.click(screen.getByRole('checkbox',{name:'dist 产物存在'}));
 await user.click(screen.getByText('选用实际检查任务（最多4项）'));await user.click(screen.getByRole('checkbox',{name:/check · 成功/}));
 await user.click(screen.getByRole('button',{name:'核对工程健康报告'}));
 expect(operation).toHaveBeenLastCalledWith({kind:'engineering_health',session_id:'session',selection:{current:'current',reference:'before',profile:{runtime_tools:['node'],lockfiles:['npm'],required:[{kind:'artifact_present',artifact:'dist'}]},checks:[selection]}});
 const healthResult=await screen.findByRole('region',{name:'工程健康检查结果'});expect(within(healthResult).getByText(/数据库及应用协议健康必须另行验证/)).toBeInTheDocument();
 await user.click(screen.getByText('候选修复方案对比',{exact:true}));
 await user.click(screen.getByRole('checkbox',{name:/候选 1 · 1 个文件/}));await user.click(screen.getByRole('checkbox',{name:/候选 2 · 2 个文件/}));
 expect(screen.queryByRole('checkbox',{name:/候选 3/})).toBeNull();
 await user.click(screen.getByRole('button',{name:'比较候选方案证据'}));
 expect(operation).toHaveBeenLastCalledWith({kind:'compare_candidates',session_id:'session',selection:{baseline_id:'current',candidates:[{change_id:'a',review_sha256:'review-a'},{change_id:'b',review_sha256:'review-b'}]}});
 await user.selectOptions(await screen.findByLabelText('进一步审阅候选'),'b');await user.click(screen.getByRole('button',{name:'前往变更审阅（不应用）'}));expect(review).toHaveBeenCalledExactlyOnceWith(b);
 await user.click(screen.getByText('导出工程诊断包',{exact:true}));
 await user.click(screen.getByRole('checkbox',{name:/已核对的健康检查报告/}));await user.click(screen.getByRole('checkbox',{name:/候选比较报告/}));await user.click(screen.getByRole('checkbox',{name:/脱敏日志片段/}));
 expect(screen.getByText(/即使日志已脱敏/)).toBeInTheDocument();expect(screen.getByRole('button',{name:'生成诊断包预览'})).toBeDisabled();
 await user.click(screen.getByRole('checkbox',{name:'确认上述导出范围'}));await user.click(screen.getByRole('button',{name:'生成诊断包预览'}));
 expect(operation).toHaveBeenLastCalledWith({kind:'support_package',session_id:'session',selection:{current:'current',health:{current:'current',reference:'before',profile:{runtime_tools:['node'],lockfiles:['npm'],required:[{kind:'artifact_present',artifact:'dist'}]},checks:[selection]},candidates:{baseline_id:'current',candidates:[{change_id:'a',review_sha256:'review-a'},{change_id:'b',review_sha256:'review-b'}]},repair:null,include_redacted_log_excerpts:true,confirm_scope:true}});
 expect(await screen.findByRole('region',{name:'工程诊断包预览'})).toBeInTheDocument();expect(save).not.toHaveBeenCalled();expect(pick).not.toHaveBeenCalled();
 expect(screen.getByRole('button',{name:'选择新文件并保存诊断包'})).toBeDisabled();
 await user.click(screen.getByRole('checkbox',{name:/我已核对上述预览/}));await user.click(screen.getByRole('button',{name:'选择新文件并保存诊断包'}));
 expect(save).toHaveBeenCalledExactlyOnceWith(digest,'/fixture/support.json');expect(await screen.findByText(/已确认保存到本机/)).toBeInTheDocument();
});
it('scope change invalidates an inspected preview and export requires exact digest receipt',async()=>{
 const preview:SupportPreview={package:{schema_version:1,content_sha256:digest,content:{created_at:'2026-12-27T00:10:00Z',snapshots:[{role:'current'}],health:null,candidates:null,repair:null,redacted_log_excerpts_requested:false,redacted_log_excerpts:[],unresolved:[],cause_established:false}},expires_at:new Date(Date.now()+300000).toISOString()};
 const save=vi.fn(async()=>({saved:true as const,content_sha256:'wrong',path:'/fixture/out'}));
 render(<SupportPackagePanel bridge={{remoteEnvironmentBaseline:async()=>preview,remoteExportEngineeringSupport:save,pickLocalPath:async()=>'/fixture/out'}} current={current} sessionId="session" disabled={false} health={null} candidates={null} repair={null}/>);
 const user=userEvent.setup();await user.click(screen.getByText('导出工程诊断包',{exact:true}));await user.click(screen.getByLabelText('确认上述导出范围'));await user.click(screen.getByRole('button',{name:'生成诊断包预览'}));await user.click(await screen.findByRole('checkbox',{name:/我已核对上述预览/}));
 await user.click(screen.getByRole('button',{name:'选择新文件并保存诊断包'}));expect(await screen.findByText(/回执与已确认预览不符/)).toBeInTheDocument();expect(screen.queryByText(/已确认保存到本机/)).toBeNull();
 await user.click(screen.getByLabelText('确认上述导出范围'));expect(screen.queryByRole('region',{name:'工程诊断包预览'})).toBeNull();
});
it('workspace adapter forwards exact preview digest and precheck budget only, without executing',async()=>{
 const {workspaceBridge}=await import('../shared/sharedWorkspaceBridge');
 const call=vi.fn(),bridge=workspaceBridge(call);
 const plan={plan_id:'p',title:'plan',steps:[{request_id:'s',action_name:'build',wait_seconds:5}]};
 await bridge.remotePrecheckWorkflow!(plan,{max_actions:1});
 await bridge.remoteExportEngineeringSupport!(digest,'/fixture/new.json');
 expect(call.mock.calls).toEqual([[{operation:'precheck_workflow',body:{plan,budget:{max_actions:1}}}],[{operation:'export_engineering_support',body:{content_sha256:digest,out:'/fixture/new.json'}}]]);
});
