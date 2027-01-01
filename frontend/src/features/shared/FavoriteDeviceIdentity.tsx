import {AppTooltip} from '../../components/AppTooltip';
import {Avatar} from '@weimin96/wiui';
import {Computer,Monitor,Server} from 'lucide-react';
import {favoriteDisplayName,formatLastConnection,validLastConnection,type FavoriteDevice} from '../../lib/favorites';
import type {SharedDevice} from '../../lib/types';

export function favoriteDeviceFact(row:FavoriteDevice,directory:ReadonlyMap<string,SharedDevice>){
  // A verified saved fingerprint and current exact directory match can supply
  // metadata from successful history without conferring durable trust. Older
  // desktop receipts still support the original bound-only behavior.
  const device=row.verified&&row.device_id?directory.get(row.device_id):undefined;
  if(!device)return undefined;
  if(row.verified_fingerprint){
    if(row.verified_fingerprint!==device.fingerprint)return undefined;
    return row.bound&&device.bound||validLastConnection(row.last_connected_at_ms)&&validLastConnection(device.last_connected_at_ms)?device:undefined;
  }
  return row.bound&&device.bound?device:undefined;
}
export type FavoriteDevicePlatform='mac'|'windows'|'linux'|'unknown';
export function favoriteDevicePlatform(device?:SharedDevice):FavoriteDevicePlatform{
  switch(device?.os?.trim().toLowerCase()){
    case 'macos':case 'darwin':return 'mac';
    case 'windows':case 'win32':return 'windows';
    case 'linux':return 'linux';
    default:return 'unknown';
  }
}
const icons={desktop:Monitor,linux:Server,unknown:Computer};
export function FavoriteDeviceIdentity({row,device,className='',showDetails=false}:{row:Pick<FavoriteDevice,'address'|'label'>;device?:SharedDevice;className?:string;showDetails?:boolean}){
  const os=favoriteDevicePlatform(device),platform=os==='mac'||os==='windows'?'desktop':os,Icon=icons[platform];
  const details=device?[device.os,device.arch].filter(Boolean).join(' · '):'';
  return <div className={'favorite-device-identity '+className}><Avatar alt={platform==='desktop'?'电脑':platform==='linux'?'Linux 设备':'未知设备类型'} fallback={<Icon size={20} strokeWidth={1.6} aria-hidden="true"/>} size="md" shape="rounded" className={'favorite-device-avatar favorite-device-'+platform}/><div className="favorite-device-text"><strong>{favoriteDisplayName(row)}</strong>{showDetails&&<small>{details||'系统未知'}</small>}</div></div>;
}

export function FavoriteConnectionTime({value,className=''}:{value:number|null|undefined;className?:string}){
  const {label,iso}=formatLastConnection(value);
  return <AppTooltip content={label==='—'?'暂无成功连接记录':undefined}><time className={'favorite-last-connection '+className} dateTime={iso}>{label}</time></AppTooltip>;
}
