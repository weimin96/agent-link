import {act,fireEvent,render,screen} from '@testing-library/react';
import {useState} from 'react';
import {afterEach,describe,expect,it,vi} from 'vitest';
import {createLazyPage} from './LazyModule';

afterEach(()=>{vi.restoreAllMocks();});

type SampleProps={label:string};
function Sample({label}:SampleProps){
  const [count,setCount]=useState(0);
  return <div><p>{label}</p><button type="button" onClick={()=>setCount(value=>value+1)}>count {count}</button></div>;
}

describe('createLazyPage',()=>{
  it('keeps fallback local, preserves child state across parent renders, and retries real loader failures',async()=>{
    let rejectLoad:(error:Error)=>void=()=>{};
    let fail=true;
    const loader=vi.fn(():Promise<{default:typeof Sample}>=>fail
      ? new Promise<{default:typeof Sample}>((_,reject)=>{rejectLoad=reject;})
      : Promise.resolve({default:Sample}));

    const LazySample=createLazyPage(loader);
    const view=render(<div data-testid="shell"><LazySample label="工作区"/><span>其他区域</span></div>);

    expect(screen.getByRole('status')).toHaveTextContent('加载中…');
    expect(screen.getByTestId('shell')).toHaveTextContent('其他区域');
    await act(async()=>{rejectLoad(Error('network chunk failed'));await new Promise(resolve=>setTimeout(resolve,30));});
    expect(await screen.findByRole('alert')).toHaveTextContent('模块加载失败');
    expect(loader).toHaveBeenCalledTimes(1);
    expect(screen.getByRole('button',{name:'刷新页面'})).toBeEnabled();
    expect(screen.getByTestId('shell')).toHaveTextContent('其他区域');

    fail=false;
    fireEvent.click(screen.getByRole('button',{name:'重试'}));
    expect(await screen.findByText('工作区')).toBeVisible();
    fireEvent.click(screen.getByRole('button',{name:'count 0'}));
    expect(screen.getByRole('button',{name:'count 1'})).toBeInTheDocument();
    expect(loader).toHaveBeenCalledTimes(2);

    view.rerender(<div data-testid="shell"><LazySample label="工作区更新"/><span>其他区域</span></div>);
    expect(await screen.findByText('工作区更新')).toBeVisible();
    expect(screen.getByRole('button',{name:'count 1'})).toBeInTheDocument();
    expect(loader).toHaveBeenCalledTimes(2);
  });
});
