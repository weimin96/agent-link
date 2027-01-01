import {render,screen,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {GlobalToolbar} from './GlobalToolbar';
it('only labels this device with a name reported by its connected core',()=>{
 const base={runtimeConnected:true,relayStatus:'connected' as const,preference:'system' as const,onTheme:vi.fn()};
 const {rerender}=render(<GlobalToolbar {...base} localDeviceName="设计部工作站"/>);
 expect(screen.getByLabelText('本机协助名称')).toHaveTextContent('设计部工作站');
 rerender(<GlobalToolbar {...base} runtimeConnected={false} localDeviceName="旧名称"/>);
 expect(screen.queryByText('旧名称')).not.toBeInTheDocument();
 rerender(<GlobalToolbar {...base} localDeviceName="  "/>);
 expect(screen.queryByLabelText('本机协助名称')).not.toBeInTheDocument();
});

it('does not duplicate the sidebar identity action or show a fingerprint in the top status bar',()=>{
 render(<GlobalToolbar runtimeConnected localDeviceName="工作站" relayStatus="connected" preference="system" onTheme={vi.fn()}/>);
 expect(screen.queryByRole('button',{name:'本机身份'})).toBeNull();
 expect(screen.queryByText('本机设备指纹')).not.toBeInTheDocument();
 expect(screen.getByLabelText('外观主题：跟随系统')).toBeVisible();
});

it('makes the off-workbench session indicator a real return action without a duplicated status icon',async()=>{
 const user=userEvent.setup(),onReturnSession=vi.fn();
 render(<GlobalToolbar runtimeConnected relayStatus="connected" preference="system" onTheme={vi.fn()} assisting onReturnSession={onReturnSession}/>);
 expect(screen.queryByRole('img',{name:'协助对方'})).not.toBeInTheDocument();
 await user.click(screen.getByRole('button',{name:'返回当前协助会话'}));expect(onReturnSession).toHaveBeenCalledOnce();
});

it('uses the shared radio menu for actual theme choices, with Escape and focus restoration',async()=>{
 const onTheme=vi.fn();const user=userEvent.setup();
 const props={runtimeConnected:true,relayStatus:'connected' as const,preference:'system' as const,onTheme};
 const {rerender}=render(<GlobalToolbar {...props}/>);
 const trigger=screen.getByRole('button',{name:'外观主题：跟随系统'});await user.click(trigger);
 const menu=within(screen.getByRole('menu',{name:'外观主题'}));
 expect(menu.getByRole('menuitemradio',{name:'跟随系统'})).toHaveAttribute('aria-checked','true');
 await user.click(menu.getByRole('menuitemradio',{name:'深色'}));expect(onTheme).toHaveBeenCalledExactlyOnceWith('dark');
 expect(screen.queryByRole('menu')).toBeNull();expect(trigger).toHaveFocus();
 rerender(<GlobalToolbar {...props} preference="dark"/>);
 const darkTrigger=screen.getByRole('button',{name:'外观主题：深色'});darkTrigger.focus();await user.keyboard('{ArrowDown}');
 expect(within(screen.getByRole('menu')).getByRole('menuitemradio',{name:'深色'})).toHaveAttribute('aria-checked','true');
 await user.keyboard('{Escape}');expect(screen.queryByRole('menu')).toBeNull();expect(darkTrigger).toHaveFocus();
});
