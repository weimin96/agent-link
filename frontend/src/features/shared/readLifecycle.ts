/** A mounted view may have several independent read resources. Each resource
 * has one active read and at most one trailing refresh; an older response
 * cannot certify a newer invalidation or a retired session. Never use for
 * mutations: their exact request/receipt semantics are independent. */
type Slot={revision:number;pending?:()=>Promise<void>;done:Promise<void>};

export class ReadLifecycle {
  private slots=new Map<string,Slot>();
  private detached=new Set<string>();

  read<T>(key:string,load:()=>Promise<T>,accept:(value:T)=>void,reject:(error:unknown)=>void):Promise<void>{
    let slot=this.slots.get(key);
    if(!slot){
      slot={revision:0,done:Promise.resolve()};
      const current=slot;
      this.slots.set(key,current);
      current.done=Promise.resolve().then(async()=>{
        try{
          while(current.pending){
            const work=current.pending;current.pending=undefined;
            await work();
          }
        }finally{
          if(this.slots.get(key)===current)this.slots.delete(key);
          else this.detached.delete(key);
        }
      });
    }
    const current=slot;
    const revision=++current.revision;
    current.pending=async()=>{
      try{
        const value=await load();
        if(revision===current.revision)accept(value);
      }catch(error){
        if(revision===current.revision)reject(error);
      }
    };
    return current.done;
  }

  /** A confirmed mutation must supersede a pre-mutation read, without waiting
   * indefinitely for that native query. Allow at most one detached read per
   * resource. Further refreshes coalesce behind the current read. */
  retire(key:string){
    this.invalidate(key);
    if(!this.detached.has(key)&&this.slots.has(key)){
      this.detached.add(key);
      this.slots.delete(key);
    }
  }

  invalidate(key?:string){
    for(const [resource,slot] of this.slots){
      if(key!==undefined&&resource!==key)continue;
      ++slot.revision;
      slot.pending=undefined;
    }
  }
}
