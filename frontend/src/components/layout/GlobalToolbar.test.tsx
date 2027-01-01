import {render,screen} from '@testing-library/react';
import {expect,it,vi} from 'vitest';
import userEvent from '@testing-library/user-event';
import {GlobalToolbar} from './GlobalToolbar';
it('only labels this device with a name reported by its connected core',()=>{
 const base={runtimeConnected:true,relayStatus:'connected' as const,preference:'system' as const,onTheme:vi.fn(),onIdentity:vi.fn()};
 const {rerender}=render(<GlobalToolbar {...base} localDeviceName="设计部工作站"/>);
 expect(screen.getByLabelText('本机协助名称')).toHaveTextContent('设计部工作站');
 rerender(<GlobalToolbar {...base} runtimeConnected={false} localDeviceName="旧名称"/>);
 expect(screen.queryByText('旧名称')).not.toBeInTheDocument();
 rerender(<GlobalToolbar {...base} localDeviceName="  "/>);
 expect(screen.queryByLabelText('本机协助名称')).not.toBeInTheDocument();
});

it('opens identity in page on explicit click, never in a floating disclosure',async()=>{
 const onIdentity=vi.fn();render(<GlobalToolbar runtimeConnected localDeviceName="工作站" relayStatus="connected" preference="system" onTheme={vi.fn()} onIdentity={onIdentity}/>);
 const button=screen.getByRole('button',{name:'本机身份'});const user=userEvent.setup();
 await user.hover(button);button.focus();expect(onIdentity).not.toHaveBeenCalled();
 expect(screen.queryByText('本机设备指纹')).not.toBeInTheDocument();
 await user.click(button);expect(onIdentity).toHaveBeenCalledTimes(1);
 expect(button.closest('details')).toBeNull();
});
