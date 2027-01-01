import {render,screen} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it,vi} from 'vitest';
import {createRef} from 'react';
import {Button,Field,IconButton,Input,Select} from './ui';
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

it('forwards WiUI sizes, neutral tone, logical alignment, pressed and soft-disabled semantics',async()=>{
 const click=vi.fn();
 render(<Button size="xs" shape="pill" tone="neutral" variant="primary" align="start" pressed softDisabled onClick={click}>选项</Button>);
 const button=screen.getByRole('button',{name:'选项'});
 expect(button).toHaveAttribute('data-size','xs');
 expect(button).toHaveAttribute('data-shape','pill');
 expect(button).toHaveAttribute('data-tone','neutral');
 expect(button).toHaveAttribute('data-align','start');
 expect(button).toHaveAttribute('aria-pressed','true');
 expect(button).toHaveAttribute('aria-disabled','true');
 expect(button).not.toBeDisabled();
 await userEvent.click(button);expect(click).not.toHaveBeenCalled();
});
it('forwards Input sizes, adornments, value events, native ref and explicit ARIA',async()=>{
 const changed=vi.fn();const ref=createRef<HTMLInputElement>();
 render(<Input ref={ref} id="prefixed" aria-label="地址" aria-invalid={false} prefix={<span>https://</span>} suffix={<span>端口</span>} size="lg" onValueChange={changed} className="ui-field additional"/>);
 const input=screen.getByRole('textbox',{name:'地址'});
 expect(input).toBe(ref.current);
 expect(input).toHaveAttribute('aria-invalid','false');
 const shell=input.closest('[data-wii-input-shell]')!;
 expect(shell).toHaveAttribute('data-size','lg');
 expect(shell.className.split(/\s+/).filter(x=>x==='ui-field')).toHaveLength(1);
 expect(screen.getByText('https://')).toBeVisible();
 await userEvent.type(input,'local');expect(changed).toHaveBeenLastCalledWith('local');
});
it('preserves native select visual shape, size, numeric rows and selection events',async()=>{
 const change=vi.fn();
 const view=render(<Select aria-label="模式" size="lg" shape="pill" onChange={change}><option value="one">一</option><option value="two">二</option></Select>);
 const select=screen.getByRole('combobox',{name:'模式'});
 expect(select).toHaveAttribute('data-size','lg');expect(select).toHaveAttribute('data-shape','pill');
 await userEvent.selectOptions(select,'two');expect(change).toHaveBeenCalledOnce();
 view.rerender(<Select aria-label="模式" size={3}><option>一</option><option>二</option></Select>);
 expect(screen.getByRole('listbox',{name:'模式'})).toHaveAttribute('size','3');
});

it('uses distinct standard and icon button defaults and forwards real WiUI sizes directly',()=>{
 const view=render(<><Button>操作</Button><IconButton aria-label="图标操作"><svg aria-hidden="true"/></IconButton></>);
 const text=screen.getByRole('button',{name:'操作'}), icon=screen.getByRole('button',{name:'图标操作'});
 expect(text).toHaveAttribute('data-size','md');expect(text).toHaveAttribute('data-shape','rounded');
 expect(text).not.toHaveClass('ui-button--icon');
 expect(icon).toHaveAttribute('data-size','sm');expect(icon).toHaveAttribute('data-shape','square');
 expect(icon).toHaveClass('ui-button--icon');
 view.rerender(<><Button size="lg" shape="pill">操作</Button><IconButton size="xs" shape="pill" aria-label="图标操作"><svg aria-hidden="true"/></IconButton></>);
 expect(text).toHaveAttribute('data-size','lg');expect(text).toHaveAttribute('data-shape','pill');
 expect(icon).toHaveAttribute('data-size','xs');expect(icon).toHaveAttribute('data-shape','pill');
});
