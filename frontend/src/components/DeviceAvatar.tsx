import {Avatar,type AvatarProps} from '@weimin96/wiui';
import {Computer,Monitor,Server} from 'lucide-react';

export type DevicePlatform='mac'|'windows'|'linux'|'unknown';
/** Only classify a platform from explicit peer metadata, never names or IDs. */
export function devicePlatform(value?:string|null):DevicePlatform{
  switch(value?.trim().toLowerCase()){
    case 'mac':case 'macos':case 'darwin':return 'mac';
    case 'windows':case 'win32':return 'windows';
    case 'linux':return 'linux';
    default:return 'unknown';
  }
}
const icons={mac:Monitor,windows:Monitor,linux:Server,unknown:Computer};
const labels={mac:'Mac 设备',windows:'Windows 设备',linux:'Linux 设备',unknown:'未知设备类型'};
export function DeviceAvatar({platform,size='md',sizePx,decorative=true,className=''}:{
  platform?:string|null;size?:AvatarProps['size'];sizePx?:number;decorative?:boolean;className?:string;
}){
  const kind=devicePlatform(platform),Icon=icons[kind];
  return <Avatar alt={labels[kind]} decorative={decorative} fallback={<Icon size={sizePx!==undefined&&sizePx<30?17:20} strokeWidth={1.6} aria-hidden="true"/>} size={size} sizePx={sizePx} shape="rounded"
    className={`device-avatar device-avatar--${kind} ${className}`}/>;
}
