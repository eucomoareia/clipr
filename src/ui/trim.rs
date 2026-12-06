//! Corte de clipes (`clipr cut`, o "Save cut" do visualizador).
//!
//! O arquivo sempre comeca num keyframe no tempo 0, sem edit list que esconda
//! quadros de video (players que ignoram a edit list travavam no comeco):
//! - se `start` cai num keyframe, o video e copiado sem recodificar;
//! - senao o video e recodificado inteiro, do quadro de `start` ate `end`.
//!
//! Recodificar so o comeco ("smart cut") deixaria o trecho novo com SPS/PPS
//! diferentes do resto copiado, e o MP4 so guarda um par por faixa: os
//! mesmos players quebrariam. Os clipes sao curtos e o NVENC e rapido.
//!
//! O audio e sempre copiado. O primeiro pacote pode comecar um pouco antes
//! do video (menos de um pacote); a edit list da faixa de audio esconde esse
//! pedaco, como faz com o atraso do proprio codec (pre-skip do Opus), entao
//! o som fica alinhado ao quadro sem silencio no comeco.

use super::player::check;
use ffmpeg_sys_next as ff;
use std::ffi::CString;
use std::path::Path;
use std::ptr::null_mut;

/// Salva em `dest` o trecho `[start, end]` (segundos) de `src`. Grava num
/// `.part` e renomeia no fim.
pub fn trim(src: &Path, start: f64, end: f64, dest: &Path) -> Result<(), String> {
    let tmp = dest.with_extension("mp4.part");
    let mut cut = Cut::new();
    // SAFETY: `Cut` guarda so ponteiros criados pelo FFmpeg e os libera no Drop.
    let result = unsafe { cut.run(src, start, end, &tmp) };
    drop(cut);
    match result {
        Ok(()) => std::fs::rename(&tmp, dest).map_err(|e| format!("{}: {e}", dest.display())),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

fn q(r: ff::AVRational) -> f64 {
    r.num as f64 / r.den.max(1) as f64
}

fn cstr(p: &Path) -> Result<CString, String> {
    CString::new(p.to_string_lossy().as_bytes()).map_err(|e| e.to_string())
}

/// Tempo do pacote em segundos (pts, ou dts se nao tiver).
unsafe fn pkt_time(pkt: *const ff::AVPacket, tb: f64) -> f64 {
    let t = if (*pkt).pts != ff::AV_NOPTS_VALUE {
        (*pkt).pts
    } else {
        (*pkt).dts
    };
    t as f64 * tb
}

/// Tudo que o corte abre; o Drop libera.
struct Cut {
    ic: *mut ff::AVFormatContext,
    oc: *mut ff::AVFormatContext,
    pkt: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
    dec: *mut ff::AVCodecContext,
    enc: *mut ff::AVCodecContext,
    /// Audio lido antes de saber onde o video comeca.
    pending: Vec<*mut ff::AVPacket>,
    /// Faixa de saida de cada faixa de entrada (-1 = fica de fora).
    map: Vec<i32>,
    video: usize,
    end: f64,
    /// Inicio do video na entrada: vira o tempo 0 da saida.
    t0: Option<f64>,
    /// Ultimo pts mandado ao encoder.
    last_pts: i64,
    frames: u64,
}

impl Drop for Cut {
    fn drop(&mut self) {
        // SAFETY: cada ponteiro e nulo ou veio do FFmpeg; as funcoes aceitam nulo.
        unsafe {
            for mut p in self.pending.drain(..) {
                ff::av_packet_free(&mut p);
            }
            ff::avcodec_free_context(&mut self.dec);
            ff::avcodec_free_context(&mut self.enc);
            ff::av_frame_free(&mut self.frame);
            ff::av_packet_free(&mut self.pkt);
            if !self.oc.is_null() {
                if !(*self.oc).pb.is_null() {
                    ff::avio_closep(&mut (*self.oc).pb);
                }
                ff::avformat_free_context(self.oc);
                self.oc = null_mut();
            }
            ff::avformat_close_input(&mut self.ic);
        }
    }
}

impl Cut {
    fn new() -> Self {
        Self {
            ic: null_mut(),
            oc: null_mut(),
            pkt: null_mut(),
            frame: null_mut(),
            dec: null_mut(),
            enc: null_mut(),
            pending: Vec::new(),
            map: Vec::new(),
            video: 0,
            end: 0.0,
            t0: None,
            last_pts: -1,
            frames: 0,
        }
    }

    unsafe fn stream(&self, i: usize) -> *mut ff::AVStream {
        *(*self.ic).streams.add(i)
    }

    unsafe fn tb(&self, i: usize) -> f64 {
        q((*self.stream(i)).time_base)
    }

    unsafe fn out_stream(&self, i: usize) -> *mut ff::AVStream {
        *(*self.oc).streams.add(self.map[i] as usize)
    }

    /// Volta para o keyframe do video em `t` ou antes.
    unsafe fn seek(&mut self, t: f64) -> Result<(), String> {
        let ts = (t / self.tb(self.video)).floor() as i64;
        check(
            ff::av_seek_frame(self.ic, self.video as i32, ts, ff::AVSEEK_FLAG_BACKWARD),
            "seek in the clip",
        )?;
        Ok(())
    }

    /// O keyframe onde o video recomeca ao voltar para `t`: (tempo, e keyframe).
    unsafe fn keyframe_before(&mut self, t: f64) -> Result<Option<(f64, bool)>, String> {
        self.seek(t)?;
        while ff::av_read_frame(self.ic, self.pkt) >= 0 {
            let i = (*self.pkt).stream_index as usize;
            let found = (i == self.video).then(|| {
                (
                    pkt_time(self.pkt, self.tb(i)),
                    (*self.pkt).flags & ff::AV_PKT_FLAG_KEY != 0,
                )
            });
            ff::av_packet_unref(self.pkt);
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    unsafe fn run(&mut self, src: &Path, start: f64, end: f64, dest: &Path) -> Result<(), String> {
        ff::av_log_set_level(ff::AV_LOG_ERROR);
        self.end = end;
        let (cin, cout) = (cstr(src)?, cstr(dest)?);
        check(
            ff::avformat_open_input(&mut self.ic, cin.as_ptr(), std::ptr::null(), null_mut()),
            "open the clip",
        )?;
        check(
            ff::avformat_find_stream_info(self.ic, null_mut()),
            "read the clip",
        )?;
        self.pkt = ff::av_packet_alloc();
        self.frame = ff::av_frame_alloc();
        if self.pkt.is_null() || self.frame.is_null() {
            return Err("out of memory".into());
        }
        let v = ff::av_find_best_stream(
            self.ic,
            ff::AVMediaType::AVMEDIA_TYPE_VIDEO,
            -1,
            -1,
            null_mut(),
            0,
        );
        if v < 0 {
            return Err("the clip has no video".into());
        }
        self.video = v as usize;
        let vst = self.stream(self.video);
        // O fps nominal (o medio sai quebrado quando os tempos tremem).
        let mut rate = (*vst).r_frame_rate;
        if rate.num <= 0 || rate.den <= 0 || q(rate) > 1000.0 {
            rate = (*vst).avg_frame_rate;
        }
        if rate.num <= 0 || rate.den <= 0 {
            rate = ff::AVRational { num: 60, den: 1 };
        }
        // Meio quadro: tolerancia para "o quadro de `start`".
        let half = 0.5 / q(rate);

        // `start` cai num keyframe? Entao basta copiar a partir dele.
        let kf = self.keyframe_before(start + half)?;
        let copy = kf.filter(|&(t, key)| key && t >= start - half).map(|k| k.0);

        // Saida: o video e o audio, na ordem da entrada.
        let fmt = CString::new("mp4").unwrap();
        check(
            ff::avformat_alloc_output_context2(
                &mut self.oc,
                null_mut(),
                fmt.as_ptr(),
                cout.as_ptr(),
            ),
            "create the file",
        )?;
        let global = (*(*self.oc).oformat).flags & ff::AVFMT_GLOBALHEADER != 0;
        self.map = vec![-1; (*self.ic).nb_streams as usize];
        for i in 0..self.map.len() {
            let st = self.stream(i);
            let kind = (*(*st).codecpar).codec_type;
            if i != self.video && kind != ff::AVMediaType::AVMEDIA_TYPE_AUDIO {
                continue;
            }
            let out = ff::avformat_new_stream(self.oc, std::ptr::null());
            if out.is_null() {
                return Err("avformat_new_stream failed".into());
            }
            if i == self.video && copy.is_none() {
                self.open_codecs(rate, global)?;
                check(
                    ff::avcodec_parameters_from_context((*out).codecpar, self.enc),
                    "avcodec_parameters_from_context",
                )?;
                (*out).time_base = (*self.enc).time_base;
            } else {
                check(
                    ff::avcodec_parameters_copy((*out).codecpar, (*st).codecpar),
                    "avcodec_parameters_copy",
                )?;
                (*(*out).codecpar).codec_tag = 0;
                (*out).time_base = (*st).time_base;
            }
            self.map[i] = (*out).index;
        }
        check(
            ff::avio_open(&mut (*self.oc).pb, cout.as_ptr(), ff::AVIO_FLAG_WRITE),
            "open the file",
        )?;
        check(
            ff::avformat_write_header(self.oc, null_mut()),
            "write the file",
        )?;

        // Do keyframe em diante (um pouco antes, na copia, para pegar o audio
        // que fica antes dele no arquivo).
        match copy {
            Some(t) => {
                self.t0 = Some(t);
                self.seek(t - 0.5)?;
            }
            None => self.seek(start + half)?,
        }
        while ff::av_read_frame(self.ic, self.pkt) >= 0 {
            let i = (*self.pkt).stream_index as usize;
            if self.map.get(i).is_none_or(|&m| m < 0) {
                ff::av_packet_unref(self.pkt);
                continue;
            }
            let time = pkt_time(self.pkt, self.tb(i));
            if i != self.video {
                if self.t0.is_some() {
                    let p = self.pkt;
                    self.write_audio(p)?;
                } else {
                    let p = ff::av_packet_clone(self.pkt);
                    ff::av_packet_unref(self.pkt);
                    if p.is_null() {
                        return Err("out of memory".into());
                    }
                    self.pending.push(p);
                }
                continue;
            }
            // Bem depois do fim: nao precisa ler mais nada.
            if time >= end + 1.0 {
                ff::av_packet_unref(self.pkt);
                break;
            }
            match copy {
                Some(t0) => {
                    if time < t0 - 1e-6 || time >= end - 1e-6 {
                        ff::av_packet_unref(self.pkt);
                        continue;
                    }
                    let tb = self.tb(i);
                    let off = (t0 / tb).round() as i64;
                    let p = self.pkt;
                    if (*p).pts != ff::AV_NOPTS_VALUE {
                        (*p).pts -= off;
                    }
                    if (*p).dts != ff::AV_NOPTS_VALUE {
                        (*p).dts -= off;
                    }
                    (*p).flags &= !ff::AV_PKT_FLAG_DISCARD;
                    self.frames += 1;
                    self.write(i, p)?;
                }
                None => {
                    let r = ff::avcodec_send_packet(self.dec, self.pkt);
                    ff::av_packet_unref(self.pkt);
                    if r < 0 && r != ff::AVERROR_INVALIDDATA {
                        check(r, "decode the video")?;
                    }
                    self.encode_decoded(start - half)?;
                }
            }
        }
        if copy.is_none() {
            // O que ficou dentro do decodificador e do encoder.
            ff::avcodec_send_packet(self.dec, std::ptr::null());
            self.encode_decoded(start - half)?;
            check(
                ff::avcodec_send_frame(self.enc, std::ptr::null()),
                "encode the video",
            )?;
            self.drain_encoder()?;
        }
        if self.frames == 0 || self.t0.is_none() {
            return Err("the clip has no video in that range".into());
        }
        self.flush_pending()?;
        check(ff::av_write_trailer(self.oc), "finish the file")?;
        Ok(())
    }

    /// Decodificador do video e o encoder do mesmo codec (NVENC se tiver,
    /// senao o do processador), com o mesmo tamanho, fps e formato de pixel.
    unsafe fn open_codecs(&mut self, rate: ff::AVRational, global: bool) -> Result<(), String> {
        let st = self.stream(self.video);
        let par = (*st).codecpar;
        let codec = ff::avcodec_find_decoder((*par).codec_id);
        if codec.is_null() {
            return Err("FFmpeg can't decode this video".into());
        }
        self.dec = ff::avcodec_alloc_context3(codec);
        if self.dec.is_null() {
            return Err("out of memory".into());
        }
        check(
            ff::avcodec_parameters_to_context(self.dec, par),
            "read the video",
        )?;
        (*self.dec).pkt_timebase = (*st).time_base;
        (*self.dec).thread_count = 0;
        check(
            ff::avcodec_open2(self.dec, codec, null_mut()),
            "open the video decoder",
        )?;

        let same = match (*par).codec_id {
            ff::AVCodecID::AV_CODEC_ID_HEVC => ["hevc_nvenc", "libx265"],
            ff::AVCodecID::AV_CODEC_ID_AV1 => ["av1_nvenc", "libsvtav1"],
            _ => ["h264_nvenc", "libx264"],
        };
        let mut last_err = String::from("no video encoder available");
        for name in same.into_iter().chain(["h264_nvenc", "libx264"]) {
            match self.open_encoder(name, rate, global) {
                Ok(()) => return Ok(()),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    unsafe fn open_encoder(
        &mut self,
        name: &str,
        rate: ff::AVRational,
        global: bool,
    ) -> Result<(), String> {
        let cname = CString::new(name).unwrap();
        let codec = ff::avcodec_find_encoder_by_name(cname.as_ptr());
        if codec.is_null() {
            return Err(format!("FFmpeg has no {name} encoder"));
        }
        let mut enc = ff::avcodec_alloc_context3(codec);
        if enc.is_null() {
            return Err("out of memory".into());
        }
        let d = &*self.dec;
        let e = &mut *enc;
        e.width = d.width;
        e.height = d.height;
        e.pix_fmt = if d.pix_fmt == ff::AVPixelFormat::AV_PIX_FMT_NONE {
            ff::AVPixelFormat::AV_PIX_FMT_YUV420P
        } else {
            d.pix_fmt
        };
        e.sample_aspect_ratio = d.sample_aspect_ratio;
        e.framerate = rate;
        e.time_base = ff::AVRational {
            num: rate.den,
            den: rate.num,
        };
        e.gop_size = (2.0 * q(rate)).round().max(1.0) as i32;
        e.max_b_frames = 0;
        e.color_range = d.color_range;
        e.colorspace = d.colorspace;
        e.color_primaries = d.color_primaries;
        e.color_trc = d.color_trc;
        e.chroma_sample_location = d.chroma_sample_location;
        e.thread_count = 0;
        if global {
            e.flags |= ff::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
        }
        let opts: &[(&str, &str)] = if name.ends_with("_nvenc") {
            &[
                ("preset", "p5"),
                ("tune", "hq"),
                ("rc", "vbr"),
                ("cq", "19"),
            ]
        } else if name == "libsvtav1" {
            &[("preset", "8"), ("crf", "28")]
        } else {
            &[("preset", "fast"), ("crf", "18")]
        };
        for (k, v) in opts {
            let (k, v) = (CString::new(*k).unwrap(), CString::new(*v).unwrap());
            // Opcao que o encoder nao tem fica no padrao dele.
            ff::av_opt_set(e.priv_data, k.as_ptr(), v.as_ptr(), 0);
        }
        if let Err(err) = check(
            ff::avcodec_open2(enc, codec, null_mut()),
            &format!("open {name}"),
        ) {
            ff::avcodec_free_context(&mut enc);
            return Err(err);
        }
        self.enc = enc;
        Ok(())
    }

    /// Manda ao encoder os quadros decodificados dentro do trecho. O primeiro
    /// (o de `start`) vira o tempo 0 e um keyframe.
    unsafe fn encode_decoded(&mut self, from: f64) -> Result<(), String> {
        let vtb = self.tb(self.video);
        while ff::avcodec_receive_frame(self.dec, self.frame) >= 0 {
            let ts = (*self.frame).best_effort_timestamp;
            let t = if ts == ff::AV_NOPTS_VALUE {
                f64::NAN
            } else {
                ts as f64 * vtb
            };
            if t.is_nan() || t < from || t >= self.end - 1e-6 {
                ff::av_frame_unref(self.frame);
                continue;
            }
            let first = self.t0.is_none();
            let t0 = *self.t0.get_or_insert(t);
            if first {
                self.flush_pending()?;
            }
            let etb = q((*self.enc).time_base);
            let pts = (((t - t0) / etb).round() as i64).max(self.last_pts + 1);
            self.last_pts = pts;
            let f = &mut *self.frame;
            f.pts = pts;
            // No relogio do encoder (o decodificador deixa no da entrada, e o
            // encoder usaria a duracao no relogio errado).
            f.time_base = (*self.enc).time_base;
            f.duration = 1;
            f.pict_type = if first {
                ff::AVPictureType::AV_PICTURE_TYPE_I
            } else {
                ff::AVPictureType::AV_PICTURE_TYPE_NONE
            };
            let r = ff::avcodec_send_frame(self.enc, self.frame);
            ff::av_frame_unref(self.frame);
            check(r, "encode the video")?;
            self.frames += 1;
            self.drain_encoder()?;
        }
        Ok(())
    }

    unsafe fn drain_encoder(&mut self) -> Result<(), String> {
        loop {
            let r = ff::avcodec_receive_packet(self.enc, self.pkt);
            if r == ff::AVERROR(libc::EAGAIN) || r == ff::AVERROR_EOF {
                return Ok(());
            }
            check(r, "encode the video")?;
            let ost = self.out_stream(self.video);
            ff::av_packet_rescale_ts(self.pkt, (*self.enc).time_base, (*ost).time_base);
            (*self.pkt).stream_index = (*ost).index;
            (*self.pkt).pos = -1;
            check(
                ff::av_interleaved_write_frame(self.oc, self.pkt),
                "write the file",
            )?;
        }
    }

    /// Audio dentro do trecho, no relogio da saida (consome o pacote).
    unsafe fn write_audio(&mut self, p: *mut ff::AVPacket) -> Result<(), String> {
        let i = (*p).stream_index as usize;
        let tb = self.tb(i);
        let (time, dur) = (pkt_time(p, tb), (*p).duration as f64 * tb);
        let t0 = self.t0.unwrap_or(0.0);
        if time + dur <= t0 + 1e-6 || time >= self.end - 1e-6 {
            ff::av_packet_unref(p);
            return Ok(());
        }
        let off = (t0 / tb).round() as i64;
        if (*p).pts != ff::AV_NOPTS_VALUE {
            (*p).pts -= off;
        }
        if (*p).dts != ff::AV_NOPTS_VALUE {
            (*p).dts -= off;
        }
        (*p).flags &= !ff::AV_PKT_FLAG_DISCARD;
        self.write(i, p)
    }

    /// Grava o pacote da faixa de entrada `i` (ja no relogio da saida).
    unsafe fn write(&mut self, i: usize, p: *mut ff::AVPacket) -> Result<(), String> {
        let ost = self.out_stream(i);
        ff::av_packet_rescale_ts(p, (*self.stream(i)).time_base, (*ost).time_base);
        (*p).stream_index = (*ost).index;
        (*p).pos = -1;
        check(ff::av_interleaved_write_frame(self.oc, p), "write the file")?;
        Ok(())
    }

    /// O audio guardado enquanto o inicio do video nao era conhecido.
    unsafe fn flush_pending(&mut self) -> Result<(), String> {
        for mut p in std::mem::take(&mut self.pending) {
            let r = self.write_audio(p);
            ff::av_packet_free(&mut p);
            r?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const FPS: i32 = 30;
    const RATE: i32 = 48_000;

    /// Um clipe de teste: `secs` segundos de video H.264 a 30 fps com
    /// keyframe a cada segundo e uma faixa de audio AAC. `None` se o FFmpeg
    /// nao tiver encoder H.264.
    unsafe fn make_clip(path: &Path, secs: i32) -> Option<()> {
        let venc = ["libx264", "h264_nvenc"].into_iter().find_map(|n| {
            let c = CString::new(n).unwrap();
            let e = ff::avcodec_find_encoder_by_name(c.as_ptr());
            (!e.is_null()).then_some(e)
        })?;
        let aenc = ff::avcodec_find_encoder(ff::AVCodecID::AV_CODEC_ID_AAC);
        assert!(!aenc.is_null());
        let cpath = cstr(path).unwrap();
        let fmt = CString::new("mp4").unwrap();
        let mut oc = null_mut();
        assert!(
            ff::avformat_alloc_output_context2(&mut oc, null_mut(), fmt.as_ptr(), cpath.as_ptr())
                >= 0
        );

        let mut v = ff::avcodec_alloc_context3(venc);
        (*v).width = 320;
        (*v).height = 240;
        (*v).pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_YUV420P;
        (*v).time_base = ff::AVRational { num: 1, den: FPS };
        (*v).framerate = ff::AVRational { num: FPS, den: 1 };
        (*v).gop_size = FPS;
        (*v).keyint_min = FPS;
        (*v).max_b_frames = 0;
        (*v).flags |= ff::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
        let sc = CString::new("sc_threshold").unwrap();
        let zero = CString::new("0").unwrap();
        ff::av_opt_set((*v).priv_data, sc.as_ptr(), zero.as_ptr(), 0);
        assert!(ff::avcodec_open2(v, venc, null_mut()) >= 0);
        let vs = ff::avformat_new_stream(oc, std::ptr::null());
        ff::avcodec_parameters_from_context((*vs).codecpar, v);
        (*vs).time_base = (*v).time_base;

        let mut a = ff::avcodec_alloc_context3(aenc);
        (*a).sample_fmt = ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP;
        (*a).sample_rate = RATE;
        ff::av_channel_layout_default(&mut (*a).ch_layout, 2);
        (*a).time_base = ff::AVRational { num: 1, den: RATE };
        (*a).flags |= ff::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
        assert!(ff::avcodec_open2(a, aenc, null_mut()) >= 0);
        let as_ = ff::avformat_new_stream(oc, std::ptr::null());
        ff::avcodec_parameters_from_context((*as_).codecpar, a);
        (*as_).time_base = (*a).time_base;

        assert!(ff::avio_open(&mut (*oc).pb, cpath.as_ptr(), ff::AVIO_FLAG_WRITE) >= 0);
        assert!(ff::avformat_write_header(oc, null_mut()) >= 0);
        let mut pkt = ff::av_packet_alloc();
        let write =
            |ctx: *mut ff::AVCodecContext, st: *mut ff::AVStream, pkt: *mut ff::AVPacket| {
                while ff::avcodec_receive_packet(ctx, pkt) >= 0 {
                    ff::av_packet_rescale_ts(pkt, (*ctx).time_base, (*st).time_base);
                    (*pkt).stream_index = (*st).index;
                    assert!(ff::av_interleaved_write_frame(oc, pkt) >= 0);
                }
            };

        let mut vf = ff::av_frame_alloc();
        (*vf).width = 320;
        (*vf).height = 240;
        (*vf).format = ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
        assert!(ff::av_frame_get_buffer(vf, 0) >= 0);
        let mut af = ff::av_frame_alloc();
        let n = (*a).frame_size;
        (*af).nb_samples = n;
        (*af).format = ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP as i32;
        (*af).sample_rate = RATE;
        ff::av_channel_layout_copy(&mut (*af).ch_layout, &(*a).ch_layout);
        assert!(ff::av_frame_get_buffer(af, 0) >= 0);

        let (mut fi, mut ai) = (0i64, 0i64);
        let total = (secs * FPS) as i64;
        while fi < total {
            // Audio ate o tempo do quadro, para sair intercalado.
            while ai * (n as i64) * (FPS as i64) < fi * RATE as i64 {
                ff::av_frame_make_writable(af);
                for c in 0..2 {
                    let d = (*af).data[c] as *mut f32;
                    for s in 0..n as usize {
                        let t = (ai * n as i64 + s as i64) as f32 / RATE as f32;
                        *d.add(s) = (t * 440.0 * std::f32::consts::TAU).sin() * 0.2;
                    }
                }
                (*af).pts = ai * n as i64;
                assert!(ff::avcodec_send_frame(a, af) >= 0);
                write(a, as_, pkt);
                ai += 1;
            }
            ff::av_frame_make_writable(vf);
            for y in 0..240usize {
                let row = (*vf).data[0].add(y * (*vf).linesize[0] as usize);
                for x in 0..320usize {
                    *row.add(x) = ((x + y + fi as usize * 4) % 256) as u8;
                }
            }
            for p in 1..3 {
                for y in 0..120usize {
                    let row = (*vf).data[p].add(y * (*vf).linesize[p] as usize);
                    std::ptr::write_bytes(row, 128, 160);
                }
            }
            (*vf).pts = fi;
            assert!(ff::avcodec_send_frame(v, vf) >= 0);
            write(v, vs, pkt);
            fi += 1;
        }
        ff::avcodec_send_frame(v, std::ptr::null());
        write(v, vs, pkt);
        ff::avcodec_send_frame(a, std::ptr::null());
        write(a, as_, pkt);
        assert!(ff::av_write_trailer(oc) >= 0);
        ff::av_packet_free(&mut pkt);
        ff::av_frame_free(&mut vf);
        ff::av_frame_free(&mut af);
        ff::avcodec_free_context(&mut v);
        ff::avcodec_free_context(&mut a);
        ff::avio_closep(&mut (*oc).pb);
        ff::avformat_free_context(oc);
        Some(())
    }

    /// O que interessa do arquivo cortado.
    struct Probe {
        /// pts (s), keyframe?, descartado pela edit list? do 1o pacote de video.
        first_video: (f64, bool, bool),
        /// Keyframes do video na ordem dos pacotes.
        keys: Vec<bool>,
        first_audio: f64,
        duration: f64,
    }

    unsafe fn probe(path: &Path) -> Probe {
        let c = cstr(path).unwrap();
        let mut ic = null_mut();
        assert!(ff::avformat_open_input(&mut ic, c.as_ptr(), std::ptr::null(), null_mut()) >= 0);
        assert!(ff::avformat_find_stream_info(ic, null_mut()) >= 0);
        let mut pkt = ff::av_packet_alloc();
        let mut keys = Vec::new();
        let (mut first_video, mut first_audio) = (None, None);
        while ff::av_read_frame(ic, pkt) >= 0 {
            let st = *(*ic).streams.add((*pkt).stream_index as usize);
            let t = pkt_time(pkt, q((*st).time_base));
            let key = (*pkt).flags & ff::AV_PKT_FLAG_KEY != 0;
            let discard = (*pkt).flags & ff::AV_PKT_FLAG_DISCARD != 0;
            if (*(*st).codecpar).codec_type == ff::AVMediaType::AVMEDIA_TYPE_VIDEO {
                first_video.get_or_insert((t, key, discard));
                keys.push(key);
            } else {
                first_audio.get_or_insert(t);
            }
            ff::av_packet_unref(pkt);
        }
        let duration = (*ic).duration as f64 / ff::AV_TIME_BASE as f64;
        ff::av_packet_free(&mut pkt);
        ff::avformat_close_input(&mut ic);
        Probe {
            first_video: first_video.unwrap(),
            keys,
            first_audio: first_audio.unwrap(),
            duration,
        }
    }

    /// Caixas MP4 dentro de `b`: (tipo, conteudo).
    fn boxes(b: &[u8]) -> Vec<(&[u8], &[u8])> {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 8 <= b.len() {
            let mut size = u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as usize;
            let mut head = 8;
            if size == 1 {
                size = u64::from_be_bytes(b[i + 8..i + 16].try_into().unwrap()) as usize;
                head = 16;
            } else if size == 0 {
                size = b.len() - i;
            }
            if size < head || i + size > b.len() {
                break;
            }
            out.push((&b[i + 4..i + 8], &b[i + head..i + size]));
            i += size;
        }
        out
    }

    fn child<'a>(b: &'a [u8], kind: &[u8]) -> Option<&'a [u8]> {
        boxes(b)
            .into_iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, v)| v)
    }

    /// `media_time` da primeira entrada da edit list da faixa de video
    /// (`None` = a faixa nao tem edit list).
    fn video_edit_list(path: &Path) -> Option<i64> {
        let file = std::fs::read(path).unwrap();
        let moov = child(&file, b"moov").expect("moov");
        for (kind, trak) in boxes(moov) {
            if kind != b"trak" {
                continue;
            }
            let hdlr = child(trak, b"mdia")
                .and_then(|m| child(m, b"hdlr"))
                .unwrap();
            if &hdlr[8..12] != b"vide" {
                continue;
            }
            let elst = child(trak, b"edts").and_then(|e| child(e, b"elst"))?;
            // versao (1) + flags (3) + quantidade (4), depois as entradas.
            let e = &elst[8..];
            return Some(if elst[0] == 1 {
                i64::from_be_bytes(e[8..16].try_into().unwrap())
            } else {
                i32::from_be_bytes(e[4..8].try_into().unwrap()) as i64
            });
        }
        panic!("sem faixa de video")
    }

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("clipr-corte-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn cut_starts_on_keyframe_at_zero() {
        let src = tmp("orig.mp4");
        // SAFETY: so FFmpeg com ponteiros criados aqui.
        if unsafe { make_clip(&src, 4) }.is_none() {
            eprintln!("sem encoder H.264 no FFmpeg: teste pulado");
            return;
        }
        // 1,3 s nao e keyframe (eles estao em 0, 1, 2, 3 s): recodifica.
        // 2,0 s e keyframe: copia.
        for (start, end, name) in [(1.3, 3.5, "meio.mp4"), (2.0, 3.5, "key.mp4")] {
            let out = tmp(name);
            trim(&src, start, end, &out).unwrap();
            // SAFETY: idem.
            let p = unsafe { probe(&out) };
            let (pts, key, discard) = p.first_video;
            assert_eq!(pts, 0.0, "{name}: primeiro quadro no tempo 0");
            assert!(key && !discard, "{name}: comeca num keyframe visivel");
            assert!(p.keys[0]);
            // Nenhum quadro de video escondido pela edit list.
            let el = video_edit_list(&out);
            assert!(el.is_none_or(|m| m == 0), "{name}: edit list {el:?}");
            // Audio alinhado: comeca no maximo um pacote AAC antes do video.
            assert!(
                p.first_audio <= 0.0 && p.first_audio > -1024.0 / RATE as f64 - 1e-3,
                "{name}: audio em {}",
                p.first_audio
            );
            // Duracao certa (no maximo um quadro de diferenca), e todos os
            // quadros do trecho.
            let want = end - start;
            assert!(
                (p.duration - want).abs() <= 1.5 / FPS as f64,
                "{name}: duracao {} (queria {want})",
                p.duration
            );
            let frames = p.keys.len() as f64;
            assert!(
                (frames - want * FPS as f64).abs() <= 1.0,
                "{name}: {frames} quadros"
            );
            assert!(!out.with_extension("mp4.part").exists());
        }
        std::fs::remove_dir_all(src.parent().unwrap()).unwrap();
    }
}
