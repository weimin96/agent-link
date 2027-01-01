import {describe,it,expect,vi} from 'vitest';
import {render,screen,fireEvent,waitFor,within} from '@testing-library/react';
import {DualPaneTransfer} from './DualPaneTransfer';
import {transferFileKind} from './TransferFileIcon';
import type {FolderGrant,LocalBrowser} from '../../lib/localBrowser';
function fixture(){
  const local:LocalBrowser={
    choose:vi.fn(async()=>({id:'folder',path:'/fixture'})),
    list:vi.fn(async()=>({entries:['send.txt','second.txt','third.txt'].map(name=>({name,is_dir:false,size_bytes:4,modified_ms:null})),partial:false})),
    resolve:vi.fn(async(_id:string,rel:string)=>'/fixture/'+rel),close:vi.fn(async()=>{}),
  };
  const list=vi.fn(async()=>({entries:[{relative_path:'take.txt',is_dir:false,size_bytes:8},{relative_path:'../outside',is_dir:false,size_bytes:1}],next_cursor:null,has_more:false,partial:false}));
  return {local,list,push:vi.fn(async(_local:string,remote:string):Promise<unknown>=>({relative_path:remote,size_bytes:4,sha256:'a'.repeat(64),transfer_id:'push'})),pull:vi.fn(async(_remote:string,local:string):Promise<unknown>=>({to:local,size_bytes:8,sha256:'b'.repeat(64),transfer_id:'pull'})),read:true,pushable:true,busy:false,acquire:()=>()=>{}};
}
async function openLocal(){fireEvent.click(screen.getByRole('button',{name:'选择本机目录'}));await screen.findByLabelText('选择 send.txt');}
describe('explicit dual pane transfers',()=>{
  it('only visits requested folders and dispatches validated selections in both directions',async()=>{
    const p=fixture();render(<DualPaneTransfer {...p}/>);expect(p.list).not.toHaveBeenCalled();
    await openLocal();fireEvent.click(screen.getByRole('button',{name:'浏览远端目录'}));await screen.findByLabelText('选择 take.txt');
    fireEvent.click(screen.getByLabelText('选择 send.txt'));fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
    await waitFor(()=>expect(p.push).toHaveBeenCalledWith('/fixture/send.txt','send.txt'));
    fireEvent.click(screen.getByLabelText('选择 take.txt'));fireEvent.click(screen.getByRole('button',{name:'下载到本机'}));
    await waitFor(()=>expect(p.pull).toHaveBeenCalledWith('take.txt','/fixture/take.txt'));
    expect(p.local.resolve).toHaveBeenCalledWith('folder','take.txt',true);
    expect(within(screen.getByRole('region',{name:'远端目录'})).queryByText('outside')).toBeNull();
  });
  it('stops a multiselection on the first rejected receipt, without replaying confirmed files',async()=>{
    const p=fixture();p.push.mockResolvedValueOnce({relative_path:'send.txt',size_bytes:4,sha256:'a'.repeat(64),transfer_id:'push'}).mockRejectedValueOnce(Error('拒绝'));
    render(<DualPaneTransfer {...p}/>);await openLocal();
    for(const name of ['send.txt','second.txt','third.txt'])fireEvent.click(screen.getByLabelText('选择 '+name));
    fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
    await screen.findByText(/已确认 1 \/ 3；已停止后续传输/);
    expect(p.push.mock.calls.map(a=>a[1])).toEqual(['send.txt','second.txt']);
    expect(screen.getByLabelText('选择 send.txt')).not.toBeChecked();expect(screen.getByLabelText('选择 third.txt')).toBeChecked();
  });
  it('does not dispatch another file after losing the session or a local folder handle',async()=>{
    const p=fixture();let finish=()=>{};p.push.mockImplementationOnce(()=>new Promise(resolve=>{finish=()=>resolve({});}));
    const view=render(<DualPaneTransfer {...p}/>);await openLocal();for(const name of ['send.txt','second.txt'])fireEvent.click(screen.getByLabelText('选择 '+name));
    fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));await waitFor(()=>expect(p.push).toHaveBeenCalledTimes(1));
    view.unmount();finish();await Promise.resolve();expect(p.local.close).toHaveBeenCalledWith('folder');expect(p.push).toHaveBeenCalledTimes(1);
  });
  it('does not request remote listings or send files without authorization',async()=>{
    const p=fixture();render(<DualPaneTransfer {...p} read={false} pushable={false}/>);await openLocal();
    expect(screen.getByRole('button',{name:'浏览远端目录'})).toBeDisabled();
    expect(screen.getByLabelText('选择 send.txt')).toBeDisabled();
    expect(screen.getByRole('button',{name:'发送到远端'})).toBeDisabled();
    expect(p.list).not.toHaveBeenCalled();expect(p.push).not.toHaveBeenCalled();
  });
});

describe('default directory metadata',()=>{
  it('opens the known Desktop and authorized remote root only on entering the file workspace',async()=>{
    const p=fixture(),defaultFolder=vi.fn(async()=>({id:'desktop',path:'/fixture/Desktop'}));
    p.local.defaultFolder=defaultFolder;
    const {rerender}=render(<DualPaneTransfer {...p}/>);
    expect(defaultFolder).not.toHaveBeenCalled();expect(p.list).not.toHaveBeenCalled();
    rerender(<DualPaneTransfer {...p} active/>);
    await screen.findByLabelText('选择 send.txt');await screen.findByLabelText('选择 take.txt');
    expect(defaultFolder).toHaveBeenCalledTimes(1);
    expect(p.local.list).toHaveBeenCalledWith('desktop','');
    expect(p.list).toHaveBeenCalledWith('.',undefined);
    expect(p.local.choose).not.toHaveBeenCalled();expect(p.local.resolve).not.toHaveBeenCalled();expect(p.push).not.toHaveBeenCalled();expect(p.pull).not.toHaveBeenCalled();
    expect(screen.getByText('本地',{exact:true})).toBeVisible();expect(screen.getByText('远程',{exact:true})).toBeVisible();expect(screen.getByText('授权工作目录')).toBeVisible();
    expect(screen.getByRole('region',{name:'本机目录'})).toBeVisible();
    expect(screen.getByRole('region',{name:'远端目录'})).toBeVisible();
    rerender(<DualPaneTransfer {...p}/>);
    rerender(<DualPaneTransfer {...p} active/>);
    expect(defaultFolder).toHaveBeenCalledTimes(1);expect(p.list).toHaveBeenCalledTimes(1);
  });
  it('keeps a manual picker available when Desktop is missing and remote reading is denied',async()=>{
    const p=fixture();
    p.local.defaultFolder=vi.fn(async()=>null);
    render(<DualPaneTransfer {...p} active read={false}/>);
    await screen.findByText('本机桌面不可用，请选择文件夹');
    expect(p.list).not.toHaveBeenCalled();await openLocal();
    expect(p.local.choose).toHaveBeenCalledTimes(1);
  });
  it('closes an overdue default grant without listing it after the workspace unmounts',async()=>{
    const p=fixture();let finish=()=>{};
    p.local.defaultFolder=vi.fn(()=>new Promise<FolderGrant>(resolve=>{finish=()=>resolve({id:'late',path:'/fixture/Desktop'});}));
    const view=render(<DualPaneTransfer {...p} active/>);
    view.unmount();finish();await waitFor(()=>expect(p.local.close).toHaveBeenCalledWith('late'));
    expect(p.local.list).not.toHaveBeenCalled();
  });
  it('reads only the requested remote page and ignores late results after authorization loss',async()=>{
    const p=fixture();
    let late!:(value:{entries:{relative_path:string;is_dir:boolean;size_bytes:number}[];next_cursor:null;has_more:boolean;partial:boolean})=>void;
    p.list.mockResolvedValueOnce({entries:[{relative_path:'sub',is_dir:true,size_bytes:0}],next_cursor:null,has_more:false,partial:false});
    p.list.mockImplementationOnce(()=>new Promise(resolve=>{late=resolve;}));
    const view=render(<DualPaneTransfer {...p} active/>);
    const folder=await screen.findByRole('button',{name:'sub'});fireEvent.click(folder);
    await waitFor(()=>expect(p.list).toHaveBeenLastCalledWith('sub',undefined));
    view.rerender(<DualPaneTransfer {...p} active read={false}/>);
    late({entries:[{relative_path:'sub/private.txt',is_dir:false,size_bytes:3}],next_cursor:null,has_more:false,partial:false});
    expect(await screen.findByText('本次会话未授权浏览')).toBeVisible();
    expect(screen.queryByLabelText('选择 private.txt')).toBeNull();
  });
  it('never counts an unknown or wrong-path receipt or sends a later file',async()=>{
    const p=fixture();p.push.mockResolvedValueOnce({relative_path:'wrong.txt',size_bytes:4,sha256:'a'.repeat(64),transfer_id:'wrong'});
    render(<DualPaneTransfer {...p}/>);await openLocal();
    fireEvent.click(screen.getByLabelText('选择 send.txt'));fireEvent.click(screen.getByLabelText('选择 second.txt'));
    fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
    await screen.findByText(/已确认 0 \/ 2；已停止后续传输.*结果待核实/);
    expect(p.push).toHaveBeenCalledTimes(1);expect(screen.getByLabelText('选择 send.txt')).toBeChecked();expect(screen.getByLabelText('选择 second.txt')).toBeChecked();
  });
  it('stops a suspended transfer without counting it or sending the next selected file',async()=>{
    const p=fixture();p.push.mockResolvedValueOnce({suspended:true,transfer_id:'retained',confirmed_offset:2,size_bytes:4});
    render(<DualPaneTransfer {...p}/>);await openLocal();
    fireEvent.click(screen.getByLabelText('选择 send.txt'));fireEvent.click(screen.getByLabelText('选择 second.txt'));
    fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
    await screen.findByText(/已确认 0 \/ 2；已保留断点/);
    expect(p.push).toHaveBeenCalledTimes(1);expect(screen.getByLabelText('选择 send.txt')).toBeChecked();expect(screen.getByLabelText('选择 second.txt')).toBeChecked();
  });
});

it('uses shared filename metadata icons without changing folder navigation or selection',async()=>{
  expect(['document.PDF','sheet.xlsx','archive.tar.gz','image.SVG','video.mp4','audio.flac','manifest.json','source.RS','notes.md','script.exe','README'].map(name=>transferFileKind(name,false)))
    .toEqual(['pdf','spreadsheet','archive','image','video','audio','json','code','text','executable','other']);
  expect(transferFileKind('folder.pdf',true)).toBe('folder');
  const p=fixture();
  render(<DualPaneTransfer {...p}/>);
  await openLocal();
  const local=screen.getByRole('region',{name:'本机目录'});
  const row=within(local).getByLabelText('选择 send.txt').closest('li')!;
  expect(row.querySelector('[data-file-kind="text"]')).not.toBeNull();
  expect(within(local).getByLabelText('选择 send.txt')).not.toBeChecked();
  fireEvent.click(within(local).getByLabelText('选择 send.txt'));
  expect(within(local).getByLabelText('选择 send.txt')).toBeChecked();
});

it('continues other selected files after independently confirmed pause or cancellation',async()=>{
 const p=fixture();p.push.mockResolvedValueOnce({paused:true,suspended:true,cancelled:false,transfer_id:'paused',confirmed_offset:2,size_bytes:4}).mockResolvedValueOnce({cancelled:true,suspended:false,transfer_id:'cancelled',confirmed_offset:0,size_bytes:4});
 render(<DualPaneTransfer {...p}/>);await openLocal();
 for(const name of ['send.txt','second.txt','third.txt'])fireEvent.click(screen.getByLabelText('选择 '+name));
 fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
 expect(await screen.findByText('已确认 1 / 3 个文件 · 已暂停 1 · 已取消 1')).toBeVisible();
 expect(p.push.mock.calls.map(a=>a[1])).toEqual(['send.txt','second.txt','third.txt']);
 expect(screen.getByLabelText('选择 send.txt')).not.toBeChecked();
 expect(screen.getByLabelText('选择 second.txt')).not.toBeChecked();
});
