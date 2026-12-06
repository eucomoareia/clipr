//! Buffer de replay: os ultimos N segundos de pacotes ja codificados, na RAM.
//! Salvar e so escrever esses pacotes num MP4, sem codificar de novo.

use super::encoder::{check, CodecParams, Packet};
use ffmpeg_sys_next as ff;
use std::collections::VecDeque;
use std::ffi::CString;
use std::path::Path;
use std::sync::Arc;

/// A faixa 0 e sempre o video.
pub const VIDEO: usize = 0;

#[derive(Clone)]
pub struct Entry {
    pub stream: usize,
    /// Segundos desde o inicio do replay.
    pub t: f64,
    pub pkt: Packet,
}

pub struct Replay {
    pub seconds: f64,
    entries: VecDeque<Entry>,
    pub bytes: usize,
    pub streams: Vec<Arc<CodecParams>>,
}

/// O que vai para o arquivo.
pub struct Clip {
    pub streams: Vec<Arc<CodecParams>>,
    pub entries: Vec<Entry>,
    /// Instante do primeiro quadro (um keyframe).
    pub start: f64,
}

impl Replay {
    pub fn new(seconds: u32, streams: Vec<Arc<CodecParams>>) -> Self {
        Self {
            seconds: seconds as f64,
            entries: VecDeque::new(),
            bytes: 0,
            streams,
        }
    }

    pub fn push(&mut self, stream: usize, t: f64, pkt: Packet) {
        self.bytes += pkt.data.len();
        self.entries.push_back(Entry { stream, t, pkt });
        // Guarda uns segundos a mais para sempre ter um keyframe no comeco.
        let keep_from = t - self.seconds - SLACK;
        while self.entries.front().is_some_and(|e| e.t < keep_from) {
            let e = self.entries.pop_front().unwrap();
            self.bytes -= e.pkt.data.len();
        }
    }

    /// Segundos de video guardados.
    pub fn buffered(&self) -> f64 {
        match (self.entries.front(), self.entries.back()) {
            (Some(a), Some(b)) => (b.t - a.t).min(self.seconds),
            _ => 0.0,
        }
    }

    /// Os ultimos `seconds`, comecando num keyframe do video. `trim_end`
    /// tira os ultimos segundos (o tempo em que o overlay estava aberto).
    pub fn clip(&self, trim_end: f64) -> Option<Clip> {
        let last = self.entries.back()?.t;
        let first = self.entries.front()?.t;
        let newest = (last - trim_end.max(0.0)).max(first);
        let want = newest - self.seconds;
        let keys = self
            .entries
            .iter()
            .filter(|e| e.stream == VIDEO && e.pkt.key && e.t <= newest);
        // O ultimo keyframe antes do inicio pedido, senao o primeiro que houver.
        let start = keys
            .clone()
            .rfind(|e| e.t <= want)
            .or_else(|| keys.clone().next())?
            .t;
        let entries = self
            .entries
            .iter()
            .filter(|e| e.t >= start - 1e-6 && e.t <= newest + 1e-6)
            .cloned()
            .collect();
        Some(Clip {
            streams: self.streams.clone(),
            entries,
            start,
        })
    }
}

/// Segundos guardados alem da duracao: o keyframe anterior e o tempo em que
/// o overlay fica aberto (esse trecho sai do fim do clipe).
const SLACK: f64 = 15.0;

/// Escreve o clipe num MP4. Grava num `.part` e renomeia no fim.
pub fn write_mp4(clip: &Clip, path: &Path) -> Result<(), String> {
    let tmp = path.with_extension("mp4.part");
    let result = unsafe { mux(clip, &tmp) };
    match result {
        Ok(()) => std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

unsafe fn mux(clip: &Clip, path: &Path) -> Result<(), String> {
    let cpath = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    let fmt = CString::new("mp4").unwrap();
    let mut oc: *mut ff::AVFormatContext = std::ptr::null_mut();
    check(
        ff::avformat_alloc_output_context2(&mut oc, std::ptr::null(), fmt.as_ptr(), cpath.as_ptr()),
        "avformat_alloc_output_context2",
    )?;
    let result = (|| {
        let mut out_streams = Vec::new();
        for p in &clip.streams {
            let st = ff::avformat_new_stream(oc, std::ptr::null());
            if st.is_null() {
                return Err("avformat_new_stream failed".to_string());
            }
            check(
                ff::avcodec_parameters_copy((*st).codecpar, p.ptr),
                "avcodec_parameters_copy",
            )?;
            (*(*st).codecpar).codec_tag = 0;
            (*st).time_base = p.time_base;
            out_streams.push(st);
        }
        check(
            ff::avio_open(&mut (*oc).pb, cpath.as_ptr(), ff::AVIO_FLAG_WRITE),
            "open the file",
        )?;
        check(
            ff::avformat_write_header(oc, std::ptr::null_mut()),
            "avformat_write_header",
        )?;

        // Tudo comeca em zero no keyframe inicial.
        let offsets: Vec<i64> = clip
            .streams
            .iter()
            .map(|p| (clip.start * p.time_base.den as f64 / p.time_base.num as f64).round() as i64)
            .collect();
        for e in &clip.entries {
            let src_tb = clip.streams[e.stream].time_base;
            let st = out_streams[e.stream];
            let pts = e.pkt.pts - offsets[e.stream];
            let dts = e.pkt.dts - offsets[e.stream];
            if pts < 0 || dts < 0 {
                continue;
            }
            let mut pkt = ff::av_packet_alloc();
            if pkt.is_null() {
                return Err("av_packet_alloc failed".to_string());
            }
            if let Err(err) = check(
                ff::av_new_packet(pkt, e.pkt.data.len() as i32),
                "av_new_packet",
            ) {
                ff::av_packet_free(&mut pkt);
                return Err(err);
            }
            std::ptr::copy_nonoverlapping(e.pkt.data.as_ptr(), (*pkt).data, e.pkt.data.len());
            (*pkt).pts = pts;
            (*pkt).dts = dts;
            (*pkt).duration = e.pkt.duration;
            (*pkt).stream_index = e.stream as i32;
            if e.pkt.key {
                (*pkt).flags |= ff::AV_PKT_FLAG_KEY;
            }
            ff::av_packet_rescale_ts(pkt, src_tb, (*st).time_base);
            let r = ff::av_interleaved_write_frame(oc, pkt);
            ff::av_packet_free(&mut pkt);
            check(r, "av_interleaved_write_frame")?;
        }
        check(ff::av_write_trailer(oc), "av_write_trailer")?;
        Ok(())
    })();
    if !(*oc).pb.is_null() {
        ff::avio_closep(&mut (*oc).pb);
    }
    ff::avformat_free_context(oc);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(pts: i64, key: bool) -> Packet {
        Packet {
            data: vec![0u8; 10].into(),
            pts,
            dts: pts,
            duration: 1,
            key,
        }
    }

    #[test]
    fn clip_starts_on_keyframe_and_trims() {
        let mut r = Replay::new(10, Vec::new());
        // 30 s de video a 1 fps, keyframe a cada 2 s, e audio junto.
        for i in 0..30 {
            r.push(VIDEO, i as f64, pkt(i, i % 2 == 0));
            r.push(1, i as f64 + 0.5, pkt(i, true));
        }
        // Guarda 10 s + a folga.
        assert!(r.entries.front().unwrap().t >= 29.5 - 10.0 - SLACK - 1e-9);
        // Overlay aberto nos ultimos 5 s: o clipe acaba em 24,5 e tem 10 s.
        let t = r.clip(5.0).unwrap();
        assert_eq!(t.start, 14.0);
        assert!(t.entries.iter().all(|e| e.t <= 24.5 + 1e-9));
        assert_eq!(t.entries.last().unwrap().t, 24.5);
        let c = r.clip(0.0).unwrap();
        // Queria comecar em 19; o keyframe anterior e o 18.
        assert_eq!(c.start, 18.0);
        assert!(c.entries.first().unwrap().pkt.key);
        assert!(c.entries.iter().all(|e| e.t >= 18.0));
        assert_eq!(r.bytes, r.entries.len() * 10);
    }
}
