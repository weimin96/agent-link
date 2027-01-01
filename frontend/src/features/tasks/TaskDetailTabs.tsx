import type {ReactNode} from 'react';
import {Tabs} from '@weimin96/wiui';

export function TaskDetailTabs({logs,evidence,info}:{logs:ReactNode;evidence:ReactNode;info:ReactNode}){
  return <Tabs.Root defaultValue="logs" className="task-detail-tabs-root">
    <Tabs.List className="task-detail-tabs" aria-label="任务详情">
      <Tabs.Trigger value="logs">输出日志</Tabs.Trigger>
      <Tabs.Trigger value="evidence">执行凭证</Tabs.Trigger>
      <Tabs.Trigger value="info">任务信息</Tabs.Trigger>
    </Tabs.List>
    <Tabs.Content value="logs" forceMount className="task-detail-panel">{logs}</Tabs.Content>
    <Tabs.Content value="evidence" forceMount className="task-detail-panel">{evidence}</Tabs.Content>
    <Tabs.Content value="info" forceMount className="task-detail-panel">{info}</Tabs.Content>
  </Tabs.Root>;
}
