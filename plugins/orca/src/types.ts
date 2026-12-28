// Shared types between the Rex Fleet panel and its worker.

export type FleetWorkspaceState = 'working' | 'permission' | 'done' | 'active' | 'inactive'

export type FleetWorkspace = {
  id: string
  kind: 'worktree' | 'folder'
  name: string
  project: string | null
  path: string
  branch: string | null
  hostId: string | null
  status?: {
    state: FleetWorkspaceState
    unread: boolean
    terminalCount: number
    lastActivityAt: number | null
  }
}

export type FleetAgentState = 'working' | 'blocked' | 'waiting' | 'done'

export type FleetAgent = {
  workspaceId: string
  workspaceName: string
  terminalId: string | null
  title: string | null
  agent: string | null
  state: FleetAgentState
  stateStartedAt: number
  taskTitle: string | null
}

export type FleetSession = {
  sessionId: string
  agent: string
  title: string
  workspaceId: string | null
  branch: string | null
  updatedAt: number
  messageCount: number
  totalTokens: number
  running: boolean
}

export type FleetSnapshot = {
  workspaces: FleetWorkspace[]
  agents: FleetAgent[]
  sessions: FleetSession[]
  workspacesTruncated: boolean
  agentsTruncated: boolean
  sessionsTruncated: boolean
  partial?: true
  fetchedAt: number
}

/** Short label for a non-local host (`ssh:box`, `runtime`), or null for local/null. */
export function hostLabel(hostId: string | null): string | null {
  if (hostId === null || hostId === '' || hostId === 'local') {
    return null
  }
  if (hostId.startsWith('ssh:')) {
    const name = hostId.slice('ssh:'.length)
    return name ? `ssh:${name}` : 'ssh'
  }
  if (hostId.startsWith('runtime:')) {
    const name = hostId.slice('runtime:'.length)
    return name ? `runtime:${name}` : 'runtime'
  }
  return hostId
}

/** Compact token count: 950 -> "950", 1234 -> "1.2k", 2500000 -> "2.5M". */
export function formatTokens(value: number): string {
  if (!Number.isFinite(value) || value <= 0) {
    return '0'
  }
  if (value >= 1_000_000) {
    return `${trimDecimal(value / 1_000_000)}M`
  }
  if (value >= 1_000) {
    return `${trimDecimal(value / 1_000)}k`
  }
  return String(Math.round(value))
}

function trimDecimal(value: number): string {
  const rounded = Math.round(value * 10) / 10
  return Number.isInteger(rounded) ? String(rounded) : rounded.toFixed(1)
}
