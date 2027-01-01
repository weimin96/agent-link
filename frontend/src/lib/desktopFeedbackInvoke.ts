import {invoke as nativeInvoke} from '@tauri-apps/api/core';
import {describeDesktopError,DesktopOperationError} from './desktopFeedback';

// Classify the action name, never its user-supplied arguments, file paths or codes.
function context(command:string,args:unknown){
  const body=command==='controller_workspace'&&args&&typeof args==='object'&&'operation'in args?args.operation:null;
  const name=body&&typeof body==='object'&&'operation'in body&&typeof body.operation==='string'?body.operation:command;
  if(/terminal/.test(name))return 'terminal';
  if(/file|transfer|pull|push|local_path/.test(name))return 'file';
  if(name==='check_update'||name==='download_update'||name==='install_update')return 'update';
  if(/^plugin_/.test(name))return 'plugin';
  if(/approve|approval|confirm|deny/.test(name))return 'approval';
  if(/connect|invite|remembered|stop_session|revoke_active/.test(name))return 'connection';
  if(/task|log|action/.test(name))return 'task';
  if(/policy|relay|resource|config|diagnostic/.test(name))return 'settings';
  return command==='controller_workspace'?'workspace':'general';
}
export const invoke:typeof nativeInvoke=async <T>(...args:Parameters<typeof nativeInvoke>):Promise<T>=>{
  try{return await nativeInvoke<T>(...args);}
  catch(cause){throw new DesktopOperationError(describeDesktopError(cause,context(args[0],args[1])));}
};
