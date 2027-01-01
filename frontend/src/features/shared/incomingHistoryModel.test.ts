import {expect,it} from 'vitest';
import type {IncomingOperation} from '../../lib/types';
import {groupIncomingRows,incomingRows} from './incomingHistoryModel';

const now=new Date(2026,11,31,0,1,0);
const start=new Date(2026,11,25,0,0,0);
function row(id:string,at:Date,patch:Partial<IncomingOperation>={}):IncomingOperation{
  return {event_id:id,host_connection_id:'local-grant-fixture',request_id:id,session_id:'session',peer_device_id:'peer',peer_name:'联想工作站',action:'file_receive',outcome:'confirmed',at:at.toISOString(),...patch};
}
it('uses the inclusive last seven local calendar days and excludes future timestamps',()=>{
  const records=[row('first',start),row('before',new Date(start.getTime()-1)),row('now',now),row('future',new Date(now.getTime()+1)),row('invalid',now,{at:'not a timestamp'})];
  const current=incomingRows(records,now);
  expect(current.map(r=>r.event_id)).toEqual(['now','first']);
  expect(groupIncomingRows(current).map(g=>g.day)).toEqual(['2026-12-31','2026-12-25']);
  const previous=incomingRows(records,new Date(now.getTime()-2*60000));
  expect(previous.map(r=>r.event_id)).toEqual(['first','before']);
});
it('filters only names and correlates by remote identity, exact session and request',()=>{
  const older=new Date(now.getTime()-1000);
  const records=[
    row('initial',older,{request_id:'same',outcome:'unconfirmed'}),
    row('latest',now,{request_id:'same'}),
    row('other-grant',now,{request_id:'same',host_connection_id:'fresh-local-grant'}),
    row('other-session',now,{request_id:'same',session_id:'two'}),
    row('other-peer',now,{request_id:'same',peer_device_id:'another'}),
    row('different',now,{peer_name:'Mac 测试'}),
    row('unbound',now,{session_id:''}),
    row('unknown',now,{action:'invalid' as IncomingOperation['action']}),
  ];
  const result=incomingRows(records,now,'联想');
  expect(result.map(r=>r.event_id).sort()).toEqual(['latest','other-grant','other-peer','other-session']);
  expect(incomingRows(records,now,'file_receive')).toEqual([]);
  expect(incomingRows(records,now,'MAC')).toHaveLength(1);
});
