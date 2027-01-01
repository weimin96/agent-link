import {render,screen,waitFor} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {describe,it,expect,vi} from 'vitest';
import {LocalPathField} from './LocalPathField';
describe('native local path field',()=>{
  it('selects only a path, does not change it on cancel, and reports errors',async()=>{
    const pick=vi.fn<NonNullable<import('../lib/bridge').DesktopBridge['pickLocalPath']>>().mockResolvedValueOnce(null).mockResolvedValueOnce('/safe/new.txt').mockRejectedValueOnce(new Error('不能覆盖已有文件'));
    const change=vi.fn();
    render(<LocalPathField label="保存路径" value="/original.txt" onChange={change} picker={pick} choices={[{kind:'new_file',label:'选择保存位置'}]}/>);
    const user=userEvent.setup();
    await user.click(screen.getByRole('button',{name:'选择保存位置'}));await waitFor(()=>expect(pick).toHaveBeenCalledWith('new_file'));
    expect(change).not.toHaveBeenCalled();
    await user.click(screen.getByRole('button',{name:'选择保存位置'}));await waitFor(()=>expect(change).toHaveBeenCalledWith('/safe/new.txt'));
    await user.click(screen.getByRole('button',{name:'选择保存位置'}));expect(await screen.findByRole('alert')).toHaveTextContent('不能覆盖已有文件');
    expect(change).toHaveBeenCalledTimes(1);
  });
});
