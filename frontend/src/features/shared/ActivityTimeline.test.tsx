import {render,screen,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {it,expect} from 'vitest';
import {ActivityTimeline} from './ActivityTimeline';
import type {SharedHistoryRecord,AuditEntry} from '../../lib/types';
const receipt=(seq:number,session_id:string):SharedHistoryRecord=>({seq,at_ms:1000+seq,session_id,device_id:'device',payload:{kind:'task',task_id:'task-'+seq,request_id:'same-request',action_name:'build',state:'succeeded',exit_code:0,history_read_only:false}});
const audit=(eventId:string,scope?:AuditEntry['scope']):AuditEntry=>({eventId,scope,actor:'local-controller',action:'task.request',decision:'prepared_not_confirmed',result:'same-request',at:'2026-12-27T00:00:00Z'});
it('filters current session and associates only exact session + request without guessing old audit',async()=>{
  render(<ActivityTimeline sessionId="a" records={[receipt(1,'a'),receipt(2,'b')]} audit={[audit('a',{session_id:'a',request_id:'same-request'}),audit('b',{session_id:'b',request_id:'same-request'}),audit('legacy')]}/>);
  const user=userEvent.setup();
  const list=screen.getByRole('list',{name:'共享协助时间轴'});
  expect(within(list).getAllByRole('listitem')).toHaveLength(2);
  expect(within(list).getAllByText(/查看关联记录/)).toHaveLength(2);
  await user.click(within(list).getAllByRole('button',{name:'查看关联记录'})[0]!);
  expect(within(list).getAllByRole('listitem')).toHaveLength(2);
  await user.click(screen.getByRole('button',{name:'取消关联筛选'}));
  await user.selectOptions(screen.getByLabelText('筛选协助会话'),'unbound');
  expect(within(list).getAllByRole('listitem')).toHaveLength(1);
  expect(within(list).getByText(/尚未关联会话/)).toBeInTheDocument();
  expect(within(list).queryByRole('button',{name:'查看关联记录'})).not.toBeInTheDocument();
});
it('shows pending request as unknown, not a completed or rejected event',()=>{
  render(<ActivityTimeline pending={[{session_id:'a',device_id:'dev',request_id:'r',action_name:'build-check',created_at_ms:1,retry_without_args:false,confirmed_task_id:null}]}/>);
  expect(screen.getByText(/受理结果待核实/)).toBeInTheDocument();
  expect(screen.queryByText('成功')).not.toBeInTheDocument();
});

it('reveals metadata only after explicit disclosure without losing the original receipt',async()=>{
  render(<ActivityTimeline records={[receipt(1,'a')]}/>);
  const trigger=screen.getByRole('button',{name:'高级：记录元数据'});
  expect(trigger).toHaveAttribute('aria-expanded','false');
  await userEvent.setup().click(trigger);
  expect(trigger).toHaveAttribute('aria-expanded','true');
  expect(screen.getByText(/same-request/)).toBeVisible();
  await userEvent.setup().click(trigger);
  expect(trigger).toHaveAttribute('aria-expanded','false');
});
