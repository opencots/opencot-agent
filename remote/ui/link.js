// SPDX-License-Identifier: MIT
const [agent,challenge,account]=location.hash.slice(1).split('.')
history.replaceState(null,'',location.pathname)
const button=document.getElementById('confirm'),status=document.getElementById('result')
if(/^[a-z2-7]{25}[aeimquy4]$/.test(agent)&&[challenge,account].every(s=>/^[a-f0-9]{64}$/.test(s))){
  document.getElementById('code').textContent=agent
  button.disabled=false
  button.onclick=async()=>{
    button.disabled=true
    try{
      const response=await fetch('/remote/link/approve',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({agent,challenge,account})})
      if(response.status===204){
        status.textContent='已确认。请在 5 分钟内回到本机，点击「完成开通」。'
        return
      }
      status.textContent=({401:'请先登录，再点击确认绑定。',403:'登录账号与实例不一致，请切换账号。',409:'该入口已登记，请回本机刷新。',429:'已达到登记上限，请稍后再试。'})[response.status]||'无法确认，请从本机重新发起。'
    }catch{status.textContent='无法连接，请稍后重试。'}
    button.disabled=false
  }
}else status.textContent='请在本机的 Agent 管理页发起绑定。'
