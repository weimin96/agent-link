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

it('only retains the explicit incoming-control zone, not a redundant outgoing shortcut',()=>{
 const props={runtimeConnected:true,relayStatus:'connected' as const,preference:'system' as const,onTheme:vi.fn()};
 const {rerender}=render(<GlobalToolbar {...props}/>);
 expect(document.querySelector('.toolbar-session-zone')).toBeNull();
 expect(screen.queryByRole('button',{name:'返回当前协助会话'})).toBeNull();
 rerender(<GlobalToolbar {...props} receiving sessionControls={<button>停止对方协助</button>}/>);
 expect(screen.getByRole('img',{name:'接受协助'})).toBeVisible();
 expect(screen.getByRole('button',{name:'停止对方协助'})).toBeVisible();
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

it('animates only the actual accepting/reconnecting and active refresh states without duplicating the status marker',()=>{
 const props={runtimeConnected:true,relayStatus:'connected' as const,preference:'system' as const,onTheme:vi.fn(),onRefresh:vi.fn()};
 const {rerender}=render(<GlobalToolbar {...props}/>);
 const closed=screen.getByText('未开放').closest('[data-wii-badge]')!;
 expect(closed).not.toHaveAttribute('data-pulse');
 expect(closed).toHaveAttribute('data-tone','neutral');
 rerender(<GlobalToolbar {...props} receivingIndicator={{state:'connectable',label:'可连接',tooltip:'临时协助码可用 · 中继连接已核验'}}/>);
 const online=screen.getByText('可连接').closest('[data-wii-badge]')!;
 expect(online).toHaveAttribute('data-pulse');
 expect(online).toHaveAttribute('data-pulse-pattern','stagger');
 const segments=[...online.querySelectorAll<SVGPathElement>('[data-wii-motion-segment]')];
 expect(segments).toHaveLength(4);
 expect(segments.map(path=>path.style.getPropertyValue('--wii-motion-segment-index'))).toEqual(['0','1','2','3']);
 expect(online.querySelectorAll('.wii-badge-indicator')).toHaveLength(1);
 expect(online.querySelector('.wii-badge-dot')).toBeNull();
 expect(screen.getByRole('button',{name:'刷新当前页'})).not.toHaveAttribute('data-loading');
 rerender(<GlobalToolbar {...props} relayStatus="reconnecting" refreshing/>);
 const connecting=screen.getByText('连接中').closest('[data-wii-badge]')!;
 expect(connecting).not.toHaveAttribute('data-pulse');
 expect(connecting.querySelector('[data-wii-spinner-standalone]')).not.toBeNull();
 expect(screen.getByRole('button',{name:'刷新当前页'})).toHaveAttribute('data-loading');
 expect(screen.getByRole('button',{name:'刷新当前页'})).toBeDisabled();
 rerender(<GlobalToolbar {...props} relayStatus="offline" refreshing={false}/>);
 const offline=screen.getByText('离线').closest('[data-wii-badge]')!;
 expect(offline).not.toHaveAttribute('data-pulse');
 expect(offline.querySelector('[data-wii-motion-segment]')).toBeNull();
 expect(offline.querySelector('[data-wii-spinner-standalone]')).toBeNull();
 expect(screen.getByRole('button',{name:'刷新当前页'})).not.toHaveAttribute('data-loading');
});

it('invokes real refresh once, without entering pending for an immediate operation',async()=>{
 const refresh=vi.fn();
 render(<GlobalToolbar runtimeConnected relayStatus="connected" preference="system" onTheme={vi.fn()} onRefresh={refresh}/>);
 const button=screen.getByRole('button',{name:'刷新当前页'});
 expect(button.querySelector('[data-wii-feedback-icon]')).not.toBeNull();
 expect(button).toHaveAttribute('data-size','sm');
 await userEvent.setup().click(button);
 expect(refresh).toHaveBeenCalledOnce();
 expect(button).toBeEnabled();
 expect(button).not.toHaveAttribute('aria-busy');
});
