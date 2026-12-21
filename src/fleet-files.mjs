// SPDX-License-Identifier: MIT
import {ensure,snapshot} from './work-files.mjs'
import {digest} from './plugin-store.mjs'
import {readMaterials} from './goal-files.mjs'

const limit=2*1024*1024
const magic={xlsx:'504b0304',pdf:'255044462d',png:'89504e470d0a1a0a',jpg:'ffd8ff',jpeg:'ffd8ff'}
const bad='请检查成果文件的内容、路径和大小（上限 2 MiB）。'
export function fileType(name){
  ensure(typeof name==='string'&&/^[\p{L}\p{N}_ -]{1,90}\.(?:xlsx|pdf|png|jpg|jpeg|csv|md|txt|json)$/iu.test(name),bad)
  return name.split('.').pop().toLowerCase()
}
export function checkAttachment(item){
  const {name,data,sha256}=item
  const ext=fileType(name)
  ensure(typeof data==='string'&&data.length<=Math.ceil(limit/3)*4,bad)
  const bytes=Buffer.from(data,'base64')
  ensure(bytes.length&&bytes.length<=limit&&bytes.toString('base64')===data&&digest(bytes)===sha256,bad)
  if(magic[ext])ensure(bytes.subarray(0,12).toString('hex').startsWith(magic[ext]),bad)
  else ensure(!bytes.includes(0)&&Buffer.from(bytes.toString()).equals(bytes),bad)
  return {name,data,sha256,size:bytes.length}
}
export function collect(root,path){
  const name=path.split(/[\\/]/).at(-1)
  const checked=magic[fileType(name)]?null:readMaterials(root,[{path}])[0]
  const {bytes,digest:sha256}=snapshot(root,path,false,true)
  if(checked)ensure(checked.sha256===sha256,bad)
  return checkAttachment({name,sha256,data:bytes.toString('base64')})
}
