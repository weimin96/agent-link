import {File,FileArchive,FileAudio,FileCode2,FileImage,FileJson,FileSpreadsheet,FileTerminal,FileText,FileType,FileVideo,Folder,Presentation} from 'lucide-react';

const formats={
  image:['png','jpg','jpeg','gif','webp','svg','bmp','ico','heic','tiff','tif','avif'],
  pdf:['pdf'],
  document:['doc','docx','odt','rtf','pages'],
  spreadsheet:['xls','xlsx','xlsm','csv','tsv','ods','numbers'],
  slides:['ppt','pptx','odp','key'],
  json:['json','jsonl','ndjson'],
  code:['js','jsx','ts','tsx','vue','svelte','py','rs','go','java','kt','cs','c','cpp','h','hpp','rb','php','swift','css','scss','html','htm','sql','xml','yaml','yml','toml'],
  text:['txt','md','markdown','log','ini','conf'],
  archive:['zip','rar','7z','tar','gz','tgz','bz2','xz','zst','tbz','dmg','iso'],
  video:['mp4','mov','mkv','avi','webm','m4v','wmv','mpeg'],
  audio:['mp3','wav','aac','flac','ogg','m4a','wma','opus'],
  executable:['exe','msi','bat','cmd','ps1','sh','bash','zsh','bin','appimage','apk'],
} as const;
type FileKind=keyof typeof formats|'folder'|'other';
const kindsByExtension=new Map<string,FileKind>(Object.entries(formats).flatMap(([kind,extensions])=>extensions.map(extension=>[extension,kind as FileKind] as const)));
const icons={folder:Folder,image:FileImage,pdf:FileText,document:FileType,spreadsheet:FileSpreadsheet,slides:Presentation,json:FileJson,code:FileCode2,text:FileText,archive:FileArchive,video:FileVideo,audio:FileAudio,executable:FileTerminal,other:File} as const;
export function transferFileKind(name:string,isDirectory:boolean):FileKind{
  if(isDirectory)return 'folder';
  const dot=name.lastIndexOf('.');
  return dot>0?kindsByExtension.get(name.slice(dot+1).toLowerCase())??'other':'other';
}
/** Filename metadata only; this decorative icon neither reads a file nor conveys permission. */
export function TransferFileIcon({name,isDirectory=false}:{name:string;isDirectory?:boolean}){
  const kind=transferFileKind(name,isDirectory),Icon=icons[kind];
  return <Icon size={16} strokeWidth={1.75} className="db-file-type" data-file-kind={kind} aria-hidden="true"/>;
}
