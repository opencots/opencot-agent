// SPDX-License-Identifier: MIT
// A pinned older service did not implement these local operations.
export function available(instance, name) {
  if (!instance) return false
  return instance.capabilities ? instance.capabilities[name] === true : !instance.service
}
