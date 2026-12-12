use std::{mem::ManuallyDrop, path::Path, time::Duration};

use windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11Multithread,
            },
        },
        Media::MediaFoundation::{
            IMFAttributes, IMFDXGIDeviceManager, IMFSourceReader, MF_MT_DEFAULT_STRIDE,
            MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
            MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SOURCE_READER_ALL_STREAMS,
            MF_SOURCE_READER_D3D_MANAGER, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
            MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
            MF_SOURCE_READERF_ENDOFSTREAM, MF_VERSION, MFCreateAttributes,
            MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateSourceReaderFromURL,
            MFMediaType_Video, MFShutdown, MFStartup, MFSTARTUP_NOSOCKET, MFVideoFormat_RGB32,
        },
        System::{
            Com::{
                COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
                StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0},
            },
            Variant::VT_I8,
        },
    },
    core::{GUID, HSTRING, Interface},
};

use super::{
    blur::downscale_bgra,
    video::{VideoFrame, VideoFrameSource},
};

const MAX_OUTPUT_DIMENSION: u32 = 1920;
const DEFAULT_FRAME_DURATION: Duration = Duration::from_millis(33);

pub struct MediaFoundationVideoSource {
    reader: IMFSourceReader,
    _dxgi_manager: Option<IMFDXGIDeviceManager>,
    _d3d_device: Option<ID3D11Device>,
    width: u32,
    height: u32,
    stride: i32,
    default_frame_duration: Duration,
    last_timestamp_100ns: Option<i64>,
    hardware_accelerated: bool,
    mf_started: bool,
    com_initialized: bool,
}

unsafe impl Send for MediaFoundationVideoSource {}

impl MediaFoundationVideoSource {
    pub fn open(path: &Path) -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let com_initialized = hr.is_ok();

        let mut source_guard = ComMfGuard {
            com_initialized,
            mf_started: false,
        };

        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }
            .map_err(|err| format!("Failed to initialize Windows Media Foundation: {err}"))?;
        source_guard.mf_started = true;

        let (d3d_device, dxgi_manager) = create_d3d11_dxgi_manager();
        let hardware_accelerated = dxgi_manager.is_some();

        let mut attrs: Option<IMFAttributes> = None;
        unsafe { MFCreateAttributes(&mut attrs, 4) }
            .map_err(|err| format!("Failed to create Media Foundation attributes: {err}"))?;
        let attrs = attrs.ok_or_else(|| "Media Foundation returned empty attributes".to_string())?;

        unsafe {
            let _ = attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
            let _ = attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1);
            if let Some(manager) = &dxgi_manager {
                let _ = attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, manager);
            }
        }

        let url = HSTRING::from(path.as_os_str());
        let reader = unsafe { MFCreateSourceReaderFromURL(&url, &attrs) }.map_err(|err| {
            format!(
                "Media Foundation could not open this video ({err}). For WebM (VP9/AV1), install Microsoft's VP9/AV1 Video Extensions or configure FFmpeg."
            )
        })?;

        let all_streams = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
        let first_video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

        unsafe {
            let _ = reader.SetStreamSelection(all_streams, false);
            reader
                .SetStreamSelection(first_video, true)
                .map_err(|err| format!("Video contains no readable video stream: {err}"))?;

            let out_type = MFCreateMediaType()
                .map_err(|err| format!("Failed to create output media type: {err}"))?;
            out_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|err| format!("Failed to set video major type: {err}"))?;
            out_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
                .map_err(|err| format!("Failed to set RGB32 video subtype: {err}"))?;
            reader
                .SetCurrentMediaType(first_video, None, &out_type)
                .map_err(|err| {
                    format!(
                        "Media Foundation lacks a decoder for this video format ({err}). If this is WebM/VP9/AV1, install the Windows Video Extension or configure FFmpeg."
                    )
                })?;
        }

        let (width, height, stride, default_frame_duration) = read_media_type_info(&reader)?;

        // Ownership of COM/MF lifetime transfers to `MediaFoundationVideoSource`.
        let com_initialized = source_guard.com_initialized;
        let mf_started = source_guard.mf_started;
        source_guard.com_initialized = false;
        source_guard.mf_started = false;

        Ok(Self {
            reader,
            _dxgi_manager: dxgi_manager,
            _d3d_device: d3d_device,
            width,
            height,
            stride,
            default_frame_duration,
            last_timestamp_100ns: None,
            hardware_accelerated,
            mf_started,
            com_initialized,
        })
    }
}

impl Drop for MediaFoundationVideoSource {
    fn drop(&mut self) {
        unsafe {
            if self.mf_started {
                let _ = MFShutdown();
            }
            if self.com_initialized {
                CoUninitialize();
            }
        }
    }
}

struct ComMfGuard {
    com_initialized: bool,
    mf_started: bool,
}

impl Drop for ComMfGuard {
    fn drop(&mut self) {
        unsafe {
            if self.mf_started {
                let _ = MFShutdown();
            }
            if self.com_initialized {
                CoUninitialize();
            }
        }
    }
}

fn create_d3d11_dxgi_manager() -> (Option<ID3D11Device>, Option<IMFDXGIDeviceManager>) {
    let mut device: Option<ID3D11Device> = None;
    let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    let res = unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
    };
    if res.is_err() {
        return (None, None);
    }
    let Some(device) = device else {
        return (None, None);
    };

    if let Ok(multithread) = device.cast::<ID3D11Multithread>() {
        unsafe {
            let _ = multithread.SetMultithreadProtected(true);
        }
    }

    let mut reset_token = 0u32;
    let mut manager: Option<IMFDXGIDeviceManager> = None;
    if unsafe { MFCreateDXGIDeviceManager(&mut reset_token, &mut manager) }.is_err() {
        return (None, None);
    }
    let Some(manager) = manager else {
        return (None, None);
    };

    if unsafe { manager.ResetDevice(&device, reset_token) }.is_err() {
        return (None, None);
    }

    (Some(device), Some(manager))
}

fn read_media_type_info(reader: &IMFSourceReader) -> Result<(u32, u32, i32, Duration), String> {
    let first_video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let media_type = unsafe { reader.GetCurrentMediaType(first_video) }
        .map_err(|err| format!("Unable to query decoded video format: {err}"))?;

    let frame_size = unsafe { media_type.GetUINT64(&MF_MT_FRAME_SIZE) }
        .map_err(|err| format!("Unable to query video frame size: {err}"))?;
    let width = (frame_size >> 32) as u32;
    let height = (frame_size & 0xFFFF_FFFF) as u32;
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return Err(format!("Video dimensions ({width}x{height}) are unsupported"));
    }

    let stride = unsafe { media_type.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .map(|v| v as i32)
        .unwrap_or((width * 4) as i32);

    let default_duration = unsafe { media_type.GetUINT64(&MF_MT_FRAME_RATE) }
        .ok()
        .and_then(|rate| {
            let num = (rate >> 32) as u64;
            let den = (rate & 0xFFFF_FFFF) as u64;
            if num > 0 && den > 0 {
                let secs = den as f64 / num as f64;
                Some(Duration::from_secs_f64(secs.clamp(0.008, 0.25)))
            } else {
                None
            }
        })
        .unwrap_or(DEFAULT_FRAME_DURATION);

    Ok((width, height, stride, default_duration))
}

fn seek_to_start(reader: &IMFSourceReader) -> Result<(), String> {
    let pos = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_I8,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 { hVal: 0 },
            }),
        },
    };
    let zero_guid = GUID::zeroed();
    unsafe { reader.SetCurrentPosition(&zero_guid, &pos) }
        .map_err(|err| format!("Failed to loop Media Foundation video: {err}"))
}

impl VideoFrameSource for MediaFoundationVideoSource {
    fn next_frame(&mut self) -> Result<VideoFrame, String> {
        let first_video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let mut looped = false;

        for _ in 0..32 {
            let mut flags = 0u32;
            let mut timestamp_100ns = 0i64;
            let mut sample = None;

            unsafe {
                self.reader.ReadSample(
                    first_video,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut timestamp_100ns),
                    Some(&mut sample),
                )
            }
            .map_err(|err| format!("Media Foundation failed to read video frame: {err}"))?;

            if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
                if let Ok((w, h, s, d)) = read_media_type_info(&self.reader) {
                    self.width = w;
                    self.height = h;
                    self.stride = s;
                    self.default_frame_duration = d;
                }
            }

            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                if looped {
                    return Err("Video stream ended without producing frames".to_string());
                }
                looped = true;
                self.last_timestamp_100ns = None;
                seek_to_start(&self.reader)?;
                continue;
            }

            let Some(sample) = sample else {
                continue;
            };

            let buffer = unsafe { sample.ConvertToContiguousBuffer() }
                .map_err(|err| format!("Failed to convert video sample buffer: {err}"))?;

            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            let mut current_len = 0u32;
            unsafe { buffer.Lock(&mut data_ptr, None, Some(&mut current_len)) }
                .map_err(|err| format!("Failed to lock video sample buffer: {err}"))?;

            let copy_result = copy_rgb32_frame(
                data_ptr,
                current_len as usize,
                self.width,
                self.height,
                self.stride,
            );
            unsafe {
                let _ = buffer.Unlock();
            }

            let raw_bgra = copy_result?;
            let (out_w, out_h, bgra) = if self.width.max(self.height) > MAX_OUTPUT_DIMENSION {
                downscale_bgra(&raw_bgra, self.width, self.height, MAX_OUTPUT_DIMENSION)
            } else {
                (self.width, self.height, raw_bgra)
            };

            let duration = match self.last_timestamp_100ns {
                Some(prev) if timestamp_100ns > prev => {
                    let delta_ns = (timestamp_100ns - prev) as u64 * 100;
                    Duration::from_nanos(delta_ns).clamp(
                        Duration::from_millis(8),
                        Duration::from_millis(250),
                    )
                },
                _ => self.default_frame_duration,
            };
            self.last_timestamp_100ns = Some(timestamp_100ns);

            return Ok(VideoFrame {
                width: out_w,
                height: out_h,
                bgra,
                duration,
            });
        }

        Err("Media Foundation could not decode a video frame".to_string())
    }

    fn backend_name(&self) -> &'static str {
        if self.hardware_accelerated {
            "Media Foundation (Hardware)"
        } else {
            "Media Foundation"
        }
    }

    fn is_hardware_accelerated(&self) -> bool {
        self.hardware_accelerated
    }
}

fn copy_rgb32_frame(
    ptr: *const u8,
    len: usize,
    width: u32,
    height: u32,
    stride: i32,
) -> Result<Vec<u8>, String> {
    if ptr.is_null() {
        return Err("Media Foundation returned a null buffer".to_string());
    }
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w * 4;
    let abs_stride = stride.unsigned_abs() as usize;
    if abs_stride < row_bytes {
        return Err("Invalid Media Foundation stride".to_string());
    }
    let needed = abs_stride * h;
    if len < needed {
        return Err("Media Foundation buffer smaller than expected frame size".to_string());
    }

    let src = unsafe { std::slice::from_raw_parts(ptr, len) };
    let mut dst = vec![0u8; row_bytes * h];
    let bottom_up = stride < 0;

    for y in 0..h {
        let src_y = if bottom_up { h - 1 - y } else { y };
        let src_row = &src[src_y * abs_stride..src_y * abs_stride + row_bytes];
        let dst_row = &mut dst[y * row_bytes..(y + 1) * row_bytes];
        dst_row.copy_from_slice(src_row);
        // MFVideoFormat_RGB32 leaves alpha channel undefined/0; ensure opaque alpha.
        for px in dst_row.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }

    Ok(dst)
}
