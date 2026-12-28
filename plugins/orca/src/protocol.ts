// The panel <-> worker contract, declared once: src/panel.tsx and worker/main.ts both read it.
import type { FleetSnapshot } from './types'

export {}

declare module 'orca' {
  // oxlint-disable-next-line typescript/consistent-type-definitions -- declaration merging needs an interface
  interface PluginRequests {
    /** One call that fans out workspace, agent and session reads in the worker. */
    'fleet.snapshot': { input: {}; output: FleetSnapshot }
    /** Opens a workspace in Orca. */
    'fleet.openWorkspace': { input: { workspaceId: string }; output: { opened: true } }
    /** Focuses a terminal's pane in its workspace. */
    'fleet.focusTerminal': { input: { terminalId: string }; output: { focused: boolean } }
    /** Resumes an agent session in a workspace and focuses the new terminal. */
    'fleet.resumeSession': {
      input: { workspaceId: string; agent: string; sessionId: string }
      output: { terminalId: string; started: boolean; focused: boolean }
    }
  }
  // oxlint-disable-next-line typescript/consistent-type-definitions -- declaration merging needs an interface
  interface PluginPanelEvents {
    /** Posted by the worker after a debounced rebuild triggered by an Orca event. */
    'fleet.updated': { snapshot: FleetSnapshot; reason: 'event' | 'refresh' }
  }
}
