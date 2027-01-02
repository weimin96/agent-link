import {render,screen,fireEvent,waitFor} from '@testing-library/react';
import {describe,expect,it,vi} from 'vitest';
import {AiAccess,type SkillAccess,type SkillReceipt} from './AiAccess';
import type {ToolAccess} from './BundledCommandTools';
import {NotificationProvider} from '../../components/NotificationProvider';
const tools:ToolAccess={native:false,bundled:false,resolve:vi.fn(),check:vi.fn()};
describe('owner skill link',()=>{
  it('uses separate Skill, CLI and MCP panels, status is read-only, and exact native receipts drive install and delete',async()=>{
    let finish!:(value:SkillReceipt)=>void;
    const manage=vi.fn<SkillAccess['manage']>().mockResolvedValueOnce({status:'unlinked',managed:false})
      .mockReturnValueOnce(new Promise(resolve=>{finish=resolve;}))
      .mockResolvedValueOnce({status:'unlinked',managed:false});
    render(<NotificationProvider><AiAccess skillAccess={{available:true,manage}} toolAccess={tools}/></NotificationProvider>);
    expect(await screen.findByText('未安装')).toBeVisible();
    expect(manage).toHaveBeenCalledExactlyOnceWith('status');
    const install=screen.getByRole('button',{name:'安装 Skill'}),remove=screen.getByRole('button',{name:/^删除$/});
    expect(remove).toBeDisabled();
    expect(install).toHaveAttribute('data-variant','primary');
    expect(install).toHaveAttribute('data-size','md');
    expect(remove).toHaveAttribute('data-variant','danger');
    expect(remove).toHaveAttribute('data-size','md');
    expect(screen.getAllByRole('heading',{level:2}).map(x=>x.textContent)).toEqual(['Skill','内置 CLI 工具','MCP 接入']);
    fireEvent.click(install);
    expect(install).toBeDisabled();expect(remove).toBeDisabled();expect(screen.queryByText('已链接')).toBeNull();
    finish({status:'linked',managed:true});
    expect(await screen.findByText('已链接')).toBeVisible();
    expect(remove).toBeEnabled();
    fireEvent.click(remove);
    expect(await screen.findByText('未安装')).toBeVisible();
    expect(manage.mock.calls).toEqual([['status'],['link'],['unlink']]);
  });
  it('does not offer deletion or install over foreign content, and lets the owner remove a proven old managed link',async()=>{
    const managed=vi.fn<SkillAccess['manage']>().mockResolvedValue({status:'conflict',managed:false});
    const {rerender}=render(<AiAccess skillAccess={{available:true,manage:managed}} toolAccess={tools}/>);
    expect(await screen.findByText('已存在其他内容，未修改')).toBeVisible();
    expect(screen.getByRole('button',{name:'安装 Skill'})).toBeDisabled();
    expect(screen.getByRole('button',{name:/^删除$/})).toBeDisabled();
    const previous=vi.fn<SkillAccess['manage']>().mockResolvedValue({status:'relink_required',managed:true});
    rerender(<AiAccess skillAccess={{available:true,manage:previous}} toolAccess={tools}/>);
    expect(await screen.findByText('安装位置已改变，请删除后安装')).toBeVisible();
    expect(screen.getByRole('button',{name:'安装 Skill'})).toBeDisabled();
    expect(screen.getByRole('button',{name:/^删除$/})).toBeEnabled();
    expect(previous).toHaveBeenCalledExactlyOnceWith('status');
  });
  it('distinguishes unsafe directory permissions from conflicting skill content',async()=>{
    const manage=vi.fn<SkillAccess['manage']>().mockResolvedValue({status:'directory_unsafe',managed:false});
    render(<AiAccess skillAccess={{available:true,manage}} toolAccess={tools}/>);
    expect(await screen.findByText('Skill 目录权限不安全')).toBeVisible();
    expect(screen.getByRole('button',{name:'安装 Skill'})).toBeDisabled();
    expect(screen.getByRole('button',{name:/^删除$/})).toBeDisabled();
  });
  it('only offers explicit adoption, not removal, of an identical unmanaged link',async()=>{
    const manage=vi.fn<SkillAccess['manage']>().mockResolvedValue({status:'linked',managed:false});
    render(<AiAccess skillAccess={{available:true,manage}} toolAccess={tools}/>);
    expect(await screen.findByText('已链接')).toBeVisible();
    expect(screen.getByText('~/.agent/skills/agentlink/SKILL.md')).toBeVisible();
    expect(screen.getByRole('button',{name:'安装 Skill'})).toBeEnabled();
    expect(screen.getByRole('button',{name:/^删除$/})).toBeDisabled();
    expect(manage).toHaveBeenCalledExactlyOnceWith('status');
  });
  it('does not silently copy when the platform cannot make a directory link',async()=>{
    const manage=vi.fn<SkillAccess['manage']>().mockResolvedValueOnce({status:'unlinked',managed:false}).mockResolvedValueOnce({status:'link_unsupported',managed:false});
    render(<AiAccess skillAccess={{available:true,manage}} toolAccess={tools}/>);
    await waitFor(()=>expect(screen.getByRole('button',{name:'安装 Skill'})).toBeEnabled());
    fireEvent.click(screen.getByRole('button',{name:'安装 Skill'}));
    expect(await screen.findByText('系统不允许创建目录链接')).toBeVisible();
    expect(screen.getByRole('button',{name:/^删除$/})).toBeDisabled();
    expect(manage.mock.calls).toEqual([['status'],['link']]);
  });
});
