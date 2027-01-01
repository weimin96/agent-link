import {fireEvent,render,screen,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {AppShell} from './AppShell';
it('allows keyboard navigation without exposing global tasks or intercepting form input/approval',()=>{
 const navigate=vi.fn(),identity=vi.fn();
 const base={onIdentity:identity,toolbar:null,sessionControls:null,activeTab:'assist' as const,workspace:true,onNavigate:navigate};
 const {rerender}=render(<AppShell {...base} overlays={null}><input aria-label="输入协助码"/></AppShell>);
 const nav=screen.getByRole('navigation',{name:'主导航'});
 expect(screen.queryByRole('button',{name:'任务'})).toBeNull();
 fireEvent.keyDown(nav,{altKey:true,code:'Digit2',key:'2'});
 expect(identity).toHaveBeenCalledOnce();expect(navigate).not.toHaveBeenCalled();
 fireEvent.keyDown(nav,{altKey:true,code:'Digit3',key:'3'});expect(navigate).toHaveBeenLastCalledWith('plugins');navigate.mockClear();
 fireEvent.keyDown(screen.getByRole('textbox'),{altKey:true,code:'Digit5',key:'5'});
 expect(navigate).not.toHaveBeenCalled();
 rerender(<AppShell {...base} overlays={<div role="dialog" aria-modal="true">授权</div>}><input aria-label="输入协助码"/></AppShell>);
 fireEvent.keyDown(nav,{altKey:true,code:'Digit5',key:'5'});
 expect(navigate).not.toHaveBeenCalled();
});

it('opens favorites as a distinct page without disturbing established keyboard shortcuts',()=>{
 const navigate=vi.fn(),identity=vi.fn();render(<AppShell onIdentity={identity} toolbar={null} sessionControls={null} activeTab="favorites" workspace={false} onNavigate={navigate} overlays={null}>收藏列表</AppShell>);
 expect(screen.getByRole('heading',{name:'收藏设备'})).toBeVisible();expect(screen.queryByRole('button',{name:'我的设备'})).toBeNull();
 const item=screen.getByRole('button',{name:'收藏设备'});expect(item).toHaveAttribute('aria-current','page');
 fireEvent.keyDown(screen.getByRole('navigation'),{altKey:true,code:'Digit7',key:'7'});expect(navigate).toHaveBeenLastCalledWith('favorites');
 fireEvent.keyDown(screen.getByRole('navigation'),{altKey:true,code:'Digit2',key:'2'});expect(identity).toHaveBeenCalledOnce();expect(navigate).toHaveBeenLastCalledWith('favorites');
});


it('does not duplicate file transfer in the global sidebar or bind Alt+8',()=>{
 const onNavigate=vi.fn(),base={toolbar:null,sessionControls:null,activeTab:'assist' as const,workspace:true,onNavigate,overlays:null};
 render(<AppShell {...base}>workbench</AppShell>);
 const nav=screen.getByRole('navigation',{name:'主导航'});
 expect(screen.queryByRole('button',{name:'文件传输'})).toBeNull();
 fireEvent.keyDown(nav,{altKey:true,code:'Digit8',key:'8'});expect(onNavigate).not.toHaveBeenCalled();
});

it('places the plugin center in main navigation with the free Alt+3 shortcut',()=>{
  const onNavigate=vi.fn(),props={toolbar:null,sessionControls:null,activeTab:'assist' as const,workspace:false,onNavigate,overlays:null};
  render(<AppShell {...props}>home</AppShell>);
  const nav=screen.getByRole('navigation',{name:'主导航'});
  const plugin=screen.getByRole('button',{name:'插件中心'});
  expect(plugin).toHaveAttribute('aria-keyshortcuts','Alt+3');
  fireEvent.click(plugin);expect(onNavigate).toHaveBeenLastCalledWith('plugins');
  onNavigate.mockClear();
  fireEvent.keyDown(nav,{altKey:true,code:'Digit3',key:'3'});expect(onNavigate).toHaveBeenCalledExactlyOnceWith('plugins');
});

it('uses the fixed compact rail in the requested order, with the identity action in its footer',async()=>{
 const identity=vi.fn(),navigate=vi.fn();
 const user=userEvent.setup();
 render(<AppShell onIdentity={identity} toolbar={null} sessionControls={null} activeTab="assist" workspace={false} onNavigate={navigate} overlays={null}>工作台</AppShell>);
 const rail=screen.getByRole('complementary',{name:'AgentLink'});
 expect(rail).toHaveAttribute('data-sidebar-variant','rail');
 expect(within(rail).getByRole('img',{name:'AgentLink'})).toHaveAttribute('src','/agentlink-mark.png');
 expect(rail).toHaveAttribute('data-rail-appearance','plain');
 expect(rail).toHaveAttribute('data-rail-align','center');
 const nav=within(rail).getByRole('navigation',{name:'主导航'});
 expect(within(nav).getAllByRole('button').map(button=>button.textContent)).toEqual(['协助','收藏','记录','插件','AI 接入','设置']);
 const button=within(rail).getByRole('button',{name:'本机身份'});
 expect(button).toHaveAttribute('data-shape','rounded');
 expect(button).toHaveAttribute('data-variant','ghost');
 expect(nav.querySelectorAll('button svg[aria-hidden=true]')).toHaveLength(6);
 expect(button).toHaveAttribute('aria-keyshortcuts','Alt+2');
 await user.hover(button);button.focus();expect(identity).not.toHaveBeenCalled();
 await user.click(button);expect(identity).toHaveBeenCalledOnce();
 expect(within(rail).queryByRole('button',{name:/收起|展开/})).toBeNull();
 within(nav).getByRole('button',{name:'插件中心'}).focus();await user.keyboard('{ArrowDown}{Enter}');
 expect(navigate).toHaveBeenLastCalledWith('ai');
});
