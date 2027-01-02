import {describe,it,expect,vi} from 'vitest';
import {StrictMode} from 'react';
import {act,render,screen,fireEvent,waitFor,within} from '@testing-library/react';
import {DualPaneTransfer} from './DualPaneTransfer';
import {transferFileKind} from './TransferFileIcon';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {TransferItem} from '../../lib/types';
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
    await screen.findByText('本机桌面不可用');
    expect(screen.getByRole('img',{name:'错误原因'})).toHaveAccessibleDescription(/选择文件夹/);
    expect(p.list).not.toHaveBeenCalled();await openLocal();
    expect(p.local.choose).toHaveBeenCalledTimes(1);
  });
  it('retries the Desktop on demand after it becomes available, without opening the picker or changing the remote listing',async()=>{
    const p=fixture();p.local.defaultFolder=vi.fn<NonNullable<LocalBrowser['defaultFolder']>>().mockResolvedValueOnce(null).mockResolvedValueOnce({id:'ready',path:'/fixture/Desktop'});
    vi.mocked(p.local.choose).mockResolvedValueOnce(null);
    render(<DualPaneTransfer {...p} active/>);
    await screen.findByText('本机桌面不可用');fireEvent.click(await screen.findByLabelText('选择 take.txt'));
    fireEvent.click(screen.getByRole('button',{name:'选择文件夹'}));await waitFor(()=>expect(p.local.choose).toHaveBeenCalledOnce());
    expect(screen.getByText('本机桌面不可用')).toBeVisible();
    fireEvent.click(screen.getByRole('button',{name:'重新读取桌面'}));
    expect(await screen.findByLabelText('选择 send.txt')).toBeVisible();expect(screen.queryByText('本机桌面不可用')).toBeNull();
    expect(p.local.defaultFolder).toHaveBeenCalledTimes(2);expect(p.local.list).toHaveBeenCalledExactlyOnceWith('ready','');
    expect(screen.getByLabelText('选择 take.txt')).toBeChecked();expect(p.list).toHaveBeenCalledOnce();expect(p.pull).not.toHaveBeenCalled();
  });
  it('retries an absent default on a deliberate return to File Transfer, but not on a busy rerender',async()=>{
    const p=fixture(),get=vi.fn<NonNullable<LocalBrowser['defaultFolder']>>().mockResolvedValueOnce(null).mockResolvedValueOnce({id:'ready',path:'/fixture'});
    p.local.defaultFolder=get;const view=render(<DualPaneTransfer {...p} active/>);
    await screen.findByText('本机桌面不可用');view.rerender(<DualPaneTransfer {...p} active busy/>);view.rerender(<DualPaneTransfer {...p} active/>);
    expect(get).toHaveBeenCalledOnce();view.rerender(<DualPaneTransfer {...p}/>);view.rerender(<DualPaneTransfer {...p} active/>);
    await screen.findByLabelText('选择 send.txt');expect(get).toHaveBeenCalledTimes(2);expect(p.local.choose).not.toHaveBeenCalled();
  });
  it('opens the single native Desktop grant only for the surviving mount in development',async()=>{
    const p=fixture();let granted=false;
    p.local.defaultFolder=vi.fn(async()=>{if(granted)return null;granted=true;return {id:'desktop',path:'/fixture/Desktop'};});
    render(<StrictMode><DualPaneTransfer {...p} active/></StrictMode>);
    await screen.findByLabelText('选择 send.txt');
    expect(p.local.defaultFolder).toHaveBeenCalledOnce();expect(p.local.close).not.toHaveBeenCalled();
  });
  it('closes an overdue default grant without listing it after the workspace unmounts',async()=>{
    const p=fixture();let finish=()=>{};
    p.local.defaultFolder=vi.fn(()=>new Promise<FolderGrant>(resolve=>{finish=()=>resolve({id:'late',path:'/fixture/Desktop'});}));
    const view=render(<DualPaneTransfer {...p} active/>);
    await waitFor(()=>expect(p.local.defaultFolder).toHaveBeenCalledOnce());view.unmount();finish();await waitFor(()=>expect(p.local.close).toHaveBeenCalledWith('late'));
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
    await screen.findByText('已确认 0 / 2；已停止后续传输');
    expect(screen.getByRole('img',{name:'错误原因'})).toHaveAccessibleDescription(/结果待核实/);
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
  const row=within(local).getByLabelText('选择 send.txt').closest('tr')!;
  expect(within(local).getByRole('table',{name:'本机 文件列表'})).toContainElement(row);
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

describe('mixed file and directory transfer selection',()=>{
  const directory=(name:string)=>({name,is_dir:true,size_bytes:0,modified_ms:null});
  function receipt(local_relative:string,relative_path:string){
    return {entry_kind:'directory',local_relative,relative_path,state:'completed',completed:true,transfer_id:'directory-receipt',files_count:0,directories_count:1,size_bytes:0,archive_bytes:42,confirmed_offset:42,sha256:'d'.repeat(64)};
  }
  function folders(){
    const p=fixture();
    vi.mocked(p.local.list).mockImplementation(async(_id,dir)=>dir==='src'?{entries:[directory('empty'),{name:'child.txt',is_dir:false,size_bytes:5,modified_ms:null}],partial:false}:{entries:[directory('src'),directory('empty'),{name:'send.txt',is_dir:false,size_bytes:4,modified_ms:null}],partial:false});
    p.list.mockResolvedValue({entries:[{relative_path:'public',is_dir:true,size_bytes:0},{relative_path:'empty',is_dir:true,size_bytes:0},{relative_path:'take.txt',is_dir:false,size_bytes:8}],next_cursor:null,has_more:false,partial:false});
    return {...p,pushDirectory:vi.fn(async(_folder:string,local:string,remote:string):Promise<unknown>=>receipt(local,remote)),pullDirectory:vi.fn(async(remote:string,_folder:string,local:string):Promise<unknown>=>receipt(local,remote))};
  }
  it('dispatches folders separately from files and requires explicit root selection in either direction',async()=>{
    const p=folders();render(<DualPaneTransfer {...p}/>);
    await openLocal();
    fireEvent.click(screen.getByRole('button',{name:'浏览远端目录'}));
    const local=within(screen.getByRole('region',{name:'本机目录'})),remote=within(screen.getByRole('region',{name:'远端目录'}));
    await remote.findByLabelText('选择 public');
    fireEvent.click(local.getByLabelText('选择 src'));
    fireEvent.click(local.getByLabelText('选择 empty'));
    fireEvent.click(local.getByLabelText('选择 send.txt'));
    expect(p.local.list).toHaveBeenCalledTimes(1); // Selecting a folder does not open or inspect it.
    expect(p.pushDirectory).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
    expect(await screen.findByText('已确认 3 / 3 项')).toBeVisible();
    expect(p.pushDirectory.mock.calls).toEqual([['folder','src','src'],['folder','empty','empty']]);
    expect(p.push).toHaveBeenCalledExactlyOnceWith('/fixture/send.txt','send.txt');
    expect(p.local.resolve).toHaveBeenCalledExactlyOnceWith('folder','send.txt',false);
    fireEvent.click(remote.getByLabelText('选择 public'));
    fireEvent.click(remote.getByLabelText('选择 take.txt'));
    fireEvent.click(screen.getByRole('button',{name:'下载到本机'}));
    expect(await screen.findByText('已确认 2 / 2 项')).toBeVisible();
    expect(p.pullDirectory).toHaveBeenCalledExactlyOnceWith('public','folder','public');
    expect(p.pull).toHaveBeenCalledExactlyOnceWith('take.txt','/fixture/take.txt');
  });
  it('keeps directory navigation independent and clears previous page selection',async()=>{
    const p=folders();render(<DualPaneTransfer {...p}/>);await openLocal();
    const pane=within(screen.getByRole('region',{name:'本机目录'}));
    const user=(await import('@testing-library/user-event')).default.setup();
    const box=pane.getByRole('checkbox',{name:'选择 src'});box.focus();await user.keyboard(' ');
    expect(box).toBeChecked();expect(p.local.list).toHaveBeenCalledTimes(1);
    const enter=pane.getByRole('button',{name:'src'});enter.focus();await user.keyboard('{Enter}');
    expect(await pane.findByLabelText('选择 child.txt')).toBeVisible();
    expect(p.local.list).toHaveBeenLastCalledWith('folder','src');
    expect(screen.getByRole('button',{name:'发送到远端'})).toBeDisabled();
    await user.click(pane.getByLabelText('选择 empty'));
    await user.click(screen.getByRole('button',{name:'发送到远端'}));
    expect(await screen.findByText('已确认 1 / 1 项')).toBeVisible();
    expect(p.pushDirectory).toHaveBeenCalledExactlyOnceWith('folder','src/empty','empty');
  });
  it('does not fall back to single-file operations for an old peer; still permits navigation and ordinary files',async()=>{
    const p=folders();render(<DualPaneTransfer {...p} pushDirectory={undefined} pullDirectory={undefined}/>);await openLocal();
    const pane=within(screen.getByRole('region',{name:'本机目录'}));
    expect(pane.getByRole('checkbox',{name:'选择 src'})).toBeDisabled();
    expect(pane.getByRole('button',{name:'src'})).toBeEnabled();
    expect(pane.getByText('当前连接暂不支持文件夹传输')).toBeVisible();
    expect(pane.getByRole('checkbox',{name:'选择 send.txt'})).toBeEnabled();
    fireEvent.click(pane.getByLabelText('选择 src'));
    expect(pane.getByLabelText('选择 src')).not.toBeChecked();
    expect(p.push).not.toHaveBeenCalled();expect(p.pushDirectory).not.toHaveBeenCalled();
  });
  it('stops on a conflict after a confirmed item without replaying or selecting a stale fallback',async()=>{
    const p=folders();p.pushDirectory.mockRejectedValueOnce(Error('RequestConflict: directory destination already exists'));
    render(<DualPaneTransfer {...p}/>);await openLocal();
    for(const name of ['send.txt','src','empty'])fireEvent.click(screen.getByLabelText('选择 '+name));
    fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
    expect(await screen.findByText('已确认 1 / 3；已停止后续传输')).toBeVisible();
    const indicator=screen.getByRole('img',{name:'错误原因'});
    expect(indicator).toHaveAccessibleDescription(/目标已有同名文件或文件夹.*不会覆盖已有内容/);
    fireEvent.focus(indicator);
    expect(await screen.findByRole('tooltip')).toHaveTextContent(/目标已有同名文件或文件夹/);
    expect(screen.queryByText(/RequestConflict/)).toBeNull();
    expect(p.pushDirectory).toHaveBeenCalledTimes(1);
    expect(screen.getByLabelText('选择 send.txt')).not.toBeChecked();
    expect(screen.getByLabelText('选择 src')).toBeChecked();
    expect(screen.getByLabelText('选择 empty')).toBeChecked();
    expect(p.push).toHaveBeenCalledTimes(1);
  });
  it.each([
    {...receipt('src','src'),relative_path:'elsewhere'},
    {...receipt('src','src'),local_relative:'elsewhere'},
    {...receipt('src','src'),entry_kind:'file'},
    {...receipt('src','src'),completed:false},
    {...receipt('src','src'),state:'unknown'},
    {...receipt('src','src'),confirmed_offset:41},
    {...receipt('src','src'),directories_count:0},
  ])('rejects a misbound or non-final directory receipt: %j',async invalid=>{
    const p=folders();p.pushDirectory.mockResolvedValueOnce(invalid);
    render(<DualPaneTransfer {...p}/>);await openLocal();
    fireEvent.click(screen.getByLabelText('选择 src'));
    fireEvent.click(screen.getByLabelText('选择 send.txt'));
    fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
    expect(await screen.findByText('已确认 0 / 2；已停止后续传输')).toBeVisible();
    expect(screen.getByRole('img',{name:'错误原因'})).toHaveAccessibleDescription(/文件夹传输结果待核实/);
    expect(p.push).not.toHaveBeenCalled();
    expect(screen.getByLabelText('选择 src')).toBeChecked();
  });
  it('cannot send a previously selected folder after losing negotiated support',async()=>{
    const p=folders();const view=render(<DualPaneTransfer {...p}/>);await openLocal();
    fireEvent.click(screen.getByLabelText('选择 src'));fireEvent.click(screen.getByLabelText('选择 send.txt'));
    view.rerender(<DualPaneTransfer {...p} pushDirectory={undefined}/>);
    expect(screen.getByRole('button',{name:'发送到远端'})).toBeDisabled();
    fireEvent.click(screen.getByLabelText('选择 src')); // User can clear the now-ineligible item.
    expect(screen.getByRole('button',{name:'发送到远端'})).toBeEnabled();
    expect(p.pushDirectory).not.toHaveBeenCalled();expect(p.push).not.toHaveBeenCalled();
  });
  it('uses durable archive bytes for pause and cancellation; keeps the other selected item',async()=>{
    const p=folders();
    p.pushDirectory.mockResolvedValueOnce({...receipt('src','src'),state:'paused',completed:false,size_bytes:0,archive_bytes:42,confirmed_offset:20})
      .mockResolvedValueOnce({...receipt('empty','empty'),state:'cancelled',completed:false,archive_bytes:0,confirmed_offset:0});
    render(<DualPaneTransfer {...p}/>);await openLocal();
    for(const name of ['src','empty','send.txt'])fireEvent.click(screen.getByLabelText('选择 '+name));
    fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
    expect(await screen.findByText('已确认 1 / 3 项 · 已暂停 1 · 已取消 1')).toBeVisible();
    expect(p.push).toHaveBeenCalledExactlyOnceWith('/fixture/send.txt','send.txt');
  });
  it('stops a directory with a durable suspended stream and leaves it selected for exact recovery',async()=>{
    const p=folders();
    p.pushDirectory.mockResolvedValueOnce({...receipt('src','src'),state:'suspended',completed:false,size_bytes:0,archive_bytes:42,confirmed_offset:20});
    render(<DualPaneTransfer {...p}/>);await openLocal();
    for(const name of ['src','send.txt'])fireEvent.click(screen.getByLabelText('选择 '+name));
    fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
    expect(await screen.findByText('已确认 0 / 2；已保留断点，选择相同文件夹和目录可重试')).toBeVisible();
    expect(p.push).not.toHaveBeenCalled();expect(screen.getByLabelText('选择 src')).toBeChecked();
  });

  it('bounds mixed top-level selection and excludes an ambiguous remote duplicate file/folder',async()=>{
    const p=folders();
    const entries=Array.from({length:33},(_,i)=>({name:'item'+i,is_dir:i%2===0,size_bytes:0,modified_ms:null}));
    vi.mocked(p.local.list).mockResolvedValue({entries,partial:false});
    p.list.mockResolvedValue({entries:[{relative_path:'public',is_dir:true,size_bytes:0},{relative_path:'public',is_dir:false,size_bytes:1}],next_cursor:null,has_more:false,partial:false});
    render(<DualPaneTransfer {...p}/>);fireEvent.click(screen.getByRole('button',{name:'选择本机目录'}));
    await screen.findByLabelText('选择 item0');
    for(let i=0;i<32;i++)fireEvent.click(screen.getByLabelText('选择 item'+i));
    expect(screen.getByLabelText('选择 item32')).toBeDisabled();
    fireEvent.click(screen.getByLabelText('选择 item0'));
    expect(screen.getByLabelText('选择 item32')).toBeEnabled();
    fireEvent.click(screen.getByRole('button',{name:'浏览远端目录'}));
    expect(await screen.findByText('仅显示部分目录项')).toBeVisible();
    expect(screen.queryByLabelText('选择 public')).toBeNull();
    expect(screen.queryByRole('button',{name:'public'})).toBeNull();
  });
  it('stops the remaining folders after losing the negotiated capability during an outstanding receipt',async()=>{
    const p=folders();let finish!:(receipt:unknown)=>void;
    p.pushDirectory.mockImplementationOnce(()=>new Promise(resolve=>{finish=resolve;}));
    const view=render(<DualPaneTransfer {...p}/>);await openLocal();
    fireEvent.click(screen.getByLabelText('选择 src'));fireEvent.click(screen.getByLabelText('选择 empty'));
    fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
    await waitFor(()=>expect(p.pushDirectory).toHaveBeenCalledTimes(1));
    view.rerender(<DualPaneTransfer {...p} pushDirectory={undefined}/>);
    finish(receipt('src','src'));
    expect(await screen.findByText('已确认 1 / 2；已停止后续传输')).toBeVisible();
    expect(screen.getByRole('img',{name:'错误原因'})).toHaveAccessibleDescription(/会话或目录授权已变更/);
    expect(p.pushDirectory).toHaveBeenCalledTimes(1);expect(p.push).not.toHaveBeenCalled();
  });

  it('refreshes the authorized destination listing after a directory commit and preserves its independent selection',async()=>{
    const p=folders();p.local.defaultFolder=vi.fn(async()=>({id:'folder',path:'/fixture'}));
    p.list.mockResolvedValueOnce({entries:[{relative_path:'take.txt',is_dir:false,size_bytes:8}],next_cursor:null,has_more:false,partial:false})
      .mockResolvedValueOnce({entries:[{relative_path:'src',is_dir:true,size_bytes:0},{relative_path:'take.txt',is_dir:false,size_bytes:8}],next_cursor:null,has_more:false,partial:false});
    let finish!:(value:unknown)=>void;
    p.pushDirectory.mockImplementationOnce(()=>new Promise(resolve=>{finish=resolve;}));
    render(<DualPaneTransfer {...p} active/>);
    const local=within(screen.getByRole('region',{name:'本机目录'})),remote=within(screen.getByRole('region',{name:'远端目录'}));
    fireEvent.click(await remote.findByLabelText('选择 take.txt'));
    fireEvent.click(await local.findByLabelText('选择 src'));
    fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
    await waitFor(()=>expect(p.pushDirectory).toHaveBeenCalledOnce());
    expect(remote.queryByLabelText('选择 src')).toBeNull();
    finish(receipt('src','src'));
    expect(await remote.findByLabelText('选择 src')).toBeVisible();
    expect(p.list.mock.calls).toEqual([['.',undefined],['.',undefined]]);
    expect(remote.getByLabelText('选择 take.txt')).toBeChecked();
  });

});

it('revalidates selected entries on manual refresh and never selects a replacement by name alone',async()=>{
  const p=fixture();render(<DualPaneTransfer {...p}/>);await openLocal();
  for(const name of ['send.txt','second.txt','third.txt'])fireEvent.click(screen.getByLabelText('选择 '+name));
  vi.mocked(p.local.list).mockResolvedValueOnce({entries:[
    {name:'send.txt',is_dir:false,size_bytes:4,modified_ms:null},
    {name:'second.txt',is_dir:false,size_bytes:40,modified_ms:null},
    {name:'third.txt',is_dir:true,size_bytes:0,modified_ms:null},
  ],partial:false});
  fireEvent.click(screen.getByRole('button',{name:'刷新本机目录'}));
  await waitFor(()=>expect(screen.getByLabelText('选择 second.txt')).not.toBeChecked());
  expect(screen.getByLabelText('选择 send.txt')).toBeChecked();
  expect(screen.getByLabelText('选择 third.txt')).not.toBeChecked();
  fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
  await waitFor(()=>expect(p.push).toHaveBeenCalledExactlyOnceWith('/fixture/send.txt','send.txt'));
});

it('seeks only within a fresh bounded remote snapshot and clamps a shortened directory without reusing old rows',async()=>{
  const p=fixture();let generation=0,limit=20;
  const list=vi.fn(async(_dir:string,cursor?:string)=>{
    const page=cursor?Number(cursor.split(':')[1]):1;
    if(!cursor)generation++;
    else expect(cursor.split(':')[0]).toBe(String(generation));
    return {entries:[{relative_path:'item-'+page,is_dir:false,size_bytes:page}],has_more:page<limit,next_cursor:page<limit?generation+':'+(page+1):null,partial:false};
  });
  render(<DualPaneTransfer {...p} list={list} active/>);const pane=within(screen.getByRole('region',{name:'远端目录'}));
  for(let page=2;page<=10;page++){fireEvent.click(await pane.findByRole('button',{name:'下一页'}));await pane.findByLabelText('选择 item-'+page);}
  fireEvent.click(pane.getByLabelText('选择 item-10'));const count=list.mock.calls.length;
  fireEvent.click(pane.getByRole('button',{name:'刷新远端目录'}));await pane.findByLabelText('选择 item-8');
  expect(list.mock.calls.length-count).toBe(8);expect(screen.getByText('目录已刷新，当前显示第 8 页')).toBeVisible();
  expect(pane.getByLabelText('选择 item-8')).not.toBeChecked();
  limit=2;fireEvent.click(pane.getByRole('button',{name:'刷新远端目录'}));await pane.findByLabelText('选择 item-2');
  expect(screen.getByText('目录已刷新，当前显示第 2 页')).toBeVisible();expect(pane.queryByLabelText('选择 item-8')).toBeNull();
});

it('stops refresh page seeking at revocation and never commits stale results',async()=>{
  const p=fixture();let waiting=false;let receipt!:()=>void;
  const list=vi.fn(async(_dir:string,cursor?:string)=>{
    if(waiting&&!cursor)await new Promise<void>(resolve=>{receipt=resolve;});
    return {entries:[{relative_path:cursor?'b':'a',is_dir:false,size_bytes:1}],has_more:!cursor,next_cursor:cursor?null:'page2',partial:false};
  });
  const view=render(<DualPaneTransfer {...p} list={list} active/>);const pane=within(screen.getByRole('region',{name:'远端目录'}));
  fireEvent.click(await pane.findByRole('button',{name:'下一页'}));await pane.findByLabelText('选择 b');
  waiting=true;fireEvent.click(pane.getByRole('button',{name:'刷新远端目录'}));await waitFor(()=>expect(list).toHaveBeenCalledTimes(3));
  view.rerender(<DualPaneTransfer {...p} list={list} active read={false}/>);receipt();await Promise.resolve();
  expect(await pane.findByText('本次会话未授权浏览')).toBeVisible();expect(list).toHaveBeenCalledTimes(3);
  expect(pane.queryByLabelText('选择 b')).toBeNull();
});

it('restarts an explicitly expired snapshot only once; a permission failure is not retried',async()=>{
  const p=fixture();let requests=0,expired=false;
  const list=vi.fn(async(_dir:string,cursor?:string)=>{
    requests++;if(cursor&&!expired){expired=true;throw Error('RequestConflict: directory cursor expired or belongs to a different listing; refresh the directory');}
    if(cursor)throw Error('PermissionDenied');
    return {entries:[{relative_path:'row',is_dir:false,size_bytes:1}],has_more:true,next_cursor:'next',partial:false};
  });
  render(<DualPaneTransfer {...p} list={list} active/>);const pane=within(screen.getByRole('region',{name:'远端目录'}));
  fireEvent.click(await pane.findByRole('button',{name:'下一页'}));
  await screen.findByText('目录列表已过期，已返回最新首页');expect(requests).toBe(3);
  fireEvent.click(pane.getByRole('button',{name:'下一页'}));
  await pane.findByRole('alert');expect(requests).toBe(4);expect(pane.getByLabelText('选择 row')).toBeVisible();
});


it('re-reads only the destination after a verified file batch, including earlier successes in a partially failed batch',async()=>{
  const p=fixture();p.local.defaultFolder=async()=>({id:'desktop',path:'/fixture'});
  p.push.mockImplementationOnce(async(_source,relative_path)=>({transfer_id:'commit',relative_path,size_bytes:4,sha256:'a'.repeat(64)})).mockRejectedValueOnce(Error('disk full'));
  const view=render(<DualPaneTransfer {...p} active/>);
  for(const name of ['send.txt','second.txt'])fireEvent.click(await screen.findByLabelText('选择 '+name));
  fireEvent.click(await screen.findByLabelText('选择 take.txt'));
  fireEvent.click(screen.getByRole('button',{name:'发送到远端'}));
  expect(await screen.findByText('已确认 1 / 2；已停止后续传输')).toBeVisible();
  await waitFor(()=>expect(p.list).toHaveBeenCalledTimes(2));expect(p.local.list).toHaveBeenCalledOnce();
  expect(screen.getByLabelText('选择 second.txt')).toBeChecked();expect(screen.getByLabelText('选择 take.txt')).toBeChecked();
  fireEvent.click(screen.getByRole('button',{name:'下载到本机'}));await waitFor(()=>expect(p.local.list).toHaveBeenCalledTimes(2));
  expect(p.list).toHaveBeenCalledTimes(2);expect(screen.getByLabelText('选择 second.txt')).toBeChecked();view.unmount();
});

it('refreshes a queue retry/continue destination only for its final, matching native receipt',async()=>{
  const {RemoteWorkspace}=await import('./RemoteWorkspace');
  const p=fixture();p.local.defaultFolder=async()=>({id:'folder',path:'/fixture'});
  const done={transfer_id:'confirmed',size_bytes:4,sha256:'a'.repeat(64)};
  let finish!:(value:unknown)=>void;
  const control=vi.fn().mockResolvedValueOnce({...done,relative_path:'sent.txt',cancelled:true}).mockResolvedValueOnce({...done,relative_path:'sent.txt'})
    .mockResolvedValueOnce({...done,to:'/another-root/taken.txt'}).mockResolvedValueOnce({...done,to:'/fixture/taken.txt'}).mockImplementationOnce(()=>new Promise(r=>{finish=r;}));
  const rootEntries=[{relative_path:'sub',is_dir:true,size_bytes:0},{relative_path:'take.txt',is_dir:false,size_bytes:8}];
  p.list.mockResolvedValue({entries:rootEntries,next_cursor:null,has_more:false,partial:false});
  const bridge={localBrowser:p.local,remoteListFiles:p.list,remotePushAuto:p.push,remotePullAuto:p.pull,remoteTransferControl:control} as unknown as RemoteWorkspaceBridge;
  const row:TransferItem={id:'push',entryKind:'file',sessionId:'s',direction:'push',targetPath:'sent.txt',status:'failed',ownerControlled:true,transferredBytes:0,totalBytes:4,error:null};
  const transfers=[row,{...row,id:'pull',direction:'pull' as const,targetPath:'taken.txt',status:'paused' as const,canContinue:true}];
  render(<RemoteWorkspace bridge={bridge} session={{sessionId:'s',peerDeviceId:'a',peerAlias:'a',state:'active',expiresAt:'',capabilities:['file_read','file_write']}} transfers={transfers} onTask={()=>{}} onTransferRefresh={()=>{}} section="transfers"/>);
  fireEvent.click(await screen.findByLabelText('选择 send.txt'));fireEvent.click(await screen.findByLabelText('选择 take.txt'));
  const retry=()=>screen.getByRole('button',{name:'重试 sent.txt'}),resume=()=>screen.getByRole('button',{name:'继续 taken.txt'});
  await act(async()=>{fireEvent.click(retry());});expect(control).toHaveBeenCalledTimes(1);expect(p.list).toHaveBeenCalledOnce();
  await act(async()=>{fireEvent.click(retry());});expect(control).toHaveBeenCalledTimes(2);await waitFor(()=>expect(p.list).toHaveBeenCalledTimes(2));expect(p.local.list).toHaveBeenCalledOnce();
  await act(async()=>{fireEvent.click(resume());});expect(control).toHaveBeenCalledTimes(3);expect(p.local.list).toHaveBeenCalledOnce();
  await act(async()=>{fireEvent.click(resume());});expect(control).toHaveBeenCalledTimes(4);await waitFor(()=>expect(p.local.list).toHaveBeenCalledTimes(2));expect(p.list).toHaveBeenCalledTimes(2);
  expect(screen.getByLabelText('选择 send.txt')).toBeChecked();expect(screen.getByLabelText('选择 take.txt')).toBeChecked();
  fireEvent.click(retry());await waitFor(()=>expect(control).toHaveBeenCalledTimes(5));
  p.list.mockResolvedValueOnce({entries:[{relative_path:'sub/child.txt',is_dir:false,size_bytes:1}],next_cursor:null,has_more:false,partial:false});
  fireEvent.click(screen.getByRole('button',{name:'sub'}));await screen.findByLabelText('选择 child.txt');
  await act(async()=>{finish({...done,relative_path:'sent.txt'});});
  expect(p.list).toHaveBeenCalledTimes(3);expect(screen.getByLabelText('选择 child.txt')).toBeVisible();
});
