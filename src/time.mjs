const day = 86400000
export const localZone = () => Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC'

export function clock(zone = localZone()) {
  if (typeof zone !== 'string' || !zone || zone.length > 100) throw new Error('Invalid timezone.')
  let fmt
  try {
    fmt = new Intl.DateTimeFormat('en-GB', {
      timeZone: zone, year: 'numeric', month: '2-digit', day: '2-digit', hourCycle: 'h23',
      hour: '2-digit', minute: '2-digit', second: '2-digit',
    })
  } catch { throw new Error('Use an IANA timezone such as Asia/Shanghai.') }

  // The kernel evaluates cron in UTC. Encode the local fields as a UTC date.
  function wall(instant) {
    const p = Object.fromEntries(fmt.formatToParts(instant).map(x => [x.type, Number(x.value)]))
    return Date.UTC(p.year, p.month - 1, p.day, p.hour, p.minute, p.second)
  }
  function instant(target) {
    const candidates = []
    for (const sample of [target - 2 * day, target, target + 2 * day]) {
      const utc = target - (wall(sample) - sample)
      if (wall(utc) === target) candidates.push(utc)
    }
    // Skip gaps and take only the first occurrence of a repeated minute.
    return candidates.length ? Math.min(...candidates) : null
  }
  const display = now => new Date(wall(now)).toISOString().slice(0, 19).replace('T', ' ')
  return { wall, instant, display, zone: fmt.resolvedOptions().timeZone }
}

export function minute(value) {
  if (!/^([01]\d|2[0-3]):[0-5]\d$/.test(value)) throw new Error('Use a 24-hour HH:mm time.')
  const [hour, min] = value.split(':').map(Number)
  return hour * 60 + min
}

export function quietHours(value) {
  if (!value) return null
  const parts = value.split('-')
  if (parts.length !== 2 || parts[0] === parts[1]) throw new Error('Use --quiet HH:mm-HH:mm with different endpoints.')
  return parts.map(minute)
}

export function quietAt(range, now, zone) {
  if (!range) return false
  const [from, to] = range
  const local = Math.floor((clock(zone).wall(now) % day) / 60000)
  return from < to ? local >= from && local < to : local >= from || local < to
}

export function dailyAfter(now, time, zone) {
  const c = clock(zone)
  const target = Math.floor(c.wall(now) / day) * day + minute(time) * 60000
  for (let n = 0; n < 4; n++) {
    const next = c.instant(target + n * day)
    if (next != null && next > now) return next
  }
  throw new Error('No valid local time.')
}

export async function nextCron(core, spec, zone, after) {
  const c = clock(zone)
  let cursor = c.wall(after)
  for (let n = 0; n < 1500; n++) {
    const { next } = await core.call('schedule.next', { cron: spec, after: cursor })
    if (!Number.isSafeInteger(next) || next <= cursor) throw new Error('Invalid cron cursor.')
    const value = c.instant(next)
    if (value != null && value > after) return value
    cursor = next
  }
  throw new Error('No valid clock minute for this schedule.')
}

export function duration(text) {
  const match = /^([1-9]\d{0,7})([smhd])$/.exec(text)
  const ms = match && Number(match[1]) * ({ s: 1000, m: 60000, h: 3600000, d: day })[match[2]]
  if (!ms || ms < 5000 || ms > 366 * day) throw new Error('Use --every 5s to 366d, e.g. 30m.')
  return ms
}

export function timestamp(text, now) {
  if (!/^\d{4}-\d\d-\d\dT([01]\d|2[0-3]):[0-5]\d(:[0-5]\d(\.\d{1,3})?)?(Z|[+-]\d\d:\d\d)$/.test(text)
    || !(Date.parse(text) > now) || new Date(text.slice(0, 10)).toISOString().slice(0, 10) !== text.slice(0, 10)) {
    throw new Error('Use a future ISO timestamp with Z or an explicit offset.')
  }
  return Date.parse(text)
}

export async function advance(core, task, now) {
  const next = task.every
    ? task.next + (1 + Math.floor((now - task.next) / task.every)) * task.every
    : task.cron ? await nextCron(core, task.cron, task.zone, now) : null
  const late = now - task.next >= Math.min(task.every || 60000, 60000)
  return { next, skip: late && task.missed === 'skip', late }
}
