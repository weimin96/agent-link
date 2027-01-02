import type {AssistanceTool} from './types';
import {desktopAssistanceRequest,displayDeviceId} from './deviceInvite';

export interface FavoriteDevice {
  id:string;
  address:string;
  device_id:string|null;
  label:string|null;
  has_code:boolean;
  verified:boolean;
  bound:boolean;
  active_sessions:string[];
  last_connected_at_ms?:number|null;
  verified_fingerprint?:string|null;
}
/** A manual favorite connection may be accepted before the peer decides.
 * This one-use in-memory draft travels to the assistance form, never storage. */
export interface FavoriteConnectionDraft {row:FavoriteDevice;code:string;}
export interface FavoriteInput {
  id?:string;
  address?:string;
  label?:string;
  code?:string;
  session_id?:string;
  expected_recent_fingerprint?:string;
}
export interface FavoriteApi {
  favoriteList():Promise<FavoriteDevice[]>;
  favoriteRevealCode(id:string,address:string,deviceId:string|null):Promise<string>;
  favoriteSave(input:FavoriteInput):Promise<FavoriteDevice>;
  favoriteRemove(id:string):Promise<void>;
  favoriteConnect(id:string,code:string|undefined,requestFullTerminal:boolean,requestedTools:AssistanceTool[]):Promise<void>;
}

export const favoriteDisplayName=(row:Pick<FavoriteDevice,'address'|'label'>)=>row.label||displayDeviceId(row.address);
export function validLastConnection(value:number|null|undefined):value is number {
  return typeof value==='number'&&Number.isSafeInteger(value)&&value>0&&Number.isFinite(new Date(value).getTime());
}
export function formatLastConnection(value:number|null|undefined){
  if(!validLastConnection(value))return {label:'—',iso:undefined};
  const date=new Date(value);
  return {label:date.toLocaleString('zh-CN',{year:'numeric',month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hour12:false}),iso:date.toISOString()};
}
export function sameFavoriteTarget(a:FavoriteDevice,b:FavoriteDevice){
  return a.id===b.id&&a.address===b.address&&a.device_id===b.device_id;
}
/** Shared admission for both favorites and home. The stored code never enters
 * the WebView during connection; the native core reads it only for the exact, refreshed target. */
export async function connectFavoriteFromSnapshot(api:Pick<FavoriteApi,'favoriteConnect'>,row:FavoriteDevice,fresh:FavoriteDevice[],code:string|undefined,allowed:()=>boolean){
  const target=fresh.find(item=>sameFavoriteTarget(item,row));
  if(!target||!allowed()||(!code?.trim()&&!target.has_code))throw Error('RequestConflict');
  const req=desktopAssistanceRequest();
  await api.favoriteConnect(row.id,code?.trim()||undefined,req.requestFullTerminal,req.requestedTools);
}
