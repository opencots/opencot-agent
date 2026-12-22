// SPDX-License-Identifier: MIT
// Optional local Chrome integration, with synthetic desktop controls and loopback models.
import assert from 'node:assert/strict'
import test from 'node:test'
import {createRequire} from 'node:module'
import {join} from 'node:path'
import {mkdir} from 'node:fs/promises'
import {setTimeout as wait} from 'node:timers/promises'
import {sandbox} from './fixture.mjs'
import {desktopFixture} from './computer-fixture.mjs'
import {openConsole} from './web-tls.mjs'

const driver=process.env.OPENCOT_TEST_PLAYWRIGHT
const captures=process.env.OPENCOT_TEST_CAPTURES
const options={skip:!driver,timeout:65000}
async function startModels({run,init}){
  for(const name of ['plan','judge'])await run(['models','add',name,'--model','mock-'+name,'--base-url',init[2],'--auth','none'])
  await run(['start'])
}
async function consolePage(t,home,tab){
  const web=await openConsole(home,0)
  const {chromium}=createRequire(import.meta.url)(driver)
  const browser=await chromium.launch({executablePath:process.env.OPENCOT_TEST_CHROME})
  const errors=[]
  t.after(async()=>{
    await browser.close()
    await web.close()
    assert.deepEqual(errors,[])
  })
  const page=await browser.newPage({viewport:{width:1320,height:940}})
  page.setDefaultTimeout(13500)
  page.on('pageerror',e=>errors.push(e.message))
  await page.goto(web.url)
  await page.click('[data-page=plugins]')
  await page.click('[data-do=x-tab][data-id='+tab+']')
  const choose=async()=>{
    await page.check('#ext-form [name=useRoles]')
    for(const [stage,i] of [['planner','1'],['executor','0'],['assessor','2']]){
      await page.selectOption('#ext-form [name=role_'+stage+']',i)
    }
    await page.click('#ext-form .dialog-actions button')
  }
  const check=async(name)=>{
    const summary=page.locator('dialog .role-summary').last()
    const text=await summary.innerText()
    assert.match(text,/规划.*mock-plan/)
    assert.match(text,/执行.*test-model/)
    assert.match(text,/验收.*mock-judge/)
    if(captures){
      await mkdir(captures,{recursive:true})
      await page.screenshot({path:join(captures,'role-'+name+'.png')})
    }
  }
  return {page,choose,check,click:name=>page.locator('[data-do=x-'+name+']').last().click()}
}

test('Chrome: goal shows each receiver before submission and accounts for its own stage',options,async t=>{
  const x=await sandbox(t,(_,prompt)=>({role:'assistant',content:prompt.includes('【规划】')?
    JSON.stringify({steps:[{title:'核对时间',task:'检查清单',level:'simple',method:'检查是否有时间'}],checks:['包含时间']}):
    prompt.includes('【复核】')?JSON.stringify({results:[{pass:true,note:'日期已核对',quote:'周五'}]}):'周五交付'}))
  await x.run([...x.init,'--auth','none'])
  await startModels(x)
  const {page,choose,check,click}=await consolePage(t,x.home,'studio')
  await click('goal')
  await page.fill('#ext-form [name=input]','请核对本周交付时间')
  await page.fill('#ext-form [name=limit]','3')
  await choose()
  await page.waitForSelector('#goal-preview')
  await check('goal-preview')
  assert.equal(x.calls.length,0)
  await click('approveFiles')
  await page.waitForSelector('.studio-run[data-state=completed]')
  await click('detail')
  await page.getByText('成果 · 已通过模型复核',{exact:true}).waitFor()
  await check('goal-complete')
  assert.match(await page.innerText('dialog .role-summary'),/剩余 0 次/)
  assert.deepEqual(x.calls.map(c=>c.model),['mock-plan','test-model','mock-judge'])
})

test('Chrome: computer uses three pinned models, shows approved controls, awaits explicit acceptance',options,async t=>{
  const f=await desktopFixture(t,{respond:(ctx,prompt)=>{
    if(prompt.includes('【规划】'))return {plan:['填写清单','核对结果']}
    if(prompt.includes('验收阶段'))return {checks:[{pass:true,note:'清单包含新值',id:ctx.latest}]}
    if(ctx.controls[0].value==='完成验收')return {answer:'已核对清单',evidence:[ctx.latest]}
    return {step:1,action:{kind:'set_text',ref:'field',text:'完成验收'}}
  }})
  if(!f)return
  await f.run(['stop'])
  await startModels(f)
  for(let i=0;i<60&&!(await f.call('list')).enabled;i++)await wait(100)
  await f.call('connect',f.connection)
  const {page,choose,check,click}=await consolePage(t,f.home,'computer')
  await click('pc-windows')
  await click('pc-semantic')
  await page.fill('#ext-form [name=goal]','请核对清单')
  await choose()
  await page.waitForSelector('[data-do=x-pc-approve]')
  assert.equal(f.actions.length,0)
  await check('computer-approval')
  await click('pc-approve')
  await click('pc-share')
  await page.waitForSelector('[data-do=x-pc-accept]')
  assert.equal(f.actions.length,1)
  await check('computer-review')
  assert.deepEqual(f.calls.map(c=>c.model),['mock-plan','test-model','test-model','mock-judge'])
  await click('pc-accept')
  await page.getByText('电脑任务 · 已完成',{exact:true}).waitFor()
})
