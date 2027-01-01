// This is a read-only transcript, not an ANSI terminal emulator. Suppress
// presentation/control sequences, including OSC clipboard/title/link payloads;
// never execute them, build HTML, or drop adjacent ordinary UTF-8 text. Keep
// parser state across arbitrary byte/read boundaries.
type Mode='text'|'escape'|'intermediate'|'csi'|'string'|'stringEscape';

export class TerminalTextFilter {
  private mode:Mode='text';
  private osc=false;
  private cr=false;

  reset(){
    this.mode='text';
    this.osc=false;
    this.cr=false;
  }

  write(text:string,final=false):string{
    let output='';
    for(const ch of text){
      const n=ch.codePointAt(0)??0;
      if(this.mode==='string'||this.mode==='stringEscape'){
        // BEL terminates OSC only; ESC backslash or C1 ST ends any control
        // string. Do not expose even a fragmented clipboard/control payload.
        if(n===0x9c||(this.osc&&n===7)||(this.mode==='stringEscape'&&ch==='\\')){
          this.mode='text';this.osc=false;
        }else this.mode=n===27?'stringEscape':'string';
        continue;
      }
      if(n===27){this.mode='escape';continue;}
      if(n===0x9b){this.mode='csi';continue;}
      if(n===0x90||n===0x98||n===0x9d||n===0x9e||n===0x9f){
        this.mode='string';this.osc=n===0x9d;continue;
      }
      if(this.mode==='escape'){
        if(ch==='['){this.mode='csi';continue;}
        if(ch===']'||ch==='P'||ch==='X'||ch==='^'||ch==='_'){
          this.mode='string';this.osc=ch===']';continue;
        }
        if(n>=0x20&&n<=0x2f){this.mode='intermediate';continue;}
        this.mode='text';
        if(n>=0x30&&n<=0x7e)continue;
      }else if(this.mode==='intermediate'){
        if(n>=0x20&&n<=0x2f)continue;
        this.mode='text';
        if(n>=0x30&&n<=0x7e)continue;
      }else if(this.mode==='csi'){
        if(n>=0x20&&n<=0x3f)continue;
        this.mode='text';
        if(n>=0x40&&n<=0x7e)continue;
      }
      if(ch==='\r'){this.cr=true;continue;}
      if(ch==='\n'){output+='\n';this.cr=false;continue;}
      if(ch!=='\t'&&(n<32||(n>=127&&n<=159)||(n>=0x202a&&n<=0x202e)||(n>=0x2066&&n<=0x2069)))continue;
      // Keep separate CR-overwritten status lines readable instead of joining
      // their contents; CRLF remains a single newline, even between reads.
      if(this.cr){output+='\n';this.cr=false;}
      output+=ch;
    }
    if(final){
      if(this.cr)output+='\n';
      this.reset();
    }
    return output;
  }
}

export function safeTerminalText(text:string):string{
  return new TerminalTextFilter().write(text,true);
}
