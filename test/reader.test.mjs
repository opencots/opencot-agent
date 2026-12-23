// SPDX-License-Identifier: MIT
import assert from 'node:assert/strict'
import test from 'node:test'
import {markdown,replyHTML} from '../src/web/reader.js'
import {readFileSync} from 'node:fs'
test('GFM, incomplete streams and untrusted links stay within the shared reader',()=>{
  const input='## 项目\n\n- [x] **中文🐜**\n- [ ] 复查\n\n> ~~待办~~\n\n`src/main.js:8` [文档](guide.md#L24) README.md\n\n```js\nconst n = 1\n```'
  assert.match(markdown('第一行\n第二行'),/<br>/)
  const html=markdown(input,true)
  for(const value of ['<h2>','<strong>中文🐜','<blockquote>','<del>','type="checkbox"','hljs-keyword','data-source="src/main.js:8"','data-source="guide.md#L24"','data-source="README.md"'])assert.ok(html.includes(value),value)
  assert.doesNotMatch(markdown(input),/data-source/)
  const bad='<svg onload="x"><script>x</script>\n\n[a](javascript:alert) ![a](https://a.invalid) [c](file:///tmp) [d](https://name:pass@example.invalid/) <iframe>'
  assert.doesNotMatch(markdown(bad,true),/<(?:svg|iframe|img|script|a )|data-external|data-source/)
  const long=input+'\n\n段落\n'.repeat(500)
  assert.match(replyHTML(long),/data-rd-fold/)
  assert.doesNotMatch(replyHTML(long+'\n```js\nlet partial',{streaming:true}),/data-rd-fold/)
  assert.match(markdown('x'.repeat(100001)),/rd-plain/)
})
test('local receipt projections match the plugin SDK',{skip:!process.env.OPENCOT_TEST_CHANNEL_SDK},()=>{
  assert.equal(readFileSync(new URL('../src/reader-contract.mjs',import.meta.url),'utf8'),readFileSync(process.env.OPENCOT_TEST_CHANNEL_SDK+'/lib/reader-contract.mjs','utf8'))
})
