import type {AssistanceTool} from './types';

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
