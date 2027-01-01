import {StrictMode} from 'react';
import {act,render,screen,waitFor} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import type {TerminalRequest,TerminalResponse} from '../../lib/types';
import {TerminalWorkspace} from './TerminalWorkspace';

const base64=(bytes:Uint8Array)=>btoa(Array.from(bytes,b=>String.fromCharCode(b)).join(''));
const openReply=(request:TerminalRequest):TerminalResponse=>({terminal_id:request.body.terminal_id,state:'running',cols:80,rows:24,idle_lease_seconds:60});
const callCount=(remote:ReturnType<typeof fixture>['remote'],op:TerminalRequest['operation'])=>remote.mock.calls.filter(([request])=>request.operation===op).length;
function fixture(lineEnding:'lf'|'cr'='lf'){
  let exited=false;
  // Real UTF-8 split across byte and ANSI sequence boundaries.
  const bytes=new TextEncoder().encode('中\u001b[?1034h文\u001b]52;c;never-show\u0007\u001b[32mshell$\u001b[0m\r\n');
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

it.each(['lf','cr'] as const)('renders split ANSI/UTF-8 safely, keeps real output, and sends negotiated %s input',async(ending)=>{
  const {bridge,remote}=fixture(ending);
  // Return the fragmented fixture rapidly with one stable read cursor, then
  // validate the UI shows actual text and none of the OSC payload/ESC syntax.
  render(<TerminalWorkspace bridge={bridge} disabled={false}/>);
  await waitRunning();
  await waitFor(()=>expect(screen.getByLabelText('真实终端输出').textContent).toContain('中文shell$'),{timeout:7000});
  const text=screen.getByLabelText('真实终端输出').textContent;
  expect(text).not.toMatch(/never-show|1034h|\\u\{1b\}/);expect(text).not.toContain('\u001b');
  await userEvent.type(screen.getByLabelText('终端输入'),'echo fixture{enter}');
  await waitFor(()=>expect(remote).toHaveBeenCalledWith({operation:'input',body:{terminal_id:remote.mock.calls.find(([r])=>r.operation==='open')![0].body.terminal_id,data_b64:btoa('echo fixture'+(ending==='cr'?'\r':'\n'))}}));
  expect(screen.queryByText('申请开启完整终端')).toBeNull();
  await waitRunning();await userEvent.click(screen.getByRole('button',{name:'Ctrl+C'}));
  expect(remote.mock.calls.filter(([r])=>r.operation==='input').at(-1)?.[0]).toMatchObject({body:{data_b64:btoa('\u0003')}});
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
  expect(screen.getByRole('button',{name:'重新连接终端'})).toBeEnabled();
  same.unmount();
  render(<TerminalWorkspace bridge={bridge} disabled={false} sessionKey="different-session"/>);
  await waitRunning();expect(callCount(remote,'open')).toBe(2);
});

it('does not auto-open when remote admission is not authoritative',async()=>{
  const {bridge,remote}=fixture();
  const view=render(<TerminalWorkspace bridge={bridge} disabled={false} autoOpenAllowed={false}/>);
  await tick();expect(callCount(remote,'open')).toBe(0);
  expect(screen.getByRole('button',{name:'连接终端'})).toBeEnabled();
  view.rerender(<TerminalWorkspace bridge={bridge} disabled={false} autoOpenAllowed/>);
  await waitRunning();expect(callCount(remote,'open')).toBe(1);
});
