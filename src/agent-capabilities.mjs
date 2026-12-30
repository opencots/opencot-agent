// SPDX-License-Identifier: MIT
// Report initialized facilities, not OS access rights. Each operation still
// verifies its owner, workspace, tool policy and approval at the point of use.
export function agentCapabilities(tasks, plugins, work) {
  return {
    folders: !!tasks?.folders,
    personalMemory: !!tasks?.personal,
    projectMemory: !!tasks?.conversationMemory?.uid,
    review: !!tasks?.conversationMemory?.review,
    dispatch: !!tasks?.dispatch,
    studio: !!plugins?.studio && !!tasks?.tickStudio,
    engines: !!plugins?.engines,
    clients: !!plugins?.market?.clients,
    mcp: !!plugins?.mcp,
    work: !!work?.desk,
  }
}

export function requireLocal(capabilities, name, remote) {
  if (remote) throw Error('此操作仅限本机主人。')
  if (capabilities[name] !== true) throw Error('当前实例未提供此功能，请检查运行状态和版本。')
}
