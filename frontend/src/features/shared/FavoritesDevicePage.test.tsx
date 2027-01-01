import {render,screen,waitFor,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {describe,expect,it,vi} from 'vitest';
import {CurrentFavoriteButton,FavoritesDevicePage} from './FavoritesDevicePage';
import type {FavoriteDevice,FavoriteInput} from '../../lib/favorites';
import type {SharedCliApi} from '../../lib/types';
const id='11111111-2222-4333-8444-555555555555';
const code='DB2-A1_bcD';
const row:FavoriteDevice={id:'local-1',address:'123456789',device_id:id,label:'示例电脑',has_code:true,verified:false,bound:false,active_sessions:[]};
function fixture(initial:FavoriteDevice[]=[]){
  let rows=initial;
  const favoriteList=vi.fn(async()=>rows);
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
  const api={favoriteList,favoriteSave,favoriteConnect,favoriteRemove,devices,sessions:vi.fn(async()=>({sessions:[]}))} as unknown as SharedCliApi;
  return {api,favoriteList,favoriteSave,favoriteConnect,favoriteRemove,devices,replace:(value:FavoriteDevice[])=>{rows=value;}};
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
    await f.u.click(await screen.findByRole('button',{name:'连接'}));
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
  it('opens the existing active session instead of launching another connection',async()=>{
    const f=page([{...row,active_sessions:['live']}]);
    await f.u.click(await screen.findByRole('button',{name:'查看协助'}));
    expect(f.onInspect).toHaveBeenCalledWith('live');expect(f.favoriteConnect).not.toHaveBeenCalled();
  });
  it('edits the optional label and explicitly clears a saved long code',async()=>{
    const f=page([row]);
    await f.u.click(await screen.findByRole('button',{name:'示例电脑 编辑收藏'}));
    await f.u.clear(screen.getByLabelText('名称（可选）'));await f.u.type(screen.getByLabelText('名称（可选）'),'新名称');
    await f.u.click(screen.getByLabelText('删除已保存的长期协助码'));
    await f.u.click(screen.getByRole('button',{name:'保存收藏'}));
    await waitFor(()=>expect(f.favoriteSave).toHaveBeenCalledWith({id:row.id,label:'新名称',code:''}));
    expect(await screen.findByText('新名称')).toBeVisible();
  });
  it('removes a record without changing trusted identities or non-favorites',async()=>{
    const f=page([row]);
    await f.u.click(await screen.findByRole('button',{name:'示例电脑 移除收藏'}));
    await f.u.click(screen.getByRole('button',{name:'确认移除'}));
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
    const panel=within(screen.getByRole('group',{name:'添加收藏'}));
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
