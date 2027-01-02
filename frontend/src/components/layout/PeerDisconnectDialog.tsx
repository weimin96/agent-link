import {useLayoutEffect,useRef} from 'react';
import {AlertDialog} from '@weimin96/wiui';
import {Button} from '../ui';
import type {SessionEndReason} from '../../lib/types';

export type PeerDisconnectInfo={sessionId:string;peer:string;reason:SessionEndReason};
const messages:Record<SessionEndReason,{title:string;description:string}>={
  remote_revoked:{title:'对方已断开连接',description:'被协助方已结束本次协助。如需继续，请重新连接并获得对方授权。'},
  connection_lost:{title:'连接已中断',description:'暂时无法与对方通信，本机已结束连接。请核实对方状态后重新连接。'},
  expired:{title:'协助授权已到期',description:'本次协助已结束。如需继续，请重新连接并获得授权。'},
};
export function PeerDisconnectDialog({info,onDismiss}:{info:PeerDisconnectInfo;onDismiss:()=>void}){
  const message=messages[info.reason];
  const returnFocusRef=useRef<HTMLElement|null>(null);
  useLayoutEffect(()=>{returnFocusRef.current=document.getElementById('main-content');},[]);
  return <AlertDialog.Root open onOpenChange={open=>{if(!open)onDismiss();}}>
    <AlertDialog.Content initialFocus="[data-disconnect-ok]" returnFocusRef={returnFocusRef} animateSize={false}>
      <AlertDialog.Header><AlertDialog.Title>{message.title}</AlertDialog.Title></AlertDialog.Header>
      <AlertDialog.Description><bdi>{info.peer}</bdi> · {message.description}</AlertDialog.Description>
      <AlertDialog.Footer><Button data-disconnect-ok variant="primary" onClick={onDismiss}>知道了</Button></AlertDialog.Footer>
    </AlertDialog.Content>
  </AlertDialog.Root>;
}
