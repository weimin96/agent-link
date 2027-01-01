// Compute exact line transformations, retaining newline identity (including CRLF).
// Bound quadratic work; oversized unmatched regions are presented verbatim as
// replacement blocks, never as a fictitious minimal diff.
export type DiffKind='context'|'remove'|'add';
export interface DiffLine {kind:DiffKind;text:string;oldLine:number|null;newLine:number|null;}
export interface LineDiff {lines:DiffLine[];added:number;removed:number;coarse:boolean;}
export function splitLines(text:string|null):string[]{
  return text?.match(/[^\n]*\n|[^\n]+$/g)??[];
}
const CELL_BUDGET=1_000_000;
export function lineDiff(before:string|null,after:string|null):LineDiff {
  const a=splitLines(before),b=splitLines(after);
  let prefix=0,suffix=0;
  while(prefix<a.length&&prefix<b.length&&a[prefix]===b[prefix])prefix++;
  while(suffix<a.length-prefix&&suffix<b.length-prefix&&a[a.length-1-suffix]===b[b.length-1-suffix])suffix++;
  const oldMid=a.slice(prefix,a.length-suffix),newMid=b.slice(prefix,b.length-suffix);
  const lines:DiffLine[]=[];let oldLine=0,newLine=0,added=0,removed=0;
  const emit=(kind:DiffKind,text:string)=>{
    if(kind==='add'){added++;lines.push({kind,text,oldLine:null,newLine:++newLine});}
    else if(kind==='remove'){removed++;lines.push({kind,text,oldLine:++oldLine,newLine:null});}
    else lines.push({kind,text,oldLine:++oldLine,newLine:++newLine});
  };
  a.slice(0,prefix).forEach(t=>emit('context',t));
  const n=oldMid.length,m=newMid.length,coarse=n>0&&m>0&&(n+1)*(m+1)>CELL_BUDGET;
  if(coarse||!n||!m){oldMid.forEach(t=>emit('remove',t));newMid.forEach(t=>emit('add',t));}
  else {
    const width=m+1,dp=new Uint32Array((n+1)*width);
    for(let i=n-1;i>=0;i--)for(let j=m-1;j>=0;j--){
      dp[i*width+j]=oldMid[i]===newMid[j]?1+dp[(i+1)*width+j+1]!:Math.max(dp[(i+1)*width+j]!,dp[i*width+j+1]!);
    }
    let i=0,j=0;
    while(i<n||j<m){
      if(i<n&&j<m&&oldMid[i]===newMid[j]){emit('context',oldMid[i]!);i++;j++;}
      else if(i<n&&(j===m||dp[(i+1)*width+j]!>=dp[i*width+j+1]!))emit('remove',oldMid[i++]!);
      else emit('add',newMid[j++]!);
    }
  }
  a.slice(a.length-suffix).forEach(t=>emit('context',t));
  return {lines,added,removed,coarse};
}

/** Group adjacent deletions/additions for visual comparison, without changing
 * the original line numbers or the exact unified edit sequence. */
export interface SplitDiffRow {old:DiffLine|null;next:DiffLine|null;sourceIndex:number;}
export function splitDiffRows(lines:DiffLine[]):SplitDiffRow[]{
  const result:SplitDiffRow[]=[];
  let index=0;
  while(index<lines.length){
    const line=lines[index]!;
    if(line.kind==='context'){result.push({old:line,next:line,sourceIndex:index});index++;continue;}
    const start=index,removed:DiffLine[]=[],added:DiffLine[]=[];
    while(index<lines.length&&lines[index]!.kind!=='context'){
      const change=lines[index++]!;
      (change.kind==='remove'?removed:added).push(change);
    }
    for(let i=0;i<Math.max(removed.length,added.length);i++)result.push({old:removed[i]??null,next:added[i]??null,sourceIndex:start});
  }
  return result;
}
