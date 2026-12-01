import { useEffect } from 'react';
import { useAppSettings } from '@/lib/api';
import { applyAppearance, watchSystemTheme } from '@/lib/appearance';
import { getBridge } from '@/lib/bridge';

/**
 * Applies app settings to <html> (data-theme always explicit, density, reading font, motion,
 * sizes, zoom, Windows caption colors) and follows the OS theme for "system". Lane "ui".
 */
export function ThemeController() {
  const settings = useAppSettings();
  useEffect(() => {
    applyAppearance(settings, getBridge());
    if (settings.theme !== 'system') return;
    return watchSystemTheme(() => applyAppearance(settings, getBridge()));
  }, [settings]);
  return null;
}
