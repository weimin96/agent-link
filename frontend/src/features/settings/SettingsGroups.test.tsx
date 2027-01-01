import {render,screen} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {expect,it} from 'vitest';
import {SettingsGroups} from './SettingsGroups';

it('keeps drafts when switching and never offers a category with unavailable content',async()=>{
  const user=userEvent.setup();
  const {rerender}=render(<SettingsGroups panes={{network:<input aria-label="连接地址"/>,sharing:<p>本机资源</p>}}/>);
  await user.type(screen.getByRole('textbox',{name:'连接地址'}),'https://example.test');
  await user.click(screen.getByRole('button',{name:'工作目录'}));
  expect(screen.getByText('本机资源')).toBeVisible();
  expect(screen.queryByRole('textbox')).not.toBeInTheDocument();
  expect(screen.queryByRole('button',{name:'离线诊断'})).not.toBeInTheDocument();
  rerender(<SettingsGroups panes={{network:<input aria-label="连接地址"/>}}/>);
  expect(screen.getByRole('textbox',{name:'连接地址'})).toHaveValue('https://example.test');
});

it('switches the same retained pane using the compact picker and the keyboard',async()=>{
  const user=userEvent.setup();
  render(<SettingsGroups panes={{network:<input aria-label="草稿地址"/>,sharing:<p>共享选项</p>}}/>);
  await user.type(screen.getByLabelText('草稿地址'),'保留中的草稿');
  await user.selectOptions(screen.getByRole('combobox',{name:'设置分类'}),'sharing');
  expect(screen.getByText('共享选项')).toBeVisible();
  const sharing=screen.getByRole('button',{name:'工作目录'});
  sharing.focus();
  await user.keyboard('{Home}{Enter}');
  expect(screen.getByLabelText('草稿地址')).toHaveValue('保留中的草稿');
  expect(screen.getByRole('button',{name:'网络连接'})).toHaveAttribute('aria-current','page');
});

it('allows the toolbar to select identity without losing a previously edited settings pane',async()=>{
  const user=userEvent.setup();const panes={identity:<p>本机详情</p>,network:<input aria-label="保留网络草稿"/>,updates:<p>软件更新内容</p>};
  const {rerender}=render(<SettingsGroups panes={panes} activeGroup="network"/>);
  await user.type(screen.getByLabelText('保留网络草稿'),'保留');
  rerender(<SettingsGroups panes={panes} activeGroup="identity"/>);expect(screen.getByText('本机详情')).toBeVisible();
  rerender(<SettingsGroups panes={panes} activeGroup="network"/>);expect(screen.getByLabelText('保留网络草稿')).toHaveValue('保留');
});
