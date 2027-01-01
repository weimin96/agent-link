import '../../components/filled-field.css';
import './remote-tools.css';
import {Disclosure} from '../../components/Disclosure';
import {Checkbox} from '@weimin96/wiui';
import {useRef,useState} from 'react';
import {Button,Input,Select} from '../../components/ui';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {RemoteAction,WorkflowPlan,WorkflowStep,WorkflowTemplateDraft,WorkflowTemplateOperation,WorkflowTemplateRevision,WorkflowTemplateSelection} from '../../lib/types';

const field='block w-full filled-field';
const clone=(draft:WorkflowTemplateDraft):WorkflowTemplateDraft=>({title:draft.title,steps:draft.steps.map(step=>({label:step.label,action_choices:[...step.action_choices],wait:{min_seconds:step.wait.min_seconds,default_seconds:step.wait.default_seconds,max_seconds:step.wait.max_seconds}}))});
const clean=(s:string,max:number)=>!!s&&s===s.trim()&&![...s].some(ch=>{const n=ch.codePointAt(0)!;return n<32||n>=127&&n<=159})&&new TextEncoder().encode(s).length<=max;
const seconds=(n:number)=>Number.isInteger(n)&&n>=1&&n<=3600;
export function validTemplate(draft:WorkflowTemplateDraft){
 return clean(draft.title,256)&&draft.steps.length>=1&&draft.steps.length<=8&&draft.steps.every(s=>clean(s.label,256)&&s.action_choices.length>=1&&s.action_choices.length<=16&&new Set(s.action_choices).size===s.action_choices.length&&s.action_choices.every(a=>clean(a,128))&&[s.wait.min_seconds,s.wait.default_seconds,s.wait.max_seconds].every(seconds)&&s.wait.min_seconds<=s.wait.default_seconds&&s.wait.default_seconds<=s.wait.max_seconds);
}
function revision(value:unknown):WorkflowTemplateRevision {
 const r=value as WorkflowTemplateRevision;
 if(!r||typeof r.template_id!=='string'||!r.template_id||r.schema_version!==1||!Number.isSafeInteger(r.revision)||r.revision<1||typeof r.sha256!=='string'||!r.sha256||!r.draft||!Array.isArray(r.draft.steps)||!validTemplate(r.draft))throw Error('模板回执无法核实');
 return r;
}
export function WorkflowTemplates({bridge,actions,working,disabled,draftTitle,draftSteps,reloadActions,onDraft,onBusy}:{onBusy?:(busy:boolean)=>void;bridge:RemoteWorkspaceBridge;actions:RemoteAction[];working:boolean;disabled:boolean;draftTitle:string;draftSteps:WorkflowStep[];reloadActions:()=>Promise<void>;onDraft:(plan:WorkflowPlan)=>void}){
 const [items,setItems]=useState<WorkflowTemplateRevision[]|null>(null),[manifest,setManifest]=useState<WorkflowTemplateRevision|null>(null);
 const [revisionNumber,setRevisionNumber]=useState(1),[selections,setSelections]=useState<WorkflowTemplateSelection[]>([]);
 const [editor,setEditor]=useState<{draft:WorkflowTemplateDraft;base:WorkflowTemplateRevision|null}|null>(null);
 const [busy,setBusy]=useState(false),[notice,setNotice]=useState('');
 const lock=useRef(false);
 const registered=actions.filter(a=>!a.allow_extra_args).map(a=>a.name);
 const unavailable=disabled||busy||working;
 if(!bridge.remoteWorkflowTemplate)return null;
 const invoke=bridge.remoteWorkflowTemplate;
 async function action(fn:()=>Promise<void>){if(lock.current||unavailable)return;lock.current=true;setBusy(true);onBusy?.(true);setNotice('');try{await fn()}catch(e){setNotice('模板操作未确认：'+String(e))}finally{lock.current=false;setBusy(false);onBusy?.(false)}}
 function selected(r:WorkflowTemplateRevision){
  setManifest(r);setRevisionNumber(r.revision);setEditor(null);
  setSelections(r.draft.steps.map(s=>({action_name:s.action_choices.length===1?s.action_choices[0]!:null,wait_seconds:s.wait.default_seconds})));
 }
 async function list(){setItems(null);const result=await invoke({kind:'list'});if(!Array.isArray(result))throw Error('模板列表无法核实');setItems(result.map(revision))}
 async function open(id:string,number:number){setManifest(null);setSelections([]);setEditor(null);const r=revision(await invoke({kind:'read',template_id:id,revision:number}));if(r.template_id!==id||r.revision!==number)throw Error('返回的版本与选择不符');selected(r)}
 function prepare(){
  setEditor({base:null,draft:{title:draftTitle.trim(),steps:draftSteps.map(s=>({label:s.action_name,action_choices:[s.action_name],wait:{min_seconds:s.wait_seconds,default_seconds:s.wait_seconds,max_seconds:s.wait_seconds}}))}});
  setNotice('');
 }
 function editStep(i:number,patch:(step:WorkflowTemplateDraft['steps'][number])=>WorkflowTemplateDraft['steps'][number]){
  setEditor(old=>old?{...old,draft:{...old.draft,steps:old.draft.steps.map((step,j)=>i===j?patch(step):step)}}:old);
 }
 async function save(){
  if(!editor||!validTemplate(editor.draft))return;
  const op:WorkflowTemplateOperation=editor.base?{kind:'revise',template_id:editor.base.template_id,expected_revision:editor.base.revision,expected_sha256:editor.base.sha256,draft:editor.draft}:{kind:'create',draft:editor.draft};
  const r=revision(await invoke(op));
  if(JSON.stringify(clone(r.draft))!==JSON.stringify(clone(editor.draft)))throw Error('保存结果与编辑内容不符');
  if(editor.base&&(r.template_id!==editor.base.template_id||r.revision!==editor.base.revision+1)||!editor.base&&r.revision!==1)throw Error('保存的模板版本不符');
  selected(r);setNotice('模板已保存为独立版本。未提交任何远程操作。');
  // The newly returned revision is authority for this view, list separately.
  if(items)setItems(rows=>rows?[r,...rows.filter(v=>v.template_id!==r.template_id)]:rows);
 }
 const compilable=!!manifest&&selections.length===manifest.draft.steps.length&&selections.every((s,i)=>{
  const step=manifest.draft.steps[i]!;
  return !!s.action_name&&step.action_choices.includes(s.action_name)&&registered.includes(s.action_name)&&s.wait_seconds!==null&&seconds(s.wait_seconds)&&s.wait_seconds>=step.wait.min_seconds&&s.wait_seconds<=step.wait.max_seconds;
 });
 async function instantiate(){
  if(!manifest||!compilable)return;
  const result=await invoke({kind:'instantiate',template_id:manifest.template_id,revision:manifest.revision,expected_sha256:manifest.sha256,selections});
  if(Array.isArray(result)||!('plan_id' in result)||!result.plan_id||result.title!==manifest.draft.title||!Array.isArray(result.steps)||result.steps.length!==selections.length||new Set(result.steps.map(s=>s.request_id)).size!==result.steps.length||result.steps.some((s,i)=>!s.request_id||s.action_name!==selections[i]?.action_name||s.wait_seconds!==selections[i]?.wait_seconds))throw Error('生成的计划与所选参数不符');
  onDraft(result);setNotice('已生成全新未授权草案；请核对步骤，再主动提交。不会自动运行。');
 }
 return <Disclosure className="remote-tool-slice" label="参数化手册模板">
  <p className="text-xs">保留动作选择与观察时限，不保存会话授权、任务编号或远程凭据。模板运行前必须重新编译并走完整目标端审批。</p>
  <div className="flex flex-wrap gap-2">
   <Button variant="secondary" disabled={unavailable||!draftTitle.trim()||!draftSteps.length} onClick={prepare}>从当前草案创建模板</Button>
   <Button variant="secondary" disabled={unavailable} onClick={()=>void action(list)}>加载模板历史</Button>
   <Button variant="secondary" disabled={unavailable} onClick={()=>void action(reloadActions)}>读取当前目标动作</Button>
  </div>
  {items&&<div className="space-y-1">{items.length===0&&<p className="text-xs">暂无保留模板。</p>}{items.map(r=><div key={r.template_id} className="flex flex-wrap items-center justify-between gap-2 rounded border p-2 text-xs"><strong>{r.draft.title} · 最新 v{r.revision}</strong><Button size="sm" variant="secondary" disabled={unavailable} onClick={()=>void action(()=>open(r.template_id,r.revision))}>查看 {r.draft.title}</Button></div>)}</div>}
  {manifest&&<section aria-label="所选模板版本" className="rounded border p-2 space-y-2">
   <h4 className="font-medium text-sm">{manifest.draft.title} · v{manifest.revision}</h4>
   <label className="text-xs">历史版本 <Input aria-label="模板版本" className="w-20 filled-field" type="number" min={1} max={items?.find(r=>r.template_id===manifest.template_id)?.revision??manifest.revision} value={revisionNumber||''} disabled={unavailable} onChange={e=>setRevisionNumber(Number(e.target.value))}/></label>
   <Button size="sm" variant="secondary" disabled={unavailable||!Number.isSafeInteger(revisionNumber)||revisionNumber<1} onClick={()=>void action(()=>open(manifest.template_id,revisionNumber))}>读取指定版本</Button>
   <ol className="space-y-2">{manifest.draft.steps.map((step,i)=><li key={i} className="space-y-1 text-xs"><p className="font-medium">{i+1}. {step.label}</p>
    <label>当前动作<Select aria-label={'模板步骤 '+(i+1)+' 动作'} className={field} disabled={unavailable} value={selections[i]?.action_name??''} onChange={e=>setSelections(list=>list.map((v,j)=>j===i?{...v,action_name:e.target.value||null}:v))}><option value="">选择动作</option>{step.action_choices.map(a=><option key={a} value={a}>{a}{registered.includes(a)?'':'（尚未确认当前目标支持）'}</option>)}</Select></label>
    <label>观察秒数（{step.wait.min_seconds}–{step.wait.max_seconds}）<Input aria-label={'模板步骤 '+(i+1)+' 观察秒数'} className={field} type="number" min={step.wait.min_seconds} max={step.wait.max_seconds} value={Number.isFinite(selections[i]?.wait_seconds)?selections[i]!.wait_seconds??'':''} disabled={unavailable} onChange={e=>setSelections(list=>list.map((v,j)=>j===i?{...v,wait_seconds:e.target.valueAsNumber}:v))}/></label>
   </li>)}</ol>
   <Button size="md" variant="primary" disabled={unavailable||!compilable} onClick={()=>void action(instantiate)}>生成待审批草案</Button>
   <Button variant="secondary" disabled={unavailable} onClick={()=>setEditor({base:manifest,draft:clone(manifest.draft)})}>修订该版本</Button>
  </section>}
  {editor&&<section aria-label="模板编辑" className="rounded border p-2 space-y-2 text-xs">
   <h4 className="font-medium">{editor.base?'修订 v'+editor.base.revision+'（另存新版本）':'新模板'}</h4>
   <label>模板名称<Input aria-label="模板名称" className={field} disabled={unavailable} value={editor.draft.title} onChange={e=>setEditor(old=>old?{...old,draft:{...old.draft,title:e.target.value}}:old)}/></label>
   {editor.draft.steps.map((step,i)=><section key={i} className="rounded border p-2 space-y-1">
    <label>步骤名称<Input aria-label={'模板编辑步骤 '+(i+1)+' 名称'} className={field} value={step.label} disabled={unavailable} onChange={e=>editStep(i,s=>({...s,label:e.target.value}))}/></label>
    <p>允许选择的固定动作（最多16项）</p>
    {[...new Set([...registered,...step.action_choices])].map(a=><Checkbox key={a} className="flex gap-2 items-start" checked={step.action_choices.includes(a)} disabled={unavailable||!step.action_choices.includes(a)&&step.action_choices.length>=16} onChange={e=>editStep(i,s=>({...s,action_choices:e.target.checked?[...s.action_choices,a]:s.action_choices.filter(v=>v!==a)}))} label={<><span className="break-all">{a}</span></>}/>)}
    <div className="grid grid-cols-3 gap-2">{(['min_seconds','default_seconds','max_seconds'] as const).map((k,j)=><label key={k} className="min-w-0">{['最短','默认','最长'][j]} 秒<Input aria-label={'编辑步骤 '+(i+1)+' '+['最短','默认','最长'][j]+' 秒'} className={field} min={1} max={3600} type="number" disabled={unavailable} value={Number.isFinite(step.wait[k])?step.wait[k]:''} onChange={e=>editStep(i,s=>({...s,wait:{...s.wait,[k]:e.target.valueAsNumber}}))}/></label>)}</div>
   </section>)}
   {!validTemplate(editor.draft)&&<p role="alert">请核对名称、允许动作及整数观察时限；最短≤默认≤最长（1–3600秒）。</p>}
   <Button size="md" variant="primary" disabled={unavailable||!validTemplate(editor.draft)} onClick={()=>void action(save)}>保存模板版本</Button><Button size="md" variant="ghost" disabled={unavailable} onClick={()=>setEditor(null)}>放弃编辑</Button>
  </section>}
  {notice&&<p role="status" className="text-xs break-all">{notice}</p>}
 </Disclosure>
}
