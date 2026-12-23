//! Áudio: captura -> Opus (48 kHz mono, 20 ms) -> UDP; UDP -> decodificação por pessoa -> mixagem -> saída.
//! Os streams do cpal não são `Send`, então vivem numa thread própria (a "thread de controle").

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use std::{
    collections::{HashMap, VecDeque},
    net::{SocketAddr, UdpSocket},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

pub const RATE: u32 = 48_000;
pub const FRAME: usize = 960; // 20 ms
const VAD_HANG_FRAMES: u32 = 15; // 300 ms
const JITTER_START: usize = FRAME * 3;
const JITTER_MAX: usize = FRAME * 10;

// Ajustes de voz globais: a interface escreve, a thread do codificador lê (sem lock).
pub static PTT_MODE: AtomicBool = AtomicBool::new(false);
pub static PTT_DOWN: AtomicBool = AtomicBool::new(false);
pub static DENOISE: AtomicBool = AtomicBool::new(true);
/// limiar de ativação por voz, posição 0..1 na escala do medidor (bits de f32)
static THRESHOLD: AtomicU32 = AtomicU32::new(0);
/// nível atual do microfone, mesma escala (bits de f32)
static LEVEL: AtomicU32 = AtomicU32::new(0);

const PTT_TAIL_FRAMES: u32 = 5; // 100 ms depois de soltar a tecla, para não cortar a última sílaba

/// RMS -> posição 0..1 (-60 dBFS .. -10 dBFS).
pub fn level_of(frame: &[f32]) -> f32 {
    let rms = (frame.iter().map(|s| s * s).sum::<f32>() / frame.len().max(1) as f32).sqrt();
    ((20.0 * rms.max(1e-6).log10() + 60.0) / 50.0).clamp(0.0, 1.0)
}

pub fn set_threshold(v: f32) {
    THRESHOLD.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
}

pub fn mic_level() -> f32 {
    f32::from_bits(LEVEL.load(Ordering::Relaxed))
}

/// Supressão de ruído (RNNoise, em Rust puro): blocos de 10 ms a 48 kHz, no próprio frame.
struct Denoise(Box<nnnoiseless::DenoiseState<'static>>);

impl Denoise {
    fn new() -> Denoise {
        Denoise(nnnoiseless::DenoiseState::new())
    }

    fn run(&mut self, frame: &mut [f32]) {
        const N: usize = nnnoiseless::DenoiseState::FRAME_SIZE;
        let (mut input, mut output) = ([0f32; N], [0f32; N]);
        for chunk in frame.chunks_exact_mut(N) {
            // o RNNoise trabalha na escala de inteiros de 16 bits
            for (i, s) in input.iter_mut().zip(chunk.iter()) {
                *i = *s * 32767.0;
            }
            self.0.process_frame(&mut output, &input);
            for (s, o) in chunk.iter_mut().zip(output.iter()) {
                *s = (*o / 32767.0).clamp(-1.0, 1.0);
            }
        }
    }
}

/// Microfone ligado só para o medidor das configurações (fora de chamada).
/// O stream do cpal vive na própria thread; soltar o `Monitor` encerra.
pub struct Monitor {
    stop: Arc<AtomicBool>,
}

impl Monitor {
    pub fn start(mic: String) -> Monitor {
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        thread::spawn(move || {
            let (tx, rx) = mpsc::sync_channel::<Vec<f32>>(4);
            let Ok(_stream) = open_input(&mic, tx) else { return };
            let mut denoise = Denoise::new();
            while !s2.load(Ordering::Relaxed) {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(mut f) => {
                        if DENOISE.load(Ordering::Relaxed) {
                            denoise.run(&mut f);
                        }
                        LEVEL.store(level_of(&f).to_bits(), Ordering::Relaxed)
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            LEVEL.store(0, Ordering::Relaxed);
        });
        Monitor { stop }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn open_input(mic: &str, tx: mpsc::SyncSender<Vec<f32>>) -> Result<cpal::Stream, String> {
    let host = cpal::default_host();
    let dev = pick(&host, mic, true).ok_or("Nenhum microfone encontrado.")?;
    let c = dev.default_input_config().map_err(|e| format!("Microfone: {e}"))?;
    let fmt = c.sample_format();
    let sc: cpal::StreamConfig = c.into();
    let s = match fmt {
        SampleFormat::F32 => build_input::<f32>(&dev, &sc, tx),
        SampleFormat::I16 => build_input::<i16>(&dev, &sc, tx),
        SampleFormat::U16 => build_input::<u16>(&dev, &sc, tx),
        SampleFormat::I32 => build_input::<i32>(&dev, &sc, tx),
        f => Err(format!("formato de áudio não suportado: {f:?}")),
    }
    .map_err(|e| format!("Microfone: {e}"))?;
    s.play().map_err(|e| format!("Microfone: {e}"))?;
    Ok(s)
}

#[derive(Clone, Default)]
pub struct AudioCfg {
    pub enabled: bool,
    pub mic: String,
    pub speaker: String,
}

struct PeerBuf {
    dec: opus::Decoder,
    q: VecDeque<f32>,
    last_seq: Option<u32>,
    last_rx: Instant,
    playing: bool,
}

pub struct Shared {
    pub muted: AtomicBool,
    pub deaf: AtomicBool,
    pub local_speaking: AtomicBool,
    /// instante (ms desde `epoch`, +1) do último pacote de cada slot; 0 = nunca/removido
    rx_ms: [AtomicU32; 32],
    epoch: Instant,
    /// volume local de cada slot (bits de f32)
    gain: [AtomicU32; 32],
    peers: Mutex<HashMap<u16, PeerBuf>>,
}

impl Shared {
    fn new() -> Shared {
        Shared {
            muted: AtomicBool::new(false),
            deaf: AtomicBool::new(false),
            local_speaking: AtomicBool::new(false),
            rx_ms: std::array::from_fn(|_| AtomicU32::new(0)),
            epoch: Instant::now(),
            gain: std::array::from_fn(|_| AtomicU32::new(1.0f32.to_bits())),
            peers: Mutex::new(HashMap::new()),
        }
    }

    /// Entrega um pacote Opus recebido da sala.
    pub fn push_packet(&self, slot: u16, seq: u32, payload: &[u8]) {
        if slot >= 32 || self.deaf.load(Ordering::Relaxed) {
            return;
        }
        let mut peers = self.peers.lock().unwrap();
        if !peers.contains_key(&slot) {
            let Ok(dec) = opus::Decoder::new(RATE, opus::Channels::Mono) else { return };
            peers.insert(
                slot,
                PeerBuf {
                    dec,
                    q: VecDeque::new(),
                    last_seq: None,
                    last_rx: Instant::now(),
                    playing: false,
                },
            );
        }
        let p = peers.get_mut(&slot).unwrap();
        let mut pcm = [0f32; FRAME];
        if let Some(last) = p.last_seq {
            let d = seq.wrapping_sub(last);
            if d == 0 || d > u32::MAX / 2 {
                return; // duplicado ou atrasado demais
            }
            if d == 2 {
                // um pacote perdido: esconde com PLC
                if let Ok(n) = p.dec.decode_float(&[], &mut pcm, false) {
                    p.q.extend(&pcm[..n]);
                }
            }
        }
        p.last_seq = Some(seq);
        p.last_rx = Instant::now();
        self.rx_ms[slot as usize].store(self.now_ms(), Ordering::Relaxed);
        if let Ok(n) = p.dec.decode_float(payload, &mut pcm, false) {
            p.q.extend(&pcm[..n]);
        }
        if p.q.len() > JITTER_MAX {
            let drop = p.q.len() - JITTER_START;
            p.q.drain(..drop); // atraso acumulado: corta o excesso
        }
    }

    fn now_ms(&self) -> u32 {
        (self.epoch.elapsed().as_millis() as u32).wrapping_add(1).max(1)
    }

    pub fn set_gain(&self, slot: u16, gain: f32) {
        if let Some(g) = self.gain.get(slot as usize) {
            g.store(gain.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
        }
    }

    pub fn remove_peer(&self, slot: u16) {
        self.set_gain(slot, 1.0);
        self.peers.lock().unwrap().remove(&slot);
        if let Some(a) = self.rx_ms.get(slot as usize) {
            a.store(0, Ordering::Relaxed);
        }
    }

    /// Máscara de quem está falando (bit = slot): recebeu áudio nos últimos 300 ms.
    /// Só lê atômicos: sem lock e sem alocação, barata para chamar a cada 100 ms.
    pub fn speaking_mask(&self, own_slot: u16) -> u32 {
        let now = self.now_ms();
        let mut m = 0u32;
        for (i, a) in self.rx_ms.iter().enumerate() {
            let t = a.load(Ordering::Relaxed);
            if t != 0 && now.wrapping_sub(t) < 300 {
                m |= 1 << i;
            }
        }
        if self.local_speaking.load(Ordering::Relaxed) && own_slot < 32 {
            m |= 1 << own_slot;
        }
        m
    }

    /// 20 ms de áudio misturado a 48 kHz.
    fn mix_chunk(&self, out: &mut Vec<f32>) {
        let start = out.len();
        out.resize(start + FRAME, 0.0);
        if self.deaf.load(Ordering::Relaxed) {
            return;
        }
        let mut peers = self.peers.lock().unwrap();
        peers.retain(|_, p| p.last_rx.elapsed() < Duration::from_secs(20) || !p.q.is_empty());
        for (slot, p) in peers.iter_mut() {
            let gain = self.gain.get(*slot as usize).map_or(1.0, |g| f32::from_bits(g.load(Ordering::Relaxed)));
            if !p.playing && p.q.len() >= JITTER_START {
                p.playing = true;
            }
            if !p.playing {
                continue;
            }
            if p.q.len() < FRAME {
                p.playing = false;
                p.q.clear();
                continue;
            }
            for (i, s) in p.q.drain(..FRAME).enumerate() {
                out[start + i] += s * gain;
            }
        }
        for s in &mut out[start..] {
            *s = s.clamp(-1.0, 1.0);
        }
    }
}

// ───────────────────────── dispositivos ─────────────────────────

pub fn list_devices() -> (Vec<String>, Vec<String>) {
    let host = cpal::default_host();
    let names = |it: Result<Box<dyn Iterator<Item = cpal::Device>>, _>| -> Vec<String> {
        it.map(|d| d.filter_map(|d| d.name().ok()).collect()).unwrap_or_default()
    };
    let ins = host.input_devices().map(|d| Box::new(d) as Box<dyn Iterator<Item = cpal::Device>>);
    let outs = host.output_devices().map(|d| Box::new(d) as Box<dyn Iterator<Item = cpal::Device>>);
    (names(ins), names(outs))
}

fn pick(host: &cpal::Host, name: &str, input: bool) -> Option<cpal::Device> {
    if !name.is_empty() {
        let found = if input {
            host.input_devices().ok()?.find(|d| d.name().map(|n| n == name).unwrap_or(false))
        } else {
            host.output_devices().ok()?.find(|d| d.name().map(|n| n == name).unwrap_or(false))
        };
        if found.is_some() {
            return found;
        }
    }
    if input { host.default_input_device() } else { host.default_output_device() }
}

// ───────────────────────── captura ─────────────────────────

struct CapRs {
    step: f64,
    pos: f64,
    buf: Vec<f32>,
    out: Vec<f32>,
    tx: mpsc::SyncSender<Vec<f32>>,
}

impl CapRs {
    fn push(&mut self, s: f32) {
        self.buf.push(s);
        while self.pos + 1.0 < self.buf.len() as f64 {
            let i = self.pos as usize;
            let f = (self.pos - i as f64) as f32;
            self.out.push(self.buf[i] * (1.0 - f) + self.buf[i + 1] * f);
            self.pos += self.step;
            if self.out.len() == FRAME {
                let _ = self.tx.try_send(std::mem::take(&mut self.out));
                self.out.reserve(FRAME);
            }
        }
        let whole = self.pos as usize;
        if whole > 0 {
            self.buf.drain(..whole);
            self.pos -= whole as f64;
        }
    }
}

fn build_input<T>(
    dev: &cpal::Device,
    cfg: &cpal::StreamConfig,
    tx: mpsc::SyncSender<Vec<f32>>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let ch = cfg.channels as usize;
    let mut rs = CapRs {
        step: cfg.sample_rate.0 as f64 / RATE as f64,
        pos: 0.0,
        buf: Vec::new(),
        out: Vec::with_capacity(FRAME),
        tx,
    };
    dev.build_input_stream(
        cfg,
        move |data: &[T], _| {
            for frame in data.chunks(ch) {
                let mut s = 0.0;
                for x in frame {
                    s += f32::from_sample(*x);
                }
                rs.push(s / ch as f32);
            }
        },
        |e| eprintln!("[áudio] entrada: {e}"),
        None,
    )
    .map_err(|e| e.to_string())
}

// ───────────────────────── reprodução ─────────────────────────

struct Mixer {
    shared: Arc<Shared>,
    mixed: Vec<f32>,
    pos: f64,
    step: f64,
}

fn build_output<T>(
    dev: &cpal::Device,
    cfg: &cpal::StreamConfig,
    shared: Arc<Shared>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let ch = cfg.channels as usize;
    let mut m = Mixer {
        shared,
        mixed: Vec::new(),
        pos: 0.0,
        step: RATE as f64 / cfg.sample_rate.0 as f64,
    };
    dev.build_output_stream(
        cfg,
        move |data: &mut [T], _| {
            for frame in data.chunks_mut(ch) {
                while m.pos as usize + 2 > m.mixed.len() {
                    let sh = m.shared.clone();
                    sh.mix_chunk(&mut m.mixed);
                }
                let i = m.pos as usize;
                let f = (m.pos - i as f64) as f32;
                let v = m.mixed[i] * (1.0 - f) + m.mixed[i + 1] * f;
                m.pos += m.step;
                let t = T::from_sample(v);
                for o in frame.iter_mut() {
                    *o = t;
                }
            }
            let whole = m.pos as usize;
            if whole > 0 {
                m.mixed.drain(..whole);
                m.pos -= whole as f64;
            }
        },
        |e| eprintln!("[áudio] saída: {e}"),
        None,
    )
    .map_err(|e| e.to_string())
}

// ───────────────────────── motor ─────────────────────────

pub struct AudioEngine {
    pub shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    #[cfg(test)]
    pub test_tx: (Arc<UdpSocket>, SocketAddr, u32),
    /// problemas não fatais (ex.: sem microfone) para mostrar ao usuário
    pub notes: Vec<String>,
}

fn send_pkt(udp: &UdpSocket, server: SocketAddr, token: u32, seq: u32, payload: &[u8]) {
    let mut p = Vec::with_capacity(8 + payload.len());
    p.extend_from_slice(&token.to_le_bytes());
    p.extend_from_slice(&seq.to_le_bytes());
    p.extend_from_slice(payload);
    let _ = udp.send_to(&p, server);
}

impl AudioEngine {
    pub fn start(udp: Arc<UdpSocket>, server: SocketAddr, token: u32, cfg: AudioCfg) -> AudioEngine {
        let shared = Arc::new(Shared::new());
        let stop = Arc::new(AtomicBool::new(false));

        // recebimento
        {
            let (udp, shared, stop) = (udp.clone(), shared.clone(), stop.clone());
            let _ = udp.set_read_timeout(Some(Duration::from_millis(200)));
            thread::Builder::new().name("audio-rx".into()).spawn(move || {
                let mut buf = [0u8; 1500];
                while !stop.load(Ordering::Relaxed) {
                    if let Ok((n, _)) = udp.recv_from(&mut buf) {
                        if n > 6 {
                            let slot = u16::from_le_bytes([buf[0], buf[1]]);
                            let seq = u32::from_le_bytes([buf[2], buf[3], buf[4], buf[5]]);
                            shared.push_packet(slot, seq, &buf[6..n]);
                        }
                    }
                }
            }).ok();
        }

        let (note_tx, note_rx) = mpsc::channel::<String>();
        let (frame_tx, frame_rx) = mpsc::sync_channel::<Vec<f32>>(16);

        // encoder
        {
            let (udp, shared, stop) = (udp.clone(), shared.clone(), stop.clone());
            thread::Builder::new().name("audio-enc".into()).spawn(move || {
                let Ok(mut enc) = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip) else { return };
                let _ = enc.set_bitrate(opus::Bitrate::Bits(24_000));
                let _ = enc.set_inband_fec(true);
                let _ = enc.set_packet_loss_perc(5);
                let (mut seq, mut hang) = (0u32, 0u32);
                let mut out = [0u8; 400];
                let mut denoise = Denoise::new();
                while !stop.load(Ordering::Relaxed) {
                    let mut frame = match frame_rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(f) => f,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break, // sem microfone
                    };
                    let silenced = shared.muted.load(Ordering::Relaxed) || shared.deaf.load(Ordering::Relaxed);
                    if !silenced && DENOISE.load(Ordering::Relaxed) {
                        denoise.run(&mut frame); // antes do medidor: a ativação por voz também se beneficia
                    }
                    let level = level_of(&frame);
                    LEVEL.store(level.to_bits(), Ordering::Relaxed);
                    if shared.muted.load(Ordering::Relaxed) || shared.deaf.load(Ordering::Relaxed) {
                        shared.local_speaking.store(false, Ordering::Relaxed);
                        hang = 0;
                        continue;
                    }
                    let ptt = PTT_MODE.load(Ordering::Relaxed);
                    let (open, tail) = if ptt {
                        (PTT_DOWN.load(Ordering::Relaxed), PTT_TAIL_FRAMES)
                    } else {
                        (level > f32::from_bits(THRESHOLD.load(Ordering::Relaxed)), VAD_HANG_FRAMES)
                    };
                    if open {
                        hang = tail;
                    } else if hang > 0 {
                        hang -= 1;
                    }
                    let active = hang > 0;
                    shared.local_speaking.store(active, Ordering::Relaxed);
                    if !active {
                        continue;
                    }
                    if let Ok(n) = enc.encode_float(&frame, &mut out) {
                        seq = seq.wrapping_add(1);
                        send_pkt(&udp, server, token, seq, &out[..n]);
                    }
                }
            }).ok();
        }

        // controle: dona dos streams do cpal + keepalive UDP
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        {
            let stop = stop.clone();
            let shared = shared.clone();
            let udp = udp.clone();
            thread::Builder::new().name("audio-ctl".into()).spawn(move || {
                let mut streams: Vec<cpal::Stream> = vec![];
                if cfg.enabled {
                    let host = cpal::default_host();
                    // entrada
                    match open_input(&cfg.mic, frame_tx.clone()) {
                        Ok(st) => streams.push(st),
                        Err(e) => { let _ = note_tx.send(e); }
                    }
                    // saída
                    match pick(&host, &cfg.speaker, false) {
                        None => { let _ = note_tx.send("Nenhuma saída de áudio encontrada.".into()); }
                        Some(dev) => match dev.default_output_config() {
                            Err(e) => { let _ = note_tx.send(format!("Saída: {e}")); }
                            Ok(c) => {
                                let fmt = c.sample_format();
                                let sc: cpal::StreamConfig = c.into();
                                let sh = shared.clone();
                                let r = match fmt {
                                    SampleFormat::F32 => build_output::<f32>(&dev, &sc, sh),
                                    SampleFormat::I16 => build_output::<i16>(&dev, &sc, sh),
                                    SampleFormat::U16 => build_output::<u16>(&dev, &sc, sh),
                                    SampleFormat::I32 => build_output::<i32>(&dev, &sc, sh),
                                    f => Err(format!("formato de áudio não suportado: {f:?}")),
                                };
                                match r {
                                    Ok(s) => match s.play() {
                                        Ok(_) => streams.push(s),
                                        Err(e) => { let _ = note_tx.send(format!("Saída: {e}")); }
                                    },
                                    Err(e) => { let _ = note_tx.send(format!("Saída: {e}")); }
                                }
                            }
                        },
                    }
                }
                drop(note_tx);
                drop(frame_tx);
                let _ = ready_tx.send(());
                // registra o endereço UDP na sala e mantém o NAT/VPN aberto
                let mut last = Instant::now() - Duration::from_secs(5);
                while !stop.load(Ordering::Relaxed) {
                    if last.elapsed() >= Duration::from_millis(1000) {
                        send_pkt(&udp, server, token, 0, &[]);
                        last = Instant::now();
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                drop(streams);
            }).ok();
        }
        let _ = ready_rx.recv_timeout(Duration::from_secs(5));
        let notes: Vec<String> = note_rx.try_iter().collect();

        AudioEngine {
            shared,
            stop,
            #[cfg(test)]
            test_tx: (udp, server, token),
            notes,
        }
    }

    /// Só para testes: envia um pacote Opus pronto como se viesse do encoder.
    #[cfg(test)]
    pub fn send_opus_for_test(&self, seq: u32, payload: &[u8]) {
        send_pkt(&self.test_tx.0, self.test_tx.1, self.test_tx.2, seq, payload);
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_roundtrip_through_mixer() {
        let sh = Shared::new();
        let mut enc = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip).unwrap();
        let mut out = [0u8; 400];
        for seq in 1..=6u32 {
            let frame: Vec<f32> = (0..FRAME).map(|i| ((i as f32 + seq as f32 * 960.0) * 0.05).sin() * 0.3).collect();
            let n = enc.encode_float(&frame, &mut out).unwrap();
            sh.push_packet(7, seq, &out[..n]);
        }
        assert_eq!(sh.speaking_mask(1), 1 << 7);
        let mut mixed = vec![];
        sh.mix_chunk(&mut mixed);
        assert!(mixed.iter().any(|s| s.abs() > 0.05), "mixagem ficou muda");
        sh.remove_peer(7);
        assert_eq!(sh.speaking_mask(1), 0);
    }

    #[test]
    fn denoise_removes_white_noise() {
        let mut d = Denoise::new();
        let mut r = 0x2545F491u64;
        let (mut before, mut after) = (0.0f32, 0.0f32);
        for n in 0..250 {
            let mut f: Vec<f32> = (0..FRAME)
                .map(|_| {
                    r ^= r << 13;
                    r ^= r >> 7;
                    r ^= r << 17;
                    ((r >> 40) as f32 / 8388608.0 - 1.0) * 0.05
                })
                .collect();
            let e: f32 = f.iter().map(|s| s * s).sum();
            d.run(&mut f);
            if n > 150 {
                before += e;
                after += f.iter().map(|s| s * s).sum::<f32>();
            }
        }
        assert!(after < before * 0.1, "ruído só caiu de {before} para {after}");
    }

    #[test]
    fn local_volume_scales_mix() {
        let peak = |gain: f32| {
            let sh = Shared::new();
            sh.set_gain(3, gain);
            let mut enc = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip).unwrap();
            let mut out = [0u8; 400];
            for seq in 1..=6u32 {
                let f: Vec<f32> = (0..FRAME).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
                let n = enc.encode_float(&f, &mut out).unwrap();
                sh.push_packet(3, seq, &out[..n]);
            }
            let mut m = vec![];
            sh.mix_chunk(&mut m);
            m.iter().fold(0.0f32, |a, s| a.max(s.abs()))
        };
        let normal = peak(1.0);
        assert_eq!(peak(0.0), 0.0);
        assert!((peak(2.0) / normal - 2.0).abs() < 0.05);
    }

    #[test]
    fn level_scale() {
        assert_eq!(level_of(&[0.0; 960]), 0.0);
        assert_eq!(level_of(&[1.0; 960]), 1.0);
        let m = level_of(&[0.01; 960]); // -40 dBFS
        assert!((m - 0.4).abs() < 0.01, "{m}");
    }
}
