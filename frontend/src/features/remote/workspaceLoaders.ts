import type {WorkspaceSection} from './RemoteWorkspace';

export const loadNetworkWorkspace=()=>import('./NetworkWorkspace');
export const loadEnvironmentCompare=()=>import('./EnvironmentCompare');
export const loadDualPaneTransfer=()=>import('./DualPaneTransfer');
export const loadWorkflowWorkspace=()=>import('./WorkflowWorkspace');
export const loadTerminalWorkspace=()=>import('./TerminalWorkspace');
export const loadTerminalViewport=()=>import('./NativeTerminalViewport');
export const loadPluginToolsWorkspace=()=>import('./PluginToolsWorkspace');

const loaded=new WeakSet<()=>Promise<unknown>>();
const inflight=new WeakMap<()=>Promise<unknown>,Promise<unknown>>();

/** Deduplicates successful and in-flight intent preloads. Failures stay
 * recoverable through the module's own render-time error boundary. */
export function preloadOnce(load:()=>Promise<unknown>):void{
  if(loaded.has(load)||inflight.has(load))return;
  const task=load().then(()=>{loaded.add(load);inflight.delete(load);},()=>{inflight.delete(load);});
  inflight.set(load,task);
}

export function preloadTerminal():void{
  preloadOnce(loadTerminalWorkspace);
  // Warm the viewport and xterm in parallel so opening terminal never runs a
  // two-level chunk waterfall.
  preloadOnce(loadTerminalViewport);
}

/** Warm only the section the operator is pointing at, never the whole workspace. */
export function preloadWorkspaceSection(section:WorkspaceSection):void{
  switch(section){
    case 'network':preloadOnce(loadNetworkWorkspace);break;
    case 'environment':preloadOnce(loadEnvironmentCompare);break;
    case 'transfers':preloadOnce(loadDualPaneTransfer);break;
    case 'automation':preloadOnce(loadWorkflowWorkspace);break;
    case 'terminal':preloadTerminal();break;
    case 'browser':
    case 'computer':preloadOnce(loadPluginToolsWorkspace);break;
    default:break;
  }
}
