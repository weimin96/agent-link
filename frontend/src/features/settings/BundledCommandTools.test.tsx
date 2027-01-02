import {act,render, screen, fireEvent, waitFor} from '@testing-library/react';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {isTauri} from '@tauri-apps/api/core';
import {resolveExternalBin} from '@tauri-apps/api/path';
import {BundledCommandTools,versionCommand} from './BundledCommandTools';
import {NotificationProvider} from '../../components/NotificationProvider';

vi.mock('@tauri-apps/api/core', () => ({isTauri:vi.fn(),invoke:vi.fn()}));
vi.mock('@tauri-apps/api/path', () => ({resolveExternalBin:vi.fn()}));
afterEach(() => { vi.resetAllMocks(); vi.unstubAllEnvs(); vi.restoreAllMocks(); });

describe('bundled MCP tools', () => {
  it.each([[true, ''], [false, '1']])('does not claim tools in source/web previews', (native, flag) => {
    vi.stubEnv('VITE_AGENTLINK_BUNDLED_TOOLS', flag);
    vi.mocked(isTauri).mockReturnValue(native);
    render(<BundledCommandTools/>);
    expect(screen.getByText('请在桌面安装包中查看本机配置。')).toBeVisible();
    expect(screen.queryByRole('button',{name:'复制配置'})).toBeNull();
    expect(resolveExternalBin).not.toHaveBeenCalled();
  });

  it.each([
    ["/Users/Al's Apps/AgentLink.app/Contents/MacOS/", '', "'/Users/Al'\\''s Apps/AgentLink.app/Contents/MacOS/agentlink' --version"],
    ["D:\\My Apps\\Al's Tools\\", '.exe', "& 'D:\\My Apps\\Al''s Tools\\agentlink.exe' --version"],
  ])('uses exact native paths in six documented agent configurations', async (base, ext, expected) => {
    vi.stubEnv('VITE_AGENTLINK_BUNDLED_TOOLS', '1');
    vi.mocked(isTauri).mockReturnValue(true);
    vi.mocked(resolveExternalBin).mockImplementation(async name => base + name + ext);
    render(<BundledCommandTools/>);
    const area=await screen.findByRole('textbox',{name:'MCP 配置'});
    const choose=(client:string)=>fireEvent.click(screen.getByRole('tab',{name:({claude:'Claude Code',cursor:'Cursor',gemini:'Gemini CLI',antigravity:'Antigravity',opencode:'OpenCode'} as Record<string,string>)[client]}));
    const text=()=> (area as HTMLTextAreaElement).value;
    const mcp=base+'agentlink-mcp'+ext;
    expect(text()).toBe('[mcp_servers.agentlink]\ncommand = '+JSON.stringify(mcp)+'\nargs = []');
    choose('claude');expect(text()).toContain('claude mcp add --scope user --transport stdio agentlink --');
    expect(text()).toContain(ext?mcp.replaceAll("'","''"):mcp.replaceAll("'","'\\''"));
    for(const client of ['cursor','gemini','antigravity']) {
      choose(client);
      expect(JSON.parse(text())).toEqual({mcpServers:{agentlink:{command:mcp,args:[]}}});
    }
    choose('opencode');
    expect(JSON.parse(text()).mcp.servers.agentlink).toEqual({type:'local',command:[mcp],protocol:'legacy'});
    expect(versionCommand(base+'agentlink'+ext)).toBe(expected);
    expect(screen.getByText('--version').parentElement).toHaveTextContent('agentlink --version');
    fireEvent.click(screen.getByText('完整路径'));expect(screen.getByText(expected)).toBeVisible();
    expect(resolveExternalBin).toHaveBeenCalledTimes(2);
    const clip=vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:clip}});
    fireEvent.click(screen.getByRole('button',{name:'复制配置'}));
    await waitFor(()=>expect(clip).toHaveBeenCalledExactlyOnceWith(text()));
    await waitFor(()=>expect(screen.getByRole('button',{name:'复制配置'})).toHaveAttribute('data-state','copied'));
    expect(screen.queryByRole('complementary',{name:'通知'})).toBeNull();
  });
});

it('retains actionable clipboard failure instead of falsely reporting copied',async()=>{
  const clip=vi.fn().mockRejectedValue(new Error('fixture-write-denied'));
  Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:clip}});
  render(<BundledCommandTools access={{native:true,bundled:true,resolve:async()=>({cli:'/synthetic/agentlink',mcp:'/synthetic/agentlink-mcp'}),check:async()=>({sessions:0,readable:0})}}/>);
  await screen.findByRole('textbox',{name:'MCP 配置'});
  fireEvent.click(screen.getByRole('button',{name:'复制配置'}));
  expect(await screen.findByText('剪贴板不可用，请手动复制')).toBeVisible();
  expect(screen.getByRole('button',{name:'复制配置'})).toHaveAttribute('data-state','error');
});

it('does not mark a different client configuration as copied when an earlier clipboard write completes',async()=>{
  let finish!:()=>void;
  const clip=vi.fn(()=>new Promise<void>(resolve=>{finish=resolve;}));
  Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:clip}});
  render(<BundledCommandTools access={{native:true,bundled:true,resolve:async()=>({cli:'/synthetic/agentlink',mcp:'/synthetic/agentlink-mcp'}),check:async()=>({sessions:0,readable:0})}}/>);
  await screen.findByRole('textbox',{name:'MCP 配置'});
  fireEvent.click(screen.getByRole('button',{name:'复制配置'}));
  fireEvent.click(screen.getByRole('tab',{name:'Cursor'}));
  await act(async()=>finish());
  expect(screen.getByRole('button',{name:'复制配置'})).toHaveAttribute('data-state','idle');
  expect(screen.queryByRole('complementary',{name:'通知'})).toBeNull();
});

it('shows a taller read-only configuration without persistent footer text',async()=>{
  render(<BundledCommandTools access={{native:true,bundled:true,resolve:async()=>({cli:'/synthetic/agentlink',mcp:'/synthetic/a long installation path/agentlink-mcp'}),check:async()=>({sessions:0,readable:0})}}/>);
  const area=await screen.findByRole('textbox',{name:'MCP 配置'});
  expect(area).toHaveAttribute('readonly');
  expect((area as HTMLTextAreaElement).rows).toBeGreaterThanOrEqual(10);
  expect(screen.queryByText('合并到现有配置')).toBeNull();
  fireEvent.click(screen.getByRole('tab',{name:'OpenCode'}));
  expect((area as HTMLTextAreaElement).rows).toBeGreaterThanOrEqual((area as HTMLTextAreaElement).value.split('\n').length);
});

it('reports each explicit service check through floating receipts without exposing counters',async()=>{
  const check=vi.fn().mockResolvedValueOnce({sessions:7,readable:2}).mockResolvedValueOnce({sessions:7,readable:2}).mockRejectedValueOnce(new Error('synthetic private failure'));
  render(<NotificationProvider><BundledCommandTools access={{native:true,bundled:true,resolve:async()=>({cli:'/synthetic/agentlink',mcp:'/synthetic/agentlink-mcp'}),check}}/></NotificationProvider>);
  await screen.findByRole('textbox',{name:'MCP 配置'});
  const trigger=screen.getByRole('button',{name:'检查服务'});
  for(const attempt of [1,2]){
    fireEvent.click(trigger);
    await screen.findByText('本地服务已响应',{exact:true});
    expect(check).toHaveBeenCalledTimes(attempt);
    expect(screen.queryByText(/会话 7 · 文件读取 2/)).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:'关闭提示：本地服务已响应'}));
    expect(screen.queryByText('本地服务已响应')).toBeNull();
  }
  fireEvent.click(trigger);
  expect(await screen.findByRole('alert')).toBeVisible();
  expect(screen.queryByText('synthetic private failure')).toBeNull();
});
