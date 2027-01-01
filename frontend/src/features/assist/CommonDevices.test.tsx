import {render,screen,waitFor,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {App} from '../../App';
import type {DesktopBridge} from '../../lib/bridge';
import type {FavoriteDevice} from '../../lib/favorites';
import type {AppStateSnapshot,SharedDevice} from '../../lib/types';

const base:AppStateSnapshot={runtimeConnected:true,deviceId:'11111111-1111-4111-8111-111111111111',localDeviceName:'本机测试',localFingerprint:null,networkPolicy:'auto',relayUrl:'https://example.invalid',relayStatus:'connected',activeSession:null,pendingApproval:null,pendingFingerprint:null,tasks:[],transfers:[],auditEvents:[],enterpriseLocked:false,enterpriseLockReason:''};
const saved:FavoriteDevice={id:'saved',address:'731804296',device_id:'33333333-3333-4333-8333-333333333333',label:'构建电脑',has_code:true,verified:true,bound:true,active_sessions:[]};
const plain:FavoriteDevice={id:'manual',address:'915340128',device_id:null,label:'测试电脑',has_code:false,verified:false,bound:false,active_sessions:[]};
function fixture(rows=[saved,plain],offline=false,directory:SharedDevice[]=[]){
 const favoriteList=vi.fn(async()=>rows);
 const favoriteConnect=vi.fn(async()=>{});
 const getAppState=vi.fn(async()=>({...base,relayStatus:offline?'offline' as const:'connected' as const,networkPolicy:offline?'offline' as const:'auto' as const}));
 const bridge={getAppState,publicDeviceAddress:vi.fn(async()=>482910375),listAuditEvents:vi.fn(async()=>[]),shared:{favoriteList,favoriteConnect,favoriteSave:vi.fn(),favoriteRemove:vi.fn(),devices:vi.fn(async()=>({devices:directory,manager_running:true})),sessions:vi.fn(async()=>({sessions:[]}))}} as unknown as DesktopBridge;
 render(<App bridge={bridge}/>);
 return {favoriteList,favoriteConnect,getAppState,user:userEvent.setup()};
}
it('renders only saved device facts and starts the exact saved target without exposing a code',async()=>{
 const f=fixture();const common=within(await screen.findByRole('region',{name:'常用设备'}));
 const button=await common.findByRole('button',{name:'连接：构建电脑'});
 expect(common.getByText('731 804 296')).toBeVisible();
 expect(common.queryByText('在线')).toBeNull();expect(common.getAllByText('待连接')).toHaveLength(2);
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
 expect(await toolbar.findByText('在线')).toBeVisible();
 expect(toolbar.getByText('本机测试')).toBeVisible();
 const common=within(await screen.findByRole('region',{name:'常用设备'}));
 await common.findByText('测试电脑');
 await f.user.click(common.getByRole('button',{name:'全部收藏'}));
 expect(await screen.findByRole('heading',{name:'收藏设备管理'})).toBeVisible();
 await f.user.click(toolbar.getByRole('button',{name:'返回上一页'}));expect(screen.getByRole('heading',{name:'远程协助'})).toBeVisible();
 await f.user.click(toolbar.getByRole('button',{name:'前进一页'}));expect(screen.getByRole('heading',{name:'收藏设备管理'})).toBeVisible();
 const before=f.getAppState.mock.calls.length;await f.user.click(toolbar.getByRole('button',{name:'刷新当前页'}));await waitFor(()=>expect(f.getAppState.mock.calls.length).toBeGreaterThan(before));
});
