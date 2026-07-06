use audio_core::{copy_byte_range, index_eac3_file, slice_eac3_by_time};
use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("index") => {
            let source = required(&args, 2, "source file")?;
            let index = index_eac3_file(source)?;
            println!(
                "{{\"frames\":{},\"bytes\":{},\"durationMs\":{}}}",
                index.frames.len(),
                index.total_bytes,
                index.duration_ms()
            );
        }
        Some("slice") => {
            let source = required(&args, 2, "source file")?;
            let output = required(&args, 3, "output file")?;
            let start_ms = required(&args, 4, "start ms")?.parse::<u64>()?;
            let end_ms = required(&args, 5, "end ms")?.parse::<u64>()?;
            let (start, end) = slice_eac3_by_time(source, output, start_ms, end_ms)?;
            println!("{{\"startByte\":{start},\"endByte\":{end}}}");
        }
        Some("record") => {
            let url = required(&args, 2, "stream url")?;
            let output = required(&args, 3, "output file")?;
            record_http_stream(url, output)?;
        }
        Some("clip") => {
            let source = PathBuf::from(required(&args, 2, "source file")?);
            let output = PathBuf::from(required(&args, 3, "output file")?);
            let start_ms = required(&args, 4, "start ms")?.parse::<u64>()?;
            let end_ms = required(&args, 5, "end ms")?.parse::<u64>()?;
            export_clip_file(&source, &output, start_ms, end_ms)?;
        }
        Some("serve") => {
            let source = PathBuf::from(required(&args, 2, "source file")?);
            let host = args.get(3).map(String::as_str).unwrap_or("0.0.0.0");
            let port = args
                .get(4)
                .map(String::as_str)
                .unwrap_or("7788")
                .parse::<u16>()?;
            let title = args.get(5).map(String::as_str).unwrap_or("Atmos Source");
            serve(source, host, port, title)?;
        }
        _ => print_help(),
    }

    Ok(())
}

fn required<'a>(args: &'a [String], index: usize, label: &str) -> Result<&'a str, String> {
    args.get(index)
        .map(String::as_str)
        .ok_or_else(|| format!("missing {label}"))
}

fn print_help() {
    println!("audio-sidecar");
    println!("  index <source.eac3>");
    println!("  slice <source.eac3> <output.eac3> <start-ms> <end-ms>");
    println!("  clip <source> <output.eac3|output.mp4> <start-ms> <end-ms>");
    println!("  serve <source.eac3> [host] [port]");
    println!("  record <http-url> <output.eac3>");
}

fn export_clip_file(source: &Path, output: &Path, start_ms: u64, end_ms: u64) -> io::Result<()> {
    let format = output
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("eac3");
    if is_container_source(source) {
        return export_container_clip_file(source, output, start_ms, end_ms, format);
    }
    if format.eq_ignore_ascii_case("mp4") {
        let index = index_eac3_file(source).map_err(|err| io::Error::new(io::ErrorKind::Other, err))?;
        let (start, end) = index
            .byte_range_for_time(start_ms, end_ms)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid clip range"))?;
        let bytes = mux_raw_eac3_range_to_mp4(source, start, end)?;
        fs::write(output, bytes)?;
        return Ok(());
    }
    slice_eac3_by_time(source, output, start_ms, end_ms)
        .map(|_| ())
        .map_err(|err| io::Error::new(io::ErrorKind::Other, err))
}

fn export_container_clip_file(
    source: &Path,
    output: &Path,
    start_ms: u64,
    end_ms: u64,
    format: &str,
) -> io::Result<()> {
    let ffmpeg = find_ffmpeg().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "ffmpeg not found; set AUDIO_PTH_FFMPEG or choose ffmpeg in sender",
        )
    })?;
    let start = format_seconds(start_ms);
    let duration = format_seconds(end_ms.saturating_sub(start_ms));
    let is_mp4 = format.eq_ignore_ascii_case("mp4");
    let mut command = Command::new(&ffmpeg);
    command
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args(["-ss", &start])
        .arg("-i")
        .arg(source)
        .args(["-t", &duration, "-map", "0:a:0", "-c", "copy"]);
    if is_mp4 {
        command.args(["-movflags", "+faststart"]);
    } else {
        command.args(["-f", "eac3"]);
    }
    let result = command.arg(output).output()?;
    if !result.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!(
                "ffmpeg container clip failed: {}",
                String::from_utf8_lossy(&result.stderr)
            ),
        ));
    }
    if is_mp4 {
        let mut body = fs::read(output)?;
        ensure_dolby_brand(&mut body);
        fs::write(output, body)?;
    }
    Ok(())
}

fn mux_raw_eac3_range_to_mp4(source: &Path, start: u64, end: u64) -> io::Result<Vec<u8>> {
    let ffmpeg = find_ffmpeg().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "ffmpeg not found; set AUDIO_PTH_FFMPEG or choose ffmpeg in sender",
        )
    })?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let base = env::temp_dir().join(format!("audio-pth-cli-{stamp}-{}", std::process::id()));
    fs::create_dir_all(&base)?;
    let eac3_path = base.join("clip.eac3");
    let mp4_path = base.join("clip.mp4");
    let result = (|| -> io::Result<Vec<u8>> {
        copy_byte_range(source, &eac3_path, start, end)
            .map_err(|err| io::Error::new(io::ErrorKind::Other, err))?;
        let output = Command::new(&ffmpeg)
            .args(["-y", "-hide_banner", "-loglevel", "error", "-f", "eac3", "-i"])
            .arg(&eac3_path)
            .args(["-c", "copy", "-movflags", "+faststart"])
            .arg(&mp4_path)
            .output()?;
        if !output.status.success() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("ffmpeg mp4 mux failed: {}", String::from_utf8_lossy(&output.stderr)),
            ));
        }
        let mut body = fs::read(&mp4_path)?;
        ensure_dolby_brand(&mut body);
        Ok(body)
    })();
    let _ = fs::remove_dir_all(&base);
    result
}

fn serve(source: PathBuf, host: &str, port: u16, title: &str) -> io::Result<()> {
    let listener = TcpListener::bind((host, port))?;
    let source = Arc::new(source);
    let file_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("source.eac3")
        .to_string();
    let title = Arc::new(title.to_string());
    let duration_ms = index_eac3_file(source.as_ref())
        .map(|index| index.duration_ms())
        .unwrap_or(0);
    let bytes_served = Arc::new(AtomicU64::new(0));

    println!(
        "{{\"playlistUrl\":\"http://127.0.0.1:{port}/stream.m3u\",\"streamUrl\":\"http://127.0.0.1:{port}/stream/{file_name}\"}}"
    );

    for incoming in listener.incoming() {
        let stream = incoming?;
        let source = Arc::clone(&source);
        let file_name = file_name.clone();
        let title = Arc::clone(&title);
        let bytes_served = Arc::clone(&bytes_served);
        thread::spawn(move || {
            if let Err(err) = handle_client(stream, &source, &file_name, &title, duration_ms, &bytes_served, port) {
                eprintln!("client error: {err}");
            }
        });
    }

    Ok(())
}

fn handle_client(
    mut stream: TcpStream,
    source: &Path,
    file_name: &str,
    title: &str,
    duration_ms: u64,
    bytes_served: &AtomicU64,
    port: u16,
) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut range_header = None;
    let mut host_header = format!("127.0.0.1:{port}");

    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some(value) = trimmed.strip_prefix("Range:") {
            range_header = Some(value.trim().to_string());
        }
        if let Some(value) = trimmed.strip_prefix("Host:") {
            host_header = value.trim().to_string();
        }
    }

    let method = request.split_whitespace().next().unwrap_or("GET");
    let path = request.split_whitespace().nth(1).unwrap_or("/");
    if method == "OPTIONS" {
        return write_response(&mut stream, "204 No Content", "text/plain", b"", &[]);
    }

    match path {
        "/" | "/stream.m3u" => {
            let body = format!(
                "#EXTM3U\n#EXTINF:{:.3},{title}\nhttp://{host_header}/stream/{file_name}\n",
                duration_ms as f64 / 1000.0
            );
            write_response(
                &mut stream,
                "200 OK",
                "audio/x-mpegurl",
                body.as_bytes(),
                &[("Cache-Control", "no-store")],
            )
        }
        path if path.starts_with("/stream/") => write_file_response(&mut stream, source, range_header, bytes_served),
        path if path.starts_with("/clip") => write_clip_response(&mut stream, source, path),
        "/status" => {
            let metadata = source.metadata()?;
            let body = format!(
                "{{\"file\":\"{}\",\"bytes\":{},\"bytesServed\":{},\"durationMs\":{}}}",
                json_escape(&source.display().to_string()),
                metadata.len(),
                bytes_served.load(Ordering::Relaxed),
                duration_ms
            );
            write_response(
                &mut stream,
                "200 OK",
                "application/json",
                body.as_bytes(),
                &[("Cache-Control", "no-store")],
            )
        }
        _ => write_response(&mut stream, "404 Not Found", "text/plain", b"not found", &[]),
    }
}

fn write_clip_response(stream: &mut TcpStream, source: &Path, path: &str) -> io::Result<()> {
    let params = query_params(path);
    let format = params
        .iter()
        .find(|(key, _)| key == "format")
        .map(|(_, value)| value.as_str())
        .unwrap_or("eac3");
    let start_ms = params
        .iter()
        .find(|(key, _)| key == "startMs")
        .and_then(|(_, value)| value.parse::<u64>().ok())
        .unwrap_or(0);
    let end_ms = params
        .iter()
        .find(|(key, _)| key == "endMs")
        .and_then(|(_, value)| value.parse::<u64>().ok())
        .unwrap_or(0);
    if end_ms <= start_ms {
        return write_response(stream, "400 Bad Request", "text/plain", b"invalid time range", &[]);
    }

    if is_container_source(source) {
        return write_container_clip_response(stream, source, start_ms, end_ms, format);
    }

    let index = index_eac3_file(source).map_err(|err| io::Error::new(io::ErrorKind::Other, err))?;
    let (start, end) = index
        .byte_range_for_time(start_ms, end_ms)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid clip range"))?;

    if format.eq_ignore_ascii_case("mp4") {
        return write_clip_mp4_response(stream, source, start, end);
    }

    let mut file = File::open(source)?;
    let content_len = end - start;
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: audio/eac3\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Range, Content-Type\r\nAccess-Control-Expose-Headers: Content-Length\r\nContent-Disposition: attachment; filename=\"clip.eac3\"\r\nContent-Length: {content_len}\r\nConnection: close\r\n\r\n"
    )?;
    file.seek(SeekFrom::Start(start))?;
    let mut remaining = content_len;
    let mut buffer = [0u8; 64 * 1024];
    while remaining > 0 {
        let read_size = remaining.min(buffer.len() as u64) as usize;
        let read = file.read(&mut buffer[..read_size])?;
        if read == 0 {
            break;
        }
        stream.write_all(&buffer[..read])?;
        remaining -= read as u64;
    }
    Ok(())
}

fn write_container_clip_response(
    stream: &mut TcpStream,
    source: &Path,
    start_ms: u64,
    end_ms: u64,
    format: &str,
) -> io::Result<()> {
    let Some(ffmpeg) = find_ffmpeg() else {
        return write_response(
            stream,
            "500 Internal Server Error",
            "text/plain",
            b"ffmpeg not found; container source export needs ffmpeg",
            &[],
        );
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let base = env::temp_dir().join(format!("audio-pth-container-{stamp}-{}", std::process::id()));
    fs::create_dir_all(&base)?;
    let is_mp4 = format.eq_ignore_ascii_case("mp4");
    let output_path = base.join(if is_mp4 { "clip.mp4" } else { "clip.eac3" });
    let start = format_seconds(start_ms);
    let duration = format_seconds(end_ms.saturating_sub(start_ms));

    let result = (|| -> io::Result<Vec<u8>> {
        let mut command = Command::new(&ffmpeg);
        command
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .args(["-ss", &start])
            .arg("-i")
            .arg(source)
            .args(["-t", &duration, "-map", "0:a:0", "-c", "copy"]);
        if is_mp4 {
            command.args(["-movflags", "+faststart"]);
        } else {
            command.args(["-f", "eac3"]);
        }
        let output = command.arg(&output_path).output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("ffmpeg container clip failed: {stderr}"),
            ));
        }
        let mut body = fs::read(&output_path)?;
        if is_mp4 {
            ensure_dolby_brand(&mut body);
        }
        Ok(body)
    })();

    let _ = fs::remove_dir_all(&base);
    let body = match result {
        Ok(body) => body,
        Err(err) => {
            let message = format!("container export failed: {err}");
            return write_response(
                stream,
                "500 Internal Server Error",
                "text/plain",
                message.as_bytes(),
                &[],
            );
        }
    };
    let (content_type, file_name) = if is_mp4 {
        ("video/mp4", "clip.mp4")
    } else {
        ("audio/eac3", "clip.eac3")
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Range, Content-Type\r\nAccess-Control-Expose-Headers: Content-Length\r\nContent-Disposition: attachment; filename=\"{file_name}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

fn is_container_source(source: &Path) -> bool {
    matches!(
        source
            .extension()
            .and_then(|extension| extension.to_str())
            .map(|extension| extension.to_ascii_lowercase())
            .as_deref(),
        Some("mp4" | "m4a" | "mov" | "mkv" | "m2ts" | "ts")
    )
}

fn format_seconds(milliseconds: u64) -> String {
    format!("{:.3}", milliseconds as f64 / 1000.0)
}

fn write_clip_mp4_response(stream: &mut TcpStream, source: &Path, start: u64, end: u64) -> io::Result<()> {
    let Some(ffmpeg) = find_ffmpeg() else {
        return write_response(
            stream,
            "500 Internal Server Error",
            "text/plain",
            b"ffmpeg not found; MP4 export needs ffmpeg",
            &[],
        );
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let base = env::temp_dir().join(format!("audio-pth-{stamp}-{}", std::process::id()));
    fs::create_dir_all(&base)?;
    let eac3_path = base.join("clip.eac3");
    let mp4_path = base.join("clip.mp4");

    let result = (|| -> io::Result<Vec<u8>> {
        copy_byte_range(source, &eac3_path, start, end)
            .map_err(|err| io::Error::new(io::ErrorKind::Other, err))?;
        let output = Command::new(&ffmpeg)
            .args([
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "eac3",
                "-i",
            ])
            .arg(&eac3_path)
            .args(["-c", "copy", "-movflags", "+faststart"])
            .arg(&mp4_path)
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("ffmpeg mp4 mux failed: {stderr}"),
            ));
        }
        let mut mp4 = fs::read(&mp4_path)?;
        ensure_dolby_brand(&mut mp4);
        Ok(mp4)
    })();

    let _ = fs::remove_dir_all(&base);
    let body = match result {
        Ok(body) => body,
        Err(err) => {
            let message = format!("mp4 export failed: {err}");
            return write_response(
                stream,
                "500 Internal Server Error",
                "text/plain",
                message.as_bytes(),
                &[],
            );
        }
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Range, Content-Type\r\nAccess-Control-Expose-Headers: Content-Length\r\nContent-Disposition: attachment; filename=\"clip.mp4\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

fn find_ffmpeg() -> Option<PathBuf> {
    if let Ok(path) = env::var("AUDIO_PTH_FFMPEG") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Some(path);
        }
    }
    let exe_name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let candidates = [
        env::current_dir().ok()?.join("tmp").join("ffmpeg"),
        env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf))?
            .join("..")
            .join("..")
            .join("tmp")
            .join("ffmpeg"),
    ];
    for root in candidates {
        if let Some(path) = find_file_recursive(&root, exe_name) {
            return Some(path);
        }
    }
    None
}

fn find_file_recursive(root: &Path, file_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_name().and_then(|name| name.to_str()) == Some(file_name) {
            return Some(path);
        }
        if path.is_dir() {
            if let Some(found) = find_file_recursive(&path, file_name) {
                return Some(found);
            }
        }
    }
    None
}

fn ensure_dolby_brand(mp4: &mut [u8]) {
    if mp4.len() < 24 || &mp4[4..8] != b"ftyp" {
        return;
    }
    let ftyp_size = u32::from_be_bytes([mp4[0], mp4[1], mp4[2], mp4[3]]) as usize;
    if ftyp_size > mp4.len() || ftyp_size < 20 {
        return;
    }

    let compatible_start = 16;
    let compatible_end = ftyp_size;
    if mp4[compatible_start..compatible_end]
        .chunks_exact(4)
        .any(|brand| brand == b"dby1")
    {
        return;
    }

    for brand in mp4[compatible_start..compatible_end].chunks_exact_mut(4) {
        if brand == b"iso2" {
            brand.copy_from_slice(b"dby1");
            return;
        }
    }

    if compatible_end >= compatible_start + 4 {
        mp4[compatible_end - 4..compatible_end].copy_from_slice(b"dby1");
    }
}

fn query_params(path: &str) -> Vec<(String, String)> {
    let Some((_, query)) = path.split_once('?') else {
        return Vec::new();
    };
    query
        .split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            Some((url_decode(key), url_decode(value)))
        })
        .collect()
}

fn url_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = u8::from_str_radix(&value[i + 1..i + 3], 16) {
                output.push(hex);
                i += 3;
                continue;
            }
        }
        output.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&output).to_string()
}

fn write_file_response(
    stream: &mut TcpStream,
    source: &Path,
    range_header: Option<String>,
    bytes_served: &AtomicU64,
) -> io::Result<()> {
    let mut file = File::open(source)?;
    let len = file.metadata()?.len();
    let (status, start, end) = parse_range(range_header.as_deref(), len)
        .map(|(start, end)| ("206 Partial Content", start, end))
        .unwrap_or(("200 OK", 0, len));

    let content_len = end.saturating_sub(start);
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: audio/eac3\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Range, Content-Type\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges\r\nAccept-Ranges: bytes\r\nContent-Length: {content_len}\r\n"
    )?;
    if status.starts_with("206") {
        write!(stream, "Content-Range: bytes {start}-{}/{}\r\n", end - 1, len)?;
    }
    write!(stream, "Connection: close\r\n\r\n")?;

    file.seek(SeekFrom::Start(start))?;
    copy_exact_len(&mut file, stream, content_len, bytes_served)?;
    Ok(())
}

fn parse_range(header: Option<&str>, len: u64) -> Option<(u64, u64)> {
    let header = header?.strip_prefix("bytes=")?;
    let (start, end) = header.split_once('-')?;
    let start = start.parse::<u64>().ok()?;
    let end = if end.is_empty() {
        len
    } else {
        end.parse::<u64>().ok()?.saturating_add(1).min(len)
    };
    if start < end && end <= len {
        Some((start, end))
    } else {
        None
    }
}

fn copy_exact_len(
    input: &mut File,
    output: &mut TcpStream,
    mut remaining: u64,
    bytes_served: &AtomicU64,
) -> io::Result<()> {
    let mut buffer = [0u8; 64 * 1024];
    while remaining > 0 {
        let read_size = remaining.min(buffer.len() as u64) as usize;
        let read = input.read(&mut buffer[..read_size])?;
        if read == 0 {
            break;
        }
        output.write_all(&buffer[..read])?;
        bytes_served.fetch_add(read as u64, Ordering::Relaxed);
        remaining -= read as u64;
    }
    Ok(())
}

fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    headers: &[(&str, &str)],
) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Range, Content-Type\r\nAccess-Control-Expose-Headers: Content-Length, Content-Range, Accept-Ranges\r\nContent-Length: {}\r\n",
        body.len()
    )?;
    for (name, value) in headers {
        write!(stream, "{name}: {value}\r\n")?;
    }
    write!(stream, "Connection: close\r\n\r\n")?;
    stream.write_all(body)
}

fn record_http_stream(url: &str, output: &str) -> io::Result<()> {
    let (host, port, path) = parse_http_url(url)?;
    let mut stream = TcpStream::connect((host.as_str(), port))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )?;

    let mut reader = BufReader::new(stream);
    let mut status = String::new();
    reader.read_line(&mut status)?;
    if !status.contains("200") && !status.contains("206") {
        return Err(io::Error::new(io::ErrorKind::Other, status));
    }
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        if line.trim_end().is_empty() {
            break;
        }
    }

    let mut out = File::create(output)?;
    io::copy(&mut reader, &mut out)?;
    Ok(())
}

fn parse_http_url(url: &str) -> io::Result<(String, u16, String)> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "only http:// URLs are supported"))?;
    let (host_port, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (host, port) = host_port
        .split_once(':')
        .map(|(h, p)| (h.to_string(), p.parse::<u16>().unwrap_or(80)))
        .unwrap_or((host_port.to_string(), 80));
    Ok((host, port, format!("/{path}")))
}

fn json_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[allow(dead_code)]
fn _copy_range_for_future(source: &Path, output: &Path, start: u64, end: u64) -> io::Result<()> {
    copy_byte_range(source, output, start, end)
        .map_err(|err| io::Error::new(io::ErrorKind::Other, err))
}
