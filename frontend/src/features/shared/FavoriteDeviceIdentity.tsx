import {Avatar} from '@weimin96/wiui';
import {Computer,Monitor,Server} from 'lucide-react';
import {favoriteDisplayName,type FavoriteDevice} from '../../lib/favorites';
import type {SharedDevice} from '../../lib/types';

export function favoriteDeviceFact(row:FavoriteDevice,directory:ReadonlyMap<string,SharedDevice>){
  // Only an exact authenticated binding can supply device metadata.
  const device=row.bound&&row.device_id?directory.get(row.device_id):undefined;
  return device?.bound?device:undefined;
}
type DevicePlatform='desktop'|'linux'|'unknown';
function platformOf(device?:SharedDevice):DevicePlatform{
  switch(device?.os?.trim().toLowerCase()){
    case 'macos':case 'darwin':case 'windows':return 'desktop';
    case 'linux':return 'linux';
    default:return 'unknown';
  }
}
const icons={desktop:Monitor,linux:Server,unknown:Computer};
export function FavoriteDeviceIdentity({row,device,className='',showDetails=false}:{row:FavoriteDevice;device?:SharedDevice;className?:string;showDetails?:boolean}){
  const platform=platformOf(device),Icon=icons[platform];
  const details=device?[device.os,device.arch].filter(Boolean).join(' · '):'';
  return <div className={'favorite-device-identity '+className}><Avatar alt={platform==='desktop'?'电脑':platform==='linux'?'Linux 设备':'未知设备类型'} fallback={<Icon size={20} strokeWidth={1.6} aria-hidden="true"/>} size="md" shape="rounded" className={'favorite-device-avatar favorite-device-'+platform}/><div className="favorite-device-text"><strong>{favoriteDisplayName(row)}</strong>{showDetails&&details&&<small>{details}</small>}</div></div>;
}
