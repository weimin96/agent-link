import {act,renderHook} from '@testing-library/react';
import {afterEach,expect,it,vi} from 'vitest';
import {applyTheme,readThemePreference,useTheme} from './theme';

afterEach(()=>{localStorage.clear();document.documentElement.removeAttribute('data-theme');document.documentElement.classList.remove('dark');vi.unstubAllGlobals();});
it('loads and persists explicit preference and respects system updates only in system mode',()=>{
  let dark=true;
  const listeners=new Set<()=>void>();
  vi.stubGlobal('matchMedia',()=>({get matches(){return dark},addEventListener:(_:string,fn:()=>void)=>listeners.add(fn),removeEventListener:(_:string,fn:()=>void)=>listeners.delete(fn)}));
  applyTheme(readThemePreference());
  expect(document.documentElement).toHaveClass('dark');
  const {result,unmount}=renderHook(useTheme);
  act(()=>result.current.setPreference('light'));
  expect(document.documentElement).not.toHaveClass('dark');
  expect(readThemePreference()).toBe('light');
  expect(listeners.size).toBe(0);
  act(()=>result.current.setPreference('system'));
  expect(document.documentElement).toHaveClass('dark');
  dark=false;act(()=>listeners.forEach(fn=>fn()));
  expect(document.documentElement).not.toHaveClass('dark');
  unmount(); expect(listeners.size).toBe(0);
});
