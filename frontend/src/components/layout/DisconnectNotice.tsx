import {useEffect,useRef} from 'react';

/** A confirmed normal stop is already visible in the session and navigation
 * state. Settle its local presentation once, without another toast or an
 * assumption about the peer acknowledgement. Unconfirmed stops render through
 * the independent persistent stop fence, never through this component. */
export function DisconnectNotice({onDismiss}:{onDismiss:()=>void;remoteAcknowledged?:boolean}){
  const latest=useRef(onDismiss);latest.current=onDismiss;
  const settled=useRef(false);
  useEffect(()=>{
    if(settled.current)return;
    settled.current=true;
    latest.current();
  },[]);
  return null;
}
