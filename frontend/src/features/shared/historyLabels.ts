import type {SharedHistoryRecord} from '../../lib/types';
const statuses:Record<string,string>={connected:'已获批准并建立会话',local_stopped:'本机停止已确认',local_closed:'本机已关闭/到期',daemon_shutdown:'核心关闭，远端通知未确认',receipt_lost_local_stopped:'连接回执丢失，本机停止',accepted:'已受理',pending:'等待',running:'运行中',succeeded:'成功',failed:'失败',denied:'拒绝',cancelled:'已取消',unknown:'结果待核实',awaiting_approval:'等待目标批准',preparing:'准备，未确认完成',prepared:'独立工作区已准备',validating:'验证中',applied:'已交付',restored:'已恢复原件',discarded:'已清理',completed:'已校验',suspended:'断点已保留'};
export function historyTitle(record:SharedHistoryRecord){
 const p=record.payload;
 switch(p.kind){case 'session':return '协助会话';case 'task':return '任务 · '+p.action_name;case 'change':return '变更 · '+p.status.file_count+' 个文件';case 'transfer':return (p.direction==='pull'?'下载':'推送')+' · '+p.relative_path;}
}
export function historyStatus(record:SharedHistoryRecord){
 const p=record.payload;const state=p.kind==='change'?p.status.state:p.state;
 return statuses[state]??state;
}
