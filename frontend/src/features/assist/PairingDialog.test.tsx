import {act,fireEvent,render,screen} from '@testing-library/react';
import {describe,expect,it,vi} from 'vitest';
import {PairingDialog,WaitingPairingStatus} from './PairingDialog';
const base={id:'fixture',peerDeviceId:'22222222-2222-4222-8222-222222222222',localFingerprint:'AAAA-BBBB-CCCC-DDDD',peerFingerprint:'EEEE-FFFF-0000-1111',alreadyPinned:false,verificationCode:'1ABC-DEFG-HJKMN',rememberSupported:true};
describe('first peer connection confirmation',()=>{
  it('uses a compact modal and an unchecked identity-only remember option, with matching code on demand',()=>{
    const onDecision=vi.fn();
    render(<PairingDialog request={{...base,peerName:'真实测试设备',peerAlias:'上次名称：旧名',peerPublicAddress:123456789}} onDecision={onDecision} onStop={()=>{}}/>);
    expect(screen.getByRole('dialog',{name:'连接确认'})).toBeVisible();
    expect(screen.getByText('真实测试设备')).toBeVisible();
    expect(screen.getByText('123 456 789')).toBeVisible();
    expect(screen.queryByText(base.peerDeviceId)).toBeNull();
    expect(screen.queryByText('上次名称：旧名')).toBeNull();
    expect(screen.getByRole('checkbox',{name:/不再提示此设备/})).not.toBeChecked();
    expect(screen.queryByText('1ABC-DEFG-HJKMN')).toBeNull();
    expect(screen.queryByText(/请通过可信渠道核对身份/)).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:'查看身份核验码与指纹'}));
    expect(screen.getByText('1ABC-DEFG-HJKMN')).toBeVisible();
    fireEvent.click(screen.getByText('完整设备指纹'));
    expect(screen.getByText(base.peerDeviceId)).toBeVisible();
    fireEvent.click(screen.getByRole('checkbox',{name:/不再提示此设备/}));
    fireEvent.click(screen.getByRole('button',{name:'允许本次连接'}));
    expect(onDecision).toHaveBeenCalledExactlyOnceWith(true,true);
  });
  it('expires against the exact deadline and never grants or requests binding at zero',()=>{
    vi.useFakeTimers();
    try{
      const start=Date.now(),onDecision=vi.fn(),onStop=vi.fn();
      render(<PairingDialog request={{...base,verificationExpiresAt:new Date(start+1000).toISOString()}} onDecision={onDecision} onStop={onStop}/>);
      expect(screen.getByLabelText('核验剩余时间')).toHaveTextContent('1s');
      act(()=>vi.advanceTimersByTime(1000));
      expect(screen.getByLabelText('核验剩余时间')).toHaveTextContent('已过期');
      expect(screen.getByRole('button',{name:'允许本次连接'})).toBeDisabled();
      expect(screen.getByRole('checkbox',{name:/不再提示此设备/})).toBeDisabled();
      fireEvent.click(screen.getByRole('button',{name:'允许本次连接'}));
      expect(onDecision).not.toHaveBeenCalled();
      fireEvent.click(screen.getByRole('button',{name:'立即停止整个协助'}));expect(onStop).toHaveBeenCalledOnce();
    }finally{vi.useRealTimers();}
  });
  it('provides the old-core fingerprint fallback and does not invent the alias or deadline',()=>{
    const onDecision=vi.fn();
    render(<PairingDialog request={{...base,verificationCode:undefined,rememberSupported:false}} onDecision={onDecision} onStop={()=>{}}/>);
    expect(screen.getByText('设备名称待核实')).toBeVisible();
    expect(screen.getByLabelText('核验剩余时间')).toHaveTextContent('时限待核实');
    expect(screen.queryByText(base.localFingerprint)).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:'查看身份核验码与指纹'}));
    expect(screen.getByText(base.localFingerprint)).toBeVisible();
    expect(screen.getByText(base.peerFingerprint)).toBeVisible();
    expect(screen.queryByRole('checkbox',{name:/不再提示此设备/})).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:'拒绝连接'}));expect(onDecision).toHaveBeenCalledExactlyOnceWith(false);
  });
  it('shows the exact code to the waiting target before any authorization request',()=>{
    const onStop=vi.fn();
    render(<WaitingPairingStatus request={{routeId:'fixture-route',peerDeviceId:base.peerDeviceId,peerName:'真实控制端',peerPublicAddress:987654321,peerFingerprint:base.localFingerprint,localFingerprint:base.peerFingerprint,verificationCode:base.verificationCode,expiresAt:new Date(Date.now()+120000).toISOString()}} onStop={onStop}/>);
    expect(screen.getByText(base.verificationCode)).toBeVisible();
    expect(screen.getByText('真实控制端')).toBeVisible();
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.getByText('987 654 321')).not.toBeVisible();
    expect(screen.getByText('等待对方确认',{exact:true})).toBeVisible();
    fireEvent.click(screen.getByText('核验详情'));
    expect(screen.getByText('987 654 321')).toBeVisible();
    expect(screen.getByText(base.peerDeviceId)).toBeVisible();
    expect(screen.getByText(/尚未授权任何操作/)).toBeVisible();
    expect(screen.queryByRole('button',{name:'允许本次连接'})).toBeNull();
    fireEvent.click(screen.getByRole('button',{name:'拒绝连接'}));expect(onStop).toHaveBeenCalledOnce();
  });
});
