import {Card,Description} from '@weimin96/wiui';
import {Disclosure} from '../../components/Disclosure';
import type {TaskExecutionEvidence} from '../../lib/types';
const date=(value:string|null)=>value&&Number.isFinite(Date.parse(value))?new Date(value).toLocaleString():'尚未确认';
export function TaskEvidence({evidence}:{evidence?:TaskExecutionEvidence|null}){
  if(!evidence)return <p className="text-sm text-[var(--text-secondary)]">尚未收到结构化执行凭证，旧版状态或本机缓存不代表新的任务验证结果。</p>;
  return <Card.Root variant="plain" padding="sm" gap="sm" role="region" aria-label="执行凭证" className="text-sm">
    <h4 className="font-semibold">执行凭证 · {evidence.action_name}</h4>
    <Description items={[
      {key:'目标端审批摘要',label:'目标端审批摘要',value:evidence.approval_confirmed===true?'已确认':evidence.approval_confirmed===false?'未记录批准':'待核实'},
      {key:'实际进程启动',label:'实际进程启动',value:date(evidence.process_started_at)},
      {key:'状态落库',label:'状态落库',value:evidence.state_matches_persisted?'已核实':'未核实，状态需查询'},
      {key:'终态记录时间',label:'终态记录时间',value:date(evidence.terminal_recorded_at)},
      {key:'进程退出校验',label:'进程退出校验',value:evidence.successful_exit===true?'目标端确认退出码 0':evidence.successful_exit===false?'未成功退出':'尚未确认成功退出'},
      {key:'脱敏日志已保存',label:'脱敏日志已保存',value:<>{evidence.saved_output_bytes==null?'未核实':evidence.saved_output_bytes+' B'}{evidence.output_truncated===true?'（已截断）':''}</>}
    ]}/>
    <p className="text-[var(--text-secondary)]">退出码不代表所有测试通过、产物校验或系统副作用已核实；这些需要独立证据。</p>
    <Disclosure className="break-all" label="高级：关联请求" keepMounted={false}>{evidence.request_id}</Disclosure>
  </Card.Root>;
}
