//! Sons de aviso. São arquivos WAV na pasta `sons` (ao lado do programa), lidos a cada vez
//! que tocam: dá para trocar com o app aberto.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use std::{path::PathBuf, sync::OnceLock, thread, time::Duration};

#[derive(Clone, Copy)]
pub enum Sound {
    Mute,
    Unmute,
    Deafen,
    Join,
    Leave,
}

const FILES: [(&str, &[u8]); 5] = [
    ("mutar.wav", include_bytes!("../sons/mutar.wav")),
    ("desmutar.wav", include_bytes!("../sons/desmutar.wav")),
    ("ensurdecer.wav", include_bytes!("../sons/ensurdecer.wav")),
    ("entrar.wav", include_bytes!("../sons/entrar.wav")),
    ("sair.wav", include_bytes!("../sons/sair.wav")),
];

static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Usa a pasta `sons` ao lado do programa; se não der para criar lá, a da configuração.
/// Só cria os sons padrão quando a pasta ainda não existe: apagar um arquivo o silencia.
pub fn init() {
    DIR.get_or_init(|| {
        let beside = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("sons")));
        let config = dirs::config_dir().map(|d| d.join("waiting-room").join("sons"));
        let all = [beside, config];
        if let Some(d) = all.iter().flatten().find(|d| d.is_dir()) {
            return Some(d.clone());
        }
        all.into_iter().flatten().find(|d| {
            std::fs::create_dir_all(d).is_ok()
                && FILES.iter().all(|(n, b)| std::fs::write(d.join(n), b).is_ok())
        })
    });
}

/// Toca sem travar a interface. `speaker` vazio = saída padrão.
pub fn play(sound: Sound, speaker: &str) {
    let Some(Some(dir)) = DIR.get() else { return };
    let path = dir.join(FILES[sound as usize].0);
    let speaker = speaker.to_string();
    thread::spawn(move || {
        let Some((samples, rate)) = load(&path) else { return };
        let host = cpal::default_host();
        let chosen = host
            .output_devices()
            .ok()
            .and_then(|mut d| d.find(|d| d.name().is_ok_and(|n| n == speaker)));
        let Some(dev) = chosen.or_else(|| host.default_output_device()) else { return };
        let Ok(cfg) = dev.default_output_config() else { return };
        let fmt = cfg.sample_format();
        let cfg: cpal::StreamConfig = cfg.into();
        let time = Duration::from_secs_f64(samples.len() as f64 / rate as f64 + 0.15);
        let stream = match fmt {
            SampleFormat::F32 => output::<f32>(&dev, &cfg, samples, rate),
            SampleFormat::I16 => output::<i16>(&dev, &cfg, samples, rate),
            SampleFormat::U16 => output::<u16>(&dev, &cfg, samples, rate),
            SampleFormat::I32 => output::<i32>(&dev, &cfg, samples, rate),
            _ => None,
        };
        if let Some(s) = stream {
            if s.play().is_ok() {
                thread::sleep(time);
            }
        }
    });
}

/// WAV -> mono f32 (no máximo 5 s).
fn load(path: &std::path::Path) -> Option<(Vec<f32>, u32)> {
    let mut r = hound::WavReader::open(path).ok()?;
    let spec = r.spec();
    let ch = spec.channels.max(1) as usize;
    let max = spec.sample_rate as usize * 5 * ch;
    let all: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().take(max).filter_map(Result::ok).collect(),
        hound::SampleFormat::Int => {
            let scale = (1u64 << (spec.bits_per_sample.clamp(1, 32) - 1)) as f32;
            r.samples::<i32>().take(max).filter_map(Result::ok).map(|s| s as f32 / scale).collect()
        }
    };
    let mono = all.chunks(ch).map(|c| c.iter().sum::<f32>() / c.len() as f32).collect();
    Some((mono, spec.sample_rate.max(1)))
}

fn output<T>(dev: &cpal::Device, cfg: &cpal::StreamConfig, samples: Vec<f32>, rate: u32) -> Option<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let ch = cfg.channels as usize;
    let step = rate as f64 / cfg.sample_rate.0 as f64;
    let mut pos = 0.0f64;
    dev.build_output_stream(
        cfg,
        move |data: &mut [T], _| {
            for frame in data.chunks_mut(ch) {
                let v = T::from_sample(samples.get(pos as usize).copied().unwrap_or(0.0));
                frame.iter_mut().for_each(|o| *o = v);
                pos += step;
            }
        },
        |e| eprintln!("[sons] {e}"),
        None,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_sounds_load() {
        let dir = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/sons"));
        for (name, _) in FILES {
            let (s, rate) = load(&dir.join(name)).expect(name);
            assert!(!s.is_empty() && rate == 48_000, "{name}");
        }
    }
}
