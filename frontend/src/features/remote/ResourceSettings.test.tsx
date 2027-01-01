import {act,fireEvent,render,screen,waitFor} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {describe,expect,it,vi} from 'vitest';
import {ResourceSettings} from './RemoteWorkspace';

describe('shared folder settings',()=>{
  it('shows one path; saves changed paths only and keeps canonical/native receipts',async()=>{
    const initial={project_root:String.raw`D:\project`,allow_file_write:true,allow_full_terminal:true,actions_file:null,task_db:null};
    const raw=String.raw`\\?\D:\new-project`;
    const save=vi.fn(async()=>{});
    const pick=vi.fn(async()=>raw);
    const user=userEvent.setup();
    const {rerender}=render(<ResourceSettings resources={initial} disabled={false} onSave={save} pickLocalPath={pick}/>);
    expect(screen.getByRole('heading',{name:'工作目录'})).toBeVisible();
    expect(screen.getByRole('group',{name:'本机路径'})).toBeVisible();
    expect(screen.getByLabelText('工作目录')).toHaveValue(String.raw`D:\project`);
    expect(screen.getByLabelText('工作目录').closest('.field-group')?.querySelector('label')).toHaveClass('sr-only');
    expect(screen.queryByRole('button',{name:'保存'})).toBeNull();
    expect(screen.queryByRole('checkbox')).not.toBeInTheDocument();
    expect(screen.queryByText(/JSON/)).not.toBeInTheDocument();
    await user.click(screen.getByRole('button',{name:'选择文件夹'}));
    expect(pick).toHaveBeenCalledWith('directory');
    expect(screen.getByLabelText('工作目录')).toHaveValue(String.raw`D:\new-project`);
    await waitFor(()=>expect(save).toHaveBeenCalledExactlyOnceWith({project_root:raw}));
    expect(await screen.findByText('等待配置确认')).toBeVisible();
    expect(screen.queryByText('工作目录已保存。')).toBeNull();
    rerender(<ResourceSettings resources={{...initial,project_root:raw}} disabled={false} onSave={save} pickLocalPath={pick}/>);
    expect(screen.getByLabelText('工作目录')).toHaveValue(String.raw`D:\new-project`);
    expect(screen.queryByText('工作目录已保存。')).toBeNull();
    expect(screen.queryByText('等待配置确认')).toBeNull();
    expect(screen.queryByRole('button',{name:'保存'})).toBeNull();
  });
});

it('validates typed directory and commits only on completion',async()=>{
  const resources={project_root:'/old',allow_file_write:true,actions_file:null,task_db:null};
  const save=vi.fn(async()=>'/new');
  const {rerender}=render(<ResourceSettings resources={resources} disabled={false} onSave={save}/>);
  const input=screen.getByLabelText('工作目录');
  fireEvent.change(input,{target:{value:'relative'}});
  fireEvent.keyDown(input,{key:'Enter'});
  expect(save).not.toHaveBeenCalled();
  expect(screen.getByText('请输入本机文件夹的绝对路径。')).toBeVisible();
  fireEvent.change(input,{target:{value:'/new'}});
  expect(save).not.toHaveBeenCalled();
  await act(async()=>fireEvent.blur(input));
  expect(save).toHaveBeenCalledExactlyOnceWith({project_root:'/new'});
  expect(screen.getByText('等待配置确认')).toBeVisible();
  rerender(<ResourceSettings resources={{...resources,project_root:'/new'}} disabled={false} onSave={save}/>);
  expect(screen.queryByText('工作目录已保存。')).toBeNull();
    expect(screen.queryByText('等待配置确认')).toBeNull();
});
it('does not write a blank placeholder and handles a failed active edit without false success',async()=>{
  const save=vi.fn(async()=>{throw Error('PermissionDenied');});
  const resources={project_root:null,allow_file_write:true,actions_file:null,task_db:null};
  render(<ResourceSettings resources={resources} disabled={false} onSave={save}/>);
  const input=screen.getByLabelText('工作目录');
  fireEvent.keyDown(input,{key:'Enter'});
  expect(save).not.toHaveBeenCalled();
  fireEvent.change(input,{target:{value:'/new'}});
  await act(async()=>fireEvent.keyDown(input,{key:'Enter'}));
  expect(save).toHaveBeenCalledOnce();
  expect(screen.getByRole('alert')).toHaveTextContent('此操作未获授权');
  expect(screen.queryByText('工作目录已保存。')).toBeNull();
  expect(input).toHaveValue('/new');
});
