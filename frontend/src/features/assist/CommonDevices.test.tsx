import {render,screen,waitFor,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {App} from '../../App';
import type {DesktopBridge} from '../../lib/bridge';
import type {FavoriteDevice,FavoriteInput} from '../../lib/favorites';
import type {AppStateSnapshot,SharedDevice} from '../../lib/types';

const base:AppStateSnapshot={runtimeConnected:true,deviceId:'11111111-1111-4111-8111-111111111111',localDeviceName:'本机测试',localFingerprint:null,networkPolicy:'auto',relayUrl:'https://example.invalid',relayStatus:'connected',activeSession:null,pendingApproval:null,pendingFingerprint:null,tasks:[],transfers:[],auditEvents:[],enterpriseLocked:false,enterpriseLockReason:''};
const saved:FavoriteDevice={id:'saved',address:'731804296',device_id:'33333333-3333-4333-8333-333333333333',label:'构建电脑',has_code:true,verified:true,bound:true,active_sessions:[]};
const plain:FavoriteDevice={id:'manual',address:'915340128',device_id:null,label:'测试电脑',has_code:false,verified:false,bound:false,active_sessions:[]};
function fixture(rows=[saved,plain],offline=false,directory:SharedDevice[]=[]){
 const favoriteList=vi.fn(async()=>rows);
 const favoriteConnect=vi.fn(async()=>{});
 const startConnect=vi.fn(async()=>{});
 const favoriteRemove=vi.fn(async(id:string)=>{rows=rows.filter(r=>r.id!==id);});
 const devices=vi.fn(async()=>({devices:directory,manager_running:true}));
 const favoriteSave=vi.fn(async(input:FavoriteInput)=>{const saved:FavoriteDevice={id:'new-favorite',address:input.address!,device_id:input.address!,label:input.label??null,has_code:false,verified:true,bound:false,verified_fingerprint:input.expected_recent_fingerprint,active_sessions:[],last_connected_at_ms:directory.find(row=>row.device_id===input.address)?.last_connected_at_ms};rows=[...rows,saved];return saved;});
 const getAppState=vi.fn(async()=>({...base,relayStatus:offline?'offline' as const:'connected' as const,networkPolicy:offline?'offline' as const:'auto' as const}));
 const bridge={getAppState,startConnect,publicDeviceAddress:vi.fn(async()=>482910375),listAuditEvents:vi.fn(async()=>[]),shared:{favoriteList,favoriteConnect,favoriteSave,favoriteRemove,devices,sessions:vi.fn(async()=>({sessions:[]}))}} as unknown as DesktopBridge;
 render(<App bridge={bridge}/>);
 return {favoriteList,favoriteConnect,favoriteSave,favoriteRemove,startConnect,devices,getAppState,user:userEvent.setup()};
}
it('renders only saved device facts and starts the exact saved target without exposing a code',async()=>{
 const f=fixture();const common=within(await screen.findByRole('region',{name:'常用设备'}));
 const button=await common.findByRole('button',{name:'连接：构建电脑'});
 expect(screen.getByRole('region',{name:'常用设备'})).toHaveAttribute('data-variant','outline');
 expect(common.getByText('731 804 296')).toBeVisible();
 expect(common.queryByText('在线')).toBeNull();expect(common.queryByText('待连接')).toBeNull();
 expect(common.getByRole('button',{name:'取消收藏：构建电脑'})).toHaveAttribute('data-size','sm');
 expect(button).toHaveAttribute('data-size','sm');expect(button).toHaveAttribute('data-full-width');
 await f.user.click(button);
 expect(f.favoriteConnect).toHaveBeenCalledExactlyOnceWith('saved',undefined,true,['browser','network_forward','computer']);
 expect(f.favoriteList.mock.calls.length).toBeGreaterThan(1);
});
it('uses only authenticated exact device metadata for platform icons, never a name heuristic',async()=>{
 const known:SharedDevice={device_id:saved.device_id!,fingerprint:'fixture',label:null,remote_alias:null,os:'linux',arch:'aarch64',last_seen_ms:1,bound:true,active_sessions:[]};
 fixture([saved,{...plain,label:'Linux 服务器'}],false,[known]);
 const common=within(await screen.findByRole('region',{name:'常用设备'}));
 const linux=await common.findByRole('img',{name:'Linux 设备'});
 expect(linux.closest('li')).toHaveTextContent('构建电脑');
 expect(common.getByRole('img',{name:'未知设备类型'}).closest('li')).toHaveTextContent('Linux 服务器');
 expect(common.queryByText('在线')).toBeNull();
});
it('keeps only the exact verified recent identity metadata after starring an unbound device',async()=>{
 const known:SharedDevice={device_id:saved.device_id!,fingerprint:'current-pin',label:null,remote_alias:null,os:'linux',arch:'aarch64',last_seen_ms:1,last_connected_at_ms:1700000000123,bound:false,active_sessions:[]};
 const stale:SharedDevice={...known,device_id:'88888888-8888-4888-8888-888888888888',fingerprint:'different-pin'};
 fixture([{...saved,bound:false,verified_fingerprint:'current-pin',last_connected_at_ms:known.last_connected_at_ms},{...plain,device_id:stale.device_id,verified:true,verified_fingerprint:'old-pin',last_connected_at_ms:stale.last_connected_at_ms}],false,[known,stale]);
 const common=within(await screen.findByRole('region',{name:'常用设备'}));
 expect((await common.findByRole('img',{name:'Linux 设备'})).closest('li')).toHaveTextContent('构建电脑');
 expect(common.getByRole('img',{name:'未知设备类型'}).closest('li')).toHaveTextContent('测试电脑');
});
it('prefills a no-code favorite, requires explicit assistance code, and keeps the favorite target binding',async()=>{
 const f=fixture([plain]);const common=within(await screen.findByRole('region',{name:'常用设备'}));
 await f.user.click(await common.findByRole('button',{name:'连接：测试电脑'}));
 expect(screen.getByLabelText('对方设备 ID')).toHaveValue('915340128');
 expect(screen.getByLabelText('对方协助码')).toHaveFocus();
 expect(f.favoriteConnect).not.toHaveBeenCalled();
 await f.user.type(screen.getByLabelText('对方协助码'),'123456');
 await f.user.click(screen.getByRole('button',{name:'连接设备'}));
 expect(f.favoriteConnect).toHaveBeenCalledExactlyOnceWith('manual','123456',true,['browser','network_forward','computer']);
});
it('never connects a stale favorite or offline device',async()=>{
 const f=fixture([saved]);const common=within(await screen.findByRole('region',{name:'常用设备'}));const button=await common.findByRole('button',{name:'连接：构建电脑'});
 f.favoriteList.mockResolvedValueOnce([{...saved,address:'123456789'}]);
 await f.user.click(button);expect(f.favoriteConnect).not.toHaveBeenCalled();
});
it('disables saved-device connection in offline mode while still showing local records',async()=>{
 const f=fixture([saved],true);const common=within(await screen.findByRole('region',{name:'常用设备'}));
 expect(await common.findByRole('button',{name:'连接：构建电脑'})).toBeDisabled();expect(f.favoriteConnect).not.toHaveBeenCalled();
});
it('provides functional history and refresh without a redundant global search',async()=>{
 const f=fixture();const toolbar=within(screen.getByRole('banner',{name:'状态栏'}));
 expect(toolbar.queryByRole('searchbox')).toBeNull();
 expect(screen.queryByText('本机就绪')).toBeNull();
 expect(await toolbar.findByLabelText('接收状态：未开放')).toBeVisible();
 expect(toolbar.getByText('本机测试')).toBeVisible();
 const common=within(await screen.findByRole('region',{name:'常用设备'}));
 await common.findByText('测试电脑');
 expect(common.queryByText('全部收藏')).toBeNull();
 await f.user.click(screen.getByRole('button',{name:'收藏设备'}));
 expect(await screen.findByRole('heading',{name:'收藏设备管理'})).toBeVisible();
 await f.user.click(toolbar.getByRole('button',{name:'返回上一页'}));expect(screen.getByRole('heading',{name:'远程协助'})).toBeVisible();
 await f.user.click(toolbar.getByRole('button',{name:'前进一页'}));expect(screen.getByRole('heading',{name:'收藏设备管理'})).toBeVisible();
 const before=f.getAppState.mock.calls.length;await f.user.click(toolbar.getByRole('button',{name:'刷新当前页'}));await waitFor(()=>expect(f.getAppState.mock.calls.length).toBeGreaterThan(before));
});

const recentId='77777777-7777-4777-8777-777777777777';
const recent:SharedDevice={device_id:recentId,fingerprint:'authenticated-recent',label:null,remote_alias:'最近的合成电脑',os:'windows',arch:'x86_64',last_seen_ms:1800000000999,last_connected_at_ms:1800000000123,bound:false,active_sessions:[]};
it('combines only successful recent devices with bookmarks, de-duplicates by exact identity, and saves without a code or grant',async()=>{
 const previous:SharedDevice={...recent,device_id:saved.device_id!,fingerprint:'other-confirmed',remote_alias:'目录重复名称',bound:true};
 const nearby:SharedDevice={...recent,device_id:'88888888-8888-4888-8888-888888888888',remote_alias:'只有查询记录',last_connected_at_ms:null};
 const f=fixture([saved,plain],false,[previous,recent,nearby]);
 const common=within(await screen.findByRole('region',{name:'常用设备'}));
 const actual=await common.findByRole('button',{name:'收藏：最近的合成电脑'});
 expect(common.queryByText('目录重复名称')).toBeNull();expect(common.queryByText('只有查询记录')).toBeNull();
 const row=actual.closest('li')!;
 expect(row).toHaveTextContent('windows · x86_64');
 expect(row.querySelector('time')).toHaveAttribute('datetime',new Date(recent.last_connected_at_ms!).toISOString());
 await f.user.click(actual);
 expect(f.favoriteSave).toHaveBeenCalledExactlyOnceWith({address:recentId,label:'最近的合成电脑',expected_recent_fingerprint:recent.fingerprint});
 expect(f.favoriteConnect).not.toHaveBeenCalled();expect(f.startConnect).not.toHaveBeenCalled();
 expect(await common.findByRole('button',{name:'取消收藏：最近的合成电脑'})).toBeVisible();
 expect(common.getAllByText('最近的合成电脑',{exact:true})).toHaveLength(1);
});
it('prefills a successful recent UUID and requires a new code through the ordinary authorized connection path',async()=>{
 const f=fixture([],false,[recent]);const common=within(await screen.findByRole('region',{name:'常用设备'}));
 await f.user.click(await common.findByRole('button',{name:'连接：最近的合成电脑'}));
 expect(screen.getByLabelText('对方设备 ID')).toHaveValue(recentId);
 expect(screen.getByLabelText('对方协助码')).toHaveFocus();
 expect(f.startConnect).not.toHaveBeenCalled();expect(f.favoriteConnect).not.toHaveBeenCalled();
 await f.user.type(screen.getByLabelText('对方协助码'),'123456');
 await f.user.click(screen.getByRole('button',{name:'连接设备'}));
 expect(f.startConnect).toHaveBeenCalledWith(expect.objectContaining({deviceId:recentId,inviteCode:'123456'}));
 expect(f.favoriteConnect).not.toHaveBeenCalled();expect(f.favoriteSave).not.toHaveBeenCalled();
});
it('does not bookmark a recent row if the authenticated identity changed before saving',async()=>{
 const f=fixture([],false,[recent]);const common=within(await screen.findByRole('region',{name:'常用设备'}));
 const button=await common.findByRole('button',{name:'收藏：最近的合成电脑'});
 f.devices.mockResolvedValueOnce({devices:[{...recent,fingerprint:'changed'}],manager_running:true});
 await f.user.click(button);expect(f.favoriteSave).not.toHaveBeenCalled();
});

it('toggles a code-free favorite from the yellow star only after native removal and keeps recent history independently',async()=>{
 const bookmark={...saved,id:'recent-bookmark',address:recent.device_id,device_id:recent.device_id,label:recent.remote_alias,has_code:false,bound:false,last_connected_at_ms:recent.last_connected_at_ms};
 const f=fixture([bookmark],false,[recent]);
 const common=within(await screen.findByRole('region',{name:'常用设备'}));
 const star=await common.findByRole('button',{name:'取消收藏：最近的合成电脑'});
 expect(star).toHaveAttribute('aria-pressed','true');
 await f.user.click(star);
 expect(f.favoriteRemove).toHaveBeenCalledExactlyOnceWith(bookmark.id);
 expect(await common.findByRole('button',{name:'收藏：最近的合成电脑'})).toHaveAttribute('aria-pressed','false');
 expect(f.startConnect).not.toHaveBeenCalled();expect(f.favoriteConnect).not.toHaveBeenCalled();
});
it('warns before removing a saved-code favorite, focuses Cancel, and does not remove on Escape',async()=>{
 const f=fixture([saved]);const common=within(await screen.findByRole('region',{name:'常用设备'}));
 const star=await common.findByRole('button',{name:'取消收藏：构建电脑'});
 await f.user.click(star);let warning=within(screen.getByRole('alertdialog',{name:'取消收藏'}));
 expect(warning.getByRole('button',{name:'取消'})).toHaveFocus();
 expect(warning.getByText(/本机保存的协助码也将清除/)).toBeVisible();
 expect(f.favoriteRemove).not.toHaveBeenCalled();await f.user.keyboard('{Escape}');expect(star).toHaveFocus();
 await f.user.click(star);warning=within(screen.getByRole('alertdialog',{name:'取消收藏'}));
 await f.user.click(warning.getByRole('button',{name:'确认取消收藏'}));expect(f.favoriteRemove).toHaveBeenCalledExactlyOnceWith(saved.id);
 expect(await common.findByText('暂无常用设备')).toBeVisible();
});
it('re-checks a previously code-free star and asks if a code appeared before removal',async()=>{
 const f=fixture([plain]);const common=within(await screen.findByRole('region',{name:'常用设备'}));
 const star=await common.findByRole('button',{name:'取消收藏：测试电脑'});
 f.favoriteList.mockResolvedValueOnce([{...plain,has_code:true}]);
 await f.user.click(star);
 expect(await screen.findByRole('alertdialog',{name:'取消收藏'})).toBeVisible();
 expect(f.favoriteRemove).not.toHaveBeenCalled();
});
