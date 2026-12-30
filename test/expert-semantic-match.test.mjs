// SPDX-License-Identifier: MIT
import test from 'node:test'
import assert from 'node:assert/strict'
import {sameExpertLesson,groupExpertLessons} from '../src/expert-semantic-match.mjs'

const first={scope:'demo',ref:'a',topic:'人工客服',summary:'说明客服在线时间时，保留时区信息，避免将时段当作当地时间。',
  quote:'人工客服每天 09:00 至 18:00（北京时间）在线。'}
const second={...first,ref:'b',summary:'确认后续回答保留人工客服的服务时段及其适用时区。',
  quote:first.quote+'请在购买平台的订单详情中选择“联系商家”。'}
const lesson=summary=>({type:'lesson',summary,text:summary})

test('overlapping verified excerpts group independent paraphrases, not the contact channel in the same passage',()=>{
  const contact={...second,ref:'c',summary:'确认后续回答保留人工客服的联系渠道及其操作步骤。'}
  const rows=Object.freeze([first,contact,second].map(Object.freeze))
  assert.equal(sameExpertLesson(first,second),true)
  assert.equal(sameExpertLesson(second,first),true)
  assert.equal(sameExpertLesson(second,contact),false)
  assert.equal(sameExpertLesson(second,contact,{proposed:true}),false)
  assert.equal(sameExpertLesson(first,{...second,summary:'确认人工客服在线时间后，通过订单详情联系商家。'}),false)
  assert.deepEqual(groupExpertLessons(rows),[[first,second],[contact]])
  assert.equal(groupExpertLessons(rows)[0][1],second)
})

test('word order variants work locally and weaker matches require a proposal',()=>{
  const pottery=body=>({...lesson(body),summary:'专家观察（待核实）· '+body,kind:'observation',topic:'glaze'})
  const a=pottery('Compare ceramic glaze samples in daylight.')
  const b=pottery('In daylight, compare the ceramic glaze samples.')
  const c=pottery('Compare glaze samples in daylight.')
  const d=pottery('Use natural light to compare glaze swatches.')
  assert.ok(sameExpertLesson(a,b))
  assert.ok(sameExpertLesson(lesson('所有标本请在自然光下观察。'),lesson('自然光下观察所有标本。')))
  assert.equal(sameExpertLesson(c,d),false)
  assert.ok(sameExpertLesson(c,d,{proposed:true}))
  assert.deepEqual(groupExpertLessons([c,d],{proposed:(x,y)=>x===c&&y===d}),[[c,d]])
  assert.deepEqual(groupExpertLessons([c,d],{proposed:()=>1}),[[c],[d]])
  assert.equal(sameExpertLesson(c,lesson('Use clay from the old quarry.'),{proposed:true}),false)
})

test('low-overlap proposals need independent support in one specific statement',()=>{
  for(const [quote,topic,summary,other] of [
    ['Use diffuse illumination to photograph delicate specimens in indirect light.',
      'specimens','Use diffuse illumination for the specimens.','Photograph them in indirect light.'],
    ['留存样品使用避光箱以免阳光直射导致变色。','样品','样品留存使用避光箱。','阳光直射导致变色，需做好遮光处理。']
  ]){
    const a={summary,topic,quote},b={summary:other,topic,quote}
    assert.equal(sameExpertLesson(a,b),false)
    assert.ok(sameExpertLesson(a,b,{proposed:true}))
    assert.deepEqual(groupExpertLessons([a,b],{proposed:()=>true}),[[a,b]])
    assert.equal(sameExpertLesson(a,{...b,summary:'Use synthetic ink.'},{proposed:true}),false)
    const longer=quote+' A different task with a different subject.'
    assert.equal(sameExpertLesson({...a,quote:longer},{...b,quote:longer},{proposed:true}),false)
  }
})

test('quantities, times, negation, qualifiers and slot substitutions veto proposals',()=>{
  for(const [a,b] of [
    ['Calibration takes 2 hours.','Calibration takes 2 days.'],
    ['Use 2.5 ml to calibrate measure.','Use 2.6 ml to calibrate measure.'],
    ['每隔三天清理样品盒。','每隔七天清理样品盒。'],
    ['中午进行设备清洁。','晚上进行设备清洁。'],
    ['Do not wash the coated ceramic bowl.','Wash the coated ceramic bowl.'],
    ['仪器加热后禁止立即断电。','仪器加热后可以立即断电。'],
    ['仪器加热后，避免立即断电。','仪器加热后，立即断电。'],
    ['更换零件之前需要重新校准。','更换零件之后需要重新校准。'],
    ['如果表面干燥，使用相同配方。','如果表面潮湿，使用相同配方。'],
    ['Store the same specimen if frozen.','If thawed, store the same specimen.'],
    ['Heat the sample before weighing.','Heat the sample after weighing.'],
    ['Valve A precedes valve B in the circuit.','Valve B precedes valve A in the circuit.'],
    ['甲组负责交接物资给乙组。','乙组负责交接物资给甲组。'],
    ['仓库内样品必须装入灰色盒子。','仓库内样品必须装入蓝色盒子。'],
    ['Store the sample in a red container.','Store the sample in a blue container.']
  ]){
    assert.equal(sameExpertLesson(lesson(a),lesson(b),{proposed:true}),false,a)
    assert.equal(sameExpertLesson({...first,quote:a},{...first,quote:b},{proposed:true}),false,a)
  }
  assert.equal(sameExpertLesson(first,{...second,quote:second.quote.replace('18:00','17:30')},{proposed:true}),false)
})

test('repeated receipts are retained and proposals stay attached to their original pairs',()=>{
  const duplicates=Array.from({length:1000},(_,i)=>({...lesson('Compare glaze samples in daylight.'),ref:i}))
  const other=lesson('Use natural light to compare glaze swatches.')
  const grouped=groupExpertLessons([...duplicates,other],{proposed:a=>a.ref!==999})
  assert.deepEqual(grouped,[duplicates,[other]])
  assert.equal(groupExpertLessons([...duplicates,other],{proposed:()=>true}).length,1)
})

test('scope, trust marker, kind, item type and empty data cannot be bridged',()=>{
  const other=[{...first,scope:'foreign'},{...first,kind:'other'},{...first,type:'decision'},
    {...first,summary:'验证建议（待核实）· '+first.summary},undefined,{summary:''},{summary:'...?'}]
  for(const row of other)assert.equal(sameExpertLesson(first,row,{proposed:true}),false)
  assert.equal(groupExpertLessons([first,...other],{proposed:()=>true}).length,1+other.length)
})

test('complete linkage rejects a chain even when each neighbour is proposed',()=>{
  const a=lesson('Compare samples of anthracite with obsidian.')
  const b=lesson('Use a lens to compare samples of obsidian with coal.')
  const c=lesson('With a lens, inspect the samples of coal.')
  assert.ok(sameExpertLesson(a,b,{proposed:true}))
  assert.ok(sameExpertLesson(b,c,{proposed:true}))
  assert.deepEqual(groupExpertLessons([b,a,c],{proposed:()=>true}),[[b,a],[c]])
})
