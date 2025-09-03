use anyhow::{Context, Result, anyhow, bail};
use crc32fast::Hasher;
use flate2::read::ZlibDecoder;
use std::io::Read;

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorType {
    Grey = 0,
    RGB = 2,
    Palette = 3,
    GreyAlpha = 4,
    RGBA = 6,
}

#[derive(Debug, Clone)]
pub struct PngImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Default)]
struct Ihdr {
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
    compression_method: u8,
    filter_method: u8,
    interlace_method: u8,
}

fn be_u32(x: &[u8]) -> u32 {
    u32::from_be_bytes([x[0], x[1], x[2], x[3]])
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut h = Hasher::new();
    h.update(bytes);
    h.finalize()
}

fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a = a as i32;
    let b = b as i32;
    let c = c as i32;
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

pub fn parse_png(bytes: &[u8]) -> Result<PngImage> {
    if bytes.len() < 8 || bytes[0..8] != PNG_SIG {
        bail!("invalid PNG signature");
    }

    let mut offset = 8usize;
    let mut ihdr: Option<Ihdr> = None;
    let mut idat_concat: Vec<u8> = Vec::new();
    let mut saw_iend = false;

    while offset + 12 <= bytes.len() {
        let length = be_u32(&bytes[offset..offset + 4]) as usize;
        offset += 4;
        let ctype = &bytes[offset..offset + 4];
        offset += 4;
        if offset + length + 4 > bytes.len() {
            bail!("chunk length out of range");
        }
        let data = &bytes[offset..offset + length];
        offset += length;
        let crc_read = be_u32(&bytes[offset..offset + 4]);
        offset += 4;

        let mut for_crc = Vec::with_capacity(4 + length);
        for_crc.extend_from_slice(ctype);
        for_crc.extend_from_slice(data);
        let crc_calc = crc32(&for_crc);
        if crc_calc != crc_read {
            bail!(
                "CRC mismatch for chunk {:?}",
                std::str::from_utf8(ctype).unwrap_or("????")
            );
        }

        match ctype {
            b"IHDR" => {
                if length != 13 {
                    bail!("IHDR length must be 13");
                }
                let mut ih = Ihdr::default();
                ih.width = be_u32(&data[0..4]);
                ih.height = be_u32(&data[4..8]);
                ih.bit_depth = data[8];
                ih.color_type = data[9];
                ih.compression_method = data[10];
                ih.filter_method = data[11];
                ih.interlace_method = data[12];

                if ih.compression_method != 0 {
                    bail!("unsupported compression method");
                }
                if ih.filter_method != 0 {
                    bail!("unsupported filter method");
                }
                if ih.interlace_method != 0 {
                    bail!("Adam7 interlace not supported in this minimal parser");
                }

                ihdr = Some(ih);
            }
            b"IDAT" => {
                idat_concat.extend_from_slice(data);
            }
            b"IEND" => {
                saw_iend = true;
                break;
            }
            _ => {}
        }
    }

    let ih = ihdr.ok_or_else(|| anyhow!("IHDR not found"))?;
    if idat_concat.is_empty() {
        bail!("no IDAT data");
    }
    if !saw_iend {
        bail!("IEND not found");
    }

    if ih.bit_depth != 8 {
        bail!("only 8-bit depth supported in this minimal parser");
    }
    let channels = match ih.color_type {
        x if x == ColorType::RGBA as u8 => 4,
        x if x == ColorType::RGB as u8 => 3,
        _ => bail!("only ColorType 2 (RGB) and 6 (RGBA) supported in this minimal parser"),
    };

    let mut z = ZlibDecoder::new(&idat_concat[..]);
    let mut inflated = Vec::new();
    z.read_to_end(&mut inflated)
        .context("zlib inflate failed")?;

    let width = ih.width as usize;
    let height = ih.height as usize;
    let bpp = channels;
    let stride = width * bpp;

    let expected = height * (1 + stride);
    if inflated.len() != expected {
        bail!(
            "inflated data size mismatch: expected {}, got {}",
            expected,
            inflated.len()
        );
    }

    let mut recon = vec![0u8; height * stride];

    for y in 0..height {
        let row_start = y * (1 + stride);
        let filter = inflated[row_start];
        let src = &inflated[row_start + 1..row_start + 1 + stride];
        let dst_start = y * stride;
        let dst_end = dst_start + stride;

        match filter {
            0 => {
                recon[dst_start..dst_end].copy_from_slice(src);
            }
            1 => {
                for x in 0..stride {
                    let left = if x >= bpp {
                        recon[dst_start + x - bpp]
                    } else {
                        0
                    };
                    recon[dst_start + x] = src[x].wrapping_add(left);
                }
            }
            2 => {
                for x in 0..stride {
                    let up = if y > 0 {
                        recon[(y - 1) * stride + x]
                    } else {
                        0
                    };
                    recon[dst_start + x] = src[x].wrapping_add(up);
                }
            }
            3 => {
                for x in 0..stride {
                    let left = if x >= bpp {
                        recon[dst_start + x - bpp]
                    } else {
                        0
                    };
                    let up = if y > 0 {
                        recon[(y - 1) * stride + x]
                    } else {
                        0
                    };
                    let avg = ((left as u16 + up as u16) / 2) as u8;
                    recon[dst_start + x] = src[x].wrapping_add(avg);
                }
            }
            4 => {
                for x in 0..stride {
                    let left = if x >= bpp {
                        recon[dst_start + x - bpp]
                    } else {
                        0
                    };
                    let up = if y > 0 {
                        recon[(y - 1) * stride + x]
                    } else {
                        0
                    };
                    let up_left = if y > 0 && x >= bpp {
                        recon[(y - 1) * stride + x - bpp]
                    } else {
                        0
                    };
                    let p = paeth_predictor(left, up, up_left);
                    recon[dst_start + x] = src[x].wrapping_add(p);
                }
            }
            _ => bail!("unknown filter type {}", filter),
        }
    }

    let mut out = Vec::with_capacity(width * height * 4);
    match ih.color_type {
        x if x == ColorType::RGBA as u8 => {
            out.extend_from_slice(&recon);
        }
        x if x == ColorType::RGB as u8 => {
            for chunk in recon.chunks_exact(3) {
                out.push(chunk[0]);
                out.push(chunk[1]);
                out.push(chunk[2]);
                out.push(255);
            }
        }
        _ => unreachable!(),
    }

    Ok(PngImage {
        width: ih.width,
        height: ih.height,
        data: out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    fn draw_ppm(img: &PngImage) {
        let mut stdout = File::create("test.ppm").unwrap();
        writeln!(&mut stdout, "P3").unwrap();
        writeln!(&mut stdout, "{} {}", img.width, img.height).unwrap();
        writeln!(&mut stdout, "255").unwrap();
        for y in 0..img.height {
            for x in 0..img.width {
                let offset = y as usize * img.width as usize * 4 + x as usize * 4;
                let r = img.data[offset];
                let g = img.data[offset + 1];
                let b = img.data[offset + 2];
                writeln!(&mut stdout, "{} {} {}", r, g, b).unwrap();
            }
        }
        stdout.flush().unwrap();
    }

    #[test]
    fn test_parse_png() {
        let png = include_bytes!("../test.png");
        let img = parse_png(png).unwrap();
        assert_eq!(img.width, 1920);
        assert_eq!(img.height, 1080);
        assert_eq!(img.data.len(), 1920 * 1080 * 4);

        draw_ppm(&img);
    }
}
