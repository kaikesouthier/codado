/**
 * Keeps the computer from going to sleep on its own while a session runs, so work left alone goes
 * on (the screen may still turn off). Not on battery, and never against a sleep the user asks for
 * (closing the lid, Sleep in the menu). Settings › Notifications › "Keep the computer awake".
 * Lane "shell".
 */
export interface AwakeBlocker {
  start(): number;
  stop(id: number): void;
}

export interface AwakeState {
  enabled: boolean;
  running: number;
  onBattery: boolean;
}

export class KeepAwake {
  private id: number | null = null;

  constructor(private readonly blocker: AwakeBlocker) {}

  get active(): boolean {
    return this.id !== null;
  }

  update({ enabled, running, onBattery }: AwakeState): void {
    const want = enabled && running > 0 && !onBattery;
    if (want === this.active) return;
    if (want) this.id = this.blocker.start();
    else this.stop();
  }

  stop(): void {
    if (this.id !== null) this.blocker.stop(this.id);
    this.id = null;
  }
}
