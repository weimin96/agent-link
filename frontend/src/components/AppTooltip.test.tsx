import {fireEvent,render,screen} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it} from 'vitest';
import {IconButton} from './ui';

it('uses WiUI for icon help, preserving the real accessible name and original description',async()=>{
 const user=userEvent.setup();
 render(<><span id="existing">永久授权说明</span><IconButton aria-label="收藏" aria-describedby="existing" tooltip="保存为常用设备">☆</IconButton></>);
 const trigger=screen.getByRole('button',{name:'收藏'});
 expect(trigger).not.toHaveAttribute('title');
 fireEvent.focus(trigger);
 const tip=await screen.findByRole('tooltip');
 expect(tip).toHaveTextContent('保存为常用设备');
 expect(trigger.getAttribute('aria-describedby')?.split(/\s+/)).toEqual(expect.arrayContaining(['existing',tip.id]));
 await user.keyboard('{Escape}');
 // Keyboard events need actual focus, not only the synthetic focus event.
 trigger.focus();await user.keyboard('{Escape}');
 expect(screen.queryByRole('tooltip')).not.toBeInTheDocument();
 expect(trigger).toHaveAttribute('aria-describedby','existing');
});

it('does not expose an interactive help surface for an unavailable button',async()=>{
 const user=userEvent.setup();
 render(<IconButton aria-label="复制" disabled tooltip="复制">×</IconButton>);
 const button=screen.getByRole('button',{name:'复制'});
 expect(button).toBeDisabled();expect(button).not.toHaveAttribute('title');
 await user.hover(button);expect(screen.queryByRole('tooltip')).not.toBeInTheDocument();
});
