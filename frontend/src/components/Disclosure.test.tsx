import {render,screen} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it} from 'vitest';
import {useState} from 'react';
import {Disclosure,EvidenceCode} from './Disclosure';

it('keeps a pending draft and its component instance while collapsed, without exposing hidden controls',async()=>{
 function Draft(){
  const [value,setValue]=useState('');
  return <label>样例输入<input value={value} onChange={event=>setValue(event.target.value)}/></label>;
 }
 const user=userEvent.setup();
 render(<Disclosure label="高级配置"><Draft/></Disclosure>);
 const trigger=screen.getByRole('button',{name:'高级配置'});
 expect(trigger).toHaveAttribute('aria-expanded','false');
 expect(screen.queryByRole('textbox',{name:'样例输入'})).toBeNull();
 await user.click(trigger);
 const input=screen.getByRole('textbox',{name:'样例输入'});
 await user.type(input,'draft');
 await user.click(trigger);
 expect(screen.queryByRole('textbox',{name:'样例输入'})).toBeNull();
 await user.click(trigger);
 expect(screen.getByRole('textbox',{name:'样例输入'})).toBe(input);
 expect(input).toHaveValue('draft');
});

it('defers a large static evidence body and never truncates it',async()=>{
 const user=userEvent.setup();
 const value={payload:'x'.repeat(140000)+'tail'};
 render(<Disclosure keepMounted={false} label="完整凭证"><EvidenceCode value={value}/></Disclosure>);
 expect(screen.queryByText(/tail/)).toBeNull();
 await user.click(screen.getByRole('button',{name:'完整凭证'}));
 const output=screen.getByText(/tail/);
 expect(output.tagName).toBe('PRE');
 expect(output.textContent).toBe(JSON.stringify(value,null,2));
});
