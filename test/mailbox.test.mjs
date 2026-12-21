import test from 'node:test'
import assert from 'node:assert/strict'
import { DatabaseSync } from 'node:sqlite'
import { Mailbox } from '../src/mailbox.mjs'
import { botApi } from '../src/bot-api.mjs'

const owner = { id: 'a', ownerId: 42 }
const auth = { authorized: true, sessionId: 's', runId: 'a-1' }
const msg = { message_id: 1, text: 'test' }

test('the update cursor and accepted message commit together, with duplicate suppression', t => {
  const db = new DatabaseSync(':memory:')
  t.after(() => db.close())
  const box = new Mailbox(db, owner)
  box.receive(1, null, null)
  db.exec("CREATE TRIGGER reject_insert BEFORE INSERT ON inbox BEGIN SELECT RAISE(ABORT, 'full'); END")
  assert.throws(() => box.receive(2, msg, auth), /full/)
  assert.equal(box.offset(), 2)
  db.exec('DROP TRIGGER reject_insert')
  box.receive(2, msg, auth)
  box.receive(3, msg, auth)
  assert.equal(box.stats().incoming, 1)
  assert.equal(box.offset(), 4)
  const input = box.next()
  box.finish(input, 'a'.repeat(3899) + '😃end')
  box.finish(input, 'duplicate')
  assert.equal(box.stats().outgoing, 2)
  const first = box.take()
  box.delivered(first, 90)
  assert.equal(box.take().body, '😃end')
  const reloaded = new Mailbox(db, owner)
  assert.equal(reloaded.stats().review[0].state, 'uncertain')
  assert.equal(reloaded.take(), undefined)
  const other = new Mailbox(db, { id: 'b', ownerId: 72 })
  assert.equal(other.offset(), undefined)
  assert.equal(other.stats().review.length, 0)
  assert.throws(() => other.retry(reloaded.stats().review[0].id), /No retryable/)
  assert.equal(other.next(), undefined)
})

test('API rate limit is respected and errors never include the token', async () => {
  const secret = '100:token_for_testing'
  const api = botApi(secret, async () => Response.json({
    ok: false, error_code: 429, description: secret, parameters: { retry_after: 15 },
  }, { status: 429 }))
  await assert.rejects(api('sendMessage', {}), e =>
    e.state === 'queued' && e.retryMs === 15000 && !e.message.includes(secret))
  const errorApi = botApi(secret, async url => { throw new Error(url) })
  await assert.rejects(errorApi('sendMessage', {}), e =>
    e.state === 'uncertain' && !e.message.includes(secret))
})
