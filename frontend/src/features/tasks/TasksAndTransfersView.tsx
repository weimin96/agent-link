import {useRef,useEffect,useMemo,type ReactNode} from 'react';
import type {TaskViewMode} from './useTaskNavigation';
import {TaskDetailTabs} from './TaskDetailTabs';
import {ArrowLeft,Ban, CheckCircle2, CircleHelp, CircleStop, Clock, ListChecks, Loader2, XCircle} from 'lucide-react';
import {Button, StatusBadge} from '../../components/ui';
import {Description,List,Spinner} from '@weimin96/wiui';
import {EmptyState} from '../../components/EmptyState';
import {TaskEvidence} from './TaskEvidence';
import {TaskLogReader} from './TaskLogReader';
import {taskKey, type LogSearchRequest, type LogSearchPage, type TaskLogPage, type TaskItem, type TaskState} from '../../lib/types';
import {TaskWorkspaceSplit} from './TaskWorkspaceSplit';

interface TasksAndTransfersViewProps {
  tasks: TaskItem[];
  selectedTaskId: string | null;
  taskViewMode:TaskViewMode;
  onBack:()=>void;
  onReturnWorkspace?:()=>void;
  hideHeading?:boolean;
  onSelectTask: (id: string) => void;
  onCancelTask: (id: string) => void;
  canCancel?:boolean;
  logCatchup?: boolean;
  logNotice?: string;
  onJumpToLatest?: (task:TaskItem)=>void;
  onReadAt?: (task:TaskItem,offset:number)=>Promise<TaskLogPage>;
  onSearchLogs?: (task:TaskItem,request:LogSearchRequest)=>Promise<LogSearchPage>;
  onReadEarlier?: (task:TaskItem,before:number)=>Promise<TaskLogPage>;
}

const states={
  succeeded: [CheckCircle2,'success','已完成'], running:[Loader2,'neutral','运行中'],
  awaiting_approval:[Clock,'warning','待批准'], cancelling:[CircleStop,'warning','取消中'],
  unknown:[CircleHelp,'warning','结果未知'], cancelled:[Ban,'neutral','已取消'], failed:[XCircle,'danger','失败'],
} as const;
function TaskStatus({state}:{state:TaskState}) {
  const [Icon,tone,label]=states[state];
  const previous=useRef(state);
  const completed=previous.current!==state&&state==='succeeded';
  useEffect(()=>{previous.current=state;},[state]);
  return <span key={state} className="task-state-token" data-completed={completed||undefined}><StatusBadge tone={tone} icon={state==='running'||state==='cancelling'?<Spinner size="sm" label={label}/>:<Icon size={14}/>} label={label}/></span>;
}

type DetailProps=Pick<TasksAndTransfersViewProps,'logCatchup'|'logNotice'|'onJumpToLatest'|'onReadEarlier'|'onReadAt'|'onSearchLogs'|'onCancelTask'|'canCancel'> & {
  task:TaskItem; back:ReactNode;
};
function TaskDetail({task,back,logCatchup,logNotice,onJumpToLatest,onReadEarlier,onReadAt,onSearchLogs,onCancelTask,canCancel=true}:DetailProps){
  const logText=useMemo(()=>task.logs.join(''),[task.logs]);
  const cancellable=!task.historyReadOnly&&(task.state==='running'||task.state==='awaiting_approval');
  return <div className="task-detail">
    <header className="task-detail-heading">
      {back}
      <h3>{task.name}</h3><TaskStatus state={task.state}/>
      {cancellable&&<Button size="sm" variant="danger" disabled={!canCancel} onClick={()=>onCancelTask(taskKey(task))}>取消</Button>}
    </header>
    <div className="task-detail-meta">
      <span>{task.deviceAlias}</span><span>{task.durationLabel||'耗时未知'}</span>
      <span>{task.evidence?'已收到执行凭证':'尚无执行凭证'}</span>
    </div>
    <TaskDetailTabs logs={<>
      {task.logCacheError&&<p role="alert">本机日志读取失败：{task.logCacheError}</p>}
      <TaskLogReader label="任务增量日志输出" page={{offset:task.logStartOffset??0,next_offset:task.nextOffset??0,data:logText,truncated:!!task.remoteTruncated||!!task.truncated&&!task.cacheTruncated,total_output_bytes:task.totalOutputBytes}}
        cacheTruncated={task.cacheTruncated} remoteTruncated={task.remoteTruncated}
        catchup={logCatchup} notice={logNotice} readEarlier={onReadEarlier?before=>onReadEarlier(task,before):undefined}
        readNext={onReadAt?offset=>onReadAt(task,offset):undefined}
        searchAll={onSearchLogs?request=>onSearchLogs(task,request):undefined}
        jumpLatest={onJumpToLatest?()=>onJumpToLatest(task):undefined}/>
    </>} evidence={<TaskEvidence evidence={task.evidence}/>} info={
      <Description className="task-properties" items={[
        {key:'device',label:'目标设备',value:task.deviceAlias},
        {key:'duration',label:'耗时',value:task.durationLabel||'未知'},
        {key:'exit',label:'退出码',value:task.exitCode??'尚未确认'},
        {key:'task',label:'任务 ID',value:task.id},
        {key:'session',label:'会话 ID',value:task.sessionId},
        ...(task.requestId?[{key:'request',label:'请求 ID',value:task.requestId}]:[])
      ]}/>
    }/>
  </div>;
}

export function TaskWorkbenchHeader({peer,onReturn,controls}:{peer?:string;onReturn?:()=>void;controls?:ReactNode}){return <header className="task-workbench-header"><div><h2>任务与传输详情</h2>{peer&&<p>{peer}</p>}</div><div className="task-workbench-actions">{controls}{onReturn&&<Button size="sm" variant="secondary" onClick={onReturn}><ArrowLeft size={15} aria-hidden="true"/>返回工作台</Button>}</div></header>;}

export function TasksAndTransfersView({tasks,selectedTaskId,taskViewMode,onSelectTask,onBack,onReturnWorkspace,hideHeading,...operations}:TasksAndTransfersViewProps){
  const selected=selectedTaskId?tasks.find(t=>taskKey(t)===selectedTaskId):tasks[0];
  const activeKey=selected?taskKey(selected):null;
  return <section className="task-workspace" aria-label="任务与传输详情">
    {!hideHeading&&<TaskWorkbenchHeader onReturn={onReturnWorkspace}/>}
    <TaskWorkspaceSplit selectedKey={activeKey} listAnchorKey={selectedTaskId} mode={taskViewMode} onBack={onBack} onSelect={onSelectTask} list={({open,bind})=>{
      const taskRow=(t:TaskItem)=>{
        const key=taskKey(t);
        return <List.Item key={key} selected={key===activeKey} aria-label={t.name}
          onClick={()=>open(key)} ref={(el:HTMLButtonElement|null)=>bind(key,el)}>
          <List.Content><List.Title>{t.name}</List.Title><List.Meta>{t.deviceAlias} · {t.durationLabel||'—'}{t.historyReadOnly&&<> · <span className="task-read-only">历史 · 只读</span></>}</List.Meta></List.Content>
          <List.Trailing><TaskStatus state={t.state}/></List.Trailing>
        </List.Item>;
      };
      return <>
          <header className="task-list-heading"><ListChecks size={17} aria-hidden="true"/><h2>当前会话任务</h2><span>{tasks.length}</span></header>
          {tasks.length?<List.Root className="task-receipt-list" density="compact" dividers aria-label="当前会话任务">{tasks.map(taskRow)}</List.Root>:<EmptyState icon={ListChecks} title="当前会话暂无任务" detail="从工作区提交任务后，在这里查看进度和日志。"/>}

      </>;
    }} detail={back=>selected?<TaskDetail key={activeKey} task={selected} back={back} {...operations}/>:null}/>
  </section>;
}
