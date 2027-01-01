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
}
export interface FavoriteInput {
  id?:string;
  address?:string;
  label?:string;
  code?:string;
  session_id?:string;
}
export interface FavoriteApi {
  favoriteList():Promise<FavoriteDevice[]>;
  favoriteSave(input:FavoriteInput):Promise<FavoriteDevice>;
  favoriteRemove(id:string):Promise<void>;
  favoriteConnect(id:string,code:string|undefined,requestFullTerminal:boolean,requestedTools:AssistanceTool[]):Promise<void>;
}

export const favoriteDisplayName=(row:FavoriteDevice)=>row.label||displayDeviceId(row.address);
export function sameFavoriteTarget(a:FavoriteDevice,b:FavoriteDevice){
  return a.id===b.id&&a.address===b.address&&a.device_id===b.device_id;
}
/** Shared admission for both favorites and home. The stored code never enters
 * the WebView; the native core reads it only for the exact, refreshed target. */
export async function connectFavoriteFromSnapshot(api:Pick<FavoriteApi,'favoriteConnect'>,row:FavoriteDevice,fresh:FavoriteDevice[],code:string|undefined,allowed:()=>boolean){
  const target=fresh.find(item=>sameFavoriteTarget(item,row));
  if(!target||!allowed()||(!code?.trim()&&!target.has_code))throw Error('RequestConflict');
  const req=desktopAssistanceRequest();
  await api.favoriteConnect(row.id,code?.trim()||undefined,req.requestFullTerminal,req.requestedTools);
}
