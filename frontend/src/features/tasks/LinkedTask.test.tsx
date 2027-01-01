import {expect,it,vi} from 'vitest';
import {render,screen} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {authorizeLinkedTask,findLinkedTask,LinkedTask} from './LinkedTask';

const reference={taskId:'task-1',requestId:'req-1',sourceSessionId:'original'};
const base={taskId:'task-1',sessionId:'current',requestId:'req-1',originalSessionId:'original',readOnly:true,state:'running'};
it('matches exact task, request, current grant and original session rather than names or time',()=>{
 const foreign={...base,sessionId:'another'};
 const wrongRequest={...base,requestId:'req-other'};
 const wrongOrigin={...base,originalSessionId:'other'};
 expect(findLinkedTask([foreign,wrongOrigin,wrongRequest],'current',reference)).toBeUndefined();
 expect(findLinkedTask([foreign,wrongRequest,base],'current',reference)).toBe(base);
});
it('requires target approval, exact returned ID, and current-session receipt before viewing a missing task', async()=>{
 const approve=vi.fn(async()=>reference.taskId),load=vi.fn(async()=>[base]),links={sessionId:'current',tasks:[],open:vi.fn()};
 expect(await authorizeLinkedTask(links,reference,approve,load)).toBe(base);
 const wrong=vi.fn(async()=>[{...base,sessionId:'other'}]);
 await expect(authorizeLinkedTask(links,reference,approve,wrong)).rejects.toThrow(/未确认本次会话/);
 await expect(authorizeLinkedTask(links,reference,async()=> 'wrong',load)).rejects.toThrow(/身份不一致/);
});
it('offers only read-only inspection for missing grants; never exposes cancellation',async()=>{
 const open=vi.fn();
 const links={sessionId:'current',tasks:[base],open};
 const {rerender}=render(<LinkedTask links={links} reference={reference}/>);
 expect(screen.queryByRole('button',{name:'取消当前任务'})).toBeNull();
 await userEvent.setup().click(screen.getByRole('button',{name:'查看关联任务与日志'}));
 expect(open).toHaveBeenCalledExactlyOnceWith(reference);
 rerender(<LinkedTask links={{...links,tasks:[{...base,originalSessionId:null,sessionId:'wrong',readOnly:false}]}} reference={reference}/>);
 expect(screen.getByRole('button',{name:'申请只读查看关联任务'})).toBeInTheDocument();
 expect(screen.queryByRole('button',{name:'取消当前任务'})).toBeNull();
});
