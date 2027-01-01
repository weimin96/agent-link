import {OperationNotice} from './OperationNotice';

export function ConnectionNotice({error,source='app-connection',snapshot=false}:{error:string;source?:string;snapshot?:boolean}){
  return <OperationNotice source={source} error={error||null} context="connection" snapshot={snapshot}/>;
}
