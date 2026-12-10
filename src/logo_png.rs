use std::fs::File;
use std::io::{BufReader, Error, ErrorKind};
use std::path::Path;

const SIZE: usize = 256;
const MAX_DIMENSION: u32 = 2048;
const MAX_PIXEL_BYTES: usize = MAX_DIMENSION as usize * MAX_DIMENSION as usize * 4;
const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;

pub fn encode_png(path: &Path) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let file = File::open(path)?;
    if file.metadata()?.len() > MAX_FILE_BYTES {
        return Err(Error::new(ErrorKind::InvalidData, "PNG exceeds 20 MiB").into());
    }
    let mut decoder = png::Decoder::new(BufReader::new(file));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info()?;
    let info = reader.info();
    if info.width == 0 || info.height == 0 || info.width > MAX_DIMENSION || info.height > MAX_DIMENSION {
        return Err(Error::new(ErrorKind::InvalidData, "PNG dimensions must be 1..=2048").into());
    }
    let size = reader.output_buffer_size()
        .filter(|&size| (1..=MAX_PIXEL_BYTES).contains(&size))
        .ok_or_else(|| Error::new(ErrorKind::InvalidData, "PNG pixel buffer exceeds 16 MiB or is empty"))?;
    let mut pixels = vec![0; size];
    let frame = reader.next_frame(&mut pixels)?;
    let channels = frame.color_type.samples();
    if frame.bit_depth != png::BitDepth::Eight || frame.color_type == png::ColorType::Indexed {
        return Err(Error::new(ErrorKind::InvalidData, "unsupported PNG pixel format").into());
    }

    let (width, height) = (frame.width as usize, frame.height as usize);
    if width == 0 || height == 0 || width > MAX_DIMENSION as usize || height > MAX_DIMENSION as usize
        || frame.line_size < width * channels
        || frame.line_size.checked_mul(height).is_none_or(|len| len > pixels.len())
    {
        return Err(Error::new(ErrorKind::InvalidData, "invalid PNG frame layout").into());
    }
    let sample = |x: usize, y: usize| {
        let px = (x * 2 + 1) * width / (SIZE * 2);
        let py = (y * 2 + 1) * height / (SIZE * 2);
        let at = py * frame.line_size + px * channels;
        match &pixels[at..at + channels] {
            &[luma] => Ok([luma, luma, luma, 255]),
            &[luma, alpha] => Ok([luma, luma, luma, alpha]),
            &[r, g, b] => Ok([r, g, b, 255]),
            &[r, g, b, alpha] => Ok([r, g, b, alpha]),
            _ => Err(Error::new(ErrorKind::InvalidData, "unsupported PNG channel count")),
        }
    };
    let mut blocks = Vec::with_capacity(SIZE * SIZE);
    for y in (0..SIZE).step_by(4) {
        for x in (0..SIZE).step_by(4) {
            let mut block = [[0; 4]; 16];
            for (i, pixel) in block.iter_mut().enumerate() {
                *pixel = sample(x + i % 4, y + i / 4)?;
            }
            blocks.extend(encode_block(&block));
        }
    }
    Ok(blocks)
}

fn distance(a: [u8; 4], b: [u8; 4]) -> u32 {
    a.into_iter().zip(b).map(|(x, y)| (i32::from(x) - i32::from(y)).pow(2) as u32).sum()
}

/// BC7 mode 6: one RGBA endpoint pair, two endpoint p-bits, and four-bit selectors.
fn encode_block(pixels: &[[u8; 4]; 16]) -> [u8; 16] {
    const WEIGHTS: [u32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];
    let mut endpoints = [pixels[0]; 2];
    let mut span = 0;
    for (i, &first) in pixels.iter().enumerate() {
        for &second in &pixels[i + 1..] {
            let score = distance(first, second);
            if score > span {
                endpoints = [first, second];
                span = score;
            }
        }
    }
    // Use the alpha parity so fully opaque and transparent endpoints remain exact.
    for endpoint in &mut endpoints {
        let p = endpoint[3] & 1;
        *endpoint = endpoint.map(|channel| (channel & !1) | p);
    }
    let palette = WEIGHTS.map(|w| {
        std::array::from_fn(|c| ((u32::from(endpoints[0][c]) * (64 - w) + u32::from(endpoints[1][c]) * w + 32) >> 6) as u8)
    });
    let mut indices = pixels.map(|pixel| {
        (0..16).min_by_key(|&i| distance(pixel, palette[i])).unwrap_or(0)
    });
    // The first texel omits its high selector bit.
    if indices[0] >= 8 {
        endpoints.swap(0, 1);
        indices = indices.map(|index| 15 - index);
    }
    let mut bits = 1u128 << 6;
    let mut shift = 7;
    for channel in 0..4 {
        for endpoint in endpoints {
            bits |= u128::from(endpoint[channel] >> 1) << shift;
            shift += 7;
        }
    }
    for endpoint in endpoints {
        bits |= u128::from(endpoint[3] & 1) << shift;
        shift += 1;
    }
    for (i, index) in indices.into_iter().enumerate() {
        bits |= (index as u128) << shift;
        shift += if i == 0 { 3 } else { 4 };
    }
    bits.to_le_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_decode_resizes_and_rejects_invalid_input() {
        let path = std::env::temp_dir().join(format!("own_radio_png_test_{}.png", std::process::id()));
        {
            let mut canvas = png::Encoder::new(File::create(&path).unwrap(), 1, 1);
            canvas.set_color(png::ColorType::Rgba);
            canvas.set_depth(png::BitDepth::Eight);
            canvas.write_header().unwrap().write_image_data(&[40, 80, 120, 255]).unwrap();
        }
        let decoded = encode_png(&path);
        std::fs::write(&path, b"not a PNG").unwrap();
        let invalid = encode_png(&path);
        std::fs::remove_file(&path).unwrap();

        let blocks = decoded.unwrap();
        assert_eq!(blocks.len(), 65536);
        let expected = encode_block(&[[40, 80, 120, 255]; 16]);
        assert!(blocks.chunks_exact(16).all(|block| block == expected));
        assert!(invalid.is_err());
    }

    #[test]
    fn encodes_mode_six_with_exact_alpha_and_valid_anchor() {
        let mut pixels = [[0, 0, 0, 255]; 16];
        pixels[15] = [255, 255, 255, 0];
        let packed = u128::from_le_bytes(encode_block(&pixels));
        assert_eq!(packed & 127, 64);
        assert_eq!((packed >> 49) & 127, 127);
        assert_eq!((packed >> 56) & 127, 0);
        assert_eq!((packed >> 63) & 3, 1);
        assert_eq!((packed >> 65) & 7, 0);
        assert_eq!(packed >> 124, 15);
    }
}
