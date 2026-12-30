// SPDX-License-Identifier: MIT
const validSession=name=>typeof name==='string'&&/^(?!probe-)[a-zA-Z0-9_-]{1,64}$/.test(name)
const validId=id=>typeof id==='string'&&/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(id)
const displayTitle=value=>typeof value==='string'&&value.trim()?value.slice(0,256):undefined

export function remoteChat(api,storage,paired=()=>false){
  const turns=new Map()
  let key

  function persist(){
    if(!key)return
    try{
      if(!turns.size){storage.removeItem(key);return}
      // The label is a display hint only. It expires with this device's pending receipt.
      const pending=[...turns.values()].map(({session,requestId,prompt,accepted,rejected,attempted,title})=>({session,requestId,prompt,accepted,rejected,attempted,title}))
      storage.setItem(key,JSON.stringify(pending))
    }catch{/* The current page can still recover using the in-memory request ID. */}
  }

  function load(device){
    turns.clear()
    key='remote-chat-v1:'+device
    try{
      const saved=JSON.parse(storage.getItem(key))
      if(Array.isArray(saved))for(const {session,requestId,prompt,accepted,rejected,attempted,title} of saved){
        if(validSession(session)&&validId(requestId)&&typeof prompt==='string'&&prompt.trim()&&prompt.length<=12000){
          turns.set(session,{session,requestId,prompt,accepted:accepted===true,rejected:rejected===true,
            attempted:attempted===true||paired(),status:'queued',title:displayTitle(title)})
        }
      }
    }catch{/* An unreadable record cannot authorize a send. */}
    return [...turns.keys()].at(-1)
  }

  function begin(session,prompt,title){
    // The first call owns this receipt until terminal reconciliation.
    if(turns.has(session))return turns.get(session)
    const turn={session,prompt,requestId:crypto.randomUUID(),status:'queued',fresh:true,title:displayTitle(title)}
    turns.set(session,turn)
    persist()
    return turn
  }

  async function refresh(session){
    const turn=turns.get(session)
    if(!turn||turn.polling)return
    if(['done','failed','unknown'].includes(turn.status))return turn
    const {requestId,prompt}=turn
    const current=()=>turns.get(session)===turn
    turn.polling=true
    let submitting=false
    try{
      const receipt=turn.fresh?{state:'missing'}:await api('conversation',{action:'receipt',session,requestId})
      turn.fresh=false
      if(!current())return
      turn.disconnected=false
      if(receipt.recovery?.version===1)turn.recovery=receipt.recovery
      if(receipt.state==='missing'&&!turn.accepted&&!turn.rejected&&!turn.attempted){
        submitting=true
        // Persist the ambiguity before handing bytes to the transport. A
        // lost reply plus a missing receipt cannot authorize a second write.
        turn.attempted=true
        persist()
        const result=await api('conversation',{action:'send',session,requestId,prompt})
        if(!current())return
        if(result.accepted!==true)throw Error('未能确认提交。')
        turn.accepted=true
        persist()
      }else if(receipt.state==='accepted'){
        if(!turn.accepted){turn.accepted=true;persist()}
        if(receipt.progress&&receipt.progress.status!=='idle'){
          turn.progress=receipt.progress
          turn.status=receipt.progress.status
        }
      }else if(['done','failed','unknown','missing'].includes(receipt.state)){
        if(receipt.stopped===true)turn.stopped=true
        turn.status=receipt.state==='missing'?(turn.rejected?'failed':'unknown'):receipt.state
      }
    }catch(error){
      if(!current())return
      if(submitting&&error.status>=400&&error.status<500&&![401,408,429].includes(error.status)){
        turn.rejected=true
        persist()
      }
      turn.disconnected=true
    }finally{turn.polling=false}
    if(current())return turn
  }

  function remove(session,turn){
    if(turns.get(session)!==turn)return
    turns.delete(session)
    persist()
  }

  function reset(forget=false){
    turns.clear()
    if(forget)persist()
    key=undefined
  }

  return {load,begin,refresh,remove,reset,hasPending:()=>!!turns.size,get:session=>turns.get(session)}
}
