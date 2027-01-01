import {render,screen,waitFor} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {afterEach,describe,expect,it,vi} from 'vitest';
import {RemoteWorkspace} from './RemoteWorkspace';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';
import type {ActiveSession} from '../../lib/types';

afterEach(()=>{vi.restoreAllMocks();});

const session:ActiveSession={sessionId:'s-lazy',peerDeviceId:'peer',peerAlias:'目标',role:'controller',state:'active',capabilities:['file_read','file_write','full_terminal'],expiresAt:new Date(Date.now()+600_000).toISOString()};

function localFixture(){
  return {
    defaultFolder:vi.fn(async()=>({id:'local-1',path:'/tmp/local'})),
    choose:vi.fn(async()=>({id:'local-1',path:'/tmp/local'})),
    list:vi.fn(async()=>({entries:[{name:'keep-me.txt',is_dir:false,size_bytes:4,modified_ms:null}],partial:false})),
    resolve:vi.fn(async(_id:string,path:string)=>path),
    close:vi.fn(async()=>{}),
  };
}

describe('RemoteWorkspace lazy section lifecycle',()=>{
  it('does not mount unvisited lazy sections on overview and keeps visited sections mounted on switch',async()=>{
    const local=localFixture();
    const bridge={localBrowser:local,remoteListFiles:vi.fn(async()=>({entries:[],partial:false,has_more:false,next_cursor:null}))} as unknown as RemoteWorkspaceBridge;
    const props={bridge,session,onTask:vi.fn(),transfers:[],remoteAvailable:true};
    const view=render(<RemoteWorkspace {...props} section="overview" />);

    await new Promise(resolve=>setTimeout(resolve,40));
    // Not mounted on overview: no local directory grant acquired and no browser/terminal UI in DOM.
    expect(local.defaultFolder).not.toHaveBeenCalled();
    expect(local.close).not.toHaveBeenCalled();
    expect(screen.queryByLabelText('目标网页地址')).toBeNull();

    view.rerender(<RemoteWorkspace {...props} section="transfers" />);
    await waitFor(()=>expect(local.defaultFolder).toHaveBeenCalledTimes(1));
    await screen.findByText('keep-me.txt');

    // Switching away must not close the local directory grant or unmount the pane.
    view.rerender(<RemoteWorkspace {...props} section="overview" />);
    await new Promise(resolve=>setTimeout(resolve,30));
    expect(local.close).not.toHaveBeenCalled();
    expect(local.defaultFolder).toHaveBeenCalledTimes(1);

    view.rerender(<RemoteWorkspace {...props} section="transfers" />);
    expect(await screen.findByText('keep-me.txt')).toBeVisible();
    expect(local.defaultFolder).toHaveBeenCalledTimes(1);
    expect(local.close).not.toHaveBeenCalled();
  });

  it('fires intent preloading only for pointed-at capability-allowed sections',async()=>{
    const {WorkspaceToolsMenu}=await import('./WorkspaceTabs');
    const onIntent=vi.fn();
    const onSelect=vi.fn();
    render(<WorkspaceToolsMenu capabilities={['full_terminal']} section="overview" onSelect={onSelect} onIntent={onIntent}/>);
    const user=userEvent.setup();
    await user.click(screen.getByRole('button',{name:'命令行工具'}));
    const terminalItem=await screen.findByRole('menuitemradio',{name:'终端'});
    await user.hover(terminalItem);
    expect(onIntent).toHaveBeenLastCalledWith('terminal');
    expect(onSelect).not.toHaveBeenCalled();
  });
});
