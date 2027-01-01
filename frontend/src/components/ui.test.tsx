import {render,screen} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {Button,Field,Input} from './ui';
it('retains action label and blocks duplicate click when pending',async()=>{
 const click=vi.fn();const user=userEvent.setup();
 const view=render(<Button loading onClick={click}>保存</Button>);
 const button=screen.getByRole('button',{name:'保存'});
 expect(button).toBeDisabled();expect(button).toHaveAttribute('aria-busy','true');
 await user.click(button);expect(click).not.toHaveBeenCalled();
 view.rerender(<Button onClick={click}>保存</Button>);
 await user.click(button);expect(click).toHaveBeenCalledOnce();
});
it('uses native associated form labels and errors',()=>{
 render(<Field htmlFor="relay" label="中继地址" error="请输入地址"><Input id="relay" aria-describedby="relay-error" aria-invalid/></Field>);
 expect(screen.getByLabelText('中继地址')).toHaveAccessibleDescription('请输入地址');
});
