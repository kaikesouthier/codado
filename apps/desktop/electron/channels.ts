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
} as const;

/** What `SHELL_IPC.restartDaemon` resolves with (`CodadoPreloadApi.restartDaemon`). */
export type { RestartDaemonResult } from '../src/lib/ipc-contract';
