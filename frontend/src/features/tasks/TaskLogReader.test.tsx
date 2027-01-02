import {render,screen,waitFor} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {it,expect,vi} from 'vitest';
import {TaskLogReader} from './TaskLogReader';
vi.mock('../remote/NativeTerminalViewport',()=>import('../remote/NativeTerminalViewport.fixture'));
import type {LogSearchRequest} from '../../lib/types';
it('searches persisted snapshots rather than visible tail and navigates exact offsets',async()=>{
  const searchAll=vi.fn(async ({offset}:LogSearchRequest)=>offset===0
    ?{offset:0,next_offset:10,end:20,matches:[3],truncated:false}
    :{offset:10,next_offset:20,end:20,matches:[12],truncated:false});
  const readNext=vi.fn(async(offset:number)=>({offset,next_offset:offset+3,data:'中',truncated:false,total_output_bytes:20}));
  render(<TaskLogReader page={{offset:17,next_offset:20,data:'end',truncated:false}} label="日志" searchAll={searchAll} readNext={readNext}/>);
  const user=userEvent.setup();
  await user.type(screen.getByRole('textbox',{name:'查找当前日志'}),'中');
  await user.click(screen.getByRole('button',{name:'查找完整已保存日志'}));
  expect(await screen.findByText(/已搜索完整快照 · 20\/20 B · 2 处匹配/)).toBeInTheDocument();
  expect(searchAll).toHaveBeenLastCalledWith({query:'中',offset:10,end:20});
  await user.click(screen.getByRole('button',{name:'定位 3 B'}));
  await waitFor(()=>expect(readNext).toHaveBeenCalledWith(3));
  expect(screen.getByLabelText('日志')).toHaveTextContent('中');
});
it('does not adopt a search response after user cancels or changes the keyword',async()=>{
  let finish: (value:import('../../lib/types').LogSearchPage)=>void=()=>{};
  const searchAll=vi.fn(()=>new Promise<import('../../lib/types').LogSearchPage>(resolve=>{finish=resolve;}));
  render(<TaskLogReader page={{offset:0,next_offset:3,data:'abc',truncated:false}} label="日志" searchAll={searchAll}/>);
  const user=userEvent.setup();
  const input=screen.getByRole('textbox',{name:'查找当前日志'});
  await user.type(input,'a');
  await user.click(screen.getByRole('button',{name:'查找完整已保存日志'}));
  await user.click(screen.getByRole('button',{name:'停止搜索'}));
  await user.clear(input);
  await user.type(input,'b');
  finish({offset:0,next_offset:3,end:3,matches:[0],truncated:false});
  await waitFor(()=>expect(screen.getByRole('button',{name:'查找完整已保存日志'})).toBeEnabled());
  expect(screen.queryByText(/已搜索完整快照/)).not.toBeInTheDocument();
});
it('pauses following when scrolled away, preserves selection, and indicates new output',async()=>{
 const {fireEvent}=await import('@testing-library/react');
 const first={offset:0,next_offset:3,data:'abc',truncated:false};
 const view=render(<TaskLogReader page={first} label="日志"/>);
 const output=screen.getByRole('region',{name:'日志'});
 Object.defineProperties(output,{scrollHeight:{value:300,configurable:true},clientHeight:{value:100,configurable:true}});
 output.scrollTop=40;fireEvent.scroll(output);
 expect(screen.getByRole('checkbox',{name:'实时滚动'})).not.toBeChecked();
 view.rerender(<TaskLogReader page={{...first,next_offset:6,data:'abcabc'}} label="日志"/>);
 expect(output.scrollTop).toBe(40);
 await userEvent.click(screen.getByRole('button',{name:/有新日志/}));
 expect(screen.getByRole('checkbox',{name:'实时滚动'})).toBeChecked();
});
it('navigates search results beyond the rendering bound without mounting unbounded marks',async()=>{
 const data='x 构建夹具日志 0123\n'.repeat(8192);
 render(<TaskLogReader page={{offset:0,next_offset:new TextEncoder().encode(data).length,data,truncated:false}} label="日志"/>);
 const u=userEvent.setup();await u.type(screen.getByRole('textbox',{name:'查找当前日志'}),'x');
 await u.click(screen.getByRole('button',{name:'上一处匹配'}));
 expect(screen.getByText('8192/8192')).toBeVisible();
 const pre=screen.getByLabelText('日志');
 expect(pre.querySelectorAll('mark').length).toBeLessThanOrEqual(128);
 expect(pre.querySelector('mark[data-current=true]')?.nextSibling?.textContent).toBe(' 构建夹具日志 0123\n');
 await u.click(screen.getByRole('button',{name:'下一处匹配'}));
 expect(screen.getByText('1/8192')).toBeVisible();
});

it('scopes find to the reader, closes it with Escape and returns focus to the output',async()=>{
  const user=userEvent.setup();
  render(<><button>外部工具</button><TaskLogReader label="输出" page={{offset:0,next_offset:3,data:'abc',truncated:false}}/></>);
  const external=screen.getByRole('button',{name:'外部工具'});
  external.focus();await user.keyboard('{Control>}f{/Control}');expect(external).toHaveFocus();
  const output=screen.getByRole('region',{name:'输出'});
  output.focus();await user.keyboard('{Meta>}f{/Meta}');
  expect(screen.getByRole('textbox',{name:'查找当前日志'})).toHaveFocus();
  await user.keyboard('abc{Escape}');
  expect(screen.queryByRole('textbox',{name:'查找当前日志'})).not.toBeInTheDocument();
  expect(output).toHaveFocus();
  await user.keyboard('{Control>}f{/Control}');expect(screen.getByRole('textbox',{name:'查找当前日志'})).toHaveFocus();
});

it('expands reading without concealing session controls and shares the persisted size across readers',async()=>{
  const user=userEvent.setup();
  const page={offset:0,next_offset:1,data:'a',truncated:false};
  const view=render(<><button>断开协助</button><TaskLogReader label="输出" page={page}/></>);
  await user.click(screen.getByRole('button',{name:'放大阅读'}));
  expect(screen.getByRole('button',{name:'还原阅读区'})).toHaveAttribute('aria-pressed','true');
  expect(screen.getByRole('button',{name:'断开协助'})).toBeEnabled();
  const output=screen.getByRole('region',{name:'输出'});expect(output).toHaveFocus();
  await user.keyboard('{Escape}');expect(screen.getByRole('button',{name:'放大阅读'})).toHaveFocus();
  await user.selectOptions(screen.getByRole('combobox',{name:'阅读字号'}),'18');
  expect(output).toHaveStyle({fontSize:'18px'});view.unmount();
  render(<TaskLogReader label="新任务" page={page}/>);
  expect(screen.getByRole('region',{name:'新任务'})).toHaveStyle({fontSize:'18px'});
  await user.selectOptions(screen.getByRole('combobox',{name:'阅读字号'}),'13');
});

it('keeps font size in sync with diff and terminal views, ignoring invalid stored values',async()=>{
  const {DiffReview}=await import('../remote/DiffReview');
  const {TerminalWorkspace}=await import('../remote/TerminalWorkspace');
  const {within}=await import('@testing-library/react');
  localStorage.setItem('devbridge.reading-size','999999');
  const user=userEvent.setup();
  render(<>
    <TaskLogReader label="输出" page={{offset:0,next_offset:1,data:'x',truncated:false}}/>
    <DiffReview files={[{path:'a.txt',before:'old',after:'new'}]}/>
    <TerminalWorkspace bridge={{remoteTerminal:vi.fn()}} disabled/>
  </>);
  const reader=screen.getByRole('region',{name:'输出'});
  expect(reader).toHaveStyle({fontSize:'13px'});
  const terminal=screen.getByRole('region',{name:'命令行'});
  await user.click(within(terminal).getByRole('button',{name:'终端设置'}));
  const terminalSettings=await screen.findByRole('dialog',{name:'终端设置'});
  await user.selectOptions(within(terminalSettings).getByRole('combobox',{name:'阅读字号'}),'16');
  expect(screen.getByRole('region',{name:'文件逐行差异'}).closest('[data-wii-diff-viewer]')).toHaveStyle({fontSize:'16px'});
  expect(reader).toHaveStyle({fontSize:'16px'});
  expect(localStorage.getItem('devbridge.reading-size')).toBe('16');
  await user.selectOptions(within(terminalSettings).getByRole('combobox',{name:'阅读字号'}),'13');
});
