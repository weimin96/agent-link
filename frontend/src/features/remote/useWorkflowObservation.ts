import {isWindowVisible,subscribeWindowActivity} from '../../lib/windowActivity';
import {ReadLifecycle} from '../shared/readLifecycle';
import {matchingStep} from './workflowEvidence';
import {useEffect,useRef,useState} from 'react';
import type {WorkflowJournal,WorkflowPlan} from '../../lib/types';
import type {RemoteWorkspaceBridge} from '../../lib/bridge';

export interface RunBinding { plan:WorkflowPlan; sessionId:string; journal:string }
type Issue = 'waiting'|'missing_identity'|'foreign'|'invalid'|'delayed'|'temporary'|'stale';
export interface Observation {binding:RunBinding|null; snapshot:WorkflowJournal|null; lastRead:number|null; issue:Issue|null; detail?:string}
const initial:Observation={binding:null,snapshot:null,lastRead:null,issue:'waiting'};

export function useWorkflowObservation(binding:RunBinding|null, running:boolean, inspect:RemoteWorkspaceBridge['remoteInspectWorkflow']) {
 const [view,setView]=useState(initial);
 const [refresh,setRefresh]=useState(0);
 const reads=useRef(new ReadLifecycle()).current;
 // The adapter may be recreated by a parent polling a desktop snapshot. This is
 // not a change of session or plan and must not restart a pending inspection.
 const inspectRef=useRef(inspect);
 useEffect(()=>{inspectRef.current=inspect},[inspect]);
 useEffect(()=>{
  if(!binding)return;
  let live=true, failures=0, reading=false, observed=false, wakePending=false;
  let slow:ReturnType<typeof setTimeout>|undefined,timer:ReturnType<typeof setTimeout>|undefined;
  const update=(fn:(previous:Observation)=>Observation)=>{
   if(live)setView(prev=>fn(prev.binding===binding?prev:{...initial,binding}));
  };
  const read=async()=>{
   const loader=inspectRef.current;if(!live||!loader||reading||!isWindowVisible())return;
   reading=true;
   await reads.read('journal',async()=>{
    if(!live)throw Error('retired workflow inspection');
    slow=setTimeout(()=>update(prev=>({...prev,issue:'delayed'})),3500);
    try{return await loader(binding.journal);}finally{clearTimeout(slow);}
   },journal=>{
    const issue:Issue|null=!journal?.plan_id||!journal.session_id?'missing_identity':
      journal.plan_id!==binding.plan.plan_id||journal.session_id!==binding.sessionId?'foreign':
      !['incomplete','verified'].includes(journal.verification_state)||!Array.isArray(journal.events)||
      journal.expected_steps!==binding.plan.steps.length||!Number.isInteger(journal.confirmed_steps)||
      journal.confirmed_steps<0||journal.confirmed_steps>binding.plan.steps.length||journal.steps!==undefined&&(!Array.isArray(journal.steps)||journal.steps.length!==binding.plan.steps.length||binding.plan.steps.some(s=>!matchingStep(journal.steps,s)))?'invalid':null;
    // Never retain previous evidence as proof of the current contents of a replaced path.
    failures=0;
    update(()=>({binding,snapshot:issue?null:journal,lastRead:Date.now(),issue}));
   },error=>{
    failures++;
    update(prev=>({...prev,issue:failures>=3||!running?'stale':'temporary',detail:String(error)}));
   });
   reading=false;observed=true;
   if(live&&isWindowVisible()){
    if(wakePending){wakePending=false;void read();}
    else if(running)timer=setTimeout(()=>{timer=undefined;void read();},1000);
   }
  };
  const stop=subscribeWindowActivity(activity=>{
   if(activity==='visible')return;
   clearTimeout(timer);timer=undefined;
   if(activity==='hidden'){wakePending=false;return;}
   if(!running&&observed)return;
   if(reading)wakePending=true;else void read();
  });
  void read();
  return ()=>{live=false;reads.retire('journal');clearTimeout(timer);clearTimeout(slow);stop();};
 },[binding,running,refresh,reads]);
 return {view:view.binding===binding?view:{...initial,binding},retry:()=>setRefresh(v=>v+1)};
}
