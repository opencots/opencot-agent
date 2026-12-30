// SPDX-License-Identifier: MIT
import { compare } from './release.mjs'
import { compatible } from './runtime-catalog.mjs'

const modes = new Set(['recommended', 'stable', 'manual', 'pinned'])
export const follows = policy => policy === 'recommended' || policy === 'stable'

// v0.9.57 used "auto" solely for background network access. Never turn
// network checks on by migrating the default local follow behaviour.
export function settings(state, packaged) {
  const policy = modes.has(state.policy) ? state.policy :
    packaged ? state.follow !== false ? 'recommended' :
      state.last?.result === 'rolled-back' ? 'pinned' : 'manual' :
      state.auto ? 'recommended' : 'manual'
  return {policy, online: typeof state.online === 'boolean' ? state.online : state.auto === true}
}

// Keep the persisted legacy flags safe when an older launcher starts.
// The API presents both old automatic switches as aliases of the policy.
export function strategy(policy, online) {
  if (!modes.has(policy)) throw Error('不支持的升级策略。')
  return {policy, online, follow:follows(policy), auto:follows(policy) && online}
}

// An installation and a service repository may both have this release.
// Never pick a winner for two different signed builds with the same version.
export function mergeReleases(shared, local) {
  const unique = new Map(), conflicts = new Set()
  for (const ref of [...shared,...local]) {
    const entry = unique.get(ref.version)
    if (!entry) unique.set(ref.version,ref)
    else if (entry.digest !== ref.digest || entry.signature !== ref.signature) conflicts.add(ref.version)
  }
  for (const v of conflicts) unique.delete(v)
  return {releases:[...unique.values()].sort((a,b) => compare(b.version,a.version)), conflicts}
}

export function allowed(ref, current, active, embedded = false) {
  if (!ref || !embedded && !compatible(ref,current)) return false
  if (compare(ref.version,current) >= 0) return true
  // A manual downgrade must read the data as it exists *now*. It is never
  // allowed to restore a stale snapshot just to make an old binary start.
  if (active?.rollbackFloor && compare(ref.version,active.rollbackFloor) < 0) return false
  return (ref.schema ?? 1) === (active?.schema ?? 1)
}

export function choose(releases, policy) {
  return releases.find(ref => policy !== 'stable' || ref.channel !== 'dev')
}
