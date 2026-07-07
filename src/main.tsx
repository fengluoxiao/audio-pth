import React, { useState } from "react";
import { createRoot } from "react-dom/client";
import { Copy, Download, FileAudio, FolderInput, Play, Radio, Save, Square } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Tabs } from "@/components/ui/tabs";
import "./styles.css";

type SenderInfo = {
  playlistUrl: string;
  streamUrl: string;
};

type SaveFormat = "eac3" | "mkv" | "mp4" | "applem4a" | "hls";

type SenderProgress = {
  bytes: number;
  bytesServed: number;
};

const isReceiverPort = window.location.port === "5174";

function App() {
  const [tab, setTab] = useState(isReceiverPort ? "receiver" : "sender");
  const [source, setSource] = useState("");
  const [ffmpegPath, setFfmpegPath] = useState("");
  const [streamName, setStreamName] = useState("杜比全景声片段");
  const [senderInfo, setSenderInfo] = useState<SenderInfo | null>(null);
  const [senderProgress, setSenderProgress] = useState<SenderProgress | null>(null);
  const [status, setStatus] = useState("就绪");
  const [playlistUrl, setPlaylistUrl] = useState("");
  const [recordUrl, setRecordUrl] = useState("");
  const [senderHost, setSenderHost] = useState("");
  const [senderPort, setSenderPort] = useState("7788");
  const [streamPath, setStreamPath] = useState("/stream.m3u8");
  const [saveFormat, setSaveFormat] = useState<SaveFormat>("applem4a");
  const [recording, setRecording] = useState(false);
  const [clipStart, setClipStart] = useState<number | null>(null);
  const [mediaUrl, setMediaUrl] = useState("");
  const audioRef = React.useRef<HTMLAudioElement | null>(null);
  const [playerDuration, setPlayerDuration] = useState(0);
  const [playerTime, setPlayerTime] = useState(0);
  const [resolvedStreamUrl, setResolvedStreamUrl] = useState("");
  const [log, setLog] = useState<string[]>([]);

  React.useEffect(() => {
    return window.audioPath?.onLog((text) => setLog((items) => [text.trim(), ...items].slice(0, 10)));
  }, []);

  React.useEffect(() => {
    if (!senderInfo || !window.audioPath) return;
    let cancelled = false;
    const timer = window.setInterval(async () => {
      try {
        const status = await window.audioPath?.senderStatus();
        if (!cancelled && status) setSenderProgress({ bytes: status.bytes, bytesServed: status.bytesServed });
      } catch {
        if (!cancelled) setSenderProgress(null);
      }
    }, 1000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [senderInfo]);

  const apiReady = Boolean(window.audioPath);
  const canSend = apiReady && source.length > 0;
  const generatedUrl = senderHost.trim()
    ? `http://${senderHost.trim().replace(/^https?:\/\//, "").replace(/\/.*$/, "")}:${senderPort.trim() || "7788"}${normalizePath(streamPath)}`
    : "";
  const currentUrl = recordUrl.trim() || generatedUrl || playlistUrl;

  async function chooseSource() {
    const file = await window.audioPath?.openFile();
    if (!file) return;
    setSource(file);
    setStatus("正在分析源文件");
    try {
      const result = await window.audioPath?.index(file);
      setLog((items) => [`索引 ${result}`, ...items].slice(0, 10));
      setStatus("源文件已就绪");
    } catch (error) {
      setStatus(error instanceof Error ? error.message : "索引失败");
    }
  }

  async function startSender() {
    if (!source) return;
    setStatus("正在启动发送端");
    try {
      const info = await window.audioPath?.startSender(source, 7788, streamName.trim() || "杜比全景声片段", ffmpegPath.trim() || undefined);
      if (info) {
        setSenderInfo(info);
        setSenderProgress({ bytes: 0, bytesServed: 0 });
        setPlaylistUrl(info.playlistUrl);
        setRecordUrl(info.streamUrl);
      }
      setStatus("发送端运行中");
    } catch (error) {
      setStatus(error instanceof Error ? error.message : "发送端启动失败");
    }
  }

  async function stopSender() {
    await window.audioPath?.stopSender();
    setSenderInfo(null);
    setSenderProgress(null);
    setStatus("发送端已停止");
  }

  async function chooseFfmpeg() {
    const file = await window.audioPath?.openFfmpeg();
    if (!file) return;
    setFfmpegPath(file);
    setStatus("ffmpeg 已选择");
  }

  async function resolvePlayableUrl(url: string) {
    if (!url.endsWith(".m3u") && !url.endsWith(".m3u8")) {
      return { streamUrl: url, duration: 0 };
    }
    const response = await fetch(url);
    if (!response.ok) throw new Error(`播放列表读取失败: HTTP ${response.status}`);
    const text = await response.text();
    const extinf = text.match(/#EXTINF:([^,]+),/);
    const duration = extinf ? Number(extinf[1]) : 0;
    const streamUrl = text
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find((line) => line && !line.startsWith("#"));
    if (!streamUrl) throw new Error("播放列表里没有音频地址");
    return { streamUrl: new URL(streamUrl, url).toString(), duration: Number.isFinite(duration) ? duration : 0 };
  }

  async function playStream() {
    if (!currentUrl) return;
    setStatus("正在加载播放地址");
    try {
      const resolved = await resolvePlayableUrl(currentUrl);
      setResolvedStreamUrl(resolved.streamUrl);
      setMediaUrl(resolved.streamUrl);
      if (resolved.duration > 0) setPlayerDuration(resolved.duration);
      setStatus("播放器已就绪");
    } catch (error) {
      setStatus(error instanceof Error ? error.message : "播放地址加载失败");
    }
  }

  async function recordStream() {
    if (!currentUrl) return;
    const nowMs = Math.max(0, Math.round(playerTime * 1000));

    if (!recording) {
      setClipStart(nowMs);
      setRecording(true);
      setStatus(`已标记开始时间 ${formatTime(nowMs / 1000)}`);
      return;
    }

    const startMs = clipStart ?? 0;
    const endMs = Math.max(nowMs, startMs + 32);
    setStatus(`正在导出 ${formatLabel(saveFormat)}：${formatTime(startMs / 1000)} - ${formatTime(endMs / 1000)}`);
    try {
      await downloadClip(startMs, endMs, saveFormat);
      setStatus(`${formatLabel(saveFormat)} 片段已下载`);
    } catch (error) {
      setStatus(error instanceof Error ? error.message : "片段下载失败");
    } finally {
      setRecording(false);
      setClipStart(null);
    }
  }

  async function downloadClip(startMs: number, endMs: number, format: SaveFormat) {
    const base = new URL(currentUrl);
    const clipUrl = new URL("/clip", base.origin);
    clipUrl.searchParams.set("startMs", String(startMs));
    clipUrl.searchParams.set("endMs", String(endMs));
    if (format !== "eac3") clipUrl.searchParams.set("format", format);
    setStatus(`请求发送端：${clipUrl.toString()}`);
    const response = await fetch(clipUrl);
    if (!response.ok) {
      const message = await response.text().catch(() => "");
      throw new Error(`发送端导出失败: HTTP ${response.status}${message ? ` - ${message}` : ""}`);
    }
    const bytes = new Uint8Array(await response.arrayBuffer());
    const disposition = response.headers.get("Content-Disposition") || "";
    const blob =
      format === "applem4a"
        ? new Blob([bytes.buffer as ArrayBuffer], { type: "audio/mp4" })
        : format === "mp4"
        ? new Blob([bytes.buffer as ArrayBuffer], { type: "video/mp4" })
        : format === "hls"
          ? new Blob([bytes.buffer as ArrayBuffer], { type: "application/zip" })
        : format === "mkv"
          ? new Blob([bytes.buffer as ArrayBuffer], { type: "video/x-matroska" })
        : new Blob([bytes.buffer as ArrayBuffer], { type: "audio/eac3" });
    const objectUrl = URL.createObjectURL(blob);
    const anchor = document.createElement("a");
    anchor.href = objectUrl;
    anchor.download = filenameFromDisposition(disposition) || defaultFilename(format);
    anchor.click();
    window.setTimeout(() => URL.revokeObjectURL(objectUrl), 5000);
    setStatus(`已下载 ${anchor.download}，大小 ${formatBytes(bytes.byteLength)}`);
  }

  async function downloadSourceFile() {
    if (!currentUrl) return;
    const base = new URL(currentUrl);
    const sourceUrl = new URL("/clip", base.origin);
    sourceUrl.searchParams.set("startMs", "0");
    sourceUrl.searchParams.set("endMs", "1");
    sourceUrl.searchParams.set("format", "source");
    setStatus(`正在直拷完整源文件：${sourceUrl.toString()}`);
    try {
      const response = await fetch(sourceUrl);
      if (!response.ok) {
        const message = await response.text().catch(() => "");
        throw new Error(`源文件下载失败: HTTP ${response.status}${message ? ` - ${message}` : ""}`);
      }
      const bytes = new Uint8Array(await response.arrayBuffer());
      const disposition = response.headers.get("Content-Disposition") || "";
      const blob = new Blob([bytes.buffer as ArrayBuffer], { type: response.headers.get("Content-Type") || "application/octet-stream" });
      const objectUrl = URL.createObjectURL(blob);
      const anchor = document.createElement("a");
      anchor.href = objectUrl;
      anchor.download = filenameFromDisposition(disposition) || "source.mp4";
      anchor.click();
      window.setTimeout(() => URL.revokeObjectURL(objectUrl), 5000);
      setStatus(`完整源文件已下载：${anchor.download}，大小 ${formatBytes(bytes.byteLength)}`);
    } catch (error) {
      setStatus(error instanceof Error ? error.message : "源文件下载失败");
    }
  }

  return (
    <main className="app-shell min-h-screen text-slate-950">
      <header className="glass-header sticky top-0 z-20">
        <div className="mx-auto flex max-w-6xl flex-col gap-4 px-4 py-4 sm:px-6 md:flex-row md:items-center md:justify-between">
          <div>
            <h1 className="text-xl font-semibold tracking-normal">音频转发</h1>
            <p className="mt-1 text-sm text-slate-500">fMP4 HLS 发送、播放与 E-AC-3/JOC 流复制导出</p>
          </div>
          {!isReceiverPort ? (
            <Tabs
              value={tab}
              onValueChange={setTab}
              items={[
                { value: "sender", label: "发送端" },
                { value: "receiver", label: "接收端" },
              ]}
            />
          ) : (
            <div className="lggc-subtle rounded-md px-3 py-2 text-sm text-sky-800">H5 接收端</div>
          )}
        </div>
      </header>

      <div className="mx-auto grid max-w-6xl gap-5 px-4 py-5 sm:px-6 lg:grid-cols-[1fr_340px]">
        <section className="space-y-5">{tab === "sender" && !isReceiverPort ? senderPanel() : receiverPanel()}</section>
        <aside className="space-y-5">
          <Card>
            <CardHeader>
              <CardTitle>状态</CardTitle>
            </CardHeader>
            <CardContent className="space-y-3">
              <p className="glass-panel rounded-md p-3 text-sm text-slate-700">{status}</p>
              <div className="rounded-md border border-amber-200/70 bg-amber-50/70 p-3 text-sm text-amber-900 backdrop-blur">
                系统声音录制不能保留 Atmos 对象。要保留对象，请用 fMP4 HLS 传输，并从发送端源文件流复制导出片段。
              </div>
            </CardContent>
          </Card>

          <Card>
            <CardHeader>
              <CardTitle>日志</CardTitle>
            </CardHeader>
            <CardContent>
              <div className="h-56 overflow-auto rounded-md border border-white/70 bg-white/48 p-3 font-mono text-xs text-slate-500 shadow-inner backdrop-blur">
                {log.length === 0 ? "暂无事件" : log.map((item, index) => <div key={`${item}-${index}`}>{item}</div>)}
              </div>
            </CardContent>
          </Card>
        </aside>
      </div>
    </main>
  );

  function senderPanel() {
    return (
      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2">
            <Radio className="h-4 w-4 text-sky-600" />
            发送端
          </CardTitle>
        </CardHeader>
        <CardContent className="space-y-5">
          <div className="grid gap-3">
            <label className="text-sm text-slate-700">发送名称</label>
            <Input value={streamName} onChange={(event) => setStreamName(event.target.value)} placeholder="给接收端显示的名称" />
          </div>

          <div className="grid gap-3">
            <label className="text-sm text-slate-700">源文件</label>
            <div className="grid gap-2 sm:grid-cols-[1fr_auto]">
              <Input value={source} readOnly placeholder="选择原始 .eac3 文件" />
              <Button variant="secondary" onClick={chooseSource} disabled={!apiReady}>
                <FolderInput className="h-4 w-4" />
                选择
              </Button>
            </div>
            {!apiReady ? (
              <div className="rounded-md border border-amber-200/70 bg-amber-50/70 p-3 text-sm text-amber-900 backdrop-blur">
                当前是浏览器预览模式，无法读取本机真实文件路径。发送端选择文件需要在桌面端运行；H5 主要用于接收端。
              </div>
            ) : null}
          </div>

          <div className="grid gap-3">
            <label className="text-sm text-slate-700">ffmpeg 路径</label>
            <div className="grid gap-2 sm:grid-cols-[1fr_auto]">
              <Input value={ffmpegPath} onChange={(event) => setFfmpegPath(event.target.value)} placeholder="选择 ffmpeg.exe，用于 MP4 封装" />
              <Button variant="secondary" onClick={chooseFfmpeg} disabled={!apiReady}>
                <FolderInput className="h-4 w-4" />
                选择
              </Button>
            </div>
            <p className="text-xs text-slate-500">用于 fMP4 HLS 切片和 MKV/MP4 封装，全部流复制，不解码、不转码。</p>
          </div>

          <div className="flex flex-wrap gap-2">
            <Button onClick={startSender} disabled={!canSend}>
              <Play className="h-4 w-4" />
              发送
            </Button>
            <Button variant="secondary" onClick={stopSender} disabled={!senderInfo}>
              <Square className="h-4 w-4" />
              停止
            </Button>
          </div>

          {senderInfo ? (
            <div className="glass-panel space-y-3 rounded-md p-4">
              <div>
                <p className="text-sm font-medium text-sky-950">接收地址</p>
                <p className="mt-1 text-sm text-sky-700">把这个地址填到接收端或手机 H5。</p>
              </div>
              <UrlBox label="M3U8 地址" value={senderInfo.playlistUrl || playlistUrl} />
              <ProgressBar progress={senderProgress} />
            </div>
          ) : null}
          <div className="glass-panel rounded-md p-3 text-sm text-slate-600">
            发送端发布 fMP4 HLS 播放列表，并在录制时按源文件音轨流复制导出，不转码、不混音。
          </div>
        </CardContent>
      </Card>
    );
  }

  function receiverPanel() {
    return (
      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2">
            <FileAudio className="h-4 w-4 text-sky-600" />
            接收端
          </CardTitle>
        </CardHeader>
        <CardContent className="space-y-5">
          <div className="glass-panel grid gap-4 rounded-md p-4">
            <div>
              <p className="text-sm font-medium text-slate-950">快速连接</p>
              <p className="mt-1 text-sm text-slate-500">通常只需要填写发送端电脑的 IP。</p>
            </div>
            <div className="grid gap-3 sm:grid-cols-[1fr_96px]">
              <div className="grid gap-2">
                <label className="text-sm text-slate-700">发送端 IP</label>
                <Input
                  value={senderHost}
                  onChange={(event) => setSenderHost(event.target.value)}
                  inputMode="decimal"
                  placeholder="例如 192.168.1.23"
                />
              </div>
              <div className="grid gap-2">
                <label className="text-sm text-slate-700">端口</label>
                <Input value={senderPort} onChange={(event) => setSenderPort(event.target.value)} inputMode="numeric" />
              </div>
            </div>
            <div className="grid gap-2">
              <label className="text-sm text-slate-700">路径</label>
              <Input value={streamPath} onChange={(event) => setStreamPath(event.target.value)} />
            </div>
            <UrlBox label="生成的接收地址" value={generatedUrl} />
          </div>

          <div className="grid gap-3">
            <label className="text-sm text-slate-700">粘贴完整地址</label>
            <Input value={recordUrl} onChange={(event) => setRecordUrl(event.target.value)} placeholder="可选，例如 http://192.168.1.23:7788/stream.m3u8" />
          </div>
          <div className="grid gap-2">
            <label className="text-sm text-slate-700">保存格式</label>
            <div className="grid grid-cols-2 gap-2 sm:grid-cols-5">
              <Button variant={saveFormat === "eac3" ? "default" : "secondary"} onClick={() => setSaveFormat("eac3")}>
                E-AC-3
              </Button>
              <Button variant={saveFormat === "mkv" ? "default" : "secondary"} onClick={() => setSaveFormat("mkv")}>
                MKV
              </Button>
              <Button variant={saveFormat === "mp4" ? "default" : "secondary"} onClick={() => setSaveFormat("mp4")}>
                fMP4
              </Button>
              <Button variant={saveFormat === "applem4a" ? "default" : "secondary"} onClick={() => setSaveFormat("applem4a")}>
                单文件 M4A
              </Button>
              <Button variant={saveFormat === "hls" ? "default" : "secondary"} onClick={() => setSaveFormat("hls")}>
                HLS 包
              </Button>
            </div>
            <p className="text-xs text-slate-500">默认导出单文件 M4A：发送端按时间切片后由 Shaka 直接封装 E-AC-3/JOC，不走浏览器录音。</p>
          </div>
          <div className="flex flex-wrap gap-2">
            <Button onClick={playStream} disabled={!currentUrl}>
              <Play className="h-4 w-4" />
              播放
            </Button>
            <Button variant="secondary" onClick={recordStream} disabled={!currentUrl}>
              <Save className="h-4 w-4" />
              {recording ? "结束并导出" : "标记开始"}
            </Button>
            <Button variant="secondary" onClick={() => window.open(currentUrl, "_blank")} disabled={!currentUrl}>
              <Download className="h-4 w-4" />
              打开 URL
            </Button>
            <Button variant="secondary" onClick={downloadSourceFile} disabled={!currentUrl}>
              <Download className="h-4 w-4" />
              下载完整源文件
            </Button>
          </div>
          {mediaUrl ? (
            <Player
              audioRef={audioRef}
              src={mediaUrl}
              duration={playerDuration}
              time={playerTime}
              onDuration={setPlayerDuration}
              onTime={setPlayerTime}
            />
          ) : null}
          <div className="rounded-md border border-emerald-200/70 bg-emerald-50/70 p-3 text-sm text-emerald-900 backdrop-blur">
            片段由发送端按源文件音轨流复制导出，接收端只负责标记时间点。
            {clipStart !== null ? <span className="block pt-1">开始时间：{formatTime(clipStart / 1000)}</span> : null}
          </div>
          {!apiReady ? (
            <div className="rounded-md border border-sky-200/70 bg-sky-50/70 p-3 text-sm text-sky-900 backdrop-blur">
              当前是 H5 模式。发送端提供 fMP4 HLS 播放列表，录制导出仍由发送端完成以保留 JOC 元数据。
            </div>
          ) : null}
        </CardContent>
      </Card>
    );
  }
}

function ProgressBar({ progress }: { progress: SenderProgress | null }) {
  const total = progress?.bytes || 0;
  const sent = progress?.bytesServed || 0;
  const percent = total > 0 ? Math.min(100, Math.round((sent / total) * 100)) : 0;

  return (
    <div className="space-y-2">
      <div className="flex items-center justify-between text-sm">
        <span className="font-medium text-slate-700">发送进度</span>
        <span className="text-slate-500">{percent}%</span>
      </div>
      <div className="h-2 overflow-hidden rounded-full bg-white">
        <div className="h-full rounded-full bg-sky-600 transition-all" style={{ width: `${percent}%` }} />
      </div>
      <p className="text-xs text-slate-500">
        已发送 {formatBytes(sent)} / {formatBytes(total)}
      </p>
    </div>
  );
}

function Player({
  audioRef,
  src,
  duration,
  time,
  onDuration,
  onTime,
}: {
  audioRef: React.RefObject<HTMLAudioElement>;
  src: string;
  duration: number;
  time: number;
  onDuration: (value: number) => void;
  onTime: (value: number) => void;
}) {
  const effectiveDuration = duration || audioRef.current?.duration || 0;

  function seek(value: string) {
    const nextTime = Number(value);
    if (!Number.isFinite(nextTime)) return;
    if (audioRef.current) audioRef.current.currentTime = nextTime;
    onTime(nextTime);
  }

  return (
    <div className="glass-panel space-y-3 rounded-md p-3">
      <audio
        ref={audioRef}
        className="w-full"
        controls
        src={src}
        onLoadedMetadata={(event) => {
          const nativeDuration = event.currentTarget.duration;
          if (Number.isFinite(nativeDuration) && nativeDuration > 0) onDuration(nativeDuration);
        }}
        onTimeUpdate={(event) => onTime(event.currentTarget.currentTime)}
      >
        <a href={src}>打开音频流</a>
      </audio>
      <div className="space-y-2">
        <div className="flex items-center justify-between text-xs text-slate-500">
          <span>{formatTime(time)}</span>
          <span>{formatTime(effectiveDuration)}</span>
        </div>
        <input
          className="w-full accent-sky-600"
          type="range"
          min={0}
          max={Math.max(0, Math.floor(effectiveDuration))}
          step={0.1}
          value={Math.min(time, effectiveDuration || time)}
          onChange={(event) => seek(event.target.value)}
          disabled={!effectiveDuration}
        />
      </div>
    </div>
  );
}

function formatTime(value: number) {
  if (!Number.isFinite(value) || value <= 0) return "00:00";
  const totalSeconds = Math.floor(value);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) {
    return `${hours}:${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
  }
  return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

function formatBytes(value: number) {
  if (!Number.isFinite(value) || value <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB"];
  let size = value;
  let unit = 0;
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024;
    unit += 1;
  }
  return `${size.toFixed(unit === 0 ? 0 : 1)} ${units[unit]}`;
}

function formatLabel(format: SaveFormat) {
  if (format === "applem4a") return "单文件 M4A";
  if (format === "mp4") return "fMP4";
  if (format === "mkv") return "MKV";
  if (format === "hls") return "HLS 包";
  return "E-AC-3";
}

function defaultFilename(format: SaveFormat) {
  if (format === "mp4") return "clip-fmp4.mp4";
  if (format === "applem4a") return "clip-apple.m4a";
  if (format === "mkv") return "clip.mkv";
  if (format === "hls") return "clip-hls.zip";
  return "clip.eac3";
}

function filenameFromDisposition(value: string) {
  const utf8 = value.match(/filename\*=UTF-8''([^;]+)/i);
  if (utf8?.[1]) return decodeURIComponent(utf8[1]);
  const ascii = value.match(/filename="?([^";]+)"?/i);
  return ascii?.[1] || "";
}

function normalizePath(value: string) {
  const trimmed = value.trim() || "/stream.m3u8";
  return trimmed.startsWith("/") ? trimmed : `/${trimmed}`;
}

function UrlBox({ label, value }: { label: string; value: string }) {
  return (
    <div className="grid gap-2">
      <label className="text-sm text-slate-700">{label}</label>
      <div className="grid gap-2 sm:grid-cols-[1fr_auto]">
        <Input value={value} readOnly />
        <Button variant="secondary" onClick={() => navigator.clipboard.writeText(value)} disabled={!value}>
          <Copy className="h-4 w-4" />
          复制
        </Button>
      </div>
    </div>
  );
}

createRoot(document.getElementById("root")!).render(<App />);
