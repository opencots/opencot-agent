// SPDX-License-Identifier: MIT
import {inspect} from './plugin-bundle.mjs'
import {examples} from './plugin-examples.mjs'

const requireInput=(ok,msg='请使用 github:owner/repo[/目录][@版本] 或导入签名 JSON。')=>{if(!ok)throw Error(msg)}
export const catalog=examples.map(({ref,bundle})=>{
  const item=inspect(bundle)
  return {...item,ref,offline:'builtin:'+item.id}
})

export function parseRef(ref){
  requireInput(typeof ref==='string'&&ref.length<=300)
  const match=/^github:([a-z0-9][a-z0-9-]{0,38})\/([a-z0-9][a-z0-9_.-]{0,99})((?:\/[a-z0-9][a-z0-9_.-]{0,63}){0,5})(?:@([a-z0-9][a-z0-9_.-]{0,99}))?$/i.exec(ref)
  requireInput(match)
  const [,owner,name,folder,rev='HEAD']=match
  const repository=(owner+'/'+name).toLowerCase()
  return {repository,folder,rev,base:'github:'+repository+folder}
}

async function readURL(fetcher,url,accept,signal,max){
  let response
  try{
    response=await fetcher(url,{headers:{Accept:accept},signal,redirect:'error',credentials:'omit'})
  }catch{throw Error('无法连接 GitHub，请检查网络或导入离线签名包。')}
  requireInput(response.ok&&response.body,'GitHub 返回错误，请检查仓库、版本、目录和访问限额。')
  let size=0
  const chunks=[]
  for await(const chunk of response.body){
    size+=chunk.length
    requireInput(size<=max,'插件响应过大。')
    chunks.push(chunk)
  }
  return new TextDecoder('utf8',{fatal:true}).decode(Buffer.concat(chunks))
}

export async function loadPackage(options,fetcher=fetch,signal=AbortSignal.timeout(15000)){
  let {ref,bundle}=options
  requireInput(!!ref!==!!bundle)
  if(bundle){
    requireInput(Buffer.byteLength(JSON.stringify(bundle))<=65536,'插件包超过 64 KiB。')
    const {digest}=inspect(bundle)
    return {bundle,ref:'offline:'+digest,source:'offline'}
  }
  if(typeof ref==='string'&&ref.startsWith('builtin:')){
    const idx=catalog.findIndex(p=>p.offline===ref)
    requireInput(idx>=0,'未找到内置签名示例。')
    return {bundle:examples[idx].bundle,ref,source:ref}
  }
  const {repository,folder,rev,base}=parseRef(ref)
  let commit=rev
  if(!/^[a-f0-9]{40}$/i.test(commit)){
    const raw=await readURL(fetcher,'https://api.github.com/repos/'+repository+'/commits/'+rev,
      'application/vnd.github.sha',signal,1048576)
    commit=raw.trim()
    if(commit.startsWith('{'))commit=JSON.parse(raw).sha
  }
  requireInput(typeof commit==='string'&&/^[a-f0-9]{40}$/i.test(commit),'GitHub 返回的提交编号无效。')
  commit=commit.toLowerCase()
  const raw=await readURL(fetcher,'https://raw.githubusercontent.com/'+repository+'/'+commit+folder+'/opencot.plugin.json',
    'application/json',signal,65536)
  try{bundle=JSON.parse(raw)}catch{throw Error('插件包不是有效的 JSON。')}
  requireInput(inspect(bundle).repository===repository,'签名内的仓库与下载源不符。')
  return {bundle,ref:base+'@'+commit,source:ref}
}
