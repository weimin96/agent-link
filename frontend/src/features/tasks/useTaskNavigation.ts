import {useCallback,useState} from 'react';

export type TaskViewMode='list'|'detail';
type Navigation={id:string|null;mode:TaskViewMode};
const initial:Navigation={id:null,mode:'list'};

// Owned by the session/workspace, not by the conditionally mounted split pane.
// Returning to the list keeps the exact task highlighted without reopening it.
export function useTaskNavigation(){
  const [state,setState]=useState<Navigation>(initial);
  const select=useCallback((id:string|null)=>setState(id?{id,mode:'detail'}:initial),[]);
  const back=useCallback(()=>setState(prev=>prev.mode==='list'?prev:{...prev,mode:'list'}),[]);
  const retain=useCallback((exists:(id:string)=>boolean)=>{
    setState(prev=>prev.id&&prev.mode==='detail'&&!exists(prev.id)?{...prev,mode:'list'}:prev);
  },[]);
  return {...state,select,back,retain};
}
