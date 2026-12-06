//! Audio do replay: captura o som do computador e o microfone pelo PipeWire,
//! coloca cada um numa linha do tempo presa ao relogio do video e mistura.

use super::encoder::{AudioEncoder, Packet, SAMPLE_RATE};
use pipewire as pw;
use pw::spa;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;

const RATE: f64 = SAMPLE_RATE as f64;
/// O audio e codificado com este atraso, para dar tempo de chegar.
pub const DELAY: f64 = 0.12;

/// Linha do tempo de uma fonte: amostras estereo intercaladas, indexadas pelo
/// numero do quadro de audio desde o inicio do replay.
pub struct Ring {
    buf: Vec<f32>,
    frames: i64,
    written_until: i64,
    started: bool,
}

impl Ring {
    pub fn new(seconds: f64) -> Self {
        let frames = (seconds * RATE) as i64;
        Self {
            buf: vec![0.0; frames as usize * 2],
            frames,
            written_until: 0,
            started: false,
        }
    }

    /// Escreve `samples` (L R L R...) comecando no quadro `start`. Se `start`
    /// estiver perto de onde a ultima escrita parou, continua de la (o relogio
    /// de chegada tem tremidas); senao pula para `start`.
    pub fn write(&mut self, start: i64, samples: &[f32]) {
        let n = (samples.len() / 2) as i64;
        let tolerance = (0.04 * RATE) as i64;
        let start = if self.started && (start - self.written_until).abs() <= tolerance {
            self.written_until
        } else {
            start
        };
        // Pulou para frente: o buraco vira silencio (senao sobraria audio de
        // uma volta antiga do buffer).
        if self.started && start > self.written_until {
            let end = start.min(self.written_until + self.frames);
            for f in self.written_until..end {
                let pos = (f.rem_euclid(self.frames) * 2) as usize;
                self.buf[pos] = 0.0;
                self.buf[pos + 1] = 0.0;
            }
        }
        self.started = true;
        for i in 0..n {
            let pos = ((start + i).rem_euclid(self.frames) * 2) as usize;
            self.buf[pos] = samples[i as usize * 2];
            self.buf[pos + 1] = samples[i as usize * 2 + 1];
        }
        self.written_until = start + n;
    }

    /// Soma `n` quadros a partir de `idx` em `left`/`right`, com ganho.
    /// O que nao chegou (ou ja foi sobrescrito) conta como silencio.
    pub fn mix_into(&self, idx: i64, gain: f32, left: &mut [f32], right: &mut [f32]) {
        let oldest = self.written_until - self.frames;
        for (i, (l, r)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
            let f = idx + i as i64;
            if f < oldest || f >= self.written_until {
                continue;
            }
            let pos = (f.rem_euclid(self.frames) * 2) as usize;
            *l += self.buf[pos] * gain;
            *r += self.buf[pos + 1] * gain;
        }
    }
}

/// Volume (em %) e nivel de pico de uma fonte, compartilhados com o socket.
#[derive(Default)]
pub struct Shared {
    pub volume: AtomicU32,
    pub peak: AtomicU32,
}

impl Shared {
    pub fn new(volume: u32) -> Arc<Self> {
        let s = Self::default();
        s.volume.store(volume, Ordering::Relaxed);
        Arc::new(s)
    }
    pub fn peak(&self) -> f32 {
        f32::from_bits(self.peak.load(Ordering::Relaxed))
    }
}

pub struct Source {
    pub ring: Rc<RefCell<Ring>>,
    pub shared: Arc<Shared>,
    _stream: pw::stream::StreamRc,
    _listener: pw::stream::StreamListener<()>,
}

/// Abre a captura. `system = true` grava o que sai na saida padrao (e segue a
/// troca de fone/caixa); senao grava o microfone padrao.
pub fn capture(
    core: &pw::core::CoreRc,
    system: bool,
    shared: Arc<Shared>,
    t0: Instant,
) -> Result<Source, String> {
    let mut props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Production",
        *pw::keys::APP_NAME => "clipr",
        *pw::keys::NODE_NAME => if system { "clipr-system" } else { "clipr-mic" },
    };
    if system {
        props.insert("stream.capture.sink", "true");
    }
    let stream = pw::stream::StreamRc::new(core.clone(), "clipr", props)
        .map_err(|e| format!("pipewire (audio): {e}"))?;
    let ring = Rc::new(RefCell::new(Ring::new(3.0)));
    let ring_cb = ring.clone();
    let shared_cb = shared.clone();
    let listener = stream
        .add_local_listener::<()>()
        .process(move |stream, _| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let Some(d) = buffer.datas_mut().first_mut() else {
                return;
            };
            let size = d.chunk().size() as usize;
            let offset = d.chunk().offset() as usize;
            let Some(bytes) = d.data() else { return };
            let Some(bytes) = bytes.get(offset..offset + size) else {
                return;
            };
            let samples: Vec<f32> = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect();
            let frames = samples.len() / 2;
            if frames == 0 {
                return;
            }
            let now = t0.elapsed().as_secs_f64();
            let start = ((now - frames as f64 / RATE) * RATE).round() as i64;
            ring_cb.borrow_mut().write(start, &samples);

            let gain = shared_cb.volume.load(Ordering::Relaxed) as f32 / 100.0;
            let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs())) * gain;
            let old = f32::from_bits(shared_cb.peak.load(Ordering::Relaxed));
            shared_cb
                .peak
                .store(peak.max(old * 0.8).to_bits(), Ordering::Relaxed);
        })
        .register()
        .map_err(|e| format!("pipewire (audio): {e}"))?;

    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(SAMPLE_RATE as u32);
    info.set_channels(2);
    let mut position = [0u32; spa::sys::SPA_AUDIO_MAX_CHANNELS as usize];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(position);
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let bytes = super::video::serialize(spa::pod::Value::Object(obj));
    let mut params = [spa::pod::Pod::from_bytes(&bytes).ok_or("invalid audio pod")?];
    stream
        .connect(
            spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(|e| format!("pipewire (audio): {e}"))?;
    Ok(Source {
        ring,
        shared,
        _stream: stream,
        _listener: listener,
    })
}

/// Uma faixa de audio do arquivo: o encoder e as fontes que entram nela.
pub struct Track {
    pub stream: usize,
    pub encoder: AudioEncoder,
    pub sources: Vec<usize>,
    produced: i64,
    left: Vec<f32>,
    right: Vec<f32>,
}

impl Track {
    pub fn new(stream: usize, encoder: AudioEncoder, sources: Vec<usize>) -> Self {
        let n = encoder.frame_size;
        Self {
            stream,
            encoder,
            sources,
            produced: 0,
            left: vec![0.0; n],
            right: vec![0.0; n],
        }
    }

    /// Codifica tudo o que ja da para codificar ate `now` (segundos desde o
    /// inicio). Devolve (instante, pacote).
    pub fn produce(&mut self, now: f64, sources: &[Source]) -> Result<Vec<(f64, Packet)>, String> {
        let n = self.encoder.frame_size;
        let target = ((now - DELAY) * RATE) as i64;
        // Ficou muito para tras (ex. a maquina travou): pula.
        if target - self.produced > (RATE as i64) * 2 {
            self.produced = target - n as i64;
        }
        let mut out = Vec::new();
        while self.produced + n as i64 <= target {
            self.left.fill(0.0);
            self.right.fill(0.0);
            for &s in &self.sources {
                let src = &sources[s];
                let gain = src.shared.volume.load(Ordering::Relaxed) as f32 / 100.0;
                src.ring
                    .borrow()
                    .mix_into(self.produced, gain, &mut self.left, &mut self.right);
            }
            for v in self.left.iter_mut().chain(self.right.iter_mut()) {
                *v = v.clamp(-1.0, 1.0);
            }
            let mut pkts = Vec::new();
            self.encoder
                .encode(&self.left, &self.right, self.produced, &mut pkts)?;
            for p in pkts {
                out.push((p.pts as f64 / RATE, p));
            }
            self.produced += n as i64;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(r: &Ring, idx: i64, n: usize) -> Vec<f32> {
        let (mut l, mut rr) = (vec![0.0; n], vec![0.0; n]);
        r.mix_into(idx, 1.0, &mut l, &mut rr);
        l
    }

    #[test]
    fn ring_continuity_and_gaps() {
        let mut r = Ring::new(1.0);
        r.write(100, &[1.0, 1.0, 2.0, 2.0]);
        // Chegou um pouco "cedo" pelo relogio: continua de 102.
        r.write(90, &[3.0, 3.0]);
        assert_eq!(read(&r, 100, 3), vec![1.0, 2.0, 3.0]);
        // Lacuna grande: pula, e o meio fica em silencio.
        r.write(10_000, &[5.0, 5.0]);
        assert_eq!(read(&r, 9_999, 3), vec![0.0, 5.0, 0.0]);
        // Uma volta inteira depois (48000 quadros), o lugar do 100 foi zerado
        // pelo pulo e nao devolve o audio antigo.
        r.write(48_100 + 10_000, &[7.0, 7.0]);
        assert_eq!(read(&r, 48_100 + 9_000, 1), vec![0.0]);
        // Antigo demais (fora da janela do buffer).
        assert_eq!(read(&r, 100, 1), vec![0.0]);
    }
}
