import test from 'node:test'
import assert from 'node:assert/strict'
import { answer, chat } from '../src/core.mjs'

test('use only the requested run and prefer the final answer across replay pages', async () => {
  const event = (runId, text, answerRound) => ({ type: 'assistant.completed', runId, payload: { text, answerRound } })
  const pages = [
    { events: [event('A', 'working'), event('B', 'wrong', true)], has_more: true, next_cursor: 15 },
    { events: [event('A', 'right', true), event('A', 'extra'), event('B', 'wrong', true)] },
  ]
  const api = { call: async (method, { afterSeq }) => {
    assert.equal(method, 'event.replay')
    assert.equal(afterSeq, pages.length === 2 ? 0 : 15)
    return pages.shift()
  } }
  assert.equal(await answer(api, 's', 'A'), 'right')
})

test('cancel a run that needs approval instead of granting it', async () => {
  const methods = []
  const api = { config: {}, call: async method => {
    methods.push(method)
    if (method === 'tool.catalog') return { groups: [] }
    if (method === 'run.start') return { id: 'a' }
    if (method === 'run.status') return { status: 'waiting_approval' }
  } }
  await assert.rejects(chat(api, 'main', 'test'), /waiting_approval/)
  assert.equal(methods.at(-1), 'run.cancel')
  assert.ok(!methods.includes('permission.decide'))
})
