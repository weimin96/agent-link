import {CodeBlock, Collapsible} from '@weimin96/wiui';
import type {ComponentProps, ReactNode} from 'react';
import './disclosure.css';

type Props=Omit<ComponentProps<typeof Collapsible.Root>,'children'> & {
  label:ReactNode;
  children:ReactNode;
  /** Closing a disclosure must not reset forms, requests or observed receipts. */
  keepMounted?:boolean;
  /** Keep the compact chevron beside a short label without narrowing content. */
  inline?:boolean;
};

/** Shared presentation for the workbench's independent expandable evidence panels. */
export function Disclosure({label, children, keepMounted=true, inline=false, className, ...root}:Props){
  return <Collapsible.Root {...root} density="compact" className={['agentlink-disclosure',className].filter(Boolean).join(' ')}>
    <Collapsible.Trigger indicator className="agentlink-disclosure-trigger" style={{width:inline?'fit-content':'100%',maxWidth:'100%',textAlign:'start',justifyContent:inline?'flex-start':'space-between'}}>{label}</Collapsible.Trigger>
    <Collapsible.Content keepMounted={keepMounted} className="agentlink-disclosure-content">{children}</Collapsible.Content>
  </Collapsible.Root>;
}

/** Show the complete already-redacted JSON. Very large receipts stay a single
 * text node instead of creating thousands of line elements. Never truncate. */
export function EvidenceCode({value}:{value:unknown}){
  const code=JSON.stringify(value,null,2)??'';
  return <div className="agentlink-evidence-code">
    {code.length>131072||code.split('\n',2049).length>2048
      ?<pre className="whitespace-pre-wrap break-all">{code}</pre>
      :<CodeBlock code={code} language="json" showLineNumbers={false}/>}
  </div>;
}
