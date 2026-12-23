import { forwardRef, useEffect, useImperativeHandle, useRef, useState } from 'react';
import { Excalidraw, exportToBlob } from '@excalidraw/excalidraw';
import '@excalidraw/excalidraw/index.css';

export interface SketchCanvasHandle {
  exportPng: () => Promise<File>;
}

interface ExcalidrawApiLike {
  getSceneElements: () => readonly unknown[];
  getAppState: () => Record<string, unknown>;
  getFiles: () => Record<string, unknown>;
}

function getSystemTheme(): 'light' | 'dark' {
  if (typeof window === 'undefined' || !window.matchMedia) return 'light';
  return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
}

export const SketchCanvas = forwardRef<SketchCanvasHandle>(function SketchCanvas(_props, ref) {
  const apiRef = useRef<ExcalidrawApiLike | null>(null);
  const [theme, setTheme] = useState<'light' | 'dark'>(getSystemTheme);

  useEffect(() => {
    const mq = window.matchMedia('(prefers-color-scheme: dark)');
    const onChange = (e: MediaQueryListEvent) => setTheme(e.matches ? 'dark' : 'light');
    mq.addEventListener('change', onChange);
    return () => mq.removeEventListener('change', onChange);
  }, []);

  useImperativeHandle(ref, () => ({
    async exportPng(): Promise<File> {
      const api = apiRef.current;
      if (!api) {
        throw new Error('Drawing canvas is not ready yet.');
      }
      const elements = api.getSceneElements();
      if (elements.length === 0) {
        throw new Error('Draw something on the canvas before starting a run.');
      }
      const blob = await exportToBlob({
        elements: elements as Parameters<typeof exportToBlob>[0]['elements'],
        appState: {
          ...api.getAppState(),
          exportWithDarkMode: false,
          exportBackground: true,
          viewBackgroundColor: '#ffffff',
        } as Parameters<typeof exportToBlob>[0]['appState'],
        files: api.getFiles() as Parameters<typeof exportToBlob>[0]['files'],
        mimeType: 'image/png',
      });
      return new File([blob], 'sketch-canvas.png', { type: 'image/png' });
    },
  }));

  return (
    <div
      className="h-full w-full overflow-hidden rounded-[22px]"
      style={{
        border: '0.5px solid var(--separator)',
        background: 'var(--bg-cell)',
      }}
    >
      <Excalidraw
        theme={theme}
        excalidrawAPI={(api) => {
          apiRef.current = api as unknown as ExcalidrawApiLike;
        }}
        UIOptions={{
          canvasActions: {
            loadScene: false,
            saveToActiveFile: false,
          },
        }}
      />
    </div>
  );
});
