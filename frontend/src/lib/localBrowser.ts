import {invoke} from './desktopFeedbackInvoke';

export type FolderGrant={id:string;path:string};
export type LocalEntry={name:string;is_dir:boolean;size_bytes:number;modified_ms:number|null};
export interface LocalBrowser{
  defaultFolder?():Promise<FolderGrant|null>;
  choose():Promise<FolderGrant|null>;
  list(id:string,relative:string):Promise<{entries:LocalEntry[];partial:boolean}>;
  resolve(id:string,relative:string,newFile:boolean):Promise<string>;
  close(id:string):Promise<void>;
}
const native:LocalBrowser={
  defaultFolder:()=>invoke('default_transfer_folder'),
  choose:()=>invoke('choose_transfer_folder'),
  list:(id,relative)=>invoke('list_transfer_folder',{id,relative}),
  resolve:(id,relative,newFile)=>invoke('resolve_transfer_file',{id,relative,newFile}),
  close:id=>invoke('close_transfer_folder',{id}),
};
// This is a UI-local capability, not an operation available through the remote bridge.
export function localFolderBrowser():LocalBrowser|undefined{
  return typeof window!=='undefined'&&'__TAURI_INTERNALS__' in window?native:undefined;
}
