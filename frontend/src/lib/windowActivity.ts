import {getCurrentWindow} from '@tauri-apps/api/window';
import {invoke} from './desktopFeedbackInvoke';

// UI work only. A blurred but visible window is not a hidden one; neither
// event changes remote permissions, connection state or an in-flight receipt.
export type WindowActivity = 'hidden' | 'visible' | 'foreground';
type Listener=(activity:WindowActivity)=>void;
const listeners=new Set<Listener>();
const emit=(state:WindowActivity)=>{for(const listener of [...listeners])listener(state);};
const nativeRuntime=()=>typeof window!=='undefined'&&'__TAURI_INTERNALS__' in window;
let nativeVisible:boolean|undefined;
let nativeGeneration=0;
let pending:Promise<boolean>|undefined;
let settleTimer:number|undefined;
let hiddenTimer:number|undefined;
let nativeDisposers:(()=>void)[]=[];

export function isWindowVisible(){
  return (typeof document==='undefined'||document.visibilityState!=='hidden')&&nativeVisible!==false;
}

// Windows WebView2 can keep document.visibilityState === "visible" after the
// native HWND is hidden or minimized. Reconcile from the OS-owned window,
// never from focus alone. A hidden-window calibration checks only native
// visibility; it does not read the desktop business-state journal.
function scheduleHiddenProbe(){
  window.clearTimeout(hiddenTimer);
  hiddenTimer=undefined;
  if(nativeRuntime()&&listeners.size>0&&nativeVisible===false){
    hiddenTimer=window.setTimeout(()=>{void refreshNativeWindowVisibility();},30000);
  }
}
function applyNativeVisibility(value:boolean|undefined){
  const before=isWindowVisible();
  nativeVisible=value;
  const after=isWindowVisible();
  if(before!==after)emit(after?'foreground':'hidden');
  scheduleHiddenProbe();
}
export function refreshNativeWindowVisibility():Promise<boolean>{
  if(!nativeRuntime()||listeners.size===0)return Promise.resolve(isWindowVisible());
  if(pending)return pending;
  const generation=nativeGeneration;
  const read=Promise.resolve().then(async()=>{
    // A single native command observes the owner window and reconciles
    // the Windows child render surface. Older runtimes retain the safe probe.
    try{return await invoke<boolean>('sync_window_surface_visibility');}
    catch{
      const native=getCurrentWindow();
      const [visible,minimized]=await Promise.all([native.isVisible(),native.isMinimized()]);
      return visible&&!minimized;
    }
  }).then(visible=>{
    if(generation===nativeGeneration&&listeners.size>0)applyNativeVisibility(visible);
    return isWindowVisible();
  }).catch(()=>{
    // If the local window API becomes unavailable, preserve the browser
    // fallback and existing authority/event behavior rather than stay hidden.
    if(generation===nativeGeneration&&listeners.size>0)applyNativeVisibility(undefined);
    return isWindowVisible();
  }).finally(()=>{if(pending===read)pending=undefined;});
  pending=read;
  return read;
}
function scheduleNativeProbe(){
  if(!nativeRuntime())return;
  window.clearTimeout(settleTimer);
  settleTimer=window.setTimeout(()=>{void refreshNativeWindowVisibility();},50);
}
const changed=()=>{emit(isWindowVisible()?'foreground':'hidden');scheduleNativeProbe();};
const focused=()=>{if(isWindowVisible())emit('foreground');scheduleNativeProbe();};
const blurred=()=>{if(isWindowVisible())emit('visible');scheduleNativeProbe();};
function startNativeObserver(){
  if(!nativeRuntime())return;
  const generation=++nativeGeneration;
  const retain=(dispose:()=>void)=>{
    if(generation!==nativeGeneration||listeners.size===0)dispose();
    else nativeDisposers.push(dispose);
  };
  try {
    const current=getCurrentWindow();
    // Native focus/resize hint includes a delayed query because WM_SHOWWINDOW
    // and focus can be delivered before the new visibility state is observable.
    void current.onFocusChanged(scheduleNativeProbe).then(retain).catch(()=>{});
    void current.onResized(scheduleNativeProbe).then(retain).catch(()=>{});
  }catch{/* The visibility probe retains the DOM fallback. */}
  void refreshNativeWindowVisibility();
}
function stopNativeObserver(){
  nativeGeneration++;
  window.clearTimeout(settleTimer);
  window.clearTimeout(hiddenTimer);
  settleTimer=undefined;
  hiddenTimer=undefined;
  pending=undefined;
  nativeVisible=undefined;
  for(const dispose of nativeDisposers)dispose();
  nativeDisposers=[];
}

/** Non-essential UI observers share browser and native window events.
 * Notifications describe changes/wake-ups, including focus and page restore. */
export function subscribeWindowActivity(listener:Listener):()=>void{
  if(typeof window==='undefined'||typeof document==='undefined')return ()=>{};
  const entry:Listener=state=>listener(state);
  listeners.add(entry);
  if(listeners.size===1){
    document.addEventListener('visibilitychange',changed);
    window.addEventListener('focus',focused);
    window.addEventListener('blur',blurred);
    window.addEventListener('pageshow',changed);
    startNativeObserver();
  }
  return ()=>{
    listeners.delete(entry);
    if(listeners.size===0){
      document.removeEventListener('visibilitychange',changed);
      window.removeEventListener('focus',focused);
      window.removeEventListener('blur',blurred);
      window.removeEventListener('pageshow',changed);
      stopNativeObserver();
    }
  };
}
