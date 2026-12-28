// Presentational sections of the Rex Fleet panel.
import {
  Badge,
  Collapsible,
  List,
  ListItem,
  RelativeTime,
  Row,
  Stack,
  Text
} from 'orca'
import {
  formatTokens,
  hostLabel,
  type FleetAgent,
  type FleetAgentState,
  type FleetSession,
  type FleetWorkspace,
  type FleetWorkspaceState
} from './types'

function WorkspaceStateBadge({ state }: { state?: FleetWorkspaceState }) {
  if (!state) {
    return null
  }
  if (state === 'working') {
    return <Badge tone="accent">working</Badge>
  }
  if (state === 'permission') {
    return <Badge tone="warning">needs you</Badge>
  }
  if (state === 'done') {
    return <Badge tone="success">done</Badge>
  }
  if (state === 'active') {
    return <Badge tone="neutral">active</Badge>
  }
  return (
    <Text muted size="xs">
      inactive
    </Text>
  )
}

function AgentStateBadge({ state }: { state: FleetAgentState }) {
  if (state === 'working') {
    return <Badge tone="accent">working</Badge>
  }
  if (state === 'blocked') {
    return <Badge tone="warning">blocked</Badge>
  }
  if (state === 'waiting') {
    return <Badge tone="warning">waiting</Badge>
  }
  return <Badge tone="success">done</Badge>
}

export type WorkspaceSectionProps = {
  workspaces: readonly FleetWorkspace[]
  truncated: boolean
  open: boolean
  onToggle: (open: boolean) => void
  onOpen: (workspaceId: string) => Promise<void>
}

export function WorkspaceSection({
  workspaces,
  truncated,
  open,
  onToggle,
  onOpen
}: WorkspaceSectionProps) {
  return (
    <Collapsible title="Workspaces" open={open} onChange={onToggle}>
      <Stack gap="xs">
        {workspaces.length === 0 ? (
          <Text muted size="sm">
            No workspaces
          </Text>
        ) : (
          <List label="Workspaces">
            {workspaces.map((workspace) => {
              const host = hostLabel(workspace.hostId)
              const activityAt = workspace.status?.lastActivityAt
              return (
                <ListItem
                  key={workspace.id}
                  title={workspace.name}
                  description={workspace.branch ?? undefined}
                  onPress={() => onOpen(workspace.id)}
                >
                  <Row gap="xs" align="center" justify="between" wrap>
                    <Row gap="xs" align="center">
                      {workspace.status?.unread ? <Badge tone="danger">●</Badge> : null}
                      {host ? <Badge tone="neutral">{host}</Badge> : null}
                    </Row>
                    <Row gap="xs" align="center">
                      {activityAt != null ? <RelativeTime at={activityAt} muted /> : null}
                      <WorkspaceStateBadge state={workspace.status?.state} />
                    </Row>
                  </Row>
                </ListItem>
              )
            })}
          </List>
        )}
        {truncated ? (
          <Text muted size="xs">
            +more in Orca
          </Text>
        ) : null}
      </Stack>
    </Collapsible>
  )
}

export type AgentSectionProps = {
  agents: readonly FleetAgent[]
  truncated: boolean
  partial: boolean
  open: boolean
  onToggle: (open: boolean) => void
  onFocus: (terminalId: string) => Promise<void>
}

function agentUrgency(state: FleetAgentState): number {
  if (state === 'blocked' || state === 'waiting') {
    return 0
  }
  if (state === 'working') {
    return 1
  }
  return 2
}

export function sortAgents(agents: readonly FleetAgent[]): FleetAgent[] {
  // Workspace-major: groups keep first-seen order (the snapshot's workspace
  // order), then each group ranks needs-attention first, working next, done
  // last, newest state first.
  const groups = new Map<string, FleetAgent[]>()
  for (const agent of agents) {
    const group = groups.get(agent.workspaceId)
    if (group) {
      group.push(agent)
    } else {
      groups.set(agent.workspaceId, [agent])
    }
  }
  const sorted: FleetAgent[] = []
  for (const group of groups.values()) {
    group.sort((left, right) => {
      const urgency = agentUrgency(left.state) - agentUrgency(right.state)
      if (urgency !== 0) {
        return urgency
      }
      return right.stateStartedAt - left.stateStartedAt
    })
    sorted.push(...group)
  }
  return sorted
}

export function AgentSection({
  agents,
  truncated,
  partial,
  open,
  onToggle,
  onFocus
}: AgentSectionProps) {
  const sorted = sortAgents(agents)
  return (
    <Collapsible title="Agents" open={open} onChange={onToggle}>
      <Stack gap="xs">
        {sorted.length === 0 ? (
          <Text muted size="sm">
            No agents
          </Text>
        ) : (
          sorted.map((agent, index) => {
            const previous = index > 0 ? sorted[index - 1] : null
            const showGroup = previous === null || previous.workspaceId !== agent.workspaceId
            const title = agent.title ?? agent.agent ?? 'Agent'
            const descriptionParts: string[] = []
            if (agent.taskTitle) {
              descriptionParts.push(agent.taskTitle)
            }
            if (agent.terminalId === null) {
              descriptionParts.push('no terminal')
            }
            const terminalId = agent.terminalId
            return (
              <Stack key={`${agent.workspaceId}:${terminalId ?? title}:${index}`} gap="xs">
                {showGroup ? (
                  <Text muted size="xs" weight="medium">
                    {agent.workspaceName}
                  </Text>
                ) : null}
                <List>
                  <ListItem
                    title={title}
                    description={
                      descriptionParts.length > 0 ? descriptionParts.join(' · ') : undefined
                    }
                    disabled={terminalId === null}
                    onPress={terminalId === null ? undefined : () => onFocus(terminalId)}
                  >
                    <Row gap="xs" align="center" justify="between">
                      <RelativeTime at={agent.stateStartedAt} muted />
                      <AgentStateBadge state={agent.state} />
                    </Row>
                  </ListItem>
                </List>
              </Stack>
            )
          })
        )}
        {truncated ? (
          <Text muted size="xs">
            +more in Orca
          </Text>
        ) : null}
        {partial ? (
          <Text muted size="xs">
            some agents unavailable
          </Text>
        ) : null}
      </Stack>
    </Collapsible>
  )
}

export type HistorySectionProps = {
  sessions: readonly FleetSession[]
  truncated: boolean
  open: boolean
  onToggle: (open: boolean) => void
  onResume: (workspaceId: string, agent: string, sessionId: string) => Promise<void>
}

export function HistorySection({
  sessions,
  truncated,
  open,
  onToggle,
  onResume
}: HistorySectionProps) {
  return (
    <Collapsible title="History" open={open} onChange={onToggle}>
      <Stack gap="xs">
        {sessions.length === 0 ? (
          <Text muted size="sm">
            No history
          </Text>
        ) : (
          <List label="History">
            {sessions.map((session) => {
              const workspaceId = session.workspaceId
              const description =
                [session.agent, session.branch]
                  .filter((part): part is string => Boolean(part))
                  .join(' · ') || undefined
              return (
                <ListItem
                  key={session.sessionId}
                  title={session.title || 'Untitled session'}
                  description={description}
                  disabled={workspaceId === null}
                  onPress={
                    workspaceId === null
                      ? undefined
                      : () => onResume(workspaceId, session.agent, session.sessionId)
                  }
                >
                  <Row gap="xs" align="center" justify="between" wrap>
                    <Row gap="xs" align="center">
                      {session.running ? <Badge tone="accent">running</Badge> : null}
                      <RelativeTime at={session.updatedAt} muted />
                    </Row>
                    <Text muted size="xs">
                      {`${session.messageCount} msgs · ${formatTokens(session.totalTokens)}`}
                    </Text>
                  </Row>
                </ListItem>
              )
            })}
          </List>
        )}
        {truncated ? (
          <Text muted size="xs">
            +more in Orca
          </Text>
        ) : null}
      </Stack>
    </Collapsible>
  )
}
