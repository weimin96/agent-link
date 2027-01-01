import {AppTooltip} from '../../components/AppTooltip';
import {DeviceAvatar,devicePlatform,type DevicePlatform} from '../../components/DeviceAvatar';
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
export type FavoriteDevicePlatform=DevicePlatform;
export function favoriteDevicePlatform(device?:SharedDevice):FavoriteDevicePlatform{return devicePlatform(device?.os);}
export function FavoriteDeviceIdentity({row,device,className='',showDetails=false}:{row:Pick<FavoriteDevice,'address'|'label'>;device?:SharedDevice;className?:string;showDetails?:boolean}){
  const details=device?[device.os,device.arch].filter(Boolean).join(' · '):'';
  return <div className={'favorite-device-identity '+className}><DeviceAvatar decorative={false} sizePx={34} platform={device?.os} className="favorite-device-avatar"/><div className="favorite-device-text"><strong>{favoriteDisplayName(row)}</strong>{showDetails&&<small>{details||'系统未知'}</small>}</div></div>;
}

export function FavoriteConnectionTime({value,className=''}:{value:number|null|undefined;className?:string}){
  const {label,iso}=formatLastConnection(value);
  return <AppTooltip content={label==='—'?'暂无成功连接记录':undefined}><time className={'favorite-last-connection '+className} dateTime={iso}>{label}</time></AppTooltip>;
}
