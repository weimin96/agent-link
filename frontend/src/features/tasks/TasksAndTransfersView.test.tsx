import {useState} from 'react';
import {useTaskNavigation} from './useTaskNavigation';
import { render, screen } from '@testing-library/react';
import { describe, it, expect, vi } from 'vitest';
import userEvent from '@testing-library/user-event';
import { TasksAndTransfersView } from './TasksAndTransfersView';
import type { TaskItem } from '../../lib/types';

describe('历史任务', () => {
  it('历史任务即使状态显示运行中也不能取消', () => {
    const task: TaskItem = {id:'old',sessionId:'session-old',name:'build-check',deviceAlias:'target',durationLabel:'—',state:'running',exitCode:null,truncated:false,logs:[],historyReadOnly:true};
    render(<TasksAndTransfersView tasks={[task]} selectedTaskId="session-old:old" taskViewMode="detail" onBack={vi.fn()} onSelectTask={vi.fn()} onCancelTask={vi.fn()}/>);
    expect(screen.getByText('历史 · 只读')).toBeInTheDocument();
    expect(screen.queryByRole('button',{name:"取消"})).not.toBeInTheDocument();
  });
  it('loads earlier pages separately from live tail and jumps to the latest',async()=>{
    const task:TaskItem={id:'now',sessionId:'session',name:'build',deviceAlias:'target',durationLabel:'—',state:'succeeded',exitCode:0,truncated:true,cacheTruncated:true,logStartOffset:4096,nextOffset:8192,logs:['tail'],totalOutputBytes:8192};
    const earlier=vi.fn(async()=>({offset:0,next_offset:4096,data:'earlier',truncated:false}));
    const latest=vi.fn();
    render(<TasksAndTransfersView tasks={[task]} selectedTaskId="session:now" taskViewMode="detail" onBack={vi.fn()} onSelectTask={vi.fn()} onCancelTask={vi.fn()} onReadEarlier={earlier} onJumpToLatest={latest}/>);
    const user=userEvent.setup();
    await user.click(await screen.findByRole('button',{name:'加载更早日志'}));
    expect(await screen.findByText('earlier')).toBeInTheDocument();
    expect(earlier).toHaveBeenCalledWith(task,4096);
    await user.click(screen.getByRole('button',{name:'跳到最新'}));
    expect(screen.getByText('tail')).toBeInTheDocument();
    await user.type(screen.getByRole('textbox',{name:'查找当前日志'}),'tail');
    expect(screen.getByText('当前窗口 1 处匹配')).toBeInTheDocument();
    expect(screen.getByText('tail').tagName).toBe('MARK');
    expect(latest).toHaveBeenCalledWith(task);
  });
});
it('does not silently display the first unrelated task if the exact selected receipt disappears',()=>{
 const task:TaskItem={id:'old',sessionId:'now',name:'unrelated',deviceAlias:'target',durationLabel:'—',state:'succeeded',exitCode:0,truncated:false,logs:['unrelated log']};
 render(<TasksAndTransfersView tasks={[task]} selectedTaskId="now:missing" taskViewMode="detail" onBack={vi.fn()} onSelectTask={vi.fn()} onCancelTask={vi.fn()}/>);
 expect(screen.queryByText('unrelated log')).toBeNull();
});

it('opens the exact selected receipt, offers a keyboard return, and separates evidence from output',async()=>{
 const tasks:TaskItem[]=Array.from({length:14},(_,i)=>({id:String(i),sessionId:'session',name:'任务 '+i,deviceAlias:'测试设备',durationLabel:'2s',state:'succeeded',exitCode:0,truncated:false,logs:['输出 '+i]}));
 function TestDesk(){
   const nav=useTaskNavigation();
   const [show,setShow]=useState(true);
   return <><button onClick={()=>setShow(s=>!s)}>切换工作区</button>{show&&<TasksAndTransfersView tasks={tasks} selectedTaskId={nav.id} taskViewMode={nav.mode} onBack={nav.back} onSelectTask={nav.select} onCancelTask={()=>{}}/>}</>;
 }
 render(<TestDesk/>);
 const user=userEvent.setup();
 await user.click(screen.getByRole('button',{name:'任务 1'}));
 expect(screen.getByRole('tab',{name:'输出日志'})).toHaveAttribute('aria-selected','true');
 expect(await screen.findByLabelText('任务增量日志输出')).toHaveTextContent('输出 1');
 await user.click(screen.getByRole('tab',{name:'执行凭证'}));
 expect(screen.getByText(/尚未收到结构化执行凭证/)).toBeVisible();
 expect(screen.queryByRole('region',{name:'任务增量日志输出'})).toBeNull();
 const split=screen.getByRole('separator',{name:'任务列表宽度'});
 split.focus();const before=Number(split.getAttribute('aria-valuenow'));await user.keyboard('{ArrowRight}');
 expect(Number(split.getAttribute('aria-valuenow'))).toBeGreaterThan(before);
 await user.click(screen.getByRole('button',{name:'返回任务列表'}));
 expect(screen.getByRole('button',{name:'任务 1'})).toHaveFocus();
 const expectedWidth=split.getAttribute('aria-valuenow');
 await user.click(screen.getByRole('button',{name:'切换工作区'}));
 await user.click(screen.getByRole('button',{name:'切换工作区'}));
 expect(screen.getByRole('button',{name:'任务 1'})).toHaveAttribute('aria-pressed','true');
 expect(screen.getByLabelText('任务工作区').firstElementChild).toHaveAttribute('data-detail','false');
 expect(screen.getByRole('separator',{name:'任务列表宽度'})).toHaveAttribute('aria-valuenow',expectedWidth);
 await user.click(screen.getByRole('button',{name:'任务 1'}));
 expect(screen.getByLabelText('任务工作区').firstElementChild).toHaveAttribute('data-detail','true');
});
