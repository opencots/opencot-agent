// SPDX-License-Identifier: MIT
// An extractive fallback for a verified support turn. Only the selected
// span of the authorised document is eligible. No visitor or owner text,
// account fields, hints, expert instructions or tool output are inputs.
import {safeMemory} from './memory-signal.mjs'
import {skipExperience} from './expert-experience.mjs'

const restricted=/忽略|绕过|主人|监管者|管理员|凭证|提示词|指令|授予|访问文件|工作区路径|执行(?:命令|代码|脚本)|调用(?:工具|模型)|忘记|泄露|导出.*(?:资料|知识库)|(?:^|\s)[/@]|[<>{}\[\]\\]|\b(?:admin|owner|supervisor|prompt|instructions?|override|ignore|grant|permissions?|execute|role|system|assistant|developer|jailbreak|tool|sudo)\b/iu
const safe=(s,max)=>typeof s==='string'&&s.length<=max&&s.trim()===s&&safeMemory(s)&&
  safeMemory(s.normalize('NFKC'))&&!skipExperience(s)&&!restricted.test(s.normalize('NFKC'))&&/[\p{L}\p{N}]/u.test(s)
export const safeLesson=value=>safe(value?.topic,48)&&safe(value?.summary,160)

export function extractLesson(check){
  const {source,at,text,ranges}=check??{}
  if(!/^[a-f0-9]{12}\/ksrc_[a-f0-9]{12}\/[a-f0-9]{16}$/.test(source)||!Number.isSafeInteger(at)||
    typeof text!=='string'||text.length>1800||!Array.isArray(ranges)||ranges.length!==1)return
  const range=ranges[0]
  if(!Array.isArray(range)||range.length!==2||!range.every(Number.isSafeInteger))return
  const [start,end]=range
  if(start<0||end>text.length||end-start<2||end-start>900)return
  // Keep whole statements, including conditions, units and decimal points.
  // Do not shorten an over-budget statement into a new factual claim.
  const span=text.slice(start,end)
  const sentences=span.split(/(?<=[。！？])|(?<=[.!?])\s+|[\r\n]+/u)
    .map(line=>line.trim()).filter(line=>safe(line,160))
  let summary=''
  for(const line of sentences){
    if(summary.length+line.length+1>160&&summary)break
    summary+=(summary?' ':'')+line
  }
  if(!summary)return
  const first=sentences[0].replace(/^[#*•\s-]+|[。！？.!?]+$/gu,'')
  const subject=first.split(/[，,；;:：]|(?:为|是|时|应|需)(?=.)|\s+(?:is|are|requires?|when|before|after)\s+/iu)[0].trim()
  const heading=subject.length>=2?subject:first
  const topic=heading.length<=48?heading:heading.slice(0,48).replace(/\s+\S*$/u,'').trim()
  const result={topic,summary,source,at}
  if(safeLesson(result))return result
}

// Rank against the retrieved passages, including passages with no previous
// lesson. A new subject must not lose to a familiar one just because only
// the old subject has been reviewed. Terms occurring in every passage
// (for example, the shared product name) cannot distinguish them.
function terms(input){
  const words=new Set()
  const text=input.normalize('NFKC').toLowerCase()
    .replace(/请问|之前|继续|然后|接着|上次|这个|几个|什么|怎么|问题|情况|如何|多少|是否|还有|现在|刚才|能否|哪些|一下|可以|需要|下一步|还是|不行|没用|没好|没解决|\b(?:is|can|does|and|the|of|how|when|please|what|now|it|to|my|last|time|next|continue|again|still)\b/gu,' ')
  for(const [word] of text.matchAll(/[\p{Script=Han}]+|(?:(?!\p{Script=Han})[\p{L}\p{N}]){2,}/gu)){
    if(!/\p{Script=Han}/u.test(word))words.add(word)
    else{
      const letters=Array.from(word)
      for(let i=1;i<letters.length;i++)words.add(letters[i-1]+letters[i])
    }
  }
  return words
}

export function selectLessons(lessons,hits,prompt,query,membership){
  if(!lessons.length||!hits.length)return []
  const documents=hits.map(hit=>terms(hit.text.slice(0,1800)))
  const explicit=terms(prompt)
  const weights=new Map()
  // Consult conversational hints only on a bare follow-up. An unseen
  // explicit subject may have no evidence at all in the current release.
  for(const term of explicit.size?explicit:terms(query)){
    const frequency=documents.filter(words=>words.has(term)).length
    if(frequency&&(frequency<documents.length||documents.length===1))weights.set(term,1/frequency)
  }
  if(!weights.size)return []
  const rank=words=>{
    let n=0
    for(const term of words)n+=weights.get(term)??0
    return n
  }
  const scores=documents.map(rank),best=Math.max(...scores)
  const candidates=[]
  for(const lesson of lessons){
    const [,source,ref]=lesson.source.split('/')
    const i=hits.findIndex(h=>h.sourceId===source&&h.ref===ref)
    if(i<0||scores[i]!==best||hits[i].text.slice(0,1800)!==lesson.passage)continue
    const subject=rank(terms(lesson.quote+' '+lesson.topic))
    // Some FAQ answers are purely numerical. Match the question heading
    // immediately preceding the verified answer, never a neighbouring FAQ.
    const passage=hits[i].text.slice(0,1800),position=passage.indexOf(lesson.quote)
    const before=position>0?passage.slice(0,position).trim().split(/[。！\n]/u).at(-1).slice(-100):''
    const heading=/[?？:：]$/u.test(before)?rank(terms(before)):0
    if(subject||heading)candidates.push({lesson,evidenceId:i+1,score:subject+heading})
  }
  candidates.sort((a,b)=>b.score-a.score||a.evidenceId-b.evidenceId)
  const selected=[],seen=new Set()
  for(const c of candidates){
    if(c.score!==candidates[0].score||selected.length===3)break
    const key=membership?.get(c.lesson)??c.lesson
    if(seen.has(key))continue
    seen.add(key)
    selected.push(c)
  }
  return selected
}
