import {act,render,screen,waitFor,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {describe,expect,it,vi} from 'vitest';
import {CurrentFavoriteButton,FavoritesDevicePage} from './FavoritesDevicePage';
import type {FavoriteDevice,FavoriteInput} from '../../lib/favorites';
import type {SharedCliApi,SharedDaemonChange} from '../../lib/types';
const id='11111111-2222-4333-8444-555555555555';
const code='DB2-A1_bcD';
const row:FavoriteDevice={id:'local-1',address:'123456789',device_id:id,label:'示例电脑',has_code:true,verified:false,bound:false,active_sessions:[]};
function fixture(initial:FavoriteDevice[]=[]){
  let rows=initial;
  const favoriteList=vi.fn(async()=>rows);
  const favoriteRevealCode=vi.fn<(id:string,address:string,deviceId:string|null)=>Promise<string>>(async()=>code);
  const favoriteSave=vi.fn(async(input:FavoriteInput)=>{
    const old=rows.find(r=>r.id===input.id);
    const result:FavoriteDevice=old?{...old,label:input.label||null,has_code:input.code===undefined?old.has_code:!!input.code}:{
      ...row,id:'local-'+(rows.length+1),address:input.address??row.address,device_id:input.session_id?id:null,label:input.label||null,has_code:input.session_id?true:!!input.code,
    };
    rows=[...rows.filter(r=>r.id!==result.id),result];return result;
  });
  const favoriteConnect=vi.fn(async()=>{});
  const favoriteRemove=vi.fn(async(id:string)=>{rows=rows.filter(r=>r.id!==id);});
  const devices=vi.fn(async()=>({manager_running:true,devices:[{device_id:id,bound:true,label:'非收藏设备'}],trusted_controllers:[{device_id:id,label:'非收藏协助方'}]}));
  const api={favoriteList,favoriteRevealCode,favoriteSave,favoriteConnect,favoriteRemove,devices,sessions:vi.fn(async()=>({sessions:[]}))} as unknown as SharedCliApi;
  return {api,favoriteList,favoriteRevealCode,favoriteSave,favoriteConnect,favoriteRemove,devices,replace:(value:FavoriteDevice[])=>{rows=value;}};
}
function page(initial:FavoriteDevice[]=[],connectionDisabled=false){
  const f=fixture(initial),onInspect=vi.fn(),onConnecting=vi.fn();
  render(<FavoritesDevicePage api={f.api} onInspect={onInspect} onConnecting={onConnecting} connectionDisabled={connectionDisabled}/>);
  return {...f,onInspect,onConnecting,u:userEvent.setup()};
}
describe('direct local bookmarks',()=>{
  it('saves an unverified numeric ID and optional label without connecting or binding',async()=>{
    const f=page();
    await f.u.click(await screen.findByRole('button',{name:'添加收藏'}));
    await f.u.type(screen.getByLabelText('设备 ID'),'123 456 789');
    await f.u.type(screen.getByLabelText('名称（可选）'),'未核验测试');
    await f.u.click(screen.getByRole('button',{name:'保存收藏'}));
    await waitFor(()=>expect(f.favoriteSave).toHaveBeenCalledWith({address:'123456789',label:'未核验测试'}));
    expect(await screen.findByText('未核验测试')).toBeVisible();
    expect(screen.getByText('状态未知')).toBeVisible();
    expect(screen.queryByText('非收藏设备')).toBeNull();
    expect(screen.queryByText('非收藏协助方')).toBeNull();
    expect(f.devices).toHaveBeenCalled();expect(f.favoriteConnect).not.toHaveBeenCalled();
  });
  it('rejects a temporary code in the save form but allows the optional blank code',async()=>{
    const f=page();
    await f.u.click(await screen.findByRole('button',{name:'添加收藏'}));
    await f.u.type(screen.getByLabelText('设备 ID'),id);
    const field=screen.getByLabelText('长期协助码（可选）');
    await f.u.type(field,'001234');
    expect(screen.getByRole('button',{name:'保存收藏'})).toBeDisabled();
    await f.u.clear(field);await f.u.type(field,code);
    await f.u.click(screen.getByRole('button',{name:'保存收藏'}));
    await waitFor(()=>expect(f.favoriteSave).toHaveBeenCalledWith({address:id,label:'',code}));
    expect(f.favoriteConnect).not.toHaveBeenCalled();
  });
  it('connects with the saved long code through the native bookmark path',async()=>{
    const f=page([row]);
    const connect=await screen.findByRole('button',{name:'连接'});
    for(const button of [connect,screen.getByRole('button',{name:'示例电脑 编辑收藏'}),screen.getByRole('button',{name:'示例电脑 移除收藏'})]){
      expect(button).toHaveAttribute('data-size','sm');expect(button).toHaveAttribute('data-full-width');
    }
    await f.u.click(connect);
    await waitFor(()=>expect(f.favoriteConnect).toHaveBeenCalledWith(row.id,undefined,true,['browser','network_forward','computer']));
    expect(f.onConnecting).toHaveBeenCalledOnce();
  });
  it('requests a code only for a bookmark without one and never persists that code',async()=>{
    const f=page([{...row,has_code:false}]);
    await f.u.click(await screen.findByRole('button',{name:'连接'}));
    expect(f.favoriteConnect).not.toHaveBeenCalled();
    await f.u.type(screen.getByLabelText('协助码'),'001234');
    await f.u.click(screen.getByRole('button',{name:'连接设备'}));
    await waitFor(()=>expect(f.favoriteConnect).toHaveBeenCalledWith(row.id,'001234',true,['browser','network_forward','computer']));
    expect(f.favoriteSave).not.toHaveBeenCalled();
  });
  it('retains a manual connection code after rejection and hands off only the exact accepted draft',async()=>{
    const target={...row,has_code:false};const f=page([target]);
    f.favoriteConnect.mockRejectedValueOnce(Error('PERMISSION_DENIED'));
    await f.u.click(await screen.findByRole('button',{name:'连接'}));const field=screen.getByLabelText('协助码');
    await f.u.type(field,'001234');await f.u.click(screen.getByRole('button',{name:'连接设备'}));
    await waitFor(()=>expect(screen.getByRole('button',{name:'连接设备'})).toBeEnabled());
    expect(field).toHaveValue('001234');expect(field).toHaveAttribute('type','password');expect(f.onConnecting).not.toHaveBeenCalled();
    await f.u.click(screen.getByRole('button',{name:'连接设备'}));
    await waitFor(()=>expect(f.onConnecting).toHaveBeenCalledWith({row:target,code:'001234'}));expect(f.favoriteSave).not.toHaveBeenCalled();
  });
  it('opens the existing active session instead of launching another connection',async()=>{
    const f=page([{...row,active_sessions:['live']}]);
    const inspect=await screen.findByRole('button',{name:'查看协助'});expect(inspect).toHaveAttribute('data-variant','secondary');
    await f.u.click(inspect);
    expect(f.onInspect).toHaveBeenCalledWith('live');expect(f.favoriteConnect).not.toHaveBeenCalled();
  });
  it('shows only live session evidence and returns to unknown without probing a saved peer',async()=>{
    const remembered={...row,verified:true,bound:true,last_connected_at_ms:Date.now(),active_sessions:['live']};
    const f=fixture([remembered]);
    let emit:((event:SharedDaemonChange)=>void)|undefined;
    const cursor={epoch:'test',revision:1};
    f.api.daemonSnapshot=async()=>({seq:1,endpointPresent:true,watching:true,cursor});
    f.api.subscribeDaemonChanges=async handler=>{emit=handler;return ()=>{emit=undefined;};};
    render(<FavoritesDevicePage api={f.api} onInspect={vi.fn()} onConnecting={vi.fn()}/>);
    const peer=within(await screen.findByRole('row',{name:/示例电脑/}));
    expect(peer.getByText('协助中')).toBeVisible();
    f.replace([{...remembered,active_sessions:[]}]);
    const next={...cursor,revision:2};
    act(()=>emit!({seq:2,endpointPresent:true,watching:true,cursor:next,batch:{cursor:next,reset:false,scopes:[{kind:'sessions',session_id:'live'}]}}));
    expect(await peer.findByText('状态未知')).toBeVisible();
    expect(peer.queryByText('协助中')).toBeNull();expect(peer.queryByText('离线')).toBeNull();
    expect(peer.getByRole('button',{name:'连接'})).toBeEnabled();
    expect(f.favoriteConnect).not.toHaveBeenCalled();expect(f.favoriteRevealCode).not.toHaveBeenCalled();
  });
  it('edits the optional label and explicitly clears a saved long code',async()=>{
    const f=page([row]);
    await f.u.click(await screen.findByRole('button',{name:'示例电脑 编辑收藏'}));
    await f.u.clear(screen.getByLabelText('名称（可选）'));await f.u.type(screen.getByLabelText('名称（可选）'),'新名称');
    await f.u.click(screen.getByRole('button',{name:'清空已保存协助码'}));
    expect(screen.getByLabelText('长期协助码（可选）')).toHaveAttribute('placeholder','保存后清空');
    expect(f.favoriteSave).not.toHaveBeenCalled();
    await f.u.click(screen.getByRole('button',{name:'保存收藏'}));
    await waitFor(()=>expect(f.favoriteSave).toHaveBeenCalledWith({id:row.id,label:'新名称',code:''}));
    expect(await screen.findByText('新名称')).toBeVisible();
  });
  it('renames a stored-code favorite without reading or clearing its previous credential',async()=>{
    const f=page([row]);
    await f.u.click(await screen.findByRole('button',{name:'示例电脑 编辑收藏'}));
    const dialog=within(screen.getByRole('dialog',{name:'编辑收藏'}));
    const field=dialog.getByLabelText('长期协助码（可选）');
    expect(dialog.getByLabelText('名称（可选）')).toHaveFocus();
    expect(field).toHaveValue('');expect(field).toHaveAttribute('type','password');
    expect(field).toHaveAttribute('placeholder','已保存 · 留空保留');
    expect(dialog.queryByRole('checkbox')).toBeNull();
    await f.u.clear(dialog.getByLabelText('名称（可选）'));await f.u.type(dialog.getByLabelText('名称（可选）'),'仅改名');
    await f.u.click(dialog.getByRole('button',{name:'保存收藏'}));
    expect(f.favoriteSave).toHaveBeenCalledWith({id:row.id,label:'仅改名'});
    expect(await screen.findByText('仅改名')).toBeVisible();
  });
  it('reveals only the exact saved code on demand, hides it, and does not re-save it',async()=>{
    const f=page([row]);
    await f.u.click(await screen.findByRole('button',{name:'示例电脑 编辑收藏'}));
    const field=screen.getByLabelText('长期协助码（可选）');
    expect(f.favoriteRevealCode).not.toHaveBeenCalled();
    await f.u.click(screen.getByRole('button',{name:'显示协助码'}));
    expect(f.favoriteRevealCode).toHaveBeenCalledWith(row.id,row.address,row.device_id);
    await waitFor(()=>expect(field).toHaveValue(code));
    expect(field).toHaveAttribute('type','text');
    await f.u.click(screen.getByRole('button',{name:'隐藏协助码'}));
    expect(field).toHaveValue('');expect(field).toHaveAttribute('type','password');
    await f.u.click(screen.getByRole('button',{name:'显示协助码'}));
    await waitFor(()=>expect(field).toHaveValue(code));
    await f.u.click(screen.getByRole('button',{name:'保存收藏'}));
    expect(f.favoriteSave).toHaveBeenCalledWith({id:row.id,label:row.label});
  });
  it('discards a delayed reveal after the editor is closed and reopened',async()=>{
    const f=page([row]);let resolve!:(value:string)=>void;
    f.favoriteRevealCode.mockImplementationOnce(()=>new Promise(r=>{resolve=r;}));
    const trigger=await screen.findByRole('button',{name:'示例电脑 编辑收藏'});
    await f.u.click(trigger);await f.u.click(screen.getByRole('button',{name:'显示协助码'}));
    await f.u.keyboard('{Escape}');await f.u.click(trigger);resolve(code);
    const field=screen.getByLabelText('长期协助码（可选）');
    await waitFor(()=>expect(field).toHaveAttribute('type','password'));
    expect(field).toHaveValue('');
  });
  it('cancels pending clearing, clears a replacement draft without touching the saved credential, and saves only an explicit change',async()=>{
    const f=page([row]);
    const trigger=await screen.findByRole('button',{name:'示例电脑 编辑收藏'});
    await f.u.click(trigger);
    let dialog=within(screen.getByRole('dialog',{name:'编辑收藏'}));
    await f.u.click(dialog.getByRole('button',{name:'清空已保存协助码'}));
    await f.u.click(dialog.getByRole('button',{name:'保留已保存协助码'}));
    expect(dialog.getByLabelText('长期协助码（可选）')).toHaveAttribute('placeholder','已保存 · 留空保留');
    await f.u.click(dialog.getByRole('button',{name:'清空已保存协助码'}));
    await f.u.type(dialog.getByLabelText('长期协助码（可选）'),code);
    await f.u.click(dialog.getByRole('button',{name:'清空新输入'}));
    expect(dialog.getByLabelText('长期协助码（可选）')).toHaveValue('');
    expect(dialog.getByLabelText('长期协助码（可选）')).toHaveAttribute('placeholder','已保存 · 留空保留');
    await f.u.keyboard('{Escape}');
    expect(screen.queryByRole('dialog',{name:'编辑收藏'})).toBeNull();
    expect(f.favoriteSave).not.toHaveBeenCalled();
    expect(trigger).toHaveFocus();
    await f.u.click(trigger);
    dialog=within(screen.getByRole('dialog',{name:'编辑收藏'}));
    await f.u.click(dialog.getByRole('button',{name:'清空已保存协助码'}));
    await f.u.type(dialog.getByLabelText('长期协助码（可选）'),code);
    await f.u.click(dialog.getByRole('button',{name:'保存收藏'}));
    expect(f.favoriteSave).toHaveBeenCalledWith({id:row.id,label:row.label,code});
  });
  it('keeps the warning focused on cancellation and leaves the favorite unchanged on Escape',async()=>{
    const f=page([row]);
    const trigger=await screen.findByRole('button',{name:'示例电脑 移除收藏'});
    await f.u.click(trigger);
    const dialog=within(screen.getByRole('alertdialog',{name:'移除收藏'}));
    expect(dialog.getByRole('button',{name:'取消'})).toHaveFocus();
    expect(dialog.getByText(/本机保存的协助码也将清除/)).toBeVisible();
    await f.u.keyboard('{Escape}');
    expect(screen.queryByRole('alertdialog',{name:'移除收藏'})).toBeNull();
    expect(f.favoriteRemove).not.toHaveBeenCalled();expect(trigger).toHaveFocus();
  });
  it('removes a record without changing trusted identities or non-favorites',async()=>{
    const f=page([row]);
    await f.u.click(await screen.findByRole('button',{name:'示例电脑 移除收藏'}));
    await f.u.click(within(screen.getByRole('alertdialog',{name:'移除收藏'})).getByRole('button',{name:'确认移除'}));
    await waitFor(()=>expect(f.favoriteRemove).toHaveBeenCalledWith(row.id));
    expect(await screen.findByText('还没有收藏设备')).toBeVisible();
    expect(f.devices).toHaveBeenCalled();
  });
  it('preserves stale-operation protection and refuses a connection when blocked',async()=>{
    const f=page([row],true);
    expect(await screen.findByRole('button',{name:'连接'})).toBeDisabled();
    expect(f.favoriteConnect).not.toHaveBeenCalled();
    await f.u.click(screen.getByRole('button',{name:'示例电脑 移除收藏'}));
    f.replace([{...row,device_id:'new-device'}]);
    await f.u.click(screen.getByRole('button',{name:'确认移除'}));
    await waitFor(()=>expect(f.favoriteList).toHaveBeenCalledTimes(2));
    expect(f.favoriteRemove).not.toHaveBeenCalled();
  });
  it('keeps failed readback distinct from successful save and clears the password',async()=>{
    const f=page();
    await f.u.click(await screen.findByRole('button',{name:'添加收藏'}));
    await f.u.type(screen.getByLabelText('设备 ID'),'123456789');
    await f.u.type(screen.getByLabelText('长期协助码（可选）'),code);
    f.favoriteSave.mockResolvedValueOnce(row);
    await f.u.click(screen.getByRole('button',{name:'保存收藏'}));
    await waitFor(()=>expect(f.favoriteSave).toHaveBeenCalledOnce());
    expect(screen.getByLabelText('长期协助码（可选）')).toHaveValue('');
    expect(screen.queryByText(row.label!)).toBeNull();
  });
  it('current favorite uses only the verified session identifier and native receipt',async()=>{
    const f=fixture();
    render(<CurrentFavoriteButton api={f.api} sessionId="verified-session" deviceId={id}/>);
    const u=userEvent.setup();
    await u.click(await screen.findByRole('button',{name:'收藏设备'}));
    expect(f.favoriteSave).toHaveBeenCalledWith({session_id:'verified-session'});
    expect(await screen.findByRole('button',{name:'已收藏'})).toBeDisabled();
  });
  it('can capture the current reusable code for an already bookmarked device lacking a code',async()=>{
    const f=fixture([{...row,has_code:false}]);
    f.favoriteSave.mockImplementationOnce(async()=>{const updated={...row,has_code:true};f.replace([updated]);return updated;});
    render(<CurrentFavoriteButton api={f.api} sessionId="verified-session" deviceId={id}/>);
    const u=userEvent.setup();
    await u.click(await screen.findByRole('button',{name:'收藏设备'}));
    expect(f.favoriteSave).toHaveBeenCalledWith({session_id:'verified-session'});
    expect(await screen.findByRole('button',{name:'已收藏'})).toBeDisabled();
  });
  it('shows a compact direct form and no list of other verified devices',async()=>{
    const f=page([row]);
    await f.u.click(await screen.findByRole('button',{name:'添加收藏'}));
    const dialog=screen.getByRole('dialog',{name:'添加收藏'});
    const panel=within(dialog);
    expect(panel.getByLabelText('设备 ID')).toHaveFocus();
    expect(panel.getByLabelText('设备 ID')).toBeVisible();
    expect(panel.queryByRole('combobox')).toBeNull();
    expect(screen.queryByRole('button',{name:/其他已核验设备/})).toBeNull();
  });
});

it('shows metadata only for an exact bound favorite, without inferring live online presence',async()=>{
  const f=fixture([{...row,bound:true,verified:true}]);
  const device={device_id:id,bound:true,label:'非收藏设备',os:'linux',arch:'aarch64',last_seen_ms:Date.now()};
  f.devices.mockResolvedValue({manager_running:true,devices:[device],trusted_controllers:[{device_id:id,label:'非收藏协助方'}]});
  render(<FavoritesDevicePage api={f.api} onInspect={vi.fn()} onConnecting={vi.fn()}/>);
  expect(await screen.findByText('linux · aarch64')).toBeVisible();
  expect(screen.queryByText('非收藏设备')).toBeNull();
  expect(screen.queryByText('在线',{exact:true})).toBeNull();
  expect(screen.getByRole('button',{name:'连接'})).toBeVisible();
});

it('filters by exact bound OS only, combines with search, and keeps the concise connection list',async()=>{
  const bookmarks=[
    {...row,id:'mac',address:'123456701',device_id:'mac',label:'Windows 名称的 Mac',bound:true,verified:true},
    {...row,id:'darwin',address:'123456702',device_id:'darwin',label:'Mac Studio',bound:true,verified:true},
    {...row,id:'win',address:'123456703',device_id:'win',label:'工作电脑',bound:true,verified:true},
    {...row,id:'win32',address:'123456704',device_id:'win32',label:'兼容设备',bound:true,verified:true},
    {...row,id:'linux',address:'123456705',device_id:'linux',label:'服务器',bound:true,verified:true},
    {...row,id:'unknown',address:'123456706',device_id:'unknown',label:'Linux 未核验',bound:false},
  ];
  const f=fixture(bookmarks);
  const devices=([['mac','macos'],['darwin','darwin'],['win','windows'],['win32','win32'],['linux','linux'],['unknown','linux']] as const).map(([device_id,os])=>({device_id,bound:true,label:'非收藏显示名',os}));
  f.devices.mockResolvedValue({manager_running:true,devices,trusted_controllers:[]});
  render(<FavoritesDevicePage api={f.api} onInspect={vi.fn()} onConnecting={vi.fn()}/>);
  const table=await screen.findByRole('table',{name:'收藏设备列表'});
  expect(within(table).getAllByRole('columnheader').map(el=>el.textContent?.trim())).toEqual(['设备名称与系统','设备 ID','最近连接','操作']);
  expect(screen.queryByLabelText('收藏概况')).toBeNull();expect(screen.queryByRole('button',{name:'已核验'})).toBeNull();
  const filters=within(screen.getByRole('radiogroup',{name:'设备系统筛选'}));
  const user=userEvent.setup();
  await user.click(filters.getByRole('radio',{name:'Mac'}));
  expect(await screen.findByText('Windows 名称的 Mac')).toBeVisible();expect(screen.getByText('Mac Studio')).toBeVisible();expect(screen.queryByText('Linux 未核验')).toBeNull();
  await user.click(filters.getByRole('radio',{name:'Windows'}));
  expect(screen.getByText('工作电脑')).toBeVisible();expect(screen.getByText('兼容设备')).toBeVisible();expect(screen.queryByText('Windows 名称的 Mac')).toBeNull();
  await user.click(filters.getByRole('radio',{name:'Linux'}));
  expect(screen.getByText('服务器')).toBeVisible();expect(screen.queryByText('Linux 未核验')).toBeNull();
  await user.click(filters.getByRole('radio',{name:'全部'}));
  await user.type(screen.getByLabelText('搜索收藏设备'),'123 456 706');
  expect(screen.getByText('Linux 未核验')).toBeVisible();expect(screen.queryByText('服务器')).toBeNull();
});

it('does not misreport a native deduplicated add that retained an existing saved code',async()=>{
  const f=page([row]);
  f.favoriteSave.mockResolvedValueOnce(row);
  await f.u.click(await screen.findByRole('button',{name:'添加收藏'}));
  await f.u.type(screen.getByLabelText('设备 ID'),row.address);
  await f.u.click(screen.getByRole('button',{name:'保存收藏'}));
  await waitFor(()=>expect(screen.queryByRole('dialog',{name:'添加收藏'})).toBeNull());
  expect(f.favoriteSave).toHaveBeenCalledWith({address:row.address,label:''});
  expect(screen.getByRole('button',{name:'连接'})).toBeVisible();
});

it('displays a confirmed persisted recent connection and never substitutes last_seen or a failed/unconnected favorite',async()=>{
  const timestamp=Date.UTC(2027,0,1,9,18);
  const confirmed={...row,id:'connected',label:'成功连接设备',last_connected_at_ms:timestamp,bound:true,verified:true};
  const notConnected={...row,id:'unknown',label:'只有核验时间',device_id:'unknown',last_connected_at_ms:null,bound:true,verified:true};
  const f=fixture([confirmed,notConnected]);
  const metadata={device_id:'unknown',bound:true,label:'目录数据',last_seen_ms:timestamp+12345};
  f.devices.mockResolvedValue({manager_running:true,devices:[metadata],trusted_controllers:[]});
  render(<FavoritesDevicePage api={f.api} onInspect={vi.fn()} onConnecting={vi.fn()}/>);
  const exact=await screen.findByText('成功连接设备');
  const time=exact.closest('tr')!.querySelector('time')!;
  expect(time).toHaveAttribute('datetime',new Date(timestamp).toISOString());
  expect(time).not.toHaveTextContent('—');
  const unknown=screen.getByText('只有核验时间').closest('tr')!.querySelector('time')!;
  expect(unknown).toHaveTextContent('—');expect(unknown).not.toHaveAttribute('datetime');
});
