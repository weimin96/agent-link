import {Disclosure} from '../../components/Disclosure';
import {DiffReview} from './DiffReview';
import type {ChangeContext} from '../../lib/types';

interface ReviewFile{path:string;before_utf8:string|null;after_utf8:string|null;before_sha256:string|null;after_sha256:string|null}
export function ChangeReviewDetails({details}:{details:unknown}){
  const data=details as {operation?:string;workspace_path?:string;review_sha256?:string;peer?:string;session?:string;review?:{change_id:string;base_commit:string;files:ReviewFile[];validation_actions:string[]};context?:ChangeContext;validation?:unknown};
  if(data?.context&&Array.isArray(data.context.files))return <div className="space-y-2"><p className="text-sm break-all">基线：{data.context.base_commit}</p>{data.context.files.map(f=><Disclosure key={f.path} defaultOpen label={f.path} className="text-sm break-all"><pre className="text-xs whitespace-pre-wrap break-all max-h-48 overflow-auto p-2 bg-[var(--bg-subtle)]">{f.utf8??'（当前提交不存在）'}</pre></Disclosure>)}<p className="text-xs break-all">接收方：{data.peer} · {data.session}</p></div>;
  if(!data?.review||!Array.isArray(data.review.files))return <pre className="text-xs whitespace-pre-wrap break-all">{JSON.stringify(details,null,2)}</pre>;
  const op:Record<string,string>={prepare:'创建独立工作区（不修改原项目）',recover:'恢复原变更回执（仅元数据）',validate:'执行具体高权限验证动作',apply:'交付已审阅变更至原项目',restore:'逆向恢复已交付的原件',discard:'删除独立工作区及其中未提交的文件和验证产物'};
  return <div className="space-y-2">
    <p className="font-medium">{op[data.operation??'']??'无法识别的变更操作'}</p>
    <p className="text-xs break-all">对端：{data.peer} · {data.review.files.length} 个文件</p>
    <Disclosure className="text-xs break-all" label="高级：审阅身份与独立工作区">变更编号：{data.review.change_id}<br/>基线：{data.review.base_commit}<br/>审阅 SHA：{data.review_sha256}<br/>独立工作区：{data.workspace_path}{data.review.files.map(f=><p key={f.path}>{f.path} · 原 SHA：{f.before_sha256??'无'} · 新 SHA：{f.after_sha256??'无'}</p>)}</Disclosure>
    {data.operation==='restore'&&<p className="text-sm">拟恢复原件：删除已交付内容，加入原版本内容。</p>}
    <DiffReview key={data.operation+':'+data.review.change_id+':'+data.review_sha256} files={data.review.files.map(f=>({path:f.path,before:data.operation==='restore'?f.after_utf8:f.before_utf8,after:data.operation==='restore'?f.before_utf8:f.after_utf8}))}/>
    {data.review.validation_actions.length>0&&<p className="text-xs">计划验证：{data.review.validation_actions.join('、')}（每次另行审批）</p>}
    {data.validation!==null&&data.validation!==undefined&&<ValidationReview value={data.validation}/>}
    <p className="text-xs text-[var(--text-secondary)]">验证可能运行项目代码；独立 Git 工作区不是系统沙箱。恢复仅限未被后续修改的已审阅文件。</p>
  </div>;
}


function ValidationReview({value}:{value:unknown}){
  const action=value as {name?:string;description?:string;program?:string;fixed_args?:string[];working_dir?:string|null;is_high_privilege?:boolean;timeout_seconds?:number;required_capability?:string;allow_extra_args?:boolean};
  if(!action||typeof action.program!=='string'||!Array.isArray(action.fixed_args)||!action.fixed_args.every(arg=>typeof arg==='string'))return <div role="alert" className="text-xs">无法解析验证动作详情，请检查高级信息后再决定。<Disclosure keepMounted={false} label="原始审批数据"><pre className="whitespace-pre-wrap break-all">{JSON.stringify(value,null,2)}</pre></Disclosure></div>;
  return <div className="rounded border border-[var(--border-default)] p-2 text-xs space-y-1">
    <p className="font-medium">验证动作：{action.name??'未知'}{action.is_high_privilege?'（高权限）':''}</p>
    {action.description&&<p>{action.description}</p>}
    <p className="break-all">执行程序：{action.program}</p>
    <p>固定参数（按实际参数顺序）：</p><ol className="ml-3 list-decimal break-all">{action.fixed_args.map((arg,i)=><li key={i}><code className="whitespace-pre-wrap">{JSON.stringify(arg)}</code></li>)}</ol>
    <p className="break-all">工作目录：{action.working_dir??'由目标端执行器确定'}</p><p>超时：{action.timeout_seconds??'未知'} 秒</p>
    <Disclosure keepMounted={false} label="高级：完整动作定义"><pre className="whitespace-pre-wrap break-all">{JSON.stringify(value,null,2)}</pre></Disclosure>
  </div>;
}
