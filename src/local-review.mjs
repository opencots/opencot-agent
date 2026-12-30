// SPDX-License-Identifier: MIT
import {setTimeout as wait} from 'node:timers/promises'
import {request} from './ipc.mjs'
import {loggedInReview} from './engine-runner.mjs'

// Foreground CLI only. The service may lose its response, so never repeat
// the claim, the external command or its result. Read back the durable status.
export async function driveLocalReview(home,id,lease,call=request,review=loggedInReview,statusAction='review-status'){
  const exchange=(step,output)=>call(home,'runtime',{action:'local-review',id,options:{lease,step,output}})
  const controller=new AbortController()
  const signal=controller.signal
  let pulse,busy=false
  try{
    let job=await exchange('claim')
    while(job.waiting){await wait(250);job=await exchange('claim')}
    pulse=setInterval(async()=>{
      if(busy)return
      busy=true
      try{await exchange('pulse')}catch{controller.abort()}finally{busy=false}
    },800)
    let output=null
    try{output=await review(job,signal)}catch{}
    clearInterval(pulse)
    if(!signal.aborted)await exchange('complete',output)
  }catch{
    controller.abort()
  }finally{clearInterval(pulse)}
  return call(home,'runtime',{action:statusAction,id})
}
