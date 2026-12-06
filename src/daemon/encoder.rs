//! Encoders do FFmpeg: video no NVENC (quadros na memoria da GPU via CUDA) e
//! audio em AAC.

use super::cuda::{CuContext, CuGraphicsResource, Cuda};
use ffmpeg_sys_next as ff;
use std::ffi::{c_void, CStr, CString};
use std::ptr;

/// Um pacote ja codificado.
#[derive(Clone, Debug)]
pub struct Packet {
    pub data: std::sync::Arc<[u8]>,
    pub pts: i64,
    pub dts: i64,
    pub duration: i64,
    pub key: bool,
}

/// Copia dos parametros do codec, para o muxer do MP4.
pub struct CodecParams {
    pub ptr: *mut ff::AVCodecParameters,
    pub time_base: ff::AVRational,
}

// SAFETY: so e lido (copiado para o muxer) depois de criado.
unsafe impl Send for CodecParams {}
unsafe impl Sync for CodecParams {}

impl CodecParams {
    unsafe fn from_ctx(ctx: *const ff::AVCodecContext) -> Result<Self, String> {
        let mut p = ff::avcodec_parameters_alloc();
        if p.is_null() {
            return Err("avcodec_parameters_alloc failed".into());
        }
        if let Err(e) = check(
            ff::avcodec_parameters_from_context(p, ctx),
            "avcodec_parameters_from_context",
        ) {
            ff::avcodec_parameters_free(&mut p);
            return Err(e);
        }
        Ok(Self {
            ptr: p,
            time_base: (*ctx).time_base,
        })
    }
}

impl Drop for CodecParams {
    fn drop(&mut self) {
        // SAFETY: alocado em from_ctx.
        unsafe { ff::avcodec_parameters_free(&mut self.ptr) };
    }
}

pub fn err_string(code: i32) -> String {
    let mut buf = [0 as std::ffi::c_char; 128];
    // SAFETY: buffer do tamanho informado.
    unsafe {
        ff::av_strerror(code, buf.as_mut_ptr(), buf.len());
        CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
    }
}

pub fn check(code: i32, what: &str) -> Result<i32, String> {
    if code < 0 {
        Err(format!("{what}: {}", err_string(code)))
    } else {
        Ok(code)
    }
}

unsafe fn set_opt(obj: *mut c_void, key: &str, value: &str) -> Result<(), String> {
    let k = CString::new(key).unwrap();
    let v = CString::new(value).unwrap();
    check(
        ff::av_opt_set(obj, k.as_ptr(), v.as_ptr(), 0),
        &format!("option {key}={value}"),
    )
    .map(|_| ())
}

/// Puxa todos os pacotes prontos do encoder.
unsafe fn drain(ctx: *mut ff::AVCodecContext, out: &mut Vec<Packet>) -> Result<(), String> {
    let mut pkt = ff::av_packet_alloc();
    loop {
        let r = ff::avcodec_receive_packet(ctx, pkt);
        if r == ff::AVERROR(libc::EAGAIN) || r == ff::AVERROR_EOF {
            break;
        }
        if let Err(e) = check(r, "avcodec_receive_packet") {
            ff::av_packet_free(&mut pkt);
            return Err(e);
        }
        let p = &*pkt;
        let data = std::slice::from_raw_parts(p.data, p.size as usize);
        out.push(Packet {
            data: data.into(),
            pts: p.pts,
            dts: p.dts,
            duration: p.duration,
            key: p.flags & ff::AV_PKT_FLAG_KEY != 0,
        });
        ff::av_packet_unref(pkt);
    }
    ff::av_packet_free(&mut pkt);
    Ok(())
}

/// Qualidade constante do NVENC (menor = melhor).
fn cq(codec: &str, quality: &str) -> u32 {
    let base: u32 = match quality {
        "medium" => 30,
        "high" => 26,
        "ultra" => 18,
        _ => 22, // very_high
    };
    if codec == "av1" {
        base + 8
    } else {
        base
    }
}

pub struct VideoEncoder {
    ctx: *mut ff::AVCodecContext,
    device: *mut ff::AVBufferRef,
    frames: *mut ff::AVBufferRef,
    pub cuda_ctx: CuContext,
    pub params: std::sync::Arc<CodecParams>,
    pub name: String,
    width: usize,
    height: usize,
}

#[repr(C)]
struct AVCUDADeviceContext {
    cuda_ctx: CuContext,
    stream: *mut c_void,
    internal: *mut c_void,
}

impl VideoEncoder {
    pub fn new(
        codec: &str,
        quality: &str,
        width: i32,
        height: i32,
        fps: u32,
    ) -> Result<Self, String> {
        let name = format!("{codec}_nvenc");
        // SAFETY: API do FFmpeg; todo ponteiro e checado antes de usar.
        unsafe {
            ff::av_log_set_level(ff::AV_LOG_ERROR);
            let cname = CString::new(name.clone()).unwrap();
            let enc = ff::avcodec_find_encoder_by_name(cname.as_ptr());
            if enc.is_null() {
                return Err(format!("FFmpeg has no {name} encoder"));
            }

            let mut device = ptr::null_mut();
            check(
                ff::av_hwdevice_ctx_create(
                    &mut device,
                    ff::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
                    ptr::null(),
                    ptr::null_mut(),
                    0,
                ),
                "CUDA",
            )?;
            let dev_ctx = (*device).data as *mut ff::AVHWDeviceContext;
            let cuda_ctx = (*((*dev_ctx).hwctx as *mut AVCUDADeviceContext)).cuda_ctx;

            let mut frames = ff::av_hwframe_ctx_alloc(device);
            let fc = (*frames).data as *mut ff::AVHWFramesContext;
            (*fc).format = ff::AVPixelFormat::AV_PIX_FMT_CUDA;
            (*fc).sw_format = ff::AVPixelFormat::AV_PIX_FMT_NV12;
            (*fc).width = width;
            (*fc).height = height;
            if let Err(e) = check(ff::av_hwframe_ctx_init(frames), "av_hwframe_ctx_init") {
                ff::av_buffer_unref(&mut frames);
                ff::av_buffer_unref(&mut device);
                return Err(e);
            }

            let ctx = ff::avcodec_alloc_context3(enc);
            let c = &mut *ctx;
            c.width = width;
            c.height = height;
            c.time_base = ff::AVRational {
                num: 1,
                den: fps as i32,
            };
            c.framerate = ff::AVRational {
                num: fps as i32,
                den: 1,
            };
            c.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_CUDA;
            c.hw_frames_ctx = ff::av_buffer_ref(frames);
            c.gop_size = (fps * 2) as i32;
            c.max_b_frames = 0;
            c.bit_rate = 0;
            c.color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
            c.colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
            c.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
            c.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            c.flags |= ff::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
            let priv_data = c.priv_data;
            let setup = (|| {
                set_opt(priv_data, "preset", "p5")?;
                set_opt(priv_data, "tune", "hq")?;
                set_opt(priv_data, "rc", "vbr")?;
                set_opt(priv_data, "cq", &cq(codec, quality).to_string())?;
                let _ = set_opt(priv_data, "spatial-aq", "1");
                check(
                    ff::avcodec_open2(ctx, enc, ptr::null_mut()),
                    &format!("open {name}"),
                )?;
                CodecParams::from_ctx(ctx)
            })();
            let params = match setup {
                Ok(p) => std::sync::Arc::new(p),
                Err(e) => {
                    let mut ctx = ctx;
                    ff::avcodec_free_context(&mut ctx);
                    ff::av_buffer_unref(&mut frames);
                    ff::av_buffer_unref(&mut device);
                    return Err(e);
                }
            };
            Ok(Self {
                ctx,
                device,
                frames,
                cuda_ctx,
                params,
                name,
                width: width as usize,
                height: height as usize,
            })
        }
    }

    /// Codifica um quadro com os planos Y e UV registrados no CUDA.
    pub fn encode(
        &mut self,
        cuda: &Cuda,
        planes: &mut [CuGraphicsResource; 2],
        pts: i64,
        out: &mut Vec<Packet>,
    ) -> Result<(), String> {
        // SAFETY: quadro alocado do pool de quadros CUDA do encoder.
        unsafe {
            let mut frame = ff::av_frame_alloc();
            let result = (|| {
                check(
                    ff::av_hwframe_get_buffer(self.frames, frame, 0),
                    "av_hwframe_get_buffer",
                )?;
                let f = &*frame;
                let dst = [
                    (
                        f.data[0] as u64,
                        f.linesize[0] as usize,
                        self.width,
                        self.height,
                    ),
                    (
                        f.data[1] as u64,
                        f.linesize[1] as usize,
                        self.width,
                        self.height / 2,
                    ),
                ];
                cuda.with_ctx(self.cuda_ctx, || cuda.copy_textures(planes, &dst))?;
                (*frame).pts = pts;
                check(
                    ff::avcodec_send_frame(self.ctx, frame),
                    "avcodec_send_frame (video)",
                )?;
                drain(self.ctx, out)
            })();
            ff::av_frame_free(&mut frame);
            result
        }
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        // SAFETY: tudo criado em new().
        unsafe {
            ff::avcodec_free_context(&mut self.ctx);
            ff::av_buffer_unref(&mut self.frames);
            ff::av_buffer_unref(&mut self.device);
        }
    }
}

pub const SAMPLE_RATE: i32 = 48_000;

pub struct AudioEncoder {
    ctx: *mut ff::AVCodecContext,
    frame: *mut ff::AVFrame,
    pub frame_size: usize,
    pub params: std::sync::Arc<CodecParams>,
}

impl AudioEncoder {
    pub fn new() -> Result<Self, String> {
        // SAFETY: API do FFmpeg; ponteiros checados.
        unsafe {
            let enc = ff::avcodec_find_encoder(ff::AVCodecID::AV_CODEC_ID_AAC);
            if enc.is_null() {
                return Err("FFmpeg has no AAC encoder".into());
            }
            let mut ctx = ff::avcodec_alloc_context3(enc);
            let c = &mut *ctx;
            c.sample_fmt = ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP;
            c.sample_rate = SAMPLE_RATE;
            ff::av_channel_layout_default(&mut c.ch_layout, 2);
            c.bit_rate = 192_000;
            c.time_base = ff::AVRational {
                num: 1,
                den: SAMPLE_RATE,
            };
            c.flags |= ff::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
            if let Err(e) = check(ff::avcodec_open2(ctx, enc, ptr::null_mut()), "open AAC") {
                ff::avcodec_free_context(&mut ctx);
                return Err(e);
            }
            let frame_size = (*ctx).frame_size.max(1) as usize;
            let mut frame = ff::av_frame_alloc();
            let setup = (|| {
                if frame.is_null() {
                    return Err("av_frame_alloc failed".to_string());
                }
                (*frame).nb_samples = frame_size as i32;
                (*frame).format = ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP as i32;
                (*frame).sample_rate = SAMPLE_RATE;
                ff::av_channel_layout_copy(&mut (*frame).ch_layout, &(*ctx).ch_layout);
                check(
                    ff::av_frame_get_buffer(frame, 0),
                    "av_frame_get_buffer (audio)",
                )?;
                CodecParams::from_ctx(ctx)
            })();
            match setup {
                Ok(p) => Ok(Self {
                    ctx,
                    frame,
                    frame_size,
                    params: std::sync::Arc::new(p),
                }),
                Err(e) => {
                    ff::av_frame_free(&mut frame);
                    ff::avcodec_free_context(&mut ctx);
                    Err(e)
                }
            }
        }
    }

    /// Codifica `frame_size` amostras por canal.
    pub fn encode(
        &mut self,
        left: &[f32],
        right: &[f32],
        pts: i64,
        out: &mut Vec<Packet>,
    ) -> Result<(), String> {
        let n = self.frame_size;
        // SAFETY: o quadro tem dois planos de `frame_size` floats.
        unsafe {
            check(
                ff::av_frame_make_writable(self.frame),
                "av_frame_make_writable",
            )?;
            let f = &mut *self.frame;
            ptr::copy_nonoverlapping(left.as_ptr(), f.data[0] as *mut f32, n);
            ptr::copy_nonoverlapping(right.as_ptr(), f.data[1] as *mut f32, n);
            f.pts = pts;
            check(
                ff::avcodec_send_frame(self.ctx, self.frame),
                "avcodec_send_frame (audio)",
            )?;
            drain(self.ctx, out)
        }
    }
}

impl Drop for AudioEncoder {
    fn drop(&mut self) {
        // SAFETY: criados em new().
        unsafe {
            ff::av_frame_free(&mut self.frame);
            ff::avcodec_free_context(&mut self.ctx);
        }
    }
}
