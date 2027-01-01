import type {ButtonHTMLAttributes,InputHTMLAttributes,SelectHTMLAttributes,TextareaHTMLAttributes,ReactNode} from 'react';
import {forwardRef} from 'react';
import {AppTooltip} from './AppTooltip';
import {Button as WiiButton,IconButton as WiiIconButton,Input as WiiInput,NativeSelect,Textarea as WiiTextarea,Badge,Alert,type ButtonProps as WiiButtonProps,type BadgeProps} from '@weimin96/wiui';

// AgentLink's existing call sites keep their native event/ref contract. WiUI
// provides the control behavior, loading, interaction states, and focus styles.
interface ButtonProps extends Omit<ButtonHTMLAttributes<HTMLButtonElement>,'title'> {
  tooltip?:ReactNode;
  variant?:'primary'|'secondary'|'danger'|'ghost'|'outline';
  size?:'sm'|'md'|'lg'|'icon';
  loading?:boolean;
  feedback?:WiiButtonProps['feedback'];
}
export const Button=forwardRef<HTMLButtonElement,ButtonProps>(function Button(
  {variant='secondary',size='md',loading=false,disabled=false,className='',children,type='button',tooltip,...props},ref,
){
  return <AppTooltip content={tooltip} disabled={disabled||loading}><WiiButton {...props} ref={ref} type={type} variant={variant} size={size==='icon'?'sm':size} shape={size==='icon'?'square':'rounded'} loading={loading} spinnerDelay={0} disabled={disabled||loading}
    className={`ui-button ui-button--${variant} ui-button--${size} ${className}`}>{children}</WiiButton></AppTooltip>;
});
export const IconButton=forwardRef<HTMLButtonElement,ButtonProps&{'aria-label':string}>(function IconButton({variant='ghost',size='sm',loading,disabled,className='',tooltip,...props},ref){
  return <AppTooltip content={tooltip} disabled={disabled||loading}><WiiIconButton {...props} shape="square" ref={ref} variant={variant} size={size==='icon'?'sm':size} loading={loading} disabled={disabled||loading} spinnerDelay={0} className={`ui-button ui-button--${variant} ui-button--icon ${className}`}/></AppTooltip>;
});
export const Input=forwardRef<HTMLInputElement,Omit<InputHTMLAttributes<HTMLInputElement>,'size'|'prefix'|'title'>&{suffix?:ReactNode;tooltip?:ReactNode}>(function Input({className='',tooltip,...props},ref){
  return <AppTooltip content={tooltip} disabled={props.disabled}><WiiInput {...props} shape="rounded" ref={ref} invalid={props["aria-invalid"]===true||props["aria-invalid"]==="true"} className={`ui-field ${className}`}/></AppTooltip>;
});
export const Select=forwardRef<HTMLSelectElement,SelectHTMLAttributes<HTMLSelectElement>>(function Select({className='',...props},ref){
  return <NativeSelect {...props} ref={ref} className={`ui-field ${className}`}/>;
});
export const Textarea=forwardRef<HTMLTextAreaElement,TextareaHTMLAttributes<HTMLTextAreaElement>>(function Textarea({className='',...props},ref){
  return <WiiTextarea {...props} ref={ref} className={`ui-field ${className}`}/>;
});
export function Field({label,htmlFor,description,error,children,hideLabel=false}:{label:string;htmlFor:string;description?:string;error?:string;children:ReactNode;hideLabel?:boolean}){
  return <div className="field-group"><label htmlFor={htmlFor} className={hideLabel?'sr-only':undefined}>{label}</label>{children}
    {description&&<p id={htmlFor+'-description'}>{description}</p>}{error&&<p role="alert" id={htmlFor+'-error'} className="field-error">{error}</p>}
  </div>;
}
export function InlineAlert({tone='neutral',children}:{tone?:'warning'|'danger'|'success'|'neutral';children:ReactNode}){
  return <Alert variant={tone==='neutral'?'info':tone} icon={false} className="ui-alert" role={tone==='danger'?'alert':'status'}>{children}</Alert>;
}
interface StatusBadgeProps {tone:'success'|'warning'|'danger'|'neutral';icon:ReactNode;label:string;pulse?:boolean;pulsePattern?:BadgeProps['pulsePattern'];}
export function StatusBadge({tone,icon,label,pulse=false,pulsePattern}:StatusBadgeProps){
  return <Badge variant="plain" tone={tone} size="sm" pulse={pulse} pulsePattern={pulsePattern} indicator={<span className="inline-flex ui-badge-icon">{icon}</span>} className={`ui-badge ui-badge--${tone}`}><span>{label}</span></Badge>;
}
