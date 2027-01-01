// UI work only. A blurred but visible window is not a hidden one; neither
// event changes remote permissions, connection state or an in-flight receipt.
export type WindowActivity = 'hidden' | 'visible' | 'foreground';
type Listener=(activity:WindowActivity)=>void;

export function isWindowVisible(){
  return typeof document==='undefined'||document.visibilityState!=='hidden';
}

const listeners=new Set<Listener>();
const emit=(state:WindowActivity)=>{for(const listener of [...listeners])listener(state);};
const changed=()=>emit(isWindowVisible()?'foreground':'hidden');
const focused=()=>{if(isWindowVisible())emit('foreground');};
const blurred=()=>{if(isWindowVisible())emit('visible');};

/** Non-essential UI observers share native browser events rather than their
 * own polling. Callers read isWindowVisible() on mount; notifications only
 * describe changes/wake-ups, including focus and page restore. */
export function subscribeWindowActivity(listener:Listener):()=>void{
  if(typeof window==='undefined'||typeof document==='undefined')return ()=>{};
  const entry:Listener=state=>listener(state);
  listeners.add(entry);
  if(listeners.size===1){
    document.addEventListener('visibilitychange',changed);
    window.addEventListener('focus',focused);
    window.addEventListener('blur',blurred);
    window.addEventListener('pageshow',changed);
  }
  return ()=>{
    listeners.delete(entry);
    if(listeners.size===0){
      document.removeEventListener('visibilitychange',changed);
      window.removeEventListener('focus',focused);
      window.removeEventListener('blur',blurred);
      window.removeEventListener('pageshow',changed);
    }
  };
}
