// SPDX-License-Identifier: MIT
// Group *visible* lessons in one authorised expert scope. The result is a
// projection, never a rewrite of evidence, receipt IDs or model responses.
// Callers must filter for the current grants and workspace before grouping.
const normalize=s=>s.normalize('NFKC').toLowerCase().replace(/\s+/gu,' ').trim().replace(/[.!。！]+$/u,'')
const label=/^(?:专家复盘|专家观察|验证建议)\(待核实\)\s*·\s*/u
const filler=/后续|确认|回答|说明|检查|核对|验证|信息|及其|适用|(?:[的与把和将请]|时(?=[,。]))|\b(?:the|a|an|for|of|is|in|on|to|and|that|it|with|please|check|verify|confirm|ensure)\b/gu

// Han bigrams work without a topic dictionary or language-specific word
// segmenter. Count each anchor once, even in a repeated template.
function terms(text){
  const words=new Set()
  for(const [word] of text.replace(filler,' ').matchAll(/\p{Script=Han}+|(?:(?!\p{Script=Han})[\p{L}\p{M}\p{N}])+/gu)){
    if(/\p{Script=Han}/u.test(word)){
      const chars=Array.from(word)
      for(let i=1;i<chars.length;i++)words.add(chars[i-1]+chars[i])
    }else if(word.length>=2)words.add(word)
  }
  return words
}

function overlap(a,b){
  if(a.size>b.size)return overlap(b,a)
  const shared=[]
  for(const term of a)if(b.has(term))shared.push(term)
  return {shared,score:shared.length?2*shared.length/(a.size+b.size):0}
}

// A suggested duplicate is only a hint. Refuse changes to factual or
// conditional qualifiers even for identical summaries of different sources.
const quantities=/[<>≤≥=≠±]+|[a-z]*[+\-−]?\d+(?:[.:/]\d+)*(?:\s*(?:[a-z]+|°[cf]?|%|个月|分钟|小时|年|月|日|天|时|分|秒|次|元|米|克))?|[零〇一二两三四五六七八九十百千万亿半]+(?:个月|分钟|小时|年|月|日|天|时|分|秒|次|元|米|克)|\b(?:one|two|three|four|five|six|seven|eight|nine|ten)\b/gu
const times=/(?:周|星期)[一二三四五六日天]|上午|下午|凌晨|中午|晚上|早上|工作日|周末|今天|明天|昨天|春季|夏季|秋季|冬季|\b(?:am|pm|today|tomorrow|yesterday|monday|tuesday|wednesday|thursday|friday|saturday|sunday|weekends?|weekdays?|morning|evening|afternoon|night|spring|summer|fall|autumn|winter)\b/gu
const negative=/不|未|无|没|勿|别|禁止|严禁|拒绝|切忌|切勿|无法|允许|必须|可能|(?<![,。])避免|\b(?:no|not|never|none|neither|without|cannot|\w+n['’]t|avoid|deny|allow|require[sd]?|forbid\w*|must|may|might|always)\b/gu
const direction=/至少|至多|超过|高于|低于|大于|小于|以上|以下|增加|减少|启用|禁用|开启|关闭|升高|降低|成功|失败|\b(?:more|less|above|below|over|under|increase|decrease|enable\w*|disable\w*|open|closed?|on|off|success|failure)\b/gu
const conditional=/如果|若|除非|仅|只有|当(?=.+时$)|一旦|否则|之前|之后|以前|以后|前提下|的情况下|先(?=.+再)|\b(?:if|when|unless|only|except|until|before|after|during|without|within|first|then)\b/u
const guards=s=>JSON.stringify([s.match(quantities),s.match(times),s.match(negative),s.match(direction),
  s.split(/[,。;.!?]/u).filter(part=>conditional.test(part))])

function describe(row){
  if(!row||row.type!==undefined&&row.type!=='lesson')return
  const {summary,topic='',text:quote=row.quote??''}=row
  if([summary,quote,topic].some(t=>typeof t!=='string'||t.length>2048))return
  const body=normalize(summary),plain=body.replace(label,'')
  if(!/[\p{L}\p{N}]/u.test(plain))return
  const evidence=normalize(quote)
  const subject=normalize(topic)
  return {row,plain,topic:subject,evidence,words:terms(plain),anchors:terms(evidence),
    limits:JSON.stringify([body.slice(0,body.length-plain.length),guards(plain),guards(evidence)]),
    signature:JSON.stringify([plain,evidence,subject])}
}

// Reject slot substitutions ("store the sample in a red box" / "... blue
// box"). A long shared prefix can otherwise dominate both similarity scores.
function substitution(a,b){
  if(a===b)return false
  // A trailing caution can explain a check. Never fold it into the
  // opposite advice merely because the rest of the sentence is shared.
  for(const [x,y] of [[a,b],[b,a]]){
    for(const [,action] of x.matchAll(/[,。]避免([^,。;!?]+)/gu)){
      if(y.includes(action)&&!y.includes('避免'+action))return true
    }
  }
  let i=0,j=0
  const end=Math.min(a.length,b.length)
  while(i<end&&a[i]===b[i])i++
  while(i+j<end&&a.at(-1-j)===b.at(-1-j))j++
  const left=a.slice(i,a.length-j),right=b.slice(i,b.length-j)
  if(!left||!right)return false
  if(i+j>=end*.5&&[left,right].every(s=>/^[\p{L}\p{M}\p{N}_-]+$/u.test(s.trim())))return true
  // "A precedes B" vs "B precedes A" has identical bag-of-words scores.
  const split=s=>s.match(/\p{Script=Han}|(?:(?!\p{Script=Han})[\p{L}\p{M}\p{N}])+/gu)??[]
  const x=split(left),y=split(right)
  return x.length>=2&&x.length===y.length&&x[0]!==x.at(-1)&&x[0]===y.at(-1)&&
    y[0]===x.at(-1)&&x.slice(1,-1).every((v,k)=>v===y[k+1])
}

// Contiguous, overlapping bigrams from one shared heading contribute a
// single anchor. Otherwise a repeated title can mask unrelated actions.
function independent(shared,a,b){
  const extra=shared.filter(t=>!a.topic.includes(t))
  let n=0
  for(const term of extra){
    if(/^\p{Script=Han}{2}$/u.test(term)&&extra.some(previous=>{
      if(previous===term||!previous.endsWith(term[0]))return false
      const sequence=previous+term[1]
      return a.plain.includes(sequence)&&b.plain.includes(sequence)
    }))continue
    if(++n>=3)return true
  }
  return false
}

// Very different vocabulary needs unusually strong grounding: one specific
// statement, no extra clauses, and each paraphrase independently anchored
// to its words. A model suggestion is still required in this case.
function grounded(item){
  if(item.anchors.size<5||/[,。;!?]|\.\s/u.test(item.evidence))return false
  return overlap(item.words,item.anchors).shared.filter(t=>!item.topic.includes(t)).length>=2
}

const ask=Symbol('requires a proposal')
function match(a,b){
  if(!a||!b||a.row.scope!==b.row.scope||a.row.kind!==b.row.kind||
    a.limits!==b.limits||!!a.evidence!==!!b.evidence)return false
  const sameText=a.plain===b.plain
  const sameQuote=a.evidence&&a.evidence===b.evidence
  const {shared,score}=overlap(a.words,b.words)
  if(!sameText&&!sameQuote&&shared.length<2)return false
  if(!sameText&&substitution(a.plain,b.plain)||!sameQuote&&substitution(a.evidence,b.evidence))return false
  const commonSpan=a.evidence&&b.evidence&&(a.evidence.includes(b.evidence)||b.evidence.includes(a.evidence))
  const evidence=sameQuote||commonSpan&&Math.min(a.anchors.size,b.anchors.size)>=3?1:
    overlap(a.anchors,b.anchors).score
  if(a.evidence&&evidence<.35)return false
  if(sameText)return true
  if(shared.length>=3&&score>=.85&&(!a.evidence||evidence>=.65))return true
  // Two paraphrases of the same verified span need several independent
  // anchors beyond a quoted title. A shared document alone is insufficient.
  if(commonSpan&&evidence===1&&a.topic&&a.topic===b.topic&&score>=.26&&independent(shared,a,b))return true
  if(shared.length>=2&&score>=.35)return ask
  if(sameQuote&&(!a.topic||!b.topic||a.topic===b.topic)&&grounded(a)&&grounded(b))return ask
  return false
}

export function sameExpertLesson(a,b,{proposed=false}={}){
  const result=match(describe(a),describe(b))
  return result===true||result===ask&&proposed===true
}

export function groupExpertLessons(rows,{proposed}={}){
  // Candidate index on the first member of each group. Complete-link checks
  // prevent a chain of overlapping suggestions from bridging distinct facts.
  const groups=[],partitions=new Map()
  for(const row of rows){
    const item=describe(row)
    if(!item){groups.push({rows:[row]});continue}
    if(!partitions.has(item.limits))partitions.set(item.limits,new Map())
    const index=partitions.get(item.limits)
    const keys=[...item.words,'='+item.plain],candidates=new Set()
    if(proposed&&item.evidence)keys.push('#'+item.evidence)
    for(const key of keys)for(const group of index.get(key)??[])candidates.add(group)
    let found
    for(const group of candidates){
      if(found&&found.order<group.order)continue
      // One local comparison per identical set of features. Model hints
      // are per receipt and must be checked against each original row.
      let accepts=true
      for(const {example,originals} of group.members.values()){
        const result=match(example,item)
        if(result===true)continue
        if(result===ask&&typeof proposed==='function'&&originals.every(e=>proposed(e,row)===true))continue
        accepts=false
        break
      }
      if(accepts)found=group
    }
    if(!found){
      found={rows:[],members:new Map(),order:groups.length}
      groups.push(found)
      for(const key of keys){
        if(!index.has(key))index.set(key,[])
        index.get(key).push(found)
      }
    }
    if(!found.members.has(item.signature))found.members.set(item.signature,{example:item,originals:[]})
    found.members.get(item.signature).originals.push(row)
    found.rows.push(row)
  }
  return groups.map(group=>group.rows)
}
