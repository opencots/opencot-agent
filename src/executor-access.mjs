// SPDX-License-Identifier: MIT
// Only the owner's local IPC can attach a worker or issue a window grant.
// Persist a per-UID opt-out, never a window, screenshot, ticket or phone grant.
import {ensure} from './work-files.mjs'
import {PhoneComputer} from './phone-computer.mjs'

export class ExecutorAccess {
  constructor(pc,uid,windows=process.platform==='win32'){
    this.pc=pc
    this.uid=uid
    // A transport reconnect is distinct from an owner's explicit revocation.
    this.revocations=0
    this.supported=!!uid&&windows
    this.phone=new PhoneComputer(pc,uid)
    pc.db.exec('CREATE TABLE IF NOT EXISTS executor_settings(uid TEXT PRIMARY KEY,enabled INTEGER NOT NULL)')
    pc.db.exec('CREATE TABLE IF NOT EXISTS executor_revocations(uid TEXT PRIMARY KEY,version INTEGER NOT NULL)')
    if(uid)this.revocations=pc.db.prepare('SELECT version FROM executor_revocations WHERE uid=?').get(uid)?.version??0
  }
  get enabled(){
    return this.supported&&this.pc.db.prepare('SELECT enabled FROM executor_settings WHERE uid=?').get(this.uid)?.enabled!==0
  }
  get online(){return this.pc.executorConnected===true}
  discover(){
    return {agentUid:this.uid,enabled:this.enabled,connected:!!this.pc.runtime.connection,codexObserver:1,projectSuite:1,terminalObserver:1}
  }
  attach(uid,observerVersion,suiteVersion,terminalObserver){
    const pc=this.pc
    ensure(this.enabled&&uid===this.uid&&!pc.runtime.connection&&!pc.active&&!pc.current&&!pc.lock,'用户执行器不可用或实例已变更。')
    const relay=pc.attachExecutor()
    relay.codexObserver=observerVersion===1
    relay.projectSuite=suiteVersion===1
    if(typeof terminalObserver==='string'&&/^[a-f0-9]{64}$/.test(terminalObserver))relay.terminalObserver=terminalObserver
    return {id:relay.id,agentUid:this.uid}
  }
  toggle(enabled){
    ensure(this.supported,'请使用 Windows 本机用户会话。')
    this.pc.db.prepare('INSERT OR REPLACE INTO executor_settings VALUES(?,?)').run(this.uid,Number(enabled))
    if(!enabled){
      this.revocations++
      this.pc.db.prepare('INSERT OR REPLACE INTO executor_revocations VALUES(?,?)').run(this.uid,this.revocations)
      this.phone.revoke()
      this.pc.detachExecutor()
    }
  }
  list(){
    const data=this.pc.list()
    if(this.supported)data.executor={enabled:this.enabled,online:data.executorConnected===true,phone:this.phone.view()}
    return data
  }
  command(core,action,id,o={}){
    if(action==='list')return this.list()
    if(action==='executor-enable'||action==='executor-disable'){
      ensure(o.confirm===true,'请确认用户执行器设置。')
      this.toggle(action==='executor-enable')
      return this.list()
    }
    if(action==='grant-phone'){
      ensure(this.enabled&&this.online,'请先连接用户执行器。')
      this.phone.grant(o)
      return this.list()
    }
    if(action==='revoke-phone'){
      ensure(o.confirm===true&&id&&id===this.phone.view()?.id,'此授权已失效。')
      this.phone.revoke()
      return this.list()
    }
    if(action==='disconnect'&&this.online){
      ensure(o.confirm===true&&!id,'请确认断开此实例的用户执行器。')
      this.toggle(false)
      return this.list()
    }
    if(action==='stop'||(o.confirm===true&&(['start','resume'].includes(action)||
      (action==='cancel'&&id&&id===this.phone.active?.run))))this.phone.revoke()
    return this.pc.command(core,action,id,o)
  }
  close(){this.phone.revoke()}
}
