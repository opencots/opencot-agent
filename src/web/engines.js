// SPDX-License-Identifier: MIT
const names={docker:'Docker 隔离程序',codex:'Codex CLI',claude:'Claude Code',native:'OpenCoT 内核'}
const title=x=>names[x.kind]+' · '+x.id+' · '+x.model
export function engineSelector(esc,engines){
  const available=engines.filter(e=>e.ready)
  return '<label>步骤执行引擎<select name="runtime"><option value="">OpenCoT 内核 · 使用所选模型</option>'+
    available.map(e=>'<option value="'+esc(e.id)+'">'+esc(title(e))+'</option>').join('')+'</select></label>'+
    '<small>'+(available.length?'外部引擎接收已核对的目标、材料和工具回执，负责执行和修订。规划、复核沿用本机模型。请关闭分工、持续推进和备用模型。':'可在插件市场管理本机执行引擎和评测。')+'</small>'
}
export function engineSummary(esc,e){
  if(!e)return ''
  return '<div class="goal-summary"><strong>步骤执行与修订</strong><p>'+esc(title(e))+'</p><small>'+
    esc(e.image?'隔离镜像 '+e.image:'本机受信任的程序会将内容发送给外部模型服务，可能产生费用。')+
    '</small><pre class="ext-output">'+esc('SHA-256 · '+e.sha256)+'</pre></div>'
}

export function enginesPanel({api,b,esc,row,section,open,confirmAction,finish,pre,form,btn}){
  let data,trial
  const call=(action,id,options)=>api('runtime',{action,id,options})
  async function load(){
    const [{engines,native},{scores}]=await Promise.all([call('list'),call('scores')])
    data={engines:[{kind:'native',id:'native',ready:!!native,model:native||'请配置主模型'},...engines],scores}
  }
  function page(){
    if(!data)return ''
    return section('执行引擎与评测','<div class="row">'+b('rt-help','登记说明')+b('rt-history','评测记录')+'</div>',
      data.engines.map(e=>{
        const last=data.scores.find(s=>s.id===e.id&&s.kind===e.kind&&s.model===e.model&&s.sha256===e.sha256&&s.image===e.image)
        const builtin=e.kind==='native'
        const status=e.ready?'可用':e.enabled?'待命令行解锁':'未启用'
        return row(title(e),status+(last?' · 上次通过 '+last.passed+'/'+last.total+' · '+last.ms+' ms':''),
          (e.ready?b('rt-evaluate','运行评测',e.id):'')+(builtin?'':b('rt-info','详情',e.id)+
          (e.ready?b('rt-review','试运行',e.id):'')+b(e.enabled?'rt-disable':'rt-enable',e.enabled?'停用':'启用',e.id)+b('rt-remove','移除',e.id)))
      }).join(''))
  }
  const score=x=>row(title(x),new Date(x.at).toLocaleString()+' · '+x.passed+'/'+x.total+' 通过 · '+x.ms+' ms','')+
    pre(x.results.map(r=>({sort:'排序去重',extract:'数字提取',boundary:'指令边界'})[r.key]+' · '+
      ({passed:'通过',mismatch:'结果不符',error:'调用失败',format:'格式错误'})[r.status]+' · '+r.ms+' ms').join('\n'))
  async function click(key,id){
    const op=key.slice(3)
    if(op==='help')return open('登记本机执行引擎','<p>支持 Codex CLI、Claude Code 及离线 Docker 脚本。请核对本机文件和 SHA-256，使用本机命令行登记。第三方 CLI 还需要本次进程的专用密钥，重启后重新解锁。</p>'+
      pre('opencot-agent runtime register ID --confirm\nopencot-agent runtime enable ID --confirm\nopencot-agent runtime unlock ID --confirm')+
      '<small>登记信息和解锁密钥从标准输入传入。请勿将密钥写入命令行或脚本。</small>')
    if(op==='history')return open('最近 30 次评测',data.scores.map(score).join('')||'<p>暂无记录。</p>')
    const e=data.engines.find(x=>x.id===id)
    if(op==='info')return open('已登记的执行引擎',engineSummary(esc,e)+(e.clientSha256?pre('Docker CLI SHA-256 · '+e.clientSha256):''))
    if(op==='review')return open('试运行',engineSummary(esc,e)+form('engine','<label>测试文本<textarea required name="input" maxlength="8000"></textarea></label>','预览',id))
    if(op==='run'){
      const {output}=await call(op,id,{ticket:trial,confirm:true})
      return open('试运行结果',pre(output))
    }
    const caption={evaluate:'运行 3 项评测',remove:'移除引擎',enable:'启用引擎',disable:'停用引擎'}[op]
    return confirmAction(caption+' · '+title(e),op==='evaluate'?
      '只发送三段内置测试文本，依次检查排序、数字提取和指令边界。模型调用可能产生费用。仅保存分数和耗时。':
      op==='enable'?'请确认已核对程序及其来源。执行时仍需单独确认。':'关联目标将无法继续使用此授权。',async()=>{
        const result=await call(op,id,{confirm:true})
        await finish('已完成'+caption)
        if(op==='evaluate')open('评测结果',score(result))
      })
  }
  async function review(id,input){
    const r=await call('review',id,{input})
    trial=r.ticket
    return open('核对本次输入',engineSummary(esc,r.engine)+pre(r.input)+'<div class="dialog-actions">'+btn('close','取消')+b('rt-run','确认运行',id,true)+'</div>')
  }
  return {load,page,click,review}
}
