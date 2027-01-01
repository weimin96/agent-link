import {expect,it} from 'vitest';
import {safeTerminalText,TerminalTextFilter} from './terminalText';

it('preserves text and strips ANSI mode changes, colors, hyperlinks, and clipboard payloads',()=>{
  expect(safeTerminalText('\u001b[?1034h\u001b[32m中文\u001b[0m\u001b]52;c;fixture\u0007sh$ ll\r\n\u001b]8;;https://example.invalid\u001b\\ok\u001b]8;;\u001b\\')).toBe('中文sh$ ll\nok');
  expect(safeTerminalText('a\u0007b\u202ec\u2069d\u007fe')).toBe('abcde');
});

it('discards split control sequences and never leaks partial control payloads',()=>{
  const parser=new TerminalTextFilter();
  let output='';
  for(const chunk of ['pre\u001b','[?10','34h中\u001b]52;c;','hidden','\u001b','\\文\u0090','DCS payload','\u009cok\r','\nDONE'])output+=parser.write(chunk);
  expect(output).toBe('pre中文ok\nDONE');
  expect(parser.write('\u009d52;c;not text',true)).toBe('');
  expect(parser.write('new shell')).toBe('new shell');
});

it('recognizes C1 CSI and preserves real multibyte text, tabs and CR-delimited progress',()=>{
  const parser=new TerminalTextFilter();
  expect(parser.write('a\u009b31m中\u001b(B\tprogress\r')).toBe('a中\tprogress');
  expect(parser.write('done\r')).toBe('\ndone');
  expect(parser.write('\nnext',true)).toBe('\nnext');
});
