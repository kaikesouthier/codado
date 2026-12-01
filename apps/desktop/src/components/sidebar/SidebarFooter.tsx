import { Moon, Settings, Sun } from 'lucide-react';
import { setAppSettings, useAppSettings } from '@/lib/api';
import { resolveTheme } from '@/lib/appearance';
import { IconButton } from '../common';
import { openSettings } from '../app/route';

/** Footer: Settings + theme toggle (Ink ↔ Paper). */
export function SidebarFooter() {
  const settings = useAppSettings();
  const dark = resolveTheme(settings.theme) === 'dark';
  return (
    <div className="flex shrink-0 items-center gap-1 border-t border-border-subtle py-2 pr-2 pl-3">
      <button
        type="button"
        onClick={() => openSettings()}
        className="inline-flex h-7.5 items-center gap-2 rounded-md px-2 text-sm font-medium text-fg-2 transition-colors duration-(--dur-fast) hover:bg-hover hover:text-fg"
      >
        <Settings size={16} strokeWidth={1.75} className="text-fg-3" aria-hidden />
        Settings
      </button>
      <span className="flex-1" />
      <IconButton label={dark ? 'Switch to Paper (light)' : 'Switch to Ink (dark)'} size={28} onClick={() => void setAppSettings({ theme: dark ? 'light' : 'dark' })}>
        {dark ? <Moon size={16} strokeWidth={1.75} /> : <Sun size={16} strokeWidth={1.75} />}
      </IconButton>
    </div>
  );
}
