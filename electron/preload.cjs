const { contextBridge, ipcRenderer } = require("electron");

contextBridge.exposeInMainWorld("audioPath", {
  openFile: () => ipcRenderer.invoke("dialog:openFile"),
  openFfmpeg: () => ipcRenderer.invoke("dialog:openFfmpeg"),
  saveFile: (defaultPath) => ipcRenderer.invoke("dialog:saveFile", defaultPath),
  index: (filePath) => ipcRenderer.invoke("sidecar:index", filePath),
  senderStatus: () => ipcRenderer.invoke("sidecar:senderStatus"),
  startSender: (filePath, port, title, ffmpegPath) => ipcRenderer.invoke("sidecar:startSender", filePath, port, title, ffmpegPath),
  stopSender: () => ipcRenderer.invoke("sidecar:stopSender"),
  slice: (source, output, startMs, endMs) => ipcRenderer.invoke("sidecar:slice", source, output, startMs, endMs),
  record: (url, output) => ipcRenderer.invoke("sidecar:record", url, output),
  onLog: (callback) => {
    const handler = (_, text) => callback(text);
    ipcRenderer.on("sidecar:log", handler);
    return () => ipcRenderer.removeListener("sidecar:log", handler);
  },
});
