import {afterEach, expect, it, vi} from 'vitest';
import * as fc from 'fast-check';
import {invoke} from '@tauri-apps/api/core';
import {propertyCheck} from '../test-utils/propertyCheck';
import {classifyReceiving} from '../features/desktop/receivingStatus';
import {createTauriBridge} from './bridge';

vi.mock('@tauri-apps/api/core',()=>({invoke:vi.fn()}));
vi.mock('@tauri-apps/api/event',()=>({listen:vi.fn(async()=>()=>{})}));
afterEach(()=>{vi.resetAllMocks();Reflect.deleteProperty(window,'__TAURI_INTERNALS__');});

const timeline=fc.array(fc.record({
  advertised:fc.boolean(),
  confirmed:fc.nat(10_000),
  changes:fc.array(fc.oneof(fc.constant('empty' as const),fc.constant('failure' as const),fc.nat(10_000)),{maxLength:6}),
}),{minLength:2,maxLength:5});

it('property: native cursor reads serialize, failures preserve the cursor, and a new epoch cannot retain authority',async()=>{
  Object.defineProperty(window,'__TAURI_INTERNALS__',{value:{},configurable:true});
  const mocked=vi.mocked(invoke);
  const now=Date.parse('2030-01-01T00:00:00Z');
  await fc.assert(fc.asyncProperty(timeline,async(epochs)=>{
    const bridge=createTauriBridge();
    const replies=epochs.flatMap(({advertised,confirmed,changes},i)=>{
      const epoch=`epoch-${i}`;
      const transfer=(bytes:number)=>({id:'same-id',session_id:epoch,direction:'push',target_path:'fixture',
        state:'streaming',transferred_bytes:bytes,total_bytes:1_000_000,error:null});
      // On restart, unconfirmed invite fields are deliberately absent and
      // must not be inherited from the preceding core instance.
      const base={device_id:'same-device',local_fingerprint:'fp',network_policy:'auto',relay_status:'connected',
        active_session:null,pending_approval:null,pending_fingerprint:null,tasks:[],audit_events:[],
        ...(advertised?{host_invite_editable:true,host_short_available:true,host_invite_expires_at:new Date(now+60_000).toISOString()}:{}),
        transfers:[transfer(confirmed)]};
      const events: {epoch:string;revision:number;changes:Record<string,unknown>;advertised:boolean;confirmed:number;failed:boolean}[] =
        [{epoch,revision:1,changes:base,advertised,confirmed,failed:false}];
      for(const change of changes){
        const last=events.at(-1)!;
        events.push(change==='failure'?{...last,failed:true}:
          change==='empty'?{...last,changes:{},failed:false}:
            {...last,revision:last.revision+1,confirmed:change,changes:{transfers:[transfer(change)]},failed:false});
      }
      return events;
    });
    type Cursor = {epoch:string;since:number}|{epoch:null;since:null};
    const expectedCalls: Cursor[]=[];
    let cursor: Cursor={epoch:null,since:null};
    for (const reply of replies) {
      expectedCalls.push(cursor);
      if (!reply.failed) cursor={epoch:reply.epoch,since:reply.revision};
    }
    const actualCalls: unknown[]=[];
    let active=0, peak=0, called=0;
    mocked.mockImplementation(async(command,args)=>{
      actualCalls.push({command,args});
      peak=Math.max(peak,++active);
      const reply=replies[called++]!;
      await Promise.resolve(); // deliberate overlap opportunity, no timer/socket
      --active;
      if(reply.failed) throw new Error('fixture IPC failure');
      return reply;
    });
    // All are requested together. A serialized bridge must not reuse a cursor
    // preceding an already observed delta or publish an obsolete epoch's view.
    const outcomes=await Promise.allSettled(replies.map(()=>bridge.getAppState()));
    expect(called).toBe(replies.length);
    expect(peak).toBe(1);
    expect(actualCalls).toEqual(expectedCalls.map(args=>({command:'get_app_state_delta',args})));
    for(const [i,result] of outcomes.entries()){
      const expected=replies[i]!;
      if(expected.failed){expect(result.status).toBe('rejected');continue;}
      if(result.status==='rejected')throw result.reason;
      expect(result.value.transfers.map(({sessionId,transferredBytes})=>({sessionId,transferredBytes})))
        .toEqual([{sessionId:expected.epoch,transferredBytes:expected.confirmed}]);
      expect(classifyReceiving(result.value,{nowMs:now}).state==='connectable').toBe(expected.advertised);
    }
  }),propertyCheck(100));
});
