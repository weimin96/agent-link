import {StrictMode} from 'react';
import {act,fireEvent,render,screen,waitFor} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import type {TerminalRequest,TerminalResponse} from '../../lib/types';
import {TerminalWorkspace} from './TerminalWorkspace';

vi.mock('./NativeTerminalViewport',()=>import('./NativeTerminalViewport.fixture'));

const base64=(bytes:Uint8Array)=>btoa(Array.from(bytes,b=>String.fromCharCode(b)).join(''));
const openReply=(request:TerminalRequest):TerminalResponse=>({terminal_id:request.body.terminal_id,state:'running',cols:request.operation==='open'?request.body.cols:80,rows:request.operation==='open'?request.body.rows:24,idle_lease_seconds:60});
const callCount=(remote:ReturnType<typeof fixture>['remote'],op:TerminalRequest['operation'])=>remote.mock.calls.filter(([request])=>request.operation===op).length;
function fixture(lineEnding:'lf'|'cr'='lf'){
  let exited=false;
  // Real UTF-8 split across byte boundaries, passed to the WiUI boundary.
  const bytes=new TextEncoder().encode('中文shell$\r\n');
  const remote=vi.fn(async(r:TerminalRequest):Promise<TerminalResponse>=>{
    const id=r.body.terminal_id;
    if(r.operation==='open'){exited=false;return {...openReply(r),line_ending:lineEnding};}
    if(r.operation==='read'){
      const start=r.body.cursor,end=Math.min(start+2,bytes.length);
      return {terminal_id:id,start_offset:start,next_offset:end,produced_offset:bytes.length,gap:false,data_b64:base64(bytes.slice(start,end)),state:exited?'exited':'running',exit_code:exited?0:null};
    }
    if(r.operation==='input'){
      const data=atob(r.body.data_b64);
      if(data==='\u0004')exited=true;
      return {terminal_id:id,accepted_bytes:data.length};
    }
    if(r.operation==='close')return {terminal_id:id,state:'closed',exit_code:0};
    return {terminal_id:id,cols:r.body.cols,rows:r.body.rows};
  });
  return {remote,bridge:{remoteTerminal:remote}};
}
const waitRunning=async()=>waitFor(()=>expect(screen.getByLabelText('终端输入')).toBeEnabled());
const allInput=(remote:ReturnType<typeof fixture>['remote'])=>remote.mock.calls.flatMap(([request])=>request.operation==='input'?[atob(request.body.data_b64)]:[]).join('');
const tick=()=>act(()=>new Promise(resolve=>setTimeout(resolve,170)));

it('opens once only when actually visible and allowed, including StrictMode and bridge refreshes',async()=>{
  const {bridge,remote}=fixture();
  const view=render(<StrictMode><TerminalWorkspace bridge={bridge} visible={false} disabled={false}/></StrictMode>);
  expect(callCount(remote,'open')).toBe(0);
  view.rerender(<StrictMode><TerminalWorkspace bridge={bridge} visible disabled={false} openDisabled/></StrictMode>);
  await tick();expect(callCount(remote,'open')).toBe(0);
  view.rerender(<StrictMode><TerminalWorkspace bridge={bridge} visible disabled={false} connected={false}/></StrictMode>);
  await tick();expect(callCount(remote,'open')).toBe(0);
  view.rerender(<StrictMode><TerminalWorkspace bridge={bridge} visible disabled={false}/></StrictMode>);
  await waitRunning();expect(callCount(remote,'open')).toBe(1);
  view.rerender(<StrictMode><TerminalWorkspace bridge={{remoteTerminal:remote}} visible={false} disabled={false}/></StrictMode>);
  await tick();expect(callCount(remote,'close')).toBe(0);
  view.rerender(<StrictMode><TerminalWorkspace bridge={{remoteTerminal:remote}} visible disabled={false}/></StrictMode>);
  await waitRunning();expect(callCount(remote,'open')).toBe(1);
  await userEvent.click(screen.getByRole('button',{name:'关闭远程终端'}));
  await waitFor(()=>expect(screen.getByLabelText('终端输入')).toBeDisabled());
  expect(callCount(remote,'close')).toBe(1);
  view.rerender(<StrictMode><TerminalWorkspace bridge={bridge} visible={false} disabled={false}/></StrictMode>);
  view.rerender(<StrictMode><TerminalWorkspace bridge={bridge} visible disabled={false}/></StrictMode>);
  await tick();expect(callCount(remote,'open')).toBe(1);
  await userEvent.click(screen.getByRole('button',{name:'重新连接终端'}));
  await waitRunning();expect(callCount(remote,'open')).toBe(2);
});

it.each(['lf','cr'] as const)('decodes fragmented UTF-8 and sends ordered native keys for %s line adapter metadata',async(ending)=>{
  const {bridge,remote}=fixture(ending);
  render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await waitRunning();
  await waitFor(()=>expect(screen.getByLabelText('真实终端输出').textContent).toContain('中文shell$'),{timeout:7000});
  expect(allInput(remote)).toBe('');
  const input=screen.getByLabelText('终端输入');
  fireEvent.change(input,{target:{value:'echo fixture'}});
  fireEvent.keyDown(input,{key:'Enter'});
  fireEvent.keyDown(input,{key:'ArrowUp'});
  fireEvent.keyDown(input,{key:'Tab'});
  fireEvent.keyDown(input,{key:'c',ctrlKey:true});
  await waitFor(()=>expect(allInput(remote)).toBe('echo fixture\r\u001b[A\t\u0003'));
  expect(screen.queryByText('申请开启完整终端')).toBeNull();
  await userEvent.click(screen.getByRole('button',{name:'Ctrl+C'}));
  await waitFor(()=>expect(allInput(remote)).toBe('echo fixture\r\u001b[A\t\u0003\u0003'));
},10000);

it('never repeats a denied or uncertain open; uncertain result requires exact close first',async()=>{
  const {bridge,remote}=fixture();
  remote.mockRejectedValueOnce({code:'PERMISSION_DENIED'});
  const view=render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await screen.findByText(/此操作未获授权/);
  view.rerender(<TerminalWorkspace bridge={bridge} disabled={false} visible={false}/>);
  view.rerender(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await tick();expect(callCount(remote,'open')).toBe(1);
  remote.mockRejectedValueOnce({code:'TIMEOUT'});
  await userEvent.click(screen.getByRole('button',{name:'重新连接终端'}));
  await screen.findByText(/开启未确认/);
  expect(screen.queryByRole('button',{name:'重新连接终端'})).toBeNull();
  await tick();expect(callCount(remote,'open')).toBe(2);
  const uncertain=remote.mock.calls.filter(([r])=>r.operation==='open').at(-1)![0].body.terminal_id;
  await userEvent.click(screen.getByRole('button',{name:'核实关闭终端'}));
  await screen.findByRole('button',{name:'重新连接终端'});
  expect(remote).toHaveBeenCalledWith({operation:'close',body:{terminal_id:uncertain}});
  expect(callCount(remote,'open')).toBe(2);
});

it('does not start a new terminal after EOF or when a pending operation loses its granted session',async()=>{
  const {bridge,remote}=fixture();
  const view=render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await waitRunning();
  await userEvent.click(screen.getByRole('button',{name:'Ctrl+D'}));
  await screen.findByRole('button',{name:'重新连接终端'},{timeout:7000});
  view.rerender(<TerminalWorkspace bridge={bridge} disabled={false} visible={false}/>);
  view.rerender(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await tick();expect(callCount(remote,'open')).toBe(1);
  await userEvent.click(screen.getByRole('button',{name:'重新连接终端'}));
  await waitRunning();expect(callCount(remote,'open')).toBe(2);expect(callCount(remote,'close')).toBe(1);
  view.rerender(<TerminalWorkspace bridge={bridge} disabled connected={false} openDisabled inputDisabled closeDisabled/>);
  expect(screen.getByLabelText('终端输入')).toBeDisabled();
  await tick();expect(callCount(remote,'open')).toBe(2);
},10000);

it('cleans up an in-flight successful open on real unmount without reopening after a stale response',async()=>{
  let finish:(r:TerminalResponse)=>void=()=>{};
  const {bridge,remote}=fixture();
  remote.mockImplementationOnce(async()=>new Promise<TerminalResponse>(resolve=>{finish=resolve;}));
  const view=render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await waitFor(()=>expect(callCount(remote,'open')).toBe(1));
  const request=remote.mock.calls[0]![0];
  view.unmount();
  await act(async()=>finish(openReply(request)));
  expect(remote).toHaveBeenCalledWith({operation:'close',body:{terminal_id:request.body.terminal_id}});
  expect(callCount(remote,'open')).toBe(1);
});

it('never auto-reopens a previously attempted exact session after a workbench remount',async()=>{
  const {bridge,remote}=fixture();
  const first=render(<TerminalWorkspace bridge={bridge} disabled={false} sessionKey="fixture-session-remount"/>);
  await waitRunning();
  first.unmount();
  expect(callCount(remote,'close')).toBe(1);
  const same=render(<TerminalWorkspace bridge={bridge} disabled={false} sessionKey="fixture-session-remount"/>);
  await tick();expect(callCount(remote,'open')).toBe(1);
  await waitFor(()=>expect(screen.getByRole('button',{name:'重新连接终端'})).toBeEnabled());
  same.unmount();
  render(<TerminalWorkspace bridge={bridge} disabled={false} sessionKey="different-session"/>);
  await waitRunning();expect(callCount(remote,'open')).toBe(2);
});

it('does not auto-open when remote admission is not authoritative',async()=>{
  const {bridge,remote}=fixture();
  const view=render(<TerminalWorkspace bridge={bridge} disabled={false} autoOpenAllowed={false}/>);
  await tick();expect(callCount(remote,'open')).toBe(0);
  await waitFor(()=>expect(screen.getByRole('button',{name:'连接终端'})).toBeEnabled());
  view.rerender(<TerminalWorkspace bridge={bridge} disabled={false} autoOpenAllowed/>);
  await waitRunning();expect(callCount(remote,'open')).toBe(1);
});


it('serializes typed bytes behind the exact outstanding ACK, never replays unknown input or sends subsequent keys',async()=>{
  const {bridge,remote}=fixture();
  const original=remote.getMockImplementation()!;
  let finish:(reply:TerminalResponse)=>void=()=>{};
  remote.mockImplementation(async request=>request.operation==='input'?new Promise(resolve=>{finish=resolve;}):original(request));
  render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await waitRunning();
  const input=screen.getByLabelText('终端输入');
  fireEvent.change(input,{target:{value:'one'}});
  await waitFor(()=>expect(allInput(remote)).toBe('one'));
  fireEvent.change(input,{target:{value:'two'}});
  fireEvent.keyDown(input,{key:'Enter'});
  await tick();expect(allInput(remote)).toBe('one');
  const id=remote.mock.calls.find(([r])=>r.operation==='open')![0].body.terminal_id;
  await act(async()=>finish({terminal_id:id,accepted_bytes:3}));
  await waitFor(()=>expect(allInput(remote)).toBe('onetwo\r'));
  fireEvent.change(input,{target:{value:'never send'}});
  await act(async()=>finish({terminal_id:'different-terminal',accepted_bytes:4}));
  await screen.findByText(/输入未确认/);
  expect(input).toBeDisabled();
  await tick();expect(allInput(remote)).toBe('onetwo\r');
});

it('bounds in-flight plus pending input, fails safely on overflow instead of dropping part of a command',async()=>{
  const {bridge,remote}=fixture();
  const original=remote.getMockImplementation()!;
  let finish:(reply:TerminalResponse)=>void=()=>{};
  remote.mockImplementation(async request=>request.operation==='input'?new Promise(resolve=>{finish=resolve;}):original(request));
  render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await waitRunning();
  const input=screen.getByLabelText('终端输入');
  fireEvent.change(input,{target:{value:'a'.repeat(8191)}});
  await waitFor(()=>expect(allInput(remote)).toHaveLength(8191));
  fireEvent.change(input,{target:{value:'b'}});
  fireEvent.keyDown(input,{key:'Enter'});
  await screen.findByText(/输入队列已满/);
  expect(input).toBeDisabled();
  const id=remote.mock.calls.find(([r])=>r.operation==='open')![0].body.terminal_id;
  await act(async()=>finish({terminal_id:id,accepted_bytes:8191}));
  await tick();expect(allInput(remote)).toHaveLength(8191);
});

it('drops unsent input after hidden or paused and does not replay after resuming',async()=>{
  const {bridge,remote}=fixture();
  const original=remote.getMockImplementation()!;
  let finish:(reply:TerminalResponse)=>void=()=>{};
  remote.mockImplementation(async request=>request.operation==='input'?new Promise(resolve=>{finish=resolve;}):original(request));
  const view=render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await waitRunning();
  const input=screen.getByLabelText('终端输入');
  fireEvent.change(input,{target:{value:'partial'}});
  await waitFor(()=>expect(allInput(remote)).toBe('partial'));
  fireEvent.change(input,{target:{value:'not sent'}});
  view.rerender(<TerminalWorkspace bridge={bridge} disabled={false} inputDisabled/>);
  const id=remote.mock.calls.find(([r])=>r.operation==='open')![0].body.terminal_id;
  await act(async()=>finish({terminal_id:id,accepted_bytes:7}));
  view.rerender(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  expect(input).toBeDisabled();
  await tick();expect(allInput(remote)).toBe('partial');
  expect(screen.getByText(/未发送的按键已丢弃/)).toBeVisible();
});

it('does not display an unknown control string suffix after lost output bytes',async()=>{
  const {bridge,remote}=fixture();
  const original=remote.getMockImplementation()!;
  remote.mockImplementation(async r=>r.operation==='read'?{
    terminal_id:r.body.terminal_id,start_offset:18,next_offset:25,produced_offset:25,gap:true,data_b64:btoa('payload'),state:'running',exit_code:null
  }:original(r));
  render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await screen.findByText(/输出丢失 18 字节/);
  expect(screen.getByLabelText('真实终端输出')).not.toHaveTextContent('payload');
  expect(screen.getByLabelText('终端输入')).toBeDisabled();
  expect(allInput(remote)).toBe('');
  expect(screen.getByRole('button',{name:'核实关闭终端'})).toBeEnabled();
});

it('debounces fit dimensions for the exact terminal and never resizes when input access is revoked',async()=>{
  const {bridge,remote}=fixture();
  const view=render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await waitRunning();
  const input=screen.getByLabelText('终端输入');
  act(()=>{
    input.dispatchEvent(new CustomEvent('fixture-resize',{detail:{cols:90,rows:25}}));
    input.dispatchEvent(new CustomEvent('fixture-resize',{detail:{cols:101,rows:32}}));
  });
  const id=remote.mock.calls.find(([r])=>r.operation==='open')![0].body.terminal_id;
  await waitFor(()=>expect(remote).toHaveBeenCalledWith({operation:'resize',body:{terminal_id:id,cols:101,rows:32}}));
  expect(callCount(remote,'resize')).toBe(1);
  act(()=>input.dispatchEvent(new CustomEvent('fixture-resize',{detail:{cols:120,rows:40}})));
  view.rerender(<TerminalWorkspace bridge={bridge} disabled={false} inputDisabled/>);
  await tick();expect(callCount(remote,'resize')).toBe(1);
  expect(input).toBeDisabled();
});

it('reports rejected clipboard content without sending anything',async()=>{
  const {bridge,remote}=fixture();
  render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await waitRunning();
  act(()=>screen.getByLabelText('终端输入').dispatchEvent(new CustomEvent('fixture-reject',{detail:'unsafe-paste'})));
  expect(screen.getByText(/仅允许单行普通文本/)).toBeVisible();
  await tick();expect(allInput(remote)).toBe('');
  fireEvent.change(screen.getByLabelText('终端输入'),{target:{value:'ok'}});
  await waitFor(()=>expect(screen.queryByText(/仅允许单行普通文本/)).toBeNull());
  expect(allInput(remote)).toBe('ok');
});

it('reconciles the original fit when the viewport changes back during a resize flight',async()=>{
  const {bridge,remote}=fixture();
  const original=remote.getMockImplementation()!;
  let finish:(reply:TerminalResponse)=>void=()=>{};
  remote.mockImplementation(async r=>r.operation==='resize'&&r.body.cols===100
    ?new Promise(resolve=>{finish=resolve;})
    :original(r));
  render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await waitRunning();
  const input=screen.getByLabelText('终端输入');
  act(()=>input.dispatchEvent(new CustomEvent('fixture-resize',{detail:{cols:100,rows:30}})));
  const id=remote.mock.calls.find(([r])=>r.operation==='open')![0].body.terminal_id;
  await waitFor(()=>expect(remote).toHaveBeenCalledWith({operation:'resize',body:{terminal_id:id,cols:100,rows:30}}));
  act(()=>input.dispatchEvent(new CustomEvent('fixture-resize',{detail:{cols:80,rows:24}})));
  await act(async()=>finish({terminal_id:id,cols:100,rows:30}));
  await waitFor(()=>expect(remote).toHaveBeenCalledWith({operation:'resize',body:{terminal_id:id,cols:80,rows:24}}));
  expect(callCount(remote,'resize')).toBe(2);
});

it.each(['wrong id','wrong length','invalid state'] as const)('stops on invalid output receipt: %s',async defect=>{
  const {bridge,remote}=fixture();
  const original=remote.getMockImplementation()!;
  remote.mockImplementation(async r=>{
    if(r.operation!=='read')return original(r);
    const receipt={terminal_id:r.body.terminal_id,start_offset:0,next_offset:1,produced_offset:1,gap:false,data_b64:btoa('x'),state:'running',exit_code:null} as TerminalResponse;
    if(defect==='wrong id')receipt.terminal_id='other';
    return (defect==='wrong length'?{...receipt,next_offset:2,produced_offset:2}:defect==='invalid state'?{...receipt,state:'alien'}:receipt) as TerminalResponse;
  });
  render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await screen.findByText(/输出未确认/);
  expect(screen.getByLabelText('终端输入')).toBeDisabled();
  expect(allInput(remote)).toBe('');
  expect(screen.getByRole('button',{name:'核实关闭终端'})).toBeEnabled();
});


it('shows font settings and only exact acknowledged PTY dimensions in a WiUI popover',async()=>{
  const {bridge,remote}=fixture(),user=userEvent.setup();
  const original=remote.getMockImplementation()!;
  let finish:(reply:TerminalResponse)=>void=()=>{};
  remote.mockImplementation(async r=>r.operation==='resize'?new Promise(resolve=>{finish=resolve;}):original(r));
  render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await waitRunning();
  const trigger=screen.getByRole('button',{name:'终端设置'});
  trigger.focus();await user.keyboard('{Enter}');
  const settings=await screen.findByRole('dialog',{name:'终端设置'});
  expect(settings).toHaveTextContent('字号');expect(settings).toHaveTextContent('终端尺寸');
  expect(screen.getByLabelText('终端尺寸')).toHaveTextContent('80 × 24');
  const input=screen.getByLabelText('终端输入');
  act(()=>input.dispatchEvent(new CustomEvent('fixture-resize',{detail:{cols:103,rows:23}})));
  const id=remote.mock.calls.find(([r])=>r.operation==='open')![0].body.terminal_id;
  await waitFor(()=>expect(remote).toHaveBeenCalledWith({operation:'resize',body:{terminal_id:id,cols:103,rows:23}}));
  expect(screen.getByLabelText('终端尺寸')).toHaveTextContent(/^80 × 24$/);
  await act(async()=>finish({terminal_id:id,cols:103,rows:23}));
  await waitFor(()=>expect(screen.getByLabelText('终端尺寸')).toHaveTextContent('103 × 23'));
  expect(screen.getByLabelText('终端尺寸')).not.toHaveTextContent('待确认');
  await user.selectOptions(screen.getByRole('combobox',{name:'阅读字号'}),'14');
  expect(allInput(remote)).toBe('');
  await user.selectOptions(screen.getByRole('combobox',{name:'阅读字号'}),'13');
  await user.keyboard('{Escape}');await waitFor(()=>expect(screen.queryByRole('dialog',{name:'终端设置'})).toBeNull());expect(trigger).toHaveFocus();
});

it('does not advertise measured defaults as confirmed remote dimensions when no terminal is authorized',async()=>{
  const {bridge,remote}=fixture(),user=userEvent.setup();
  render(<TerminalWorkspace bridge={bridge} disabled/>);
  await user.click(screen.getByRole('button',{name:'终端设置'}));
  expect(await screen.findByRole('dialog',{name:'终端设置'})).toBeVisible();
  expect(screen.getByLabelText('终端尺寸')).toHaveTextContent('未连接');
  expect(screen.getByLabelText('终端尺寸')).not.toHaveTextContent('80 × 24');
  expect(callCount(remote,'open')).toBe(0);
});

it('retains the latest exact confirmed size during rapid local changes and rejects a mismatched resize receipt',async()=>{
  const {bridge,remote}=fixture(),user=userEvent.setup();
  const original=remote.getMockImplementation()!;
  const acks:Array<(r:TerminalResponse)=>void>=[];
  remote.mockImplementation(async request=>request.operation==='resize'?new Promise(resolve=>acks.push(resolve)):original(request));
  render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await waitRunning();
  await user.click(screen.getByRole('button',{name:'终端设置'}));
  const display=screen.getByLabelText('终端尺寸'),input=screen.getByLabelText('终端输入');
  const observed:string[]=[];
  const observer=new MutationObserver(()=>observed.push(display.textContent??''));
  observer.observe(display,{subtree:true,characterData:true,childList:true});
  const id=remote.mock.calls.find(([r])=>r.operation==='open')![0].body.terminal_id;
  const resize=(cols:number,rows:number)=>act(()=>input.dispatchEvent(new CustomEvent('fixture-resize',{detail:{cols,rows}})));
  try{
    resize(70,21);
    await waitFor(()=>expect(acks).toHaveLength(1));
    resize(94,29);resize(101,32);
    expect(display).toHaveTextContent(/^80 × 24$/);
    await act(async()=>acks[0]!({terminal_id:id,cols:70,rows:21}));
    expect(display).toHaveTextContent(/^70 × 21$/);
    await waitFor(()=>expect(acks).toHaveLength(2));
    await act(async()=>acks[1]!({terminal_id:'wrong-terminal',cols:101,rows:32}));
    expect(display).toHaveTextContent(/^70 × 21$/);
    expect(screen.getByText(/尺寸未确认/)).toBeVisible();
    resize(102,32);await waitFor(()=>expect(acks).toHaveLength(3));
    await act(async()=>acks[2]!({terminal_id:id,cols:102,rows:32}));
    expect(display).toHaveTextContent(/^102 × 32$/);
    expect(screen.queryByText(/尺寸未确认/)).toBeNull();
    expect(observed.every(text=>['80 × 24','70 × 21','102 × 32'].includes(text))).toBe(true);
  }finally{observer.disconnect();}
});

it('invalidates an old dimensions epoch on read loss, waits for a fresh ACK and resets on a different session key',async()=>{
  const {bridge,remote}=fixture(),user=userEvent.setup();
  const original=remote.getMockImplementation()!;
  const acks:Array<(r:TerminalResponse)=>void>=[];
  remote.mockImplementation(async request=>request.operation==='resize'?new Promise(resolve=>acks.push(resolve)):original(request));
  const view=render(<TerminalWorkspace bridge={bridge} disabled={false} sessionKey="dimensions-session-A"/>);
  await waitRunning();await user.click(screen.getByRole('button',{name:'终端设置'}));
  const display=screen.getByLabelText('终端尺寸');
  const id=remote.mock.calls.find(([r])=>r.operation==='open')![0].body.terminal_id;
  act(()=>screen.getByLabelText('终端输入').dispatchEvent(new CustomEvent('fixture-resize',{detail:{cols:91,rows:30}})));
  await waitFor(()=>expect(acks).toHaveLength(1));
  view.rerender(<TerminalWorkspace bridge={bridge} disabled={false} connected={false} sessionKey="dimensions-session-A"/>);
  expect(display).not.toHaveTextContent(/×/);
  view.rerender(<TerminalWorkspace bridge={bridge} disabled={false} connected sessionKey="dimensions-session-A"/>);
  expect(display).not.toHaveTextContent(/×/);
  await act(async()=>acks[0]!({terminal_id:id,cols:91,rows:30}));
  expect(display).not.toHaveTextContent(/×/);
  await waitFor(()=>expect(acks).toHaveLength(2));
  await act(async()=>acks[1]!({terminal_id:id,cols:91,rows:30}));
  expect(display).toHaveTextContent(/^91 × 30$/);
  act(()=>screen.getByLabelText('终端输入').dispatchEvent(new CustomEvent('fixture-resize',{detail:{cols:100,rows:24}})));
  await waitFor(()=>expect(acks).toHaveLength(3));
  view.rerender(<TerminalWorkspace bridge={bridge} disabled={false} sessionKey="dimensions-session-B"/>);
  await waitRunning();
  await user.click(screen.getByRole('button',{name:'终端设置'}));
  const newDisplay=screen.getByLabelText('终端尺寸');
  expect(newDisplay).toHaveTextContent(/^80 × 24$/);
  await act(async()=>acks[2]!({terminal_id:id,cols:100,rows:24}));
  expect(newDisplay).toHaveTextContent(/^80 × 24$/);
  expect(remote).toHaveBeenCalledWith({operation:'close',body:{terminal_id:id}});
});

it('backs off an idle read-only observer, wakes for input/focus and does not read a hidden tab',async()=>{
  vi.useFakeTimers();
  let shown=true;
  const visibility=vi.spyOn(document,'visibilityState','get').mockImplementation(()=>shown?'visible':'hidden');
  const remote=vi.fn(async(r:TerminalRequest):Promise<TerminalResponse>=>{
    if(r.operation==='open')return openReply(r);
    if(r.operation==='read')return {terminal_id:r.body.terminal_id,start_offset:0,next_offset:0,produced_offset:0,gap:false,data_b64:'',state:'running',exit_code:null};
    if(r.operation==='input')return {terminal_id:r.body.terminal_id,accepted_bytes:atob(r.body.data_b64).length};
    if(r.operation==='close')return {terminal_id:r.body.terminal_id,state:'closed',exit_code:0};
    return {terminal_id:r.body.terminal_id,cols:r.body.cols,rows:r.body.rows};
  });
  const reads=()=>remote.mock.calls.filter(([request])=>request.operation==='read').length;
  const bridge={remoteTerminal:remote};
  const advance=(ms:number)=>act(async()=>{await vi.advanceTimersByTimeAsync(ms);});
  const view=render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  try{
    await act(async()=>{await vi.dynamicImportSettled();});
    await advance(1);await advance(1);await advance(3500);expect(reads()).toBeGreaterThan(0);
    const idle=reads();await advance(3000);expect(reads()-idle).toBe(3);
    const beforeInput=reads();fireEvent.keyDown(screen.getByLabelText('终端输入'),{key:'Enter'});
    await advance(30);expect(reads()).toBeGreaterThan(beforeInput);
    expect(remote.mock.calls.some(([r])=>r.operation==='input')).toBe(true);
    shown=false;fireEvent(document,new Event('visibilitychange'));await advance(2000);
    const hidden=reads();await advance(3000);expect(reads()-hidden).toBe(3);
    window.dispatchEvent(new Event('focus'));await advance(1);expect(reads()-hidden).toBe(3);
    shown=true;fireEvent(document,new Event('visibilitychange'));await advance(1);
    expect(reads()-hidden).toBeGreaterThan(3);
    view.rerender(<TerminalWorkspace bridge={bridge} disabled={false} visible={false}/>);
    const hiddenTab=reads();await advance(5000);expect(reads()).toBe(hiddenTab);
    view.rerender(<TerminalWorkspace bridge={bridge} disabled={false} visible/>);
    await advance(1);expect(reads()).toBeGreaterThan(hiddenTab);
  }finally{view.unmount();visibility.mockRestore();vi.useRealTimers();}
});

it('a slow outstanding read cannot overlap after hiding and restoring the terminal tab',async()=>{
  let fulfill!:(reply:TerminalResponse)=>void;
  let firstId='';
  let readCalls=0;
  const first=new Promise<TerminalResponse>(resolve=>{fulfill=resolve;});
  const remote=vi.fn(async(r:TerminalRequest):Promise<TerminalResponse>=>{
    if(r.operation==='open')return openReply(r);
    if(r.operation==='read'){
      firstId=r.body.terminal_id;
      readCalls++;
      if(readCalls===1)return first;
      return {terminal_id:firstId,start_offset:r.body.cursor,next_offset:r.body.cursor,produced_offset:r.body.cursor,gap:false,data_b64:'',state:'running',exit_code:null};
    }
    if(r.operation==='close')return {terminal_id:r.body.terminal_id,state:'closed',exit_code:0};
    if(r.operation==='input')return {terminal_id:r.body.terminal_id,accepted_bytes:atob(r.body.data_b64).length};
    return {terminal_id:r.body.terminal_id,cols:r.body.cols,rows:r.body.rows};
  });
  const bridge={remoteTerminal:remote};
  const view=render(<TerminalWorkspace bridge={bridge} visible disabled={false}/>);
  await waitFor(()=>expect(readCalls).toBe(1));
  view.rerender(<TerminalWorkspace bridge={bridge} visible={false} disabled={false}/>);
  view.rerender(<TerminalWorkspace bridge={bridge} visible disabled={false}/>);
  window.dispatchEvent(new Event('focus'));
  await tick();expect(readCalls).toBe(1);
  await act(async()=>fulfill({terminal_id:firstId,start_offset:0,next_offset:0,produced_offset:0,gap:false,data_b64:'',state:'running',exit_code:null}));
  await waitFor(()=>expect(readCalls).toBeGreaterThan(1));
  view.unmount();
});
