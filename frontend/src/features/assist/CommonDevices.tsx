import {AppTooltip} from '../../components/AppTooltip';
import {useCallback,useEffect,useMemo,useState} from 'react';
import {Star,TriangleAlert} from 'lucide-react';
import {Card,AlertDialog} from '@weimin96/wiui';
import {Button,IconButton,InlineAlert} from '../../components/ui';
import {displayDeviceId,validDeviceId} from '../../lib/deviceInvite';
import {favoriteDisplayName,sameFavoriteTarget,validLastConnection,type FavoriteDevice} from '../../lib/favorites';
import type {SharedCliApi,SharedDevice} from '../../lib/types';
import {FavoriteDeviceIdentity,FavoriteConnectionTime,favoriteDeviceFact} from '../shared/FavoriteDeviceIdentity';
import {ReadLifecycle} from '../shared/readLifecycle';
import {useSharedRefresh} from '../shared/sharedEvents';
import {describeDesktopError} from '../../lib/desktopFeedback';
import {OperationNotice} from '../../components/OperationNotice';

interface Props {
  api?:SharedCliApi;
  disabled:boolean;
  refreshRevision?:number;
  onAllFavorites?:()=>void;
  onSelect:(row:FavoriteDevice)=>void;
  onSelectRecent:(deviceId:string)=>void;
  onConnect:(row:FavoriteDevice)=>void;
  onInspect?:(sessionId:string)=>void;
}
export function CommonDevices({api,disabled,refreshRevision,onAllFavorites,onSelect,onSelectRecent,onConnect,onInspect}:Props){
  const [rows,setRows]=useState<FavoriteDevice[]|null>(null);
  const [error,setError]=useState<unknown>(null);
  const [savingId,setSavingId]=useState<string|null>(null);
  const [pendingRemoval,setPendingRemoval]=useState<FavoriteDevice|null>(null);
  const [mutationError,setMutationError]=useState<unknown>(null);
  const [directory,setDirectory]=useState<ReadonlyMap<string,SharedDevice>>(()=>new Map());
  const owner=useMemo(()=>({api,reads:new ReadLifecycle(),generation:0,saving:false}),[api]);
  const {reads}=owner;
  useEffect(()=>{setRows(null);setError(null);setMutationError(null);setSavingId(null);setPendingRemoval(null);setDirectory(new Map());return ()=>{reads.invalidate();owner.generation++;};},[owner,reads]);
  const refresh=useCallback(async()=>{
    if(!owner.api?.favoriteList||owner.saving)return;
    await Promise.all([
      reads.read('common-favorites',()=>owner.api!.favoriteList!(),next=>{setRows(next);setError(null);},cause=>{setRows(null);setError(cause);}),
      owner.api.devices&&reads.read('common-device-identity',()=>owner.api!.devices!(),next=>setDirectory(new Map(next.devices.map(device=>[device.device_id,device]))),()=>setDirectory(new Map())),
    ]);
  },[owner,reads]);
  useSharedRefresh(api,refresh,batch=>batch.scopes.some(scope=>scope.kind==='devices'||scope.kind==='sessions'),3000,!!api?.favoriteList);
  useEffect(()=>{if(refreshRevision)void refresh();},[refreshRevision,refresh]);
  type Entry={kind:'favorite';row:FavoriteDevice;device?:SharedDevice}|{kind:'recent';device:SharedDevice};
  const combined:Entry[]=[...(rows??[]).map(row=>({kind:'favorite' as const,row,device:favoriteDeviceFact(row,directory)})),
    ...[...directory.values()].filter(device=>validDeviceId(device.device_id)&&!!device.fingerprint&&validLastConnection(device.last_connected_at_ms)&&!(rows??[]).some(row=>row.device_id===device.device_id||row.address.toLowerCase()===device.device_id.toLowerCase())).sort((a,b)=>(b.last_connected_at_ms??0)-(a.last_connected_at_ms??0)).map(device=>({kind:'recent' as const,device}))];
  const addRecent=async(device:SharedDevice)=>{
    if(owner.saving||!api?.favoriteList||!api.favoriteSave||!api.devices)return;
    owner.saving=true;setSavingId('recent:'+device.device_id);setMutationError(null);
    const generation=++owner.generation;
    const active=()=>generation===owner.generation;
    reads.invalidate('common-favorites');
    try{
      // Re-observe the exact authenticated recent device, not its mutable
      // display name or a guessed numeric address. Save no assistance code.
      const [favorites,fresh]=await Promise.all([api.favoriteList(),api.devices()]);
      if(!active())return;
      const current=fresh.devices.find(row=>row.device_id===device.device_id&&row.fingerprint===device.fingerprint&&validLastConnection(row.last_connected_at_ms));
      if(!current)throw Error('RequestConflict');
      if(favorites.some(row=>row.device_id===current.device_id||row.address.toLowerCase()===current.device_id.toLowerCase())){setRows(favorites);return;}
      const receipt=await api.favoriteSave({address:current.device_id,label:current.label||current.remote_alias||undefined,expected_recent_fingerprint:current.fingerprint});
      if(!active())return;
      const updated=await api.favoriteList();
      if(!active())return;
      if(receipt.device_id!==current.device_id||!updated.some(row=>row.id===receipt.id&&row.device_id===current.device_id))throw Error('StateUnknown');
      reads.invalidate('common-favorites');setRows(updated);
    }catch(cause){if(active())setMutationError(cause);}
    finally{if(active()){owner.saving=false;setSavingId(null);}}
  };
  const removeLocalFavorite=async(row:FavoriteDevice,confirmClear:boolean)=>{
    if(owner.saving||!api?.favoriteList||!api.favoriteRemove)return;
    owner.saving=true;setSavingId('favorite:'+row.id);setMutationError(null);
    const generation=++owner.generation,active=()=>generation===owner.generation;
    reads.invalidate('common-favorites');
    try{
      const fresh=await api.favoriteList();
      if(!active())return;
      const target=fresh.find(item=>sameFavoriteTarget(item,row));
      if(!target)throw Error('RequestConflict');
      // A credential may have been saved since rendering. Never silently
      // remove it merely because the stale row looked like a code-free star.
      if(target.has_code&&!confirmClear){setPendingRemoval(target);return;}
      await api.favoriteRemove(target.id);
      if(!active())return;
      const updated=await api.favoriteList();
      if(!active())return;
      if(updated.some(item=>item.id===target.id))throw Error('StateUnknown');
      reads.invalidate('common-favorites');setRows(updated);setPendingRemoval(null);
    }catch(cause){if(active())setMutationError(cause);}
    finally{if(active()){owner.saving=false;setSavingId(null);}}
  };
  const removalFeedback=pendingRemoval&&mutationError?describeDesktopError(mutationError,'settings'):null;
  return <Card.Root padding="none" gap="none" role="region" className="common-devices" aria-label="常用设备">
    <header className="common-devices-header"><h2>常用设备</h2>{onAllFavorites&&<Button variant="ghost" size="sm" onClick={onAllFavorites}>全部收藏</Button>}</header>
    <OperationNotice source="common-favorites-read" error={error} context="settings" snapshot/>
    <OperationNotice source="common-favorite-save" error={pendingRemoval?null:mutationError} context="settings"/>
    {!api?.favoriteList?<div className="common-devices-empty"><Star size={18} aria-hidden="true"/>暂无可读取的收藏</div>:error?<div className="common-devices-empty">暂时无法读取收藏 <Button size="sm" onClick={()=>void refresh()}>重试</Button></div>:rows===null?<div className="common-devices-empty" role="status">读取收藏中…</div>:!combined.length?<div className="common-devices-empty"><Star size={18} aria-hidden="true"/>暂无常用设备</div>:<>
      <div className="common-device-columns" aria-hidden="true"><span>设备名称与系统</span><span>设备 ID</span><span>最近连接</span><span>操作</span></div>
      <ul className="common-device-list">{combined.map(entry=>{
        const favorite=entry.kind==='favorite'?entry.row:undefined,device=entry.device;
        const identity=favorite??{address:entry.device!.device_id,label:entry.device!.label||entry.device!.remote_alias};
        const activeSessions=favorite?.active_sessions??device?.active_sessions??[];
        const active=!!activeSessions.length,name=favoriteDisplayName(identity);
        const key=favorite?'favorite:'+favorite.id:'recent:'+device!.device_id;
        return <li className="common-device-row" key={key}>
          <FavoriteDeviceIdentity className="common-device-identity" row={identity} device={device} showDetails/>
          <AppTooltip content={identity.address.length>9?identity.address:undefined}><code tabIndex={identity.address.length>9?0:undefined}>{displayDeviceId(identity.address)}</code></AppTooltip>
          <FavoriteConnectionTime value={favorite?favorite.last_connected_at_ms:device?.last_connected_at_ms} className="common-device-time"/>
          <div className="common-device-actions">
            <IconButton className="common-device-star" aria-label={(favorite?'取消收藏：':'收藏：')+name} aria-pressed={!!favorite} tooltip={favorite?'取消收藏':'收藏设备'} disabled={!!savingId||(favorite?!api.favoriteRemove:!api.favoriteSave)} loading={savingId===key} onClick={event=>{
              if(!favorite){void addRecent(device!);return;}
              if(favorite.has_code){event.currentTarget.focus({preventScroll:true});setMutationError(null);setPendingRemoval(favorite);}
              else void removeLocalFavorite(favorite,false);
            }}><Star size={21} fill={favorite?'currentColor':'none'} aria-hidden="true"/></IconButton>
            <Button className="common-device-action" variant={active?'secondary':'primary'} tone="neutral" size="sm" aria-label={(active?'查看协助：':'连接：')+name} disabled={active?!onInspect:disabled||!!savingId} onClick={()=>active?onInspect?.(activeSessions[0]!):favorite?favorite.has_code?onConnect(favorite):onSelect(favorite):onSelectRecent(device!.device_id)}>{active?'查看协助':'连接'}</Button>
          </div>
        </li>;
      })}</ul></>}
    {pendingRemoval&&<AlertDialog.Root open onOpenChange={next=>{if(!next&&!owner.saving){setPendingRemoval(null);setMutationError(null);}}}>
      <AlertDialog.Content className="favorite-warning-dialog" initialFocus="[data-common-cancel]" animateSize={false}>
        <AlertDialog.Header><AlertDialog.Title className="favorite-warning-title"><TriangleAlert size={20} aria-hidden="true"/>取消收藏</AlertDialog.Title></AlertDialog.Header>
        <AlertDialog.Description>取消「{favoriteDisplayName(pendingRemoval)}」的收藏？本机保存的协助码也将清除。</AlertDialog.Description>
        {removalFeedback&&<AlertDialog.Body><InlineAlert tone={removalFeedback.tone==='error'?'danger':'warning'}>{removalFeedback.title}。{removalFeedback.description}</InlineAlert></AlertDialog.Body>}
        <AlertDialog.Footer><AlertDialog.Cancel><Button data-common-cancel size="sm" disabled={!!savingId}>取消</Button></AlertDialog.Cancel><Button variant="danger" size="sm" loading={!!savingId} disabled={!!savingId} onClick={()=>void removeLocalFavorite(pendingRemoval,true)}>确认取消收藏</Button></AlertDialog.Footer>
      </AlertDialog.Content>
    </AlertDialog.Root>}
  </Card.Root>;
}
