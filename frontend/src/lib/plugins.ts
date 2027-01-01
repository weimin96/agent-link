import {invoke} from './desktopFeedbackInvoke';

export type PluginId = 'agent-browser' | 'cua-driver';
export type PluginSource = 'auto' | 'github' | 'mirror';
export type PluginOperation = 'install' | 'enable' | 'disable' | 'update' | 'rollback' | 'uninstall' | 'recover';
export interface LocalPlugin {
  id:PluginId;
  name:string;
  capabilities:string[];
  current_version:string|null;
  available_version:string|null;
  previous_version:string|null;
  enabled:boolean;
  sources:{github:boolean; mirror:boolean};
  unavailable_reason:string|null;
  progress:{phase:string; source:Exclude<PluginSource,'auto'>|null; received:number; total:number|null}|null;
  /** Native runtime proof, not installation or enabled preference. Older cores omit it. */
  remote_access?:{builtin?:boolean;status:'available'|'limited'|'blocked'|'unverified';reason?:string|null;operations?:string[]};
  computer_scope?:{selection_supported:boolean;scope_label?:string|null;reason?:string|null};
  browser_scope?:{selection_supported:boolean;selected:boolean};
  health_error?:string|null;
  enable_unavailable_reason?:string|null;
  /** This pinned package has no embedded Windows Authenticode signature. */
  unsigned_package_confirmation?:boolean;
  cleanup_pending?:boolean;
  management_blocked?:boolean;
  license?:string;
  last_source?:Exclude<PluginSource,'auto'>|null;
  last_received?:number|null;
}
export interface CuaPreflight {
  status:'host_matched'|'unavailable'|'failed';
  reason:string;
  host_verified:boolean;
  accessibility:boolean|null;
  screen_recording:boolean|null;
  capture_verified:boolean;
  bounded_driver_verified?:boolean;
  cleanup_confirmed?:boolean;
}
export interface ComputerWindowCandidate {candidate_id:string;scope_label:string;expires_at_ms:number}
export interface ComputerWindowCandidates {candidates:ComputerWindowCandidate[];reason?:string|null}
export interface PluginCenterApi {
  list():Promise<LocalPlugin[]>;
  change(id:PluginId,operation:PluginOperation,source:PluginSource|null,unsignedPackageConfirmed?:boolean):Promise<LocalPlugin>;
  cancel(id:PluginId):Promise<void>;
  preflight?(id:PluginId):Promise<CuaPreflight>;
  computerCandidates?():Promise<ComputerWindowCandidates>;
  computerSelect?(candidateId:string):Promise<{scope_label:string;selected:boolean}>;
  computerClear?():Promise<void>;
  browserSelection?():Promise<{selected:boolean;url?:string|null}>;
  browserSelect?(url:string):Promise<{selected:boolean;url?:string|null}>;
  browserClear?():Promise<{selected:boolean;url?:string|null}>;
}
/** These commands exist only on the target's local WebView; never use a shared/remote workspace. */
export const localPluginCenter:PluginCenterApi = {
  list:()=>invoke('plugin_list'),
  change:(id,operation,source,unsignedPackageConfirmed)=>invoke('plugin_change',{id,operation,source,unsignedPackageConfirmed:unsignedPackageConfirmed??null}),
  cancel:(id)=>invoke('plugin_cancel',{id}),
  preflight:(id)=>invoke('plugin_preflight',{id}),
  computerCandidates:()=>invoke('plugin_computer_candidates'),
  computerSelect:candidateId=>invoke('plugin_computer_select',{candidateId}),
  computerClear:()=>invoke('plugin_computer_clear'),
  browserSelection:()=>invoke('plugin_browser_selection'),
  browserSelect:url=>invoke('plugin_browser_select',{url}),
  browserClear:()=>invoke('plugin_browser_clear'),
};
