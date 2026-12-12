use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    sync::Arc,
    time::Duration,
};

use parking_lot::Mutex;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_OUTPUT_DIMENSION: u32 = 1920;
const MAX_OUTPUT_HEIGHT: u32 = 1080;

pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub duration: Duration,
}

/// Shared interface across OS-native (Media Foundation) and optional external FFmpeg video decoders.
pub trait VideoFrameSource: Send {
    fn next_frame(&mut self) -> Result<VideoFrame, String>;
    fn backend_name(&self) -> &'static str;
    #[allow(dead_code)]
    fn is_hardware_accelerated(&self) -> bool;
}

pub fn open_video_source(
    path: &Path,
    ffmpeg_path: Option<&str>,
    kill_handle: &Arc<Mutex<Option<Child>>>,
) -> Result<Box<dyn VideoFrameSource>, String> {
    #[cfg(windows)]
    let mf_err = match super::video_mf::MediaFoundationVideoSource::open(path) {
        Ok(source) => return Ok(Box::new(source)),
        Err(err) => Some(err),
    };
    #[cfg(not(windows))]
    let mf_err: Option<String> = None;

    match FfmpegVideoSource::open(path, ffmpeg_path, kill_handle) {
        Ok(source) => Ok(Box::new(source)),
        Err(ffmpeg_err) => {
            if let Some(mf_err) = mf_err {
                Err(format!(
                    "{mf_err}\n\nOptional FFmpeg fallback unavailable: {ffmpeg_err}"
                ))
            } else {
                Err(ffmpeg_err)
            }
        },
    }
}

pub struct FfmpegVideoSource {
    child: Arc<Mutex<Option<Child>>>,
    stdout: ChildStdout,
    width: u32,
    height: u32,
    frame_duration: Duration,
    frame_buf: Vec<u8>,
    hardware_accelerated: bool,
}

impl FfmpegVideoSource {
    pub fn open(
        path: &Path,
        configured_path: Option<&str>,
        kill_handle: &Arc<Mutex<Option<Child>>>,
    ) -> Result<Self, String> {
        let ffmpeg_bin = resolve_ffmpeg_binary(configured_path)?;
        let (width, height, frame_duration) = probe_video_stream(&ffmpeg_bin, path)?;

        if let Ok(mut hw_source) = Self::spawn_ffmpeg(
            &ffmpeg_bin,
            path,
            width,
            height,
            frame_duration,
            true,
            kill_handle,
        ) {
            // Verify hardware-accelerated pipeline actually produces the first frame.
            if hw_source.read_raw_frame().is_ok() {
                return Ok(hw_source);
            }
        }

        let mut sw_source = Self::spawn_ffmpeg(
            &ffmpeg_bin,
            path,
            width,
            height,
            frame_duration,
            false,
            kill_handle,
        )?;
        sw_source.read_raw_frame()?;
        Ok(sw_source)
    }

    fn spawn_ffmpeg(
        ffmpeg_bin: &Path,
        path: &Path,
        width: u32,
        height: u32,
        frame_duration: Duration,
        use_hwaccel: bool,
        kill_handle: &Arc<Mutex<Option<Child>>>,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(ffmpeg_bin);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
        if use_hwaccel {
            cmd.args(["-hwaccel", "auto"]);
        }
        cmd.args(["-stream_loop", "-1", "-i"])
            .arg(path)
            .args([
                "-an",
                "-sn",
                "-dn",
                "-vf",
                &format!("scale={width}:{height}:flags=bilinear,format=bgra"),
                "-f",
                "rawvideo",
                "-pix_fmt",
                "bgra",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd
            .spawn()
            .map_err(|err| format!("Failed to start ffmpeg ({}): {err}", ffmpeg_bin.display()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed to capture ffmpeg stdout pipe".to_string())?;

        if let Some(mut prev) = kill_handle.lock().replace(child) {
            let _ = prev.kill();
            let _ = prev.wait();
        }

        Ok(Self {
            child: kill_handle.clone(),
            stdout,
            width,
            height,
            frame_duration,
            frame_buf: vec![0u8; (width as usize) * (height as usize) * 4],
            hardware_accelerated: use_hwaccel,
        })
    }

    fn read_raw_frame(&mut self) -> Result<(), String> {
        self.stdout
            .read_exact(&mut self.frame_buf)
            .map_err(|err| format!("FFmpeg stopped producing frames: {err}"))
    }
}

impl Drop for FfmpegVideoSource {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.lock().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl VideoFrameSource for FfmpegVideoSource {
    fn next_frame(&mut self) -> Result<VideoFrame, String> {
        self.read_raw_frame()?;
        Ok(VideoFrame {
            width: self.width,
            height: self.height,
            bgra: self.frame_buf.clone(),
            duration: self.frame_duration,
        })
    }

    fn backend_name(&self) -> &'static str {
        if self.hardware_accelerated {
            "FFmpeg (Hardware)"
        } else {
            "FFmpeg"
        }
    }

    fn is_hardware_accelerated(&self) -> bool {
        self.hardware_accelerated
    }
}

fn resolve_ffmpeg_binary(configured_path: Option<&str>) -> Result<PathBuf, String> {
    if let Some(raw) = configured_path {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed);
            if candidate.is_file() {
                return Ok(candidate);
            }
            return Err(format!(
                "Configured FFmpeg executable was not found at '{}'.",
                candidate.display()
            ));
        }
    }

    let exe_name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    Err("No ffmpeg executable was found on PATH or in Appearance settings.".to_string())
}

fn probe_video_stream(ffmpeg_bin: &Path, media_path: &Path) -> Result<(u32, u32, Duration), String> {
    let ffprobe_name = if cfg!(windows) { "ffprobe.exe" } else { "ffprobe" };
    let ffprobe_bin = ffmpeg_bin
        .parent()
        .map(|p| p.join(ffprobe_name))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(ffprobe_name));

    if let Ok(output) = {
        let mut cmd = Command::new(&ffprobe_bin);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,r_frame_rate",
            "-of",
            "csv=p=0:s=x",
        ])
        .arg(media_path)
        .stdin(Stdio::null())
        .output()
    } {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(parsed) = parse_ffprobe_csv(text.trim()) {
                return Ok(fit_even_dimensions(parsed.0, parsed.1, parsed.2));
            }
        }
    }

    // Fallback: inspect `ffmpeg -hide_banner -i <file>` stderr header.
    let mut cmd = Command::new(ffmpeg_bin);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let output = cmd
        .args(["-hide_banner", "-nostdin", "-i"])
        .arg(media_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("Failed to probe video with ffmpeg: {err}"))?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    if let Some((w, h, dur)) = parse_ffmpeg_stderr_info(&stderr) {
        Ok(fit_even_dimensions(w, h, dur))
    } else {
        Err("FFmpeg could not read video stream dimensions from this file.".to_string())
    }
}

fn fit_even_dimensions(w: u32, h: u32, dur: Duration) -> (u32, u32, Duration) {
    let w = w.max(2);
    let h = h.max(2);
    let scale = (MAX_OUTPUT_DIMENSION as f32 / w as f32)
        .min(MAX_OUTPUT_HEIGHT as f32 / h as f32)
        .min(1.0);
    let mut out_w = ((w as f32 * scale).round() as u32).max(2);
    let mut out_h = ((h as f32 * scale).round() as u32).max(2);
    out_w -= out_w % 2;
    out_h -= out_h % 2;
    (out_w.max(2), out_h.max(2), dur)
}

fn parse_ffprobe_csv(line: &str) -> Option<(u32, u32, Duration)> {
    let first_line = line.lines().next()?.trim();
    let mut parts = first_line.split('x');
    let w: u32 = parts.next()?.parse().ok()?;
    let h: u32 = parts.next()?.parse().ok()?;
    let fps_str = parts.next().unwrap_or("30/1");
    let dur = parse_fps_duration(fps_str).unwrap_or(Duration::from_millis(33));
    Some((w, h, dur))
}

fn parse_ffmpeg_stderr_info(stderr: &str) -> Option<(u32, u32, Duration)> {
    for line in stderr.lines() {
        if !line.contains("Video:") {
            continue;
        }
        let mut dims: Option<(u32, u32)> = None;
        let mut dur = Duration::from_millis(33);
        for token in line.split([',', ' ']) {
            let t = token.trim();
            if dims.is_none()
                && let Some((w_s, h_s)) = t.split_once('x')
                && let (Ok(w), Ok(h)) = (w_s.parse::<u32>(), h_s.parse::<u32>())
                && w >= 16
                && h >= 16
                && w <= 16384
                && h <= 16384
            {
                dims = Some((w, h));
            }
            if t.ends_with("fps") {
                // previous token had fps number; ignore if not found
            }
        }
        if let Some(fps_idx) = line.find(" fps") {
            let before = &line[..fps_idx];
            if let Some(num_str) = before.split([',', ' ']).rfind(|s| !s.is_empty())
                && let Ok(fps) = num_str.parse::<f64>()
                && fps > 0.0
            {
                dur = Duration::from_secs_f64((1.0 / fps).clamp(0.008, 0.25));
            }
        }
        if let Some((w, h)) = dims {
            return Some((w, h, dur));
        }
    }
    None
}

fn parse_fps_duration(fps_str: &str) -> Option<Duration> {
    if let Some((num_s, den_s)) = fps_str.split_once('/') {
        let num: f64 = num_s.parse().ok()?;
        let den: f64 = den_s.parse().ok()?;
        if num > 0.0 && den > 0.0 {
            return Some(Duration::from_secs_f64((den / num).clamp(0.008, 0.25)));
        }
    } else if let Ok(fps) = fps_str.parse::<f64>()
        && fps > 0.0
    {
        return Some(Duration::from_secs_f64((1.0 / fps).clamp(0.008, 0.25)));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ffprobe_output_and_clamps_dimensions() {
        let parsed = parse_ffprobe_csv("3840x2160x60000/1001").unwrap();
        assert_eq!(parsed.0, 3840);
        assert_eq!(parsed.1, 2160);
        let fitted = fit_even_dimensions(parsed.0, parsed.1, parsed.2);
        assert_eq!((fitted.0, fitted.1), (1920, 1080));
    }

    #[test]
    fn parses_ffmpeg_stderr_video_line() {
        let line = "  Stream #0:0(und): Video: h264 (High), yuv420p(tv, bt709), 1280x720 [SAR 1:1 DAR 16:9], 30 fps, 30 tbr";
        let (w, h, dur) = parse_ffmpeg_stderr_info(line).unwrap();
        assert_eq!((w, h), (1280, 720));
        assert!((dur.as_secs_f64() - (1.0 / 30.0)).abs() < 0.002);
    }
}
