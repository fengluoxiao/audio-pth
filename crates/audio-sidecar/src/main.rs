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
    println!("  clip <source> <output.eac3|output.mkv|output.mp4|output.m4a|output.zip> <start-ms> <end-ms>");
    println!("  serve <source> [host] [port]");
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
    if is_single_file_container_format(format) {
        let index = index_eac3_file(source).map_err(|err| io::Error::new(io::ErrorKind::Other, err))?;
        let (start, end) = index
            .byte_range_for_time(start_ms, end_ms)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid clip range"))?;
        let bytes = mux_raw_eac3_range_to_container(source, start, end, format)?;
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
    let is_mp4 = is_fmp4_format(format);
    let is_apple_mp4 = is_apple_mp4_format(format);
    let is_mkv = format.eq_ignore_ascii_case("mkv");
    let is_hls = format.eq_ignore_ascii_case("hls") || format.eq_ignore_ascii_case("zip");
    if is_hls {
        let body = export_hls_clip_zip(source, start_ms, end_ms)?;
        fs::write(output, body)?;
        return Ok(());
    }
    if is_apple_mp4 {
        let body = export_apple_mp4_clip_with_mp4box(source, start_ms, end_ms)?;
        fs::write(output, body)?;
        return Ok(());
    }

    let ffmpeg = find_ffmpeg().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "ffmpeg not found; set AUDIO_PTH_FFMPEG or choose ffmpeg in sender",
        )
    })?;
    let start = format_seconds(start_ms);
    let duration = format_seconds(end_ms.saturating_sub(start_ms));
    let mut command = Command::new(&ffmpeg);
    command
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args(["-ss", &start])
        .arg("-i")
        .arg(source)
        .args(["-t", &duration, "-map", "0:a:0", "-c", "copy"]);
    if is_mp4 {
        command.args(["-movflags", "+frag_keyframe+delay_moov+default_base_moof"]);
    } else if !is_mkv {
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

fn mux_raw_eac3_range_to_container(source: &Path, start: u64, end: u64, format: &str) -> io::Result<Vec<u8>> {
    if is_apple_mp4_format(format) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Apple MP4 export needs an MP4/M4A source; raw E-AC-3 is not supported in the no-ffmpeg path",
        ));
    }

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
    let output_path = base.join(if format.eq_ignore_ascii_case("mkv") { "clip.mkv" } else { "clip.mp4" });
    let result = (|| -> io::Result<Vec<u8>> {
        copy_byte_range(source, &eac3_path, start, end)
            .map_err(|err| io::Error::new(io::ErrorKind::Other, err))?;
        let mut command = Command::new(&ffmpeg);
        command
            .args(["-y", "-hide_banner", "-loglevel", "error", "-f", "eac3", "-i"])
            .arg(&eac3_path)
            .args(["-c", "copy"]);
        if is_fmp4_format(format) {
            command.args(["-movflags", "+frag_keyframe+delay_moov+default_base_moof"]);
        }
        let output = command.arg(&output_path).output()?;
        if !output.status.success() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("ffmpeg mux failed: {}", String::from_utf8_lossy(&output.stderr)),
            ));
        }
        let mut body = fs::read(&output_path)?;
        if is_fmp4_format(format) {
            ensure_dolby_brand(&mut body);
        }
        Ok(body)
    })();
    let _ = fs::remove_dir_all(&base);
    result
}

fn serve(source: PathBuf, host: &str, port: u16, title: &str) -> io::Result<()> {
    let listener = TcpListener::bind((host, port))?;
    let hls_dir = if is_container_source(&source) {
        match prepare_fmp4_hls(&source) {
            Ok(dir) => Some(dir),
            Err(err) => {
                eprintln!("hls prepare failed, falling back to direct source stream: {err}");
                None
            }
        }
    } else {
        None
    };
    let source = Arc::new(source);
    let hls_dir = Arc::new(hls_dir);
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
        "{{\"playlistUrl\":\"http://127.0.0.1:{port}/stream.m3u8\",\"streamUrl\":\"http://127.0.0.1:{port}/stream/{file_name}\"}}"
    );

    for incoming in listener.incoming() {
        let stream = incoming?;
        let source = Arc::clone(&source);
        let file_name = file_name.clone();
        let title = Arc::clone(&title);
        let hls_dir = Arc::clone(&hls_dir);
        let bytes_served = Arc::clone(&bytes_served);
        thread::spawn(move || {
            if let Err(err) = handle_client(stream, &source, &file_name, &title, duration_ms, &bytes_served, port, hls_dir.as_deref()) {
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
    hls_dir: Option<&Path>,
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
        "/" | "/stream.m3u" | "/stream.m3u8" => {
            if hls_dir.is_some() {
                return write_hls_master(&mut stream);
            }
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
        path if path.starts_with("/hls/") => {
            if let Some(dir) = hls_dir {
                write_hls_file_response(&mut stream, dir, path)
            } else {
                write_response(&mut stream, "404 Not Found", "text/plain", b"hls not prepared", &[])
            }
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
    if format.eq_ignore_ascii_case("source") {
        return write_source_download_response(stream, source);
    }
    eprintln!(
        "clip request format={format} startMs={start_ms} endMs={end_ms} source={}",
        source.display()
    );

    if is_container_source(source) {
        return write_container_clip_response(stream, source, start_ms, end_ms, format);
    }

    let index = index_eac3_file(source).map_err(|err| io::Error::new(io::ErrorKind::Other, err))?;
    let (start, end) = index
        .byte_range_for_time(start_ms, end_ms)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid clip range"))?;

    if is_single_file_container_format(format) {
        return write_clip_container_response(stream, source, start, end, format);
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

fn write_source_download_response(stream: &mut TcpStream, source: &Path) -> io::Result<()> {
    let mut file = File::open(source)?;
    let len = file.metadata()?.len();
    let file_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("source.mp4");
    let content_type = if file_name.ends_with(".m4a") {
        "audio/mp4"
    } else if file_name.ends_with(".mp4") {
        "video/mp4"
    } else if file_name.ends_with(".mkv") {
        "video/x-matroska"
    } else {
        "application/octet-stream"
    };
    eprintln!("source copy download bytes={len} source={}", source.display());
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Range, Content-Type\r\nAccess-Control-Expose-Headers: Content-Length\r\nContent-Disposition: attachment; filename=\"{}\"\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n",
        sanitize_header_value(file_name)
    )?;
    io::copy(&mut file, stream)?;
    Ok(())
}

fn write_container_clip_response(
    stream: &mut TcpStream,
    source: &Path,
    start_ms: u64,
    end_ms: u64,
    format: &str,
) -> io::Result<()> {
    if is_apple_mp4_format(format) {
        return write_apple_mp4_clip_response(stream, source, start_ms, end_ms);
    }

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
    let is_mp4 = is_fmp4_format(format);
    let is_mkv = format.eq_ignore_ascii_case("mkv");
    let is_hls = format.eq_ignore_ascii_case("hls") || format.eq_ignore_ascii_case("zip");
    if is_hls {
        return write_hls_clip_zip_response(stream, source, start_ms, end_ms);
    }
    let output_path = base.join(if is_mp4 {
        "clip.mp4"
    } else if is_mkv {
        "clip.mkv"
    } else {
        "clip.eac3"
    });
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
            command.args(["-movflags", "+frag_keyframe+delay_moov+default_base_moof"]);
        } else if !is_mkv {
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
        ("video/mp4", "clip-fmp4.mp4")
    } else if is_mkv {
        ("video/x-matroska", "clip.mkv")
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

fn write_apple_mp4_clip_response(
    stream: &mut TcpStream,
    source: &Path,
    start_ms: u64,
    end_ms: u64,
) -> io::Result<()> {
    let body = match export_apple_mp4_clip_with_mp4box(source, start_ms, end_ms) {
        Ok(body) => body,
        Err(err) => {
            let message = format!("Apple MP4 export failed: {err}");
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
        "HTTP/1.1 200 OK\r\nContent-Type: audio/mp4\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Range, Content-Type\r\nAccess-Control-Expose-Headers: Content-Length\r\nContent-Disposition: attachment; filename=\"clip-apple.m4a\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

fn export_apple_mp4_clip_with_mp4box(source: &Path, start_ms: u64, end_ms: u64) -> io::Result<Vec<u8>> {
    let packager = find_packager().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Shaka Packager not found; set AUDIO_PTH_PACKAGER or put packager.exe in tmp/tools",
        )
    })?;
    let ffmpeg = find_ffmpeg().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "ffmpeg not found; single-file clip export needs ffmpeg for time slicing",
        )
    })?;
    eprintln!(
        "Apple M4A single-file export via Shaka: source={} startMs={start_ms} endMs={end_ms}",
        source.display()
    );
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let base = env::temp_dir().join(format!("audio-pth-shaka-single-{stamp}-{}", std::process::id()));
    fs::create_dir_all(&base)?;
    let result = export_single_m4a_with_shaka(source, &ffmpeg, &packager, &base, start_ms, end_ms);
    let _ = fs::remove_dir_all(&base);
    result
}

fn export_single_m4a_with_shaka(
    source: &Path,
    ffmpeg: &Path,
    packager: &Path,
    base: &Path,
    start_ms: u64,
    end_ms: u64,
) -> io::Result<Vec<u8>> {
    let clip = base.join("clip.mp4");
    let output_path = base.join("clip-apple.m4a");
    let start = format_seconds(start_ms);
    let duration = format_seconds(end_ms.saturating_sub(start_ms));
    let ffmpeg_output = Command::new(ffmpeg)
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args(["-ss", &start])
        .arg("-i")
        .arg(source)
        .args(["-t", &duration, "-map", "0:a:0", "-c", "copy", "-movflags", "+faststart"])
        .arg(&clip)
        .output()?;
    if !ffmpeg_output.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!(
                "ffmpeg clip for Shaka single-file export failed: {}",
                String::from_utf8_lossy(&ffmpeg_output.stderr)
            ),
        ));
    }

    let descriptor = format!(
        "input={},stream=audio,output={}",
        clip.display(),
        output_path.display()
    );
    let packager_output = Command::new(packager)
        .current_dir(base)
        .arg(descriptor)
        .arg("--segment_duration")
        .arg("4")
        .output()?;
    if !packager_output.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!(
                "Shaka Packager single-file export failed: {}",
                String::from_utf8_lossy(&packager_output.stderr)
            ),
        ));
    }

    let mut body = fs::read(output_path)?;
    ensure_dolby_brand(&mut body);
    Ok(body)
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

fn is_fmp4_format(format: &str) -> bool {
    format.eq_ignore_ascii_case("mp4") || format.eq_ignore_ascii_case("fmp4")
}

fn is_apple_mp4_format(format: &str) -> bool {
    matches!(
        format.to_ascii_lowercase().as_str(),
        "applemp4" | "apple-mp4" | "applem4a" | "apple-m4a" | "apple" | "m4a"
    )
}

fn is_single_file_container_format(format: &str) -> bool {
    is_fmp4_format(format) || is_apple_mp4_format(format) || format.eq_ignore_ascii_case("mkv")
}

fn prepare_fmp4_hls(source: &Path) -> io::Result<PathBuf> {
    let packager = find_packager().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Shaka Packager not found; set AUDIO_PTH_PACKAGER or put packager.exe in tmp/tools",
        )
    })?;
    prepare_shaka_hls(source, &packager, None)
}

fn prepare_shaka_hls(source: &Path, packager: &Path, range: Option<(u64, u64)>) -> io::Result<PathBuf> {
    let ffmpeg = find_ffmpeg();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let base = env::temp_dir().join(format!("audio-pth-shaka-hls-{stamp}-{}", std::process::id()));
    fs::create_dir_all(&base)?;
    let input = if let Some((start_ms, end_ms)) = range {
        let ffmpeg = ffmpeg.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "ffmpeg not found; Shaka HLS clip export needs ffmpeg for time slicing",
            )
        })?;
        let clip = base.join("clip.mp4");
        let start = format_seconds(start_ms);
        let duration = format_seconds(end_ms.saturating_sub(start_ms));
        let output = Command::new(&ffmpeg)
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .args(["-ss", &start])
            .arg("-i")
            .arg(source)
            .args(["-t", &duration, "-map", "0:a:0", "-c", "copy", "-movflags", "+faststart"])
            .arg(&clip)
            .output()?;
        if !output.status.success() {
            let _ = fs::remove_dir_all(&base);
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("ffmpeg clip for Shaka failed: {}", String::from_utf8_lossy(&output.stderr)),
            ));
        }
        clip
    } else {
        source.to_path_buf()
    };

    let input_for_packager = if input.parent() == Some(base.as_path()) {
        input
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("clip.mp4")
            .to_string()
    } else {
        input.display().to_string()
    };
    let descriptor = format!(
        "input={input_for_packager},stream=audio,init_segment=init.mp4,segment_template=seg-$Number$.m4s,playlist_name=audio.m3u8,hls_group_id=audio,hls_name=Atmos"
    );
    let master = base.join("master.m3u8");
    let output = Command::new(packager)
        .current_dir(&base)
        .arg(descriptor)
        .arg("--hls_master_playlist_output")
        .arg(master.file_name().and_then(|name| name.to_str()).unwrap_or("master.m3u8"))
        .output()?;
    if !output.status.success() {
        let _ = fs::remove_dir_all(&base);
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("Shaka Packager HLS failed: {}", String::from_utf8_lossy(&output.stderr)),
        ));
    }
    Ok(base)
}

fn write_hls_master(stream: &mut TcpStream) -> io::Result<()> {
    let body = shaka_master_for_served_hls("/hls/audio.m3u8");
    write_response(
        stream,
        "200 OK",
        "application/vnd.apple.mpegurl",
        body.as_bytes(),
        &[("Cache-Control", "no-store")],
    )
}

fn hls_master_playlist(audio_uri: &str, channels: &str) -> String {
    format!(
        "{}{}{}{}{}{}\n",
        "#EXTM3U\n",
        "#EXT-X-VERSION:7\n",
        "#EXT-X-INDEPENDENT-SEGMENTS\n",
        &format!("#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"Atmos\",DEFAULT=YES,AUTOSELECT=YES,CHANNELS=\"{channels}\",URI=\"{audio_uri}\"\n"),
        "#EXT-X-STREAM-INF:BANDWIDTH=1024000,CODECS=\"ec-3\",AUDIO=\"audio\"\n",
        audio_uri
    )
}

fn shaka_master_for_served_hls(audio_uri: &str) -> String {
    hls_master_playlist(audio_uri, "16/JOC")
}

fn write_hls_file_response(stream: &mut TcpStream, hls_dir: &Path, request_path: &str) -> io::Result<()> {
    let name = request_path
        .trim_start_matches("/hls/")
        .split('?')
        .next()
        .unwrap_or("");
    if name.contains('/') || name.contains('\\') || name.contains("..") || name.is_empty() {
        return write_response(stream, "400 Bad Request", "text/plain", b"invalid hls path", &[]);
    }
    let path = hls_dir.join(name);
    if !path.is_file() {
        return write_response(stream, "404 Not Found", "text/plain", b"hls file not found", &[]);
    }
    let body = fs::read(path)?;
    let content_type = if name.ends_with(".m3u8") {
        "application/vnd.apple.mpegurl"
    } else if name.ends_with(".mp4") || name.ends_with(".m4s") {
        "video/iso.segment"
    } else {
        "application/octet-stream"
    };
    write_response(
        stream,
        "200 OK",
        content_type,
        &body,
        &[("Cache-Control", "no-store")],
    )
}

fn write_hls_clip_zip_response(
    stream: &mut TcpStream,
    source: &Path,
    start_ms: u64,
    end_ms: u64,
) -> io::Result<()> {
    let body = match export_hls_clip_zip(source, start_ms, end_ms) {
        Ok(body) => body,
        Err(err) => {
            let message = format!("hls clip export failed: {err}");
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
        "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Range, Content-Type\r\nAccess-Control-Expose-Headers: Content-Length\r\nContent-Disposition: attachment; filename=\"clip-hls.zip\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

fn export_hls_clip_zip(source: &Path, start_ms: u64, end_ms: u64) -> io::Result<Vec<u8>> {
    let packager = find_packager().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Shaka Packager not found; set AUDIO_PTH_PACKAGER or put packager.exe in tmp/tools",
        )
    })?;
    let dir = prepare_shaka_hls(source, &packager, Some((start_ms, end_ms)))?;
    let result = zip_hls_dir(&dir, Some("master.m3u8"));
    let _ = fs::remove_dir_all(&dir);
    result
}

fn zip_hls_dir(dir: &Path, existing_master: Option<&str>) -> io::Result<Vec<u8>> {
    let mut files = Vec::new();
    if existing_master.is_none() {
        let master = hls_master_playlist("audio.m3u8", "16/JOC");
        files.push(("master.m3u8".to_string(), master.into_bytes()));
    }
    let mut entries = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();
    entries.sort();
    for path in entries {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name == "clip.mp4" {
            continue;
        }
        let zip_name = if Some(name) == existing_master {
            "master.m3u8"
        } else {
            name
        };
        files.push((zip_name.to_string(), fs::read(path)?));
    }
    create_store_zip(files)
}

fn create_store_zip(files: Vec<(String, Vec<u8>)>) -> io::Result<Vec<u8>> {
    let mut zip = Vec::new();
    let mut central = Vec::new();
    let file_count = u16::try_from(files.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too many zip entries"))?;
    for (name, data) in files {
        let name_bytes = name.as_bytes();
        let crc = crc32(&data);
        let offset = zip.len() as u32;
        write_u32(&mut zip, 0x04034b50);
        write_u16(&mut zip, 20);
        write_u16(&mut zip, 0);
        write_u16(&mut zip, 0);
        write_u16(&mut zip, 0);
        write_u16(&mut zip, 0);
        write_u32(&mut zip, crc);
        write_u32(&mut zip, data.len() as u32);
        write_u32(&mut zip, data.len() as u32);
        write_u16(&mut zip, name_bytes.len() as u16);
        write_u16(&mut zip, 0);
        zip.extend_from_slice(name_bytes);
        zip.extend_from_slice(&data);

        write_u32(&mut central, 0x02014b50);
        write_u16(&mut central, 20);
        write_u16(&mut central, 20);
        write_u16(&mut central, 0);
        write_u16(&mut central, 0);
        write_u16(&mut central, 0);
        write_u16(&mut central, 0);
        write_u32(&mut central, crc);
        write_u32(&mut central, data.len() as u32);
        write_u32(&mut central, data.len() as u32);
        write_u16(&mut central, name_bytes.len() as u16);
        write_u16(&mut central, 0);
        write_u16(&mut central, 0);
        write_u16(&mut central, 0);
        write_u16(&mut central, 0);
        write_u32(&mut central, 0);
        write_u32(&mut central, offset);
        central.extend_from_slice(name_bytes);
    }
    let central_offset = zip.len() as u32;
    let central_size = central.len() as u32;
    zip.extend_from_slice(&central);
    write_u32(&mut zip, 0x06054b50);
    write_u16(&mut zip, 0);
    write_u16(&mut zip, 0);
    write_u16(&mut zip, file_count);
    write_u16(&mut zip, file_count);
    write_u32(&mut zip, central_size);
    write_u32(&mut zip, central_offset);
    write_u16(&mut zip, 0);
    Ok(zip)
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn write_u16(output: &mut Vec<u8>, value: u16) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn write_u32(output: &mut Vec<u8>, value: u32) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn format_seconds(milliseconds: u64) -> String {
    format!("{:.3}", milliseconds as f64 / 1000.0)
}

fn write_clip_container_response(
    stream: &mut TcpStream,
    source: &Path,
    start: u64,
    end: u64,
    format: &str,
) -> io::Result<()> {
    if is_apple_mp4_format(format) {
        return write_response(
            stream,
            "500 Internal Server Error",
            "text/plain",
            b"Apple MP4 export needs an MP4/M4A source; raw E-AC-3 Apple MP4 muxing without ffmpeg is not supported",
            &[],
        );
    }

    let Some(ffmpeg) = find_ffmpeg() else {
        return write_response(
            stream,
            "500 Internal Server Error",
            "text/plain",
            b"ffmpeg not found; container export needs ffmpeg",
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
    let is_mp4 = is_fmp4_format(format);
    let output_path = base.join(if is_mp4 { "clip.mp4" } else { "clip.mkv" });

    let result = (|| -> io::Result<Vec<u8>> {
        copy_byte_range(source, &eac3_path, start, end)
            .map_err(|err| io::Error::new(io::ErrorKind::Other, err))?;
        let mut command = Command::new(&ffmpeg);
        command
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
            .args(["-c", "copy"]);
        if is_mp4 {
            command.args(["-movflags", "+frag_keyframe+delay_moov+default_base_moof"]);
        }
        let output = command.arg(&output_path).output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("ffmpeg mux failed: {stderr}"),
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
        ("video/mp4", "clip-fmp4.mp4")
    } else {
        ("video/x-matroska", "clip.mkv")
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Range, Content-Type\r\nAccess-Control-Expose-Headers: Content-Length\r\nContent-Disposition: attachment; filename=\"{file_name}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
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

fn find_packager() -> Option<PathBuf> {
    if let Ok(path) = env::var("AUDIO_PTH_PACKAGER") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Some(path);
        }
    }
    let exe_name = if cfg!(windows) { "packager.exe" } else { "packager" };
    let candidates = [
        env::current_dir().ok()?.join("tmp").join("tools"),
        env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf))?
            .join("..")
            .join("..")
            .join("tmp")
            .join("tools"),
    ];
    for root in candidates {
        let path = root.join(exe_name);
        if path.exists() {
            return Some(path);
        }
    }
    find_in_path(exe_name)
}

fn find_in_path(file_name: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    for root in env::split_paths(&paths) {
        let path = root.join(file_name);
        if path.exists() {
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

fn sanitize_header_value(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_ascii_graphic() || ch == ' ' { ch } else { '_' })
        .collect()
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
