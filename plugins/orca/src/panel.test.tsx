// `orca plugin test .` runs this in Node with Orca's runtime and checks.
import {
  afterEach,
  assert,
  hostError,
  mockHost,
  mount,
  mountWorker,
  test,
  type MockHostOptions,
  type TestPanel,
  type TestWorker
} from 'orca/testing'
import * as panelModule from './panel'
import * as workerModule from '../worker/main'
import { SNAPSHOT_DEBOUNCE_MS } from '../worker/main'
import { sortAgents } from './sections'
import { formatTokens, type FleetAgent, type FleetSnapshot } from './types'

const NOW = 1_700_000_000_000

const workspaceList = {
  workspaces: [
    {
      id: 'ws-1',
      kind: 'worktree',
      name: 'rex-explorer',
      project: 'rex-explorer',
      path: '/repo/rex-explorer',
      branch: 'feat/orca',
      hostId: 'local',
      status: {
        state: 'working',
        unread: true,
        terminalCount: 2,
        lastActivityAt: NOW - 60_000
      }
    },
    {
      id: 'ws-2',
      kind: 'folder',
      name: 'remote-app',
      project: null,
      path: '/srv/app',
      branch: 'main',
      hostId: 'ssh:devbox',
      status: {
        state: 'permission',
        unread: false,
        terminalCount: 1,
        lastActivityAt: null
      }
    }
  ],
  truncated: false
}

const agentsByWorkspace: Record<string, { agents: unknown[] }> = {
  'ws-1': {
    agents: [
      {
        terminalId: 'term-1',
        title: 'Claude work',
        agent: 'claude',
        state: 'working',
        stateStartedAt: NOW - 30_000,
        sessionId: 'sess-1',
        task: { title: 'Fix parser' }
      },
      {
        terminalId: null,
        title: 'No terminal agent',
        agent: 'codex',
        state: 'blocked',
        stateStartedAt: NOW - 50_000,
        task: null
      },
      {
        terminalId: 'term-done',
        title: 'Done agent',
        agent: 'omp',
        state: 'done',
        stateStartedAt: NOW - 90_000,
        task: null
      }
    ]
  },
  'ws-2': {
    agents: [
      {
        terminalId: 'term-2',
        title: 'Waiting agent',
        agent: 'gemini',
        state: 'waiting',
        stateStartedAt: NOW - 20_000,
        task: { title: 'Review changes' }
      }
    ]
  }
}

const sessionList = {
  sessions: [
    {
      sessionId: 'sess-1',
      agent: 'claude',
      title: 'Fix the parser',
      workspaceId: 'ws-1',
      hostId: 'local',
      branch: 'feat/orca',
      createdAt: NOW - 7_200_000,
      updatedAt: NOW - 60_000,
      messageCount: 12,
      totalTokens: 1200,
      running: true
    },
    {
      sessionId: 'sess-2',
      agent: 'omp',
      title: 'Orphan session',
      workspaceId: null,
      hostId: 'local',
      branch: null,
      createdAt: null,
      updatedAt: NOW - 3_600_000,
      messageCount: 3,
      totalTokens: 450_000,
      running: false
    }
  ],
  truncated: true
}

const busyResults: Record<string, unknown> = {
  'workspace.list': workspaceList,
  'agents.list': (params: { workspaceId?: string } = {}) =>
    agentsByWorkspace[params.workspaceId ?? ''] ?? { agents: [] },
  'agent.listSessions': sessionList,
  'workspace.open': { opened: true },
  'terminal.focus': { focused: true },
  'agent.resume': { terminalId: 'term-resumed', started: true }
}

const cleanups: Array<() => Promise<void>> = []

afterEach(async () => {
  while (cleanups.length > 0) {
    const cleanup = cleanups.pop()
    if (cleanup) {
      await cleanup()
    }
  }
})

async function mountFleet(options: MockHostOptions = {}) {
  const workerHost = mockHost(options)
  const worker = await mountWorker(workerModule, { host: workerHost })
  const panelHost = mockHost({
    requests: {
      'fleet.snapshot': () => worker.request('fleet.snapshot', {}),
      'fleet.openWorkspace': (input) => worker.request('fleet.openWorkspace', input),
      'fleet.focusTerminal': (input) => worker.request('fleet.focusTerminal', input),
      'fleet.resumeSession': (input) => worker.request('fleet.resumeSession', input)
    }
  })
  const view = await mount(panelModule, { host: panelHost })
  await view.settled()
  cleanups.push(async () => {
    await view.unmount()
    await worker.deactivate()
  })
  return { view, worker, workerHost }
}

function badgeTone(view: TestPanel, text: string): unknown {
  const badge = view.find({ type: 'Badge', text })
  assert.ok(badge, `expected a badge with text ${text}`)
  return badge.props.tone
}

function waitFor(check: () => boolean, timeoutMs = 2000): Promise<void> {
  const deadline = Date.now() + timeoutMs
  const poll = (): Promise<void> => {
    if (check()) {
      return Promise.resolve()
    }
    if (Date.now() > deadline) {
      return Promise.reject(new Error('timed out waiting for condition'))
    }
    return new Promise((resolve) => setTimeout(resolve, 10)).then(poll)
  }
  return poll()
}

test('formatTokens formats counts compactly', () => {
  assert.equal(formatTokens(0), '0')
  assert.equal(formatTokens(950), '950')
  assert.equal(formatTokens(1200), '1.2k')
  assert.equal(formatTokens(2_500_000), '2.5M')
})

test('renders workspaces, agents and history with state badges and disabled rows', async () => {
  const { view } = await mountFleet({ results: busyResults })

  assert.ok(view.find({ text: 'Rex Fleet' }), 'Rex Fleet header')
  assert.ok(view.find({ type: 'Collapsible', label: 'Workspaces' }), 'Workspaces section')
  assert.ok(view.find({ type: 'Collapsible', label: 'Agents' }), 'Agents section')
  assert.ok(view.find({ type: 'Collapsible', label: 'History' }), 'History section')

  assert.equal(view.find({ label: 'rex-explorer' })?.disabled, false)
  assert.equal(view.find({ label: 'remote-app' })?.disabled, false)
  assert.equal(badgeTone(view, 'working'), 'accent')
  assert.equal(badgeTone(view, 'needs you'), 'warning')
  assert.equal(badgeTone(view, 'blocked'), 'warning')
  assert.equal(badgeTone(view, 'waiting'), 'warning')
  assert.equal(badgeTone(view, 'done'), 'success')
  assert.ok(view.find({ text: '●' }))
  assert.ok(view.find({ text: 'ssh:devbox' }))

  const noTerminal = view.find({ label: 'No terminal agent' })
  assert.ok(noTerminal, 'blocked agent row')
  assert.equal(noTerminal.disabled, true)
  assert.match(noTerminal.text, /no terminal/)

  const orphan = view.find({ label: 'Orphan session' })
  assert.ok(orphan, 'orphan session row')
  assert.equal(orphan.disabled, true)
  assert.ok(view.find({ text: /12 msgs · 1\.2k/ }))
  assert.equal(badgeTone(view, 'running'), 'accent')
  assert.ok(view.find({ text: '+more in Orca' }), 'history truncation line rendered')
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.refusals, [])
})

test('sorts agents with needs-attention first and done last', async () => {
  const { view } = await mountFleet({ results: busyResults })
  const titles = ['No terminal agent', 'Claude work', 'Done agent', 'Waiting agent']
  const tree = JSON.stringify(view.tree())
  const order = titles.map((title) => tree.indexOf(title))
  assert.ok(order.every((index) => index >= 0), 'all agent rows rendered')
  assert.deepEqual(
    [...order].sort((a, b) => a - b),
    order
  )
})

test('sortAgents groups by workspace and ranks attention before newer work', () => {
  const base = { workspaceName: '', agent: 'claude', taskTitle: null }
  const agents: FleetAgent[] = [
    {
      ...base,
      workspaceId: 'a',
      terminalId: '1',
      title: 'A working',
      state: 'working',
      stateStartedAt: 300
    },
    {
      ...base,
      workspaceId: 'b',
      terminalId: '2',
      title: 'B done',
      state: 'done',
      stateStartedAt: 400
    },
    {
      ...base,
      workspaceId: 'a',
      terminalId: null,
      title: 'A blocked',
      state: 'blocked',
      stateStartedAt: 100
    },
    {
      ...base,
      workspaceId: 'b',
      terminalId: '3',
      title: 'B waiting',
      state: 'waiting',
      stateStartedAt: 200
    }
  ]
  const sorted = sortAgents(agents)
  assert.deepEqual(
    sorted.map((agent) => agent.title),
    ['A blocked', 'A working', 'B waiting', 'B done']
  )
  const runs: string[] = []
  for (const agent of sorted) {
    if (runs[runs.length - 1] !== agent.workspaceId) {
      runs.push(agent.workspaceId)
    }
  }
  assert.deepEqual(runs, ['a', 'b'], 'each workspace appears in exactly one run')
})

test('row presses pass ids to the host handlers', async () => {
  const { view, workerHost } = await mountFleet({ results: busyResults })

  await view.press({ label: 'rex-explorer' })
  assert.deepEqual(workerHost.callsOf('workspace.open'), [{ workspaceId: 'ws-1' }])

  await view.press({ label: 'Claude work' })
  assert.deepEqual(workerHost.callsOf('terminal.focus'), [{ terminalId: 'term-1' }])

  await view.press({ label: 'Fix the parser' })
  const sequence = workerHost.calls
    .filter((call) => call.method === 'agent.resume' || call.method === 'terminal.focus')
    .map((call) => call.method)
  assert.deepEqual(sequence, ['terminal.focus', 'agent.resume', 'terminal.focus'])
  assert.deepEqual(workerHost.callsOf('agent.resume'), [
    { workspaceId: 'ws-1', agent: 'claude', sessionId: 'sess-1' }
  ])
  assert.deepEqual(workerHost.callsOf('terminal.focus')[1], { terminalId: 'term-resumed' })
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.refusals, [])
})

test('fleet.updated posts re-render the panel', async () => {
  const { view } = await mountFleet({ results: busyResults })
  const next: FleetSnapshot = {
    workspaces: [
      {
        id: 'ws-new',
        kind: 'worktree',
        name: 'fresh-workspace',
        project: null,
        path: '/tmp/fresh',
        branch: 'main',
        hostId: null
      }
    ],
    agents: [],
    sessions: [],
    workspacesTruncated: false,
    agentsTruncated: false,
    sessionsTruncated: false,
    fetchedAt: NOW + 1000
  }

  await view.post('fleet.updated', { snapshot: next, reason: 'event' })
  assert.ok(view.find({ label: 'fresh-workspace' }))
  assert.equal(view.find({ label: 'rex-explorer' }), null)
})

test('workspace.list failure shows an error Callout and Retry reloads', async () => {
  const { view, workerHost } = await mountFleet({
    results: {
      ...busyResults,
      'workspace.list': () => {
        throw hostError('action_failed', 'boom')
      }
    }
  })

  assert.ok(view.find({ text: /action_failed/ }), 'error code shown')
  assert.ok(view.find({ text: 'Retry' }), 'retry button shown')

  workerHost.respond('workspace.list', workspaceList)
  await view.press({ text: 'Retry' })
  assert.ok(view.find({ label: 'rex-explorer' }), 'workspace rendered after retry')
  assert.equal(view.find({ text: /action_failed/ }), null)
})

test('action failure shows Action failed and Retry re-runs the action', async () => {
  const { view, workerHost } = await mountFleet({
    results: {
      ...busyResults,
      'workspace.open': () => {
        throw hostError('action_failed', 'cannot open')
      }
    }
  })

  await view.press({ label: 'rex-explorer' })
  assert.ok(view.find({ text: /action_failed/ }), 'action error shown')
  assert.match(JSON.stringify(view.tree()), /"title":"Action failed"/)
  assert.equal(workerHost.callsOf('workspace.open').length, 1)

  workerHost.respond('workspace.open', { opened: true })
  await view.press({ text: 'Retry' })
  assert.equal(view.find({ text: /action_failed/ }), null, 'error clears after retry')
  assert.equal(workerHost.callsOf('workspace.open').length, 2)
  assert.deepEqual(view.refusals, [])
})

test('partial fleet shows some agents unavailable at the end of Agents', async () => {
  const { view } = await mountFleet({
    results: {
      ...busyResults,
      'agents.list': (params: { workspaceId?: string } = {}) => {
        if (params.workspaceId === 'ws-1') {
          throw hostError('action_failed', 'agent list failed')
        }
        return agentsByWorkspace[params.workspaceId ?? ''] ?? { agents: [] }
      }
    }
  })

  assert.ok(view.find({ label: 'Waiting agent' }), 'other workspace agents stay')
  assert.ok(view.find({ text: 'some agents unavailable' }), 'partial notice rendered')
  assert.equal(view.find({ text: /action_failed/ }), null)
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.refusals, [])
})

test('empty fleet shows the empty state', async () => {
  const { view } = await mountFleet({
    results: {
      'workspace.list': { workspaces: [], truncated: false },
      'agents.list': { agents: [] },
      'agent.listSessions': { sessions: [], truncated: false }
    }
  })
  const empty = view.find({ label: 'No workspaces' })
  assert.ok(empty, 'empty state rendered')
  assert.equal(empty.props.description, 'Open a Git repository in Orca to see the fleet here.')
})

test('worker snapshot fans out workspace, agent and session reads', async () => {
  const host = mockHost({ results: busyResults })
  const worker = await mountWorker(workerModule, { host })
  const snapshot = await worker.request('fleet.snapshot', {})

  assert.equal(snapshot.workspaces.length, 2)
  assert.deepEqual(snapshot.workspaces[0], {
    id: 'ws-1',
    kind: 'worktree',
    name: 'rex-explorer',
    project: 'rex-explorer',
    path: '/repo/rex-explorer',
    branch: 'feat/orca',
    hostId: 'local',
    status: {
      state: 'working',
      unread: true,
      terminalCount: 2,
      lastActivityAt: NOW - 60_000
    }
  })
  assert.equal(snapshot.agents.length, 4)
  assert.deepEqual(snapshot.agents[0], {
    workspaceId: 'ws-1',
    workspaceName: 'rex-explorer',
    terminalId: 'term-1',
    title: 'Claude work',
    agent: 'claude',
    state: 'working',
    stateStartedAt: NOW - 30_000,
    taskTitle: 'Fix parser'
  })
  assert.equal(snapshot.agents[1].taskTitle, null)
  assert.equal(snapshot.agents[1].terminalId, null)
  assert.equal(snapshot.sessions.length, 2)
  assert.deepEqual(snapshot.sessions[0], {
    sessionId: 'sess-1',
    agent: 'claude',
    title: 'Fix the parser',
    workspaceId: 'ws-1',
    branch: 'feat/orca',
    updatedAt: NOW - 60_000,
    messageCount: 12,
    totalTokens: 1200,
    running: true
  })
  assert.equal(snapshot.workspacesTruncated, false)
  assert.equal(snapshot.agentsTruncated, false)
  assert.equal(snapshot.sessionsTruncated, true)
  assert.equal(snapshot.partial, undefined)
  assert.deepEqual(host.callsOf('workspace.list'), [{ includeStatus: true }])
  assert.equal(host.callsOf('agents.list').length, 2)
  assert.deepEqual(host.callsOf('agent.listSessions'), [{ limit: 50 }])
  assert.deepEqual(worker.refusals, [])
  await worker.deactivate()
})

test('per-workspace agent failure degrades with partial and keeps other rows', async () => {
  const host = mockHost({
    results: {
      ...busyResults,
      'agents.list': (params: { workspaceId?: string } = {}) => {
        if (params.workspaceId === 'ws-1') {
          throw hostError('action_failed', 'agent list failed')
        }
        return agentsByWorkspace[params.workspaceId ?? ''] ?? { agents: [] }
      }
    }
  })
  const worker = await mountWorker(workerModule, { host })
  const snapshot = await worker.request('fleet.snapshot', {})

  assert.equal(snapshot.partial, true)
  assert.equal(snapshot.workspaces.length, 2)
  assert.equal(snapshot.agents.length, 1)
  assert.equal(snapshot.agents[0].workspaceId, 'ws-2')
  assert.equal(snapshot.sessions.length, 2)
  assert.deepEqual(worker.refusals, [])
  await worker.deactivate()
})

test('worker caps workspaces at 100 and agents at 200', async () => {
  const workspaces = Array.from({ length: 105 }, (_, index) => ({
    id: `w-${index}`,
    kind: 'worktree',
    name: `ws-${index}`,
    project: null,
    path: `/p/${index}`,
    branch: 'main',
    hostId: 'local'
  }))
  const host = mockHost({
    results: {
      'workspace.list': { workspaces, truncated: false },
      'agents.list': {
        agents: [
          {
            terminalId: 't1',
            title: 'A',
            agent: 'claude',
            state: 'working',
            stateStartedAt: 1,
            task: null
          },
          {
            terminalId: 't2',
            title: 'B',
            agent: 'claude',
            state: 'done',
            stateStartedAt: 2,
            task: null
          },
          {
            terminalId: 't3',
            title: 'C',
            agent: 'omp',
            state: 'waiting',
            stateStartedAt: 3,
            task: null
          }
        ]
      },
      'agent.listSessions': { sessions: [], truncated: false }
    }
  })
  const worker = await mountWorker(workerModule, { host })
  const snapshot = await worker.request('fleet.snapshot', {})

  assert.equal(snapshot.workspaces.length, 100)
  assert.equal(snapshot.workspacesTruncated, true)
  assert.equal(snapshot.agents.length, 200)
  assert.equal(snapshot.agentsTruncated, true)
  assert.equal(host.callsOf('agents.list').length, 100)
  assert.deepEqual(worker.refusals, [])
  await worker.deactivate()
})

test('worker resume returns both results even when focus is declined', async () => {
  const host = mockHost({
    results: {
      ...busyResults,
      'agent.resume': { terminalId: 't-new', started: false },
      'terminal.focus': { focused: false }
    }
  })
  const worker = await mountWorker(workerModule, { host })
  const answer = await worker.request('fleet.resumeSession', {
    workspaceId: 'ws-1',
    agent: 'claude',
    sessionId: 'sess-1'
  })
  assert.deepEqual(answer, { terminalId: 't-new', started: false, focused: false })
  assert.deepEqual(worker.refusals, [])
  await worker.deactivate()
})

test('worker coalesces events into one debounced fleet.updated post', async () => {
  const host = mockHost({ results: busyResults })
  const worker = await mountWorker(workerModule, { host })
  const payload = {
    context: {
      workspaceId: 'ws-1',
      branch: 'feat/orca',
      displayName: 'rex-explorer',
      terminals: []
    }
  }

  await worker.emit('workspace.changed', payload)
  await worker.emit('workspace.changed', payload)
  assert.equal(worker.posts.length, 0)

  await waitFor(() => worker.posts.length === 1)
  const posted = worker.posts[0]
  assert.equal(posted.event, 'fleet.updated')
  assert.ok(posted.payload && typeof posted.payload === 'object')
  if (posted.payload && typeof posted.payload === 'object' && 'reason' in posted.payload) {
    assert.equal(posted.payload.reason, 'event')
  }
  assert.equal(host.callsOf('workspace.list').length, 1)
  assert.deepEqual(worker.refusals, [])
  await worker.deactivate()
})

test('debounce delay is short enough for interactive updates', () => {
  assert.ok(SNAPSHOT_DEBOUNCE_MS > 0 && SNAPSHOT_DEBOUNCE_MS <= 1000)
})
