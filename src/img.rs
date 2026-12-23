//! Foto de perfil e banner: carregar, recortar (editor de corte), recomprimir e decodificar para a UI.

use image::{codecs::jpeg::JpegEncoder, imageops::FilterType, DynamicImage};
use slint::{Rgb8Pixel, SharedPixelBuffer};
use std::path::Path;

/// Tamanhos máximos enviados pela rede (JPEG). Na tela cada imagem é redimensionada
/// para o tamanho exato em pixels, então a resolução alta não pesa na RAM.
pub const AVATAR: (u32, u32) = (256, 256);
pub const BANNER: (u32, u32) = (1920, 160);

/// Lado máximo da imagem mantida em memória enquanto o editor de corte está aberto.
const SOURCE_MAX: u32 = 2400;
/// Lado máximo da prévia mostrada no editor.
const PREVIEW_MAX: u32 = 1400;

pub struct CropSource {
    /// imagem (RGB, até 2400 px) de onde o corte final é tirado
    pub full: DynamicImage,
    /// versão reduzida que a interface mostra
    pub preview: SharedPixelBuffer<Rgb8Pixel>,
}

fn encode(img: &DynamicImage, q: u8) -> Result<Vec<u8>, String> {
    let rgb = img.to_rgb8();
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, q)
        .encode_image(&rgb)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

fn buffer(img: &DynamicImage) -> SharedPixelBuffer<Rgb8Pixel> {
    let rgb = img.to_rgb8();
    SharedPixelBuffer::clone_from_slice(rgb.as_raw(), rgb.width(), rgb.height())
}

/// Abre png/jpg/webp, reduz se for enorme e prepara a prévia do editor de corte.
pub fn load_for_crop(path: &Path) -> Result<CropSource, String> {
    let img = image::open(path).map_err(|e| format!("Não consegui abrir a imagem: {e}"))?;
    let img = if img.width().max(img.height()) > SOURCE_MAX {
        img.resize(SOURCE_MAX, SOURCE_MAX, FilterType::Triangle)
    } else {
        img
    };
    let full = DynamicImage::ImageRgb8(img.to_rgb8());
    drop(img);
    let preview = if full.width().max(full.height()) > PREVIEW_MAX {
        buffer(&full.resize(PREVIEW_MAX, PREVIEW_MAX, FilterType::Triangle))
    } else {
        buffer(&full)
    };
    Ok(CropSource { full, preview })
}

/// `rect` = (x, y, largura, altura) em frações 0..1 da imagem. Devolve JPEG já no tamanho final.
pub fn crop_encode(src: &DynamicImage, rect: (f32, f32, f32, f32), size: (u32, u32)) -> Result<Vec<u8>, String> {
    let (iw, ih) = (src.width() as f32, src.height() as f32);
    let x = (rect.0 * iw).round().clamp(0.0, iw - 1.0) as u32;
    let y = (rect.1 * ih).round().clamp(0.0, ih - 1.0) as u32;
    let w = ((rect.2 * iw).round() as u32).clamp(1, src.width() - x);
    let h = ((rect.3 * ih).round() as u32).clamp(1, src.height() - y);
    let cut = src.crop_imm(x, y, w, h);
    // nunca amplia: se o corte for menor que o alvo, mantém a resolução original
    let scale = (w as f32 / size.0 as f32).min(1.0);
    let (tw, th) = (((size.0 as f32 * scale).round() as u32).max(1), ((size.1 as f32 * scale).round() as u32).max(1));
    let out = cut.resize_exact(tw, th, FilterType::Lanczos3);
    let mut q = 93;
    loop {
        let bytes = encode(&out, q)?;
        if bytes.len() <= crate::proto::MAX_IMAGE - 1024 || q <= 51 {
            return Ok(bytes);
        }
        q -= 6;
    }
}

/// JPEG -> pixels RGB exatamente no tamanho `(w, h)` da tela (recorte central + Lanczos).
/// O renderizador por software não suaviza bem ao escalar, então entregamos 1:1.
pub fn decode_fit(bytes: &[u8], w: u32, h: u32) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    if bytes.is_empty() {
        return None;
    }
    // o limite evita que um JPEG minúsculo em bytes e gigante em pixels estoure a RAM
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let rgb = img.resize_to_fill(w.max(1), h.max(1), FilterType::Lanczos3).to_rgb8();
    Some(SharedPixelBuffer::clone_from_slice(rgb.as_raw(), rgb.width(), rgb.height()))
}

/// Cor estável derivada do nome (usada quando não há banner/foto).
pub fn tint(name: &str) -> (u8, u8, u8) {
    let mut h: u32 = 2166136261;
    for b in name.bytes() {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    let hue = (h % 360) as f32;
    hsv(hue, 0.55, 0.62)
}

fn hsv(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (
        ((r + m) * 255.0) as u8,
        ((g + m) * 255.0) as u8,
        ((b + m) * 255.0) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_has_final_size_and_decodes() {
        let src = DynamicImage::ImageRgb8(image::RgbImage::from_fn(400, 300, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])
        }));
        let a = crop_encode(&src, (0.25, 0.0, 0.75, 1.0), AVATAR).unwrap();
        let b = crop_encode(&src, (0.0, 0.4, 1.0, 0.0833), BANNER).unwrap();
        let da = decode_fit(&a, 40, 40).unwrap();
        let db = decode_fit(&b, 878, 60).unwrap();
        assert_eq!((da.width(), da.height()), (40, 40));
        assert_eq!((db.width(), db.height()), (878, 60));
        // origem pequena (400x300): não amplia
        let full = image::load_from_memory(&a).unwrap();
        assert_eq!((full.width(), full.height()), AVATAR);
        assert_eq!(image::load_from_memory(&b).unwrap().width(), 400);
        // retângulo fora dos limites não derruba
        assert!(crop_encode(&src, (0.9, 0.9, 0.9, 0.9), AVATAR).is_ok());
    }
}
