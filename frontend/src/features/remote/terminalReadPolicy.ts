// Pure scheduling policy. Output receipt validation, cursor continuity and
// xterm write completion remain in the caller; no timer or transport here.
const IDLE_STEPS=[150,250,500,1000] as const;
const RESPONSIVE_MS=400;
export const TERMINAL_MAX_READ=24576;

export class TerminalReadPolicy {
  private emptyReads=0;
  private responsiveUntil=0;

  wake(now=performance.now()){
    this.emptyReads=0;
    this.responsiveUntil=now+RESPONSIVE_MS;
  }

  next(bytes:number,backlog:boolean,visible:boolean,now=performance.now()):number{
    if(bytes>0){
      this.emptyReads=0;
      // Drain full blocks at the display consumption rate, even minimized.
      // Tiny partial replies still yield a bounded interval; an asserted
      // remote backlog with no progress must never create a tight loop.
      if(backlog&&bytes>=TERMINAL_MAX_READ)return 0;
      return backlog?(visible?30:50):(visible?50:250);
    }
    if(!visible)return 1000;
    if(now<this.responsiveUntil)return 30;
    const delay=IDLE_STEPS[this.emptyReads]!;
    this.emptyReads=Math.min(this.emptyReads+1,IDLE_STEPS.length-1);
    return delay;
  }
}
