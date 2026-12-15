/**
 * Lane "transcript" public surface. Other lanes import ONLY from this file:
 *   - <Transcript sessionId /> — the virtualized message column (used by the ui lane's Stage)
 *   - <PermissionCard request variant /> — used inline here and by the ui lane's ApprovalTray
 *   - <Markdown text streaming? /> — reusable markdown renderer (e.g. settings help text)
 * Keep these props stable; everything else in this folder is internal to the lane.
 */
export { Transcript, type TranscriptProps } from './Transcript';
export { ASK_DECLINED_NOTE, askAnswerKey, PermissionCard, type PermissionCardProps } from './PermissionCard';
export { PermissionBoundary } from './Contained';
export { Markdown, type MarkdownProps } from './Markdown';
