// The plugin's own worker: builds the fleet snapshot and performs the jump-to actions.
import type { HostMethods } from 'orca/host'
import type { OrcaWorkerApi } from 'orca/worker'
import type {
  FleetAgent,
  FleetSession,
  FleetSnapshot,
  FleetWorkspace
} from '../src/types'

const WORKSPACE_CAP = 100
const AGENT_CAP = 200
const SESSION_LIMIT = 50

/** Events rebuild the snapshot once; a burst coalesces into a single post. */
export const SNAPSHOT_DEBOUNCE_MS = 500

type ResumeAgent = HostMethods['agent.resume']['params']['agent']

let debounceTimer: number | null = null

async function buildSnapshot(orca: OrcaWorkerApi): Promise<FleetSnapshot> {
  // workspace.list failure propagates: the panel shows an error Callout.
  const listed = await orca.host.call('workspace.list', { includeStatus: true })
  const rows = listed.workspaces.slice(0, WORKSPACE_CAP)
  const workspaces: FleetWorkspace[] = rows.map((row) => ({
    id: row.id,
    kind: row.kind,
    name: row.name,
    project: row.project ?? null,
    path: row.path,
    branch: row.branch ?? null,
    hostId: row.hostId ?? null,
    ...(row.status
      ? {
          status: {
            state: row.status.state,
            unread: row.status.unread,
            terminalCount: row.status.terminalCount,
            lastActivityAt: row.status.lastActivityAt
          }
        }
      : {})
  }))
  const workspacesTruncated = listed.truncated || listed.workspaces.length > WORKSPACE_CAP

  const [sessionOutcome, agentOutcomes] = await Promise.all([
    orca.host.call('agent.listSessions', { limit: SESSION_LIMIT }).then(
      (result) => result,
      () => null
    ),
    Promise.allSettled(rows.map((row) => orca.host.call('agents.list', { workspaceId: row.id })))
  ])

  let partial = false
  let agentsTruncated = false
  const agents: FleetAgent[] = []

  for (let index = 0; index < agentOutcomes.length; index += 1) {
    const outcome = agentOutcomes[index]
    if (outcome.status === 'rejected') {
      // One workspace's agents failing degrades that workspace only.
      partial = true
      continue
    }
    const workspace = rows[index]
    for (const agent of outcome.value.agents) {
      if (agents.length >= AGENT_CAP) {
        agentsTruncated = true
        break
      }
      agents.push({
        workspaceId: workspace.id,
        workspaceName: workspace.name,
        terminalId: agent.terminalId,
        title: agent.title,
        agent: agent.agent,
        state: agent.state,
        stateStartedAt: agent.stateStartedAt,
        taskTitle: agent.task?.title ?? null
      })
    }
  }

  let sessions: FleetSession[] = []
  let sessionsTruncated = false
  if (sessionOutcome === null) {
    partial = true
  } else {
    sessionsTruncated = sessionOutcome.truncated
    sessions = sessionOutcome.sessions.map((session) => ({
      sessionId: session.sessionId,
      agent: session.agent,
      title: session.title,
      workspaceId: session.workspaceId,
      branch: session.branch,
      updatedAt: session.updatedAt,
      messageCount: session.messageCount,
      totalTokens: session.totalTokens,
      running: session.running
    }))
  }

  return {
    workspaces,
    agents,
    sessions,
    workspacesTruncated,
    agentsTruncated,
    sessionsTruncated,
    ...(partial ? { partial: true as const } : {}),
    fetchedAt: Date.now()
  }
}

function scheduleSnapshotPost(orca: OrcaWorkerApi): void {
  clearTimeout(debounceTimer ?? undefined)
  debounceTimer = setTimeout(() => {
    debounceTimer = null
    void buildSnapshot(orca).then(
      (snapshot) => orca.panels.post('fleet.updated', { snapshot, reason: 'event' }),
      (cause: unknown) => {
        const message = cause instanceof Error ? cause.message : String(cause)
        orca.log(`fleet snapshot after event failed: ${message}`)
      }
    )
  }, SNAPSHOT_DEBOUNCE_MS)
}

export function deactivate(): void {
  clearTimeout(debounceTimer ?? undefined)
  debounceTimer = null
}

export default function activate(orca: OrcaWorkerApi): void {
  orca.panels.handle('fleet.snapshot', async () => buildSnapshot(orca))

  orca.panels.handle('fleet.openWorkspace', async ({ workspaceId }) => {
    const result = await orca.host.call('workspace.open', { workspaceId })
    return { opened: result.opened }
  })

  orca.panels.handle('fleet.focusTerminal', async ({ terminalId }) => {
    const result = await orca.host.call('terminal.focus', { terminalId })
    return { focused: result.focused }
  })

  orca.panels.handle('fleet.resumeSession', async ({ workspaceId, agent, sessionId }) => {
    const resumed = await orca.host.call('agent.resume', {
      workspaceId,
      agent: agent as ResumeAgent,
      sessionId
    })
    const focus = await orca.host.call('terminal.focus', { terminalId: resumed.terminalId })
    return {
      terminalId: resumed.terminalId,
      started: resumed.started,
      focused: focus.focused
    }
  })

  for (const event of [
    'workspace.created',
    'workspace.removed',
    'workspace.changed',
    'agent.status.changed'
  ] as const) {
    orca.events.on(event, () => scheduleSnapshotPost(orca))
  }
}
