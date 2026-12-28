// `orca plugin check` renders the panel once per scenario, each on a fresh host with the worker.
import { defineCheck, hostError } from 'orca/testing'

const NOW = 1_700_000_000_000

const busy = {
  results: {
    'workspace.list': {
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
        },
        {
          id: 'ws-3',
          kind: 'worktree',
          name: 'idle-lib',
          project: 'idle-lib',
          path: '/repo/idle-lib',
          branch: null,
          hostId: 'local',
          status: {
            state: 'inactive',
            unread: false,
            terminalCount: 0,
            lastActivityAt: null
          }
        }
      ],
      truncated: true
    },
    'agents.list': (params: { workspaceId?: string } = {}) => {
      if (params.workspaceId === 'ws-1') {
        return {
          agents: [
            {
              terminalId: 'term-1',
              title: 'Claude work',
              agent: 'claude',
              state: 'working',
              stateStartedAt: NOW - 30_000,
              task: { title: 'Fix the parser' }
            },
            {
              terminalId: null,
              title: 'Blocked agent',
              agent: 'codex',
              state: 'blocked',
              stateStartedAt: NOW - 10_000,
              task: null
            },
            {
              terminalId: 'term-done',
              title: 'Finished task',
              agent: 'omp',
              state: 'done',
              stateStartedAt: NOW - 90_000,
              task: null
            }
          ]
        }
      }
      if (params.workspaceId === 'ws-2') {
        return {
          agents: [
            {
              terminalId: 'term-2',
              title: 'Waiting for review',
              agent: 'gemini',
              state: 'waiting',
              stateStartedAt: NOW - 20_000,
              task: { title: 'Review the diff' }
            }
          ]
        }
      }
      return { agents: [] }
    },
    'agent.listSessions': {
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
      truncated: false
    }
  }
}

export default defineCheck({
  empty: {
    results: {
      'workspace.list': { workspaces: [], truncated: false },
      'agents.list': { agents: [] },
      'agent.listSessions': { sessions: [], truncated: false }
    }
  },
  busy,
  error: {
    results: {
      'workspace.list': () => {
        throw hostError('action_failed', 'workspace list unavailable')
      }
    }
  }
})
