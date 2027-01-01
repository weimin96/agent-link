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
  const full=previous.data+next.data;
  const joined=encoder.encode(full);
  let start=Math.max(0,joined.length-MAX_WINDOW_BYTES);
  while(start<joined.length&&(joined[start]!&0xc0)===0x80)start++;
  return {...next,offset:previous.offset+start,data:new TextDecoder("utf-8",{ignoreBOM:true}).decode(joined.subarray(start)),truncated:previous.truncated||next.truncated};
}
