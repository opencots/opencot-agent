// SPDX-License-Identifier: MIT
import {createServer} from 'node:https'
import {readFileSync} from 'node:fs'
import {once} from 'node:events'
import {createHash,randomUUID} from 'node:crypto'
import {setTimeout as wait} from 'node:timers/promises'
import {certificate} from './web-tls.mjs'
import {sandbox} from './fixture.mjs'
import {request} from '../src/ipc.mjs'

export const png='iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='
const hash=createHash('sha256').update(Buffer.from(png,'base64')).digest('hex')
export async function desktopFixture(t,{respond,visual=false,locked=false}={}){
  const actions=[],token=randomUUID()
  const x=await sandbox(t,data=>{
    const message=data.messages.at(-1).content
    const prompt=typeof message==='string'?message:message[0].text
    const ctx=JSON.parse(prompt.split('\n').at(-1))
    const reply=respond?respond(ctx,prompt):prompt.includes('验收阶段')?
      {checks:[{pass:true,id:ctx.latest,note:'确认最新观察中的状态'}]}:
      actions.length||visual?{answer:'验收清单已更新',evidence:[ctx.latest]}:
      {plan:['填写清单','核对提交结果'],action:{kind:'set_text',ref:'field',text:'完成验收'}}
    return {role:'assistant',content:JSON.stringify(reply)}
  })
  const {run,init,home}=x
  await run([...init,'--auth','none'])
  const tls=certificate(t,home)
  if(!tls)return
  const ca=readFileSync(tls.cert,'utf8')
  const server=createServer({cert:ca,key:readFileSync(tls.key)},async(req,res)=>{
    if(req.headers.authorization!=='Bearer '+token){res.writeHead(403);res.end();return}
    const reply=data=>res.end(JSON.stringify({ok:true,data}))
    if(req.url.startsWith('/health/ready')){
      if(locked){res.statusCode=503;return reply({ready:false})}
      return reply({ready:true})
    }
    if(req.url.startsWith('/screenshot/screen'))return reply({displays:[{display_id:'A',primary:true,bounds_desktop_px:{x:0,y:0,width:1440,height:900},scale:1}]})
    if(req.url.startsWith('/accessibility/windows'))return reply({roots:[{pid:1357,root_id:'notes',title:'项目验收清单',app_name:'记事本',focused:true,capabilities:['visual_observe','semantic_observe']}]})
    const header={root_id:'notes',state_id:randomUUID(),lane:'semantic'}
    if(req.url.startsWith('/screenshot/'))return reply({state:{header:{...header,lane:'visual'},geometry:{image_width_px:1,image_height_px:1},
      image:{media_type:'image/png',decoded_bytes:Buffer.from(png,'base64').length,disposition:'inline',base64:png,sha256:hash}}})
    if(req.url==='/accessibility/snapshot')return reply({state:{header,outline:[
      {protected:true,ref:'pwd',name:{status:'present',value:'DO_NOT_EXPOSE'},actions:['set_text']},
      {ref:'field',role:'edit',protected:false,actions:['set_text'],name:{status:'present',value:'清单内容'},
        value:{status:'present',value:actions.length?'完成验收':'待核对'}}]}})
    if(req.url==='/actions'){
      let body=''
      for await(const b of req)body+=b
      actions.push(JSON.parse(body))
      return reply({results:[{dispatched:true,execution:{status:'dispatched'},cleanup:{status:'completed'}}]})
    }
    res.writeHead(400)
    res.end()
  })
  server.listen(0,'127.0.0.1')
  await once(server,'listening')
  t.after(()=>{server.closeAllConnections();server.close()})
  const call=(action,options={},id)=>request(home,'computer',{action,options,id})
  const poll=async(id,states)=>{
    for(let i=0;i<120;i++){
      const row=await call('show',{},id)
      if(states.includes(row.state))return row
      if(['paused','uncertain','exhausted'].includes(row.state))throw Error(JSON.stringify(row))
      await wait(100)
    }
    throw Error('Computer task timed out')
  }
  await run(['start'])
  await run(['plugin','install','computer'])
  await run(['plugin','enable','computer'])
  for(let i=0;i<40&&!(await call('list')).enabled;i++)await wait(150)
  const connection={ca,port:server.address().port,token,confirm:true}
  if(!locked)await call('connect',connection)
  return {...x,actions,call,poll,connection}
}
