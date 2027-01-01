import {render,screen,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {WorkflowWorkspace} from './WorkflowWorkspace';
import {validTemplate,WorkflowTemplates} from './WorkflowTemplates';
import type {WorkflowTemplateDraft,WorkflowTemplateOperation,WorkflowTemplateRevision,WorkflowPlan,RemoteAction} from '../../lib/types';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';

const build:RemoteAction={name:'build',description:'fixture build',required_capability:'predefined_action',allow_extra_args:false};
const test:RemoteAction={...build,name:'test'};
const draft:WorkflowTemplateDraft={title:'构建模板',steps:[{label:'构建或测试',action_choices:['build','test'],wait:{min_seconds:10,default_seconds:30,max_seconds:60}}]};
const rev:WorkflowTemplateRevision={schema_version:1,template_id:'template',revision:1,sha256:'digest',draft};

it('validates UTF8, unique choices and integer wait envelopes',()=>{
 expect(validTemplate(draft)).toBe(true);
 expect(validTemplate({...draft,title:'汉'.repeat(86)})).toBe(false);
 expect(validTemplate({...draft,steps:[{...draft.steps[0]!,action_choices:['build','build']}]})).toBe(false);
 expect(validTemplate({...draft,steps:[{...draft.steps[0]!,wait:{min_seconds:30,default_seconds:20,max_seconds:60}}]})).toBe(false);
});
it('loads immutable revision, compiles bounded selections, and adopts only a fresh unexecuted draft',async()=>{
 const plan:WorkflowPlan={plan_id:'new-plan',title:draft.title,steps:[{request_id:'fresh-request',action_name:'test',wait_seconds:40}]};
 const operation=vi.fn(async(op:WorkflowTemplateOperation)=>op.kind==='list'?[rev]:op.kind==='read'?rev:op.kind==='instantiate'?plan:rev);
 const run=vi.fn(async()=>({})),allocate=vi.fn(async()=>'/fixture/journal');
 const bridge={remoteWorkflowTemplate:operation,remoteActions:async()=>[build,test],remoteRunWorkflow:run,remoteInspectWorkflow:vi.fn(),remoteAllocateWorkflowJournal:allocate} as unknown as RemoteWorkspaceBridge;
 render(<WorkflowWorkspace bridge={bridge} disabled={false} sessionId="session"/>);
 const user=userEvent.setup();
 await user.click(screen.getByText('参数化手册模板'));
 await user.click(screen.getByRole('button',{name:'加载模板历史'}));
 await user.click(await screen.findByRole('button',{name:'查看 构建模板'}));
 expect(screen.getByRole('button',{name:'生成待审批草案'})).toBeDisabled();
 await user.click(screen.getByRole('button',{name:'读取当前目标动作'}));
 await user.selectOptions(screen.getByLabelText('模板步骤 1 动作'),'test');
 await user.clear(screen.getByLabelText('模板步骤 1 观察秒数'));await user.type(screen.getByLabelText('模板步骤 1 观察秒数'),'40');
 await user.click(screen.getByRole('button',{name:'生成待审批草案'}));
 expect(operation).toHaveBeenLastCalledWith({kind:'instantiate',template_id:'template',revision:1,expected_sha256:'digest',selections:[{action_name:'test',wait_seconds:40}]});
 expect(await screen.findByText(/全新未授权草案/)).toBeInTheDocument();
 expect(screen.getByLabelText('手册名称')).toHaveValue(draft.title);expect(run).not.toHaveBeenCalled();
 await user.click(screen.getByRole('button',{name:'提交计划并运行'}));
 expect(allocate).toHaveBeenCalledWith('new-plan');expect(run).toHaveBeenCalledWith(plan,'/fixture/journal');
});
it('saves from current step draft without request IDs, revises with exact version and handles conflict',async()=>{
 let saved:WorkflowTemplateRevision;
 const operation=vi.fn(async(op:WorkflowTemplateOperation)=>{
  if(op.kind==='create'){saved={...rev,draft:op.draft};return saved}
  if(op.kind==='revise')throw Error('revision conflict');
  return [rev]
 });
 const bridge={remoteWorkflowTemplate:operation} as unknown as RemoteWorkspaceBridge;
 render(<WorkflowTemplates bridge={bridge} actions={[build,test]} working={false} disabled={false} draftTitle="草案" draftSteps={[{request_id:'never-save-id',action_name:'build',wait_seconds:20}]} reloadActions={async()=>{}} onDraft={vi.fn()}/>);
 const user=userEvent.setup();await user.click(screen.getByText('参数化手册模板'));
 await user.click(screen.getByRole('button',{name:'从当前草案创建模板'}));
 const editor=screen.getByRole('region',{name:'模板编辑'});
 await user.click(within(editor).getByRole('checkbox',{name:'test'}));
 await user.clear(within(editor).getByLabelText('编辑步骤 1 最短 秒'));await user.type(within(editor).getByLabelText('编辑步骤 1 最短 秒'),'10');
 await user.click(within(editor).getByRole('button',{name:'保存模板版本'}));
 expect(operation).toHaveBeenLastCalledWith({kind:'create',draft:{title:'草案',steps:[{label:'build',action_choices:['build','test'],wait:{min_seconds:10,default_seconds:20,max_seconds:20}}]}});
 expect(JSON.stringify(operation.mock.calls)).not.toContain('never-save-id');
 await user.click(await screen.findByRole('button',{name:'修订该版本'}));
 await user.click(screen.getByRole('button',{name:'保存模板版本'}));
 expect(operation).toHaveBeenLastCalledWith({kind:'revise',template_id:'template',expected_revision:1,expected_sha256:'digest',draft:saved!.draft});
 expect(await screen.findByText(/revision conflict/)).toBeInTheDocument();
});
