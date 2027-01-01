import type {ReactNode} from 'react';
import {forwardRef} from 'react';
import {AppTooltip} from './AppTooltip';
import {Button as WiiButton,IconButton as WiiIconButton,Input as WiiInput,NativeSelect,Textarea as WiiTextarea,Badge,Alert,type ButtonProps as WiiButtonProps,type IconButtonProps as WiiIconButtonProps,type InputProps as WiiInputProps,type NativeSelectProps as WiiSelectProps,type TextareaProps as WiiTextareaProps,type BadgeProps} from '@weimin96/wiui';

// Thin application defaults; underlying WiUI APIs remain available and the
// existing native ref/event and pending-action contracts are preserved.
type WithTooltip<T>=Omit<T,'ref'|'title'>&{tooltip?:ReactNode};
type ButtonProps=Omit<WithTooltip<WiiButtonProps>,'size'>&{size?:WiiButtonProps['size']|'icon'};
type IconButtonProps=Omit<WiiIconButtonProps,'ref'|'title'|'size'>&{size?:WiiIconButtonProps['size']|'icon'};
function classes(base:string,className?:string){return [...new Set((base+' '+(className??'')).split(/\s+/).filter(Boolean))].join(' ');}
export const Button=forwardRef<HTMLButtonElement,ButtonProps>(function Button(
  {variant='secondary',size='md',shape,loading=false,disabled=false,spinnerDelay=0,className,children,type='button',tooltip,...props},ref,
){
  return <AppTooltip content={tooltip} disabled={disabled||loading}><WiiButton {...props} ref={ref} type={type} variant={variant} size={size==='icon'?'sm':size} shape={shape??(size==='icon'?'square':'rounded')} loading={loading} spinnerDelay={spinnerDelay} disabled={disabled||loading}
    className={classes(size==='icon'?'ui-button ui-button--icon':'ui-button',className)}>{children}</WiiButton></AppTooltip>;
});
export const IconButton=forwardRef<HTMLButtonElement,IconButtonProps>(function IconButton(
  {variant='ghost',size='sm',shape='square',loading=false,disabled=false,spinnerDelay=0,className,tooltip,shortcut,...props},ref,
){
  return <WiiIconButton {...props} shape={shape} ref={ref} variant={variant} size={size==='icon'?'sm':size} loading={loading} disabled={disabled||loading} spinnerDelay={spinnerDelay}
    tooltip={disabled||loading?undefined:tooltip} shortcut={disabled||loading?undefined:shortcut} className={classes('ui-button ui-button--icon',className)}/>;
});
export const Input=forwardRef<HTMLInputElement,WithTooltip<WiiInputProps>>(function Input({className,tooltip,shape='rounded',...props},ref){
  return <AppTooltip content={tooltip} disabled={props.disabled}><WiiInput {...props} shape={shape} ref={ref} className={classes('ui-field',className)}/></AppTooltip>;
});
export const Select=forwardRef<HTMLSelectElement,WithTooltip<WiiSelectProps>>(function Select({className,tooltip,shape='rounded',...props},ref){
  return <AppTooltip content={tooltip} disabled={props.disabled}><NativeSelect {...props} shape={shape} ref={ref} className={classes('ui-field',className)}/></AppTooltip>;
});
export const Textarea=forwardRef<HTMLTextAreaElement,WithTooltip<WiiTextareaProps>>(function Textarea({className,tooltip,...props},ref){
  return <AppTooltip content={tooltip} disabled={props.disabled}><WiiTextarea {...props} ref={ref} className={classes('ui-field',className)}/></AppTooltip>;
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
