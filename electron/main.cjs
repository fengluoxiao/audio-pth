const { app, BrowserWindow, dialog, ipcMain } = require("electron");
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");

let mainWindow;
let senderProcess;

function sidecarPath() {
  const exe = process.platform === "win32" ? "audio-sidecar.exe" : "audio-sidecar";
  return path.join(__dirname, "..", "target", "debug", exe);
}

function findFfmpegPath() {
  const exe = process.platform === "win32" ? "ffmpeg.exe" : "ffmpeg";
  const root = path.join(__dirname, "..", "tmp", "ffmpeg");
  return findFile(root, exe);
}

function findPackagerPath() {
  const exe = process.platform === "win32" ? "packager.exe" : "packager";
  const root = path.join(__dirname, "..", "tmp", "tools");
  return findFile(root, exe);
}

function findMp4boxPath() {
  const exe = process.platform === "win32" ? "mp4box.exe" : "MP4Box";
  const roots = [
    path.join(__dirname, "..", "tmp", "tools"),
    "C:\\Program Files\\GPAC",
    "C:\\Program Files (x86)\\GPAC",
  ];
  for (const root of roots) {
    const found = findFile(root, exe);
    if (found) return found;
  }
  return null;
}

function findFile(root, name) {
  if (!fs.existsSync(root)) return null;
  for (const entry of fs.readdirSync(root, { withFileTypes: true })) {
    const fullPath = path.join(root, entry.name);
    if (entry.isFile() && entry.name === name) return fullPath;
    if (entry.isDirectory()) {
      const found = findFile(fullPath, name);
      if (found) return found;
    }
  }
  return null;
}

function createWindow() {
  mainWindow = new BrowserWindow({
    width: 1180,
    height: 760,
    minWidth: 980,
    minHeight: 640,
    title: "Audio Path",
    backgroundColor: "#0b0f14",
    webPreferences: {
      preload: path.join(__dirname, "preload.cjs"),
      contextIsolation: true,
      nodeIntegration: false,
    },
  });

  const devUrl = process.env.VITE_DEV_SERVER_URL || "http://127.0.0.1:5173";
  mainWindow.loadURL(devUrl);
}

app.whenReady().then(createWindow);

app.on("window-all-closed", () => {
  stopSender();
  if (process.platform !== "darwin") app.quit();
});

ipcMain.handle("dialog:openFile", async () => {
  const result = await dialog.showOpenDialog(mainWindow, {
    properties: ["openFile"],
    filters: [
      { name: "Atmos / E-AC-3", extensions: ["eac3", "ec3", "ac3"] },
      { name: "Media", extensions: ["mkv", "mp4", "m2ts"] },
      { name: "All Files", extensions: ["*"] },
    ],
  });
  return result.canceled ? null : result.filePaths[0];
});

ipcMain.handle("dialog:openFfmpeg", async () => {
  const result = await dialog.showOpenDialog(mainWindow, {
    properties: ["openFile"],
    filters: [
      { name: "FFmpeg", extensions: process.platform === "win32" ? ["exe"] : ["*"] },
      { name: "All Files", extensions: ["*"] },
    ],
  });
  return result.canceled ? null : result.filePaths[0];
});

ipcMain.handle("dialog:saveFile", async (_, defaultPath) => {
  const result = await dialog.showSaveDialog(mainWindow, {
    defaultPath: defaultPath || "recording.eac3",
    filters: [
      { name: "E-AC-3", extensions: ["eac3"] },
      { name: "All Files", extensions: ["*"] },
    ],
  });
  return result.canceled ? null : result.filePath;
});

ipcMain.handle("sidecar:index", async (_, filePath) => runSidecar(["index", filePath]));

ipcMain.handle("sidecar:senderStatus", async () => {
  const response = await fetch("http://127.0.0.1:7788/status");
  if (!response.ok) throw new Error(`sender status failed: ${response.status}`);
  return await response.json();
});

ipcMain.handle("sidecar:startSender", async (_, filePath, port = 7788, title = "Atmos Source", selectedFfmpegPath) => {
  stopSender();
  const ffmpegPath = selectedFfmpegPath || findFfmpegPath();
  const packagerPath = findPackagerPath();
  const mp4boxPath = findMp4boxPath();
  senderProcess = spawn(sidecarPath(), ["serve", filePath, "0.0.0.0", String(port), title], {
    windowsHide: true,
    cwd: path.join(__dirname, ".."),
    env: {
      ...process.env,
      ...(ffmpegPath ? { AUDIO_PTH_FFMPEG: ffmpegPath } : {}),
      ...(packagerPath ? { AUDIO_PTH_PACKAGER: packagerPath } : {}),
      ...(mp4boxPath ? { AUDIO_PTH_MP4BOX: mp4boxPath } : {}),
    },
  });

  return await new Promise((resolve, reject) => {
    let settled = false;
    senderProcess.stdout.on("data", (chunk) => {
      const text = chunk.toString();
      mainWindow?.webContents.send("sidecar:log", text);
      if (!settled && text.includes("playlistUrl")) {
        settled = true;
        try {
          resolve(JSON.parse(text.trim()));
        } catch {
          resolve({ playlistUrl: `http://127.0.0.1:${port}/stream.m3u8` });
        }
      }
    });
    senderProcess.stderr.on("data", (chunk) => mainWindow?.webContents.send("sidecar:log", chunk.toString()));
    senderProcess.on("error", reject);
    senderProcess.on("exit", (code) => {
      mainWindow?.webContents.send("sender:stopped", code);
      senderProcess = undefined;
      if (!settled) reject(new Error(`sender exited with code ${code}`));
    });
  });
});

ipcMain.handle("sidecar:stopSender", () => {
  stopSender();
  return true;
});

ipcMain.handle("sidecar:slice", async (_, source, output, startMs, endMs) => {
  return runSidecar(["slice", source, output, String(startMs), String(endMs)]);
});

ipcMain.handle("sidecar:record", async (_, url, output) => {
  return runSidecar(["record", url, output]);
});

function stopSender() {
  if (senderProcess && !senderProcess.killed) {
    senderProcess.kill();
  }
  senderProcess = undefined;
}

function runSidecar(args) {
  return new Promise((resolve, reject) => {
    const child = spawn(sidecarPath(), args, { windowsHide: true });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (chunk) => (stdout += chunk.toString()));
    child.stderr.on("data", (chunk) => (stderr += chunk.toString()));
    child.on("error", reject);
    child.on("exit", (code) => {
      if (code === 0) resolve(stdout.trim());
      else reject(new Error(stderr.trim() || `sidecar exited with code ${code}`));
    });
  });
}
