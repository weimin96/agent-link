import {fireEvent,render,screen} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {it,expect,vi} from 'vitest';
import {OperationDialog} from './RemoteWorkspace';

it('shows browser operation and exact scope with default deny and independent stop',async()=>{
  const decision=vi.fn(async()=>{}),stop=vi.fn();
  render(<OperationDialog operation={{id:'fixture',kind:'browser',details:{operation:'navigate',url:'https://example.test/form',scope:'隔离浏览器'}}} onDecision={decision} onStop={stop}/>);
  const u=userEvent.setup();
  expect(screen.getByRole('dialog',{name:'批准本次浏览器操作'})).toBeVisible();
  expect(screen.getByText('https://example.test/form')).toBeVisible();
  expect(screen.getByText('隔离浏览器')).toBeVisible();
  expect(screen.getByRole('button',{name:'拒绝'})).toHaveFocus();
  await u.click(screen.getByRole('button',{name:'立即停止整个协助'}));
  expect(stop).toHaveBeenCalledOnce();expect(decision).not.toHaveBeenCalled();
});
it('does not mislabel computer approval as a file write',async()=>{
  const decision=vi.fn(async()=>{});
  render(<OperationDialog operation={{id:'fixture-computer',kind:'computer',details:{operation:'inspect',window:'合成窗口',scope:'精确窗口'}}} onDecision={decision}/>);
  expect(screen.getByRole('dialog',{name:'批准本次电脑操作（高风险）'})).toBeVisible();
  expect(screen.getByText('合成窗口')).toBeVisible();
  await userEvent.setup().click(screen.getByRole('button',{name:'拒绝'}));
  expect(decision).toHaveBeenCalledWith(false);
});

it('shows the requested read-only workspace scope with default deny',()=>{
  render(<OperationDialog operation={{id:'project',kind:'workspace_read',details:{project_directory:'/example',request:{query:{operation:'search',path:'src',query:'login'},limit:8}}}} onDecision={vi.fn()}/>);
  expect(screen.getByRole('dialog',{name:'批准本次只读项目探索'})).toBeVisible();
  expect(screen.getByText('/example')).toBeVisible();
  expect(screen.getByText('login')).toBeVisible();
  expect(screen.getByRole('button',{name:'拒绝'})).toHaveFocus();
});

it('requires an explicit local choice to grant successive workspace reads',async()=>{
  const decision=vi.fn(async()=>{});
  const u=userEvent.setup();
  render(<OperationDialog operation={{id:'project',kind:'workspace_read',details:{project_directory:'/example'}}} onDecision={decision}/>);
  expect(screen.getByRole('radio',{name:'本次'})).toBeChecked();
  await u.click(screen.getByRole('radio',{name:'本查询连续翻页'}));
  expect(screen.getByText(/最多 5 分钟/)).toBeVisible();
  expect(decision).not.toHaveBeenCalled();
  await u.click(screen.getByRole('button',{name:'批准连续翻页'}));
  expect(decision).toHaveBeenCalledWith(true,'pages');
});

it('distinguishes an actual managed-browser operation from separate webpage disclosure',async()=>{
  const decision=vi.fn(async()=>{});
  const {rerender}=render(<OperationDialog operation={{id:'managed-act',kind:'browser',details:{
    phase:'operate',operation:{kind:'fill',control_id:'opaque',text:'fixture ordinary text'},control_label:'搜索',url:'https://example.test/dev',scope:'当前同源受管网页'
  }}} onDecision={decision}/>);
  expect(screen.getByRole('dialog',{name:'批准本次受管浏览器操作'})).toBeVisible();
  expect(screen.getByText(/页面自身 JS/)).toBeVisible();
  expect(screen.getByText('fixture ordinary text')).toBeVisible();
  expect(screen.getByText('搜索')).toBeVisible();
  expect(screen.getByRole('button',{name:'拒绝'})).toHaveFocus();
  rerender(<OperationDialog operation={{id:'managed-disclose',kind:'browser',details:{
    phase:'disclose',operation:{kind:'inspect'},url:'https://example.test/dev',untrusted_document_text:'<script>untrusted</script>',controls:[{role:'button',label:'搜索'}]
  }}} onDecision={decision}/>);
  expect(screen.getByRole('dialog',{name:'批准分享本次网页内容'})).toBeVisible();
  expect(screen.getByText(/只批准本次披露/)).toBeVisible();
  expect(screen.getByText('<script>untrusted</script>')).toBeVisible();
  expect(decision).not.toHaveBeenCalled();
  await userEvent.setup().click(screen.getByRole('button',{name:'仅批准本次'}));
  expect(decision).toHaveBeenCalledWith(true);
});


const localVisualFrame={frame_id:'b161505d-fb3a-43e4-9e88-58319de60001',width:100,height:50,mime_type:'image/png',data_base64:'iVBORw0KGgoAAAANSUhEUgAAAGQAAAAyCAIAAAAlV+npAAAAa0lEQVR4nO3QUQkAIBTAwBfBiEYxuhX8G8LBAoybtY8em/zgo2DBgpUHCxasPFiwYOXBggUrDxYsWHmwYMHKgwULVh4sWLDyYMGClQcLFqw8WLBg5cGCBSsPFixYebBgwcqDBQtWHixYsPIuF5hQj84KMLEAAAAASUVORK5CYII='};
function inspectPreview(){
  const img=screen.getByAltText('待本机批准的窗口截图预览');
  Object.defineProperty(img,'naturalWidth',{configurable:true,value:100});
  Object.defineProperty(img,'naturalHeight',{configurable:true,value:50});
  fireEvent.load(img);
}

it('requires capture approval first and then verification of the actual image before permitting disclosure',async()=>{
  const decision=vi.fn(async()=>{});
  const {rerender}=render(<OperationDialog operation={{id:'capture',kind:'computer',details:{phase:'capture',operation:{kind:'snapshot'}}}} onDecision={decision}/>);
  expect(screen.getByRole('dialog',{name:'批准采集选定窗口画面'})).toBeVisible();
  expect(screen.getByRole('button',{name:'仅批准本次'})).toBeEnabled();
  rerender(<OperationDialog operation={{id:'share',kind:'computer',details:{phase:'share',operation:{kind:'snapshot'},preview:localVisualFrame}}} onDecision={decision}/>);
  expect(screen.getByRole('dialog',{name:'批准分享本次窗口截图'})).toBeVisible();
  expect(screen.getByRole('button',{name:'仅批准本次'})).toBeDisabled();
  expect(document.body.textContent).not.toContain(localVisualFrame.data_base64);
  inspectPreview();
  expect(screen.getByRole('button',{name:'仅批准本次'})).toBeEnabled();
  await userEvent.setup().click(screen.getByRole('button',{name:'仅批准本次'}));
  expect(decision).toHaveBeenCalledWith(true);
});

it('shows the exact approved frame with a coordinate marker and blocks an action referencing any other frame',()=>{
  const decision=vi.fn(async()=>{});
  const action={kind:'click',frame_id:localVisualFrame.frame_id,x:20,y:10,click_count:1};
  const {rerender}=render(<OperationDialog operation={{id:'operate',kind:'computer',details:{phase:'operate',operation:action,preview:localVisualFrame}}} onDecision={decision}/>);
  expect(screen.getByRole('dialog',{name:'批准本次选定窗口视觉操作'})).toBeVisible();
  expect(screen.getByRole('button',{name:'仅批准本次'})).toBeDisabled();
  inspectPreview();
  expect(screen.getByText(/位置 20, 10/)).toBeVisible();
  expect(screen.getByRole('button',{name:'仅批准本次'})).toBeEnabled();
  rerender(<OperationDialog operation={{id:'wrong-frame',kind:'computer',details:{phase:'operate',operation:{...action,frame_id:'another-frame'},preview:localVisualFrame}}} onDecision={decision}/>);
  inspectPreview();
  expect(screen.getByRole('button',{name:'仅批准本次'})).toBeDisabled();
  expect(screen.getByRole('button',{name:'拒绝'})).toBeEnabled();
  expect(decision).not.toHaveBeenCalled();
});

it.each([['file_resume','批准本次文件夹写入'],['file_pull_resume','批准本次文件夹读取']])('presents directory approval scope truthfully for %s rather than treating the folder stream as one ordinary file',async(kind,title)=>{
  const decision=vi.fn(async()=>{});
  const details=kind==='file_resume'
    ?{entry_kind:'directory',preview:{relative_path:'src/nested',incoming_size:64,incoming_sha256:'d'.repeat(64),target_exists:false}}
    :{entry_kind:'directory',path:'src/nested',checkpoint:{total_size:64,sha256:'d'.repeat(64)}};
  render(<OperationDialog operation={{id:'directory-approval',kind,details}} onDecision={decision}/>);
  expect(screen.getByRole('dialog',{name:title})).toBeVisible();
  expect(screen.getByText('src/nested')).toBeVisible();
  expect(screen.getByText('文件夹',{exact:true})).toBeVisible();
  expect(screen.getByText('传输流大小（字节）')).toBeVisible();
  expect(screen.getByText('传输流摘要')).toBeVisible();
  expect(screen.getByRole('button',{name:'拒绝'})).toHaveFocus();
  await userEvent.setup().click(screen.getByRole('button',{name:'仅批准本次'}));
  expect(decision).toHaveBeenCalledExactlyOnceWith(true);
});
