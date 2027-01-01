import {render,screen} from '@testing-library/react';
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
