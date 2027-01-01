import {render,screen,within} from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import {it,expect} from 'vitest';
import {DiffReview} from './DiffReview';
import {lineDiff,splitDiffRows} from './lineDiff';
it('preserves all line numbers in paired rows and distinguishes CRLF and missing final newline',async()=>{
  const before='old\r\nhello\nlast',after='new\nhello\nlast\n';
  const diff=lineDiff(before,after);
  const rows=splitDiffRows(diff.lines);
  expect(rows.flatMap(row=>row.old?[row.old.text]:[]).join('')).toBe(before);
  expect(rows.flatMap(row=>row.next?[row.next.text]:[]).join('')).toBe(after);
  render(<DiffReview files={[{path:'a.ts',before,after}]}/>);
  const user=userEvent.setup();
  await user.click(screen.getByRole('radio',{name:'并排对照'}));
  expect(screen.getByRole('columnheader',{name:'原版本'})).toBeInTheDocument();
  expect(screen.getByRole('columnheader',{name:'修改后'})).toBeInTheDocument();
  const table=screen.getByRole('table',{name:'文件逐行差异'});
  expect(within(table).getByText(/CRLF/)).toBeInTheDocument();
  expect(within(table).getByText(/无行尾换行/)).toBeInTheDocument();
});
it('jumps to a later changed page, preserves path selection and omits only unchanged context',async()=>{
  const before=Array.from({length:900},(_,i)=>'line-'+i+'\n').join('');
  const after=before.replace('line-450\n','new-450\n');
  const files=[{path:'a.ts',before,after},{path:'b.ts',before:null,after:'hello'}];
  const {rerender}=render(<DiffReview files={files}/>);
  const user=userEvent.setup();
  await user.click(screen.getByRole('button',{name:'首处变更'}));
  expect(screen.getByText('new-450')).toBeInTheDocument();
  await user.click(screen.getByRole('checkbox',{name:'只看变更及上下文'}));
  expect(screen.getByText('new-450')).toBeInTheDocument();
  const table=screen.getByRole('table',{name:'文件逐行差异'});
  expect(within(table).queryByText('line-0')).not.toBeInTheDocument();
  await user.click(screen.getByRole('button',{name:/修改.*a\.ts/}));
  rerender(<DiffReview files={[files[1]!,files[0]!]}/>);
  expect(screen.getByText('new-450')).toBeInTheDocument();
});

it('remembers the inspected page per file and includes visible split change signs',async()=>{
  const before=Array.from({length:530},(_,i)=>'row-'+i+'\n').join('');
  const after=before.replace('row-490\n','updated-490\n');
  const user=userEvent.setup();
  render(<DiffReview files={[{path:'one',before,after},{path:'two',before:null,after:'another'}]}/>);
  await user.click(screen.getByRole('radio',{name:'并排对照'}));
  await user.click(screen.getByRole('button',{name:'首处变更'}));
  const table=screen.getByRole('table',{name:'文件逐行差异'});
  expect(within(table).getByText('−')).toBeVisible();
  expect(within(table).getByText('+')).toBeVisible();
  await user.click(screen.getByRole('button',{name:/新增.*two/}));
  await user.click(screen.getByRole('button',{name:/修改.*one/}));
  expect(screen.getByText('updated-490')).toBeVisible();
});

it('changes diff layout by keyboard without losing the selected file',async()=>{
  const user=userEvent.setup();
  render(<DiffReview files={[{path:'one',before:'old',after:'new'},{path:'two',before:'first',after:'second'}]}/>);
  await user.click(screen.getByRole('button',{name:/修改.*two/}));
  const unified=screen.getByRole('radio',{name:'统一视图'});
  unified.focus();
  await user.keyboard('{ArrowRight}');
  expect(screen.getByRole('radio',{name:'并排对照'})).toBeChecked();
  expect(screen.getByRole('radio',{name:'并排对照'})).toHaveFocus();
  expect(within(screen.getByRole('table',{name:'文件逐行差异'})).getByText(/second/)).toBeVisible();
});
