// Rex Fleet: workspaces, agents and session history from Orca, in a components panel.
import {
  atom,
  Button,
  Callout,
  EmptyState,
  IconButton,
  plugin,
  read,
  RelativeTime,
  Row,
  set,
  Spinner,
  Stack,
  Text,
  type PanelContext
} from 'orca'
import { AgentSection, HistorySection, WorkspaceSection } from './sections'
import type { FleetSnapshot } from './types'

/** Last snapshot from the worker; null until the first answer. */
const snapshot = atom<FleetSnapshot | null>('fleet.snapshot', null)
const loading = atom(false)
const error = atom<string | null>(null)

const workspacesOpen = atom('fleet.workspacesOpen', true, { persist: 'plugin' })
const agentsOpen = atom('fleet.agentsOpen', true, { persist: 'plugin' })
const historyOpen = atom('fleet.historyOpen', true, { persist: 'plugin' })

let refreshInFlight = false

function errorCode(cause: unknown): string {
  if (
    cause !== null &&
    typeof cause === 'object' &&
    'code' in cause &&
    typeof cause.code === 'string'
  ) {
    return cause.code
  }
  return 'action_failed'
}

async function refresh(): Promise<void> {
  if (refreshInFlight) {
    return
  }
  refreshInFlight = true
  set(loading, true)
  set(error, null)
  try {
    const next = await plugin.request('fleet.snapshot', {})
    set(snapshot, next)
  } catch (cause) {
    set(error, errorCode(cause))
  } finally {
    refreshInFlight = false
    set(loading, false)
  }
}

function runAction(action: Promise<unknown>): Promise<void> {
  return action.then(
    () => undefined,
    (cause: unknown) => {
      set(error, errorCode(cause))
    }
  )
}

/** Runs once before the first render; subscriptions end with the panel. */
export function setup(ctx: PanelContext): void {
  ctx.subscriptions.push(
    plugin.on('fleet.updated', ({ snapshot: next }) => {
      set(snapshot, next)
      set(error, null)
      set(loading, false)
    })
  )
  void refresh()
}

export default function Panel() {
  const data = read(snapshot)
  const busy = read(loading)
  const failure = read(error)
  const workspaces = data?.workspaces ?? []
  const agents = data?.agents ?? []
  const sessions = data?.sessions ?? []

  return (
    <Stack gap="md">
      <Row justify="between" align="center" gap="sm">
        <Row gap="sm" align="center">
          <Text weight="semibold" size="md">
            Rex Fleet
          </Text>
          {data ? <RelativeTime at={data.fetchedAt} muted /> : null}
        </Row>
        <IconButton
          icon="refresh"
          label="Refresh fleet"
          tooltip="Refresh"
          disabled={busy}
          onPress={() => refresh()}
        />
      </Row>

      {failure ? (
        <Callout tone="danger" title="Fleet error" icon="warning">
          <Stack gap="xs">
            <Text>{failure}</Text>
            <Row>
              <Button
                size="sm"
                variant="outline"
                disabled={busy}
                onPress={() => refresh()}
              >
                Retry
              </Button>
            </Row>
          </Stack>
        </Callout>
      ) : null}

      {!data && busy ? <Spinner label="Loading fleet" /> : null}

      {data ? (
        workspaces.length === 0 ? (
          <Stack gap="md">
            <EmptyState
              icon="bot"
              title="No workspaces"
              description="Open a Git repository in Orca to see the fleet here."
            />
            {sessions.length > 0 ? (
              <HistorySection
                sessions={sessions}
                open={read(historyOpen)}
                onToggle={(open) => set(historyOpen, open)}
                onResume={(workspaceId, agent, sessionId) =>
                  runAction(
                    plugin.request('fleet.resumeSession', { workspaceId, agent, sessionId })
                  )
                }
              />
            ) : null}
          </Stack>
        ) : (
          <>
            <WorkspaceSection
              workspaces={workspaces}
              truncated={data.workspacesTruncated}
              open={read(workspacesOpen)}
              onToggle={(open) => set(workspacesOpen, open)}
              onOpen={(workspaceId) =>
                runAction(plugin.request('fleet.openWorkspace', { workspaceId }))
              }
            />
            <AgentSection
              agents={agents}
              truncated={data.agentsTruncated}
              open={read(agentsOpen)}
              onToggle={(open) => set(agentsOpen, open)}
              onFocus={(terminalId) =>
                runAction(plugin.request('fleet.focusTerminal', { terminalId }))
              }
            />
            <HistorySection
              sessions={sessions}
              open={read(historyOpen)}
              onToggle={(open) => set(historyOpen, open)}
              onResume={(workspaceId, agent, sessionId) =>
                runAction(
                  plugin.request('fleet.resumeSession', { workspaceId, agent, sessionId })
                )
              }
            />
          </>
        )
      ) : null}
    </Stack>
  )
}
