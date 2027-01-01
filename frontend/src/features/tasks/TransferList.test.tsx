import {fireEvent,render,screen,waitFor} from '@testing-library/react';
import {describe,it,expect,vi} from 'vitest';
import {TransferList} from './TransferList';
import {TRANSFER_STATUS_LABELS,type TransferItem} from '../../lib/types';

describe('verified transfer progress',()=>{
  const item:TransferItem={id:'id',sessionId:'s',direction:'push',targetPath:'a.txt',transferredBytes:100,totalBytes:100,status:'verifying',error:null};
  it('distinguishes sent-only bytes from durable acknowledged progress',()=>{
    const pending={...item,status:'streaming' as const,transferredBytes:40,sentBytes:80};
    const {rerender}=render(<TransferList transfers={[pending]}/>);
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow','40');
    expect(screen.getByText(/本机已提交发送 80 B.*等待目标持久确认/)).toBeInTheDocument();
    rerender(<TransferList transfers={[{...pending,status:'unknown'}]}/>);
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow','40');
    expect(screen.getByText(/未获目标持久确认/)).toBeInTheDocument();
  });
  it('never displays 100 percent before verified commit',()=>{
    const {rerender}=render(<TransferList transfers={[item]}/>);
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow','99');
    expect(screen.getByRole('img',{name:'完整性校验'})).toBeInTheDocument();
    expect(screen.getByRole('img',{name:'完整性校验'}).closest('.transfer-state')!.querySelector('[data-wii-spinner-standalone]')).not.toBeNull();
    rerender(<TransferList transfers={[{...item,status:'completed'}]}/>);
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow','100');
    expect(screen.getByRole('img',{name:'已核验并提交'})).toBeInTheDocument();
    expect(screen.getByRole('img',{name:'已核验并提交'}).closest('.transfer-state')!.querySelector('[data-wii-spinner-standalone]')).toBeNull();
    rerender(<TransferList transfers={[{...item,status:'unknown',error:'NetworkFailure'}]}/>);
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow','99');
    expect(screen.getByText(/不能确认是否已提交/)).toBeInTheDocument();
  });
});

it('shows the correct durable side for a suspended download, with no invented throughput or completion',()=>{
  render(<TransferList transfers={[{id:'r',sessionId:'s',direction:'pull',targetPath:'out/file.zip',status:'suspended',transferredBytes:512,totalBytes:1024,error:null}]}/>);
  expect(screen.getByText(/本机已保留下载断点/)).toBeVisible();
  expect(screen.queryByText(/目标端已持久确认部分内容/)).not.toBeInTheDocument();
  expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow','50');
});

it('explains recognized breakpoints without offering manual IDs or unsafe unknown replay',()=>{
  const row:TransferItem={id:'id',sessionId:'s',direction:'pull',targetPath:'a',totalBytes:100,transferredBytes:50,status:'suspended',transferRequestId:'receipt',error:null};
  const {rerender}=render(<TransferList transfers={[row]}/>);
  expect(screen.getByText(/重新选择同一文件和目录可核对继续/)).toBeVisible();
  expect(screen.queryByRole('button',{name:'核对断点并申请恢复'})).toBeNull();
  rerender(<TransferList transfers={[{...row,status:'unknown'}]}/>);
  expect(screen.getByText(/勿盲目重试覆盖/)).toBeVisible();
  expect(screen.queryByText(/重新选择同一文件/)).toBeNull();
});

it('does not animate indeterminate progress on a terminal failure without a known total',()=>{
  render(<TransferList transfers={[{id:'r',sessionId:'s',direction:'pull',targetPath:'f',transferredBytes:0,totalBytes:null,status:'failed',error:'NotFound'}]}/>);
  expect(screen.getByRole('img',{name:'失败（未确认提交）'})).toBeVisible();
  expect(screen.queryByRole('progressbar')).not.toBeInTheDocument();
});


it('shows the actually observed LAN path and mixed fallback without changing verification',()=>{
  const row:TransferItem={id:'r',sessionId:'s',direction:'pull',targetPath:'out.zip',status:'streaming',transferredBytes:512,totalBytes:1024,error:null,dataPath:'lan_direct'};
  const {rerender}=render(<TransferList transfers={[row]}/>);
  expect(screen.getByText('局域网直连')).toBeVisible();
  rerender(<TransferList transfers={[{...row,dataPath:'p2p_direct'}]}/>);
  expect(screen.getByText('P2P 直连')).toBeVisible();
  rerender(<TransferList transfers={[{...row,dataPath:'public_tcp_direct'}]}/>);
  expect(screen.getByText('公网 TCP 直连')).toBeVisible();
  rerender(<TransferList transfers={[{...row,dataPath:'routed_private_tcp_direct'}]}/>);
  expect(screen.getByText('跨网段直连')).toBeVisible();
  rerender(<TransferList transfers={[{...row,dataPath:'mixed'}]}/>);
  expect(screen.getByText('直连 / 中继')).toBeVisible();
  expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow','50');
});

it('explains that all durable bytes are not a successful final commit',()=>{
  render(<TransferList transfers={[{id:'r',sessionId:'s',direction:'push',targetPath:'f',status:'verifying',transferredBytes:1024,totalBytes:1024,error:null}]}/>);
  expect(screen.getByText('目标端已持久确认全部数据，仍待校验及最终提交确认。')).toBeVisible();
  expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow','99');
});

it('renders at most 25 newest-first rows and bounds paging as history shrinks',async()=>{
  const {default:userEvent}=await import('@testing-library/user-event');
  const rows:TransferItem[]=Array.from({length:10000},(_,i)=>({id:String(i),sessionId:'s',direction:'pull',targetPath:'f'+i,transferredBytes:1,totalBytes:1,status:'completed',error:null}));
  const {rerender}=render(<TransferList transfers={rows}/>);
  expect(screen.getAllByRole('listitem')).toHaveLength(25);
  expect(screen.getByRole('button',{name:'上一页'})).toBeDisabled();
  expect(screen.getByText('第 1 / 400 页 · 已完成 10000 / 10000')).toBeVisible();
  expect(screen.getByText('f9999',{exact:true,selector:'strong.transfer-path'})).toBeVisible();
  await userEvent.click(screen.getByRole('button',{name:'下一页'}));
  expect(screen.getByText('f9974',{exact:true,selector:'strong.transfer-path'})).toBeVisible();
  expect(screen.queryByText('f9999',{exact:true,selector:'strong.transfer-path'})).not.toBeInTheDocument();
  rerender(<TransferList transfers={rows.slice(0,2)}/>);
  expect(screen.getAllByRole('listitem')).toHaveLength(2);
  expect(screen.queryByRole('navigation')).not.toBeInTheDocument();
});

it('shows a clean title without a redundant empty total',()=>{
  render(<TransferList transfers={[]} title="传输记录"/>);
  expect(screen.getByRole('heading',{name:'传输记录'})).toBeVisible();
  expect(screen.queryByText('0')).not.toBeInTheDocument();
});

it('only exposes confirmed owner task actions; pause waits for durable receipt',async()=>{
 const row:TransferItem={id:'row',transferRequestId:'receipt',sessionId:'s',direction:'push',targetPath:'report',status:'streaming',ownerControlled:true,transferredBytes:10,totalBytes:100,error:null};
 const control=vi.fn().mockResolvedValue({requested:true});
 const {rerender}=render(<TransferList transfers={[row]} control={control}/>);
 fireEvent.click(screen.getByRole('button',{name:'暂停 report'}));
 await waitFor(()=>expect(control).toHaveBeenCalledWith('pause','row'));
 expect(screen.getByRole('img',{name:'传输中'})).toBeVisible();
 expect(screen.getByRole('button',{name:'取消传输 report'})).toBeDisabled();
 rerender(<TransferList transfers={[{...row,status:'paused',canContinue:true}]} control={control}/>);
 expect(screen.getByRole('img',{name:'已暂停'})).toBeVisible();
 expect(screen.getByRole('button',{name:'继续 report'})).toBeEnabled();
 rerender(<TransferList transfers={[{...row,status:'paused',canContinue:false}]} control={control}/>);
 expect(screen.queryByRole('button',{name:'继续 report'})).toBeNull();
 expect(screen.getByRole('button',{name:'取消传输 report'})).toBeEnabled();
 rerender(<TransferList transfers={[{...row,status:'unknown'}]} control={control}/>);
 expect(screen.queryByRole('button',{name:/重试|删除记录|取消传输|继续/})).toBeNull();
 rerender(<TransferList transfers={[{...row,ownerControlled:false}]} control={control}/>);
 expect(screen.queryByRole('button',{name:'暂停 report'})).toBeNull();
});
it('confirms destructive actions, deletes only terminal receipt rows, and retains failures',async()=>{
 const row:TransferItem={id:'row',transferRequestId:'older-protocol-id',sessionId:'s',direction:'pull',targetPath:'a',status:'completed',ownerControlled:true,transferredBytes:100,totalBytes:100,error:null};
 const control=vi.fn().mockRejectedValueOnce(new Error('not available')).mockResolvedValue({deleted_record:true});
 const {rerender}=render(<TransferList transfers={[row]} control={control}/>);
 fireEvent.click(screen.getByRole('button',{name:'删除记录 a'}));
 expect(screen.getByRole('alertdialog')).toBeVisible();
 expect(screen.getByText(/不会删除文件/)).toBeVisible();
 fireEvent.click(screen.getByRole('button',{name:'返回'}));
 expect(control).not.toHaveBeenCalled();
 fireEvent.click(screen.getByRole('button',{name:'删除记录 a'}));
 fireEvent.click(screen.getByRole('button',{name:'确认删除'}));
 expect(await screen.findByRole('alert')).toHaveTextContent('文件操作未确认');
 expect(screen.getByRole('img',{name:'已核验并提交'})).toBeVisible();
 fireEvent.click(screen.getByRole('button',{name:'删除记录 a'}));
 fireEvent.click(screen.getByRole('button',{name:'确认删除'}));
 await waitFor(()=>expect(control).toHaveBeenLastCalledWith('delete','row'));
 // Do not remove the displayed row on an accepted request alone.
 expect(screen.getByRole('img',{name:'已核验并提交'})).toBeVisible();
 rerender(<TransferList transfers={[]} control={control}/>);
 expect(screen.queryByRole('img',{name:'已核验并提交'})).toBeNull();
});

it('uses one accessible and keyboard-focusable WiUI tooltip trigger per real status, not visible status text',async()=>{
 const base:TransferItem={id:'row',sessionId:'s',direction:'push',targetPath:'report',status:'streaming',transferredBytes:10,totalBytes:100,error:null};
 const rows=Object.keys(TRANSFER_STATUS_LABELS).map((status,i)=>({...base,id:'row'+i,targetPath:'report'+i,status:status as TransferItem['status']}));
 render(<TransferList transfers={rows}/>);
 for(const label of Object.values(TRANSFER_STATUS_LABELS)){
   const indicator=screen.getByRole('img',{name:label});
   expect(indicator).toHaveAttribute('tabindex','0');
   expect(indicator).not.toHaveAttribute('title');
   expect(screen.queryByText(label,{exact:true})).not.toBeInTheDocument();
 }
 const trigger=screen.getByRole('img',{name:TRANSFER_STATUS_LABELS.unknown});
 fireEvent.focus(trigger);
 expect(await screen.findByRole('tooltip')).toHaveTextContent(TRANSFER_STATUS_LABELS.unknown);
 expect(screen.getByText(/勿盲目重试覆盖/)).toBeVisible();
 fireEvent.keyDown(trigger,{key:'Escape'});
 await waitFor(()=>expect(screen.queryByRole('tooltip')).not.toBeInTheDocument());
});

it('labels a folder task and never displays completion merely because every archive byte is acknowledged',()=>{
 const row:TransferItem={id:'folder',entryKind:'directory',sessionId:'s',direction:'push',targetPath:'src',status:'verifying',totalBytes:42,transferredBytes:42,error:null,ownerControlled:true};
 const {rerender}=render(<TransferList transfers={[row]}/>);
 expect(screen.getByText('（文件夹 · 推送到远端）')).toBeVisible();
 expect(screen.getByText('目标端已确认传输流 42 / 42 B')).toBeVisible();
 expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow','99');
 expect(screen.getByText(/仍待文件夹完整校验及最终提交确认/)).toBeVisible();
 rerender(<TransferList transfers={[{...row,status:'completed'}]}/>);
 expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow','100');
 rerender(<TransferList transfers={[{...row,status:'unknown'}]}/>);
 expect(screen.getByText(/请核实目标目录，勿盲目重试覆盖/)).toBeVisible();
});

it('shows a failed folder retry only on an affirmative durable owner retry route',()=>{
 const row:TransferItem={id:'folder',entryKind:'directory',sessionId:'s',direction:'push',targetPath:'src',status:'failed',totalBytes:42,transferredBytes:0,error:'RequestConflict: directory destination already exists',ownerControlled:true};
 const control=vi.fn();
 const {rerender}=render(<TransferList transfers={[row]} control={control}/>);
 expect(screen.queryByRole('button',{name:'重试 src'})).toBeNull();
 expect(screen.getByText(/目标已有同名文件或文件夹.*不会覆盖已有内容/)).toBeVisible();
 expect(screen.getByRole('button',{name:'删除记录 src'})).toBeEnabled();
 rerender(<TransferList transfers={[{...row,canRetry:true}]} control={control}/>);
 expect(screen.getByRole('button',{name:'重试 src'})).toBeEnabled();
 rerender(<TransferList transfers={[{...row,canRetry:true}]} control={control} canRestart={()=>false}/>);
 expect(screen.queryByRole('button',{name:'重试 src'})).toBeNull();
});


it('preserves exact directory receipt text in a keyboard-accessible shared disclosure',()=>{
 const row:TransferItem={id:'folder',entryKind:'directory',transferRequestId:'directory-receipt',sessionId:'s',direction:'push',targetPath:'source/nested',status:'completed',totalBytes:42,transferredBytes:42,error:null,ownerControlled:true};
 render(<TransferList transfers={[row]}/>);
 const toggle=screen.getByRole('button',{name:'传输详情'});
 expect(toggle).toHaveAttribute('aria-expanded','false');
 expect(screen.getByText('完整目录路径')).not.toBeVisible();
 fireEvent.click(toggle);
 expect(screen.getByText('完整目录路径')).toBeVisible();
 expect(screen.getByText('source/nested',{exact:true,selector:'dd'})).toBeVisible();
 expect(screen.getByText('directory-receipt')).toBeVisible();
 fireEvent.click(toggle);
 expect(screen.getByText('directory-receipt')).not.toBeVisible();
 expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow','100');
});
