import { PanelLeft } from 'lucide-react';
import { setAppSettings } from '@/lib/api';
import { setUiValue } from '@/lib/uiState';
import { SIDEBAR_OVERLAY_KEY } from '../app/route';
import { BrandMark, IconButton } from '../common';

/**
 * Brand row: mark + "codado" + collapse (Ctrl B). Same height as the header; a drag region.
 * `overlay`: the sidebar is the narrow-window overlay sheet, and collapse closes it.
 */
export function SidebarHeader({ version, overlay }: { version?: string | null; overlay?: boolean }) {
  return (
    <div className="drag-region flex h-(--header-h) shrink-0 items-center gap-2 pr-2 pl-4">
      <span className="flex items-center gap-2.25 font-display text-[15px] leading-none font-semibold tracking-[-0.011em] text-fg">
        <BrandMark />
        codado
        {version ? <span className="font-mono text-2xs font-medium tracking-normal text-fg-3">{version}</span> : null}
      </span>
      <span className="flex-1" />
      <IconButton
        label="Collapse sidebar"
        shortcut={overlay ? 'Esc' : 'Ctrl B'}
        onClick={() => (overlay ? setUiValue(SIDEBAR_OVERLAY_KEY, false) : void setAppSettings({ sidebarCollapsed: true }))}
      >
        <PanelLeft size={16} strokeWidth={1.75} />
      </IconButton>
    </div>
  );
}
