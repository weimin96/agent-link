import {describeDesktopError} from '../lib/desktopFeedback';
import {Notification,type NoticeTone} from './NotificationProvider';
type Context=Parameters<typeof describeDesktopError>[1];

type Props={source:string;snapshot?:boolean;context?:Context} & (
  {error:unknown;message?:never;tone?:never}|
  {error?:never;message:string|null|undefined;tone?:NoticeTone}
);
/** Use error for desktop/remote failures; message only for product-owned copy. */
export function OperationNotice({source,snapshot,context,error,message,tone='status'}:Props){
  const content=error?describeDesktopError(error,context):message?{title:message,tone}:null;
  return <Notification source={source} content={content} snapshot={snapshot}/>;
}
