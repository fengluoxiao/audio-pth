/// <reference types="vite/client" />

interface Window {
  audioPath?: {
    openFile: () => Promise<string | null>;
    openFfmpeg: () => Promise<string | null>;
    saveFile: (defaultPath?: string) => Promise<string | null>;
    index: (filePath: string) => Promise<string>;
    senderStatus: () => Promise<{ file: string; bytes: number; bytesServed: number }>;
    startSender: (filePath: string, port: number, title?: string, ffmpegPath?: string) => Promise<{ playlistUrl: string; streamUrl: string }>;
    stopSender: () => Promise<boolean>;
    slice: (source: string, output: string, startMs: number, endMs: number) => Promise<string>;
    record: (url: string, output: string) => Promise<string>;
    onLog: (callback: (text: string) => void) => () => void;
  };
}
