import type { ReactNode } from 'react';
import { respondPermission } from '@/lib/api';
import type { PermissionRequest } from '@/lib/protocol/types';
import { ErrorBoundary } from '../app/ErrorBoundary';
import { Button } from '../common';

/**
 * One transcript row that fails to render shows a line in its place instead of taking the window
 * down (and a reload, which reopens the same session, down again). A change of the row retries.
 */
export function RowBoundary({ rowKey, children }: { rowKey: unknown; children: ReactNode }) {
  return (
    <ErrorBoundary
      name="transcript row"
      resetKey={rowKey}
      fallback={() => (
        <div role="alert" className="py-1 text-sm text-fg-3">
          This part of the transcript could not be shown.
        </div>
      )}
    >
      {children}
    </ErrorBoundary>
  );
}

/**
 * An approval card that fails to render: the request stays answerable, but only with Deny (what it
 * asks could not be shown, so it is never approved from here). A new request retries.
 */
export function PermissionBoundary({ request, children }: { request: PermissionRequest; children: ReactNode }) {
  return (
    <ErrorBoundary
      name="permission card"
      resetKey={request.id}
      fallback={() => (
        <div role="alert" className="tx-perm-wrap">
          <div className="tx-perm flex items-center gap-3 text-sm text-fg-2">
            <span className="flex-1">This approval request could not be shown, so it can only be denied here.</span>
            <Button size="sm" onClick={() => void respondPermission(request.id, 'deny').catch(() => {})}>
              Deny
            </Button>
          </div>
        </div>
      )}
    >
      {children}
    </ErrorBoundary>
  );
}
