import {PageHeader} from '../../components/layout/PageHeader';
import {WorkspaceTabs} from '@weimin96/wiui';
import {Select} from '../../components/ui';
import {useEffect,useId, useState, type ReactNode} from 'react';
import {CircleArrowDown, Fingerprint, FolderLock, Network, type LucideIcon} from 'lucide-react';
import './settings.css';

export type SettingsGroup = 'identity' | 'network' | 'sharing' | 'updates';
const entries: {id: SettingsGroup; label: string; icon: LucideIcon}[] = [
  {id:'identity',label:'本机身份',icon:Fingerprint},
  {id:'network', label:'网络连接', icon:Network},
  {id:'sharing', label:'工作目录', icon:FolderLock},
  {id:'updates', label:'软件更新', icon:CircleArrowDown},
];

/** Keep edited settings panes mounted while changing categories. */
export function SettingsGroups({panes,activeGroup,onGroupChange}: {panes: Partial<Record<SettingsGroup, ReactNode>>;activeGroup?:SettingsGroup;onGroupChange?:(group:SettingsGroup)=>void}) {
  const instance = useId();
  const [current, setCurrent] = useState<SettingsGroup>('network');
  const [visited, setVisited] = useState<Set<SettingsGroup>>(() => new Set(['network']));
  const available = entries.filter(entry => panes[entry.id] != null);
  const selected = available.find(entry => entry.id === (activeGroup??current))?.id ?? available[0]?.id;
  useEffect(()=>{if(selected)setVisited(previous=>previous.has(selected)?previous:new Set([...previous,selected]));},[selected]);
  function select(id: SettingsGroup) {
    setCurrent(id);onGroupChange?.(id);
    setVisited(previous => previous.has(id) ? previous : new Set([...previous,id]));
  }

  if (!selected) return null;
  return <div className="settings-workbench">
    <PageHeader title="应用设置"/>
    <div className="settings-layout settings-layout--horizontal">
      <header className="settings-navigation">
        <WorkspaceTabs mode="navigation" label="设置分类" className="settings-section-nav"
          tabs={available.map(({id,label,icon:Icon})=>({id,label,icon:<Icon size={17} strokeWidth={1.75} aria-hidden="true"/>,
            controls:id===selected||visited.has(id)?instance+'-'+id:undefined}))}
          activeId={selected} menuThreshold={available.length}
          onActiveChange={id=>{const entry=available.find(entry=>entry.id===id);if(entry)select(entry.id);}}/>
        <label className="settings-picker">
          <span>设置分类</span>
          <Select className="filled-field" value={selected} aria-controls={instance+'-'+selected}
            onChange={e=>select(e.target.value as SettingsGroup)}>
            {available.map(({id,label})=><option key={id} value={id}>{label}</option>)}
          </Select>
        </label>
      </header>
      <div className="settings-content">
        {available.filter(({id})=>id===selected || visited.has(id)).map(({id,label}) =>
          <section hidden={selected!==id} key={id} id={instance+'-'+id} className="settings-pane" aria-label={label+'设置'}>{panes[id]}</section>
        )}
      </div>
    </div>
  </div>;
}
