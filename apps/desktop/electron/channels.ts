/**
 * IPC channels private to the shell (preload ⇄ main), on top of the shared contract in
 * src/lib/ipc-contract.ts. The renderer never sees these. Lane "shell".
 */
export const SHELL_IPC = {
  /** preload → main (send): the page registered its first AppCommand listener; flush queued commands. */
  appCommandListening: 'codado:shell:app-command-listening',
  /**
   * preload → main (invoke, trusted frames only): stop an unresponsive or unwanted daemon through
   * `codado stop --now` and reconnect (starting a fresh one). Resolves `RestartDaemonResult`; the
   * connection banner's "Restart" button (`CodadoPreloadApi.restartDaemon`) is its only caller.
   */
  restartDaemon: 'codado:restart-daemon',
  /** preload → main (invoke, trusted frames only): Settings' restart plan (`DaemonRestartPlan`). */
  planDaemonRestart: 'codado:plan-daemon-restart',
  /**
   * preload → main (invoke, trusted frames only): Settings' "Restart daemon", a live hand-off
   * (`<binary> upgrade`) onto the plan's binary. Resolves `DaemonRestartResult`.
   */
  restartDaemonWithHandoff: 'codado:restart-daemon-handoff',
  /** Updates (docs/UPDATES_PLAN.md), preload → main (invoke, trusted frames only): `UpdateState`. */
  updateGetState: 'codado:update-get-state',
  /** "Check now": resolves `UpdateState` after the check. */
  updateCheck: 'codado:update-check',
  /** The user's click: download, verify and install. Resolves `UpdateInstallResult`. */
  updateInstall: 'codado:update-install',
  /** preload → main (send): the "updated" notice was shown. */
  updateDismissNotice: 'codado:update-dismiss-notice',
  /** preload → main (send): quit and start the app again (after a `.deb` install). */
  relaunchApp: 'codado:relaunch-app',
  /** main → preload (webContents.send): payload `UpdateState`. */
  updateState: 'codado:update-state',
} as const;

/** What `SHELL_IPC.restartDaemon` resolves with (`CodadoPreloadApi.restartDaemon`). */
export type { DaemonRestartPlan, DaemonRestartResult, RestartDaemonResult } from '../src/lib/ipc-contract';
