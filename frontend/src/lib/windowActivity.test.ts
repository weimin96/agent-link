import {expect,it,vi} from 'vitest';
import {isWindowVisible,subscribeWindowActivity} from './windowActivity';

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
