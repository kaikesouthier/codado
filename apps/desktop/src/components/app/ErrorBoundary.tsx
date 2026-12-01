import { Component, type ErrorInfo, type ReactNode } from 'react';

export interface ErrorBoundaryProps {
  children: ReactNode;
  /** What to render instead of the crashed subtree (default: the full-window error page). */
  fallback?: (error: Error, reset: () => void) => ReactNode;
  /** Where the boundary sits, for the console message. */
  name?: string;
  /** A change resets the boundary (e.g. the session on screen), so it retries rendering. */
  resetKey?: unknown;
}

interface State {
  error: Error | null;
  key: unknown;
}

/**
 * Catches render errors so a crash never leaves a blank window (React unmounts the whole root on an
 * uncaught render error, Ctrl R / F5 are swallowed in packaged builds, and an unmount does not
 * trigger `render-process-gone`). The default fallback names the error and offers Reload.
 */
export class ErrorBoundary extends Component<ErrorBoundaryProps, State> {
  override state: State = { error: null, key: this.props.resetKey };

  static getDerivedStateFromError(error: unknown): Partial<State> {
    return { error: error instanceof Error ? error : new Error(String(error)) };
  }

  static getDerivedStateFromProps(props: ErrorBoundaryProps, state: State): Partial<State> | null {
    return Object.is(props.resetKey, state.key) ? null : { key: props.resetKey, error: null };
  }

  override componentDidCatch(error: unknown, info: ErrorInfo): void {
    console.error(`[codado] render error${this.props.name ? ` in ${this.props.name}` : ''}`, error, info.componentStack);
  }

  reset = (): void => this.setState({ error: null });

  override render(): ReactNode {
    const { error } = this.state;
    if (!error) return this.props.children;
    return this.props.fallback ? this.props.fallback(error, this.reset) : <CrashPage error={error} onRetry={this.reset} />;
  }
}

/** The full-window fallback: what happened + Reload (and Try again, which re-renders in place). */
export function CrashPage({ error, onRetry }: { error: Error; onRetry?(): void }) {
  return (
    <div role="alert" className="flex h-full min-h-0 flex-col items-center justify-center gap-4 bg-app p-6 text-center text-fg">
      <div className="text-lg font-semibold">Something went wrong</div>
      <p className="max-w-xl text-sm text-fg-2">The window hit an error it could not recover from. Your sessions keep running in the daemon; reloading the window brings them back.</p>
      <pre className="selectable max-h-40 max-w-2xl overflow-auto rounded-md border border-border-subtle bg-sunken px-3 py-2 text-left font-mono text-code-sm whitespace-pre-wrap text-fg-3">
        {error.message || String(error)}
      </pre>
      <div className="flex gap-2">
        <button
          type="button"
          onClick={() => location.reload()}
          className="inline-flex h-8 items-center rounded-md bg-accent px-3 text-sm font-semibold text-on-accent hover:bg-accent-hover"
        >
          Reload
        </button>
        {onRetry ? (
          <button type="button" onClick={onRetry} className="inline-flex h-8 items-center rounded-md border border-border bg-raised px-3 text-sm font-semibold text-fg hover:bg-raised-hover">
            Try again
          </button>
        ) : null}
      </div>
    </div>
  );
}
