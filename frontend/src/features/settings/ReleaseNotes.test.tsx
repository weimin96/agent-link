import {render,screen,fireEvent} from '@testing-library/react';
import {beforeEach,describe,expect,it} from 'vitest';
import {ReleaseNotes,ReleaseNotesAfterUpgrade,versionNotes,versionIncreased} from './ReleaseNotes';
import {version} from '../../../package.json';

describe('release notes',()=>{
  beforeEach(()=>localStorage.removeItem('agentlink.release-notes-seen'));
  it('reads only the exact released version and excludes unreleased/older changes',()=>{
    const content='## [Unreleased]\n- hidden\n## [0.2.3]\n### 问题修复\n- shipped\n## [0.2.2]\n- older';
    expect(versionNotes(content,'0.2.3')).toBe('### 问题修复\n- shipped');
    expect(versionNotes(content,'0.2.4')).toBeNull();
    expect(versionNotes(content+'\n## [0.2.3]\n- duplicate','0.2.3')).toBeNull();
  });
  it('renders categorized bullets as text rather than executable markup',()=>{
    render(<ReleaseNotes notes={'### 新增特性\n- 新特性\n### 问题修复\n- <script>doBad()</script>'}/>);
    expect(screen.getByRole('heading',{name:'新增特性'})).toBeVisible();
    expect(screen.getAllByRole('listitem')).toHaveLength(2);
    expect(screen.getByText('<script>doBad()</script>')).toBeVisible();
    expect(document.querySelector('script')).toBeNull();
  });
  it('opens installed notes once after a known version increase and defers until idle',()=>{
    localStorage.setItem('agentlink.release-notes-seen','0.0.1');
    const r=render(<ReleaseNotesAfterUpgrade enabled canShow={false}/>);
    expect(screen.queryByRole('dialog')).toBeNull();
    r.rerender(<ReleaseNotesAfterUpgrade enabled canShow/>);
    expect(screen.getByRole('dialog',{name:'AgentLink '+version+' 更新日志'})).toBeVisible();
    fireEvent.click(screen.getByRole('button',{name:'知道了'}));
    r.unmount();render(<ReleaseNotesAfterUpgrade enabled canShow/>);
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(versionIncreased('0.2.3','0.2.10')).toBe(true);
    expect(versionIncreased('0.2.10','0.2.3')).toBe(false);
  });
  it('does not misrepresent a fresh install as an upgrade',()=>{
    render(<ReleaseNotesAfterUpgrade enabled canShow/>);
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(localStorage.getItem('agentlink.release-notes-seen')).toBe(version);
  });
});
