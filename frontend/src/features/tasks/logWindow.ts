import type {TaskLogPage} from '../../lib/types';

const MAX_WINDOW_BYTES=64*1024;
const encoder=new TextEncoder();

/** Append consecutive verified byte windows only. Trim whole UTF-8
 * characters, and preserve the actual start/next offsets. */
export function appendLogWindow(previous:TaskLogPage,next:TaskLogPage):TaskLogPage {
  if(previous.next_offset!==next.offset)return next;
  const bytes=encoder.encode(previous.data);
  const more=encoder.encode(next.data);
  if(previous.next_offset-previous.offset!==bytes.length||next.next_offset-next.offset!==more.length)return next;
  const trimmed=Math.max(0,bytes.length+more.length-MAX_WINDOW_BYTES);
  const truncated=previous.truncated||next.truncated;
  if(!trimmed)return {...next,offset:previous.offset,data:previous.data+next.data,truncated};
  const decoder=new TextDecoder("utf-8",{ignoreBOM:true});
  // The two independently checked byte intervals already contain the exact
  // contiguous bytes. Decode only the retained intersected segment instead
  // of allocating and encoding a second copy of the entire joined window.
  const trimmingPrevious=trimmed<bytes.length;
  const segment=trimmingPrevious?bytes:more;
  let boundary=trimmingPrevious?trimmed:trimmed-bytes.length;
  while(boundary<segment.length&&(segment[boundary]!&0xc0)===0x80)boundary++;
  const start=trimmingPrevious?boundary:bytes.length+boundary;
  const data=decoder.decode(segment.subarray(boundary))+(trimmingPrevious?next.data:'');
  return {...next,offset:previous.offset+start,data,truncated};
}
