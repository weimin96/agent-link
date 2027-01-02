// Requires locally built/linked WiUI and Playwright's chromium/webkit binaries:
// pnpm exec playwright install chromium webkit (once), then pnpm test:continuity.
import assert from 'node:assert/strict';
import {fileURLToPath} from 'node:url';
import {createServer} from 'vite';
import {chromium,webkit} from 'playwright';

const root=fileURLToPath(new URL('../',import.meta.url));
const server=await createServer({root,logLevel:'error',server:{host:'127.0.0.1',port:0,hmr:false}});
await server.listen();
const url=server.resolvedUrls.local[0]+'tests/continuity/';
const failures=[];
try{
 for(const [name,engine] of Object.entries({chromium,webkit})){
  const browser=await engine.launch();
  try{
   const check=async(title,run,surface='')=>{
    const page=await browser.newPage({viewport:{width:900,height:560},reducedMotion:'reduce'});
    const errors=[];page.on('pageerror',e=>errors.push(e.message));page.setDefaultTimeout(4500);
    try{await page.goto(url+surface);await page.evaluate(()=>document.fonts.ready);await run(page);assert.deepEqual(errors,[]);console.log('PASS',name,title);}
    catch(e){failures.push(name+' '+title+': '+e.message);console.error('FAIL',failures.at(-1));}
    finally{await page.close();}
   };
   await check('same directory refresh preserves selection, DOM identity and viewport',async p=>{
    const local=p.getByRole('region',{name:'本机目录'}),cb=local.getByLabel('选择 local-0.txt');
    await cb.check();await cb.evaluate(e=>{window.continuity.checkbox=e;window.continuity.holdRead=true;});
    const box=local.locator('.db-file-scroll');
    const before=await box.evaluate(e=>{e.scrollTop=112;return [e.scrollTop,e.getBoundingClientRect().height,e.closest('section,article,[role=region]').getBoundingClientRect().bottom];});
    await local.getByRole('button',{name:'刷新本机目录'}).click();await p.waitForFunction(()=>!!window.continuity.releaseRead);
    const during=await box.evaluate(e=>[e.scrollTop,e.getBoundingClientRect().height,e.closest('section,article,[role=region]').getBoundingClientRect().bottom]);
    assert.deepEqual(during,before,'refresh must not insert a layout-shifting status line');
    await p.evaluate(()=>{window.continuity.holdRead=false;window.continuity.releaseRead();});
    await p.waitForFunction(()=>!document.querySelector('[aria-label="刷新本机目录"]').disabled);
    assert(await cb.isChecked(),'manual refresh lost a still-present selection');assert(await cb.evaluate(e=>window.continuity.checkbox===e),'refreshed row remounted');
    assert.equal(await box.evaluate(e=>e.scrollTop),before[0]);
   });
   await check('remote refresh uses a new snapshot and preserves page; navigation clears selection',async p=>{
    const pane=p.getByRole('region',{name:'远端目录'});
    await pane.getByRole('button',{name:'下一页'}).click();const next=pane.getByLabel('选择 next.txt');await next.check();
    await pane.getByRole('button',{name:'刷新远端目录'}).click();
    await p.waitForFunction(()=>window.continuity.remoteCursors.length>=3&&!document.querySelector('[aria-label="刷新远端目录"]').disabled);assert.deepEqual(await p.evaluate(()=>window.continuity.remoteCursors),[null,'page2',null,'page2']);
    assert(await next.isChecked());await pane.getByRole('button',{name:'首页'}).click();
    assert(!(await pane.getByLabel('选择 first.txt').isChecked()));
   });
   await check('queue filtering keeps the header in place, even for an empty direction',async p=>{
    const filter=p.getByLabel('传输方向筛选'),head=p.locator('.transfer-head');
    await filter.waitFor();await head.evaluate(e=>e.scrollIntoView({block:'start'}));
    const before=await head.boundingBox();await filter.getByText('下载',{exact:true}).click();await p.getByText('暂无下载记录。').waitFor();
    const after=await head.boundingBox();assert(Math.abs(before.y-after.y)<=1,'queue jumped on filter');
   });
   await check('confirmation restores the opener or the nearby row after deletion',async p=>{
    const trigger=p.getByRole('button',{name:'删除记录 file-10',exact:true});
    await trigger.evaluate(el=>el.scrollIntoView({block:'center'}));
    const scrollBefore=await p.locator('#scrollport').evaluate(e=>e.scrollTop);
    await trigger.click();await p.getByRole('button',{name:'返回',exact:true}).click();
    assert(await trigger.evaluate(e=>e===document.activeElement),'return lost the opener');
    assert.equal(await p.locator('#scrollport').evaluate(e=>e.scrollTop),scrollBefore,'closing dialog scrolled the workspace');
    await trigger.click();await p.getByRole('button',{name:'确认删除'}).click();
    await p.waitForFunction(()=>!document.querySelector('[aria-label="删除记录 file-10"]'));
    await p.waitForFunction(()=>document.activeElement?.closest('.transfer-row')?.querySelector('.transfer-path')?.textContent.startsWith('file-9 ')&&document.activeElement?.textContent.includes('传输详情'));
   });
   await check('deleting the final row keeps keyboard focus within the queue',async p=>{
    await p.getByRole('button',{name:'删除记录 file-0',exact:true}).click();await p.getByRole('button',{name:'确认删除'}).click();
    await p.getByText('暂无本机桌面传输记录。').waitFor();
    assert(await p.getByRole('radio',{name:'全部',exact:true}).evaluate(e=>document.activeElement===e));
   },'?single');
   await check('buttons retain distinct intent and uncertain outcomes stay visible without hover',async p=>{
    const local=p.getByRole('region',{name:'本机目录'}),send=local.getByRole('button',{name:'发送到远端'});
    await local.getByLabel('选择 local-0.txt').check();
    const refresh=local.getByRole('button',{name:'刷新本机目录'}),remove=p.getByRole('button',{name:'删除记录 file-13',exact:true});
    assert.deepEqual(await Promise.all([send,refresh,remove].map(x=>x.getAttribute('data-variant'))),['primary','ghost','danger']);
    assert.deepEqual(await Promise.all([send,refresh,remove].map(x=>x.getAttribute('data-size'))),['sm','sm','sm']);
    assert(await p.getByText('提交结果待核实，请先检查目标文件，不要重复传输。').isVisible());
    await p.evaluate(()=>{window.continuity.failRead=true;});await refresh.click();
    const alert=local.getByRole('alert');await alert.waitFor();assert(await alert.getByText('目录刷新失败，请刷新后再传输').isVisible());
    assert(await local.getByLabel('选择 local-0.txt').isChecked(),'failed read discarded previous selection');
    assert(await send.isDisabled(),'stale listing must not enable a new transfer');
    const reason=alert.getByRole('img',{name:'错误原因'});await reason.focus();await p.getByRole('tooltip').waitFor();
   });
   await check('narrow viewport keeps both primary transfer actions in bounds',async p=>{
    for(const width of [960,760,560,375]){await p.setViewportSize({width,height:600});
     for(const name of ['发送到远端','下载到本机']){const box=await p.getByRole('button',{name,exact:true}).boundingBox();assert(box&&box.width>0&&box.x>=0&&box.x+box.width<=width,'clipped '+name+' at '+width);}
    }
   });
   await check('confirmed terminal size survives held resize ACK and theme change',async p=>{
    await p.getByText('已连接',{exact:true}).waitFor();await p.getByRole('button',{name:'终端设置'}).click();
    const output=p.getByLabel('终端尺寸',{exact:true});const baseline=await output.textContent();assert.match(baseline,/\d+ × \d+/);
    await p.evaluate(()=>{window.continuity.holdResize=true;});await p.getByRole('combobox',{name:'阅读字号'}).selectOption('16');
    await p.waitForFunction(()=>!!window.continuity.releaseResize);assert.equal(await output.textContent(),baseline);
    await p.getByRole('button',{name:'测试深色'}).click();await p.getByRole('button',{name:'终端设置'}).click();
    assert.equal(await output.textContent(),baseline);assert.equal(await p.evaluate(()=>window.continuity.opens),1);assert.equal(await p.evaluate(()=>document.documentElement.dataset.theme),'dark');
    await p.evaluate(()=>{window.continuity.holdResize=false;window.continuity.releaseResize();});
    await p.waitForFunction(b=>document.querySelector('output[aria-label="终端尺寸"]')?.textContent!==b,baseline);
    assert.match(await output.textContent(),/\d+ × \d+/);
   },'?terminal');
  }finally{await browser.close();}
 }
}finally{await server.close();}
if(failures.length)process.exitCode=1;
