// SPDX-License-Identifier: MIT
// Shared by the local browser and the service. Input is always a snapshot,
// never a local path, browser URL or authorization to run a tool.
export const defaultPrompt='请阅读并概括所附文件的主要内容。'
export const mediaTypes={
  "pdf": "application/pdf",
  "doc": "application/msword",
  "docx": "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
  "xls": "application/vnd.ms-excel",
  "xlsx": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
  "ppt": "application/vnd.ms-powerpoint",
  "pptx": "application/vnd.openxmlformats-officedocument.presentationml.presentation",
  "mp4": "video/mp4",
  "wav": "audio/wav",
  "mp3": "audio/mpeg",
  "m4a": "audio/mp4",
  "ogg": "audio/ogg"
}
export const supported='最多 6 个，二进制合计 10 MiB，支持 PDF、Office、MP4、WAV、MP3、M4A、Ogg。文本合计 32 KiB，图片每张 8 MiB 以内，超过 1 MiB 会压缩。'
const text='txt md markdown csv tsv json jsonl log yaml yml xml toml ini sql js jsx ts tsx mjs cjs py rs go java kt cs c h cpp hpp rb php css html sh ps1 bat vue swift r'.split(' ')
const types=new Map(text.map(ext=>[ext,ext==='md'||ext==='markdown'?'text/markdown':'text/plain']))
for(const [ext,type] of Object.entries({png:'image/png',jpg:'image/jpeg',jpeg:'image/jpeg',webp:'image/webp'}))types.set(ext,type)
for(const [ext,type] of Object.entries(mediaTypes))types.set(ext,type)
export function modality(type){
  return type.startsWith('application/')?'document':type.split('/')[0]
}
export function requiredInputs(files){
  return [...new Set(files.map(file=>modality(file.type)).filter(t=>t!=='text'))]
}
export function recommend(model,files){
  const needs=requiredInputs(files)
  const accepts=s=>s&&needs.every(t=>s.inputs?.includes(t))
  if(!needs.length||!model||(!model.unavailable&&accepts(model)))return null
  const options=model.choices.filter(accepts)
  const target=options.find(s=>['account','desktop'].includes(s.kind)&&s.model==='gpt-6.3-astra')??options[0]
  const label=needs.map(t=>({video:'视频',audio:'音频',document:'文档',image:'图片'})[t]).join('、')
  return {target,reason:'当前模型无法接收'+label+'。'+(target?'可只切换当前会话，保留附件。':'请检查账号登录和平台模型能力。')}
}
export function verifyMedia(type,bytes){
  const ext=Object.keys(mediaTypes).find(key=>mediaTypes[key]===type)
  const header=String.fromCharCode(...bytes.subarray(0,16))
  const valid=ext==='pdf'?header.startsWith('%PDF-'):
    ['docx','xlsx','pptx'].includes(ext)?header.startsWith('PK\x03\x04'):
    ['doc','xls','ppt'].includes(ext)?header.startsWith('\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1'):
    ext==='wav'?header.startsWith('RIFF')&&header.slice(8,12)==='WAVE':
    ext==='mp3'?header.startsWith('ID3')||bytes[0]===255&&(bytes[1]&224)===224:
    ext==='ogg'?header.startsWith('OggS'):
    ['mp4','m4a'].includes(ext)&&bytes.length>=12&&header.slice(4,8)==='ftyp'
  if(!valid)throw Error('文件内容和扩展名不符，请重新选择。')
}
export const accept=Array.from(types.keys(),ext=>'.'+ext).join(',')
export function fileType(name){
  if(typeof name!=='string'||!name.includes('.')||name.length>120||/[\\/:*?"<>|\x00-\x1f\u202a-\u202e\u2066-\u2069]/u.test(name))
    throw Error('请保留文件扩展名，缩短文件名并去掉路径和特殊字符。')
  const type=types.get(name.toLowerCase().split('.').at(-1))
  if(!type)throw Error('不支持此格式。'+supported)
  return type
}
export function containsFiles(transfer){
  return !!transfer&&(transfer.files?.length>0||Array.from(transfer.types||[]).includes('Files')||
    Array.from(transfer.items||[]).some(item=>item.kind==='file'))
}
// Copy synchronously. Browsers clear the drag data store after dispatch.
export function transferredFiles(transfer){
  const items=Array.from(transfer.items||[]).filter(item=>item.kind==='file')
  if(items.some(item=>item.webkitGetAsEntry?.()?.isDirectory))throw Error('暂不支持文件夹，请选择其中的文件。')
  const files=Array.from(transfer.files||[])
  const list=files.length>=items.length?files:items.map(item=>item.getAsFile())
  if(!list.length||list.some(f=>!f))throw Error('无法读取文件，请用「添加附件」重新选择。')
  return list.map((file,i)=>{
    if(file.name?.includes('.'))return file
    const ext=({'image/png':'png','image/jpeg':'jpg','image/webp':'webp','text/plain':'txt','video/mp4':'mp4','audio/mpeg':'mp3','audio/wav':'wav','audio/mp4':'m4a','audio/ogg':'ogg','application/pdf':'pdf'})[file.type]
    return ext?new File([file],'粘贴-'+(i+1)+'.'+ext,{type:file.type}):file
  })
}
