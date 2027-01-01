import {act,renderHook} from '@testing-library/react';
import {expect,it,vi} from 'vitest';
import {useDeadlineClock,useDisplayClock} from './displayClock';

it('pauses hidden countdown painting but preserves the actual deadline and refreshes the display on wake',async()=>{
  vi.useFakeTimers();vi.setSystemTime(100000);
  let visible=true;
  const visibility=vi.spyOn(document,'visibilityState','get').mockImplementation(()=>visible?'visible':'hidden');
  const deadline=new Date(Date.now()+2500).toISOString();
  const display=renderHook(()=>useDisplayClock(true));
  const authority=renderHook(()=>useDeadlineClock([deadline]));
  try{
    await act(async()=>vi.advanceTimersByTimeAsync(1000));
    expect(display.result.current).toBe(101000);
    act(()=>{visible=false;document.dispatchEvent(new Event('visibilitychange'));});
    await act(async()=>vi.advanceTimersByTimeAsync(2000));
    expect(display.result.current).toBe(101000);
    expect(authority.result.current).toBeGreaterThanOrEqual(Date.parse(deadline));
    act(()=>{visible=true;document.dispatchEvent(new Event('visibilitychange'));});
    expect(display.result.current).toBe(103000);
  }finally{
    display.unmount();authority.unmount();visibility.mockRestore();vi.useRealTimers();
  }
});
