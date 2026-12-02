import { useEffect, useState } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { api } from './api';

/**
 * Minimize, maximize and close, drawn by the app: the window has no title bar
 * from the system. They sit over the top right corner of every screen, as
 * small rounded buttons with round-capped strokes, the same on every system.
 */
const GLYPH = {
  minimize: <path d="M5 12h14" />,
  maximize: <rect x="5.5" y="5.5" width="13" height="13" rx="2.5" />,
  restore: <path d="M9 9V7.5A2.5 2.5 0 0 1 11.5 5H16.5A2.5 2.5 0 0 1 19 7.5V12.5A2.5 2.5 0 0 1 16.5 15H15 M5 11.5A2.5 2.5 0 0 1 7.5 9H12.5A2.5 2.5 0 0 1 15 11.5V16.5A2.5 2.5 0 0 1 12.5 19H7.5A2.5 2.5 0 0 1 5 16.5Z" />,
  close: <path d="M6 6l12 12M18 6L6 18" />,
};

function Glyph({ shape }: { shape: keyof typeof GLYPH }) {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      {GLYPH[shape]}
    </svg>
  );
}

export function WindowControls() {
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    let win;
    try {
      win = getCurrentWindow();
    } catch {
      return; // Opened in a browser, without Tauri.
    }
    const read = () => win.isMaximized().then(setMaximized, () => {});
    read();
    const unlisten = win.onResized(read);
    return () => void unlisten.then((stop) => stop());
  }, []);

  const act = (action: 'toggleMaximize' | 'close') => () => {
    try {
      void getCurrentWindow()[action]().catch(() => {});
    } catch {
      // Not in Tauri.
    }
  };

  return (
    <div className="window-controls">
      <button type="button" tabIndex={-1} aria-label="Minimizar" title="Minimizar" onClick={() => void api.minimizeWindow().catch(() => {})}>
        <Glyph shape="minimize" />
      </button>
      <button type="button" tabIndex={-1} className="is-maximize" aria-label={maximized ? 'Restaurar' : 'Maximizar'} title={maximized ? 'Restaurar' : 'Maximizar'} onClick={act('toggleMaximize')}>
        <Glyph shape={maximized ? 'restore' : 'maximize'} />
      </button>
      <button type="button" tabIndex={-1} className="is-close" aria-label="Fechar" title="Fechar" onClick={act('close')}>
        <Glyph shape="close" />
      </button>
    </div>
  );
}
