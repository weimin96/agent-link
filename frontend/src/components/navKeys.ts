import type {KeyboardEvent} from 'react';
export function navigateButtonGroup(event:KeyboardEvent<HTMLElement>){
  if(event.altKey||event.ctrlKey||event.metaKey||event.shiftKey)return;
  const offset=event.key==='ArrowRight'||event.key==='ArrowDown'?1:event.key==='ArrowLeft'||event.key==='ArrowUp'?-1:0;
  if(!offset&&event.key!=='Home'&&event.key!=='End')return;
  const buttons=[...event.currentTarget.querySelectorAll<HTMLButtonElement>('button:not([disabled])')].filter(b=>!b.hidden);
  const index=buttons.indexOf(document.activeElement as HTMLButtonElement);
  if(index<0||!buttons.length)return;
  event.preventDefault();
  const next=event.key==='Home'?0:event.key==='End'?buttons.length-1:(index+offset+buttons.length)%buttons.length;
  buttons[next]?.focus();
}
