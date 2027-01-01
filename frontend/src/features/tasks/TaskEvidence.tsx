import type {TaskExecutionEvidence} from '../../lib/types';
const date=(value:string|null)=>value&&Number.isFinite(Date.parse(value))?new Date(value).toLocaleString():'尚未确认';
export function TaskEvidence({evidence}:{evidence?:TaskExecutionEvidence|null}){
  if(!evidence)return <p className="text-sm text-[var(--text-secondary)]">尚未收到结构化执行凭证，旧版状态或本机缓存不代表新的任务验证结果。</p>;
  return <section aria-label="执行凭证" className="rounded border border-[var(--border-default)] p-3 text-sm space-y-2">
    <h4 className="font-semibold">执行凭证 · {evidence.action_name}</h4>
    <dl className="grid grid-cols-2 gap-x-2 gap-y-1">
      <div><dt className="text-[var(--text-secondary)]">目标端审批摘要</dt><dd>{evidence.approval_confirmed===true?'已确认':evidence.approval_confirmed===false?'未记录批准':'待核实'}</dd></div>
      <div><dt className="text-[var(--text-secondary)]">实际进程启动</dt><dd>{date(evidence.process_started_at)}</dd></div>
      <div><dt className="text-[var(--text-secondary)]">状态落库</dt><dd>{evidence.state_matches_persisted?'已核实':'未核实，状态需查询'}</dd></div>
      <div><dt className="text-[var(--text-secondary)]">终态记录时间</dt><dd>{date(evidence.terminal_recorded_at)}</dd></div>
      <div><dt className="text-[var(--text-secondary)]">进程退出校验</dt><dd>{evidence.successful_exit===true?'目标端确认退出码 0':evidence.successful_exit===false?'未成功退出':'尚未确认成功退出'}</dd></div>
      <div><dt className="text-[var(--text-secondary)]">脱敏日志已保存</dt><dd>{evidence.saved_output_bytes==null?'未核实':evidence.saved_output_bytes+' B'}{evidence.output_truncated===true?'（已截断）':''}</dd></div>
    </dl>
    <p className="text-[var(--text-secondary)]">退出码不代表所有测试通过、产物校验或系统副作用已核实；这些需要独立证据。</p>
    <details className="break-all"><summary>高级：关联请求</summary>{evidence.request_id}</details>
  </section>;
}
