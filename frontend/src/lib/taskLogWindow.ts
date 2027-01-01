/** A selected task's bounded native cache is represented by UTF-8 byte
 * intervals. Existing chunks are immutable and reused; only appended data
 * and (when necessary) the one intersected head chunk are encoded. */
const CHUNK_BYTES=4096;
const encoder=new TextEncoder();
const decoder=new TextDecoder('utf-8',{fatal:true,ignoreBOM:true});

export interface CachedLogDelta {
  start_offset:number;next_offset:number;from_offset:number;reset:boolean;chunks:string[];
}
interface LogChunk { start:number;end:number;text:string; }
export interface LogWindow {
  key:string;start:number;end:number;chunks:readonly LogChunk[];logs:string[];error?:string;
}

const validOffset=(value:number)=>Number.isSafeInteger(value)&&value>=0;
const invalid=()=>new Error('日志缓存游标不一致');

function append(chunks:LogChunk[],chunk:LogChunk){
  const last=chunks.at(-1);
  if(last&&last.end===chunk.start&&chunk.end-last.start<=CHUNK_BYTES){
    // Bound the metadata and string-concatenation cost even for tiny writes.
    chunks[chunks.length-1]={start:last.start,end:chunk.end,text:last.text+chunk.text};
  }else chunks.push(chunk);
}

export function applyCachedLogDelta(key:string,known:LogWindow|null,page:CachedLogDelta):LogWindow{
  const start=page.start_offset,end=page.next_offset,from=page.from_offset;
  if(![start,end,from].every(validOffset)||start>end||from<start||from>end||
    typeof page.reset!=='boolean'||!Array.isArray(page.chunks))throw invalid();
  const chunks:LogChunk[]=[];
  if(page.reset){
    if(from!==start)throw invalid();
  }else{
    if(!known||known.key!==key||known.error||from!==known.end||start<known.start||start>known.end)throw invalid();
    for(const chunk of known.chunks){
      if(chunk.end<=start)continue;
      if(chunk.start>=start){chunks.push(chunk);continue;}
      // Only the retained part of the intersecting head can be an arbitrary
      // byte boundary. Reject continuation-byte offsets, never replacement.
      const bytes=encoder.encode(chunk.text);
      if(bytes.length!==chunk.end-chunk.start)throw invalid();
      const text=decoder.decode(bytes.subarray(start-chunk.start));
      if(text)chunks.push({start,end:chunk.end,text});
    }
    if(start<from&&(!chunks.length||chunks[0]!.start!==start||chunks.at(-1)!.end!==from))throw invalid();
  }
  let cursor=from;
  for(const text of page.chunks){
    if(typeof text!=='string')throw invalid();
    const bytes=encoder.encode(text);
    if(bytes.length>end-cursor)throw invalid();
    if(!bytes.length)continue;
    if(bytes.length<=CHUNK_BYTES){
      append(chunks,{start:cursor,end:cursor+bytes.length,text});
    }else{
      // Split only newly received UTF-8; never split a multibyte scalar.
      for(let offset=0;offset<bytes.length;){
        let next=Math.min(offset+CHUNK_BYTES,bytes.length);
        while(next<bytes.length&&(bytes[next]!&0xc0)===0x80)next--;
        const part=decoder.decode(bytes.subarray(offset,next));
        append(chunks,{start:cursor+offset,end:cursor+next,text:part});
        offset=next;
      }
    }
    cursor+=bytes.length;
  }
  if(cursor!==end)throw invalid();
  return {key,start,end,chunks,logs:chunks.map(chunk=>chunk.text)};
}
export function failedLogWindow(key:string,error:unknown):LogWindow {
  return {key,start:0,end:0,chunks:[],logs:[],error:String(error)};
}
