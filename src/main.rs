use std::env;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::process::{Command, Stdio};

const CUPS_HEADER_LEN: usize = 1796;
const FIRMWARE_PAPER_CODE: u8 = 39; // 0x27 (AVGDI wire protocol paper size code)

// CUPS color spaces (cups/raster.h)
const CUPS_CSPACE_W: u32 = 0; // White (0 = black, 1 = white)
#[allow(dead_code)]
const CUPS_CSPACE_K: u32 = 3; // Black (0 = white, 1 = black)
const CUPS_CSPACE_SW: u32 = 18; // sGray (0 = black, 255 = white)

#[derive(Debug, Clone)]
struct JobOptions {
    title: String,
    copies: u32,
    economode: bool,
    density: u8,
    media_type: u8, // 0 = Plain, 2 = Transparency, 17 = Heavy/Thick
}

impl Default for JobOptions {
    fn default() -> Self {
        Self {
            title: "CUPSJob".to_string(),
            copies: 1,
            economode: false,
            density: 3,
            media_type: 0,
        }
    }
}

#[derive(Debug)]
struct PageHeader {
    width: u32,
    height: u32,
    bytes_per_line: u32,
    bits_per_pixel: u32,
    color_space: u32,
    hw_res_x: u32,
    num_copies: u32,
}

fn read_u32(buf: &[u8], off: usize, big_endian: bool) -> u32 {
    let b = [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]];
    if big_endian {
        u32::from_be_bytes(b)
    } else {
        u32::from_le_bytes(b)
    }
}

fn parse_page_header(buf: &[u8; CUPS_HEADER_LEN], big_endian: bool) -> PageHeader {
    // CUPS Raster v2/v3 cups_page_header2_t offsets:
    // 276: HWResolution[0] (u32), 280: HWResolution[1] (u32)
    // 320: NumCopies (u32)
    // 372: cupsWidth (u32)
    // 376: cupsHeight (u32)
    // 384: cupsBitsPerColor (u32)
    // 388: cupsBitsPerPixel (u32)
    // 392: cupsBytesPerLine (u32)
    // 400: cupsColorSpace (u32)
    PageHeader {
        hw_res_x: read_u32(buf, 276, big_endian),
        num_copies: read_u32(buf, 320, big_endian),
        width: read_u32(buf, 372, big_endian),
        height: read_u32(buf, 376, big_endian),
        bits_per_pixel: read_u32(buf, 388, big_endian),
        bytes_per_line: read_u32(buf, 392, big_endian),
        color_space: read_u32(buf, 400, big_endian),
    }
}

fn parse_options(title: &str, copies_arg: &str, opts_str: &str) -> JobOptions {
    let mut opts = JobOptions {
        title: title
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == '.')
            .take(32)
            .collect(),
        copies: copies_arg.parse::<u32>().unwrap_or(1).clamp(1, 99),
        ..Default::default()
    };
    if opts.title.is_empty() {
        opts.title = "CUPSJob".to_string();
    }

    for token in opts_str.split_whitespace() {
        if let Some((k, v)) = token.split_once('=') {
            match k.to_ascii_lowercase().as_str() {
                "economode" | "tonersave" => {
                    opts.economode = matches!(
                        v.to_ascii_lowercase().as_str(),
                        "on" | "true" | "1" | "yes"
                    );
                }
                "density" => {
                    if let Ok(d) = v.parse::<u8>() {
                        opts.density = d.clamp(1, 5);
                    }
                }
                "mediatype" => match v.to_ascii_lowercase().as_str() {
                    "transparency" => opts.media_type = 2,
                    "thick" | "heavy" | "cardstock" => opts.media_type = 17,
                    _ => opts.media_type = 0,
                },
                _ => {}
            }
        }
    }
    opts
}

fn convert_page_to_1bit(
    hdr: &PageHeader,
    raw: &[u8],
) -> Result<(u32, u32, Vec<u8>), String> {
    let padded_w = (hdr.width + 31) & !31;
    let out_stride = (padded_w / 8) as usize;
    let height = hdr.height as usize;
    let in_stride = hdr.bytes_per_line as usize;

    if raw.len() < in_stride * height {
        return Err(format!(
            "Truncated raster page: expected {} bytes, got {}",
            in_stride * height,
            raw.len()
        ));
    }

    let mut out = vec![0u8; out_stride * height];
    let invert_1bit = hdr.color_space == CUPS_CSPACE_W || hdr.color_space == CUPS_CSPACE_SW;

    match hdr.bits_per_pixel {
        1 => {
            let copy_bytes = ((hdr.width + 7) / 8) as usize;
            let trailing_bits = hdr.width % 8;
            let last_mask = if trailing_bits == 0 {
                0xFFu8
            } else {
                0xFFu8 << (8 - trailing_bits)
            };

            for y in 0..height {
                let src = &raw[y * in_stride..y * in_stride + copy_bytes];
                let dst = &mut out[y * out_stride..y * out_stride + copy_bytes];
                if invert_1bit {
                    for i in 0..copy_bytes {
                        dst[i] = !src[i];
                    }
                } else {
                    dst.copy_from_slice(src);
                }
                if copy_bytes > 0 {
                    dst[copy_bytes - 1] &= last_mask;
                }
            }
        }
        8 => {
            let is_black_zero =
                hdr.color_space == CUPS_CSPACE_W || hdr.color_space == CUPS_CSPACE_SW;
            let w = hdr.width as usize;
            for y in 0..height {
                let src = &raw[y * in_stride..y * in_stride + w];
                let dst = &mut out[y * out_stride..(y + 1) * out_stride];
                for x in 0..w {
                    let black = if is_black_zero {
                        src[x] < 128
                    } else {
                        src[x] >= 128
                    };
                    if black {
                        dst[x >> 3] |= 0x80 >> (x & 7);
                    }
                }
            }
        }
        other => {
            return Err(format!(
                "Unsupported cupsBitsPerPixel={} (color_space={}); expected 1 or 8",
                other, hdr.color_space
            ));
        }
    }

    Ok((padded_w, hdr.height, out))
}

fn encode_jbig_avgdi(width: u32, height: u32, bitmap: &[u8]) -> Result<Vec<u8>, String> {
    let mut child = Command::new("pbmtojbg")
        .args([
            "-q",
            "-s",
            &height.to_string(),
            "-m",
            "0",
            "-o",
            "3",
            "-p",
            "64",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn pbmtojbg: {e}"))?;

    {
        let mut stdin = child.stdin.take().ok_or("Failed to open pbmtojbg stdin")?;
        let pbm_hdr = format!("P4\n{width} {height}\n");
        stdin
            .write_all(pbm_hdr.as_bytes())
            .and_then(|_| stdin.write_all(bitmap))
            .map_err(|e| format!("Failed writing PBM to pbmtojbg: {e}"))?;
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("Failed waiting for pbmtojbg: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "pbmtojbg failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    if output.stdout.len() < 22 {
        return Err(format!(
            "pbmtojbg output too short ({} bytes)",
            output.stdout.len()
        ));
    }

    // Strip the 20-byte JBIG BIH header and zero-pad to a 4-byte multiple
    let mut body = output.stdout[20..].to_vec();
    let pad = (4 - (body.len() % 4)) % 4;
    body.resize(body.len() + pad, 0);
    Ok(body)
}

fn build_gdi_header(
    width: u32,
    height: u32,
    uncompressed_size: u32,
    compressed_size: u32,
    popcount: u32,
    media_type: u8,
) -> [u8; 32] {
    let mut hdr = [0u8; 32];
    hdr[0..4].copy_from_slice(b"GDI\0");
    hdr[4..8].copy_from_slice(&width.to_le_bytes());
    hdr[8..12].copy_from_slice(&height.to_le_bytes());
    hdr[12..16].copy_from_slice(&uncompressed_size.to_le_bytes());
    hdr[16..20].copy_from_slice(&compressed_size.to_le_bytes());
    hdr[20..24].copy_from_slice(&popcount.to_le_bytes());
    hdr[24] = FIRMWARE_PAPER_CODE;
    hdr[25] = media_type;
    hdr[26..32].copy_from_slice(&[1, 0, 1, 1, 0, 1]);
    hdr
}

fn write_pjl_header<W: Write>(
    w: &mut W,
    opts: &JobOptions,
    resolution: u32,
    copies: u32,
) -> io::Result<()> {
    let eco = if opts.economode { "ON" } else { "OFF" };
    let res = if resolution == 0 { 600 } else { resolution };
    write!(
        w,
        "\x1bE\x1b%-12345X@PJL CANCEL\r\n\
         @PJL EOJ\r\n\
         \x1b%-12345X\
         \x1b%-12345X@PJL\r\n\
         @PJL JOB\r\n\
         @PJL COMMENT SHARP AL-1035\r\n\
         @PJL COMMENT BIDICOMM=OFF\r\n\
         @PJL\r\n\
         @PJL JOB NAME=\"{}\" TYPE=PCPRN\r\n\
         @PJL SET ECONOMODE={}\r\n\
         @PJL SET DENSITY={}\r\n\
         @PJL SET AUTOSELECT=OFF\r\n\
         @PJL SET RESOLUTION={}\r\n\
         @PJL SET MEDIASOURCE=TRAY1\r\n\
         @PJL SET JUSTIFIED=LEFT\r\n\
         @PJL SET MIRROR=OFF\r\n\
         @PJL SET MARGINS=NORMAL\r\n\
         @PJL SET BIDICOMM=OFF\r\n\
         @PJL SET COPIES={}\r\n\
         @PJL ENTER LANGUAGE=AVGDI\r\n",
        opts.title, eco, opts.density, res, copies
    )
}

fn write_pjl_trailer<W: Write>(w: &mut W) -> io::Result<()> {
    w.write_all(b"\x1bE\x1b%-12345X@PJL\r\n@PJL               EOJ\r\n\x1b%-12345X")
}

fn read_exact_or_eof<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut read = 0;
    while read < buf.len() {
        match r.read(&mut buf[read..])? {
            0 if read == 0 => return Ok(false),
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Unexpected EOF mid-header",
                ))
            }
            n => read += n,
        }
    }
    Ok(true)
}

fn run() -> Result<(), String> {
    // CUPS filter invocation:
    // rastertoal1035 job-id user title copies options [filename]
    let args: Vec<String> = env::args().collect();
    let title = args.get(3).map(String::as_str).unwrap_or("CUPSJob");
    let copies_arg = args.get(4).map(String::as_str).unwrap_or("1");
    let opts_str = args.get(5).map(String::as_str).unwrap_or("");
    let opts = parse_options(title, copies_arg, opts_str);

    let input_box: Box<dyn Read> = if let Some(path) = args.get(6) {
        Box::new(File::open(path).map_err(|e| format!("Cannot open {path}: {e}"))?)
    } else {
        Box::new(io::stdin())
    };
    let mut reader = BufReader::new(input_box);

    let mut magic = [0u8; 4];
    reader
        .read_exact(&mut magic)
        .map_err(|e| format!("Failed to read CUPS raster magic: {e}"))?;

    let big_endian = match &magic {
        b"2SaR" | b"3SaR" => false, // little-endian RaS2/RaS3
        b"RaS2" | b"RaS3" => true,  // big-endian RaS2/RaS3
        _ => return Err(format!("Unsupported CUPS raster magic: {:?}", magic)),
    };

    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());

    let mut page_num: u32 = 0;
    let mut hdr_buf = [0u8; CUPS_HEADER_LEN];

    while read_exact_or_eof(&mut reader, &mut hdr_buf)
        .map_err(|e| format!("Failed reading CUPS page header: {e}"))?
    {
        let hdr = parse_page_header(&hdr_buf, big_endian);
        let raw_len = (hdr.bytes_per_line as usize)
            .checked_mul(hdr.height as usize)
            .ok_or("Raster page size overflow")?;
        let mut raw = vec![0u8; raw_len];
        reader
            .read_exact(&mut raw)
            .map_err(|e| format!("Failed reading raster page data: {e}"))?;

        let (padded_w, height, bitmap) = convert_page_to_1bit(&hdr, &raw)?;
        let popcount: u32 = bitmap.iter().map(|b| b.count_ones()).sum();
        let jbig_data = encode_jbig_avgdi(padded_w, height, &bitmap)?;

        if page_num == 0 {
            let copies = if hdr.num_copies > 0 {
                hdr.num_copies
            } else {
                opts.copies
            };
            write_pjl_header(&mut out, &opts, hdr.hw_res_x, copies)
                .map_err(|e| format!("Write PJL header failed: {e}"))?;
        }

        let gdi_hdr = build_gdi_header(
            padded_w,
            height,
            bitmap.len() as u32,
            jbig_data.len() as u32,
            popcount,
            opts.media_type,
        );

        out.write_all(b"\x1bE")
            .and_then(|_| out.write_all(&gdi_hdr))
            .and_then(|_| out.write_all(&jbig_data))
            .map_err(|e| format!("Write page failed: {e}"))?;

        page_num += 1;
        eprintln!("PAGE: {page_num} 1");
    }

    if page_num > 0 {
        write_pjl_trailer(&mut out).map_err(|e| format!("Write PJL trailer failed: {e}"))?;
        out.flush().map_err(|e| format!("Flush failed: {e}"))?;
    }

    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("ERROR: rastertoal1035: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gdi_header_matches_avgdi_layout() {
        let hdr = build_gdi_header(4800, 6836, 4_101_600, 244, 1_600_000, 0);
        assert_eq!(&hdr[0..4], b"GDI\0");
        assert_eq!(u32::from_le_bytes(hdr[4..8].try_into().unwrap()), 4800);
        assert_eq!(u32::from_le_bytes(hdr[8..12].try_into().unwrap()), 6836);
        assert_eq!(u32::from_le_bytes(hdr[12..16].try_into().unwrap()), 4_101_600);
        assert_eq!(u32::from_le_bytes(hdr[16..20].try_into().unwrap()), 244);
        assert_eq!(u32::from_le_bytes(hdr[20..24].try_into().unwrap()), 1_600_000);
        assert_eq!(hdr[24], 39);
        assert_eq!(hdr[25], 0);
        assert_eq!(&hdr[26..32], &[1, 0, 1, 1, 0, 1]);
    }

    #[test]
    fn width_pads_to_32_pixels_and_inverts_white_cspace() {
        let hdr = PageHeader {
            width: 10,
            height: 2,
            bytes_per_line: 2,
            bits_per_pixel: 1,
            color_space: CUPS_CSPACE_W,
            hw_res_x: 600,
            num_copies: 1,
        };
        // In CUPS_CSPACE_W, 0 = black, 1 = white. 0x00, 0x3F => first 10 pixels black
        let raw = [0x00, 0x3F, 0xFF, 0xFF];
        let (pw, ph, out) = convert_page_to_1bit(&hdr, &raw).unwrap();
        assert_eq!((pw, ph), (32, 2));
        assert_eq!(out.len(), 8);
        assert_eq!(&out[0..4], &[0xFF, 0xC0, 0x00, 0x00]);
        assert_eq!(&out[4..8], &[0x00, 0x00, 0x00, 0x00]);
    }
}
