import type {ButtonHTMLAttributes,InputHTMLAttributes,SelectHTMLAttributes,TextareaHTMLAttributes,ReactNode} from 'react';
import {forwardRef} from 'react';
import {LoaderCircle} from 'lucide-react';

interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?:'primary'|'secondary'|'danger'|'ghost'|'outline';
  size?:'sm'|'md'|'lg'|'icon';
  loading?:boolean;
}
export const Button=forwardRef<HTMLButtonElement,ButtonProps>(function Button(
  {variant='secondary',size='md',loading=false,disabled=false,className='',children,type='button',...props},ref,
){
  return <button {...props} ref={ref} type={type} disabled={disabled||loading} aria-busy={loading||undefined}
    className={`ui-button ui-button--${variant} ui-button--${size} ${className}`}>
    {loading?<span className="ui-button-content ui-button-content--waiting">{children}</span>:children}
    {loading&&<LoaderCircle size={16} aria-hidden="true" className="ui-button-spinner animate-spin"/>}
  </button>;
});
export const IconButton=forwardRef<HTMLButtonElement,ButtonProps&{'aria-label':string}>(function IconButton(props,ref){
  return <Button {...props} ref={ref} size="icon" variant={props.variant??'ghost'}/>;
});
export const Input=forwardRef<HTMLInputElement,InputHTMLAttributes<HTMLInputElement>>(function Input({className='',...props},ref){
  return <input {...props} ref={ref} className={`ui-field ${className}`}/>;
});
export const Select=forwardRef<HTMLSelectElement,SelectHTMLAttributes<HTMLSelectElement>>(function Select({className='',...props},ref){
  return <select {...props} ref={ref} className={`ui-field ${className}`}/>;
});
export const Textarea=forwardRef<HTMLTextAreaElement,TextareaHTMLAttributes<HTMLTextAreaElement>>(function Textarea({className='',...props},ref){
  return <textarea {...props} ref={ref} className={`ui-field ${className}`}/>;
});
export function Field({label,htmlFor,description,error,children,hideLabel=false}:{label:string;htmlFor:string;description?:string;error?:string;children:ReactNode;hideLabel?:boolean}){
  return <div className="field-group"><label htmlFor={htmlFor} className={hideLabel?'sr-only':undefined}>{label}</label>{children}
    {description&&<p id={htmlFor+'-description'}>{description}</p>}{error&&<p role="alert" id={htmlFor+'-error'} className="field-error">{error}</p>}
  </div>;
}
export function InlineAlert({tone='neutral',children}:{tone?:'warning'|'danger'|'success'|'neutral';children:ReactNode}){
  return <div role={tone==='danger'?'alert':'status'} className={`ui-alert ui-alert--${tone}`}>{children}</div>;
}
interface StatusBadgeProps {tone:'success'|'warning'|'danger'|'neutral';icon:ReactNode;label:string;}
export function StatusBadge({tone,icon,label}:StatusBadgeProps){
  return <span className={`ui-badge ui-badge--${tone}`}><span key={tone+label} aria-hidden="true" className="inline-flex ui-badge-icon">{icon}</span><span>{label}</span></span>;
}
