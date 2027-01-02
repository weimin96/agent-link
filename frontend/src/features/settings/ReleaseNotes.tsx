import {Dialog} from '@weimin96/wiui';
import {useEffect,useRef,useState} from 'react';
import {Button} from '../../components/ui';
import changelog from 'virtual:agentlink-changelog';
import {version as installedVersion} from '../../../package.json';

const SEEN='agentlink.release-notes-seen';
const versionPattern=/^\d+\.\d+\.\d+$/;
export function versionNotes(text:string,version:string):string|null{
  const headings=Array.from(text.matchAll(/^## \[([^\]\r\n]+)\][ \t]*$/gm));
  const matches=headings.filter(h=>h[1]===version);
  if(matches.length!==1)return null;
  const heading=matches[0]!;
  const end=headings[headings.indexOf(heading)+1]?.index??text.length;
  return text.slice(heading.index!+heading[0].length,end).trim()||null;
}
export function installedNotes(version:string){return version===installedVersion?versionNotes(changelog,version):null;}
export function versionIncreased(before:string|null,after:string){
  if(!before||!versionPattern.test(before)||!versionPattern.test(after))return false;
  const a=before.split('.').map(Number),b=after.split('.').map(Number);
  for(let i=0;i<3;i++){if(a[i]!==b[i])return b[i]!>a[i]!;}
  return false;
}

// Render only text and the constrained changelog structure. Neither update
// metadata nor an embedded changelog can inject HTML or executable links.
export function ReleaseNotes({notes}:{notes:string}){
  const groups:{title:string|null;items:string[];plain:string[]}[]=[];
  let group:{title:string|null;items:string[];plain:string[]}|null=null;
  for(const raw of notes.split(/\r?\n/)){
    const line=raw.trim();if(!line)continue;
    if(/^\[完整变更\]\(https:\/\/github\.com\/weimin96\/agent-link\/compare\/v[\d.]+\.\.\.v[\d.]+\)$/.test(line)||line==='macOS、Windows 桌面安装及 Linux 命令行版。原始发行制品由 GitHub Releases 提供。')continue;
    if(line.startsWith('### ')){group={title:line.slice(4),items:[],plain:[]};groups.push(group);continue;}
    if(!group){group={title:null,items:[],plain:[]};groups.push(group);}
    if(line.startsWith('- '))group.items.push(line.slice(2));else group.plain.push(line);
  }
  return <div className="space-y-3 text-sm [overflow-wrap:anywhere]">{groups.map((g,index)=><section key={index} className="space-y-1.5">
    {g.title&&<h3 className="font-semibold">{g.title}</h3>}
    {g.items.length>0&&<ul className="list-disc space-y-1 pl-5 text-[var(--text-secondary)]">{g.items.map((item,i)=><li key={i}>{item}</li>)}</ul>}
    {g.plain.map((line,i)=><p key={i} className="text-[var(--text-secondary)]">{line}</p>)}
  </section>)}</div>;
}
export function ReleaseNotesDialog({version,notes,onDismiss}:{version:string;notes:string;onDismiss:()=>void}){
  return <Dialog.Root open onOpenChange={open=>{if(!open)onDismiss();}}>
    <Dialog.Content className="max-w-lg" animateSize={false}>
      <Dialog.Header><Dialog.Title>AgentLink {version} 更新日志</Dialog.Title></Dialog.Header>
      <div className="max-h-[50vh] overflow-y-auto py-2"><ReleaseNotes notes={notes}/></div>
      <Dialog.Footer><Button variant="primary" onClick={onDismiss}>知道了</Button></Dialog.Footer>
    </Dialog.Content>
  </Dialog.Root>;
}

export function ReleaseNotesAfterUpgrade({enabled,canShow,version=installedVersion}:{enabled:boolean;canShow:boolean;version?:string}){
  const checked=useRef(false),[open,setOpen]=useState(false);
  const notes=installedNotes(version);
  useEffect(()=>{
    if(!enabled||!canShow||checked.current)return;
    checked.current=true;
    try{
      const last=localStorage.getItem(SEEN);
      localStorage.setItem(SEEN,version);
      if(notes&&versionIncreased(last,version))setOpen(true);
    }catch{/* settings still expose the embedded notes if persistence is unavailable */}
  },[enabled,canShow,version,notes]);
  return open&&notes&&canShow?<ReleaseNotesDialog version={version} notes={notes} onDismiss={()=>setOpen(false)}/>:null;
}
