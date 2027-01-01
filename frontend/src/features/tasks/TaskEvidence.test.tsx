import {render,screen} from '@testing-library/react';
import {it,expect} from 'vitest';
import {TaskEvidence} from './TaskEvidence';
it('distinguishes actual exit evidence from tests/artifacts or an unknown projected state',()=>{
  const proof={request_id:'request',action_name:'build',approval_confirmed:true,process_started_at:'2026-12-27T00:00:00Z',state_matches_persisted:true,terminal_recorded_at:'2026-12-27T00:01:00Z',successful_exit:true,saved_output_bytes:1024,output_truncated:true};
  const {rerender}=render(<TaskEvidence evidence={proof}/>);
  expect(screen.getByText('目标端确认退出码 0')).toBeInTheDocument();
  expect(screen.getByText(/1024 B（已截断）/)).toBeInTheDocument();
  expect(screen.getByText(/退出码不代表所有测试通过/)).toBeInTheDocument();
  rerender(<TaskEvidence evidence={{...proof,state_matches_persisted:false,terminal_recorded_at:null,successful_exit:null}}/>);
  expect(screen.getByText('未核实，状态需查询')).toBeInTheDocument();
  expect(screen.queryByText('目标端确认退出码 0')).not.toBeInTheDocument();
});
