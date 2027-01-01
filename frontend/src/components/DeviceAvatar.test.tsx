import {render,screen} from '@testing-library/react';
import {expect,it} from 'vitest';
import {DeviceAvatar,devicePlatform} from './DeviceAvatar';
it('derives icon identity only from explicit platform metadata',()=>{
 expect(devicePlatform('darwin')).toBe('mac');
 expect(devicePlatform('Windows')).toBe('windows');
 expect(devicePlatform('linux')).toBe('linux');
 expect(devicePlatform('MacBook Pro')).toBe('unknown');
 expect(devicePlatform(null)).toBe('unknown');
 const view=render(<DeviceAvatar platform="linux" sizePx={44} decorative={false}/>);
 expect(screen.getByRole('img',{name:'Linux 设备'})).toBeVisible();
 view.rerender(<DeviceAvatar platform="macos"/>);
 expect(screen.queryByRole('img')).not.toBeInTheDocument();
});
