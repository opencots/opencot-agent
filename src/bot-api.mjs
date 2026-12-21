// Do not log URLs, response bodies or raw fetch errors. Bot API URLs contain
// the token and some error descriptions echo user-supplied data.
export class DeliveryError extends Error {
  constructor(message, state = 'uncertain', retryMs = 0) {
    super(message)
    this.state = state
    this.retryMs = retryMs
  }
}

const noConnection = new Set(['ENOTFOUND', 'EAI_AGAIN', 'ECONNREFUSED', 'ENETUNREACH',
  'EHOSTUNREACH', 'UND_ERR_CONNECT_TIMEOUT'])

export function botApi(token, transport = fetch) {
  if (!/^[1-9][0-9]*:[a-zA-Z0-9_-]+$/.test(token || '')) {
    throw new Error('Set OPENCOT_AGENT_TELEGRAM_TOKEN before starting the bound service.')
  }
  return async (method, payload, signal) => {
    const timeout = AbortSignal.timeout(method === 'getUpdates' ? 35000 : 15000)
    let response, body
    try {
      response = await transport('https://api.telegram.org/bot' + token + '/' + method, {
        method: 'POST', redirect: 'error', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload), signal: signal ? AbortSignal.any([signal, timeout]) : timeout,
      })
      body = await response.json()
    } catch (error) {
      const code = error.cause?.code
      throw new DeliveryError('Telegram network error', noConnection.has(code) ? 'queued' : 'uncertain')
    }
    if (response.ok && body?.ok === true) return body.result
    const code = Number(body?.error_code) || response.status
    const delay = Number(body?.parameters?.retry_after)
    if (code === 429) throw new DeliveryError('Telegram rate limit', 'queued',
      Number.isFinite(delay) ? delay * 1000 : 5000)
    const message = code === 409 ? 'Telegram polling conflict. Check webhook or other clients.'
      : code === 401 ? 'Telegram authentication failed.' : 'Telegram API error ' + code
    // A proxy 5xx does not prove that Telegram rejected the send.
    throw new DeliveryError(message, code >= 400 && code < 500 ? 'failed' : 'uncertain')
  }
}
