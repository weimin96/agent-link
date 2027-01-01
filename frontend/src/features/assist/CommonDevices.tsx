import {useCallback,useEffect,useMemo,useState} from 'react';
import {Computer,Monitor,Server,Star} from 'lucide-react';
import {Avatar,Badge,Card} from '@weimin96/wiui';
import {Button} from '../../components/ui';
import {displayDeviceId} from '../../lib/deviceInvite';
import {favoriteDisplayName,type FavoriteDevice} from '../../lib/favorites';
import type {SharedCliApi,SharedDevice} from '../../lib/types';
import {ReadLifecycle} from '../shared/readLifecycle';
import {useSharedRefresh} from '../shared/sharedEvents';
import {OperationNotice} from '../../components/OperationNotice';

type DevicePlatform='desktop'|'linux'|'unknown';
function devicePlatform(device?:SharedDevice):DevicePlatform{
  // Only authenticated directory metadata is used, never a label heuristic.
  if(!device?.bound)return 'unknown';
  switch(device.os?.trim().toLowerCase()){
    case 'macos':case 'darwin':case 'windows':return 'desktop';
    case 'linux':return 'linux';
    default:return 'unknown';
  }
}
const platformIcons={desktop:Monitor,linux:Server,unknown:Computer};

interface Props {
  api?:SharedCliApi;
  disabled:boolean;
  refreshRevision?:number;
  onAllFavorites?:()=>void;
  onSelect:(row:FavoriteDevice)=>void;
  onConnect:(row:FavoriteDevice)=>void;
  onInspect?:(sessionId:string)=>void;
}
export function CommonDevices({api,disabled,refreshRevision,onAllFavorites,onSelect,onConnect,onInspect}:Props){
  const [rows,setRows]=useState<FavoriteDevice[]|null>(null);
  const [error,setError]=useState<unknown>(null);
  const [directory,setDirectory]=useState<ReadonlyMap<string,SharedDevice>>(()=>new Map());
  const owner=useMemo(()=>({api,reads:new ReadLifecycle()}),[api]);
  const {reads}=owner;
  useEffect(()=>{setRows(null);setError(null);setDirectory(new Map());return ()=>reads.invalidate();},[reads]);
  const refresh=useCallback(async()=>{
    if(!owner.api?.favoriteList)return;
    await Promise.all([
      reads.read('common-favorites',()=>owner.api!.favoriteList!(),next=>{setRows(next);setError(null);},cause=>{setRows(null);setError(cause);}),
      owner.api.devices&&reads.read('common-device-identity',()=>owner.api!.devices!(),next=>setDirectory(new Map(next.devices.map(device=>[device.device_id,device]))),()=>setDirectory(new Map())),
    ]);
  },[owner,reads]);
  useSharedRefresh(api,refresh,batch=>batch.scopes.some(scope=>scope.kind==='devices'||scope.kind==='sessions'),3000,!!api?.favoriteList);
  useEffect(()=>{if(refreshRevision)void refresh();},[refreshRevision,refresh]);
  return <Card.Root role="region" className="common-devices" aria-label="常用设备">
    <header className="common-devices-header"><h2>常用设备</h2>{onAllFavorites&&<Button variant="ghost" size="sm" onClick={onAllFavorites}>全部收藏</Button>}</header>
    <OperationNotice source="common-favorites-read" error={error} context="settings" snapshot/>
    {!api?.favoriteList?<div className="common-devices-empty"><Star size={18} aria-hidden="true"/>暂无可读取的收藏</div>:error?<div className="common-devices-empty">暂时无法读取收藏 <Button size="sm" onClick={()=>void refresh()}>重试</Button></div>:rows===null?<div className="common-devices-empty" role="status">读取收藏中…</div>:!rows.length?<div className="common-devices-empty"><Star size={18} aria-hidden="true"/>暂无常用设备</div>:
      <ul className="common-device-list">{rows.map(row=>{
        const active=!!row.active_sessions.length;
        const platform=devicePlatform(row.bound&&row.device_id?directory.get(row.device_id):undefined);
        const DeviceIcon=platformIcons[platform];
        return <li className="common-device-row" key={row.id}>
          <div className="common-device-identity"><Avatar alt={platform==='desktop'?'电脑':platform==='linux'?'Linux 设备':'未知设备类型'} fallback={<DeviceIcon size={20} strokeWidth={1.6} aria-hidden="true"/>} size="md" shape="rounded" className={'common-device-icon common-device-'+platform}/><strong>{favoriteDisplayName(row)}</strong></div>
          <code title={row.address}>{displayDeviceId(row.address)}</code>
          <div className="common-device-state"><Badge tone={active?'success':'neutral'} size="sm">{active?'协助中':'待连接'}</Badge></div>
          <Button className="common-device-action" variant={active?'secondary':'primary'} size="sm" aria-label={(active?'查看协助：':'连接：')+favoriteDisplayName(row)} disabled={active?!onInspect:disabled} onClick={()=>active?onInspect?.(row.active_sessions[0]!):row.has_code?onConnect(row):onSelect(row)}>{active?'查看协助':'连接'}</Button>
        </li>;
      })}</ul>}
  </Card.Root>;
}
