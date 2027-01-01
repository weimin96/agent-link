import {Component,Suspense,lazy,useCallback,useState,type ComponentPropsWithRef,type ComponentType,type ReactNode} from 'react';
import {Button} from './ui';

type AnyComponent=Parameters<typeof lazy>[0] extends ()=>Promise<{default:infer C}>?C:never;

class ModuleErrorBoundary extends Component<{children:ReactNode;onRetry:()=>void},{failed:boolean}>{
  state={failed:false};
  static getDerivedStateFromError(){return {failed:true};}
  render(){
    if(this.state.failed){
      return <div role="alert" className="lazy-module-error space-y-2 p-3 text-sm">
        <p>模块加载失败</p>
        <div className="flex flex-wrap gap-2">
          <Button type="button" size="sm" variant="secondary" onClick={this.props.onRetry}>重试</Button>
          <Button type="button" size="sm" variant="ghost" onClick={()=>window.location.reload()}>刷新页面</Button>
        </div>
      </div>;
    }
    return this.props.children;
  }
}

/** Define ONLY at module scope, sharing the same `load` factory with intent
 * preloads. Each slot owns its local Suspense + recoverable error boundary so
 * a loading sibling never disconnects already-mounted workspaces (e.g. PTYs). */
export function createLazyPage<C extends AnyComponent>(
  load:()=>Promise<{default:C}>,
  fallback?:ReactNode,
):ComponentType<ComponentPropsWithRef<C>>{
  type Props=ComponentPropsWithRef<C>;
  function LazyPage(props:Props){
    // LazyPage itself never suspends: `entry` commits on first render and the
    // lazy wrapper stays referentially stable until an explicit retry.
    const [entry,setEntry]=useState(()=>({Page:lazy(load),attempt:0}));
    const retry=useCallback(()=>{
      setEntry(previous=>({Page:lazy(load),attempt:previous.attempt+1}));
    },[]);
    return <ModuleErrorBoundary key={entry.attempt} onRetry={retry}>
      <Suspense fallback={fallback??<p role="status" className="empty-state">加载中…</p>}>
        <entry.Page {...props}/>
      </Suspense>
    </ModuleErrorBoundary>;
  }
  return LazyPage;
}
