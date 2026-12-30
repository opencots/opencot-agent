// SPDX-License-Identifier: MIT
// Owner-supplied measurements supplement a successful isolated test. They
// neither authorize a write nor change any test or acceptance state.
const check=value=>{if(!value)throw Error('请核对测量来源、时间、交付摘要和样本数，并在重新汇总前确认。')}
const count=n=>Number.isSafeInteger(n)&&n>=0&&n<=16777216
export function attachMeasurement({board,joint},measurement,now=Date.now()){
  check(joint?.verified&&joint.receipt&&board.round&&joint.spec?.round===board.round&&
    board.cards.every(c=>c.type!=='summary'||['queued','returned','failed','interrupted'].includes(c.state)))
  const {source,files,capturedAt,sha256,valid,invalid,bytes,frames}=measurement??{}
  check(['virtual','device','simulation'].includes(source)&&typeof sha256==='string'&&/^[a-f0-9]{64}$/.test(sha256))
  check(Number.isSafeInteger(capturedAt)&&capturedAt>=joint.finished&&capturedAt<=now&&
    [valid,invalid,bytes,frames].every(count)&&valid+invalid===frames&&frames>0&&bytes>=frames)
  const delivered=joint.spec.cards.flatMap(c=>c.files)
  check(files&&typeof files==='object'&&!Array.isArray(files)&&delivered.length>=2&&
    Object.keys(files).length===delivered.length&&delivered.every(f=>Object.hasOwn(files,f.file)&&files[f.file]===f.digest))
  const records=board.joint.measurements??=[]
  check(records.length<24&&!records.some(x=>x.sha256===sha256&&x.receipt===joint.receipt))
  records.push({origin:'owner',source,receipt:joint.receipt,capturedAt,sha256,valid,invalid,bytes,frames,recorded:now})
}
export function summaryFacts(data){
  const {board,joint,changes}=data
  const reviews=joint.ids.map(id=>{
    const card=board.cards.find(c=>c.id===id)
    const change=changes.find(c=>c.id===card.changeId&&c.card===id)
    check(change?.verified&&change.receipt===card.artifact)
    const {tests,syntax,review,write}=change.proof
    return {key:card.key,tests,syntax,review,write,receipt:change.receipt}
  })
  return {reviews,measurements:joint.measurements??[],plannedCalls:board.approvedPlan?.version===2?8:undefined,
    budget:board.team.budget,reservationsIncludingThisSummary:board.used+1,
    retriesAndUnusedReservationsCount:true,upstreamIndependence:'not attested'}
}
