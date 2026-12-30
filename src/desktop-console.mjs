// SPDX-License-Identifier: MIT
// A private, one-instance, local-owner adapter for the Electron main process.
// No HTTP listener, browser credentials, shell commands or arbitrary IPC methods.
import {resolveInstance} from './instances.mjs'
import {desktopManagement} from './web.mjs'

if(!process.send||!process.connected)throw Error('Desktop IPC required.')
const [, ,name,profile]=process.argv
const root=process.env.OPENCOT_AGENT_HOME
const resolveHome=()=>{
  const item=resolveInstance(root,name)
  if((item.primary?'default':item.id)!==profile)throw Error('实例身份已变化，请重新选择。')
  return item.home
}
const home=resolveHome()
const client=desktopManagement(home)
client.catch(()=>process.disconnect())
let pending=0
process.on('disconnect',()=>{
  void client.then(c=>c.close()).catch(()=>{})
  if(!pending)process.exitCode=0
})
process.on('message',async message=>{
  if(!Number.isSafeInteger(message?.id))return
  const {id,route,body}=message
  pending++
  let reply
  try{
    const service=await client
    if(resolveHome()!==home)throw Error('实例身份已变化。')
    const result=await service.call(route,body)
    reply={id,result,ok:true}
  }catch(error){
    reply={id,ok:false,error:error.httpCode?error.message:'请检查实例状态或重新打开管理面板。',status:error.httpCode}
  }finally{pending--}
  if(process.connected)process.send(reply,()=>{})
})
