export const auditActionLabels:Record<string,string>={
  'app.start':'本机启动','desktop.webview_ready':'桌面核心就绪','invite.create':'生成协助邀请','session.connect':'建立协助会话','operation.approve':'本机操作审批','session.pause_new':'暂停新操作','session.resume_new':'恢复新操作','session.approve':'会话授权','session.deny':'拒绝协助','session.revoke':'停止协助','policy.update':'更新网络策略',
  'shared_task.request':'准备远程任务请求','shared_transfer.request':'准备续传请求','shared_terminal.request':'准备终端请求','shared_change.request':'准备变更计划','shared_change.validation.request':'准备变更验证','transfer.request':'准备文件传输','change.request':'准备变更计划','terminal.request':'准备终端请求','task.request':'准备任务请求'
};
export const decisionLabels:Record<string,string>={prepared_not_confirmed:'已准备，尚未确认',approved:'已批准',denied:'已拒绝',applied:'已应用',ready:'已就绪',stopped:'已停止',failed:'失败',confirmed:'已确认',rejected:'已拒绝',unknown:'结果待核实'};
