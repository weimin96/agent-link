import {expect,it,vi} from 'vitest';
import {isWindowVisible,refreshNativeWindowVisibility,subscribeWindowActivity} from './windowActivity';

const native=vi.hoisted(()=>({
  isVisible:vi.fn(),isMinimized:vi.fn(),onFocusChanged:vi.fn(),onResized:vi.fn(),syncVisibility:vi.fn()
}));
vi.mock('@tauri-apps/api/window',()=>({getCurrentWindow:()=>native}));
vi.mock('@tauri-apps/api/core',()=>({invoke:native.syncVisibility}));

it('distinguishes a visible blur from hiding, wakes after focus/restore and cleans all listeners',()=>{
  let visible=true;
  const state=vi.spyOn(document,'visibilityState','get').mockImplementation(()=>visible?'visible':'hidden');
  const a=vi.fn(),b=vi.fn(),stopA=subscribeWindowActivity(a),stopB=subscribeWindowActivity(b);
  try{
    expect(isWindowVisible()).toBe(true);
    window.dispatchEvent(new Event('blur'));
    expect(a.mock.calls).toEqual([['visible']]);
    expect(b.mock.calls).toEqual([['visible']]);
    visible=false;document.dispatchEvent(new Event('visibilitychange'));
    window.dispatchEvent(new Event('focus'));
    expect(a.mock.calls).toEqual([['visible'],['hidden']]);
    expect(isWindowVisible()).toBe(false);
    stopA();
    visible=true;document.dispatchEvent(new Event('visibilitychange'));
    window.dispatchEvent(new Event('pageshow'));
    expect(b.mock.calls).toEqual([['visible'],['hidden'],['foreground'],['foreground']]);
    expect(a).toHaveBeenCalledTimes(2);
    stopB();window.dispatchEvent(new Event('focus'));expect(b).toHaveBeenCalledTimes(4);
  }finally{stopA();stopB();state.mockRestore();}
});

it('uses native visibility when WebView2 never reports a hidden document and releases listeners',async()=>{
  vi.useFakeTimers();
  vi.stubGlobal('__TAURI_INTERNALS__',{});
  const dom=vi.spyOn(document,'visibilityState','get').mockReturnValue('visible');
  const offFocus=vi.fn(),offResize=vi.fn();
  let focus=()=>{}, resize=()=>{};
  native.onFocusChanged.mockImplementation(async(fn:()=>void)=>{focus=fn;return offFocus;});
  native.onResized.mockImplementation(async(fn:()=>void)=>{resize=fn;return offResize;});
  native.syncVisibility.mockRejectedValue(new Error('legacy native command absent'));
  native.isVisible.mockResolvedValue(true);
  native.isMinimized.mockResolvedValue(false);
  const listener=vi.fn(),stop=subscribeWindowActivity(listener);
  try{
    expect(await refreshNativeWindowVisibility()).toBe(true);
    native.isVisible.mockResolvedValue(false);
    focus();
    await vi.advanceTimersByTimeAsync(50);
    expect(isWindowVisible()).toBe(false);
    expect(listener.mock.calls).toEqual([['hidden']]);
    native.isVisible.mockResolvedValue(true);
    native.isMinimized.mockResolvedValue(true);
    resize();
    await vi.advanceTimersByTimeAsync(50);
    expect(isWindowVisible()).toBe(false);
    native.isMinimized.mockResolvedValue(false);
    // Recovery works even when native focus/resize notification is absent.
    await vi.advanceTimersByTimeAsync(30000);
    expect(isWindowVisible()).toBe(true);
    expect(listener.mock.calls).toEqual([['hidden'],['foreground']]);
    native.isVisible.mockRejectedValue(new Error('native probe failed'));
    expect(await refreshNativeWindowVisibility()).toBe(true);
    stop();
    expect(offFocus).toHaveBeenCalledOnce();
    expect(offResize).toHaveBeenCalledOnce();
    expect(vi.getTimerCount()).toBe(0);
  }finally{stop();dom.mockRestore();vi.unstubAllGlobals();vi.useRealTimers();vi.clearAllMocks();}
});


it('uses a single native surface reconciliation and wakes immediately on restoration',async()=>{
  vi.useFakeTimers();
  vi.stubGlobal('__TAURI_INTERNALS__',{});
  const dom=vi.spyOn(document,'visibilityState','get').mockReturnValue('visible');
  let focus=()=>{};
  native.onFocusChanged.mockImplementation(async(fn:()=>void)=>{focus=fn;return ()=>{};});
  native.onResized.mockResolvedValue(()=>{});
  native.syncVisibility.mockResolvedValue(true);
  native.isVisible.mockClear();native.isMinimized.mockClear();
  const listener=vi.fn(),stop=subscribeWindowActivity(listener);
  try{
    expect(await refreshNativeWindowVisibility()).toBe(true);
    expect(native.syncVisibility).toHaveBeenCalledWith('sync_window_surface_visibility');
    native.syncVisibility.mockResolvedValue(false);
    focus();await vi.advanceTimersByTimeAsync(50);
    expect(isWindowVisible()).toBe(false);
    native.syncVisibility.mockResolvedValue(true);
    focus();await vi.advanceTimersByTimeAsync(50);
    expect(isWindowVisible()).toBe(true);
    expect(listener.mock.calls).toEqual([['hidden'],['foreground']]);
    expect(native.isVisible).not.toHaveBeenCalled();
    expect(native.isMinimized).not.toHaveBeenCalled();
  }finally{stop();dom.mockRestore();vi.unstubAllGlobals();vi.useRealTimers();vi.clearAllMocks();}
});
